//! A serving process looks for new versions and tells when it can install
//! one itself.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};

use openrunner_testkit::TlsMock;
use tempfile::TempDir;

use super::*;
use crate::config::Config;
use crate::password::tests::Console;
use crate::settings::tests::store;
use crate::update::tests::{mount_here, sample_signer, trust_client};

/// A version that is newer than each version of this program.
pub(crate) const NEW: &str = "999.0.0";

/// The new versions of a process that serves `data` and was started through
/// `link` in it. `client` loads what the key of [`sample_signer`] signed.
pub(crate) fn updates(data: &Path, settings: Rc<SettingsStore>, client: Client) -> Rc<Updates> {
    let download: Download = Box::new(move || Ok(client.clone()));
    let link = data.join("link");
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
async fn a_failed_look_is_told_and_a_later_one_finds_what_came_out() {
    let tls = TlsMock::start().await;
    let (_root, updates) = following(&tls);
    find(&updates, "998.0.0");
    let log = Rc::new(RefCell::new(Console::default()));
    let looks = Looks {
        first: Duration::from_millis(1),
        interval: Duration::from_millis(5),
    };
    let pause = || tokio::time::sleep(Duration::from_millis(5));
    let seen = async {
        while log.borrow().errors.is_empty() {
            pause().await;
        }
        assert_eq!(updates.new_version().as_deref(), Some("998.0.0"));
        mount_here(&tls, "v999.0.0", &sample_signer()).await;
        while updates.new_version().as_deref() != Some(NEW) {
            pause().await;
        }
    };
    let seen = tokio::time::timeout(Duration::from_secs(10), seen);
    tokio::select! {
        ended = updates.follow(looks, &log) => panic!("the looks ended: {ended:?}"),
        seen = seen => seen.expect("no look found the new version"),
    }
    let log = log.borrow();
    let line = &log.errors[0];
    assert!(
        line.starts_with("The look for a new version failed: "),
        "{line}"
    );
}

/// The service can write to its own directory and not to the one of the
/// link that a user calls.
#[test]
fn a_version_can_be_installed_only_where_the_service_can_write() {
    let root = TempDir::new().unwrap();
    let (data, bin) = (root.path().join("data"), root.path().join("bin"));
    let (versions, link) = (data.join("versions"), bin.join("openrunner"));
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&bin).unwrap();
    let allow = |path: &Path, mode| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    };
    let can_install = |link: Option<&Path>| {
        let download: Download = Box::new(|| Ok(Client::new()));
        Updates::new(link, &data, settings(root.path(), ""), download).can_install()
    };
    symlink(versions.join("1.0.0/openrunner"), &link).unwrap();
    assert!(!can_install(Some(&link)), "there is no versions directory");
    fs::create_dir(&versions).unwrap();
    assert!(can_install(Some(&link)));
    assert!(!can_install(None), "the process does not follow a link");
    allow(&bin, 0o500);
    let direct = can_install(Some(&link));
    allow(&bin, 0o700);
    assert!(!direct, "the link cannot be replaced");

    fs::remove_file(&link).unwrap();
    symlink(versions.join("openrunner"), &link).unwrap();
    allow(&bin, 0o500);
    let through_own = can_install(Some(&link));
    allow(&versions, 0o500);
    let read_only = can_install(Some(&link));
    allow(&versions, 0o700);
    allow(&bin, 0o700);
    assert!(through_own, "the link of the service can be replaced");
    assert!(!read_only, "no version can be written");
}
