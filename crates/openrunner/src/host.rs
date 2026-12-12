//! What this host reports about itself in a configure.

#[cfg(not(target_os = "macos"))]
use std::fs;
use std::io;

use crate::config::Config;
use crate::configure::Host;

#[cfg(not(target_os = "macos"))]
const HOSTNAME_FILE: &str = "/proc/sys/kernel/hostname";
#[cfg(not(target_os = "macos"))]
const OSRELEASE_FILE: &str = "/proc/sys/kernel/osrelease";
/// The registration name when the host has none.
const DEFAULT_NAME: &str = "myrunner";

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("OpenRunner does not support {os}/{arch}")]
    UnsupportedTarget { os: String, arch: String },
    #[error("{path}: {source}")]
    Read {
        path: &'static str,
        source: io::Error,
    },
}

/// Returns the GitHub `(os, architecture)` labels for a Rust target pair.
///
/// # Errors
///
/// Fails on unsupported operating system or CPU architecture pairs.
pub fn target_labels(os: &str, arch: &str) -> Result<(&'static str, &'static str), HostError> {
    match (os, arch) {
        ("linux", "x86_64") => Ok(("Linux", "X64")),
        ("linux", "aarch64") => Ok(("Linux", "ARM64")),
        ("macos", "aarch64") => Ok(("macOS", "ARM64")),
        _ => Err(HostError::UnsupportedTarget {
            os: os.to_owned(),
            arch: arch.to_owned(),
        }),
    }
}

/// The host of this process.
///
/// # Errors
///
/// Fails on an unsupported target platform, and when a kernel value exists
/// but cannot be read.
pub fn detect(config: &Config) -> Result<Host, HostError> {
    let target_os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    let (os, architecture) = target_labels(target_os, arch)?;
    let (hostname, release) = kernel_facts()?;
    Ok(Host {
        default_name: machine_name(hostname.as_deref()),
        version: config.reported_version.clone(),
        os: os.to_owned(),
        os_description: os_description_for(target_os, release.as_deref()),
        architecture: architecture.to_owned(),
        label: config.label.clone(),
    })
}

#[cfg(not(target_os = "macos"))]
fn kernel_facts() -> Result<(Option<String>, Option<String>), HostError> {
    Ok((read(HOSTNAME_FILE)?, read(OSRELEASE_FILE)?))
}

#[cfg(target_os = "macos")]
#[expect(clippy::unnecessary_wraps, reason = "matches Linux fallible signature")]
fn kernel_facts() -> Result<(Option<String>, Option<String>), HostError> {
    let info = rustix::system::uname();
    let name = info.nodename().to_str().ok().map(str::to_owned);
    let release = info.release().to_str().ok().map(str::to_owned);
    Ok((name, release))
}

/// A kernel value; `None` where the kernel has no such file.
#[cfg(not(target_os = "macos"))]
fn read(path: &'static str) -> Result<Option<String>, HostError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(HostError::Read { path, source }),
    }
}

/// The host name up to its first dot, or `myrunner` when the host has no
/// name.
#[must_use]
pub fn machine_name(hostname: Option<&str>) -> String {
    let name = hostname
        .map(str::trim)
        .and_then(|name| name.split('.').next())
        .unwrap_or_default();
    if name.is_empty() {
        DEFAULT_NAME.to_owned()
    } else {
        name.to_owned()
    }
}

/// `<OS> <kernel release>`, or `<OS>` when the release cannot be read.
#[must_use]
pub fn os_description_for(target_os: &str, release: Option<&str>) -> String {
    let prefix = if target_os == "macos" {
        "Darwin"
    } else {
        "Linux"
    };
    match release.map(str::trim).filter(|release| !release.is_empty()) {
        Some(release) => format!("{prefix} {release}"),
        None => prefix.to_owned(),
    }
}

/// `Linux <kernel release>`, or `Linux` when the release cannot be read.
#[must_use]
pub fn os_description(release: Option<&str>) -> String {
    os_description_for("linux", release)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_runner_name_is_the_host_name_up_to_its_first_dot() {
        assert_eq!(machine_name(Some("build-01.example.com\n")), "build-01");
        assert_eq!(machine_name(Some("build-01\n")), "build-01");
    }

    #[test]
    fn a_host_without_a_name_gives_myrunner() {
        assert_eq!(machine_name(None), "myrunner");
        assert_eq!(machine_name(Some("\n")), "myrunner");
        assert_eq!(machine_name(Some(".example.com")), "myrunner");
    }

    #[test]
    fn the_os_description_names_the_kernel_release() {
        assert_eq!(
            os_description(Some("6.1.0-example\n")),
            "Linux 6.1.0-example"
        );
        assert_eq!(os_description(Some(" \n")), "Linux");
        assert_eq!(os_description(None), "Linux");
        assert_eq!(
            os_description_for("macos", Some("24.3.0\n")),
            "Darwin 24.3.0"
        );
        assert_eq!(os_description_for("macos", Some(" \n")), "Darwin");
        assert_eq!(os_description_for("macos", None), "Darwin");
    }

    #[test]
    fn target_labels_accept_supported_targets_and_refuse_others() {
        assert_eq!(
            target_labels("linux", "x86_64").ok(),
            Some(("Linux", "X64"))
        );
        assert_eq!(
            target_labels("linux", "aarch64").ok(),
            Some(("Linux", "ARM64"))
        );
        assert_eq!(
            target_labels("macos", "aarch64").ok(),
            Some(("macOS", "ARM64"))
        );
        assert!(matches!(
            target_labels("macos", "x86_64"),
            Err(HostError::UnsupportedTarget { ref os, ref arch }) if os == "macos" && arch == "x86_64"
        ));
        assert!(matches!(
            target_labels("windows", "x86_64"),
            Err(HostError::UnsupportedTarget { .. })
        ));
    }
}
