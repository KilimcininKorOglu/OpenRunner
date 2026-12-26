use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use super::{end, list, tree, variable};
use crate::tree::Listed;

const NAME: &str = "OPENRUNNER_TEST_VARIABLE";

/// A command shell that waits for a program it started.
fn waiting() -> Child {
    Command::new("cmd.exe")
        .args(["/D", "/C", "ping -n 60 127.0.0.1 >NUL"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

/// A command shell with the variable `NAME` that waits for a line of input.
/// A shell moves its variables in memory while it starts and around each
/// program it runs, and a read during a move fails. This one runs no program
/// and has written a line, so its variables stay in place.
fn settled(shell: &str, value: &str) -> Child {
    let mut shell = Command::new(shell)
        .args(["/D", "/C", "echo ready&set /p line="])
        .env(NAME, value)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(shell.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line.trim_end(), "ready");
    shell
}

/// The shell that runs as a 32-bit process.
fn narrow_shell() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("SysWOW64\\cmd.exe")
}

/// The program that `shell` started, once it runs.
fn started_by(shell: &Child) -> Listed {
    let limit = Instant::now() + Duration::from_secs(20);
    loop {
        let found = list()
            .unwrap()
            .into_iter()
            .find(|process| process.parent == shell.id() && process.name != "conhost");
        match found {
            Some(process) => return process,
            None => assert!(Instant::now() < limit, "the shell started no program"),
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Whether the process `pid` leaves the list. An ended process stays in it
/// for a moment.
fn leaves_the_list(pid: u32) -> bool {
    let limit = Instant::now() + Duration::from_secs(20);
    while list().unwrap().iter().any(|process| process.pid == pid) {
        if Instant::now() >= limit {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

/// Ends `shell` and the processes below it.
fn stop(mut shell: Child) {
    for pid in tree(shell.id()).unwrap() {
        end(pid).unwrap();
    }
    shell.wait().unwrap();
}

#[test]
fn list_has_this_process_with_its_short_name() {
    let name = std::env::current_exe().unwrap();
    let name = name.file_stem().unwrap().to_str().unwrap();
    let listed = list().unwrap();
    let this = listed
        .iter()
        .find(|process| process.pid == std::process::id())
        .unwrap();
    assert_eq!(this.name, name);
    assert!(listed.iter().any(|process| process.pid == this.parent));
}

#[test]
fn variable_of_a_started_process_is_read() {
    let shell = settled("cmd.exe", "a value = with signs");
    let read = variable(shell.id(), NAME);
    let lower = variable(shell.id(), &NAME.to_lowercase());
    let missing = variable(shell.id(), "OPENRUNNER_TEST_MISSING");
    stop(shell);
    assert_eq!(read.unwrap().as_deref(), Some("a value = with signs"));
    assert_eq!(lower.unwrap().as_deref(), Some("a value = with signs"));
    assert_eq!(missing.unwrap(), None);
}

#[test]
fn variable_of_a_32_bit_process_is_read() {
    let shell = settled(narrow_shell().to_str().unwrap(), "narrow");
    let read = variable(shell.id(), NAME);
    stop(shell);
    assert_eq!(read.unwrap().as_deref(), Some("narrow"));
}

/// How often the variable of a new `shell` cannot be read in 100 reads.
fn failed_reads(shell: &str) -> usize {
    let shell = settled(shell, "steady");
    let failed = (0..100)
        .filter(|_| variable(shell.id(), NAME).ok().flatten().as_deref() != Some("steady"))
        .count();
    stop(shell);
    failed
}

#[test]
fn variable_is_read_while_a_shell_gives_back_memory() {
    // A shell gives back the memory after its variables in the first
    // milliseconds after its first line.
    let narrow = narrow_shell();
    for shell in ["cmd.exe", narrow.to_str().unwrap()] {
        let failed: usize = (0..20).map(|_| failed_reads(shell)).sum();
        assert_eq!(failed, 0, "failed reads of {shell}");
    }
}

#[test]
fn variable_of_a_process_of_the_system_is_refused() {
    // The process 4 is the kernel, which no user may open.
    assert!(variable(4, "PATH").is_err());
    assert!(variable(4, NAME).is_err());
}

#[test]
fn end_stops_the_process_and_no_other() {
    let mut first = waiting();
    let mut second = waiting();
    let left = started_by(&first);
    end(first.id()).unwrap();
    let code = first.wait().unwrap().code();
    let other = second.try_wait();
    // The handle of the test still keeps the ended process.
    let again = end(first.id());
    let id = first.id();
    drop(first);
    let gone = end(id);
    let orphan = end(left.pid);
    stop(second);
    assert_eq!(code, Some(-1));
    assert!(other.unwrap().is_none());
    again.unwrap();
    gone.unwrap();
    orphan.unwrap();
}

#[test]
fn tree_has_the_program_a_shell_started() {
    let shell = waiting();
    let program = started_by(&shell);
    let order = tree(shell.id()).unwrap();
    let root = shell.id();
    stop(shell);
    assert!(program.name.eq_ignore_ascii_case("ping"), "{program:?}");
    assert!(order.contains(&program.pid));
    assert_eq!(order.last(), Some(&root));
    assert!(leaves_the_list(program.pid));
}
