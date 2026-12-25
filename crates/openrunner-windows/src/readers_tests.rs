//! The identifiers and the rights are the published values of Windows: the
//! well-known security identifiers and the access rights of a file.

use super::*;

const OWNER: &str = "S-1-5-21-1004336348-1177238915-682003330-1001";
const ANOTHER_USER: &str = "S-1-5-21-1004336348-1177238915-682003330-1002";
const SYSTEM: &str = "S-1-5-18";
const NETWORK_SERVICE: &str = "S-1-5-20";
const ADMINISTRATORS: &str = "S-1-5-32-544";
const USERS: &str = "S-1-5-32-545";
const AUTHENTICATED_USERS: &str = "S-1-5-11";

const FULL: u32 = 0x001F_01FF;
const GENERIC_READ_OF_A_FILE: u32 = 0x0012_0089;
const WRITE_DATA: u32 = 0x2;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_ALL: u32 = 0x1000_0000;

fn grant(account: &str, rights: u32) -> Grant {
    Grant {
        account: account.to_owned(),
        rights,
        inherit_only: false,
    }
}

#[test]
fn the_owner_the_service_and_the_managing_accounts_may_read() {
    let grants = [
        grant(OWNER, FULL),
        grant(SYSTEM, FULL),
        grant(ADMINISTRATORS, FULL),
        grant(NETWORK_SERVICE, GENERIC_READ_OF_A_FILE),
    ];
    assert_eq!(other_reader(&[OWNER], Some(&grants)), None);
}

#[test]
fn a_group_of_users_that_may_read_is_named() {
    for group in [USERS, AUTHENTICATED_USERS, EVERYONE] {
        let grants = [grant(SYSTEM, FULL), grant(group, GENERIC_READ_OF_A_FILE)];
        assert_eq!(
            other_reader(&[OWNER], Some(&grants)).as_deref(),
            Some(group),
            "{group}"
        );
    }
}

#[test]
fn another_user_that_may_read_is_named_and_the_owner_is_not() {
    let grants = [grant(ANOTHER_USER, GENERIC_READ_OF_A_FILE)];
    assert_eq!(
        other_reader(&[OWNER], Some(&grants)).as_deref(),
        Some(ANOTHER_USER)
    );
    assert_eq!(other_reader(&[ANOTHER_USER], Some(&grants)), None);
}

#[test]
fn the_account_that_runs_the_process_may_read_a_file_of_the_administrators() {
    let grants = [
        grant(SYSTEM, FULL),
        grant(ADMINISTRATORS, FULL),
        grant(OWNER, FULL),
    ];
    assert_eq!(other_reader(&[ADMINISTRATORS, OWNER], Some(&grants)), None);
    assert_eq!(
        other_reader(&[ADMINISTRATORS, ANOTHER_USER], Some(&grants)).as_deref(),
        Some(OWNER)
    );
}

#[test]
fn only_the_own_and_the_managing_accounts_are_trusted() {
    for account in [OWNER, SYSTEM, NETWORK_SERVICE, ADMINISTRATORS] {
        assert!(is_trusted(&[OWNER], account), "{account}");
    }
    for account in [ANOTHER_USER, USERS, AUTHENTICATED_USERS, EVERYONE, ""] {
        assert!(!is_trusted(&[OWNER], account), "{account}");
    }
}

/// The names are the ones that `sc.exe qc` prints for a service.
#[test]
fn the_account_of_a_service_gets_the_name_that_the_machine_knows() {
    for (account, expected) in [
        ("LocalSystem", None),
        ("localsystem", None),
        (r".\builder", Some(r"MACHINE\builder")),
        (r"OFFICE\builder", Some(r"OFFICE\builder")),
        ("builder@example.com", Some("builder@example.com")),
        (
            r"NT AUTHORITY\NetworkService",
            Some(r"NT AUTHORITY\NetworkService"),
        ),
    ] {
        assert_eq!(full_name(account, "MACHINE").as_deref(), expected);
    }
}

#[test]
fn each_right_that_reads_the_data_counts() {
    for rights in [0x1, GENERIC_READ, GENERIC_ALL, FULL] {
        let grants = [grant(USERS, rights)];
        assert_eq!(
            other_reader(&[OWNER], Some(&grants)).as_deref(),
            Some(USERS),
            "{rights:#x}"
        );
    }
}

#[test]
fn a_right_that_does_not_read_the_data_does_not_count() {
    let grants = [grant(USERS, WRITE_DATA)];
    assert_eq!(other_reader(&[OWNER], Some(&grants)), None);
}

#[test]
fn an_entry_that_is_only_handed_on_does_not_count() {
    let grants = [Grant {
        account: USERS.to_owned(),
        rights: FULL,
        inherit_only: true,
    }];
    assert_eq!(other_reader(&[OWNER], Some(&grants)), None);
}

#[test]
fn a_file_without_a_list_is_open_to_everyone_and_an_empty_list_to_no_one() {
    assert_eq!(other_reader(&[OWNER], None).as_deref(), Some(EVERYONE));
    assert_eq!(other_reader(&[OWNER], Some(&[])), None);
}
