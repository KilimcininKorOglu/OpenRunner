//! The processes of the system as a list, and the tree one of them starts.

use std::collections::HashSet;

/// A running process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub pid: u32,
    /// The id of the process that started it. That process may have ended,
    /// and another one may have its id now.
    pub parent: u32,
    /// The short name of its program.
    pub name: String,
}

/// The short name of the program file `file`, which ends at the first zero:
/// the part after the last backslash, without an `.exe` ending in any case.
#[must_use]
pub fn short_name(file: &[u16]) -> String {
    let end = file
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(file.len());
    let file = String::from_utf16_lossy(&file[..end]);
    let name = file.rsplit('\\').next().unwrap_or(&file);
    let cut = name.len().saturating_sub(4);
    match name.get(cut..) {
        Some(ending) if ending.eq_ignore_ascii_case(".exe") => name[..cut].to_owned(),
        _ => name.to_owned(),
    }
}

/// The ids of `root` and of every process below it in `listed`, each one
/// once and after all the processes it started, so `root` is the last.
///
/// `started` tells when a process started. One that is older than its parent
/// belongs to an earlier process with the same id, and one whose time is not
/// known may be such a process, so both are left out.
#[must_use]
pub fn ending_order(
    root: u32,
    listed: &[Listed],
    started: impl Fn(u32) -> Option<u64>,
) -> Vec<u32> {
    let is_child = |parent: u32, process: &Listed| {
        process.parent == parent
            && started(parent)
                .zip(started(process.pid))
                .is_some_and(|(first, then)| first <= then)
    };
    let mut order = Vec::new();
    let mut seen = HashSet::from([root]);
    // A process and whether its children are on the stack already.
    let mut pending = vec![(root, false)];
    while let Some((pid, expanded)) = pending.pop() {
        if expanded {
            order.push(pid);
            continue;
        }
        pending.push((pid, true));
        for child in listed.iter().filter(|process| is_child(pid, process)) {
            // Processes that started at the same time can make a circle.
            if seen.insert(child.pid) {
                pending.push((child.pid, false));
            }
        }
    }
    order
}

#[cfg(test)]
#[path = "tree_tests.rs"]
mod tests;
