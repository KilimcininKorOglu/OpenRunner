//! Downloads pinned Node.js externals per target architecture and container libc.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, DirBuilder, File};
use std::io::{self, BufRead, BufReader, Read};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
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
use crate::process::{self, Cancel, Command, Ended, Stream, Waits};

const MAX_NODE_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_EXTRA_LIB_ARCHIVE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_APK_MEMBER_BYTES: u64 = 4 * 1024 * 1024;
const FORCE_NODE24_VAR: &str = "FORCE_JAVASCRIPT_ACTIONS_TO_NODE24";
const ALLOW_UNSECURE_NODE_VAR: &str = "ACTIONS_ALLOW_USE_UNSECURE_NODE_VERSION";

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

/// Major Node.js runtime versions shipped for JavaScript actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeMajor {
    Node20,
    Node24,
}

impl NodeMajor {
    /// Canonical runtime identifier (`node20` or `node24`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Node20 => "node20",
            Self::Node24 => "node24",
        }
    }

    /// Directory name under `externals` for this Node version and container libc.
    #[must_use]
    pub const fn dir_name(self, libc: ContainerLibc) -> &'static str {
        match (self, libc) {
            (Self::Node20, ContainerLibc::Glibc) => "node20",
            (Self::Node24, ContainerLibc::Glibc) => "node24",
            (Self::Node20, ContainerLibc::Musl) => "node20_alpine",
            (Self::Node24, ContainerLibc::Musl) => "node24_alpine",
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

/// Pinned Node.js archive coordinates and SHA-256 verification metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeBundleSpec {
    pub major: NodeMajor,
    pub arch: NodeArch,
    pub libc: ContainerLibc,
    pub dir_name: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
    pub strip_top_dir: bool,
    pub extra_lib: Option<ExtraSharedLib>,
}

const BUNDLES: [NodeBundleSpec; 8] = [
    NodeBundleSpec {
        major: NodeMajor::Node20,
        arch: NodeArch::X64,
        libc: ContainerLibc::Glibc,
        dir_name: "node20",
        url: "https://nodejs.org/dist/v20.20.2/node-v20.20.2-linux-x64.tar.gz",
        sha256: "19e56f0825510207dd904f087fe52faa0a4eb6b2aab5f0ea7a33830d04888b8b",
        strip_top_dir: true,
        extra_lib: None,
    },
    NodeBundleSpec {
        major: NodeMajor::Node20,
        arch: NodeArch::Arm64,
        libc: ContainerLibc::Glibc,
        dir_name: "node20",
        url: "https://nodejs.org/dist/v20.20.2/node-v20.20.2-linux-arm64.tar.gz",
        sha256: "47ef73d543ecf6eb19435f6c03a0ac4809b3bf0dd6b26c7c571efc2a6572a74d",
        strip_top_dir: true,
        extra_lib: None,
    },
    NodeBundleSpec {
        major: NodeMajor::Node24,
        arch: NodeArch::X64,
        libc: ContainerLibc::Glibc,
        dir_name: "node24",
        url: "https://nodejs.org/dist/v24.22.1/node-v24.22.1-linux-x64.tar.gz",
        sha256: "eb6728e77c576a35162c122c45ccadf224d89ff00abc8dae46cc2897c6002d7c",
        strip_top_dir: true,
        extra_lib: None,
    },
    NodeBundleSpec {
        major: NodeMajor::Node24,
        arch: NodeArch::Arm64,
        libc: ContainerLibc::Glibc,
        dir_name: "node24",
        url: "https://nodejs.org/dist/v24.22.1/node-v24.22.1-linux-arm64.tar.gz",
        sha256: "33c37be234ba8bee041961047b19160f4d7d0f164e8e246f78bdd10feff148b3",
        strip_top_dir: true,
        extra_lib: None,
    },
    NodeBundleSpec {
        major: NodeMajor::Node20,
        arch: NodeArch::X64,
        libc: ContainerLibc::Musl,
        dir_name: "node20_alpine",
        url: "https://github.com/actions/alpine_nodejs/releases/download/v20.20.2/node-v20.20.2-alpine-x64.tar.gz",
        sha256: "f21a2253025a5d1a14332a0b1ed48871689c5ca9aa37a6141428944b75de7d91",
        strip_top_dir: false,
        extra_lib: None,
    },
    NodeBundleSpec {
        major: NodeMajor::Node24,
        arch: NodeArch::X64,
        libc: ContainerLibc::Musl,
        dir_name: "node24_alpine",
        url: "https://github.com/actions/alpine_nodejs/releases/download/v24.22.1/node-v24.22.1-alpine-x64.tar.gz",
        sha256: "8fcd43dd6fd73cd450fc6a077d0d62d816cadcf28d85cca51ff85c65587ca707",
        strip_top_dir: false,
        extra_lib: None,
    },
    NodeBundleSpec {
        major: NodeMajor::Node20,
        arch: NodeArch::Arm64,
        libc: ContainerLibc::Musl,
        dir_name: "node20_alpine",
        url: "https://unofficial-builds.nodejs.org/download/release/v20.20.2/node-v20.20.2-linux-arm64-musl.tar.gz",
        sha256: "7549872a8d1be4670d5219f39dc0aed6e6432c976f3cd25543bc249aa850f041",
        strip_top_dir: true,
        extra_lib: Some(ALPINE_ARM64_LIBGCC),
    },
    NodeBundleSpec {
        major: NodeMajor::Node24,
        arch: NodeArch::Arm64,
        libc: ContainerLibc::Musl,
        dir_name: "node24_alpine",
        url: "https://unofficial-builds.nodejs.org/download/release/v24.22.1/node-v24.22.1-linux-arm64-musl.tar.gz",
        sha256: "8254125825a3e5e834bd8a260dab4c8303f720464a741506ec27989b9ba1769b",
        strip_top_dir: true,
        extra_lib: Some(ALPINE_ARM64_LIBGCC),
    },
];

/// Returns the pinned archive specification for `major`, `arch`, and `libc`.
#[must_use]
pub const fn bundle_spec(
    major: NodeMajor,
    arch: NodeArch,
    libc: ContainerLibc,
) -> &'static NodeBundleSpec {
    let idx = match (major, arch, libc) {
        (NodeMajor::Node20, NodeArch::X64, ContainerLibc::Glibc) => 0,
        (NodeMajor::Node20, NodeArch::Arm64, ContainerLibc::Glibc) => 1,
        (NodeMajor::Node24, NodeArch::X64, ContainerLibc::Glibc) => 2,
        (NodeMajor::Node24, NodeArch::Arm64, ContainerLibc::Glibc) => 3,
        (NodeMajor::Node20, NodeArch::X64, ContainerLibc::Musl) => 4,
        (NodeMajor::Node24, NodeArch::X64, ContainerLibc::Musl) => 5,
        (NodeMajor::Node20, NodeArch::Arm64, ContainerLibc::Musl) => 6,
        (NodeMajor::Node24, NodeArch::Arm64, ContainerLibc::Musl) => 7,
    };
    &BUNDLES[idx]
}

const DARWIN_BUNDLES: [NodeBundleSpec; 2] = [
    NodeBundleSpec {
        major: NodeMajor::Node20,
        arch: NodeArch::Arm64,
        libc: ContainerLibc::Glibc,
        dir_name: "node20_darwin",
        url: "https://nodejs.org/dist/v20.20.2/node-v20.20.2-darwin-arm64.tar.gz",
        sha256: "466e05f3477c20dfb723054dfebffe55bc74660ee77f612166fca121dacb65b6",
        strip_top_dir: true,
        extra_lib: None,
    },
    NodeBundleSpec {
        major: NodeMajor::Node24,
        arch: NodeArch::Arm64,
        libc: ContainerLibc::Glibc,
        dir_name: "node24_darwin",
        url: "https://nodejs.org/dist/v24.22.1/node-v24.22.1-darwin-arm64.tar.gz",
        sha256: "89c682593d76cd44233fa53b1563264e7de9cbb189cad169135c5b4fadfbc0a7",
        strip_top_dir: true,
        extra_lib: None,
    },
];

/// Returns the pinned macOS Apple Silicon archive specification for `major`.
///
/// # Errors
///
/// Fails with [`NodeError::UnsupportedArch`] when `arch` is not `Arm64`.
pub const fn darwin_bundle_spec(
    major: NodeMajor,
    arch: NodeArch,
) -> Result<&'static NodeBundleSpec, NodeError> {
    match arch {
        NodeArch::X64 => Err(NodeError::UnsupportedArch("x86_64")),
        NodeArch::Arm64 => match major {
            NodeMajor::Node20 => Ok(&DARWIN_BUNDLES[0]),
            NodeMajor::Node24 => Ok(&DARWIN_BUNDLES[1]),
        },
    }
}

/// Returns the Node.js archive specification for either a Linux container libc or macOS host.
///
/// # Errors
///
/// Fails when targeting macOS on an unsupported architecture.
pub const fn host_bundle_spec(
    major: NodeMajor,
    arch: NodeArch,
    libc: Option<ContainerLibc>,
) -> Result<&'static NodeBundleSpec, NodeError> {
    match libc {
        Some(libc) => Ok(bundle_spec(major, arch, libc)),
        None => darwin_bundle_spec(major, arch),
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

/// Resolved Node.js major version plus any migration warning message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeResolution {
    pub major: NodeMajor,
    pub warning: Option<String>,
}

/// Failures while resolving, downloading, or verifying a Node.js runtime.
#[derive(Debug, thiserror::Error)]
pub enum NodeError {
    #[error("unsupported Node.js runtime: {0}")]
    UnsupportedRuntime(String),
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

struct FlagState {
    is_true: bool,
    from_workflow: bool,
    from_system: bool,
}

fn flag_state(
    name: &str,
    workflow_env: &[(String, String)],
    system_env: &[(String, String)],
) -> FlagState {
    let wf = workflow_env
        .iter()
        .rev()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str());
    let sys = system_env
        .iter()
        .rev()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str());
    let from_workflow = wf.is_some();
    let from_system = sys.is_some_and(|v| !v.is_empty());
    let effective = wf.or(sys);
    let is_true = effective.is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
    FlagState {
        is_true,
        from_workflow,
        from_system,
    }
}

fn conflict_warning(default_major: NodeMajor, source: &str) -> String {
    format!(
        "Both {FORCE_NODE24_VAR} and {ALLOW_UNSECURE_NODE_VAR} environment variables are set to true in the {source} environment. This is likely a configuration error. Using the default Node version: {}.",
        default_major.as_str()
    )
}

/// Resolves which Node.js major version runs for `requested` under workflow/system env overrides.
///
/// # Errors
///
/// Fails when `requested` is not a supported Node.js action runtime.
pub fn resolve_node_major(
    requested: &str,
    workflow_env: &[(String, String)],
    system_env: &[(String, String)],
    use_node24_by_default: bool,
    require_node24: bool,
) -> Result<NodeResolution, NodeError> {
    if requested.eq_ignore_ascii_case("node24") {
        return Ok(NodeResolution {
            major: NodeMajor::Node24,
            warning: None,
        });
    }
    let is_legacy = requested.eq_ignore_ascii_case("node12")
        || requested.eq_ignore_ascii_case("node16")
        || requested.eq_ignore_ascii_case("node20");
    if !is_legacy {
        return Err(NodeError::UnsupportedRuntime(requested.to_owned()));
    }
    if require_node24 {
        return Ok(NodeResolution {
            major: NodeMajor::Node24,
            warning: None,
        });
    }
    Ok(resolve_node20_migration(
        workflow_env,
        system_env,
        use_node24_by_default,
    ))
}

fn conflict_source(force: &FlagState, allow: &FlagState) -> Option<&'static str> {
    if !force.is_true || !allow.is_true {
        return None;
    }
    if force.from_workflow && allow.from_workflow {
        return Some("workflow");
    }
    if force.from_system && allow.from_system {
        return Some("system");
    }
    None
}

fn resolve_node20_migration(
    workflow_env: &[(String, String)],
    system_env: &[(String, String)],
    use_node24_by_default: bool,
) -> NodeResolution {
    let force = flag_state(FORCE_NODE24_VAR, workflow_env, system_env);
    let allow = flag_state(ALLOW_UNSECURE_NODE_VAR, workflow_env, system_env);
    let default_major = if use_node24_by_default {
        NodeMajor::Node24
    } else {
        NodeMajor::Node20
    };
    if let Some(source) = conflict_source(&force, &allow) {
        return NodeResolution {
            major: default_major,
            warning: Some(conflict_warning(default_major, source)),
        };
    }
    let major = match (use_node24_by_default, allow.is_true, force.is_true) {
        (true, true, _) | (false, _, false) => NodeMajor::Node20,
        (true, false, _) | (false, _, true) => NodeMajor::Node24,
    };
    NodeResolution {
        major,
        warning: None,
    }
}

/// Ensures `{externals_dir}/{spec.dir_name}/bin/node` exists and returns its host path.
///
/// # Errors
///
/// Fails on HTTP download errors, SHA-256 mismatch, archive extraction errors, or missing `bin/node`.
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
    let bin = target.join("bin").join("node");
    let extra_ready = spec
        .extra_lib
        .is_none_or(|lib| target.join(lib.target_rel).is_file());
    if bin.is_file() && target.join(".completed").is_file() && extra_ready {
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
    download_tarball(
        client,
        spec.url,
        DownloadAuth {
            token: None,
            use_bearer_for_codeload: false,
        },
        archive_path,
        MAX_NODE_ARCHIVE_BYTES,
        pause,
    )
    .await
    .map_err(|source| NodeError::Download {
        url: spec.url.to_owned(),
        source,
    })?;

    let actual = sha256_file(archive_path)?;
    if !actual.eq_ignore_ascii_case(spec.sha256) {
        return Err(NodeError::ChecksumMismatch {
            dir_name: spec.dir_name.to_owned(),
            expected: spec.sha256.to_owned(),
            actual,
        });
    }

    extract_tar_gz(
        archive_path,
        staging,
        spec.strip_top_dir,
        DEFAULT_MAX_EXTRACT_BYTES,
    )?;
    if !staging.join("bin").join("node").is_file() {
        return Err(NodeError::MissingBinary {
            dir_name: spec.dir_name.to_owned(),
        });
    }
    if let Some(extra) = spec.extra_lib {
        install_extra_shared_lib(spec.dir_name, &extra, client, pause, apk_path, staging).await?;
    }
    fs::write(staging.join(".completed"), b"")?;
    replace_dir(staging, target)?;
    Ok(())
}

async fn install_extra_shared_lib(
    dir_name: &str,
    extra: &ExtraSharedLib,
    client: &Client,
    pause: fn(Duration) -> Duration,
    apk_path: &Path,
    staging: &Path,
) -> Result<(), NodeError> {
    download_tarball(
        client,
        extra.url,
        DownloadAuth {
            token: None,
            use_bearer_for_codeload: false,
        },
        apk_path,
        MAX_EXTRA_LIB_ARCHIVE_BYTES,
        pause,
    )
    .await
    .map_err(|source| NodeError::Download {
        url: extra.url.to_owned(),
        source,
    })?;
    let actual = sha256_file(apk_path)?;
    if !actual.eq_ignore_ascii_case(extra.sha256) {
        return Err(NodeError::ChecksumMismatch {
            dir_name: dir_name.to_owned(),
            expected: extra.sha256.to_owned(),
            actual,
        });
    }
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
    fs::set_permissions(&dest, fs::Permissions::from_mode(0o644))?;
    Ok(())
}

fn replace_dir(staging: &Path, target: &Path) -> io::Result<()> {
    if target.exists() {
        fs::remove_dir_all(target)?;
    }
    fs::rename(staging, target)
}

fn create_dir_0755(path: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o755).create(path)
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

/// Detects whether the current host root (`/lib`) uses musl or glibc.
#[must_use]
pub fn detect_host_libc() -> ContainerLibc {
    detect_host_libc_in(Path::new("/lib"))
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
