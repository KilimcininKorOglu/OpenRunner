use std::process::Command;

use super::*;

/// The newest entries of the source in the event log, as XML.
fn entries() -> String {
    let query = format!("/q:*[System[Provider[@Name='{SOURCE}']]]");
    let output = Command::new("wevtutil")
        .args(["qe", "Application", &query, "/rd:true", "/c:20", "/f:xml"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn an_error_is_in_the_event_log_with_its_whole_text() {
    let text = format!("a test of the event log by process {}", std::process::id());
    log_error(&text).unwrap();
    let entries = entries();
    assert!(entries.contains(&text), "{entries}");
}

#[test]
fn a_process_that_no_manager_started_gets_its_work_back() {
    let work: Work = Box::new(|| true);
    let returned = run(work, Box::new(|| ()), 1000).unwrap();
    assert!(returned.unwrap()());
}
