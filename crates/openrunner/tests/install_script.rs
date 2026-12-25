//! Runs `deploy/install.sh` in temporary directories, with fake `systemctl`
//! and `visudo` programs first on `PATH`, and `deploy/install-macos.sh` with
//! a fake `launchctl`.
#![cfg(unix)]

use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The drop-in the `--host-sudo` option installs: the six unit settings that
/// block sudo turned off, `PrivateTmp` and `ProtectControlGroups` kept.
const DROPIN: &str = "[Service]\nNoNewPrivileges=false\nProtectSystem=false\nProtectHome=false\nProtectKernelTunables=false\nLockPersonality=false\nRestrictRealtime=false\n";

/// The sudoers rule the `--host-sudo` option installs.
const RULE: &str = "openrunner ALL=(ALL) NOPASSWD: ALL\n";

/// Logs each call and whether the drop-in exists at that moment.
const SYSTEMCTL: &str = "#!/bin/sh\nif [ -f \"$FAKE_DROPIN\" ]; then state=present; else state=absent; fi\nprintf 'systemctl %s dropin=%s\\n' \"$*\" \"$state\" >> \"$FAKE_LOG\"\n";

/// Logs each call, keeps the text it checks and exits with the given code.
const VISUDO: &str = "#!/bin/sh\nprintf 'visudo %s\\n' \"$*\" >> \"$FAKE_LOG\"\ncat > \"$FAKE_VISUDO_INPUT\"\nexit \"$FAKE_VISUDO_CODE\"\n";

/// Logs each call. A removed agent is still there for the next two looks at
/// it, and until it is gone the same agent cannot be loaded.
const LAUNCHCTL: &str = "#!/bin/sh\nprintf 'launchctl %s\\n' \"$1\" >> \"$FAKE_LOG\"\nleft=$(cat \"$FAKE_AGENT\" 2>/dev/null || echo 0)\ncase \"$1\" in\nbootout) echo 2 > \"$FAKE_AGENT\" ;;\nprint) [ \"$left\" -gt 0 ] || exit 113; echo $((left - 1)) > \"$FAKE_AGENT\" ;;\nbootstrap) [ \"$left\" -eq 0 ] || exit 5 ;;\nesac\n";

/// One install target: every directory the script writes, the fake programs
/// and their call log under one temporary root.
struct Target {
    root: tempfile::TempDir,
}

impl Target {
    fn new() -> Self {
        let Ok(root) = tempfile::tempdir() else {
            panic!("create temp root");
        };
        let target = Self { root };
        assert!(fs::create_dir(target.path("fake")).is_ok());
        assert!(fs::create_dir(target.path("sudoers")).is_ok());
        assert!(fs::write(target.path("calls.log"), "").is_ok());
        target.program("fake/systemctl", SYSTEMCTL);
        target.program("fake/visudo", VISUDO);
        target.program("fake/launchctl", LAUNCHCTL);
        target.program("openrunner-bin", "#!/bin/sh\n");
        target
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn program(&self, name: &str, text: &str) {
        let path = self.path(name);
        assert!(fs::write(&path, text).is_ok());
        assert!(fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).is_ok());
    }

    fn dropin(&self) -> PathBuf {
        self.path("unit/openrunner.service.d/host-sudo.conf")
    }

    fn rule(&self) -> PathBuf {
        self.path("sudoers/openrunner")
    }

    fn calls(&self) -> String {
        read(&self.path("calls.log"))
    }

    /// Runs the script with the paths of this target, `extra` options and
    /// `visudo` exiting with `visudo_code`.
    fn run(&self, extra: &[&str], visudo_code: i32) -> Output {
        self.run_with_sudoers(self.path("sudoers").as_os_str(), extra, visudo_code)
    }

    fn run_with_sudoers(&self, sudoers: &OsStr, extra: &[&str], visudo_code: i32) -> Output {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/install.sh");
        let Ok(search) = std::env::var("PATH") else {
            panic!("PATH is not set");
        };
        let output = Command::new("bash")
            .arg(script)
            .arg("--binary")
            .arg(self.path("openrunner-bin"))
            .arg("--config-dir")
            .arg(self.path("etc"))
            .arg("--data-dir")
            .arg(self.path("data"))
            .arg("--bin-link")
            .arg(self.path("links/openrunner"))
            .arg("--unit-dir")
            .arg(self.path("unit"))
            .arg("--sudoers-dir")
            .arg(sudoers)
            .arg("--no-user")
            .args(extra)
            .current_dir(self.root.path())
            .env("PATH", format!("{}:{search}", self.path("fake").display()))
            .env("FAKE_LOG", self.path("calls.log"))
            .env("FAKE_DROPIN", self.dropin())
            .env("FAKE_VISUDO_INPUT", self.path("visudo.input"))
            .env("FAKE_VISUDO_CODE", visudo_code.to_string())
            .output();
        let Ok(output) = output else {
            panic!("run install.sh");
        };
        output
    }

    /// Installs the macOS agent `agent` with the paths of this target.
    fn run_macos(&self) -> Output {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/install-macos.sh");
        let Ok(search) = std::env::var("PATH") else {
            panic!("PATH is not set");
        };
        let output = Command::new("bash")
            .arg(script)
            .args(["--apply", "--label", "agent"])
            .arg("--binary")
            .arg(self.path("openrunner-bin"))
            .arg("--config-dir")
            .arg(self.path("etc"))
            .arg("--data-dir")
            .arg(self.path("data"))
            .arg("--bin-link")
            .arg(self.path("links/openrunner"))
            .arg("--agent-dir")
            .arg(self.path("agents"))
            .arg("--log-dir")
            .arg(self.path("logs"))
            .env("PATH", format!("{}:{search}", self.path("fake").display()))
            .env("FAKE_LOG", self.path("calls.log"))
            .env("FAKE_AGENT", self.path("agent.left"))
            .output();
        let Ok(output) = output else {
            panic!("run install-macos.sh");
        };
        output
    }

    /// The script wrote no file and no directory of the install.
    fn assert_nothing_written(&self) {
        for name in ["etc", "data", "links", "unit"] {
            assert!(!self.path(name).exists(), "{name} was written");
        }
        assert!(!self.rule().exists());
        assert_eq!(temp_entries(&self.path("sudoers")), Vec::<String>::new());
    }
}

fn read(path: &Path) -> String {
    let Ok(text) = fs::read_to_string(path) else {
        panic!("read {}", path.display());
    };
    text
}

fn mode(path: &Path) -> u32 {
    let Ok(meta) = fs::metadata(path) else {
        panic!("stat {}", path.display());
    };
    meta.permissions().mode() & 0o7777
}

/// The inode, mode and text of `path`: a rewrite through a new file changes
/// the inode even when the text stays the same.
fn identity(path: &Path) -> (u64, u32, String) {
    let Ok(meta) = fs::metadata(path) else {
        panic!("stat {}", path.display());
    };
    (meta.ino(), mode(path), read(path))
}

/// The temporary files the script left in `dir`.
fn temp_entries(dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        panic!("list {}", dir.display());
    };
    let mut names = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            panic!("read an entry of {}", dir.display());
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(".tmp.") {
            names.push(name);
        }
    }
    names
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// With the option, the rule passes the check before any write, both files
/// get their text and mode, and the drop-in is in place when systemd reloads
/// its units.
#[test]
fn host_sudo_installs_the_checked_rule_and_the_dropin_before_the_reload() {
    let target = Target::new();
    let output = target.run(&["--apply", "--host-sudo"], 0);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(read(&target.dropin()), DROPIN);
    assert_eq!(mode(&target.dropin()), 0o644);
    assert_eq!(read(&target.rule()), RULE);
    assert_eq!(mode(&target.rule()), 0o440);
    assert_eq!(read(&target.path("visudo.input")), RULE);
    assert_eq!(
        target.calls(),
        "visudo -cf -\nsystemctl daemon-reload dropin=present\n"
    );
    assert_eq!(temp_entries(&target.path("sudoers")), Vec::<String>::new());
    assert_eq!(
        temp_entries(&target.path("unit/openrunner.service.d")),
        Vec::<String>::new()
    );
}

/// A later install without the option, such as a version upgrade, leaves
/// both files as they are.
#[test]
fn a_later_install_without_the_option_keeps_both_files() {
    let target = Target::new();
    let first = target.run(&["--apply", "--host-sudo"], 0);
    assert!(first.status.success(), "{}", stderr(&first));
    let before = [identity(&target.dropin()), identity(&target.rule())];
    let second = target.run(&["--apply"], 0);
    assert!(second.status.success(), "{}", stderr(&second));
    assert_eq!(
        [identity(&target.dropin()), identity(&target.rule())],
        before
    );
}

#[test]
fn a_rule_visudo_rejects_stops_the_install_before_any_write() {
    let target = Target::new();
    let output = target.run(&["--apply", "--host-sudo"], 1);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("error: visudo rejected the sudoers rule"),
        "{}",
        stderr(&output)
    );
    target.assert_nothing_written();
    assert_eq!(target.calls(), "visudo -cf -\n");
}

/// sudo reads no rule from a directory that does not exist, so the install
/// stops before it writes anything.
#[test]
fn a_missing_sudoers_directory_stops_the_install_before_any_write() {
    let target = Target::new();
    let missing = target.path("missing");
    let output = target.run_with_sudoers(missing.as_os_str(), &["--apply", "--host-sudo"], 0);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("error: sudoers include directory does not exist"),
        "{}",
        stderr(&output)
    );
    target.assert_nothing_written();
    assert!(!missing.exists());
    assert_eq!(target.calls(), "");
}

/// An empty, relative or root sudoers directory is refused before any write;
/// the relative name exists in the working directory of the run.
#[test]
fn an_empty_relative_or_root_sudoers_directory_is_refused() {
    let cases = [
        ("", "error: --sudoers-dir requires a non-empty value"),
        (
            "sudoers",
            "error: sudoers-dir must be a non-root absolute path: sudoers",
        ),
        (
            "/",
            "error: sudoers-dir must be a non-root absolute path: /",
        ),
    ];
    for (value, message) in cases {
        let target = Target::new();
        let output = target.run_with_sudoers(OsStr::new(value), &["--apply", "--host-sudo"], 0);
        assert!(!output.status.success(), "{value:?} was accepted");
        assert!(stderr(&output).contains(message), "{}", stderr(&output));
        target.assert_nothing_written();
        assert_eq!(target.calls(), "");
    }
}

#[test]
fn a_dry_run_with_the_option_lists_both_files_and_writes_nothing() {
    let target = Target::new();
    let output = target.run(&["--host-sudo"], 0);
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    let dropin = format!(
        "[dry-run] write {} (mode 0644)\n",
        target.dropin().display()
    );
    let rule = format!("[dry-run] write {} (mode 0440)\n", target.rule().display());
    assert!(text.contains(&dropin), "{text}");
    assert!(text.contains(&rule), "{text}");
    target.assert_nothing_written();
    assert_eq!(target.calls(), "");
}

/// Without systemd there is no unit to change, so only the rule is written.
#[test]
fn without_systemd_the_option_writes_only_the_rule() {
    let target = Target::new();
    let output = target.run(&["--apply", "--host-sudo", "--no-systemd"], 0);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(read(&target.rule()), RULE);
    assert!(!target.path("unit").exists());
    assert_eq!(target.calls(), "visudo -cf -\n");
}

/// A running service keeps the sandbox it was started with, so the script
/// tells when it changed the unit, and only then.
#[test]
fn a_changed_unit_asks_for_a_restart_of_the_service() {
    const NOTE: &str = "systemctl restart openrunner";
    let target = Target::new();
    let first = target.run(&["--apply"], 0);
    assert!(first.status.success(), "{}", stderr(&first));
    assert!(!stdout(&first).contains(NOTE), "{}", stdout(&first));
    let same = target.run(&["--apply"], 0);
    assert!(same.status.success(), "{}", stderr(&same));
    assert!(!stdout(&same).contains(NOTE), "{}", stdout(&same));

    let unit = target.path("unit/openrunner.service");
    let shipped = read(&unit);
    assert!(fs::write(&unit, "[Service]\nReadWritePaths=/var/lib/openrunner\n").is_ok());
    let changed = target.run(&["--apply"], 0);
    assert!(changed.status.success(), "{}", stderr(&changed));
    assert!(stdout(&changed).contains(NOTE), "{}", stdout(&changed));
    assert_eq!(read(&unit), shipped);
}

fn points_to(link: &Path) -> PathBuf {
    let Ok(target) = fs::read_link(link) else {
        panic!("{} is no link", link.display());
    };
    target
}

/// The service can replace only what is in its data directory, so the link
/// that users call points to a link there. An older install links straight
/// to its version, and a new run changes that.
#[test]
fn the_link_leads_through_one_that_the_service_can_replace() {
    let target = Target::new();
    let (link, own) = (
        target.path("links/openrunner"),
        target.path("data/versions/openrunner"),
    );
    let old = target.path("data/versions/0.0.1/openrunner");
    assert!(fs::create_dir(target.path("links")).is_ok());
    assert!(std::os::unix::fs::symlink(&old, &link).is_ok());
    for version in ["0.0.2", "0.0.3"] {
        let output = target.run(&["--apply", "--version", version], 0);
        assert!(output.status.success(), "{}", stderr(&output));
        assert_eq!(points_to(&link), own, "{version}");
        let installed = target.path(&format!("data/versions/{version}/openrunner"));
        assert_eq!(points_to(&own), installed);
        assert_eq!(read(&link), "#!/bin/sh\n");
    }
}

/// A version of this name would take the place of that link.
#[test]
fn a_version_with_the_name_of_the_link_is_refused_before_any_write() {
    let target = Target::new();
    let output = target.run(&["--apply", "--version", "openrunner"], 0);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("version"), "{}", stderr(&output));
    target.assert_nothing_written();
}

/// The removal of an agent returns while its process still ends, and a load
/// of the same agent fails until then.
#[test]
fn a_new_macos_agent_waits_for_the_end_of_the_old_one() {
    let target = Target::new();
    let output = target.run_macos();
    assert!(
        output.status.success(),
        "{} {}",
        target.calls(),
        stderr(&output)
    );
    assert!(
        target.calls().ends_with("launchctl bootstrap\n"),
        "{}",
        target.calls()
    );
}

/// The system throttles the processor and the disk of a background agent, and
/// the jobs inherit that. An interactive agent has no such limit.
#[test]
fn the_macos_agent_and_its_jobs_are_not_throttled() {
    let target = Target::new();
    let output = target.run_macos();
    assert!(output.status.success(), "{}", stderr(&output));
    let plist = read(&target.path("agents/agent.plist"));
    let Some((_, value)) = plist.split_once("<key>ProcessType</key>") else {
        panic!("no process type: {plist}");
    };
    assert!(
        value
            .trim_start()
            .starts_with("<string>Interactive</string>"),
        "{value}"
    );
}

#[test]
fn an_install_without_the_option_writes_neither_file() {
    let target = Target::new();
    let output = target.run(&["--apply"], 0);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(target.path("unit/openrunner.service").exists());
    assert!(!target.dropin().exists());
    assert!(!target.rule().exists());
    assert_eq!(target.calls(), "systemctl daemon-reload dropin=absent\n");
}
