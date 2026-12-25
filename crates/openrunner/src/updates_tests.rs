//! A serving process looks for new versions and tells when it can install
//! one itself.

use std::fs;

use openrunner_testkit::TlsMock;
use tempfile::TempDir;

use super::*;
use crate::config::Config;
use crate::settings::tests::store;
#[cfg(unix)]
use crate::test_files::symlink;
use crate::test_files::{bin_link, set_mode};
use crate::update::tests::{mount_here, sample_signer, trust_client};

/// A version that is newer than each version of this program.
pub(crate) const NEW: &str = "999.0.0";

/// The new versions of a process that serves `data` and was started through
/// `link` in it. `client` loads what the key of [`sample_signer`] signed.
pub(crate) fn updates(data: &Path, settings: Rc<SettingsStore>, client: Client) -> Rc<Updates> {
    let download: Download = Box::new(move || Ok(client.clone()));
    let link = bin_link(data, "link");
    Rc::new(Updates {
        public_key: sample_signer().pub_b64,
        ..Updates::new(Some(&link), data, settings, download)
    })
}

/// Lets `updates` know `version`, as a look would.
pub(crate) fn find(updates: &Updates, version: &str) {
    updates.found.replace(Some(version.to_owned()));
}

/// The settings of a process that started with `text` in its config file.
fn settings(root: &Path, text: &str) -> Rc<SettingsStore> {
    let path = root.join("config.toml");
    fs::write(&path, text).unwrap();
    let started = Config::parse(text, &path, &|_| None).unwrap();
    Rc::new(store(&path, &started))
}

/// The new versions of a process whose config file names `tls`, and the
/// directory it serves.
fn following(tls: &TlsMock) -> (TempDir, Rc<Updates>) {
    let root = TempDir::new().unwrap();
    let text = format!("update_url = \"{}\"\n", tls.url("/releases"));
    let settings = settings(root.path(), &text);
    let updates = updates(root.path(), settings, trust_client(tls));
    (root, updates)
}

#[tokio::test(flavor = "current_thread")]
async fn a_look_finds_only_a_version_that_is_newer() {
    let own = concat!("v", env!("CARGO_PKG_VERSION"));
    for (tag, found) in [("v999.0.0", Some(NEW)), (own, None), ("v0.0.1", None)] {
        let tls = TlsMock::start().await;
        mount_here(&tls, tag, &sample_signer()).await;
        let (_root, updates) = following(&tls);
        find(&updates, "998.0.0");
        updates.look().await.unwrap();
        assert_eq!(updates.new_version().as_deref(), found, "{tag}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_look_keeps_what_an_earlier_one_found() {
    let tls = TlsMock::start().await;
    let (_root, updates) = following(&tls);
    find(&updates, "998.0.0");
    assert!(updates.look().await.is_err());
    assert_eq!(updates.new_version().as_deref(), Some("998.0.0"));
}

/// Whether a process that was started through `link` and serves `data` in
/// `root` can install a version.
fn can_install(root: &Path, link: Option<&Path>) -> bool {
    let download: Download = Box::new(|| Ok(Client::new()));
    let data = root.join("data");
    Updates::new(link, &data, settings(root, ""), download).can_install()
}

#[test]
fn a_version_can_be_installed_only_where_the_service_can_write() {
    let root = TempDir::new().unwrap();
    let (data, bin) = (root.path().join("data"), root.path().join("bin"));
    let (versions, link) = (data.join("versions"), bin_link(&bin, "openrunner"));
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&bin).unwrap();
    let can_install = |link: Option<&Path>| can_install(root.path(), link);
    assert!(!can_install(Some(&link)), "there is no versions directory");
    fs::create_dir(&versions).unwrap();
    assert!(can_install(Some(&link)));
    assert!(!can_install(None), "the process does not follow a link");
    set_mode(&bin, 0o500);
    let direct = can_install(Some(&link));
    set_mode(&bin, 0o700);
    assert!(!direct, "the link cannot be replaced");
}

/// The service can write to its own directory and not to the one of the
/// link that a user calls.
#[cfg(unix)]
#[test]
fn a_version_can_be_installed_through_the_link_of_the_service() {
    let root = TempDir::new().unwrap();
    let bin = root.path().join("bin");
    let versions = root.path().join("data/versions");
    let link = bin.join("openrunner");
    fs::create_dir_all(&versions).unwrap();
    fs::create_dir_all(&bin).unwrap();
    symlink(versions.join("openrunner"), &link).unwrap();
    set_mode(&bin, 0o500);
    let through_own = can_install(root.path(), Some(&link));
    set_mode(&versions, 0o500);
    let read_only = can_install(root.path(), Some(&link));
    set_mode(&versions, 0o700);
    set_mode(&bin, 0o700);
    assert!(through_own, "the link of the service can be replaced");
    assert!(!read_only, "no version can be written");
}
