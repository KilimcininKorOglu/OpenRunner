//! What this host reports about itself in a configure.

use std::fs;
use std::io;

use openrunner_protocol::pipelines::architecture_label;

use crate::config::Config;
use crate::configure::Host;

const HOSTNAME_FILE: &str = "/proc/sys/kernel/hostname";
const OSRELEASE_FILE: &str = "/proc/sys/kernel/osrelease";
/// The runner name when the host has none (`CommandSettings.cs:233`).
const DEFAULT_NAME: &str = "myrunner";

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("OpenRunner does not support the {0} architecture")]
    Architecture(&'static str),
    #[error("{path}: {source}")]
    Read {
        path: &'static str,
        source: io::Error,
    },
}

/// The host of this process.
///
/// # Errors
///
/// Fails on an architecture without a GitHub architecture label, and when a
/// kernel value exists but cannot be read.
pub fn detect(config: &Config) -> Result<Host, HostError> {
    let arch = std::env::consts::ARCH;
    let architecture = architecture_label(arch).ok_or(HostError::Architecture(arch))?;
    Ok(Host {
        default_name: machine_name(read(HOSTNAME_FILE)?.as_deref()),
        version: config.reported_version.clone(),
        os_description: os_description(read(OSRELEASE_FILE)?.as_deref()),
        architecture: architecture.to_owned(),
        label: config.label.clone(),
    })
}

/// A kernel value; `None` where the kernel has no such file.
fn read(path: &'static str) -> Result<Option<String>, HostError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(HostError::Read { path, source }),
    }
}

/// `Environment.MachineName ?? "myrunner"`: the host name up to its first
/// dot (`Environment.Unix.cs:17-23` of the .NET runtime), or `myrunner`
/// when the host has no name.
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

/// `Linux <kernel release>`, or `Linux` when the release cannot be read.
#[must_use]
pub fn os_description(release: Option<&str>) -> String {
    match release.map(str::trim).filter(|release| !release.is_empty()) {
        Some(release) => format!("Linux {release}"),
        None => "Linux".to_owned(),
    }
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
    }
}
