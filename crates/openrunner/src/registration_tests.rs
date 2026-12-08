use std::fs;
use std::os::unix::fs::PermissionsExt;

use super::*;

const CLIENT_ID: &str = "00000000-0000-4000-8000-000000000001";
const AUTH_URL: &str = "https://tokenghub.actions.githubusercontent.com/_apis/oauth2/token/00000000-0000-4000-8000-000000000002";

/// The `.runner` field names seen in a measured generate-jitconfig response,
/// with example values, written with the byte order mark the official runner uses.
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

fn credentials_with(data: &str) -> String {
    format!("{{\"Scheme\": \"OAuth\", \"Data\": {{{data}}}}}")
}

fn official_credentials() -> String {
    credentials_with(&format!(
        "\"clientId\": \"{CLIENT_ID}\", \"authorizationUrl\": \"{AUTH_URL}\", \"requireFipsCryptography\": \"True\""
    ))
}

const RSA: &str = "{\"modulus\": \"AQID\", \"exponent\": \"AQAB\", \"d\": \"BAU=\", \"p\": \"Bgc=\", \"q\": \"CAk=\", \"dp\": \"Cgs=\", \"dq\": \"DA0=\", \"inverseQ\": \"Dg8=\"}";

fn put(dir: &Path, name: &str, contents: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, contents).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    path
}

fn write_all(dir: &Path, runner: &str, credentials: &str, rsa: &str) {
    put(dir, RUNNER_FILE, runner);
    put(dir, CREDENTIALS_FILE, credentials);
    put(dir, RSA_PARAMS_FILE, rsa);
}

fn reason(err: RegistrationError) -> String {
    match err {
        RegistrationError::Invalid { reason, .. } => reason,
        other => panic!("expected an Invalid error, got {other}"),
    }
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

#[test]
fn settings_without_an_agent_name_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let text = JIT_RUNNER.replace("\"AgentName\": \"example-runner\",", "");
    let err = parse_settings(&put(dir.path(), RUNNER_FILE, &text)).unwrap_err();
    assert_eq!(reason(err), "AgentName is missing");
}

#[test]
fn settings_without_an_agent_id_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let text = JIT_RUNNER.replace("\"AgentId\": 7,", "\"AgentId\": 0,");
    let err = parse_settings(&put(dir.path(), RUNNER_FILE, &text)).unwrap_err();
    assert_eq!(reason(err), "AgentId is missing");
}

#[test]
fn settings_with_a_plain_http_broker_url_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let text = JIT_RUNNER.replace(
        "https://broker.actions.githubusercontent.com/",
        "http://broker.example.com/",
    );
    let err = parse_settings(&put(dir.path(), RUNNER_FILE, &text)).unwrap_err();
    assert_eq!(reason(err), "ServerUrlV2 is not an https URL");
}

#[test]
fn settings_with_a_plain_http_pipelines_url_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let text = JIT_RUNNER.replace(
        "https://pipelines.actions.githubusercontent.com/example-tenant/",
        "http://pipelines.example.com/example-tenant/",
    );
    let err = parse_settings(&put(dir.path(), RUNNER_FILE, &text)).unwrap_err();
    assert_eq!(reason(err), "ServerUrl is not an https URL");
}

#[test]
fn settings_with_a_relative_github_url_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let text = JIT_RUNNER.replace(
        "https://github.com/example/example-repo",
        "example/example-repo",
    );
    let err = parse_settings(&put(dir.path(), RUNNER_FILE, &text)).unwrap_err();
    assert_eq!(reason(err), "GitHubUrl is not an https URL");
}

#[test]
fn settings_that_are_not_json_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let err = parse_settings(&put(dir.path(), RUNNER_FILE, "{\"AgentId\": 7,")).unwrap_err();
    assert!(matches!(err, RegistrationError::Json { .. }));
}

#[test]
fn credentials_in_the_official_shape_load() {
    let dir = tempfile::tempdir().unwrap();
    let creds =
        parse_credentials(&put(dir.path(), CREDENTIALS_FILE, &official_credentials())).unwrap();
    assert_eq!(creds.client_id, CLIENT_ID);
    assert!(creds.require_fips_cryptography);
    // OAuthCredential.cs:39: without oauthEndpointUrl the token request goes to authorizationUrl.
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
fn credential_data_keys_match_without_case() {
    let dir = tempfile::tempdir().unwrap();
    let text = credentials_with(&format!(
        "\"ClientId\": \"{CLIENT_ID}\", \"AUTHORIZATIONURL\": \"{AUTH_URL}\""
    ));
    let creds = parse_credentials(&put(dir.path(), CREDENTIALS_FILE, &text)).unwrap();
    assert_eq!(creds.client_id, CLIENT_ID);
    // OAuthCredential.cs:47: a missing requireFipsCryptography reads as false.
    assert!(!creds.require_fips_cryptography);
}

#[test]
fn credential_data_with_a_key_twice_in_different_case_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let text = credentials_with(&format!(
        "\"clientId\": \"{CLIENT_ID}\", \"ClientId\": \"00000000-0000-4000-8000-000000000009\", \"authorizationUrl\": \"{AUTH_URL}\""
    ));
    let err = parse_credentials(&put(dir.path(), CREDENTIALS_FILE, &text)).unwrap_err();
    assert!(reason(err).contains("twice"));
}

#[test]
fn credentials_with_another_scheme_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let text = official_credentials().replace("\"OAuth\"", "\"Basic\"");
    let err = parse_credentials(&put(dir.path(), CREDENTIALS_FILE, &text)).unwrap_err();
    assert_eq!(reason(err), "Scheme Basic is not OAuth");
}

#[test]
fn credentials_without_an_authorization_url_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let text = credentials_with(&format!("\"clientId\": \"{CLIENT_ID}\""));
    let err = parse_credentials(&put(dir.path(), CREDENTIALS_FILE, &text)).unwrap_err();
    assert_eq!(reason(err), "Data.authorizationUrl is missing");
}

#[test]
fn credentials_with_a_client_id_that_is_not_a_guid_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let text = official_credentials().replace(CLIENT_ID, "\\\"},{\\\"x");
    let err = parse_credentials(&put(dir.path(), CREDENTIALS_FILE, &text)).unwrap_err();
    assert_eq!(reason(err), "Data.clientId is not a GUID");
}

#[test]
fn credentials_with_a_plain_http_token_url_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let text = official_credentials().replace("https://tokenghub", "http://tokenghub");
    let err = parse_credentials(&put(dir.path(), CREDENTIALS_FILE, &text)).unwrap_err();
    assert_eq!(reason(err), "Data.authorizationUrl is not an https URL");
}

#[test]
fn credentials_with_a_plain_http_oauth_endpoint_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let text = credentials_with(&format!(
        "\"clientId\": \"{CLIENT_ID}\", \"authorizationUrl\": \"{AUTH_URL}\", \"oauthEndpointUrl\": \"http://token.example.com/oauth\""
    ));
    let err = parse_credentials(&put(dir.path(), CREDENTIALS_FILE, &text)).unwrap_err();
    assert_eq!(reason(err), "Data.oauthEndpointUrl is not an https URL");
}

#[test]
fn boolean_values_follow_convert_to_boolean() {
    // StringUtil.ConvertToBoolean with a false default.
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
    let dir = tempfile::tempdir().unwrap();
    let text = RSA.replace(", \"q\": \"CAk=\"", "");
    let err = parse_rsa(&put(dir.path(), RSA_PARAMS_FILE, &text)).unwrap_err();
    assert_eq!(reason(err), "q is missing");
}

#[test]
fn rsa_parameters_that_are_not_base64_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let text = RSA.replace("\"BAU=\"", "\"not base64!\"");
    let err = parse_rsa(&put(dir.path(), RSA_PARAMS_FILE, &text)).unwrap_err();
    assert_eq!(reason(err), "d is not base64");
}

#[test]
fn rsa_parameters_with_an_empty_part_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let text = RSA.replace("\"Cgs=\"", "\"\"");
    let err = parse_rsa(&put(dir.path(), RSA_PARAMS_FILE, &text)).unwrap_err();
    assert_eq!(reason(err), "dp is empty");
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
fn a_saved_registration_loads_back_with_private_files_in_the_official_shape() {
    let source = tempfile::tempdir().unwrap();
    write_all(source.path(), JIT_RUNNER, &official_credentials(), RSA);
    let registration = RegistrationDir::new(source.path()).load().unwrap();

    let target = tempfile::tempdir().unwrap();
    let dir = RegistrationDir::new(target.path());
    dir.save(&registration).unwrap();
    assert_eq!(dir.load().unwrap(), registration);

    for name in [RUNNER_FILE, CREDENTIALS_FILE, RSA_PARAMS_FILE] {
        let mode = fs::metadata(target.path().join(name))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{name}");
    }
    let runner: serde_json::Value =
        serde_json::from_slice(&fs::read(target.path().join(RUNNER_FILE)).unwrap()).unwrap();
    assert_eq!(runner["AgentId"], 7);
    assert_eq!(
        runner["ServerUrlV2"],
        "https://broker.actions.githubusercontent.com/"
    );
    let creds: serde_json::Value =
        serde_json::from_slice(&fs::read(target.path().join(CREDENTIALS_FILE)).unwrap()).unwrap();
    assert_eq!(creds["Scheme"], "OAuth");
    assert_eq!(creds["Data"]["requireFipsCryptography"], "True");
    let rsa: serde_json::Value =
        serde_json::from_slice(&fs::read(target.path().join(RSA_PARAMS_FILE)).unwrap()).unwrap();
    assert_eq!(rsa["inverseQ"], "Dg8=");
}

#[test]
fn a_registration_with_a_shared_key_file_is_refused_and_left_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    write_all(dir.path(), JIT_RUNNER, &official_credentials(), RSA);
    let key = dir.path().join(RSA_PARAMS_FILE);
    fs::set_permissions(&key, fs::Permissions::from_mode(0o644)).unwrap();
    let err = RegistrationDir::new(dir.path()).load().unwrap_err();
    assert!(matches!(
        err,
        RegistrationError::File(FileError::Shared { .. })
    ));
    assert_eq!(fs::read_to_string(&key).unwrap(), RSA);
    assert_eq!(
        fs::metadata(&key).unwrap().permissions().mode() & 0o777,
        0o644
    );
}
