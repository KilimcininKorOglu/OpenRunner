use std::fs;

use super::*;
use crate::test_files::{PermissionsExt, is_shared, mode, set_mode};

const CLIENT_ID: &str = "00000000-0000-4000-8000-000000000001";
const AUTH_URL: &str = "https://tokenghub.actions.githubusercontent.com/_apis/oauth2/token/00000000-0000-4000-8000-000000000002";

/// The `.runner` field names of a generate-jitconfig response
/// (`PascalCase`), with example values, written with a byte order mark.
const JIT_RUNNER: &str = "\u{feff}{
  \"AgentId\": 7,
  \"AgentName\": \"example-runner\",
  \"DisableUpdate\": true,
  \"Ephemeral\": true,
  \"GitHubUrl\": \"https://github.com/example/example-repo\",
  \"PoolId\": 1,
  \"PoolName\": \"Default\",
  \"ServerUrl\": \"https://pipelines.actions.githubusercontent.com/example-tenant/\",
  \"ServerUrlV2\": \"https://broker.actions.githubusercontent.com/\",
  \"UseV2Flow\": true,
  \"WorkFolder\": \"_work\"
}";

/// A `.runner` written by registration: camelCase member names, and false
/// and zero values left out.
const CONFIG_SH_RUNNER: &str = "\u{feff}{
  \"agentId\": 9,
  \"agentName\": \"example-runner\",
  \"poolId\": 1,
  \"poolName\": \"Default\",
  \"serverUrl\": \"https://pipelines.actions.githubusercontent.com/example-tenant/\",
  \"gitHubUrl\": \"https://github.com/example/example-repo\",
  \"workFolder\": \"_work\",
  \"useV2Flow\": true,
  \"serverUrlV2\": \"https://broker.actions.githubusercontent.com/\"
}";

fn credentials_with(data: &str) -> String {
    format!("{{\"scheme\": \"OAuth\", \"data\": {{{data}}}}}")
}

/// `.credentials` as registration writes it: camelCase `scheme` and `data`,
/// the OAuth data keys, and bools as `True` or `False`.
fn recorded_credentials() -> String {
    credentials_with(&format!(
        "\"clientId\": \"{CLIENT_ID}\", \"authorizationUrl\": \"{AUTH_URL}\", \"requireFipsCryptography\": \"True\""
    ))
}

const RSA: &str = "{\"modulus\": \"AQID\", \"exponent\": \"AQAB\", \"d\": \"BAU=\", \"p\": \"Bgc=\", \"q\": \"CAk=\", \"dp\": \"Cgs=\", \"dq\": \"DA0=\", \"inverseQ\": \"Dg8=\"}";

fn read(path: &Path) -> String {
    files::read_text(path, Access::Private).unwrap()
}

fn parse_settings(path: &Path) -> Result<RunnerSettings, RegistrationError> {
    settings_from_text(path, &read(path))
}

fn parse_credentials(path: &Path) -> Result<OAuthCredentials, RegistrationError> {
    credentials_from_text(path, &read(path))
}

fn parse_rsa(path: &Path) -> Result<RsaParameters, RegistrationError> {
    rsa_from_text(path, &read(path))
}

fn put(dir: &Path, name: &str, contents: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, contents).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    path
}

fn write_all(dir: &Path, runner: &str, credentials: &str, rsa: &str) {
    put(dir, RUNNER_FILE, runner);
    put(dir, CREDENTIALS_FILE, credentials);
    files::write_sealed(&dir.join(RSA_PARAMS_FILE), rsa.as_bytes()).unwrap();
}

fn reason(err: RegistrationError) -> String {
    match err {
        RegistrationError::Invalid { reason, .. } => reason,
        other => panic!("expected an Invalid error, got {other}"),
    }
}

fn settings_error(text: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    reason(parse_settings(&put(dir.path(), RUNNER_FILE, text)).unwrap_err())
}

fn credentials_error(text: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    reason(parse_credentials(&put(dir.path(), CREDENTIALS_FILE, text)).unwrap_err())
}

fn rsa_error(text: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    reason(parse_rsa(&put(dir.path(), RSA_PARAMS_FILE, text)).unwrap_err())
}

fn read_value(path: &Path) -> serde_json::Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn settings_with_the_jit_fields_and_a_byte_order_mark_load() {
    let dir = tempfile::tempdir().unwrap();
    let settings = parse_settings(&put(dir.path(), RUNNER_FILE, JIT_RUNNER)).unwrap();
    assert_eq!(settings.agent_id, 7);
    assert_eq!(settings.agent_name, "example-runner");
    assert_eq!(settings.pool_id, 1);
    assert!(settings.flow.use_v2_flow);
    assert!(!settings.flow.use_runner_admin_flow);
    assert!(settings.options.ephemeral);
    assert!(settings.options.disable_update);
    assert_eq!(
        settings.server_url_v2.as_deref(),
        Some("https://broker.actions.githubusercontent.com/")
    );
}

/// `.runner` in the shape of a generate-jitconfig answer: every
/// value is a JSON string, the bools in the case GitHub wrote them, and
/// `PoolName` is null. The values are examples.
const JIT_RUNNER_AS_TEXT: &str = "{
  \"AgentId\": \"7\",
  \"AgentName\": \"example-runner\",
  \"DisableUpdate\": \"True\",
  \"Ephemeral\": \"True\",
  \"PoolId\": \"1\",
  \"PoolName\": null,
  \"ServerUrl\": \"https://pipelines.actions.githubusercontent.com/example-tenant/\",
  \"WorkFolder\": \"_work\",
  \"GitHubUrl\": \"https://github.com/example/example-repo\",
  \"ServerUrlV2\": \"https://broker.actions.githubusercontent.com/\",
  \"UseV2Flow\": \"true\"
}";

#[test]
fn settings_with_numbers_and_bools_as_text_load() {
    // JSON text is read into the integer and bool fields.
    let dir = tempfile::tempdir().unwrap();
    let path = put(dir.path(), RUNNER_FILE, JIT_RUNNER_AS_TEXT);
    let settings = parse_settings(&path).unwrap();
    assert_eq!(settings.agent_id, 7);
    assert_eq!(settings.pool_id, 1);
    assert_eq!(settings.pool_name, None);
    assert!(settings.options.disable_update);
    assert!(settings.options.ephemeral);
    assert!(settings.flow.use_v2_flow);
    assert!(!settings.flow.use_runner_admin_flow);
}

#[test]
fn numbers_as_text_take_white_space_and_one_sign() {
    // Leading and trailing white space and a leading sign are taken.
    let dir = tempfile::tempdir().unwrap();
    let text = JIT_RUNNER_AS_TEXT
        .replace("\"AgentId\": \"7\"", "\"AgentId\": \" +7\\t\"")
        .replace("\"PoolId\": \"1\"", "\"PoolId\": \"-1\"");
    let settings = parse_settings(&put(dir.path(), RUNNER_FILE, &text)).unwrap();
    assert_eq!(settings.agent_id, 7);
    assert_eq!(settings.pool_id, -1);
}

#[test]
fn bools_as_text_match_without_case() {
    // A bool word is read without case and with white space around it.
    let dir = tempfile::tempdir().unwrap();
    let text = JIT_RUNNER_AS_TEXT
        .replace("\"Ephemeral\": \"True\"", "\"Ephemeral\": \" FALSE \"")
        .replace("\"UseV2Flow\": \"true\"", "\"UseV2Flow\": \"tRUE\"")
        .replace("\"PoolName\": null", "\"IsHostedServer\": \"False\"");
    let settings = parse_settings(&put(dir.path(), RUNNER_FILE, &text)).unwrap();
    assert!(!settings.options.ephemeral);
    assert!(settings.flow.use_v2_flow);
    assert_eq!(settings.is_hosted_server, Some(false));
}

#[test]
fn an_empty_or_null_hosted_flag_is_no_value() {
    // `IsHostedServer` is optional: empty text reads as absent.
    for value in ["\"\"", "null"] {
        let dir = tempfile::tempdir().unwrap();
        let text = JIT_RUNNER_AS_TEXT.replace(
            "\"PoolName\": null",
            &format!("\"IsHostedServer\": {value}"),
        );
        let settings = parse_settings(&put(dir.path(), RUNNER_FILE, &text)).unwrap();
        assert_eq!(settings.is_hosted_server, None, "{value}");
    }
}

#[test]
fn the_first_set_url_tells_whether_a_registration_is_hosted() {
    let hosted = |flag: Option<bool>, github: &str, server: &str, broker: &str| {
        RunnerSettings {
            is_hosted_server: flag,
            github_url: Some(github.to_owned()),
            server_url: Some(server.to_owned()),
            server_url_v2: Some(broker.to_owned()),
            ..RunnerSettings::default()
        }
        .is_hosted(&|_| false)
    };
    let (github, pipelines, broker) = (
        "https://github.com/octo-org",
        "https://pipelines.actions.githubusercontent.com/x/",
        "https://broker.actions.githubusercontent.com/",
    );
    let other = "https://ghes.example.com/octo-org";
    // The flag wins over every URL.
    assert!(!hosted(Some(false), github, pipelines, broker));
    assert!(hosted(Some(true), other, other, other));
    // Then the GitHub URL alone counts, in any case and without a scheme.
    for url in [
        github,
        "https://WWW.GitHub.com/octo-org",
        "github.com/octo-org",
        "https://tenant.ghe.com/octo-org",
    ] {
        assert!(hosted(None, url, other, other), "{url}");
    }
    for url in [
        other,
        "https://github.com.example.com/octo-org",
        "https://notgithub.com/octo-org",
        "https://ghe.com/octo-org",
        "https://example.com/github.com",
        "https://",
    ] {
        assert!(!hosted(None, url, pipelines, broker), "{url}");
    }
    // Then the pipelines URL, then the broker URL.
    assert!(hosted(None, "", pipelines, other));
    assert!(hosted(None, "", "https://a.codedev.ms/", other));
    assert!(!hosted(None, "", other, broker));
    assert!(hosted(None, "", "", broker));
    assert!(hosted(None, "", "", "https://broker.tenant.ghe.com/"));
    assert!(hosted(None, "", "", "https://broker.githubapp.com/"));
    assert!(!hosted(None, "", "", other));
    // Without any URL the registration is hosted.
    assert!(hosted(None, "", "", ""));
    assert!(RunnerSettings::default().is_hosted(&|_| false));
}

#[test]
fn the_environment_overrides_what_the_urls_of_a_registration_say() {
    const GHES: &str = "GITHUB_ACTIONS_RUNNER_FORCE_GHES";
    const HOSTED: &str = "GITHUB_ACTIONS_RUNNER_FORCE_EMPTY_GITHUB_URL_IS_HOSTED";
    let hosted = |flag: Option<bool>, github: &str, broker: &str, on: &[&str]| {
        RunnerSettings {
            is_hosted_server: flag,
            github_url: Some(github.to_owned()),
            server_url_v2: Some(broker.to_owned()),
            ..RunnerSettings::default()
        }
        .is_hosted(&|name| on.contains(&name))
    };
    let (github, other) = ("https://github.com/octo-org", "https://ghes.example.com/");
    let broker = "https://broker.actions.githubusercontent.com/";
    // With a GitHub URL only the first variable counts.
    assert!(!hosted(None, github, broker, &[GHES]));
    assert!(!hosted(None, github, broker, &[GHES, HOSTED]));
    assert!(!hosted(None, other, broker, &[HOSTED]));
    // Without one the second variable counts before the first.
    assert!(!hosted(None, "", broker, &[GHES]));
    assert!(hosted(None, "", other, &[HOSTED]));
    assert!(hosted(None, "", other, &[GHES, HOSTED]));
    // The flag of the settings wins over both.
    assert!(hosted(Some(true), github, broker, &[GHES]));
    assert!(!hosted(Some(false), "", broker, &[HOSTED]));
}

/// The settings error for `text`, which must fail as JSON of the wrong shape.
fn settings_type_error(text: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    match parse_settings(&put(dir.path(), RUNNER_FILE, text)).unwrap_err() {
        RegistrationError::Json { source, .. } => source.to_string(),
        other => panic!("expected a JSON error, got {other}"),
    }
}

#[test]
fn numbers_as_text_that_are_not_whole_numbers_are_refused() {
    for value in ["", "abc", "1.5", "7 7", "0x7", "-7", "18446744073709551616"] {
        let text =
            JIT_RUNNER_AS_TEXT.replace("\"AgentId\": \"7\"", &format!("\"AgentId\": \"{value}\""));
        let error = settings_type_error(&text);
        assert!(
            error.contains("expected a whole number"),
            "{value}: {error}"
        );
    }
    let text = JIT_RUNNER_AS_TEXT.replace("\"PoolId\": \"1\"", "\"PoolId\": \"2147483648\"");
    assert!(settings_type_error(&text).contains("expected a whole number"));
}

#[test]
fn bools_as_text_that_are_not_true_or_false_are_refused() {
    // Neither "1" nor "yes" is a bool; empty text is null, which a required
    // bool field cannot hold.
    for value in ["", "1", "yes", "truee"] {
        let text = JIT_RUNNER_AS_TEXT.replace(
            "\"Ephemeral\": \"True\"",
            &format!("\"Ephemeral\": \"{value}\""),
        );
        let error = settings_type_error(&text);
        assert!(error.contains("expected a bool"), "{value}: {error}");
    }
    let text = JIT_RUNNER_AS_TEXT.replace("\"PoolName\": null", "\"IsHostedServer\": \"yes\"");
    assert!(settings_type_error(&text).contains("expected a bool"));
}

#[test]
fn a_value_of_another_json_type_is_refused() {
    // A ulong or bool property cannot hold null, an array or an object.
    let cases = [
        ("\"AgentId\": \"7\"", "\"AgentId\": [7]"),
        ("\"AgentId\": \"7\"", "\"AgentId\": null"),
        ("\"UseV2Flow\": \"true\"", "\"UseV2Flow\": {}"),
        ("\"Ephemeral\": \"True\"", "\"Ephemeral\": null"),
    ];
    for (key, value) in cases {
        let text = JIT_RUNNER_AS_TEXT.replace(key, value);
        assert_ne!(text, JIT_RUNNER_AS_TEXT);
        let dir = tempfile::tempdir().unwrap();
        let result = parse_settings(&put(dir.path(), RUNNER_FILE, &text));
        assert!(
            matches!(result, Err(RegistrationError::Json { .. })),
            "{key}: {value}"
        );
    }
}

#[test]
fn settings_written_by_config_sh_load() {
    let dir = tempfile::tempdir().unwrap();
    let settings = parse_settings(&put(dir.path(), RUNNER_FILE, CONFIG_SH_RUNNER)).unwrap();
    assert_eq!(settings.agent_id, 9);
    assert_eq!(settings.agent_name, "example-runner");
    assert_eq!(
        settings.github_url.as_deref(),
        Some("https://github.com/example/example-repo")
    );
    assert!(settings.flow.use_v2_flow);
    assert!(!settings.options.ephemeral);
    assert_eq!(
        settings.server_url_v2.as_deref(),
        Some("https://broker.actions.githubusercontent.com/")
    );
}

#[test]
fn settings_with_an_empty_github_url_load() {
    // `GitHubUrl` is empty for a JIT configured registration.
    let dir = tempfile::tempdir().unwrap();
    let text = JIT_RUNNER.replace("https://github.com/example/example-repo", "");
    let settings = parse_settings(&put(dir.path(), RUNNER_FILE, &text)).unwrap();
    assert_eq!(settings.github_url.as_deref(), Some(""));
}

#[test]
fn settings_without_an_agent_name_are_refused() {
    let text = JIT_RUNNER.replace("\"AgentName\": \"example-runner\",", "");
    assert_eq!(settings_error(&text), "agentName is missing");
}

#[test]
fn settings_without_an_agent_id_are_refused() {
    let text = JIT_RUNNER.replace("\"AgentId\": 7,", "\"AgentId\": 0,");
    assert_eq!(settings_error(&text), "agentId is missing");
}

#[test]
fn settings_with_a_key_twice_in_different_case_are_refused() {
    let text = JIT_RUNNER.replace("\"AgentId\": 7,", "\"AgentId\": 7, \"agentId\": 8,");
    assert_eq!(settings_error(&text), "agentId appears twice");
}

#[test]
fn settings_with_a_key_twice_in_the_same_case_are_refused() {
    let text = JIT_RUNNER.replace("\"AgentId\": 7,", "\"AgentId\": 7, \"AgentId\": 8,");
    assert_eq!(settings_error(&text), "AgentId appears twice");
}

#[test]
fn settings_with_a_plain_http_broker_url_are_refused() {
    let text = JIT_RUNNER.replace(
        "https://broker.actions.githubusercontent.com/",
        "http://broker.example.com/",
    );
    assert_eq!(settings_error(&text), "serverUrlV2 is not an https URL");
}

#[test]
fn settings_with_a_plain_http_pipelines_url_are_refused() {
    let text = JIT_RUNNER.replace(
        "https://pipelines.actions.githubusercontent.com/example-tenant/",
        "http://pipelines.example.com/example-tenant/",
    );
    assert_eq!(settings_error(&text), "serverUrl is not an https URL");
}

#[test]
fn settings_with_a_relative_github_url_are_refused() {
    let text = JIT_RUNNER.replace(
        "https://github.com/example/example-repo",
        "example/example-repo",
    );
    assert_eq!(settings_error(&text), "gitHubUrl is not an https URL");
}

#[test]
fn settings_that_are_not_json_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let err = parse_settings(&put(dir.path(), RUNNER_FILE, "{\"AgentId\": 7,")).unwrap_err();
    assert!(matches!(err, RegistrationError::Json { .. }));
}

#[test]
fn credentials_in_the_recorded_shape_load() {
    let dir = tempfile::tempdir().unwrap();
    let creds =
        parse_credentials(&put(dir.path(), CREDENTIALS_FILE, &recorded_credentials())).unwrap();
    assert_eq!(creds.client_id, CLIENT_ID);
    assert!(creds.require_fips_cryptography);
    // Without oauthEndpointUrl the token request goes to authorizationUrl.
    assert_eq!(creds.token_url(), AUTH_URL);
}

#[test]
fn credentials_use_oauth_endpoint_url_for_the_token_request() {
    let dir = tempfile::tempdir().unwrap();
    let text = credentials_with(&format!(
        "\"clientId\": \"{CLIENT_ID}\", \"authorizationUrl\": \"{AUTH_URL}\", \"oauthEndpointUrl\": \"https://token.example.com/oauth\""
    ));
    let creds = parse_credentials(&put(dir.path(), CREDENTIALS_FILE, &text)).unwrap();
    assert_eq!(creds.token_url(), "https://token.example.com/oauth");
    assert_eq!(creds.authorization_url, AUTH_URL);
}

#[test]
fn credential_keys_match_without_case() {
    let dir = tempfile::tempdir().unwrap();
    let text = format!(
        "{{\"Scheme\": \"OAuth\", \"DATA\": {{\"ClientId\": \"{CLIENT_ID}\", \"AUTHORIZATIONURL\": \"{AUTH_URL}\"}}}}"
    );
    let creds = parse_credentials(&put(dir.path(), CREDENTIALS_FILE, &text)).unwrap();
    assert_eq!(creds.client_id, CLIENT_ID);
    // A missing requireFipsCryptography reads as false.
    assert!(!creds.require_fips_cryptography);
}

const AUTH_URL_V2: &str = "https://token-v2.example.com/_apis/oauth2/token";

/// The migration keys as registration writes them.
fn migration_credentials(enable: &str) -> String {
    credentials_with(&format!(
        "\"clientId\": \"{CLIENT_ID}\", \"authorizationUrl\": \"{AUTH_URL}\", \"enableAuthMigrationByDefault\": \"{enable}\", \"authorizationUrlV2\": \"{AUTH_URL_V2}\""
    ))
}

#[test]
fn credentials_keep_the_auth_migration_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = put(dir.path(), CREDENTIALS_FILE, &migration_credentials("true"));
    let creds = parse_credentials(&path).unwrap();
    assert!(creds.enable_auth_migration_by_default);
    assert_eq!(creds.authorization_url_v2.as_deref(), Some(AUTH_URL_V2));
    // The token URL stays authorizationUrl until the migration is allowed.
    assert_eq!(creds.token_url(), AUTH_URL);
}

#[test]
fn the_migration_key_counts_when_present_whatever_its_value() {
    // The presence of `EnableAuthMigrationByDefault` alone counts.
    let dir = tempfile::tempdir().unwrap();
    let path = put(
        dir.path(),
        CREDENTIALS_FILE,
        &migration_credentials("false"),
    );
    assert!(
        parse_credentials(&path)
            .unwrap()
            .enable_auth_migration_by_default
    );
    let path = put(dir.path(), CREDENTIALS_FILE, &recorded_credentials());
    let creds = parse_credentials(&path).unwrap();
    assert!(!creds.enable_auth_migration_by_default);
    assert_eq!(creds.authorization_url_v2, None);
}

#[test]
fn credentials_with_a_plain_http_migration_url_are_refused() {
    let text = migration_credentials("true").replace(AUTH_URL_V2, "http://token-v2.example.com/");
    assert_eq!(
        credentials_error(&text),
        "data.authorizationUrlV2 is not an https URL"
    );
}

#[test]
fn saved_credentials_carry_the_migration_keys_as_config_sh_writes_them() {
    let source = tempfile::tempdir().unwrap();
    write_all(
        source.path(),
        JIT_RUNNER,
        &migration_credentials("true"),
        RSA,
    );
    let registration = RegistrationDir::new(source.path()).load().unwrap();
    let target = tempfile::tempdir().unwrap();
    RegistrationDir::new(target.path())
        .save(&registration)
        .unwrap();
    let data = &read_value(&target.path().join(CREDENTIALS_FILE))["data"];
    assert_eq!(data["enableAuthMigrationByDefault"], "true");
    assert_eq!(data["authorizationUrlV2"], AUTH_URL_V2);
}

#[test]
fn saved_credentials_without_migration_have_no_migration_keys() {
    let source = tempfile::tempdir().unwrap();
    write_all(source.path(), JIT_RUNNER, &recorded_credentials(), RSA);
    let registration = RegistrationDir::new(source.path()).load().unwrap();
    let target = tempfile::tempdir().unwrap();
    RegistrationDir::new(target.path())
        .save(&registration)
        .unwrap();
    let data = read_value(&target.path().join(CREDENTIALS_FILE))["data"].clone();
    let keys: Vec<&String> = data.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        ["authorizationUrl", "clientId", "requireFipsCryptography"]
    );
}

#[test]
fn credential_data_with_a_key_twice_in_different_case_is_refused() {
    let text = credentials_with(&format!(
        "\"clientId\": \"{CLIENT_ID}\", \"ClientId\": \"other\", \"authorizationUrl\": \"{AUTH_URL}\""
    ));
    assert_eq!(credentials_error(&text), "data.ClientId appears twice");
}

#[test]
fn credential_data_with_a_key_twice_in_the_same_case_is_refused() {
    let text = credentials_with(&format!(
        "\"clientId\": \"{CLIENT_ID}\", \"clientId\": \"other\", \"authorizationUrl\": \"{AUTH_URL}\""
    ));
    assert_eq!(credentials_error(&text), "data.clientId appears twice");
}

#[test]
fn credentials_with_another_scheme_are_refused() {
    let text = recorded_credentials().replace("\"OAuth\"", "\"Basic\"");
    assert_eq!(credentials_error(&text), "scheme Basic is not OAuth");
}

#[test]
fn credentials_without_a_client_id_are_refused() {
    let text = credentials_with(&format!("\"authorizationUrl\": \"{AUTH_URL}\""));
    assert_eq!(credentials_error(&text), "data.clientId is missing");
}

#[test]
fn credentials_without_an_authorization_url_are_refused() {
    let text = credentials_with(&format!("\"clientId\": \"{CLIENT_ID}\""));
    assert_eq!(credentials_error(&text), "data.authorizationUrl is missing");
}

#[test]
fn credentials_with_a_plain_http_token_url_are_refused() {
    let text = recorded_credentials().replace("https://tokenghub", "http://tokenghub");
    assert_eq!(
        credentials_error(&text),
        "data.authorizationUrl is not an https URL"
    );
}

#[test]
fn credentials_with_a_plain_http_oauth_endpoint_are_refused() {
    let text = credentials_with(&format!(
        "\"clientId\": \"{CLIENT_ID}\", \"authorizationUrl\": \"{AUTH_URL}\", \"oauthEndpointUrl\": \"http://token.example.com/oauth\""
    ));
    assert_eq!(
        credentials_error(&text),
        "data.oauthEndpointUrl is not an https URL"
    );
}

#[test]
fn boolean_values_follow_convert_to_boolean() {
    // Text read as a bool, with a false default.
    for value in ["1", "true", "True", "TRUE", "$true", "$True"] {
        assert!(parse_bool(Some(value)), "{value}");
    }
    for value in ["0", "false", "False", "$false", "yes", "on", ""] {
        assert!(!parse_bool(Some(value)), "{value}");
    }
    assert!(!parse_bool(None));
}

#[test]
fn rsa_parameters_decode_from_base64() {
    let dir = tempfile::tempdir().unwrap();
    let rsa = parse_rsa(&put(dir.path(), RSA_PARAMS_FILE, RSA)).unwrap();
    assert_eq!(rsa.modulus, [1, 2, 3]);
    assert_eq!(rsa.exponent, [1, 0, 1]);
    assert_eq!(rsa.inverse_q, [14, 15]);
}

#[test]
fn rsa_parameters_without_a_part_are_refused() {
    let text = RSA.replace(", \"q\": \"CAk=\"", "");
    assert_eq!(rsa_error(&text), "q is missing");
}

#[test]
fn rsa_parameters_that_are_not_base64_are_refused() {
    let text = RSA.replace("\"BAU=\"", "\"not base64!\"");
    assert_eq!(rsa_error(&text), "d is not base64");
}

#[test]
fn rsa_parameters_with_an_empty_part_are_refused() {
    let text = RSA.replace("\"Cgs=\"", "\"\"");
    assert_eq!(rsa_error(&text), "dp is empty");
}

#[test]
fn rsa_parameters_with_a_part_twice_are_refused() {
    let text = RSA.replace("\"d\": \"BAU=\",", "\"d\": \"BAU=\", \"d\": \"BAY=\",");
    assert_eq!(rsa_error(&text), "d appears twice");
}

#[test]
fn rsa_parameters_never_print_key_material() {
    let dir = tempfile::tempdir().unwrap();
    let rsa = parse_rsa(&put(dir.path(), RSA_PARAMS_FILE, RSA)).unwrap();
    let printed = format!("{rsa:?}");
    assert!(!printed.contains("[4, 5]"), "{printed}");
    assert!(!printed.contains("BAU="), "{printed}");
}

#[test]
fn a_saved_registration_loads_back_with_private_files_in_the_config_sh_shape() {
    let source = tempfile::tempdir().unwrap();
    write_all(source.path(), JIT_RUNNER, &recorded_credentials(), RSA);
    let registration = RegistrationDir::new(source.path()).load().unwrap();

    let target = tempfile::tempdir().unwrap();
    let dir = RegistrationDir::new(target.path());
    dir.save(&registration).unwrap();
    assert_eq!(dir.load().unwrap(), registration);

    for name in [RUNNER_FILE, CREDENTIALS_FILE, RSA_PARAMS_FILE] {
        assert_eq!(mode(&target.path().join(name)), 0o600, "{name}");
    }
    let runner = read_value(&target.path().join(RUNNER_FILE));
    assert_eq!(runner["agentId"], 7);
    assert_eq!(
        runner["gitHubUrl"],
        "https://github.com/example/example-repo"
    );
    assert_eq!(
        runner["serverUrlV2"],
        "https://broker.actions.githubusercontent.com/"
    );
    assert_eq!(runner["useV2Flow"], true);
    let creds = read_value(&target.path().join(CREDENTIALS_FILE));
    assert_eq!(creds["scheme"], "OAuth");
    assert_eq!(creds["data"]["requireFipsCryptography"], "True");
    let rsa = files::read_sealed(&target.path().join(RSA_PARAMS_FILE)).unwrap();
    let rsa: serde_json::Value = serde_json::from_str(&rsa).unwrap();
    assert_eq!(rsa["inverseQ"], "Dg8=");
}

/// The key file of a registration is encrypted on the disk, and one that is
/// not is refused and stays as it is.
#[cfg(windows)]
#[test]
fn the_private_key_is_encrypted_on_the_disk() {
    let dir = tempfile::tempdir().unwrap();
    write_all(dir.path(), JIT_RUNNER, &recorded_credentials(), RSA);
    let registration = RegistrationDir::new(dir.path());
    let loaded = registration.load().unwrap();
    registration.save(&loaded).unwrap();
    let key = dir.path().join(RSA_PARAMS_FILE);
    let saved = fs::read(&key).unwrap();
    for word in ["modulus", "Dg8="] {
        let found = saved
            .windows(word.len())
            .any(|part| part == word.as_bytes());
        assert!(!found, "{word}");
    }

    put(dir.path(), RSA_PARAMS_FILE, RSA);
    let err = registration.load().unwrap_err();
    assert!(
        matches!(&err, RegistrationError::File(files::FileError::Io { path, .. }) if *path == key),
        "{err}"
    );
    assert_eq!(fs::read_to_string(&key).unwrap(), RSA);
}

/// `CONFIG_SH_RUNNER` with the `isHostedServer` key registration sets for
/// github.com.
fn config_sh_runner_hosted() -> String {
    CONFIG_SH_RUNNER.replacen('{', "{\n  \"isHostedServer\": true,", 1)
}

fn saved_runner(runner: &str) -> serde_json::Value {
    let source = tempfile::tempdir().unwrap();
    write_all(source.path(), runner, &recorded_credentials(), RSA);
    let registration = RegistrationDir::new(source.path()).load().unwrap();
    let target = tempfile::tempdir().unwrap();
    RegistrationDir::new(target.path())
        .save(&registration)
        .unwrap();
    read_value(&target.path().join(RUNNER_FILE))
}

#[test]
fn a_config_sh_runner_file_is_saved_with_the_same_keys_and_values() {
    // False, zero and absent values are not written.
    let original = config_sh_runner_hosted();
    let expected: serde_json::Value =
        serde_json::from_str(original.trim_start_matches('\u{feff}')).unwrap();
    assert_eq!(saved_runner(&original), expected);
}

#[test]
fn the_hosted_server_and_session_recover_keys_are_kept() {
    let text = JIT_RUNNER
        .replacen(
            '{',
            "{\n  \"IsHostedServer\": false,\n  \"SkipSessionRecover\": true,",
            1,
        )
        .replace("\"UseV2Flow\": true", "\"UseV2Flow\": false")
        .replace("  \"PoolId\": 1,\n", "");
    let dir = tempfile::tempdir().unwrap();
    let settings = parse_settings(&put(dir.path(), RUNNER_FILE, &text)).unwrap();
    assert_eq!(settings.is_hosted_server, Some(false));
    assert!(settings.skip_session_recover);
    let saved = saved_runner(&text);
    // An optional bool keeps an explicit false.
    assert_eq!(saved["isHostedServer"], false);
    assert_eq!(saved["skipSessionRecover"], true);
    // A false flag and a zero pool id are not written.
    assert_eq!(saved.get("useV2Flow"), None);
    assert_eq!(saved.get("poolId"), None);
}

#[test]
fn a_runner_file_without_the_hosted_server_key_is_saved_without_it() {
    assert_eq!(saved_runner(JIT_RUNNER).get("isHostedServer"), None);
}

#[test]
fn a_registration_with_a_shared_key_file_is_refused_and_left_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    write_all(dir.path(), JIT_RUNNER, &recorded_credentials(), RSA);
    let key = dir.path().join(RSA_PARAMS_FILE);
    let before = fs::read(&key).unwrap();
    set_mode(&key, 0o644);
    let err = RegistrationDir::new(dir.path()).load().unwrap_err();
    assert!(matches!(&err, RegistrationError::File(file) if is_shared(file)));
    assert_eq!(fs::read(&key).unwrap(), before);
    assert_eq!(mode(&key), 0o644);
}
