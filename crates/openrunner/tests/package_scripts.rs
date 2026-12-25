//! Runs the scripts of the Linux packages in `deploy/package/` below a
//! temporary root, with a fake `systemctl` first on `PATH`.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Logs each call. `is-enabled` answers that the service is on.
const SYSTEMCTL: &str = "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$FAKE_LOG\"\n";

/// The arguments of an upgrade in a `.deb` and in an `.rpm`.
const UPGRADES: [&[&str]; 2] = [&["upgrade", "1.4.0"], &["1"]];

/// The sudoers rule that `install.sh --host-sudo` writes.
const RULE: &str = "openrunner ALL=(ALL) NOPASSWD: ALL\n";

/// The root directory of one machine with the files of the package on it.
struct Machine {
    root: tempfile::TempDir,
}

impl Machine {
    /// A machine with systemd and the unpacked package of `version`.
    fn new(version: &str) -> Self {
        let Ok(root) = tempfile::tempdir() else {
            panic!("create temp root");
        };
        let machine = Self { root };
        machine.dir("run/systemd/system");
        machine.write("fake/systemctl", SYSTEMCTL);
        machine.executable("fake/systemctl");
        machine.write("calls.log", "");
        let install = read(&deploy("install.sh"));
        machine.write("usr/lib/openrunner/install.sh", &install);
        machine.executable("usr/lib/openrunner/install.sh");
        let unit = read(&deploy("openrunner.service"));
        machine.write("usr/lib/systemd/system/openrunner.service", &unit);
        machine.write("usr/lib/openrunner/openrunner.service", &unit);
        machine.unpack(version);
        machine
    }

    /// Puts the program of `version` where the package has it.
    fn unpack(&self, version: &str) {
        self.write("usr/lib/openrunner/version", &format!("{version}\n"));
        self.write("usr/lib/openrunner/openrunner", version);
        self.executable("usr/lib/openrunner/openrunner");
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn dir(&self, name: &str) {
        assert!(fs::create_dir_all(self.path(name)).is_ok(), "{name}");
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

    fn link(&self) -> PathBuf {
        self.path("usr/local/bin/openrunner")
    }

    /// Runs `script` with `args` and returns what it printed.
    fn run(&self, script: &str, args: &[&str]) -> String {
        let Ok(search) = std::env::var("PATH") else {
            panic!("PATH is not set");
        };
        let output = Command::new("sh")
            .arg(deploy("package").join(script))
            .args(args)
            .env("PATH", format!("{}:{search}", self.path("fake").display()))
            .env("FAKE_LOG", self.path("calls.log"))
            .env("DPKG_ROOT", self.root.path())
            .output();
        let Ok(output) = output else {
            panic!("run {script}");
        };
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{script} {args:?}: {error}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// The `systemctl` calls since the last look.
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

/// The first install turns the service on. A later one neither starts nor
/// restarts it, so its jobs go on and a stopped service stays stopped.
#[test]
fn only_the_first_install_starts_the_service() {
    let machine = Machine::new("1.4.0");
    machine.run("postinstall.sh", &["configure", ""]);
    assert_eq!(read(&machine.link()), "1.4.0");
    let first = ["daemon-reload", "enable openrunner", "start openrunner"];
    assert_eq!(machine.calls(), first);

    machine.unpack("1.10.0");
    machine.run("postinstall.sh", &["2"]);
    assert_eq!(read(&machine.link()), "1.10.0");
    assert_eq!(machine.calls(), ["daemon-reload"]);
}

/// `openrunner update` changes the version without the package, and an older
/// package does not take that back.
#[test]
fn a_package_never_replaces_a_newer_version() {
    let machine = Machine::new("1.10.0");
    machine.run("postinstall.sh", &["configure", ""]);
    machine.unpack("1.9.9");
    let printed = machine.run("postinstall.sh", &["configure", "1.9.8"]);
    assert_eq!(read(&machine.link()), "1.10.0");
    assert!(printed.contains("Keeping openrunner 1.10.0"), "{printed}");
}

/// The settings page writes `config.toml`, so an upgrade keeps it.
#[test]
fn an_upgrade_keeps_the_settings() {
    let machine = Machine::new("1.4.0");
    machine.run("postinstall.sh", &["1"]);
    machine.write("etc/openrunner/config.toml", "label = \"mine\"\n");
    machine.unpack("1.5.0");
    machine.run("postinstall.sh", &["2"]);
    let config = read(&machine.path("etc/openrunner/config.toml"));
    assert_eq!(config, "label = \"mine\"\n");
}

/// A machine without a running systemd, such as a container, gets the program
/// and no start.
#[test]
fn an_install_without_a_running_systemd_starts_nothing() {
    let machine = Machine::new("1.4.0");
    assert!(fs::remove_dir(machine.path("run/systemd/system")).is_ok());
    machine.run("postinstall.sh", &["configure", ""]);
    assert_eq!(read(&machine.link()), "1.4.0");
    assert_eq!(machine.calls(), ["enable openrunner"]);
}

/// The unit that `install.sh` wrote hides the one of the package. It goes when
/// both are the same, and a changed one stays.
#[test]
fn only_an_unchanged_local_unit_goes() {
    let local = "etc/systemd/system/openrunner.service";
    let shipped = read(&deploy("openrunner.service"));
    let changed = format!("{shipped}# changed\n");
    for (text, stays) in [(&shipped, false), (&changed, true)] {
        let machine = Machine::new("1.4.0");
        machine.write(local, text);
        let printed = machine.run("postinstall.sh", &["1"]);
        machine.assert_exists(&[local], stays);
        assert_eq!(printed.contains("Keeping"), stays, "{printed}");
    }
}

/// An upgrade runs the removal scripts of the old package too.
#[test]
fn an_upgrade_removes_and_stops_nothing() {
    for args in UPGRADES {
        let machine = Machine::new("1.4.0");
        machine.run("postinstall.sh", &["1"]);
        machine.calls();
        machine.run("preremove.sh", args);
        machine.run("postremove.sh", args);
        assert_eq!(read(&machine.link()), "1.4.0", "{args:?}");
        assert_eq!(machine.calls(), Vec::<String>::new(), "{args:?}");
    }
}

/// A removal stops the service and takes the program away. The registrations
/// and the settings stay for a later install, which starts the service again.
#[test]
fn a_removal_keeps_the_registrations_and_the_settings() {
    for argument in ["remove", "0"] {
        let machine = Machine::new("1.4.0");
        machine.run("postinstall.sh", &["1"]);
        machine.write("var/lib/openrunner/registrations/a/.runner", "{}");
        machine.calls();
        machine.run("preremove.sh", &[argument]);
        assert_eq!(machine.calls(), ["stop openrunner", "disable openrunner"]);
        machine.run("postremove.sh", &[argument]);
        machine.assert_exists(
            &["usr/local/bin/openrunner", "var/lib/openrunner/versions"],
            false,
        );
        let kept = [
            "var/lib/openrunner/registrations/a/.runner",
            "etc/openrunner/config.toml",
        ];
        machine.assert_exists(&kept, true);
        machine.calls();
        machine.run("postinstall.sh", &["configure", "1.4.0"]);
        assert!(machine.calls().contains(&"start openrunner".to_owned()));
    }
}

/// A link to a program that the package did not install stays.
#[test]
fn a_removal_keeps_a_link_to_another_program() {
    let machine = Machine::new("1.4.0");
    machine.write("opt/openrunner", "other");
    machine.dir("usr/local/bin");
    assert!(symlink(machine.path("opt/openrunner"), machine.link()).is_ok());
    machine.run("postremove.sh", &["remove"]);
    assert_eq!(read(&machine.link()), "other");
}

/// A purge also takes the registrations, the settings and the rights that
/// `install.sh --host-sudo` gave. A sudoers file with other rules stays.
#[test]
fn a_purge_removes_the_data_and_the_sudo_rule() {
    let gone = [
        "var/lib/openrunner",
        "etc/openrunner",
        "etc/systemd/system/openrunner.service.d",
    ];
    let other = format!("{RULE}other ALL=(ALL) ALL\n");
    for (rule, stays) in [(RULE, false), (other.as_str(), true)] {
        let machine = Machine::new("1.4.0");
        machine.run("postinstall.sh", &["configure", ""]);
        machine.write("etc/sudoers.d/openrunner", rule);
        let dropin = "etc/systemd/system/openrunner.service.d/host-sudo.conf";
        machine.write(dropin, "[Service]\n");
        machine.run("postremove.sh", &["remove"]);
        machine.run("postremove.sh", &["purge"]);
        machine.assert_exists(&gone, false);
        machine.assert_exists(&["etc/sudoers.d/openrunner"], stays);
        machine.assert_exists(&["var/lib", "etc/sudoers.d"], true);
    }
}
