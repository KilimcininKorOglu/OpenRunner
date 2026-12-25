use std::process::Command;

use super::*;
use crate::security::current_user;
use crate::test_service::TestService;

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
fn the_account_of_a_service_is_the_one_it_was_made_with() {
    let user = format!(r".\{}", std::env::var("USERNAME").unwrap());
    for (test, account, expected) in [
        ("system", "LocalSystem", None),
        (
            "local",
            r"NT AUTHORITY\LocalService",
            Some("S-1-5-19".to_owned()),
        ),
        ("user", &user, Some(current_user().unwrap())),
    ] {
        let service = TestService::new(test, account);
        assert_eq!(account_of(&service.name).unwrap(), expected, "{account}");
    }
    assert_eq!(account_of("openrunner-test-missing").unwrap(), None);
}

#[test]
fn a_process_that_no_manager_started_gets_its_work_back() {
    let work: Work = Box::new(|| true);
    let returned = run(work, Box::new(|| ()), 1000).unwrap();
    assert!(returned.unwrap()());
}
