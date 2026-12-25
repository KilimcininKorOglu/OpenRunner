//! A service of a test that is never started.

use std::process::Command;

/// A service that the machine knows until the value is dropped. Only an
/// administrator can make one.
pub(crate) struct TestService {
    pub(crate) name: String,
}

fn control(arguments: &[&str]) -> bool {
    let output = Command::new("sc.exe").args(arguments).output().unwrap();
    println!("{arguments:?}: {}", String::from_utf8_lossy(&output.stdout));
    output.status.success()
}

impl TestService {
    /// Makes a service that runs as `account`, with a name of its own.
    pub(crate) fn new(test: &str, account: &str) -> Self {
        let name = format!("openrunner-test-{}-{test}", std::process::id());
        assert!(control(&[
            "create",
            &name,
            "binPath=",
            r"C:\Windows\System32\cmd.exe",
            "start=",
            "demand",
            "obj=",
            account,
        ]));
        Self { name }
    }
}

impl Drop for TestService {
    fn drop(&mut self) {
        let deleted = control(&["delete", &self.name]);
        // A second panic would hide the failure of the test itself.
        if !std::thread::panicking() {
            assert!(deleted, "delete the service {}", self.name);
        }
    }
}
