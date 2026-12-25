use std::fs;
use std::io;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use super::{
    NAME_LIMIT, PrepareError, cgroup, check_workspace_empty, clean_temp, enforces, foreign_owned,
    init_temp, is_dir_empty, mount, set_up, workspace, workspace_name,
};
use crate::container::Directories;

fn directories(root: &Path) -> Directories {
    Directories::new(root.join("work/r1"), root.join("externals"), &|_| None)
}

/// The effective user id of the test process.
#[cfg(unix)]
fn own_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// A process on Windows has no user id, and the walk asks for none.
#[cfg(windows)]
fn own_uid() -> u32 {
    0
}

fn temp_dir() -> tempfile::TempDir {
    let Ok(dir) = tempfile::tempdir() else {
        panic!("create temp dir");
    };
    dir
}

#[test]
fn a_missing_path_has_no_foreign_entry() {
    let dir = temp_dir();
    assert!(!foreign_owned(&dir.path().join("missing"), own_uid()));
}

/// The walk reaches a file two levels down: the tree is the test user's, and
/// any other user finds it foreign.
#[cfg(unix)]
#[test]
fn a_tree_is_foreign_only_to_another_user() {
    let dir = temp_dir();
    assert!(fs::create_dir_all(dir.path().join("go/1.0.0")).is_ok());
    assert!(fs::write(dir.path().join("go/1.0.0/bin"), b"x").is_ok());
    assert!(!foreign_owned(dir.path(), own_uid()));
    assert!(foreign_owned(dir.path(), own_uid().wrapping_add(1)));
}

/// A directory the walk cannot list counts as foreign, so its owner is restored.
#[cfg(unix)]
#[test]
fn a_directory_that_cannot_be_listed_counts_as_foreign() {
    let dir = temp_dir();
    let locked = dir.path().join("locked");
    assert!(fs::create_dir(&locked).is_ok());
    assert!(fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).is_ok());
    let found = foreign_owned(dir.path(), own_uid());
    assert!(fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).is_ok());
    assert!(found);
}

/// A symlink is an entry of its own: the walk does not enter the directory
/// it points to, here one the walk could not list.
#[cfg(unix)]
#[test]
fn the_walk_does_not_follow_a_symlink() {
    let (dir, outside) = (temp_dir(), temp_dir());
    let locked = outside.path().join("locked");
    assert!(fs::create_dir(&locked).is_ok());
    assert!(std::os::unix::fs::symlink(&locked, dir.path().join("link")).is_ok());
    assert!(fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).is_ok());
    let found = foreign_owned(dir.path(), own_uid());
    assert!(fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).is_ok());
    assert!(!found);
}

#[test]
fn the_workspace_name_is_the_text_after_the_last_slash() {
    // The name is the text after the last `/`, so a name without a slash is
    // taken whole.
    for (repository, name) in [
        ("owner/repo", "repo"),
        ("owner/Repo.git_2-x", "Repo.git_2-x"),
        ("repo", "repo"),
        ("a/b/c", "c"),
        ("owner/.github", ".github"),
        ("owner/...", "..."),
    ] {
        assert_eq!(workspace_name(repository), Ok(name), "{repository}");
    }
    let longest = format!("owner/{}", "a".repeat(NAME_LIMIT));
    assert_eq!(workspace_name(&longest).map(str::len), Ok(NAME_LIMIT));
}

#[test]
fn a_workspace_name_that_is_not_one_plain_directory_name_is_refused() {
    let long = format!("owner/{}", "a".repeat(NAME_LIMIT + 1));
    for repository in [
        "",
        "owner/",
        "owner/.",
        "owner/..",
        "owner/a b",
        "owner/a\nb",
        "owner/a\rb",
        "owner/a\0b",
        "owner/a\\b",
        "owner/a:b",
        "owner/ş",
        "owner/a\u{2028}b",
        &long,
    ] {
        assert_eq!(
            workspace_name(repository),
            Err(PrepareError::Workspace),
            "{repository:?}"
        );
    }
}

#[test]
fn the_workspace_is_the_name_twice_under_work() {
    assert_eq!(
        workspace(Path::new("/srv/work/r1"), "repo"),
        PathBuf::from("/srv/work/r1/repo/repo")
    );
}

#[test]
fn set_up_makes_the_directories_of_the_job() {
    let root = tempfile::tempdir().unwrap();
    let dirs = directories(root.path());
    let made = set_up(&dirs, "repo").unwrap();
    assert_eq!(made, root.path().join("work/r1/repo/repo"));
    for path in [
        dirs.work.clone(),
        dirs.tools.clone(),
        dirs.temp(),
        dirs.externals.clone(),
        dirs.actions(),
        dirs.work.join("repo"),
        made,
        dirs.github_workflow(),
    ] {
        assert!(path.is_dir(), "{}", path.display());
    }
    assert!(!dirs.github_home().exists());
}

/// The set up makes a directory only when it is missing, and it does not
/// empty the temp directory.
#[test]
fn set_up_keeps_what_the_directories_hold() {
    let root = tempfile::tempdir().unwrap();
    let dirs = directories(root.path());
    let space = workspace(&dirs.work, "repo");
    fs::create_dir_all(&space).unwrap();
    fs::create_dir_all(dirs.temp()).unwrap();
    fs::write(space.join("kept"), b"x").unwrap();
    fs::write(dirs.temp().join("kept"), b"x").unwrap();
    set_up(&dirs, "repo").unwrap();
    assert!(space.join("kept").is_file());
    assert!(dirs.temp().join("kept").is_file());
}

#[test]
fn a_work_directory_that_cannot_be_made_fails_the_set_up() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("work"), b"a file").unwrap();
    let dirs = directories(root.path());
    let Err(PrepareError::Directory(text)) = set_up(&dirs, "repo") else {
        panic!("the set up went on past a file in the way");
    };
    assert!(
        text.starts_with(&format!(
            "Cannot create the directory '{}': ",
            dirs.work.display()
        )),
        "{text}"
    );
}

/// A directory above work that does not list fails the set up with the
/// permission text.
#[cfg(unix)]
#[test]
fn a_directory_above_work_that_cannot_be_read_fails_the_set_up() {
    let root = tempfile::tempdir().unwrap();
    let locked = root.path().join("work");
    fs::create_dir(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o300)).unwrap();
    let dirs = directories(root.path());
    let result = set_up(&dirs, "repo");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
    let Err(PrepareError::Directory(text)) = result else {
        panic!("an unreadable parent passed: {result:?}");
    };
    let expected = format!(
        "Permission to read the directory contents is required for '{}' and each directory up the hierarchy. ",
        dirs.work.display()
    );
    assert!(text.starts_with(&expected), "{text}");
    assert!(!dirs.temp().exists());
}

#[test]
fn mount_makes_the_home_and_workflow_directories() {
    let root = tempfile::tempdir().unwrap();
    let dirs = directories(root.path());
    mount(&dirs).unwrap();
    assert!(dirs.github_home().is_dir());
    assert!(dirs.github_workflow().is_dir());
}

#[test]
fn a_mount_directory_that_cannot_be_made_fails_the_mount() {
    let root = tempfile::tempdir().unwrap();
    let dirs = directories(root.path());
    fs::create_dir_all(&dirs.work).unwrap();
    fs::write(dirs.temp(), b"a file").unwrap();
    let Err(PrepareError::Directory(text)) = mount(&dirs) else {
        panic!("the mount went on past a file in the way");
    };
    assert!(
        text.starts_with(&format!(
            "Cannot create the directory '{}': ",
            dirs.github_home().display()
        )),
        "{text}"
    );
}

#[test]
fn the_enforce_file_says_whether_selinux_enforces() {
    // The kernel writes the mode as a number; a missing file means SELinux
    // is not there.
    for (read, expected) in [
        (Ok(b"1".to_vec()), true),
        (Ok(b"1\n".to_vec()), true),
        (Ok(b"0".to_vec()), false),
        (Ok(b"0\n".to_vec()), false),
        (Err(io::Error::from(io::ErrorKind::NotFound)), false),
    ] {
        assert_eq!(enforces(read), Ok(expected));
    }
}

#[test]
fn an_enforce_file_that_cannot_be_read_or_holds_anything_else_is_refused() {
    for read in [
        Ok(b"".to_vec()),
        Ok(b"2".to_vec()),
        Ok(b"1\n\n".to_vec()),
        Ok(b" 1".to_vec()),
        Ok(b"10".to_vec()),
        Err(io::Error::from(io::ErrorKind::PermissionDenied)),
    ] {
        let result = enforces(read);
        assert!(
            matches!(result, Err(PrepareError::Enforce(_))),
            "{result:?}"
        );
    }
}

/// Every read error of `/proc/1/cgroup` fails the step, a missing file
/// included.
#[test]
fn every_cgroup_read_error_fails_the_step() {
    for kind in [io::ErrorKind::NotFound, io::ErrorKind::PermissionDenied] {
        let result = cgroup(Err(io::Error::from(kind)));
        assert!(matches!(result, Err(PrepareError::Cgroup(_))), "{result:?}");
    }
    assert_eq!(
        cgroup(Ok(b"0::/init.scope\n".to_vec())),
        Ok(b"0::/init.scope\n".to_vec())
    );
}

/// A file with the read-only mark of Windows cannot be removed while it has
/// the mark, so the clearing takes the mark away first.
#[cfg(windows)]
#[test]
fn init_temp_removes_a_file_and_a_directory_with_the_read_only_mark() {
    let root = tempfile::tempdir().unwrap();
    let temp = root.path().join("_temp");
    let nested = temp.join("nested");
    fs::create_dir_all(&nested).unwrap();
    let marked = nested.join("readonly.txt");
    fs::write(&marked, b"stale").unwrap();
    for path in [&marked, &nested] {
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(path, permissions).unwrap();
    }
    init_temp(&temp).unwrap();
    assert!(temp.is_dir());
    assert_eq!(fs::read_dir(&temp).unwrap().count(), 0);
}

/// Every account can make a junction, so a job can leave one behind.
#[cfg(windows)]
#[test]
fn a_junction_goes_and_what_it_leads_to_stays() {
    let root = tempfile::tempdir().unwrap();
    let temp = root.path().join("_temp");
    let outside = root.path().join("outside");
    let kept = outside.join("kept.txt");
    fs::create_dir_all(temp.join("nested")).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(&kept, b"keep").unwrap();
    let junction = |at: &Path| {
        let mut command = std::process::Command::new("cmd");
        command.args(["/D", "/C", "mklink", "/J"]).arg(at);
        assert!(command.arg(&outside).output().unwrap().status.success());
    };
    junction(&temp.join("link"));
    junction(&temp.join("nested").join("link"));
    clean_temp(&temp);
    assert_eq!(fs::read_dir(&temp).unwrap().count(), 0);
    assert!(kept.is_file());

    junction(&temp.join("link"));
    crate::modes::remove_entry(&temp.join("link")).unwrap();
    assert!(!temp.join("link").exists());
    junction(&temp.join("link"));
    crate::modes::remove_entry(&temp).unwrap();
    assert!(!temp.exists());
    assert!(kept.is_file());

    junction(&temp);
    clean_temp(&temp);
    assert!(kept.is_file());
}

#[test]
fn a_link_to_a_directory_goes_and_the_directory_stays() {
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    #[cfg(windows)]
    use std::os::windows::fs::symlink_dir as symlink;
    let root = tempfile::tempdir().unwrap();
    let temp = root.path().join("_temp");
    let outside = root.path().join("outside");
    fs::create_dir(&temp).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("kept.txt"), b"keep").unwrap();
    symlink(&outside, temp.join("link")).unwrap();
    clean_temp(&temp);
    assert_eq!(fs::read_dir(&temp).unwrap().count(), 0);
    assert!(outside.join("kept.txt").is_file());
}

#[cfg(unix)]
#[test]
fn init_and_clean_temp_clear_nested_and_readonly_files_without_following_symlinks() {
    let Ok(root) = tempfile::tempdir() else {
        panic!("create temp dir");
    };
    let temp = root.path().join("_temp");
    let outside = root.path().join("outside");
    assert!(fs::create_dir_all(&outside).is_ok());
    assert!(fs::write(outside.join("kept.txt"), b"keep").is_ok());

    let nested = temp.join("nested");
    assert!(fs::create_dir_all(&nested).is_ok());
    let ro_file = nested.join("readonly.txt");
    assert!(fs::write(&ro_file, b"stale").is_ok());
    assert!(fs::set_permissions(&ro_file, fs::Permissions::from_mode(0o444)).is_ok());
    assert!(fs::set_permissions(&nested, fs::Permissions::from_mode(0o555)).is_ok());
    assert!(std::os::unix::fs::symlink(&outside, temp.join("link")).is_ok());

    assert!(init_temp(&temp).is_ok());
    assert!(temp.is_dir());
    let Ok(entries) = fs::read_dir(&temp) else {
        panic!("read temp");
    };
    assert_eq!(entries.count(), 0);
    assert!(outside.join("kept.txt").is_file());

    assert!(fs::write(temp.join("after.txt"), b"x").is_ok());
    clean_temp(&temp);
    assert!(temp.is_dir());
    let Ok(after) = fs::read_dir(&temp) else {
        panic!("read temp after clean");
    };
    assert_eq!(after.count(), 0);

    clean_temp(&root.path().join("missing"));
}

#[test]
fn is_dir_empty_and_check_workspace_empty_handle_files_dotfiles_and_missing() {
    let Ok(root) = tempfile::tempdir() else {
        panic!("create temp dir");
    };
    let ws = root.path().join("ws");
    assert!(fs::create_dir_all(&ws).is_ok());
    assert_eq!(is_dir_empty(&ws).ok(), Some(true));
    assert_eq!(check_workspace_empty(&ws), Ok(()));

    assert!(fs::write(ws.join(".hidden"), b"1").is_ok());
    assert_eq!(is_dir_empty(&ws).ok(), Some(false));
    let Err(PrepareError::Directory(msg)) = check_workspace_empty(&ws) else {
        panic!("dotfile should fail check_workspace_empty");
    };
    assert!(msg.contains("is not empty after cleanup"), "{msg}");

    assert!(fs::remove_file(ws.join(".hidden")).is_ok());
    assert!(fs::write(ws.join("file.txt"), b"2").is_ok());
    assert_eq!(is_dir_empty(&ws).ok(), Some(false));
    assert!(matches!(
        check_workspace_empty(&ws),
        Err(PrepareError::Directory(_))
    ));

    let missing = root.path().join("missing");
    assert!(is_dir_empty(&missing).is_err());
    let Err(PrepareError::Directory(err_msg)) = check_workspace_empty(&missing) else {
        panic!("missing dir should fail check_workspace_empty");
    };
    assert!(
        err_msg.contains("Cannot verify workspace directory"),
        "{err_msg}"
    );
}
