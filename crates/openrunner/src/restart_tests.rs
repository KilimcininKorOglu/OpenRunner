use super::*;
use crate::test_files::symlink;

/// Longer than several looks at the link.
const WATCHED: Duration = Duration::from_secs(60);

/// A data directory with two installed versions and a link to the first.
fn installed() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::TempDir::new().unwrap();
    fs::write(root.path().join("first"), "1").unwrap();
    fs::write(root.path().join("second"), "2").unwrap();
    let link = root.path().join("link");
    symlink(root.path().join("first"), &link).unwrap();
    (root, link)
}

/// Points `link` to `target` in one step, as an update does.
fn point(link: &Path, target: &Path) {
    let next = link.with_extension("next");
    symlink(target, &next).unwrap();
    fs::rename(&next, link).unwrap();
}

async fn is_replaced(installed: &Installed) -> bool {
    tokio::time::timeout(WATCHED, installed.replaced())
        .await
        .is_ok()
}

#[tokio::test(start_paused = true)]
async fn a_link_to_another_version_is_a_new_binary_and_an_unchanged_link_is_not() {
    let (root, link) = installed();
    let watched = Installed::matching(&link, file_id(&link).unwrap()).unwrap();
    assert!(!is_replaced(&watched).await);
    // The same file again: the same version, so nothing to restart on.
    point(&link, &root.path().join("first"));
    assert!(!is_replaced(&watched).await);
    point(&link, &root.path().join("second"));
    assert!(is_replaced(&watched).await);
}

#[tokio::test(start_paused = true)]
async fn a_version_installed_again_is_a_new_binary() {
    let (root, link) = installed();
    let watched = Installed::matching(&link, file_id(&link).unwrap()).unwrap();
    // The old file stays open while its process runs, so its inode is not
    // used again.
    let _running = fs::File::open(&link).unwrap();
    fs::rename(root.path().join("second"), root.path().join("first")).unwrap();
    assert!(is_replaced(&watched).await);
}

#[tokio::test(start_paused = true)]
async fn a_missing_link_is_no_new_binary() {
    let (_root, link) = installed();
    let watched = Installed::matching(&link, file_id(&link).unwrap()).unwrap();
    fs::remove_file(&link).unwrap();
    assert!(!is_replaced(&watched).await);
}

/// The settings in `root` and a restarter for a process that read them.
fn restarter(root: &Path) -> (PathBuf, Restarter, watch::Receiver<bool>) {
    let path = root.join("config.toml");
    fs::write(&path, format!("data_dir = {root:?}\n")).unwrap();
    let config = Config::load(&path, true, &|_| None).unwrap();
    let check = StartCheck::new(&path, true, &config, &[]);
    let (request, requested) = watch::channel(false);
    (path, Restarter::new(Some(check), request), requested)
}

/// The unit starts a failed service again and again, so the web interface
/// would not come back to correct the settings.
#[test]
fn a_restart_starts_only_when_the_next_process_could_serve() {
    let root = tempfile::TempDir::new().unwrap();
    let (path, restarter, requested) = restarter(root.path());
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = taken.local_addr().map(|address| (taken, address)).unwrap();
    let data_dir = format!("data_dir = {:?}\n", root.path());
    for (text, key) in [
        ("data_dir = ".to_owned(), None),
        (
            format!("{data_dir}history_max_days = -1\n"),
            Some("history_max_days"),
        ),
        (
            format!("{data_dir}metrics_listen = \"{}\"\n", taken.1),
            Some("metrics_listen"),
        ),
        (
            format!("{data_dir}web_listen = \"127.0.0.1:0\"\n"),
            Some("web_admin_password_hash"),
        ),
        (
            format!("data_dir = {:?}\n", root.path().join("missing")),
            Some("data_dir"),
        ),
        (format!("data_dir = {path:?}\n"), Some("data_dir")),
    ] {
        fs::write(&path, &text).unwrap();
        match restarter.restart() {
            Err(RestartError::Settings(error)) => assert_eq!(error.key(), key, "{text}"),
            other => panic!("{text}: {other:?}"),
        }
        assert!(!restarter.is_restarting(), "{text}");
        assert!(!*requested.borrow(), "{text}");
    }
    // The lost file would change every setting to its default.
    fs::remove_file(&path).unwrap();
    assert!(restarter.restart().is_err());
    assert!(!*requested.borrow());

    fs::write(&path, data_dir).unwrap();
    restarter.restart().unwrap();
    assert!(restarter.is_restarting());
    assert!(*requested.borrow());
}

#[test]
fn the_ports_of_the_process_are_free_for_the_next_one_but_not_for_two_servers() {
    let root = tempfile::TempDir::new().unwrap();
    let held = [(); 2].map(|()| TcpListener::bind("127.0.0.1:0").unwrap());
    let [metrics, web] = held.each_ref().map(|held| held.local_addr().unwrap());
    let mut config = crate::access::tests::settings(None);
    config.data_dir = root.path().to_path_buf();
    (config.metrics_listen, config.web_listen) = (Some(metrics), Some(web));
    let check = StartCheck::new(Path::new("config.toml"), true, &config, &[]);
    check.settings(&config).unwrap();
    (config.metrics_listen, config.web_listen) = (Some(web), Some(metrics));
    check.settings(&config).unwrap();
    config.web_listen = Some(web);
    let refused = check.settings(&config).unwrap_err();
    assert_eq!(refused.key(), Some("web_listen"));
}

#[test]
fn a_process_started_from_another_file_watches_nothing() {
    let (root, link) = installed();
    let other = file_id(&root.path().join("second")).unwrap();
    assert!(Installed::matching(&link, other).is_none());
    assert!(Installed::running(&link).is_none());
    assert!(Installed::running(&root.path().join("missing")).is_none());
}

/// A process that watches its own file replaces itself when that changes.
#[test]
fn a_process_watches_its_own_file_only_where_it_can_replace_itself() {
    let own = std::env::current_exe().unwrap();
    assert_eq!(Installed::running(&own).is_some(), cfg!(unix));
}
