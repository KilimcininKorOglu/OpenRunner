use tempfile::TempDir;

use super::*;
use crate::actions::tests::zip_of_action;

fn info(zip_url: Option<&str>) -> ActionDownloadInfo {
    ActionDownloadInfo {
        name_with_owner: "org/hello".to_owned(),
        resolved_name_with_owner: "org/hello".to_owned(),
        resolved_sha: "a".repeat(40),
        version: "v1".to_owned(),
        tar_url: "https://example.com/tar".to_owned(),
        zip_url: zip_url.map(str::to_owned),
        token: None,
        package_details: None,
    }
}

#[test]
fn each_system_downloads_its_kind_of_archive() {
    let both = info(Some("https://example.com/zip"));
    assert_eq!(
        archive_url(&both, false).unwrap(),
        "https://example.com/tar"
    );
    assert_eq!(archive_url(&both, true).unwrap(), "https://example.com/zip");
    for missing in [None, Some("")] {
        assert_eq!(
            archive_url(&info(missing), true).unwrap_err(),
            "The action 'org/hello@v1' has no zip_url"
        );
    }
}

#[test]
fn a_zip_file_gives_the_directory_below_its_top() {
    let root = TempDir::new().unwrap();
    let staging = Staging::new(root.path()).unwrap();
    fs::write(
        &staging.archive,
        zip_of_action(&[("action.yml", "name: a")]),
    )
    .unwrap();
    let action = staging.unpack(true).unwrap();
    assert_eq!(
        fs::read_to_string(action.join("action.yml")).unwrap(),
        "name: a"
    );
    drop(staging);
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}

#[test]
fn a_damaged_zip_file_names_the_archive_and_the_action() {
    let root = TempDir::new().unwrap();
    let staging = Staging::new(root.path()).unwrap();
    fs::write(&staging.archive, "<html>").unwrap();
    let error = staging.unpack(true).unwrap_err();
    let text = unpack_error(&error, Path::new("x.zip"), &info(None));
    let start = "Can't un-zip archive file: x.zip. action being checked out: org/hello@v1. error: ";
    assert!(text.starts_with(start), "{text}");
}
