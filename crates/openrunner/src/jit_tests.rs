use serde_json::{Value, json};

use openrunner_protocol::config_refresh::ConfigType;

use super::*;
use crate::files::FileError;
use crate::registration::{OAuthCredentials, RegistrationDir, RsaParameters};

const FIXTURE: &str = include_str!("../../../tests/fixtures/protocol/source/jitconfig.json");

const CLIENT_ID: &str = "00000000-0000-4000-8000-000000000001";
const AUTH_URL: &str = "https://tokenghub.actions.githubusercontent.com/_apis/oauth2/token/00000000-0000-4000-8000-000000000002";

/// A `.runner` with the field names the fixture lists (`PascalCase`, as a
/// generate-jitconfig answer holds them) and the byte order mark the
/// official runner writes. As in a measured answer, every value is text and
/// `PoolName` is null. `GitHubUrl` is empty, as `ConfigurationStore.cs:86`
/// allows for a JIT runner.
fn jit_runner() -> String {
    let fields: Vec<String> = serde_json::from_value(fixture()["runner_fields"].clone()).unwrap();
    let values = [
        ("AgentId", json!("7")),
        ("AgentName", json!("example-runner")),
        ("DisableUpdate", json!("True")),
        ("Ephemeral", json!("True")),
        ("GitHubUrl", json!("")),
        ("PoolId", json!("1")),
        ("PoolName", Value::Null),
        (
            "ServerUrl",
            json!("https://pipelines.actions.githubusercontent.com/example-tenant/"),
        ),
        (
            "ServerUrlV2",
            json!("https://broker.actions.githubusercontent.com/"),
        ),
        ("UseV2Flow", json!("true")),
        ("WorkFolder", json!("_work")),
    ];
    assert_eq!(
        fields,
        values
            .iter()
            .map(|(k, _)| (*k).to_owned())
            .collect::<Vec<_>>()
    );
    let object: serde_json::Map<String, Value> =
        values.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
    format!("\u{feff}{}", Value::Object(object))
}

fn credentials() -> String {
    json!({
        "Scheme": "OAuth",
        "Data": {
            "ClientId": CLIENT_ID,
            "AuthorizationUrl": AUTH_URL,
            "RequireFipsCryptography": "True",
            "EnableAuthMigrationByDefault": "true",
            "AuthorizationUrlV2": AUTH_URL_V2
        }
    })
    .to_string()
}

const AUTH_URL_V2: &str = "https://token-v2.example.com/_apis/oauth2/token";

const RSA: &str = "{\"modulus\": \"AQID\", \"exponent\": \"AQAB\", \"d\": \"BAU=\", \"p\": \"Bgc=\", \"q\": \"CAk=\", \"dp\": \"Cgs=\", \"dq\": \"DA0=\", \"inverseQ\": \"Dg8=\"}";

fn fixture() -> Value {
    serde_json::from_str(FIXTURE).unwrap()
}

/// Both base64 layers around `files`, in the order given.
fn encode(files: &[(&str, &[u8])]) -> String {
    let members: Vec<String> = files
        .iter()
        .map(|(name, bytes)| format!("{}:{}", json!(name), json!(BASE64.encode(bytes))))
        .collect();
    BASE64.encode(format!("{{{}}}", members.join(",")))
}

pub(crate) fn valid_files() -> [(String, Vec<u8>); 3] {
    [
        (RUNNER_FILE.to_owned(), jit_runner().into_bytes()),
        (CREDENTIALS_FILE.to_owned(), credentials().into_bytes()),
        (RSA_PARAMS_FILE.to_owned(), RSA.as_bytes().to_vec()),
    ]
}

pub(crate) fn encode_owned(files: &[(String, Vec<u8>)]) -> String {
    let borrowed: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
        .collect();
    encode(&borrowed)
}

fn with_file(name: &str, bytes: &[u8]) -> String {
    let mut files = valid_files().to_vec();
    if let Some(file) = files.iter_mut().find(|(n, _)| n == name) {
        file.1 = bytes.to_vec();
    }
    encode_owned(&files)
}

fn invalid(error: RegistrationError) -> (PathBuf, String) {
    match error {
        RegistrationError::Invalid { path, reason } => (path, reason),
        other => panic!("expected an Invalid error, got {other}"),
    }
}

#[test]
fn the_three_files_are_read_through_both_base64_layers() {
    let registration = decode(&encode_owned(&valid_files())).unwrap();
    let settings = &registration.settings;
    assert_eq!(settings.agent_id, 7);
    assert_eq!(settings.agent_name, "example-runner");
    assert_eq!(settings.pool_id, 1);
    assert_eq!(settings.pool_name, None);
    assert!(settings.options.ephemeral && settings.options.disable_update);
    assert_eq!(settings.github_url.as_deref(), Some(""));
    assert!(settings.flow.use_v2_flow);
    assert_eq!(
        settings.server_url_v2.as_deref(),
        Some("https://broker.actions.githubusercontent.com/")
    );
    let expected = OAuthCredentials {
        client_id: CLIENT_ID.to_owned(),
        authorization_url: AUTH_URL.to_owned(),
        oauth_endpoint_url: None,
        require_fips_cryptography: true,
        enable_auth_migration_by_default: true,
        authorization_url_v2: Some(AUTH_URL_V2.to_owned()),
    };
    assert_eq!(registration.credentials, expected);
    let rsa = RsaParameters {
        modulus: vec![1, 2, 3],
        exponent: vec![1, 0, 1],
        d: vec![4, 5],
        p: vec![6, 7],
        q: vec![8, 9],
        dp: vec![10, 11],
        dq: vec![12, 13],
        inverse_q: vec![14, 15],
    };
    assert_eq!(registration.rsa, rsa);
}

#[test]
fn a_decoded_registration_saves_and_loads_unchanged() {
    let registration = decode(&encode_owned(&valid_files())).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = RegistrationDir::new(dir.path());
    store.save(&registration).unwrap();
    assert_eq!(store.load().unwrap(), registration);
    // The file on disk keeps the migration keys a JIT .credentials carries.
    let text = std::fs::read_to_string(dir.path().join(CREDENTIALS_FILE)).unwrap();
    let data = &serde_json::from_str::<Value>(&text).unwrap()["data"];
    assert_eq!(data["enableAuthMigrationByDefault"], "true");
    assert_eq!(data["authorizationUrlV2"], AUTH_URL_V2);
}

#[test]
fn the_decoded_files_stay_in_memory_for_a_config_refresh() {
    // The updater sends .runner and .credentials as File.ReadAllText reads
    // them, so without the byte order mark (RunnerConfigUpdater.cs:81-83,
    // 136-138); a JIT registration has no directory for them.
    let (_, store) = decode_with_store(&encode_owned(&valid_files())).unwrap();
    assert_eq!(store.dir(), None);
    let runner = jit_runner();
    assert_eq!(
        store.original_text(ConfigType::Runner).unwrap(),
        runner.strip_prefix('\u{feff}').unwrap()
    );
    assert_eq!(
        store.original_text(ConfigType::Credentials).unwrap(),
        credentials()
    );
}

#[test]
fn the_fixture_value_reaches_the_runner_file_checks() {
    // The fixture's .runner decodes to {"AgentId":1}, which has no agent name.
    let config = &fixture()["config"];
    let files: Vec<(String, Vec<u8>)> = FILES
        .iter()
        .map(|name| {
            let text = config[*name].as_str().unwrap();
            ((*name).to_owned(), BASE64.decode(text).unwrap())
        })
        .collect();
    let (path, reason) = invalid(decode(&encode_owned(&files)).unwrap_err());
    assert_eq!(path, Path::new("--jitconfig/.runner"));
    assert_eq!(reason, "agentName is missing");
}

#[test]
fn white_space_inside_the_base64_is_ignored() {
    // Convert.FromBase64String ignores space, tab, carriage return and line feed.
    let mut files = valid_files();
    let runner = BASE64.encode(&files[0].1);
    let spaced: String = runner
        .chars()
        .enumerate()
        .flat_map(|(i, c)| (i % 8 == 7).then_some(' ').into_iter().chain([c]))
        .collect();
    files[0].1 = Vec::new();
    let members = format!(
        "{{{}:{},{}:{},{}:{}}}",
        json!(RUNNER_FILE),
        json!(format!("{spaced}\t")),
        json!(CREDENTIALS_FILE),
        json!(BASE64.encode(&files[1].1)),
        json!(RSA_PARAMS_FILE),
        json!(BASE64.encode(&files[2].1)),
    );
    let outer = BASE64.encode(members);
    let mut wrapped = String::new();
    for line in outer.as_bytes().chunks(76) {
        wrapped.push_str(std::str::from_utf8(line).unwrap());
        wrapped.push_str("\r\n");
    }
    assert_eq!(decode(&wrapped).unwrap().settings.agent_id, 7);
}

#[test]
fn a_key_that_is_not_a_registration_file_refuses_the_whole_value() {
    for key in ["../x", ".Runner", "run.sh", ""] {
        let mut files = valid_files().to_vec();
        files.push((key.to_owned(), b"{}".to_vec()));
        let (path, reason) = invalid(decode(&encode_owned(&files)).unwrap_err());
        assert_eq!(path, Path::new("--jitconfig"));
        assert_eq!(reason, format!("{key:?} is not a registration file"));
    }
}

#[test]
fn a_control_character_in_a_key_is_escaped_in_the_error() {
    let mut files = valid_files().to_vec();
    files.push(("\u{1b}[31m".to_owned(), b"{}".to_vec()));
    let (_, reason) = invalid(decode(&encode_owned(&files)).unwrap_err());
    assert!(!reason.contains('\u{1b}'), "{reason}");
}

#[test]
fn every_registration_file_is_required() {
    for missing in FILES {
        let files: Vec<_> = valid_files()
            .into_iter()
            .filter(|(name, _)| name != missing)
            .collect();
        let (path, reason) = invalid(decode(&encode_owned(&files)).unwrap_err());
        assert_eq!(path, Path::new("--jitconfig"));
        assert_eq!(reason, format!("{missing} is missing"));
    }
}

#[test]
fn a_file_given_twice_is_refused() {
    let mut files = valid_files().to_vec();
    files.push(files[1].clone());
    let (_, reason) = invalid(decode(&encode_owned(&files)).unwrap_err());
    assert_eq!(reason, ".credentials appears twice");
}

#[test]
fn values_that_do_not_decode_are_refused() {
    let (path, reason) = invalid(decode("not base64!").unwrap_err());
    assert_eq!(
        (path.as_path(), reason.as_str()),
        (Path::new("--jitconfig"), "not base64")
    );
    // Convert.FromBase64String requires the padding: "e30" is "{}" without it.
    assert_eq!(invalid(decode("e30").unwrap_err()).1, "not base64");
    let mut files = valid_files().to_vec();
    files[2].1 = Vec::new();
    let members = format!(
        "{{{}:{},{}:{},{}:\"@@@@\"}}",
        json!(RUNNER_FILE),
        json!(BASE64.encode(&files[0].1)),
        json!(CREDENTIALS_FILE),
        json!(BASE64.encode(&files[1].1)),
        json!(RSA_PARAMS_FILE),
    );
    let (path, reason) = invalid(decode(&BASE64.encode(members)).unwrap_err());
    assert_eq!(path, Path::new("--jitconfig/.credentials_rsaparams"));
    assert_eq!(reason, "not base64");
}

#[test]
fn values_that_are_not_a_json_object_of_strings_are_refused() {
    for text in ["[]", "{\".runner\": 1}", "{", "\"text\""] {
        let error = decode(&BASE64.encode(text)).unwrap_err();
        assert!(
            matches!(error, RegistrationError::Json { .. }),
            "{text}: {error}"
        );
    }
    let (_, reason) = invalid(decode(&BASE64.encode([0xff, 0xfe, b'{'])).unwrap_err());
    assert_eq!(reason, "not UTF-8 text");
}

#[test]
fn a_file_that_is_not_utf8_is_refused() {
    let error = decode(&with_file(RSA_PARAMS_FILE, &[0xff, b'{', b'}'])).unwrap_err();
    assert!(
        matches!(&error, RegistrationError::File(FileError::NotUtf8 { path }) if path == Path::new("--jitconfig/.credentials_rsaparams")),
        "{error}"
    );
}

#[test]
fn a_file_larger_than_the_disk_limit_is_refused() {
    let limit = usize::try_from(MAX_FILE_BYTES).unwrap();
    let error = decode(&with_file(RUNNER_FILE, &vec![b' '; limit + 1])).unwrap_err();
    assert!(
        matches!(&error, RegistrationError::File(FileError::TooLarge { path }) if path == Path::new("--jitconfig/.runner")),
        "{error}"
    );
}

#[test]
fn the_length_limit_admits_three_files_of_the_disk_limit() {
    // The owner's rule: the value may hold three files of MAX_FILE_BYTES
    // after both base64 layers; such a value fails later, on its contents.
    let limit = usize::try_from(MAX_FILE_BYTES).unwrap();
    let files: Vec<(String, Vec<u8>)> = FILES
        .iter()
        .map(|name| ((*name).to_owned(), vec![b' '; limit]))
        .collect();
    let value = encode_owned(&files);
    let error = decode(&value).unwrap_err();
    assert!(matches!(error, RegistrationError::Json { .. }), "{error}");
}

#[test]
fn a_value_longer_than_the_limit_is_refused_before_decoding() {
    let length = usize::try_from(MAX_JIT_CONFIG_BYTES).unwrap() + 1;
    // Not base64 at all: only the length check can name this error.
    let (path, reason) = invalid(decode(&"!".repeat(length)).unwrap_err());
    assert_eq!(path, Path::new("--jitconfig"));
    assert_eq!(reason, format!("longer than {MAX_JIT_CONFIG_BYTES} bytes"));
}

#[test]
fn a_runner_file_with_a_plain_http_broker_url_is_refused() {
    let runner = jit_runner().replace(
        "https://broker.actions.githubusercontent.com/",
        "http://broker.actions.githubusercontent.com/",
    );
    let (path, reason) = invalid(decode(&with_file(RUNNER_FILE, runner.as_bytes())).unwrap_err());
    assert_eq!(path, Path::new("--jitconfig/.runner"));
    assert_eq!(reason, "serverUrlV2 is not an https URL");
}
