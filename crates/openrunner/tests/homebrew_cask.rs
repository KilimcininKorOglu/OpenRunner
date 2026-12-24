//! Runs `deploy/homebrew/cask.sh` below a temporary home directory, with a fake
//! `launchctl` first on `PATH`.
#![cfg(target_os = "macos")]

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Logs each call except `print`, which tells whether the agent is loaded.
const LAUNCHCTL: &str = r#"#!/bin/sh
case "$1" in
    print) test -e "$HOME/loaded"; exit ;;
    bootstrap) : > "$HOME/loaded" ;;
    bootout) test -e "$HOME/loaded" || exit 3; rm "$HOME/loaded" ;;
esac
printf '%s\n' "$1" >> "$HOME/calls.log"
"#;

/// Runs the script as the child of a process whose command line names this
/// file and the command of the user.
const BREW: &str = "\"$CASK_DIR/cask.sh\" $CASK_ARGS\nexit $?\n";

const PLIST: &str = "Library/LaunchAgents/com.openrunner.agent.plist";
const LINK: &str = ".local/bin/openrunner";
const VERSIONS: &str = ".local/share/openrunner/versions";

struct Mac {
    home: tempfile::TempDir,
}

impl Mac {
    fn new() -> Self {
        let Ok(home) = tempfile::tempdir() else {
            panic!("create temp home");
        };
        let mac = Self { home };
        mac.write("fake/launchctl", LAUNCHCTL);
        mac.executable("fake/launchctl");
        mac.write("brew.rb", BREW);
        mac.write("calls.log", "");
        mac
    }

    fn path(&self, name: &str) -> PathBuf {
        self.home.path().join(name)
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.path(name);
        let made = path.parent().map(fs::create_dir_all);
        assert!(matches!(made, Some(Ok(()))), "{name}");
        assert!(fs::write(&path, text).is_ok(), "{name}");
    }

    fn executable(&self, name: &str) {
        let mode = fs::Permissions::from_mode(0o755);
        assert!(fs::set_permissions(self.path(name), mode).is_ok(), "{name}");
    }

    /// Puts the files of the archive of `version` into the cask directory.
    fn stage(&self, version: &str) {
        for name in ["homebrew/cask.sh", "install-macos.sh"] {
            let Some(file) = Path::new(name).file_name() else {
                panic!("{name}");
            };
            let target = format!("cask/{}", file.display());
            self.write(&target, &read(&deploy(name)));
            self.executable(&target);
        }
        self.write("cask/openrunner", version);
        self.executable("cask/openrunner");
    }

    /// Calls the script with `args` while the user runs `command`.
    fn brew(&self, command: &str, args: &str) -> Output {
        let Ok(search) = std::env::var("PATH") else {
            panic!("PATH is not set");
        };
        let output = Command::new("bash")
            .arg(self.path("brew.rb"))
            .args(command.split(' '))
            .env("HOME", self.home.path())
            .env("CASK_DIR", self.path("cask"))
            .env("CASK_ARGS", args)
            .env("PATH", format!("{}:{search}", self.path("fake").display()))
            .output();
        let Ok(output) = output else {
            panic!("run {command}");
        };
        output
    }

    fn install(&self, command: &str, version: &str) -> String {
        self.stage(version);
        let output = self.brew(command, &format!("install {version}"));
        assert!(output.status.success(), "{command}: {output:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn remove(&self, command: &str) {
        let output = self.brew(command, "remove");
        assert!(output.status.success(), "{command}: {output:?}");
    }

    /// The `launchctl` calls since the last look.
    fn calls(&self) -> Vec<String> {
        let calls = read(&self.path("calls.log"));
        self.write("calls.log", "");
        calls.lines().map(ToOwned::to_owned).collect()
    }

    fn assert_exists(&self, names: &[&str], expected: bool) {
        for name in names {
            let found = self.path(name).symlink_metadata().is_ok();
            assert_eq!(found, expected, "{name}");
        }
    }

    /// The inode of the installed program.
    fn inode(&self) -> u64 {
        let Ok(file) = fs::metadata(self.path(LINK)) else {
            panic!("no installed program");
        };
        file.ino()
    }
}

fn deploy(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../deploy")
        .join(name)
}

fn read(path: &Path) -> String {
    let Ok(text) = fs::read_to_string(path) else {
        panic!("read {}", path.display());
    };
    text
}

/// The first installation starts the service. An upgrade runs the removal of
/// the old version too, and must neither stop nor restart the service, so its
/// jobs go on and a stopped service stays stopped.
#[test]
fn only_the_first_install_touches_the_service() {
    for command in ["upgrade", "upgrade --cask openrunner", "reinstall x"] {
        let mac = Mac::new();
        mac.install("install --cask openrunner", "1.9.0");
        assert_eq!(read(&mac.path(LINK)), "1.9.0");
        assert_eq!(mac.calls(), ["bootstrap"]);

        mac.remove(command);
        mac.install(command, "1.10.0");
        assert_eq!(read(&mac.path(LINK)), "1.10.0", "{command}");
        assert_eq!(mac.calls(), Vec::<String>::new(), "{command}");
    }
}

/// `openrunner update` changes the version without the cask. An older cask does
/// not take that back, and the same version does not replace the file, because
/// the service restarts for a new file.
#[test]
fn an_upgrade_keeps_a_newer_and_the_same_version() {
    let mac = Mac::new();
    mac.install("install", "1.10.0");
    let before = mac.inode();
    let printed = mac.install("upgrade", "1.9.9");
    assert!(printed.contains("Keeping openrunner 1.10.0"), "{printed}");
    mac.install("upgrade", "1.10.0");
    assert_eq!(read(&mac.path(LINK)), "1.10.0");
    assert_eq!(mac.inode(), before);
}

/// The system holds back a service whose file has the quarantine mark.
#[test]
fn the_installed_program_has_no_quarantine_mark() {
    let mac = Mac::new();
    mac.stage("1.4.0");
    let mark = ["-w", "com.apple.quarantine", "0181;0;;"];
    let marked = Command::new("xattr")
        .args(mark)
        .arg(mac.path("cask/openrunner"))
        .status();
    assert!(marked.is_ok_and(|status| status.success()));
    assert!(mac.brew("install", "install 1.4.0").status.success());
    let Ok(left) = Command::new("xattr").arg(mac.path(LINK)).output() else {
        panic!("run xattr");
    };
    assert!(left.status.success(), "{left:?}");
    let names = String::from_utf8_lossy(&left.stdout).into_owned();
    assert!(!names.contains("com.apple.quarantine"), "{names}");
}

/// A removal stops the service and takes the program away. The registrations
/// and the settings stay for a later install, which starts the service again.
#[test]
fn a_removal_keeps_the_registrations_and_the_settings() {
    for command in ["uninstall openrunner", "uninstall --zap upgrade", "rm x"] {
        let mac = Mac::new();
        mac.install("install", "1.4.0");
        let registration = ".local/share/openrunner/registrations/a/.runner";
        mac.write(registration, "{}");
        mac.calls();
        mac.remove(command);
        assert_eq!(mac.calls(), ["bootout"], "{command}");
        mac.assert_exists(&[PLIST, LINK, VERSIONS], false);
        mac.assert_exists(&[registration, ".config/openrunner/config.toml"], true);
        mac.install("install", "1.4.0");
        assert_eq!(mac.calls(), ["bootstrap"], "{command}");
    }
}

/// A link to a program that the cask did not install stays.
#[test]
fn a_removal_keeps_a_link_to_another_program() {
    let mac = Mac::new();
    mac.stage("1.4.0");
    mac.write("other/openrunner", "other");
    mac.write(".local/bin/x", "");
    assert!(symlink(mac.path("other/openrunner"), mac.path(LINK)).is_ok());
    mac.remove("uninstall openrunner");
    assert_eq!(read(&mac.path(LINK)), "other");
}

/// An installation in other directories keeps its agent, because the agent of
/// the cask would not find its registrations.
#[test]
fn an_install_refuses_an_agent_with_other_directories() {
    let mac = Mac::new();
    let other = "<plist version=\"1.0\"><dict><key>EnvironmentVariables</key><dict>\
        <key>OPENRUNNER_CONFIG</key><string>/other/config.toml</string></dict></dict></plist>";
    mac.write(PLIST, other);
    mac.stage("1.4.0");
    let output = mac.brew("install", "install 1.4.0");
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(read(&mac.path(PLIST)), other);
    assert_eq!(mac.calls(), Vec::<String>::new());
    mac.assert_exists(&[LINK, VERSIONS, ".config/openrunner"], false);
}
