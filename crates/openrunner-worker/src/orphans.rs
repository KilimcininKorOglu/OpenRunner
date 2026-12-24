//! The processes a job left running.
//!
//! Every process of a job starts with [`VARIABLE`], which holds the id of
//! the job, and its children inherit it. A process that has this id once the
//! steps ended is an orphan of the job. A process with an empty or another
//! value stays. A process whose environment this user may not read is not
//! found; on macOS this holds for the programs of the system. On Windows the
//! case of the letters in the name of the variable and in the id does not
//! count.

use std::io;

/// The variable with the id of the job.
pub const VARIABLE: &str = "RUNNER_TRACKING_ID";

/// A process that still runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Orphan {
    pub pid: u32,
    /// The name of its program.
    pub name: String,
}

impl Orphan {
    /// Ends the process, and no other one, at once.
    ///
    /// # Errors
    ///
    /// The process could not be ended. A process that already ended is no
    /// error.
    pub fn end(&self) -> io::Result<()> {
        system::end(self.pid)
    }
}

/// The running processes whose [`VARIABLE`] is `id`, without this process.
///
/// # Errors
///
/// The processes could not be listed.
pub fn find(id: &str) -> io::Result<Vec<Orphan>> {
    let mut found = system::holders(id)?;
    found.retain(|orphan| orphan.pid != std::process::id());
    Ok(found)
}

#[cfg(unix)]
fn parse_pid(text: &str) -> Option<u32> {
    text.parse::<u32>().ok().filter(|pid| *pid != 0)
}

/// Sends SIGKILL to the process `pid`.
#[cfg(unix)]
fn kill(pid: u32) -> io::Result<()> {
    use rustix::io::Errno;
    use rustix::process::{Pid, Signal, kill_process};

    let pid = i32::try_from(pid)
        .ok()
        .and_then(Pid::from_raw)
        .ok_or(io::ErrorKind::InvalidInput)?;
    match kill_process(pid, Signal::KILL) {
        Ok(()) | Err(Errno::SRCH) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(target_os = "linux")]
mod system {
    use std::borrow::Cow;
    use std::fs;
    use std::io;
    use std::path::Path;

    use super::{Orphan, VARIABLE, parse_pid};

    pub(super) use super::kill as end;

    /// The processes whose variable is `id`.
    pub(super) fn holders(id: &str) -> io::Result<Vec<Orphan>> {
        let entry = format!("{VARIABLE}={id}");
        let mut found = Vec::new();
        for file in fs::read_dir("/proc")? {
            let file = file?;
            let Some(pid) = file.file_name().to_str().and_then(parse_pid) else {
                continue;
            };
            let process = file.path();
            if has(&process, &entry) {
                let name = name(&process);
                found.push(Orphan { pid, name });
            }
        }
        Ok(found)
    }

    /// Whether `process` has the variable. The environment of a process that
    /// ended or that belongs to another user cannot be read.
    fn has(process: &Path, entry: &str) -> bool {
        fs::read(process.join("environ")).is_ok_and(|environment| {
            environment
                .split(|byte| *byte == 0)
                .any(|variable| variable == entry.as_bytes())
        })
    }

    /// The name of `process`, empty when it ended.
    fn name(process: &Path) -> String {
        let short = fs::read(process.join("comm")).unwrap_or_default();
        let short = String::from_utf8_lossy(&short);
        let arguments = fs::read(process.join("cmdline")).unwrap_or_default();
        full_name(short.trim_end_matches('\n'), &arguments)
    }

    /// The kernel cuts a name to `short`. The whole one is the file name of
    /// the first argument, or of the second one when an interpreter runs a
    /// script.
    pub(super) fn full_name(short: &str, arguments: &[u8]) -> String {
        arguments
            .split(|byte| *byte == 0)
            .take(2)
            .filter_map(|argument| argument.rsplit(|byte| *byte == b'/').next())
            .map(String::from_utf8_lossy)
            .find(|name| {
                name.get(..short.len())
                    .is_some_and(|start| start.eq_ignore_ascii_case(short))
            })
            .map_or_else(|| short.to_owned(), Cow::into_owned)
    }
}

#[cfg(target_os = "macos")]
mod system {
    use std::io::{self, BufRead, BufReader, Read};
    use std::process::{Command, Stdio};

    use super::{Orphan, VARIABLE, parse_pid};

    pub(super) use super::kill as end;

    const PS: &str = "/bin/ps";
    /// The bytes of a process name.
    const NAME_LENGTH: usize = 15;

    /// The processes whose variable is `id`.
    pub(super) fn holders(id: &str) -> io::Result<Vec<Orphan>> {
        let entry = format!("{VARIABLE}={id}");
        let mut listing = Command::new(PS)
            .args(["-AEww", "-o", "pid=,command="])
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let pids = match listing.stdout.take() {
            Some(lines) => pids(lines, &entry),
            None => Ok(Vec::new()),
        };
        let ended = listing.wait()?;
        let pids = pids?;
        if !ended.success() {
            return Err(io::Error::other(format!("{PS}: {ended}")));
        }
        let mut found = Vec::new();
        for pid in pids {
            // A process without a name ended after it was listed.
            if let Some(name) = name(pid)? {
                found.push(Orphan { pid, name });
            }
        }
        Ok(found)
    }

    /// The first word of each line that has the word `entry`. A line is one
    /// process: its id, its arguments and its variables, with every line
    /// break in them escaped.
    pub(super) fn pids(lines: impl Read, entry: &str) -> io::Result<Vec<u32>> {
        let mut found = Vec::new();
        for line in BufReader::new(lines).split(b'\n') {
            let line = line?;
            let mut words = line
                .split(|byte| *byte == b' ')
                .filter(|word| !word.is_empty());
            let pid = words.next().and_then(|word| std::str::from_utf8(word).ok());
            if words.any(|word| word == entry.as_bytes()) {
                found.extend(pid.and_then(parse_pid));
            }
        }
        Ok(found)
    }

    fn name(pid: u32) -> io::Result<Option<String>> {
        let shown = Command::new(PS)
            .args(["-o", "ucomm=", "-p", &pid.to_string()])
            .env_clear()
            .output()?;
        let name = String::from_utf8_lossy(&shown.stdout);
        let name = name.trim_end();
        let cut = name.floor_char_boundary(NAME_LENGTH);
        Ok((!name.is_empty()).then(|| name[..cut].to_owned()))
    }
}

#[cfg(windows)]
mod system {
    use std::io;

    use openrunner_windows::environment::same_text;
    use openrunner_windows::process;

    use super::{Orphan, VARIABLE};

    pub(super) use openrunner_windows::process::end;

    /// The processes whose variable is `id`.
    pub(super) fn holders(id: &str) -> io::Result<Vec<Orphan>> {
        let mut found = Vec::new();
        for listed in process::list()? {
            // The variables of a process that ended or that this user may
            // not open cannot be read.
            let Ok(Some(value)) = process::variable(listed.pid, VARIABLE) else {
                continue;
            };
            if same_text(&value, id) {
                found.push(Orphan {
                    pid: listed.pid,
                    name: listed.name,
                });
            }
        }
        Ok(found)
    }
}

#[cfg(test)]
#[path = "orphans_tests.rs"]
mod tests;
