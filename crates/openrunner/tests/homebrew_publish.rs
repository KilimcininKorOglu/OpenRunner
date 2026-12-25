//! Runs `deploy/homebrew/publish.sh` against a local copy of a tap.
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// SHA-256 of the three bytes `abc` (FIPS 180-2, appendix B.1).
const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

struct Tap {
    root: tempfile::TempDir,
}

impl Tap {
    /// An empty tap and an archive with the content `abc`.
    fn new() -> Self {
        let Ok(root) = tempfile::tempdir() else {
            panic!("create temp root");
        };
        let tap = Self { root };
        assert!(fs::write(tap.path("archive"), "abc").is_ok());
        tap.git(&["init", "--quiet", "--bare", "--initial-branch=main"]);
        tap
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    /// Runs git on the tap without the settings of this machine.
    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(args)
            .env("GIT_DIR", self.path("tap.git"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output();
        let Ok(output) = output else {
            panic!("run git {args:?}");
        };
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn publish(&self, version: &str) -> Output {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/homebrew/publish.sh");
        let output = Command::new("bash")
            .arg(script)
            .arg(version)
            .arg(self.path("archive"))
            .arg(self.path("tap.git"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output();
        let Ok(output) = output else {
            panic!("run publish.sh");
        };
        output
    }

    fn subjects(&self) -> String {
        self.git(&["log", "--format=%s", "main"])
    }

    fn cask(&self) -> String {
        self.git(&["show", "main:Casks/openrunner.rb"])
    }
}

/// A release puts its version and the checksum of its archive into the tap. A
/// repeated release job changes nothing.
#[test]
fn each_version_reaches_the_tap_once() {
    let tap = Tap::new();
    for version in ["1.9.0", "1.10.0", "1.10.0"] {
        let output = tap.publish(version);
        assert!(output.status.success(), "{version}: {output:?}");
    }
    assert_eq!(tap.subjects(), "openrunner 1.10.0\nopenrunner 1.9.0\n");
    let cask = tap.cask();
    assert!(cask.contains("version \"1.10.0\"\n"), "{cask}");
    assert!(cask.contains(&format!("sha256 \"{ABC}\"\n")), "{cask}");
    assert!(!cask.contains('@'), "{cask}");
}

/// A repeated job of an old release does not take a newer version back, and a
/// text that is no version does not reach the cask.
#[test]
fn an_older_or_invalid_version_leaves_the_tap_alone() {
    let tap = Tap::new();
    assert!(tap.publish("1.10.0").status.success());
    let before = tap.cask();
    for version in ["1.9.0", "", "1.11", "1.11.0\"\n  system \"id"] {
        assert!(!tap.publish(version).status.success(), "{version:?}");
        assert_eq!(tap.cask(), before, "{version:?}");
        assert_eq!(tap.subjects(), "openrunner 1.10.0\n", "{version:?}");
    }
}
