//! Signed self-update from release binaries and checksums.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use aws_lc_rs::digest::{Context, SHA256, digest};
use minisign_verify::{PublicKey, Signature};
use openrunner_protocol::http::{self, HttpError};
use reqwest::Client;
use serde::Deserialize;

use crate::cli::CommandLine;
use crate::command::Terminal;
use crate::config::{self, Config};

/// Public key embedded in the binary for release verification.
pub const RELEASE_PUBLIC_KEY: &str = "RWT+F3tg1ymau20Fp1+X/qYlFg3t2Cxma9m5NAbiRDahte+riGekwKIy";

/// Maximum HTTPS redirects followed when downloading release assets.
pub const MAX_REDIRECTS: usize = 5;
/// Maximum release metadata JSON size (1 MiB).
pub const MAX_RELEASE_JSON_BYTES: usize = 1024 * 1024;
/// Maximum `SHA256SUMS` file size (64 KiB).
pub const MAX_SHA256SUMS_BYTES: usize = 64 * 1024;
/// Maximum `.minisig` signature file size (8 KiB).
pub const MAX_SIGNATURE_BYTES: usize = 8 * 1024;
/// Maximum binary download size (64 MiB).
pub const MAX_BINARY_BYTES: usize = 64 * 1024 * 1024;

const ELF_MAGIC: &[u8] = b"\x7fELF";
const MACHO64_MAGIC: &[u8] = &[0xcf, 0xfa, 0xed, 0xfe];
const PE_MAGIC: &[u8] = b"MZ";
const CHECKSUMS_ASSET: &str = "SHA256SUMS";
const CHECKSUMS_SIG_ASSET: &str = "SHA256SUMS.minisig";
/// `<data_dir>/versions`: a directory for each installed version.
pub const VERSIONS: &str = "versions";
/// The file name of the binary in the directory of its version, and of the
/// link beside these directories that the service can replace.
#[cfg(unix)]
pub(crate) const BINARY: &str = "openrunner";
/// The file name of the binary in the directory of its version.
#[cfg(windows)]
pub(crate) const BINARY: &str = "openrunner.exe";
#[cfg(unix)]
const VERSION_DIR_MODE: u32 = 0o755;
#[cfg(unix)]
const BINARY_MODE: u32 = 0o755;

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error(transparent)]
    Http(#[from] HttpError),
    #[error("request to {url} failed: {source}")]
    Request {
        url: String,
        #[source]
        source: reqwest::Error,
    },
    #[error("release metadata could not be parsed: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{0}")]
    Config(String),
    #[error("unsupported CPU architecture for self-update: {0}")]
    UnsupportedArch(String),
    #[error("invalid release version: {0}")]
    InvalidVersion(String),
    #[error("refusing downgrade from {current} to {target}; pass --force to override")]
    Downgrade { current: String, target: String },
    #[error("release tag {actual} does not match requested version {expected}")]
    TagMismatch { expected: String, actual: String },
    #[error("release is missing required asset '{0}'")]
    MissingAsset(String),
    #[error("release asset URL must use https: {0}")]
    InvalidAssetUrl(String),
    #[error("invalid checksum entry in {CHECKSUMS_ASSET}: {0}")]
    InvalidChecksumLine(String),
    #[error("{CHECKSUMS_ASSET} has no entry for '{0}'")]
    MissingChecksum(String),
    #[error("checksum mismatch for {asset}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        asset: String,
        expected: String,
        actual: String,
    },
    #[error("signature verification failed: {0}")]
    Signature(String),
    #[error("downloaded binary is not an ELF executable")]
    NotElf,
    #[error("downloaded binary is not a 64-bit Mach-O executable")]
    NotMachO,
    #[error("downloaded binary is not a Windows executable")]
    NotPe,
    #[error("symlink target is an existing directory: {0}")]
    LinkIsDirectory(PathBuf),
    #[error(transparent)]
    Terminal(#[from] io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl std::fmt::Display for SemVer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl SemVer {
    /// Parses `MAJOR.MINOR.PATCH` with an optional single leading `v` or `V`.
    ///
    /// # Errors
    ///
    /// Fails when the text contains path characters or is not three decimal integers.
    pub fn parse(raw: &str) -> Result<Self, UpdateError> {
        let trimmed = raw
            .strip_prefix('v')
            .or_else(|| raw.strip_prefix('V'))
            .map_or(raw, |rest| rest);
        if trimmed.contains(['/', '\\']) || trimmed.contains("..") {
            return Err(UpdateError::InvalidVersion(raw.to_owned()));
        }
        let mut parts = trimmed.split('.');
        let (Some(a), Some(b), Some(c), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(UpdateError::InvalidVersion(raw.to_owned()));
        };
        Ok(Self {
            major: parse_part(a, raw)?,
            minor: parse_part(b, raw)?,
            patch: parse_part(c, raw)?,
        })
    }
}

fn parse_part(part: &str, whole: &str) -> Result<u64, UpdateError> {
    if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return Err(UpdateError::InvalidVersion(whole.to_owned()));
    }
    part.parse::<u64>()
        .map_err(|_| UpdateError::InvalidVersion(whole.to_owned()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BinaryFormat {
    Elf,
    MachO64,
    Pe,
}

impl BinaryFormat {
    fn for_os(os: &str) -> Result<Self, UpdateError> {
        match os {
            "linux" => Ok(Self::Elf),
            "macos" => Ok(Self::MachO64),
            "windows" => Ok(Self::Pe),
            other => Err(UpdateError::UnsupportedArch(other.to_owned())),
        }
    }

    const fn magic(self) -> &'static [u8] {
        match self {
            Self::Elf => ELF_MAGIC,
            Self::MachO64 => MACHO64_MAGIC,
            Self::Pe => PE_MAGIC,
        }
    }

    const fn mismatch_error(self) -> UpdateError {
        match self {
            Self::Elf => UpdateError::NotElf,
            Self::MachO64 => UpdateError::NotMachO,
            Self::Pe => UpdateError::NotPe,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Options {
    pub current_version: String,
    pub os: String,
    pub arch: String,
    pub update_url: String,
    pub data_dir: PathBuf,
    pub bin_link: PathBuf,
    pub check_only: bool,
    pub target_version: Option<String>,
    pub force: bool,
}

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<ReleaseAsset>,
}

#[derive(Debug, Deserialize)]
struct ReleaseAsset {
    name: String,
    browser_download_url: String,
}

struct AssetUrls {
    checksums: String,
    checksums_sig: String,
    binary: String,
    binary_sig: String,
}

struct TempPathGuard {
    path: PathBuf,
    active: bool,
}

impl TempPathGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for TempPathGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = fs::remove_file(&self.path);
        }
    }
}

struct DirGuard {
    path: PathBuf,
    remove_if_created: bool,
}

impl Drop for DirGuard {
    fn drop(&mut self) {
        if self.remove_if_created {
            let _ = fs::remove_dir(&self.path);
        }
    }
}

/// Extracts update CLI options on top of `config`.
///
/// # Errors
///
/// Fails on missing option values or an invalid `--bin-link` or `--version`.
pub fn options_from_cli(
    line: &CommandLine,
    config: &Config,
    current_version: &str,
    os: &str,
    arch: &str,
) -> Result<Options, UpdateError> {
    if line.has_flag("version") {
        return Err(UpdateError::InvalidVersion(
            "--version requires a value (for example 0.2.0)".to_owned(),
        ));
    }
    let bin_link = match arg_value(line, "bin-link") {
        Some(raw) => config::validate_bin_link(raw)
            .map_err(|reason| UpdateError::Config(format!("bin-link: {reason}")))?,
        None => config.bin_link.clone(),
    };
    Ok(Options {
        current_version: current_version.to_owned(),
        os: os.to_owned(),
        arch: arch.to_owned(),
        update_url: config.update_url.clone(),
        data_dir: config.data_dir.clone(),
        bin_link,
        check_only: line.has_flag("check"),
        target_version: arg_value(line, "version").map(str::to_owned),
        force: line.has_flag("force"),
    })
}

fn arg_value<'a>(line: &'a CommandLine, key: &str) -> Option<&'a str> {
    line.args
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(key))
        .map(|(_, value)| value.as_str())
}

/// Runs the `update` command against `client` using the embedded key.
///
/// # Errors
///
/// Fails on network, verification, downgrade, or filesystem errors.
pub async fn run<T: Terminal>(
    client: &Client,
    options: &Options,
    terminal: &mut T,
) -> Result<(), UpdateError> {
    run_with_key(client, options, RELEASE_PUBLIC_KEY, terminal).await
}

/// Runs the `update` command with `public_key_b64` for release verification.
///
/// # Errors
///
/// Fails on network, verification, downgrade, or filesystem errors.
pub async fn run_with_key<T: Terminal>(
    client: &Client,
    options: &Options,
    public_key_b64: &str,
    terminal: &mut T,
) -> Result<(), UpdateError> {
    let format = BinaryFormat::for_os(&options.os)?;
    let asset = asset_name_for(&options.os, &options.arch)?;
    let current = SemVer::parse(&options.current_version)?;
    let (target, urls) = fetch_and_resolve(client, options, current, asset).await?;
    apply_or_check(
        client,
        options,
        (public_key_b64, asset, format),
        current,
        target,
        &urls,
        terminal,
    )
    .await
}

/// The version of the latest release when it is newer than the current one.
///
/// # Errors
///
/// Fails when the release cannot be read or has no binary for this machine.
pub async fn newer_version(
    client: &Client,
    options: &Options,
) -> Result<Option<String>, UpdateError> {
    let asset = asset_name_for(&options.os, &options.arch)?;
    let current = SemVer::parse(&options.current_version)?;
    // An older release is no failure, since nothing is installed.
    let options = Options {
        force: true,
        ..options.clone()
    };
    let (latest, _) = fetch_and_resolve(client, &options, current, asset).await?;
    Ok((latest > current).then(|| latest.to_string()))
}

/// The link that an update of `bin_link` replaces. When `bin_link` points to
/// the link in the versions directory of `data_dir`, that one is replaced,
/// because the service can write there. No other link is followed.
#[cfg(unix)]
#[must_use]
pub fn replaced_link(bin_link: &Path, data_dir: &Path) -> PathBuf {
    let own = data_dir.join(VERSIONS).join(BINARY);
    match fs::read_link(bin_link) {
        Ok(target) if target == own => own,
        _ => bin_link.to_path_buf(),
    }
}

/// Whether the link that an update of `bin_link` replaces points to the
/// binary of `version` in `data_dir`.
#[cfg(unix)]
#[must_use]
pub fn leads_to(bin_link: &Path, data_dir: &Path, version: &str) -> bool {
    let binary = data_dir.join(VERSIONS).join(version).join(BINARY);
    fs::read_link(replaced_link(bin_link, data_dir)).is_ok_and(|target| target == binary)
}

/// The link that an update of `bin_link` replaces: the directory of the
/// binary, which leads to the directory of a version.
#[cfg(windows)]
#[must_use]
pub fn replaced_link(bin_link: &Path, _data_dir: &Path) -> PathBuf {
    bin_link.parent().unwrap_or(bin_link).to_path_buf()
}

/// Whether `bin_link` is the binary of `version` in `data_dir`.
#[cfg(windows)]
#[must_use]
pub fn leads_to(bin_link: &Path, data_dir: &Path, version: &str) -> bool {
    let binary = data_dir.join(VERSIONS).join(version).join(BINARY);
    let ids = [bin_link, &binary].map(crate::files::file_id);
    matches!(ids, [Ok(linked), Ok(installed)] if linked == installed)
}

async fn fetch_and_resolve(
    client: &Client,
    options: &Options,
    current: SemVer,
    asset: &str,
) -> Result<(SemVer, AssetUrls), UpdateError> {
    let requested = options
        .target_version
        .as_deref()
        .map(SemVer::parse)
        .transpose()?;
    let url = metadata_url(&options.update_url, requested.as_ref());
    let release_bytes = fetch_bytes(client, &url, MAX_RELEASE_JSON_BYTES, true).await?;
    let release: Release = serde_json::from_slice(&release_bytes)?;
    resolve_release(&release, requested, current, asset, options.force)
}

#[allow(clippy::too_many_arguments)]
async fn apply_or_check<T: Terminal>(
    client: &Client,
    options: &Options,
    (public_key_b64, asset, format): (&str, &str, BinaryFormat),
    current: SemVer,
    target: SemVer,
    urls: &AssetUrls,
    terminal: &mut T,
) -> Result<(), UpdateError> {
    if options.check_only {
        return report_check(current, target, terminal);
    }
    if target == current && !options.force {
        terminal.write(&format!("Already on version {current}.\n"))?;
        return Ok(());
    }
    install_verified(
        client,
        options,
        (public_key_b64, asset, format),
        target,
        urls,
    )
    .await?;
    terminal.write(&format!(
        "Updated openrunner to {target} ({})\nA running service takes no new job, waits for its running jobs and restarts on this version.\n",
        options.bin_link.display()
    ))?;
    Ok(())
}

fn report_check<T: Terminal>(
    current: SemVer,
    target: SemVer,
    terminal: &mut T,
) -> Result<(), UpdateError> {
    if target == current {
        terminal.write(&format!("Already on version {current}.\n"))?;
    } else {
        terminal.write(&format!("Update available: {current} -> {target}\n"))?;
    }
    Ok(())
}

async fn verify_manifest_and_sig(
    client: &Client,
    public_key_b64: &str,
    asset: &str,
    urls: &AssetUrls,
) -> Result<(PublicKey, String, Signature), UpdateError> {
    let public_key = PublicKey::from_base64(public_key_b64)
        .map_err(|err| UpdateError::Signature(err.to_string()))?;
    let sums = fetch_bytes(client, &urls.checksums, MAX_SHA256SUMS_BYTES, false).await?;
    let sums_sig = fetch_bytes(client, &urls.checksums_sig, MAX_SIGNATURE_BYTES, false).await?;
    verify_bytes(&public_key, &sums, &sums_sig)?;
    let expected_sha = checksum_for(&sums, asset)?;
    let asset_sig_bytes = fetch_bytes(client, &urls.binary_sig, MAX_SIGNATURE_BYTES, false).await?;
    let asset_sig = parse_signature(&asset_sig_bytes)?;
    Ok((public_key, expected_sha, asset_sig))
}

async fn install_verified(
    client: &Client,
    options: &Options,
    (public_key_b64, asset, format): (&str, &str, BinaryFormat),
    target: SemVer,
    urls: &AssetUrls,
) -> Result<(), UpdateError> {
    let (public_key, expected_sha, asset_sig) =
        verify_manifest_and_sig(client, public_key_b64, asset, urls).await?;
    let link = replaced_link(&options.bin_link, &options.data_dir);
    ensure_link_not_dir(&link)?;
    let version_dir = options.data_dir.join(VERSIONS).join(target.to_string());
    let mut dir_guard = ensure_version_dir(&version_dir)?;
    let temp_bin = unique_temp_path(&version_dir, ".openrunner.tmp");
    let mut bin_guard = TempPathGuard::new(temp_bin.clone());

    let actual_sha = stream_and_verify(
        client,
        &urls.binary,
        &temp_bin,
        (&public_key, &asset_sig, format),
    )
    .await?;
    if actual_sha != expected_sha {
        return Err(UpdateError::ChecksumMismatch {
            asset: asset.to_owned(),
            expected: expected_sha,
            actual: actual_sha,
        });
    }

    ensure_link_not_dir(&link)?;
    let dest_bin = version_dir.join(BINARY);
    match fs::rename(&temp_bin, &dest_bin) {
        Ok(()) => bin_guard.disarm(),
        Err(_) if stays(&dest_bin, &expected_sha) => {}
        Err(source) => return Err(io_err(&dest_bin, source)),
    }
    dir_guard.remove_if_created = false;
    sync_dir(&version_dir)?;
    replace_symlink_atomic(&dest_bin, &link)
}

/// Whether the file `path`, which could not be replaced, is the one to install
/// already: it has the SHA-256 digest `sha`. Only Windows refuses to replace
/// the file of a program that runs.
fn stays(path: &Path, sha: &str) -> bool {
    cfg!(windows)
        && fs::read(path).is_ok_and(|bytes| hex_lower(digest(&SHA256, &bytes).as_ref()) == sha)
}

/// Maps `arch` to the Linux release binary asset name.
///
/// # Errors
///
/// Fails for architectures without Linux release binaries.
pub fn asset_name(arch: &str) -> Result<&'static str, UpdateError> {
    asset_name_for("linux", arch)
}

/// Maps `os` and `arch` to the release binary asset name.
///
/// # Errors
///
/// Fails for OS/architecture pairs without release binaries.
pub fn asset_name_for(os: &str, arch: &str) -> Result<&'static str, UpdateError> {
    match (os, arch) {
        ("linux", "x86_64") => Ok("openrunner-linux-x64"),
        ("linux", "aarch64") => Ok("openrunner-linux-arm64"),
        ("macos", "aarch64") => Ok("openrunner-darwin-arm64"),
        ("windows", "x86_64") => Ok("openrunner-windows-x64.exe"),
        ("windows", "aarch64") => Ok("openrunner-windows-arm64.exe"),
        (os, arch) => Err(UpdateError::UnsupportedArch(format!("{os}/{arch}"))),
    }
}

fn metadata_url(base: &str, requested: Option<&SemVer>) -> String {
    let base = base.trim_end_matches('/');
    match requested {
        Some(ver) => format!("{base}/tags/v{ver}"),
        None => format!("{base}/latest"),
    }
}

fn resolve_release(
    release: &Release,
    requested: Option<SemVer>,
    current: SemVer,
    asset: &str,
    force: bool,
) -> Result<(SemVer, AssetUrls), UpdateError> {
    let target = SemVer::parse(&release.tag_name)?;
    if let Some(expected) = requested
        && target != expected
    {
        return Err(UpdateError::TagMismatch {
            expected: format!("v{expected}"),
            actual: release.tag_name.clone(),
        });
    }
    if target < current && !force {
        return Err(UpdateError::Downgrade {
            current: current.to_string(),
            target: target.to_string(),
        });
    }
    let binary_sig = format!("{asset}.minisig");
    let urls = AssetUrls {
        checksums: find_asset_url(&release.assets, CHECKSUMS_ASSET)?,
        checksums_sig: find_asset_url(&release.assets, CHECKSUMS_SIG_ASSET)?,
        binary: find_asset_url(&release.assets, asset)?,
        binary_sig: find_asset_url(&release.assets, &binary_sig)?,
    };
    Ok((target, urls))
}

fn find_asset_url(assets: &[ReleaseAsset], name: &str) -> Result<String, UpdateError> {
    let found = assets
        .iter()
        .find(|item| item.name == name)
        .ok_or_else(|| UpdateError::MissingAsset(name.to_owned()))?;
    validate_https_url(&found.browser_download_url)?;
    Ok(found.browser_download_url.clone())
}

fn validate_https_url(raw: &str) -> Result<(), UpdateError> {
    let parsed = url::Url::parse(raw).map_err(|_| UpdateError::InvalidAssetUrl(raw.to_owned()))?;
    if parsed.scheme() != "https" || parsed.host_str().is_none() {
        return Err(UpdateError::InvalidAssetUrl(raw.to_owned()));
    }
    Ok(())
}

async fn send_get(
    client: &Client,
    url: &str,
    api_headers: bool,
) -> Result<reqwest::Response, UpdateError> {
    validate_https_url(url)?;
    let mut req = client.get(url);
    if api_headers {
        req = req.header("Accept", "application/vnd.github+json");
    }
    req.send().await.map_err(|source| UpdateError::Request {
        url: url.to_owned(),
        source,
    })
}

async fn fetch_bytes(
    client: &Client,
    url: &str,
    limit: usize,
    api_headers: bool,
) -> Result<Vec<u8>, UpdateError> {
    let response = send_get(client, url, api_headers).await?;
    Ok(http::success_body_within(response, limit).await?)
}

fn parse_signature(bytes: &[u8]) -> Result<Signature, UpdateError> {
    let text = std::str::from_utf8(bytes).map_err(|err| UpdateError::Signature(err.to_string()))?;
    Signature::decode(text).map_err(|err| UpdateError::Signature(err.to_string()))
}

fn verify_bytes(public_key: &PublicKey, data: &[u8], sig_bytes: &[u8]) -> Result<(), UpdateError> {
    let sig = parse_signature(sig_bytes)?;
    public_key
        .verify(data, &sig, false)
        .map_err(|err| UpdateError::Signature(err.to_string()))
}

/// Extracts the lower-case 64-character SHA-256 hex digest for `asset`.
///
/// # Errors
///
/// Fails when the file is invalid UTF-8, contains malformed lines, or omits `asset`.
pub fn checksum_for(sums: &[u8], asset: &str) -> Result<String, UpdateError> {
    let text = std::str::from_utf8(sums)
        .map_err(|_| UpdateError::InvalidChecksumLine("non-UTF-8 content".to_owned()))?;
    let mut matched: Option<String> = None;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let (hex, name) = parse_checksum_line(line)?;
        if name == asset || name == format!("./{asset}") {
            if let Some(prev) = &matched
                && prev != &hex
            {
                return Err(UpdateError::InvalidChecksumLine(line.to_owned()));
            }
            matched = Some(hex);
        }
    }
    matched.ok_or_else(|| UpdateError::MissingChecksum(asset.to_owned()))
}

fn parse_checksum_line(line: &str) -> Result<(String, &str), UpdateError> {
    let mut parts = line.splitn(2, char::is_whitespace);
    let (Some(digest), Some(rest)) = (parts.next(), parts.next()) else {
        return Err(UpdateError::InvalidChecksumLine(line.to_owned()));
    };
    let is_hex64 = digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit());
    if !is_hex64 {
        return Err(UpdateError::InvalidChecksumLine(line.to_owned()));
    }
    let name = rest
        .trim_start()
        .strip_prefix('*')
        .map_or(rest.trim_start(), |s| s);
    if name.is_empty() {
        return Err(UpdateError::InvalidChecksumLine(line.to_owned()));
    }
    Ok((digest.to_ascii_lowercase(), name))
}

async fn stream_and_verify(
    client: &Client,
    url: &str,
    dest: &Path,
    (public_key, sig, format): (&PublicKey, &Signature, BinaryFormat),
) -> Result<String, UpdateError> {
    let response = send_get(client, url, false).await?;
    let status = response.status();
    if !status.is_success() {
        let body = http::success_body_within(response, MAX_SHA256SUMS_BYTES).await?;
        let text = String::from_utf8_lossy(&body).into_owned();
        return Err(HttpError::Status {
            url: url.to_owned(),
            status,
            body: text,
        }
        .into());
    }
    write_verified_stream(response, url, dest, (public_key, sig, format)).await
}

async fn write_verified_stream(
    mut response: reqwest::Response,
    url: &str,
    dest: &Path,
    (public_key, sig, format): (&PublicKey, &Signature, BinaryFormat),
) -> Result<String, UpdateError> {
    let mut file = open_exec_temp(dest)?;
    let mut state = StreamState::new(public_key, sig, format)?;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|source| HttpError::Transport {
            url: url.to_owned(),
            source,
        })?
    {
        state.push_chunk(&chunk, &mut file, dest, url)?;
    }
    let digest = state.finish()?;
    sync_file(file, dest).await?;
    Ok(digest)
}

/// Waits until `file` is on the disk, beside the runtime: a service goes on
/// with its jobs meanwhile.
async fn sync_file(file: File, path: &Path) -> Result<(), UpdateError> {
    let synced = tokio::task::spawn_blocking(move || file.sync_all()).await;
    synced
        .map_err(io::Error::from)
        .flatten()
        .map_err(|e| io_err(path, e))
}

struct StreamState<'a> {
    hasher: Context,
    verifier: minisign_verify::StreamVerifier<'a>,
    total: usize,
    head: Vec<u8>,
    format: BinaryFormat,
}

impl<'a> StreamState<'a> {
    fn new(
        public_key: &'a PublicKey,
        sig: &'a Signature,
        format: BinaryFormat,
    ) -> Result<Self, UpdateError> {
        let verifier = public_key
            .verify_stream(sig)
            .map_err(|err| UpdateError::Signature(err.to_string()))?;
        Ok(Self {
            hasher: Context::new(&SHA256),
            verifier,
            total: 0,
            head: Vec::with_capacity(format.magic().len()),
            format,
        })
    }

    fn push_chunk(
        &mut self,
        chunk: &[u8],
        file: &mut File,
        dest: &Path,
        url: &str,
    ) -> Result<(), UpdateError> {
        self.total = self
            .total
            .checked_add(chunk.len())
            .filter(|&sum| sum <= MAX_BINARY_BYTES)
            .ok_or_else(|| HttpError::TooLarge {
                url: url.to_owned(),
                limit: MAX_BINARY_BYTES,
            })?;
        check_magic_prefix(&mut self.head, chunk, self.format)?;
        self.hasher.update(chunk);
        self.verifier.update(chunk);
        file.write_all(chunk).map_err(|e| io_err(dest, e))
    }

    fn finish(mut self) -> Result<String, UpdateError> {
        if self.head != self.format.magic() {
            return Err(self.format.mismatch_error());
        }
        self.verifier
            .finalize()
            .map_err(|err| UpdateError::Signature(err.to_string()))?;
        Ok(hex_lower(self.hasher.finish().as_ref()))
    }
}

fn check_magic_prefix(
    head: &mut Vec<u8>,
    chunk: &[u8],
    format: BinaryFormat,
) -> Result<(), UpdateError> {
    let magic = format.magic();
    if head.len() < magic.len() {
        let take = (magic.len() - head.len()).min(chunk.len());
        head.extend_from_slice(&chunk[..take]);
        if head.len() == magic.len() && head.as_slice() != magic {
            return Err(format.mismatch_error());
        }
    }
    Ok(())
}

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

fn open_exec_temp(path: &Path) -> Result<File, UpdateError> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, BINARY_MODE);
    options.open(path).map_err(|e| io_err(path, e))
}

/// Lets every user enter the directory of a version.
#[cfg(unix)]
fn open_to_all(version_dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(version_dir, fs::Permissions::from_mode(VERSION_DIR_MODE))
}

fn ensure_version_dir(version_dir: &Path) -> Result<DirGuard, UpdateError> {
    let existed = version_dir.exists();
    fs::create_dir_all(version_dir).map_err(|e| io_err(version_dir, e))?;
    #[cfg(unix)]
    open_to_all(version_dir).map_err(|e| io_err(version_dir, e))?;
    Ok(DirGuard {
        path: version_dir.to_path_buf(),
        remove_if_created: !existed,
    })
}

fn ensure_link_not_dir(bin_link: &Path) -> Result<(), UpdateError> {
    match fs::symlink_metadata(bin_link) {
        Ok(meta) if meta.file_type().is_dir() => {
            Err(UpdateError::LinkIsDirectory(bin_link.to_path_buf()))
        }
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io_err(bin_link, err)),
    }
}

fn replace_symlink_atomic(target: &Path, bin_link: &Path) -> Result<(), UpdateError> {
    ensure_link_not_dir(bin_link)?;
    let link_dir = bin_link.parent().ok_or_else(|| {
        io_err(
            bin_link,
            io::Error::new(io::ErrorKind::InvalidInput, "bin_link has no parent"),
        )
    })?;
    fs::create_dir_all(link_dir).map_err(|e| io_err(link_dir, e))?;
    link_to(target, bin_link, link_dir)?;
    sync_dir(link_dir)
}

/// Makes `link` in `dir` a link to the binary `target` in one step.
#[cfg(unix)]
fn link_to(target: &Path, link: &Path, dir: &Path) -> Result<(), UpdateError> {
    let temp_link = unique_temp_path(dir, ".openrunner.link.tmp");
    let mut guard = TempPathGuard::new(temp_link.clone());
    std::os::unix::fs::symlink(target, &temp_link).map_err(|e| io_err(&temp_link, e))?;
    fs::rename(&temp_link, link).map_err(|e| io_err(link, e))?;
    guard.disarm();
    Ok(())
}

/// Leads the directory `link` to the one of the binary `target` in one step.
#[cfg(windows)]
fn link_to(target: &Path, link: &Path, _dir: &Path) -> Result<(), UpdateError> {
    let version_dir = target.parent().unwrap_or(target);
    openrunner_windows::junction::point(link, version_dir).map_err(|e| io_err(link, e))
}

fn sync_dir(dir: &Path) -> Result<(), UpdateError> {
    crate::files::sync_dir(dir).map_err(|e| io_err(dir, e))
}

fn unique_temp_path(dir: &Path, prefix: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    dir.join(format!("{prefix}-{}-{seq}", std::process::id()))
}

fn io_err(path: &Path, source: io::Error) -> UpdateError {
    UpdateError::Io {
        path: path.to_path_buf(),
        source,
    }
}

#[cfg(test)]
#[path = "update_tests.rs"]
pub(crate) mod tests;
