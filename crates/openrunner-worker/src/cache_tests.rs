use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use tempfile::tempdir;

use super::*;

static STEP_TIME: AtomicU64 = AtomicU64::new(1_700_000_000);

fn test_clock() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(STEP_TIME.fetch_add(10, Ordering::SeqCst))
}

fn write_sample_action(dir: &Path, payload: &[u8]) {
    if let Err(err) = fs::create_dir_all(dir) {
        panic!("mkdir {}: {err}", dir.display());
    }
    if let Err(err) = fs::write(dir.join("index.js"), payload) {
        panic!("write: {err}");
    }
}

#[test]
fn rejects_hostile_cache_keys() {
    for (repo, sha) in [
        ("../evil", "abc"),
        ("actions/checkout", "../bad"),
        ("onlyone", "abc"),
        ("actions/checkout", ""),
        ("actions/./checkout", "abc"),
    ] {
        assert!(
            matches!(
                ActionCacheKey::new(repo, sha),
                Err(CacheError::InvalidKey(_))
            ),
            "{repo}@{sha} must be refused"
        );
    }
}

#[cfg(unix)]
#[test]
fn stores_hits_and_materializes_action_with_hardlink_and_completed_marker() {
    let Ok(dir) = tempdir() else {
        panic!("tempdir");
    };
    let manager = CacheManager::with_clock(
        dir.path().join("cache/actions"),
        dir.path().join("cache/tools"),
        1024 * 1024,
        test_clock,
    );
    let Ok(key) = ActionCacheKey::new("actions/checkout", "deadbeef1234") else {
        panic!("valid key");
    };
    assert_eq!(manager.cached_action_dir(&key), None);

    let staging = dir.path().join("staging");
    write_sample_action(&staging, b"console.log('ok');");
    if let Err(err) = std::os::unix::fs::symlink("index.js", staging.join("main.js")) {
        panic!("symlink: {err}");
    }
    let Ok(cached) = manager.store_extracted(&key, &staging) else {
        panic!("store_extracted failed");
    };
    assert!(!staging.exists());
    assert_eq!(manager.cached_action_dir(&key).as_ref(), Some(&cached));

    let dest = dir.path().join("work/r1/_actions/actions/checkout/v4");
    if let Err(err) = materialize_action(&cached, &dest) {
        panic!("materialize failed: {err}");
    }
    assert!(PathBuf::from(format!("{}.completed", dest.display())).is_file());

    let Ok(src_meta) = fs::metadata(cached.join("index.js")) else {
        panic!("src_meta");
    };
    let Ok(dst_meta) = fs::metadata(dest.join("index.js")) else {
        panic!("dst_meta");
    };
    assert_eq!(src_meta.ino(), dst_meta.ino());
    assert_eq!(
        fs::read_link(dest.join("main.js")).ok().as_deref(),
        Some(Path::new("index.js"))
    );
}

#[tokio::test]
async fn lru_eviction_respects_active_pins_and_tool_cache_idle_guard() {
    let Ok(dir) = tempdir() else {
        panic!("tempdir");
    };
    let actions = dir.path().join("cache/actions");
    let tools = dir.path().join("cache/tools");
    let manager = CacheManager::with_clock(actions, tools.clone(), 170, test_clock);

    let Ok(k1) = ActionCacheKey::new("actions/one", "sha1") else {
        panic!("k1");
    };
    let Ok(k2) = ActionCacheKey::new("actions/two", "sha2") else {
        panic!("k2");
    };

    let s1 = dir.path().join("s1");
    write_sample_action(&s1, &[b'a'; 80]);
    if let Err(err) = manager.store_extracted(&k1, &s1) {
        panic!("store k1: {err}");
    }

    let tool_entry = tools.join("node/20.0.0/arm64");
    write_sample_action(&tool_entry, &[b't'; 80]);
    if let Err(err) = fs::write(tools.join("node/20.0.0/arm64.complete"), b"") {
        panic!("tool complete: {err}");
    }
    if let Err(err) = fs::write(
        tools.join("node/20.0.0/arm64.last_used"),
        b"1800000000000000000",
    ) {
        panic!("tool last_used: {err}");
    }

    let mut lease = manager.begin_job();
    lease.pin(&k1);

    let s2 = dir.path().join("s2");
    write_sample_action(&s2, &[b'b'; 80]);
    if let Err(err) = manager.store_extracted(&k2, &s2) {
        panic!("store k2: {err}");
    }
    lease.pin(&k2);

    // Total is 240 > 170; active job protects pinned actions and tool cache.
    if let Err(err) = manager.evict_if_needed().await {
        panic!("evict active: {err}");
    }
    assert!(manager.cached_action_dir(&k1).is_some());
    assert!(manager.cached_action_dir(&k2).is_some());
    assert!(tool_entry.exists());

    // cached_action_dir touched k1 and k2 to ~1700000040s, so k1/k2 are older than tool (1800000000s):
    // touching k1 again makes k2 older; the eviction after the job takes the oldest until <= 170 (80 + 80 = 160).
    let _ = manager.cached_action_dir(&k1);
    drop(lease);
    manager.evict_if_needed().await.unwrap();
    assert_eq!(manager.cached_action_dir(&k2), None);
    assert!(manager.cached_action_dir(&k1).is_some());
    assert!(tool_entry.exists());

    // An older tool cache entry is evicted when no job runs, cleaning empty parents too.
    if let Err(err) = fs::write(tools.join("node/20.0.0/arm64.last_used"), b"100") {
        panic!("rewind tool last_used: {err}");
    }
    let s3 = dir.path().join("s3");
    write_sample_action(&s3, &[b'c'; 100]);
    let Ok(k3) = ActionCacheKey::new("actions/three", "sha3") else {
        panic!("k3");
    };
    if let Err(err) = manager.store_extracted(&k3, &s3) {
        panic!("store k3: {err}");
    }
    if let Err(err) = manager.evict_if_needed().await {
        panic!("evict idle: {err}");
    }
    assert!(!tool_entry.exists());
    assert!(!tools.join("node").exists());
    assert!(manager.cached_action_dir(&k3).is_some());
}

fn write_tool_entry(entry: &Path, last_used: &[u8]) {
    write_sample_action(entry, &[b't'; 80]);
    if let Err(err) = fs::write(marker_path(entry, ".last_used"), last_used) {
        panic!("tool last_used: {err}");
    }
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    if let Err(err) = fs::set_permissions(path, fs::Permissions::from_mode(mode)) {
        panic!("chmod {}: {err}", path.display());
    }
}

// Source: the cache cap. An entry the service cannot delete (here: its parent
// is not writable, as with a directory another user owns) still takes disk
// space, so it must stay counted and be reported, and the next entry goes.
#[cfg(unix)]
#[tokio::test]
async fn eviction_counts_and_reports_an_entry_it_cannot_remove() {
    let Ok(dir) = tempdir() else {
        panic!("tempdir");
    };
    let tools = dir.path().join("cache/tools");
    let manager = CacheManager::with_clock(
        dir.path().join("cache/actions"),
        tools.clone(),
        100,
        test_clock,
    );
    let stuck = tools.join("go/1.0.0/x64");
    let next = tools.join("node/2.0.0/x64");
    write_tool_entry(&stuck, b"100");
    write_tool_entry(&next, b"200");
    set_mode(&tools.join("go/1.0.0"), 0o555);

    let result = manager.evict_if_needed().await;
    set_mode(&tools.join("go/1.0.0"), 0o755);

    match result {
        Err(CacheError::NotRemoved(paths)) => assert_eq!(paths, vec![stuck.clone()]),
        other => panic!("expected NotRemoved, got {other:?}"),
    }
    assert!(stuck.exists());
    assert!(!next.exists());
}

/// A manager over `root` whose limit no entry fits.
fn full_manager(root: &Path) -> CacheManager {
    let (actions, tools) = (root.join("actions"), root.join("tools"));
    CacheManager::with_clock(actions, tools, 10, test_clock)
}

#[test]
fn an_entry_that_a_job_takes_while_the_disk_is_read_stays() {
    let dir = tempdir().unwrap();
    let manager = full_manager(dir.path());
    let used = ActionCacheKey::new("actions/used", "sha1").unwrap();
    let unused = ActionCacheKey::new("actions/unused", "sha2").unwrap();
    for key in [&used, &unused] {
        let staging = dir.path().join("staging");
        write_sample_action(&staging, &[b'a'; 80]);
        manager.store_extracted(key, &staging).unwrap();
    }
    let tool = manager.tools_dir().join("node/20.0.0/x64");
    write_tool_entry(&tool, b"100");
    let read = collect_entries(
        &manager.evicted_dir(),
        &manager.actions_dir(),
        Some(&manager.tools_dir()),
    )
    .unwrap();
    assert_eq!(read.len(), 3);

    // The job starts after the read and before the choice.
    let mut lease = manager.begin_job();
    lease.pin(&used);
    let taken = manager.take_oldest(&mut VecDeque::from(read), &mut Vec::new());

    assert_eq!(taken.len(), 1);
    assert!(manager.cached_action_dir(&used).is_some());
    assert_eq!(manager.cached_action_dir(&unused), None);
    assert!(tool.exists());
}

#[tokio::test]
async fn an_eviction_deletes_first_what_an_earlier_one_left() {
    let dir = tempdir().unwrap();
    let manager = full_manager(dir.path());
    manager.set_max_bytes(100);
    let kept = manager.tools_dir().join("node/20.0.0/x64");
    let left = manager.evicted_dir().join("0");
    write_tool_entry(&kept, b"100");
    write_sample_action(&left, &[b't'; 80]);

    manager.evict_if_needed().await.unwrap();

    assert!(kept.exists());
    assert!(!left.exists());
}

#[tokio::test]
async fn evictions_at_the_same_time_count_an_entry_once() {
    let dir = tempdir().unwrap();
    let manager = full_manager(dir.path());
    manager.set_max_bytes(170);
    let tools = manager.tools_dir();
    for (version, used) in [("1.0.0", b"100"), ("2.0.0", b"200"), ("3.0.0", b"300")] {
        write_tool_entry(&tools.join("node").join(version).join("x64"), used);
    }

    let (first, second) = tokio::join!(manager.evict_if_needed(), manager.evict_if_needed());

    assert!(first.is_ok() && second.is_ok(), "{first:?} {second:?}");
    assert!(!tools.join("node/1.0.0").exists());
    assert!(tools.join("node/2.0.0/x64").exists());
    assert!(tools.join("node/3.0.0/x64").exists());
}

// Containers can write to the tool cache, so nothing is deleted inside it.
#[test]
fn an_evicted_tool_leaves_the_directory_that_containers_have() {
    let dir = tempdir().unwrap();
    let manager = full_manager(dir.path());
    let tool = manager.tools_dir().join("go/1.0.0/x64");
    write_tool_entry(&tool, b"100");
    #[cfg(unix)]
    set_mode(&tool, 0o555);
    let mut entries = VecDeque::from(collect_tool_entries(&manager.tools_dir()).unwrap());

    let taken = manager.take_oldest(&mut entries, &mut Vec::new());

    assert!(!tool.exists());
    assert_eq!(taken.len(), 1);
    assert!(taken[0].path.starts_with(manager.evicted_dir()));
    assert!(!taken[0].path.starts_with(manager.tools_dir()));
    assert!(taken[0].path.join("index.js").exists());
}
