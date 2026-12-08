use std::fs;
use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::files::MAX_FILE_BYTES;

const BOM: &str = "\u{feff}";

/// `.runner` in the shape `config.sh` writes.
const ORIGINAL_RUNNER: &str = "{\"agentId\": 9, \"agentName\": \"example-runner\", \"poolId\": 1, \"serverUrl\": \"https://pipelines.actions.githubusercontent.com/example-tenant/\", \"serverUrlV2\": \"https://broker.actions.githubusercontent.com/\"}";

/// A refreshed `.runner`: the same runner with another broker URL, in the
/// `PascalCase` the service writes.
const REFRESHED_RUNNER: &str = "{\"AgentId\": 9, \"AgentName\": \"example-runner\", \"PoolId\": 1, \"ServerUrl\": \"https://pipelines.actions.githubusercontent.com/example-tenant/\", \"ServerUrlV2\": \"https://broker.actions.githubusercontent.com/v2/\"}";

const CLIENT_ID: &str = "00000000-0000-4000-8000-000000000001";
const AUTH_URL: &str =
    "https://tokenghub.actions.githubusercontent.com/_apis/oauth2/token/example-tenant";
const AUTH_URL_V2: &str = "https://tokenghub.actions.githubusercontent.com/_apis/oauth2/token/v2";

fn credentials(scheme: &str, data: &str) -> String {
    format!("{{\"scheme\": {scheme}, \"data\": {{{data}}}}}")
}

fn oauth_data() -> String {
    format!("\"clientId\": \"{CLIENT_ID}\", \"authorizationUrl\": \"{AUTH_URL}\"")
}

/// Refreshed credentials with the V2 token URL and a key `OpenRunner` does
/// not read.
fn refreshed_credentials() -> String {
    credentials(
        "\"OAuth\"",
        &format!(
            "{}, \"authorizationUrlV2\": \"{AUTH_URL_V2}\", \"futureKey\": \"kept\"",
            oauth_data()
        ),
    )
}

fn put(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    fs::write(&path, text).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
}

fn dir_store() -> (tempfile::TempDir, ConfigStore) {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), RUNNER_FILE, &format!("{BOM}{ORIGINAL_RUNNER}"));
    put(
        dir.path(),
        CREDENTIALS_FILE,
        &credentials("\"OAuth\"", &oauth_data()),
    );
    let store = ConfigStore::Dir(dir.path().to_path_buf());
    (dir, store)
}

fn memory_store() -> ConfigStore {
    ConfigStore::memory(
        ORIGINAL_RUNNER.to_owned(),
        credentials("\"OAuth\"", &oauth_data()),
    )
}

fn broker_url(store: &ConfigStore) -> Option<String> {
    store.migrated_settings().unwrap().unwrap().server_url_v2
}

#[test]
fn without_migrated_files_there_is_nothing_to_take() {
    // GetMigratedCredentials returns null and IsMigratedConfigured is false
    // when the file does not exist (ConfigurationStore.cs:252-278).
    let (_dir, store) = dir_store();
    for store in [store, memory_store()] {
        assert_eq!(store.migrated_settings().unwrap(), None);
        assert_eq!(store.migrated_credentials().unwrap(), None);
    }
}

#[test]
fn the_original_text_is_read_without_the_byte_order_mark() {
    // File.ReadAllText drops the byte order mark (RunnerConfigUpdater.cs:81-83).
    let (_dir, store) = dir_store();
    assert_eq!(
        store.original_text(ConfigType::Runner).unwrap(),
        ORIGINAL_RUNNER
    );
    let memory = memory_store();
    assert_eq!(
        memory.original_text(ConfigType::Runner).unwrap(),
        ORIGINAL_RUNNER
    );
    let expected = credentials("\"OAuth\"", &oauth_data());
    assert_eq!(
        memory.original_text(ConfigType::Credentials).unwrap(),
        expected
    );
}

#[test]
fn a_saved_runner_file_is_read_back_and_kept_private() {
    let (dir, mut store) = dir_store();
    store
        .save_migrated(ConfigType::Runner, &format!("{BOM}{REFRESHED_RUNNER}"))
        .unwrap();
    let path = dir.path().join(".runner_migrated");
    assert_eq!(fs::read_to_string(&path).unwrap(), REFRESHED_RUNNER);
    let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    let expected = Some("https://broker.actions.githubusercontent.com/v2/".to_owned());
    assert_eq!(broker_url(&store), expected);
    // The original stays as it was.
    assert_eq!(
        store.original_text(ConfigType::Runner).unwrap(),
        ORIGINAL_RUNNER
    );

    let mut memory = memory_store();
    memory
        .save_migrated(ConfigType::Runner, REFRESHED_RUNNER)
        .unwrap();
    assert_eq!(broker_url(&memory), expected);
    assert_eq!(
        memory.original_text(ConfigType::Runner).unwrap(),
        ORIGINAL_RUNNER
    );
}

#[test]
fn saved_credentials_keep_every_data_key() {
    // The migration reads authorizationUrlV2 from the saved file
    // (RunnerConfigUpdater.cs:162-174), so no data key may be lost.
    let (dir, mut store) = dir_store();
    let text = refreshed_credentials();
    store.save_migrated(ConfigType::Credentials, &text).unwrap();
    let saved = fs::read_to_string(dir.path().join(".credentials_migrated")).unwrap();
    assert_eq!(saved, text);
    let mut memory = memory_store();
    memory
        .save_migrated(ConfigType::Credentials, &text)
        .unwrap();
    for store in [store, memory] {
        let taken = store.migrated_credentials().unwrap().unwrap();
        assert_eq!(taken.client_id, CLIENT_ID);
        assert_eq!(taken.authorization_url_v2.as_deref(), Some(AUTH_URL_V2));
    }
}

#[test]
fn only_the_oauth_scheme_replaces_the_credentials() {
    // `migratedCred.Scheme == Constants.Configuration.OAuth` compares with
    // case, and a missing or null scheme is null (CredentialManager.cs:53-58).
    let (dir, store) = dir_store();
    for scheme in ["\"oauth\"", "\"OAUTH\"", "\"Basic\"", "null"] {
        put(
            dir.path(),
            ".credentials_migrated",
            &credentials(scheme, &oauth_data()),
        );
        assert_eq!(store.migrated_credentials().unwrap(), None, "{scheme}");
    }
    put(
        dir.path(),
        ".credentials_migrated",
        &format!("{{\"data\": {{{}}}}}", oauth_data()),
    );
    assert_eq!(store.migrated_credentials().unwrap(), None);
}

#[test]
fn a_migrated_credentials_file_that_cannot_be_taken_is_an_error() {
    // LoadObject throws on a file that does not parse, and an OAuth
    // credential without clientId fails (OAuthCredential.cs:39-47).
    let (dir, store) = dir_store();
    let bad = [
        "{\"scheme\": \"OAuth\", \"data\": {".to_owned(),
        credentials(
            "\"OAuth\"",
            &format!("\"authorizationUrl\": \"{AUTH_URL}\""),
        ),
        credentials("{}", &oauth_data()),
        format!(
            "{{\"scheme\": \"OAuth\", \"Scheme\": \"OAuth\", \"data\": {{{}}}}}",
            oauth_data()
        ),
        credentials(
            "\"OAuth\"",
            &format!(
                "\"clientId\": \"{CLIENT_ID}\", \"authorizationUrl\": \"http://tokenghub.actions.githubusercontent.com/\""
            ),
        ),
    ];
    for text in bad {
        put(dir.path(), ".credentials_migrated", &text);
        assert!(store.migrated_credentials().is_err(), "{text}");
    }
}

#[test]
fn a_migrated_settings_file_that_cannot_be_read_is_an_error() {
    let (dir, store) = dir_store();
    let path = dir.path().join(".runner_migrated");
    for text in ["{\"agentId\": 9,", "{\"agentName\": \"example-runner\"}"] {
        put(dir.path(), ".runner_migrated", text);
        assert!(store.migrated_settings().is_err(), "{text}");
    }
    put(dir.path(), ".runner_migrated", REFRESHED_RUNNER);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(store.migrated_settings().is_err());
}

/// Texts the readers refuse, by kind.
fn refused_texts() -> Vec<(ConfigType, String)> {
    let oversized = format!(
        "{{\"agentId\": 9, \"agentName\": \"{}\"}}",
        "a".repeat(usize::try_from(MAX_FILE_BYTES).unwrap())
    );
    vec![
        (ConfigType::Runner, "{\"agentId\": 9,".to_owned()),
        (ConfigType::Runner, "\"e30=\"".to_owned()),
        (
            ConfigType::Runner,
            REFRESHED_RUNNER.replace("https://broker", "http://broker"),
        ),
        (
            ConfigType::Runner,
            REFRESHED_RUNNER.replace("{\"AgentId\": 9,", "{\"AgentId\": 9, \"agentId\": 8,"),
        ),
        (ConfigType::Runner, oversized),
        (
            ConfigType::Credentials,
            credentials("\"oauth\"", &oauth_data()),
        ),
        (
            ConfigType::Credentials,
            credentials("\"OAuth\"", &format!("\"clientId\": \"{CLIENT_ID}\"")),
        ),
    ]
}

/// The kept migrated text of `kind`, or `None`.
fn kept(store: &ConfigStore, kind: ConfigType) -> Option<String> {
    store.migrated_text(kind).unwrap().1
}

#[test]
fn a_refused_text_keeps_nothing() {
    for (kind, text) in refused_texts() {
        let (dir, mut store) = dir_store();
        let mut memory = memory_store();
        for store in [&mut store, &mut memory] {
            assert!(store.save_migrated(kind, &text).is_err(), "{text:.80}");
            assert_eq!(kept(store, kind), None, "{text:.80}");
        }
        let names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 2, "{names:?}");
    }
}

#[test]
fn a_refused_text_leaves_the_kept_file_as_it_was() {
    for (kind, text) in refused_texts() {
        let good = match kind {
            ConfigType::Runner => REFRESHED_RUNNER.to_owned(),
            ConfigType::Credentials => refreshed_credentials(),
        };
        let (_dir, mut store) = dir_store();
        let mut memory = memory_store();
        for store in [&mut store, &mut memory] {
            store.save_migrated(kind, &good).unwrap();
            assert!(store.save_migrated(kind, &text).is_err(), "{text:.80}");
            assert_eq!(kept(store, kind), Some(good.clone()), "{text:.80}");
        }
    }
}
