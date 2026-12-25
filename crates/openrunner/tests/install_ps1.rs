//! Runs `deploy/install.ps1` without its service part in a directory of its
//! own and checks what it makes and what it refuses.
#![cfg(windows)]
#![cfg(test)]

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use openrunner_windows::identity;
use openrunner_windows::readers::Grant;
use openrunner_windows::security::grants;
use openrunner_windows::service::SERVICE;
use tempfile::TempDir;

const SYSTEM: &str = "S-1-5-18";
const ADMINISTRATORS: &str = "S-1-5-32-544";
const NETWORK_SERVICE: &str = "S-1-5-20";
const LOCAL_SERVICE: &str = "S-1-5-19";

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("deploy")
        .join("install.ps1")
}

/// The directories of an installation, with a binary to install.
struct Machine {
    root: TempDir,
}

impl Machine {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("new.exe"), b"first").unwrap();
        Self { root }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn run(&self, more: &[&str]) -> Output {
        self.command_line(more).output().unwrap()
    }

    fn command_line(&self, more: &[&str]) -> Command {
        let mut command = Command::new("powershell");
        command
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy"])
            .args(["Bypass", "-File"])
            .arg(script())
            .arg("-NoService")
            .arg("-Binary")
            .arg(self.path("new.exe"))
            .arg("-DataDir")
            .arg(self.path("data"))
            .arg("-ConfigDir")
            .arg(self.path("config"))
            .arg("-BinDir")
            .arg(self.path("bin"))
            .args(more);
        command
    }

    fn install(&self, more: &[&str]) {
        let output = self.run(&[&["-Apply"], more].concat());
        assert!(output.status.success(), "{output:?}");
    }

    /// Runs the script, which has to fail with `reason`.
    fn refuse(&self, more: &[&str], reason: &str) {
        let output = self.run(&[&["-Apply"], more].concat());
        // A long message is broken into lines.
        let error = String::from_utf8_lossy(&output.stderr).replace("\r\n", "");
        assert!(!output.status.success(), "{output:?}");
        assert!(error.contains(reason), "{error}");
    }

    /// The content of the program behind the command.
    fn command(&self) -> Vec<u8> {
        fs::read(self.path("bin").join("openrunner.exe")).unwrap()
    }

    /// The accounts in the access list of the file `name`, sorted.
    fn accounts(&self, name: &str) -> Vec<String> {
        let (_, list) = grants(&File::open(self.path(name)).unwrap()).unwrap();
        let list: Vec<Grant> = list.unwrap();
        let mut accounts: Vec<String> = list.into_iter().map(|grant| grant.account).collect();
        accounts.sort_unstable();
        accounts.dedup();
        accounts
    }
}

/// Makes the group of all users the owner of `path`.
fn give_away(path: &Path) {
    let changed = Command::new("icacls")
        .arg(path)
        .args(["/setowner", "*S-1-5-32-545"])
        .output()
        .unwrap();
    assert!(changed.status.success(), "{changed:?}");
}

#[test]
fn without_apply_nothing_changes() {
    let machine = Machine::new();
    let output = machine.run(&[]);
    assert!(output.status.success(), "{output:?}");
    let names: Vec<_> = fs::read_dir(machine.root.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, ["new.exe"]);
}

#[test]
fn an_installation_has_the_links_the_config_and_no_other_reader() {
    let machine = Machine::new();
    machine.install(&["-Version", "1.0.0"]);
    let versions = machine.path("data").join("versions");
    let installed = versions.join("1.0.0").join("openrunner.exe");
    assert_eq!(fs::read(installed).unwrap(), b"first");
    assert_eq!(machine.command(), b"first");
    let config = fs::read_to_string(machine.path("config").join("config.toml")).unwrap();
    let config: toml::Table = config.parse().unwrap();
    let link = versions.join("current").join("openrunner.exe");
    assert_eq!(config["data_dir"].as_str(), machine.path("data").to_str());
    assert_eq!(config["bin_link"].as_str(), link.to_str());
    for name in [r"config\config.toml", r"data\versions\1.0.0\openrunner.exe"] {
        assert_eq!(
            machine.accounts(name),
            [SYSTEM, NETWORK_SERVICE, ADMINISTRATORS],
            "{name}"
        );
    }
}

#[test]
fn another_version_moves_the_link_and_keeps_the_config_and_the_first_version() {
    let machine = Machine::new();
    machine.install(&["-Version", "1.0.0"]);
    let config = machine.path("config").join("config.toml");
    fs::write(&config, "log_level = 'debug'\n").unwrap();
    fs::write(machine.path("new.exe"), b"second").unwrap();
    machine.install(&["-Version", "1.1.0"]);
    assert_eq!(machine.command(), b"second");
    let versions = machine.path("data").join("versions");
    let first = versions.join("1.0.0").join("openrunner.exe");
    assert_eq!(fs::read(first).unwrap(), b"first");
    assert_eq!(fs::read_to_string(config).unwrap(), "log_level = 'debug'\n");
}

/// The module path of the caller can lead to modules first that the shell of
/// the script cannot load.
#[test]
fn the_modules_of_another_edition_do_not_stop_the_installation() {
    let machine = Machine::new();
    let modules = machine.path("modules");
    let module = modules.join("Microsoft.PowerShell.Security");
    fs::create_dir_all(&module).unwrap();
    fs::write(
        module.join("Microsoft.PowerShell.Security.psd1"),
        "@{\r\nModuleVersion = '7.0.0.0'\r\nPowerShellVersion = '7.0'\r\n\
         CompatiblePSEditions = @('Core')\r\n\
         CmdletsToExport = @('Get-Acl', 'Set-Acl')\r\n}\r\n",
    )
    .unwrap();
    let mut path = modules.into_os_string();
    path.push(";");
    path.push(std::env::var_os("PSModulePath").unwrap_or_default());
    let output = machine
        .command_line(&["-Apply"])
        .env("PSModulePath", path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(machine.command(), b"first");
}

/// The service takes a registration whose files were touched for a new one.
#[test]
fn another_run_for_the_same_account_touches_no_file() {
    let machine = Machine::new();
    machine.install(&[]);
    let config = machine.path("config").join("config.toml");
    let before = identity::of(&config).unwrap();
    machine.install(&[]);
    assert_eq!(identity::of(&config).unwrap(), before);
}

#[test]
fn another_account_takes_the_place_of_the_first_one() {
    let machine = Machine::new();
    machine.install(&[]);
    machine.install(&["-Account", r"NT AUTHORITY\LocalService"]);
    assert_eq!(
        machine.accounts(r"config\config.toml"),
        [SYSTEM, LOCAL_SERVICE, ADMINISTRATORS]
    );
}

/// Any user can make the directory before the administrator does.
#[test]
fn a_directory_with_a_file_of_another_account_is_refused_and_stays() {
    let machine = Machine::new();
    fs::create_dir(machine.path("config")).unwrap();
    let planted = machine.path("config").join("config.toml");
    fs::write(&planted, "planted").unwrap();
    give_away(&planted);
    machine.refuse(&[], "another account owns");
    assert_eq!(fs::read_to_string(&planted).unwrap(), "planted");
    assert!(!machine.path("data").exists());
}

#[test]
fn a_directory_of_another_account_is_refused_and_stays() {
    let machine = Machine::new();
    fs::create_dir(machine.path("data")).unwrap();
    give_away(&machine.path("data"));
    machine.refuse(&[], "another account owns");
    assert_eq!(fs::read_dir(machine.path("data")).unwrap().count(), 0);
}

#[test]
fn a_real_directory_in_the_place_of_the_link_is_refused_and_stays() {
    let machine = Machine::new();
    let current = machine.path("data").join("versions").join("current");
    fs::create_dir_all(&current).unwrap();
    fs::write(current.join("kept"), b"x").unwrap();
    machine.refuse(&[], "not a link of this script");
    assert_eq!(fs::read(current.join("kept")).unwrap(), b"x");
}

#[test]
fn a_hostile_version_or_account_is_refused_before_any_change() {
    let machine = Machine::new();
    for version in ["..", r"..\..\x", "a b", "current", "1.0."] {
        machine.refuse(&["-Version", version], "the version may only contain");
    }
    machine.refuse(&["-Account", "no-such-account"], "knows no account");
    assert!(!machine.path("data").exists());
    assert!(!machine.path("config").exists());
}

/// A script without a mark is read in the code page of the machine, and the
/// commands look for the service by its name.
#[test]
fn the_script_is_ascii_and_names_the_service_of_the_commands() {
    let text = fs::read_to_string(script()).unwrap();
    assert!(text.is_ascii());
    assert!(text.contains(&format!("$ServiceName = '{SERVICE}'")));
}
