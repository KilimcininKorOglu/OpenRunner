use std::process::Command;

use super::*;

#[test]
fn the_computer_name_is_the_one_of_the_environment() {
    let name = computer_name().unwrap();
    assert_eq!(name, std::env::var("COMPUTERNAME").unwrap());
}

/// The version that `cmd` prints has the number of the update behind the
/// three numbers.
#[test]
fn the_version_is_the_one_that_the_system_prints() {
    let printed = Command::new("cmd").args(["/c", "ver"]).output().unwrap();
    let printed = String::from_utf8_lossy(&printed.stdout).into_owned();
    let version = version().unwrap();
    assert_eq!(version.split('.').count(), 3, "{version}");
    assert!(
        printed.contains(&format!(" {version}.")),
        "{version}: {printed}"
    );
}
