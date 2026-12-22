use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::registration::{
    CREDENTIALS_FILE, OAuthCredentials, RSA_PARAMS_FILE, RUNNER_FILE, RsaParameters, RunnerSettings,
};

fn registration(agent_id: u64) -> Registration {
    Registration {
        settings: RunnerSettings {
            agent_id,
            agent_name: "example-runner".to_owned(),
            pool_id: 1,
            server_url_v2: Some("https://broker.actions.githubusercontent.com/".to_owned()),
            ..RunnerSettings::default()
        },
        credentials: OAuthCredentials {
            client_id: "00000000-0000-4000-8000-000000000001".to_owned(),
            authorization_url: "https://token.example.com/oauth".to_owned(),
            oauth_endpoint_url: None,
            require_fips_cryptography: true,
            enable_auth_migration_by_default: false,
            authorization_url_v2: None,
        },
        rsa: RsaParameters {
            modulus: vec![1, 2, 3],
            exponent: vec![1, 0, 1],
            d: vec![4, 5],
            p: vec![6, 7],
            q: vec![8, 9],
            dp: vec![10, 11],
            dq: vec![12, 13],
            inverse_q: vec![14, 15],
        },
    }
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn a_new_registration_lands_in_its_own_private_directory() {
    let data = tempfile::tempdir().unwrap();
    let store = Registrations::new(data.path());
    let dir = store
        .prepare("example-runner", false)
        .unwrap()
        .commit(&registration(7))
        .unwrap();
    assert_eq!(dir, data.path().join("registrations/example-runner"));
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(&data.path().join("registrations")), 0o700);
    for name in [RUNNER_FILE, CREDENTIALS_FILE, RSA_PARAMS_FILE] {
        assert_eq!(mode(&dir.join(name)), 0o600, "{name}");
    }
    assert_eq!(RegistrationDir::new(&dir).load().unwrap(), registration(7));
    // Nothing else is left beside it.
    assert_eq!(
        names(&data.path().join("registrations")),
        ["example-runner"]
    );
}

#[test]
fn an_existing_registration_needs_replace() {
    let data = tempfile::tempdir().unwrap();
    let store = Registrations::new(data.path());
    store
        .prepare("a", false)
        .unwrap()
        .commit(&registration(7))
        .unwrap();
    let error = store.prepare("a", false).unwrap_err();
    assert!(
        matches!(&error, StoreError::Exists { path } if *path == store.dir("a")),
        "{error}"
    );
    assert!(error.to_string().contains("--replace"));
    // The refusal creates no staging directory.
    assert_eq!(names(&data.path().join("registrations")), ["a"]);
}

#[test]
fn replace_swaps_the_directory_and_removes_the_old_one() {
    let data = tempfile::tempdir().unwrap();
    let store = Registrations::new(data.path());
    store
        .prepare("a", false)
        .unwrap()
        .commit(&registration(7))
        .unwrap();
    fs::write(store.dir("a").join("extra"), b"old").unwrap();
    let dir = store
        .prepare("a", true)
        .unwrap()
        .commit(&registration(8))
        .unwrap();
    assert_eq!(RegistrationDir::new(&dir).load().unwrap(), registration(8));
    assert!(!dir.join("extra").exists());
    assert_eq!(names(&data.path().join("registrations")), ["a"]);
}

#[test]
fn replace_without_an_existing_directory_writes_a_new_one() {
    let data = tempfile::tempdir().unwrap();
    let store = Registrations::new(data.path());
    let dir = store
        .prepare("a", true)
        .unwrap()
        .commit(&registration(7))
        .unwrap();
    assert_eq!(RegistrationDir::new(&dir).load().unwrap(), registration(7));
}

#[test]
fn a_left_staging_or_old_directory_stops_the_configure() {
    for leftover in [".a.new", ".a.old"] {
        let data = tempfile::tempdir().unwrap();
        let root = data.path().join("registrations");
        fs::create_dir_all(root.join(leftover)).unwrap();
        let store = Registrations::new(data.path());
        let error = store.prepare("a", true).unwrap_err();
        assert!(
            matches!(&error, StoreError::Leftover { path } if *path == root.join(leftover)),
            "{error}"
        );
        assert_eq!(names(&root), [leftover]);
        assert_eq!(store.leftovers().unwrap(), [root.join(leftover)]);
    }
}

#[test]
fn leftovers_list_only_staging_and_old_directories() {
    let data = tempfile::tempdir().unwrap();
    let store = Registrations::new(data.path());
    assert_eq!(store.leftovers().unwrap(), Vec::<PathBuf>::new());
    let root = data.path().join("registrations");
    for name in [".b.old", ".a.new", "a", ".hidden"] {
        fs::create_dir_all(root.join(name)).unwrap();
    }
    assert_eq!(
        store.leftovers().unwrap(),
        [root.join(".a.new"), root.join(".b.old")]
    );
}

#[test]
fn names_outside_the_allowed_characters_are_refused_before_any_directory() {
    let data = tempfile::tempdir().unwrap();
    let store = Registrations::new(data.path());
    for name in ["", ".", "..", "a/b", "../a", "a b", "\u{fc}", "a\n"] {
        let error = store.prepare(name, true).unwrap_err();
        assert!(
            matches!(&error, StoreError::BadName(n) if n == name),
            "{name:?}: {error}"
        );
    }
    assert!(!data.path().join("registrations").exists());
    for name in ["a", "A-b_c.d", "runner.1"] {
        check_name(name).unwrap();
    }
}

#[test]
fn a_new_registration_cannot_have_a_name_that_is_never_listed() {
    let data = tempfile::tempdir().unwrap();
    let store = Registrations::new(data.path());
    for name in [".a", "..a", ".a.new"] {
        for error in [
            store.check(name, true).unwrap_err(),
            store.prepare(name, true).unwrap_err(),
        ] {
            assert!(
                matches!(&error, StoreError::BadName(n) if n == name),
                "{name:?}: {error}"
            );
        }
        assert!(!data.path().join("registrations").exists(), "{name:?}");
    }
    // The work directory of a repository may have such a name.
    check_name(".github").unwrap();
}

#[test]
fn discard_removes_the_staging_directory() {
    let data = tempfile::tempdir().unwrap();
    let store = Registrations::new(data.path());
    store.prepare("a", false).unwrap().discard().unwrap();
    assert_eq!(
        names(&data.path().join("registrations")),
        Vec::<String>::new()
    );
}

#[test]
fn a_directory_that_appears_before_commit_is_not_overwritten() {
    let data = tempfile::tempdir().unwrap();
    let store = Registrations::new(data.path());
    let staging = store.prepare("a", false).unwrap();
    fs::create_dir(store.dir("a")).unwrap();
    fs::write(store.dir("a").join("keep"), b"other").unwrap();
    let error = staging.commit(&registration(7)).unwrap_err();
    assert!(matches!(error, StoreError::Exists { .. }), "{error}");
    assert_eq!(fs::read(store.dir("a").join("keep")).unwrap(), b"other");
    assert_eq!(names(&data.path().join("registrations")), ["a"]);
}
