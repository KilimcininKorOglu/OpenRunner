//! Downloads pinned Node.js externals per target architecture and container libc.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use flate2::bufread::GzDecoder;
use openrunner_protocol::guid::{RandomError, new_guid};
use openrunner_protocol::launch::{DownloadAuth, LaunchError, download_tarball};
use reqwest::Client;
use tar::{Archive, Entry, EntryType};
use tokio::sync::Mutex;

use crate::archive::{ArchiveError, DEFAULT_MAX_EXTRACT_BYTES, extract_tar_gz, sha256_file};
use crate::blocking::off_thread;
use crate::process::{self, Cancel, Command, Ended, Stream, Waits};

const MAX_NODE_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_EXTRA_LIB_ARCHIVE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_APK_MEMBER_BYTES: u64 = 4 * 1024 * 1024;
/// The file of an installed runtime that names the archives it came from.
const MARKER: &str = ".completed";
/// Where the import library is in a runtime.
const IMPORT_LIB: &str = "bin/node.lib";

/// Supported CPU architectures for downloaded Node.js runtimes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeArch {
    X64,
    Arm64,
}

impl NodeArch {
    /// Returns the CPU architecture matching the compiled host target.
    ///
    /// # Errors
    ///
    /// Fails when built for an unsupported architecture.
    pub fn host() -> Result<Self, NodeError> {
        #[cfg(target_arch = "x86_64")]
        {
            Ok(Self::X64)
        }
        #[cfg(target_arch = "aarch64")]
        {
            Ok(Self::Arm64)
        }
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        {
            Err(NodeError::UnsupportedArch(std::env::consts::ARCH))
        }
    }
}

/// Container C library flavor detected before choosing a Node.js runtime bundle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerLibc {
    Glibc,
    Musl,
}

impl fmt::Display for ContainerLibc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Glibc => f.write_str("glibc"),
            Self::Musl => f.write_str("musl"),
        }
    }
}

/// Pinned extra shared library archive extracted alongside the Node.js runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtraSharedLib {
    pub url: &'static str,
    pub sha256: &'static str,
    pub archive_member: &'static str,
    pub target_rel: &'static str,
}

const ALPINE_ARM64_LIBGCC: ExtraSharedLib = ExtraSharedLib {
    url: "https://dl-cdn.alpinelinux.org/alpine/v3.21/main/aarch64/libgcc-14.2.0-r4.apk",
    sha256: "7cfdc00f102d3b98fe563b31e7a59a7b7ab61850c1751915f34e419e83ef2653",
    archive_member: "usr/lib/libgcc_s.so.1",
    target_rel: "lib/libgcc_s.so.1",
};

/// Pinned import library of a Node.js program, which native add-ons link to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImportLib {
    pub url: &'static str,
    pub sha256: &'static str,
}

/// Pinned Node.js archive coordinates and SHA-256 verification metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeBundleSpec {
    pub arch: NodeArch,
    pub libc: ContainerLibc,
    pub dir_name: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub strip_top_dir: bool,
    pub extra_lib: Option<ExtraSharedLib>,
    /// Set when `url` is the program itself and not an archive.
    pub import_lib: Option<ImportLib>,
}

impl NodeBundleSpec {
    /// The text of the marker file of this runtime. It names every archive,
    /// so a runtime of another version does not pass for this one.
    #[must_use]
    pub fn marker(&self) -> String {
        let extra = self.extra_lib.map(|lib| lib.sha256);
        let extra = extra.or(self.import_lib.map(|lib| lib.sha256));
        format!("{}\n{}\n", self.sha256, extra.unwrap_or_default())
    }

    /// The program of the runtime in the directory `root`.
    #[must_use]
    pub fn program(&self, root: &Path) -> PathBuf {
        let name = if self.import_lib.is_some() {
            "node.exe"
        } else {
            "node"
        };
        root.join("bin").join(name)
    }

    /// Whether `target` holds this runtime with all its files.
    fn is_installed(&self, target: &Path) -> bool {
        let extra_ready = self
            .extra_lib
            .is_none_or(|lib| target.join(lib.target_rel).is_file());
        let import_ready = self.import_lib.is_none() || target.join(IMPORT_LIB).is_file();
        extra_ready
            && import_ready
            && self.program(target).is_file()
            && fs::read_to_string(target.join(MARKER)).is_ok_and(|text| text == self.marker())
    }
}

const BUNDLES: [NodeBundleSpec; 4] = [
    NodeBundleSpec {
        arch: NodeArch::X64,
        libc: ContainerLibc::Glibc,
        dir_name: "node24",
        url: "https://nodejs.org/dist/v24.24.0/node-v24.24.0-linux-x64.tar.gz",
        sha256: "dde10a3a9dc4b3a942ecd0aef322dd9ed3ad869eebe7988cfba8101efd6ea937",
        strip_top_dir: true,
        extra_lib: None,
        import_lib: None,
    },
    NodeBundleSpec {
        arch: NodeArch::Arm64,
        libc: ContainerLibc::Glibc,
        dir_name: "node24",
        url: "https://nodejs.org/dist/v24.24.0/node-v24.24.0-linux-arm64.tar.gz",
        sha256: "b6f6681e3560e4d61ffbcd6686e25640624276f4b6b28015647bbeee0fb9a5a8",
        strip_top_dir: true,
        extra_lib: None,
        import_lib: None,
    },
    NodeBundleSpec {
        arch: NodeArch::X64,
        libc: ContainerLibc::Musl,
        dir_name: "node24_alpine",
        url: "https://github.com/actions/alpine_nodejs/releases/download/v24.24.0/node-v24.24.0-alpine-x64.tar.gz",
        sha256: "c3fa4cccc09e63e59d5280fcc26bfccfc2eeea390e9878bcbed71a2a948a6172",
        strip_top_dir: false,
        extra_lib: None,
        import_lib: None,
    },
    NodeBundleSpec {
        arch: NodeArch::Arm64,
        libc: ContainerLibc::Musl,
        dir_name: "node24_alpine",
        url: "https://unofficial-builds.nodejs.org/download/release/v24.24.0/node-v24.24.0-linux-arm64-musl.tar.gz",
        sha256: "95cdad33dd2b3747250d46ff0e043c08be465099690a7d5ce82d077662931049",
        strip_top_dir: true,
        extra_lib: Some(ALPINE_ARM64_LIBGCC),
        import_lib: None,
    },
];

/// Returns the pinned archive specification for `arch` and `libc`.
#[must_use]
pub const fn bundle_spec(arch: NodeArch, libc: ContainerLibc) -> &'static NodeBundleSpec {
    let idx = match (arch, libc) {
        (NodeArch::X64, ContainerLibc::Glibc) => 0,
        (NodeArch::Arm64, ContainerLibc::Glibc) => 1,
        (NodeArch::X64, ContainerLibc::Musl) => 2,
        (NodeArch::Arm64, ContainerLibc::Musl) => 3,
    };
    &BUNDLES[idx]
}

const DARWIN_BUNDLE: NodeBundleSpec = NodeBundleSpec {
    arch: NodeArch::Arm64,
    libc: ContainerLibc::Glibc,
    dir_name: "node24_darwin",
    url: "https://nodejs.org/dist/v24.24.0/node-v24.24.0-darwin-arm64.tar.gz",
    sha256: "a729e07b7a04780eaf657544ab0a6d6c25a64a06f835cbc4caf50d9fe4126e14",
    strip_top_dir: true,
    extra_lib: None,
    import_lib: None,
};

const WINDOWS_X64_BUNDLE: NodeBundleSpec = NodeBundleSpec {
    arch: NodeArch::X64,
    libc: ContainerLibc::Glibc,
    dir_name: "node24",
    url: "https://nodejs.org/dist/v24.24.0/win-x64/node.exe",
    sha256: "48d1892809ac34d21aed7b21b3fbf6d6a4273b34a6637215e02f2d8fcefcb38e",
    strip_top_dir: false,
    extra_lib: None,
    import_lib: Some(ImportLib {
        url: "https://nodejs.org/dist/v24.24.0/win-x64/node.lib",
        sha256: "a0a84aa03917b578d286010b7521837e9ff1136ffb2e4a406c14316c33fd06f7",
    }),
};

const WINDOWS_ARM64_BUNDLE: NodeBundleSpec = NodeBundleSpec {
    arch: NodeArch::Arm64,
    libc: ContainerLibc::Glibc,
    dir_name: "node24",
    url: "https://nodejs.org/dist/v24.24.0/win-arm64/node.exe",
    sha256: "d195496fd982b3eb399836039a4e94a110c887aa500d33ac3e4c0a4f347de096",
    strip_top_dir: false,
    extra_lib: None,
    import_lib: Some(ImportLib {
        url: "https://nodejs.org/dist/v24.24.0/win-arm64/node.lib",
        sha256: "2c0c3215d59c09d7c136da4949696dae121a299e9bdfc64cd9130a58610af63d",
    }),
};

/// Returns the pinned program and import library for Windows.
#[must_use]
pub const fn windows_bundle_spec(arch: NodeArch) -> &'static NodeBundleSpec {
    match arch {
        NodeArch::X64 => &WINDOWS_X64_BUNDLE,
        NodeArch::Arm64 => &WINDOWS_ARM64_BUNDLE,
    }
}

/// Returns the pinned macOS Apple Silicon archive specification.
///
/// # Errors
///
/// Fails with [`NodeError::UnsupportedArch`] when `arch` is not `Arm64`.
pub const fn darwin_bundle_spec(arch: NodeArch) -> Result<&'static NodeBundleSpec, NodeError> {
    match arch {
        NodeArch::X64 => Err(NodeError::UnsupportedArch("x86_64")),
        NodeArch::Arm64 => Ok(&DARWIN_BUNDLE),
    }
}

/// Returns the Node.js runtime for a Linux libc, or without one for this
/// macOS or Windows machine.
///
/// # Errors
///
/// Fails when targeting macOS on an unsupported architecture.
pub const fn host_bundle_spec(
    arch: NodeArch,
    libc: Option<ContainerLibc>,
) -> Result<&'static NodeBundleSpec, NodeError> {
    match libc {
        Some(libc) => Ok(bundle_spec(arch, libc)),
        None if cfg!(windows) => Ok(windows_bundle_spec(arch)),
        None => darwin_bundle_spec(arch),
    }
}

/// Per-directory async locks coordinating concurrent Node.js downloads.
#[derive(Clone, Debug, Default)]
pub struct NodeLocks {
    inner: Arc<Mutex<BTreeMap<String, Arc<Mutex<()>>>>>,
}

impl NodeLocks {
    /// Returns the mutex guarding extraction into `dir_name`.
    pub async fn lock_for(&self, dir_name: &str) -> Arc<Mutex<()>> {
        let mut map = self.inner.lock().await;
        map.entry(dir_name.to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }
}

/// Failures while downloading or verifying a Node.js runtime.
#[derive(Debug, thiserror::Error)]
pub enum NodeError {
    #[error("unsupported host architecture for Node.js downloads: {0}")]
    UnsupportedArch(&'static str),
    #[error("failed to download Node.js runtime from {url}: {source}")]
    Download {
        url: String,
        #[source]
        source: LaunchError,
    },
    #[error(transparent)]
    Archive(#[from] ArchiveError),
    #[error(transparent)]
    Random(#[from] RandomError),
    #[error("Node.js archive checksum mismatch for {dir_name}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        dir_name: String,
        expected: String,
        actual: String,
    },
    #[error("downloaded Node.js archive for {dir_name} did not contain bin/node")]
    MissingBinary { dir_name: String },
    #[error("downloaded extra shared library archive for {dir_name} did not contain {member}")]
    MissingExtraLib {
        dir_name: String,
        member: &'static str,
    },
    #[error("I/O error preparing Node.js runtime: {0}")]
    Io(#[from] io::Error),
}

/// Ensures `{externals_dir}/{spec.dir_name}` holds the runtime of `spec` and
/// returns the host path of its program. Another version there is replaced.
///
/// # Errors
///
/// Fails on HTTP download errors, SHA-256 mismatch, archive extraction errors, or a missing program.
pub async fn ensure_node(
    externals_dir: &Path,
    spec: &NodeBundleSpec,
    client: &Client,
    locks: &NodeLocks,
    pause: fn(Duration) -> Duration,
) -> Result<PathBuf, NodeError> {
    let guard = locks.lock_for(spec.dir_name).await;
    let _locked = guard.lock().await;
    let target = externals_dir.join(spec.dir_name);
    let bin = spec.program(&target);
    if spec.is_installed(&target) {
        return Ok(bin);
    }

    let tmp_root = externals_dir.join(".tmp");
    create_dir_0755(&tmp_root)?;
    let id = new_guid()?;
    let archive_path = tmp_root.join(format!("{}-{id}.tar.gz", spec.dir_name));
    let apk_path = tmp_root.join(format!("{}-{id}.apk", spec.dir_name));
    let staging = tmp_root.join(format!("{}-{id}", spec.dir_name));

    let res = install_from_archive(
        spec,
        client,
        pause,
        (&archive_path, &apk_path),
        &staging,
        &target,
    )
    .await;
    let _ = fs::remove_file(&archive_path);
    let _ = fs::remove_file(&apk_path);
    let _ = fs::remove_dir_all(&staging);
    res?;
    Ok(bin)
}

async fn install_from_archive(
    spec: &NodeBundleSpec,
    client: &Client,
    pause: fn(Duration) -> Duration,
    (archive_path, apk_path): (&Path, &Path),
    staging: &Path,
    target: &Path,
) -> Result<(), NodeError> {
    let main = Pinned {
        dir_name: spec.dir_name,
        url: spec.url,
        sha256: spec.sha256,
        max_bytes: MAX_NODE_ARCHIVE_BYTES,
    };
    if let Some(lib) = spec.import_lib {
        let program = spec.program(staging);
        install_program(main, lib, client, pause, &program, staging).await?;
    } else {
        main.download(client, pause, archive_path).await?;
        unpack(spec, archive_path, staging).await?;
    }
    if let Some(extra) = spec.extra_lib {
        install_extra_shared_lib(spec.dir_name, &extra, client, pause, apk_path, staging).await?;
    }
    fs::write(staging.join(MARKER), spec.marker())?;
    replace_dir(staging, target)?;
    Ok(())
}

/// Downloads the program `main` and its import library into `staging`.
async fn install_program(
    main: Pinned<'_>,
    lib: ImportLib,
    client: &Client,
    pause: fn(Duration) -> Duration,
    program: &Path,
    staging: &Path,
) -> Result<(), NodeError> {
    create_dir_0755(&staging.join("bin"))?;
    main.download(client, pause, program).await?;
    let lib = Pinned {
        url: lib.url,
        sha256: lib.sha256,
        ..main
    };
    lib.download(client, pause, &staging.join(IMPORT_LIB)).await
}

/// One file of a runtime.
struct Pinned<'a> {
    dir_name: &'a str,
    url: &'a str,
    sha256: &'a str,
    max_bytes: u64,
}

impl Pinned<'_> {
    /// Downloads the file to `dest` and refuses one with another SHA-256.
    async fn download(
        &self,
        client: &Client,
        pause: fn(Duration) -> Duration,
        dest: &Path,
    ) -> Result<(), NodeError> {
        let auth = DownloadAuth {
            token: None,
            use_bearer_for_codeload: false,
        };
        download_tarball(client, self.url, auth, dest, self.max_bytes, pause)
            .await
            .map_err(|source| NodeError::Download {
                url: self.url.to_owned(),
                source,
            })?;
        let file = dest.to_path_buf();
        let actual = off_thread(move || sha256_file(&file)).await?;
        if actual.eq_ignore_ascii_case(self.sha256) {
            return Ok(());
        }
        Err(NodeError::ChecksumMismatch {
            dir_name: self.dir_name.to_owned(),
            expected: self.sha256.to_owned(),
            actual,
        })
    }
}

/// Unpacks the archive into `staging` and refuses one without its program.
async fn unpack(
    spec: &NodeBundleSpec,
    archive_path: &Path,
    staging: &Path,
) -> Result<(), NodeError> {
    let (archive, unpacked) = (archive_path.to_path_buf(), staging.to_path_buf());
    let strip_top_dir = spec.strip_top_dir;
    off_thread(move || {
        extract_tar_gz(
            &archive,
            &unpacked,
            strip_top_dir,
            DEFAULT_MAX_EXTRACT_BYTES,
        )
    })
    .await?;
    if spec.program(staging).is_file() {
        return Ok(());
    }
    Err(NodeError::MissingBinary {
        dir_name: spec.dir_name.to_owned(),
    })
}

async fn install_extra_shared_lib(
    dir_name: &str,
    extra: &ExtraSharedLib,
    client: &Client,
    pause: fn(Duration) -> Duration,
    apk_path: &Path,
    staging: &Path,
) -> Result<(), NodeError> {
    let apk = Pinned {
        dir_name,
        url: extra.url,
        sha256: extra.sha256,
        max_bytes: MAX_EXTRA_LIB_ARCHIVE_BYTES,
    };
    apk.download(client, pause, apk_path).await?;
    extract_apk_member(apk_path, staging, extra, dir_name)
}

fn extract_apk_member(
    apk_path: &Path,
    staging: &Path,
    extra: &ExtraSharedLib,
    dir_name: &str,
) -> Result<(), NodeError> {
    let mut reader = BufReader::new(File::open(apk_path)?);
    while !reader.fill_buf()?.is_empty() {
        let mut gz = GzDecoder::new(&mut reader);
        if read_capped_member(&mut gz, staging, extra)? {
            return Ok(());
        }
    }
    Err(NodeError::MissingExtraLib {
        dir_name: dir_name.to_owned(),
        member: extra.archive_member,
    })
}

fn read_capped_member(
    mut gz: impl Read,
    staging: &Path,
    extra: &ExtraSharedLib,
) -> Result<bool, NodeError> {
    let mut limited = (&mut gz).take(MAX_APK_MEMBER_BYTES + 1);
    if find_matching_regular(&mut limited, staging, extra)? {
        return Ok(true);
    }
    io::copy(&mut limited, &mut io::sink())?;
    if limited.limit() == 0 {
        return Err(ArchiveError::TooLarge {
            limit: MAX_APK_MEMBER_BYTES,
        }
        .into());
    }
    Ok(false)
}

fn find_matching_regular<R: Read>(
    stream: R,
    staging: &Path,
    extra: &ExtraSharedLib,
) -> Result<bool, NodeError> {
    let mut tar = Archive::new(stream);
    for item in tar.entries()? {
        let mut entry = item?;
        if is_matching_regular(&entry, extra.archive_member)? {
            write_extra_lib_entry(&mut entry, staging, extra.target_rel)?;
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_matching_regular<R: Read>(entry: &Entry<'_, R>, expected: &str) -> Result<bool, io::Error> {
    let kind = entry.header().entry_type();
    if kind != EntryType::Regular && kind != EntryType::Continuous {
        return Ok(false);
    }
    let path = entry.path()?;
    let text = path.to_string_lossy();
    let trimmed = text.strip_prefix("./").unwrap_or(&text);
    Ok(trimmed == expected)
}

fn write_extra_lib_entry<R: Read>(
    entry: &mut Entry<'_, R>,
    staging: &Path,
    target_rel: &str,
) -> Result<(), NodeError> {
    let dest = staging.join(target_rel);
    if let Some(parent) = dest.parent() {
        create_dir_0755(parent)?;
    }
    let mut out = File::create(&dest)?;
    let copied = io::copy(&mut entry.take(MAX_APK_MEMBER_BYTES + 1), &mut out)?;
    if copied > MAX_APK_MEMBER_BYTES {
        return Err(ArchiveError::TooLarge {
            limit: MAX_APK_MEMBER_BYTES,
        }
        .into());
    }
    crate::modes::set(&dest, 0o644)?;
    Ok(())
}

fn replace_dir(staging: &Path, target: &Path) -> io::Result<()> {
    if target.exists() {
        fs::remove_dir_all(target)?;
    }
    fs::rename(staging, target)
}

fn create_dir_0755(path: &Path) -> io::Result<()> {
    crate::modes::create_dir_all(path, 0o755)
}

/// Parses stdout lines from the container libc probe command.
#[must_use]
pub fn parse_libc_probe_output(lines: &[String]) -> ContainerLibc {
    if lines.iter().any(|line| line.trim() == "musl") {
        ContainerLibc::Musl
    } else {
        ContainerLibc::Glibc
    }
}

/// Probes whether `container_id` uses musl (`/lib/ld-musl-*.so.1`) or glibc.
pub async fn detect_container_libc(
    docker_path: &str,
    container_id: &str,
    work_dir: &Path,
    waits: Waits,
    cancel: Option<&mut Cancel<'_>>,
) -> ContainerLibc {
    let arguments = format!(
        "exec {container_id} sh -c \"for f in /lib/ld-musl-*.so.1; do [ -e \\\"$f\\\" ] && echo musl && exit 0; done; echo glibc\""
    );
    let mut lines = Vec::new();
    let ended = process::run(
        &Command {
            program: docker_path,
            arguments: &arguments,
            directory: work_dir,
            env: &[],
        },
        waits,
        cancel,
        &mut |stream, line| {
            if stream == Stream::Stdout {
                lines.push(line);
            }
        },
    )
    .await;
    match ended {
        Ok(Ended::Exited(0)) => parse_libc_probe_output(&lines),
        _ => ContainerLibc::Glibc,
    }
}

/// The libc of this machine for [`host_bundle_spec`]; `None` on macOS and
/// Windows.
#[must_use]
pub fn host_libc() -> Option<ContainerLibc> {
    cfg!(target_os = "linux").then(|| detect_host_libc_in(Path::new("/lib")))
}

pub(crate) fn detect_host_libc_in(lib_dir: &Path) -> ContainerLibc {
    let Ok(entries) = fs::read_dir(lib_dir) else {
        return ContainerLibc::Glibc;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let text = name.to_string_lossy();
        if text.starts_with("ld-musl-") && text.ends_with(".so.1") {
            return ContainerLibc::Musl;
        }
    }
    ContainerLibc::Glibc
}

#[cfg(test)]
#[path = "node_tests.rs"]
mod tests;
