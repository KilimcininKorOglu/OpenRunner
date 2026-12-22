use std::os::unix::fs::symlink;

use super::*;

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

#[test]
fn a_process_started_from_another_file_watches_nothing() {
    let (root, link) = installed();
    let other = file_id(&root.path().join("second")).unwrap();
    assert!(Installed::matching(&link, other).is_none());
    assert!(Installed::running(&link).is_none());
    assert!(Installed::running(&root.path().join("missing")).is_none());
}
