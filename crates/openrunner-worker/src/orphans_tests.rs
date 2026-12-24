//! Expected values are worked out by hand from the rules in the module
//! documentation. The processes are this test program itself, because the
//! environment of a program of the system cannot be read on macOS.

use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::Duration;

use super::*;

const ID: &str = "github_0f0e0d0c-0b0a-4908-8706-050403020100";
const OTHER: &str = "github_0f0e0d0c-0b0a-4908-8706-050403020101";
const NAMED: &str = "github_0f0e0d0c-0b0a-4908-8706-050403020102";

/// Keeps a process of the tests below running; it is no test of its own.
#[test]
#[ignore = "the other tests start it as a process"]
fn keeper() {
    std::thread::sleep(Duration::from_secs(60));
}

/// A process that runs until the test ends.
struct Running(Child);

impl Running {
    fn start(id: Option<&str>) -> Self {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--ignored", "--exact", "orphans::tests::keeper"])
            .env_remove(VARIABLE)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(id) = id {
            command.env(VARIABLE, id);
        }
        Self(command.spawn().unwrap())
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }

    fn runs(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }
}

/// Whether `status` is the one of a process that was ended at once: the
/// signal 9, or on Windows the exit code -1.
fn ended_at_once(status: ExitStatus) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.signal() == Some(9)
    }
    #[cfg(windows)]
    {
        status.code() == Some(-1)
    }
}

/// The name an orphan of this test program has.
fn own_name() -> String {
    let program = std::env::current_exe().unwrap();
    if cfg!(windows) {
        return program.file_stem().unwrap().to_str().unwrap().to_owned();
    }
    let program = program.file_name().unwrap().to_str().unwrap();
    // macOS keeps 15 bytes of a name.
    if cfg!(target_os = "macos") {
        program[..15].to_owned()
    } else {
        program.to_owned()
    }
}

#[test]
fn only_the_processes_with_the_id_of_the_job_are_found_and_ended() {
    let mut orphan = Running::start(Some(ID));
    let mut others = [
        Running::start(Some(OTHER)),
        Running::start(Some(&format!("{ID}0"))),
        Running::start(Some("")),
        Running::start(None),
    ];
    let found = find(ID).unwrap();
    let pids: Vec<u32> = found.iter().map(|found| found.pid).collect();
    assert_eq!(pids, [orphan.pid()]);
    found[0].end().unwrap();
    assert!(ended_at_once(orphan.0.wait().unwrap()));
    assert!(others.iter_mut().all(Running::runs));
    assert_eq!(find(ID).unwrap(), []);
    // The process is gone, and its end is still no error.
    found[0].end().unwrap();
}

#[test]
fn an_orphan_has_the_name_of_its_program() {
    let orphan = Running::start(Some(NAMED));
    let expected = Orphan {
        pid: orphan.pid(),
        name: own_name(),
    };
    assert_eq!(find(NAMED).unwrap(), [expected]);
}

#[cfg(target_os = "linux")]
#[test]
fn a_cut_name_is_completed_from_the_first_two_arguments() {
    let cases: [(&str, &[u8], &str); 5] = [
        ("sleep", b"/bin/sleep\x0060\0", "sleep"),
        (
            "a-long-program-",
            b"/opt/a-long-program-name\0x\0",
            "a-long-program-name",
        ),
        (
            "a-long-script-n",
            b"/bin/sh\0/opt/a-long-script-name.sh\0",
            "a-long-script-name.sh",
        ),
        ("renamed", b"/bin/sh\0-c\0renamed-too\0", "renamed"),
        ("kworker", b"", "kworker"),
    ];
    for (short, arguments, name) in cases {
        assert_eq!(system::full_name(short, arguments), name, "{short}");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn a_line_of_the_listing_counts_only_with_the_whole_variable() {
    let entry = format!("{VARIABLE}={ID}");
    let listing = [
        format!("    7 /opt/app --flag A=1 {entry} B=2"),
        format!("12345 /opt/app {entry}"),
        format!("    8 /opt/app {entry}0"),
        format!("    9 /opt/app X{entry}"),
        format!("   10 /opt/app NOTE=a\\01299 {VARIABLE}= B=2"),
        entry.clone(),
        String::new(),
    ]
    .join("\n");
    let found = system::pids(listing.as_bytes(), &entry).unwrap();
    assert_eq!(found, [7, 12345]);
}
