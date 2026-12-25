// The tests that run a docker are left out on Windows, so their helpers have
// no user there.
#![cfg_attr(windows, allow(dead_code, unused_imports))]

use std::collections::BTreeMap;

use tempfile::TempDir;
use tokio::time::timeout;

use super::*;
use crate::serve::tests::Screen;
use crate::test_files::PermissionsExt as _;

const GB: u64 = 1024 * 1024 * 1024;

/// The longest time a real program may take in a test.
const TEST_LIMIT: Duration = Duration::from_secs(20);

thread_local! {
    /// The free bytes of each disk; a disk without an entry cannot be read.
    static FREE: RefCell<BTreeMap<PathBuf, u64>> = const { RefCell::new(BTreeMap::new()) };
}

fn set_free(path: impl Into<PathBuf>, free: u64) {
    FREE.with_borrow_mut(|disks| disks.insert(path.into(), free));
}

fn known_free(path: &Path) -> io::Result<u64> {
    let free = FREE.with_borrow(|disks| disks.get(path).copied());
    free.ok_or_else(|| io::Error::other("no such disk"))
}

/// A gate without a limit.
pub(crate) fn open() -> Rc<Gate> {
    limited_to(0)
}

/// A gate that lets `max_jobs` jobs run at the same time.
pub(crate) fn limited_to(max_jobs: u32) -> Rc<Gate> {
    let limits = Limits {
        max_jobs,
        min_free_disk: 0,
    };
    Rc::new(Gate::new(limits, Path::new("/")))
}

/// A gate that needs 10 GB on the disk of `/data` and knows its disks from
/// [`set_free`].
fn needing_10_gb() -> Rc<Gate> {
    let limits = Limits {
        max_jobs: 0,
        min_free_disk: 10 * GB,
    };
    Rc::new(Gate::with(limits, Path::new("/data"), known_free))
}

fn screen() -> (Screen, Rc<RefCell<Screen>>) {
    let screen = Screen::default();
    (screen.clone(), Rc::new(RefCell::new(screen)))
}

/// The environment of a machine whose docker runs `script`.
fn docker(root: &TempDir, script: &str) -> [(String, String); 1] {
    let path = root.path().join("docker");
    fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    [("PATH".to_owned(), root.path().display().to_string())]
}

#[test]
fn no_more_jobs_run_than_the_limit_and_the_end_of_one_lets_the_next_in() {
    let gate = limited_to(2);
    let first = gate.take().unwrap();
    let _second = gate.take().unwrap();
    assert!(gate.take().is_none());
    assert_eq!(gate.hold(), Some(Hold::Jobs { limit: 2 }));
    drop(first);
    assert_eq!(gate.hold(), None);
    let _third = gate.take().unwrap();
    assert!(gate.take().is_none());
}

#[test]
fn zero_is_no_limit() {
    let gate = open();
    let slots: Vec<_> = (0..100).map(|_| gate.take().unwrap()).collect();
    assert_eq!(slots.len(), 100);
    assert_eq!(gate.hold(), None);
}

#[test]
fn a_changed_limit_holds_at_once_and_counts_the_jobs_that_run() {
    let gate = open();
    let mut slots: Vec<_> = (0..3).map(|_| gate.take().unwrap()).collect();
    let limit = |max_jobs| Limits {
        max_jobs,
        min_free_disk: 0,
    };
    gate.set_limits(limit(2));
    slots.pop();
    // Two still run.
    assert!(gate.take().is_none());
    slots.pop();
    slots.push(gate.take().unwrap());
    assert!(gate.take().is_none());
    gate.set_limits(limit(3));
    slots.push(gate.take().unwrap());
    assert!(gate.take().is_none());
}

#[test]
fn a_disk_below_the_limit_keeps_new_jobs_out_until_it_has_the_space() {
    set_free("/data", 10 * GB - 1);
    let gate = needing_10_gb();
    assert!(gate.take().is_none());
    let hold = Hold::Disk {
        path: "/data".to_owned(),
        free: "9.9GB".to_owned(),
        min: "10.0GB".to_owned(),
    };
    assert_eq!(gate.hold(), Some(hold));
    set_free("/data", 10 * GB);
    assert!(gate.take().is_some());
}

#[test]
fn a_disk_that_cannot_be_read_keeps_new_jobs_out() {
    let gate = needing_10_gb();
    assert!(gate.take().is_none());
    assert!(matches!(gate.hold(), Some(Hold::UnknownDisk { path, .. }) if path == "/data"));
}

#[test]
fn the_free_space_is_the_one_of_the_disk_the_data_directory_is_on() {
    let root = TempDir::new().unwrap();
    // The first job makes the directory.
    let data_dir = root.path().join("data/openrunner");
    let needing = |min_free_disk| {
        let limits = Limits {
            max_jobs: 0,
            min_free_disk,
        };
        Rc::new(Gate::new(limits, &data_dir))
    };
    assert!(needing(1).take().is_some());
    let full = needing(u64::MAX);
    assert!(full.take().is_none());
    assert!(matches!(full.hold(), Some(Hold::Disk { .. })));
}

#[tokio::test(start_paused = true)]
async fn a_disk_that_fills_up_is_seen_without_a_job_and_told_once() {
    set_free("/data", 20 * GB);
    let gate = needing_10_gb();
    let (shown, terminal) = screen();
    let filling = async {
        set_free("/data", GB);
        gate.closed().await;
        // Some more looks at the full disk.
        tokio::time::sleep(Duration::from_mins(1)).await;
        set_free("/data", 20 * GB);
        gate.opened().await;
        tokio::time::sleep(Duration::from_mins(1)).await;
    };
    tokio::select! {
        ended = gate.follow(&[], &terminal) => panic!("the looks ended: {ended:?}"),
        () = filling => {}
    }
    let lines = shown.0.borrow().clone();
    let told: Vec<_> = lines.iter().filter(|line| line.contains("1.0GB")).collect();
    assert_eq!(told.len(), 1, "{lines:?}");
    assert!(told[0].starts_with("error: ") && told[0].contains("/data"));
    let again = lines.iter().filter(|line| line.contains("again"));
    assert_eq!(again.count(), 1, "{lines:?}");
}

/// The images of docker may be on a disk of their own.
#[tokio::test]
#[cfg(unix)]
async fn the_disk_of_docker_keeps_new_jobs_out_too() {
    let root = TempDir::new().unwrap();
    let images = root.path().join("images");
    fs::create_dir(&images).unwrap();
    set_free("/data", 20 * GB);
    set_free(&images, GB);
    let script = format!(
        "[ $# = 3 ] && [ \"$1 $2\" = 'info --format' ] || exit 1\n\
         [ \"$3\" = '{{{{println .DockerRootDir}}}}{{{{json .DriverStatus}}}}' ] || exit 1\n\
         echo '{}'\necho '[[\"Backing Filesystem\",\"extfs\"]]'",
        images.display()
    );
    let env = docker(&root, &script);
    let gate = needing_10_gb();
    assert_eq!(gate.hold(), None);
    let (shown, terminal) = screen();
    tokio::select! {
        ended = gate.follow(&env, &terminal) => panic!("the looks ended: {ended:?}"),
        closed = timeout(TEST_LIMIT, gate.closed()) => closed.unwrap(),
    }
    let path = images.display().to_string();
    let hold = gate.hold();
    assert!(
        matches!(&hold, Some(Hold::Disk { path: short, .. }) if *short == path),
        "{hold:?} {:?}",
        shown.0.borrow()
    );
}

#[tokio::test(start_paused = true)]
async fn without_docker_only_the_disk_of_the_data_directory_counts() {
    set_free("/data", 20 * GB);
    let gate = needing_10_gb();
    let (shown, terminal) = screen();
    tokio::select! {
        ended = gate.follow(&[], &terminal) => panic!("the looks ended: {ended:?}"),
        () = tokio::time::sleep(Duration::from_hours(1)) => {}
    }
    assert!(gate.take().is_some());
    let lines = shown.0.borrow();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("only at the disk of the data directory"));
}

/// Two recorded answers: images held by containerd, and held by docker.
#[test]
#[cfg(unix)]
fn the_images_are_looked_for_where_docker_keeps_them() {
    let dirs = |lines: &[&str]| {
        let lines: Vec<_> = lines.iter().map(|&line| line.to_owned()).collect();
        docker_dirs(&lines)
    };
    let containerd = r#"[["driver-type","io.containerd.snapshotter.v1"]]"#;
    assert_eq!(
        dirs(&["/var/lib/docker", containerd]).unwrap(),
        [
            PathBuf::from("/var/lib/docker"),
            PathBuf::from("/var/lib/containerd")
        ]
    );
    let own = r#"[["Backing Filesystem","extfs"],["Supports d_type","true"]]"#;
    assert_eq!(
        dirs(&["/mnt/docker", own]).unwrap(),
        [PathBuf::from("/mnt/docker")]
    );
    for wrong in [&[][..], &[""], &["docker"], &["<no value>", "null"]] {
        assert!(dirs(wrong).is_err(), "{wrong:?}");
    }
}
