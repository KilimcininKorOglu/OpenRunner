//! The session with `.runner_migrated` and the credentials of
//! `.credentials_migrated`.

use std::fs;
use std::path::Path;

use openrunner_protocol::config_refresh::ConfigType;
use openrunner_testkit::TlsMock;
use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::tests::{
    Run, SESSION_A, fixture_body, hosting, json_answer, mount, no_results, registration, requests,
    session_answer, token_answer, with_host, with_listener_for,
};
use super::*;
use crate::registration::FORCE_GHES;
use crate::setup::JobSettings;
use crate::test_files::PermissionsExt;

const SESSION_INVALID: &str = include_str!(
    "../../../tests/fixtures/protocol/github-act-runner/get-message-400-RunnerSessionInvalid.json"
);

/// `.runner_migrated` of the same registration with a new broker, pipelines server
/// and name.
fn migrated_runner(tls: &TlsMock) -> Value {
    json!({
        "agentId": 7,
        "agentName": "renamed",
        "poolId": 3,
        "serverUrl": tls.url("/pipelines2/"),
        "serverUrlV2": tls.url("/v2/")
    })
}

/// [`migrated_runner`] with its flags for the server and the protocol. Only
/// a hosted server with the V2 flow allows no way back to `.runner`.
fn migrated_flags(tls: &TlsMock, hosted: bool, v2_flow: bool) -> Value {
    let mut settings = migrated_runner(tls);
    settings["isHostedServer"] = json!(hosted);
    settings["useV2Flow"] = json!(v2_flow);
    settings
}

/// `.credentials_migrated` with a new token URL.
fn migrated_credentials(tls: &TlsMock, scheme: &str) -> Value {
    json!({
        "scheme": scheme,
        "data": { "clientId": "client", "authorizationUrl": tls.url("/token2") }
    })
}

fn store_with(files: &[(ConfigType, &Value)]) -> ConfigStore {
    let mut store = ConfigStore::memory(String::new(), String::new());
    for (kind, file) in files {
        store.save_migrated(*kind, &file.to_string()).unwrap();
    }
    store
}

async fn open_with(tls: &TlsMock, store: ConfigStore) -> (Result<(), Ended>, Run) {
    with_listener_for(tls, &registration(tls, false), store, async |listener| {
        listener.open().await
    })
    .await
}

fn put(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    fs::write(&path, text).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn the_session_opens_with_the_migrated_settings_first() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 10).await;
    mount(&tls, "POST", "/v2/session", session_answer(SESSION_A), 1).await;
    let updates = "/pipelines2/_apis/distributedtask/pools/3/agents/7/updates";
    mount(&tls, "PUT", updates, json_answer(200, &json!({})), 1).await;
    let store = store_with(&[(ConfigType::Runner, &migrated_runner(&tls))]);
    let registration = registration(&tls, false);
    let (sent, _) = with_listener_for(&tls, &registration, store, async |listener| {
        listener.open().await.unwrap();
        listener
            .pipelines(async |pipelines, client| pipelines.update_state(client, 3, 7, "x").await)
            .await
    })
    .await;
    sent.unwrap();
    assert!(requests(&tls, "POST", "/session").await.is_empty());
    let session: Value = requests(&tls, "POST", "/v2/session").await[0]
        .body_json()
        .unwrap();
    // The agent of the session comes from the settings it opens with.
    assert_eq!(session["agent"]["name"], "renamed");
    // The pipelines server follows the settings of the session.
    assert_eq!(requests(&tls, "PUT", updates).await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn without_migrated_settings_nothing_changes() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 10).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    let (opened, run) = open_with(&tls, store_with(&[])).await;
    opened.unwrap();
    let all = tls.server().received_requests().await.unwrap();
    let paths: Vec<&str> = all.iter().map(|request| request.url.path()).collect();
    assert_eq!(paths, ["/token", "/session"]);
    assert_eq!(run.waits, Vec::<Duration>::new());
    assert!(!run.lines.has("error:"));
}

#[tokio::test(flavor = "current_thread")]
async fn the_third_failure_with_migrated_settings_falls_back_at_once() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 10).await;
    mount(&tls, "POST", "/v2/session", ResponseTemplate::new(500), 10).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    let store = store_with(&[(ConfigType::Runner, &migrated_runner(&tls))]);
    let (opened, run) = open_with(&tls, store).await;
    opened.unwrap();
    assert_eq!(requests(&tls, "POST", "/v2/session").await.len(), 3);
    assert_eq!(requests(&tls, "POST", "/session").await.len(), 1);
    // Two waits between the three attempts; none before `.runner`.
    assert_eq!(run.waits, vec![Duration::from_secs(30); 2]);
    assert_eq!(run.lines.count("Runner connect error"), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_conflict_with_migrated_settings_is_not_counted() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 10).await;
    mount(&tls, "POST", "/v2/session", ResponseTemplate::new(409), 3).await;
    mount(&tls, "POST", "/v2/session", session_answer(SESSION_A), 1).await;
    let store = store_with(&[(ConfigType::Runner, &migrated_runner(&tls))]);
    let (opened, _) = open_with(&tls, store).await;
    opened.unwrap();
    assert_eq!(requests(&tls, "POST", "/v2/session").await.len(), 4);
    assert!(requests(&tls, "POST", "/session").await.is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn a_failure_that_stops_with_migrated_settings_falls_back() {
    // A conflict past its limit and a denied session end the attempt with
    // `.runner_migrated`, and `.runner` is tried.
    for (answer, tries) in [(409, 8), (403, 1)] {
        let tls = TlsMock::start().await;
        mount(&tls, "POST", "/token", token_answer("token-1"), 20).await;
        let refused = ResponseTemplate::new(answer);
        mount(&tls, "POST", "/v2/session", refused, 20).await;
        mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
        let store = store_with(&[(ConfigType::Runner, &migrated_runner(&tls))]);
        let (opened, _) = open_with(&tls, store).await;
        opened.unwrap();
        let migrated = requests(&tls, "POST", "/v2/session").await;
        assert_eq!(migrated.len(), tries, "{answer}");
        assert_eq!(requests(&tls, "POST", "/session").await.len(), 1);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_failure_with_the_migrated_settings_of_github_com_stops_the_listener() {
    // Three server errors, a denied session and a conflict past its limit.
    for (answer, tries, conflict) in [(500, 3, false), (403, 1, false), (409, 8, true)] {
        let tls = TlsMock::start().await;
        mount(&tls, "POST", "/token", token_answer("token-1"), 20).await;
        let refused = ResponseTemplate::new(answer);
        mount(&tls, "POST", "/v2/session", refused, 20).await;
        mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
        let settings = migrated_flags(&tls, true, true);
        let store = store_with(&[(ConfigType::Runner, &settings)]);
        let (opened, run) = open_with(&tls, store).await;
        let ended = opened.unwrap_err();
        assert_eq!(matches!(ended, Ended::SessionConflict), conflict);
        assert_eq!(matches!(ended, Ended::SessionFailed(_)), !conflict);
        let migrated = requests(&tls, "POST", "/v2/session").await;
        assert_eq!(migrated.len(), tries, "{answer}");
        assert!(requests(&tls, "POST", "/session").await.is_empty());
        assert_eq!(run.lines.count("error: Failed to create session. "), 1);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn migrated_settings_of_another_server_or_flow_still_fall_back() {
    for (hosted, v2_flow) in [(false, true), (true, false)] {
        let tls = TlsMock::start().await;
        mount(&tls, "POST", "/token", token_answer("token-1"), 10).await;
        mount(&tls, "POST", "/v2/session", ResponseTemplate::new(403), 10).await;
        mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
        let settings = migrated_flags(&tls, hosted, v2_flow);
        let store = store_with(&[(ConfigType::Runner, &settings)]);
        let (opened, _) = open_with(&tls, store).await;
        opened.unwrap();
        assert_eq!(requests(&tls, "POST", "/session").await.len(), 1);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_environment_can_give_the_migrated_settings_of_github_com_a_way_back() {
    // "no" is not a true value, so it changes nothing.
    for (value, falls_back) in [("TRUE", true), ("no", false)] {
        let tls = TlsMock::start().await;
        mount(&tls, "POST", "/token", token_answer("token-1"), 10).await;
        mount(&tls, "POST", "/v2/session", ResponseTemplate::new(403), 10).await;
        mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
        let mut settings = migrated_runner(&tls);
        settings["gitHubUrl"] = json!("https://github.com/octo-org");
        settings["useV2Flow"] = json!(true);
        let store = store_with(&[(ConfigType::Runner, &settings)]);
        let host = hosting(JobSettings {
            env: vec![(FORCE_GHES.to_owned(), value.to_owned())],
            ..no_results()
        });
        let registration = registration(&tls, false);
        let policy = vss::CONNECTION;
        let (opened, _) = with_host(&tls, &registration, store, policy, host, async |listener| {
            listener.open().await
        })
        .await;
        assert_eq!(opened.is_ok(), falls_back, "{value}");
        let original = requests(&tls, "POST", "/session").await;
        assert_eq!(original.len(), usize::from(falls_back), "{value}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn migrated_settings_of_github_com_without_a_broker_stop_the_listener() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 10).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    let mut settings = migrated_flags(&tls, true, true);
    settings.as_object_mut().unwrap().remove("serverUrlV2");
    let (opened, _) = open_with(&tls, store_with(&[(ConfigType::Runner, &settings)])).await;
    let ended = opened.unwrap_err();
    assert!(
        matches!(ended, Ended::MigratedSettings(SetupError::NoBroker)),
        "{ended:?}"
    );
    assert!(tls.server().received_requests().await.unwrap().is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn the_original_settings_count_conflicts_anew() {
    // A new listener is built for .runner, with its own counts.
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 20).await;
    mount(&tls, "POST", "/v2/session", ResponseTemplate::new(409), 20).await;
    mount(&tls, "POST", "/session", ResponseTemplate::new(409), 1).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    let store = store_with(&[(ConfigType::Runner, &migrated_runner(&tls))]);
    let (opened, _) = open_with(&tls, store).await;
    opened.unwrap();
    assert_eq!(requests(&tls, "POST", "/session").await.len(), 2);
}

#[tokio::test(flavor = "current_thread")]
async fn the_original_settings_still_stop_after_a_fall_back() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 10).await;
    mount(&tls, "POST", "/v2/session", ResponseTemplate::new(403), 10).await;
    mount(&tls, "POST", "/session", ResponseTemplate::new(403), 10).await;
    let store = store_with(&[(ConfigType::Runner, &migrated_runner(&tls))]);
    let (opened, _) = open_with(&tls, store).await;
    assert!(matches!(opened, Err(Ended::SessionFailed(_))), "{opened:?}");
    assert_eq!(requests(&tls, "POST", "/session").await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn migrated_settings_that_cannot_be_used_leave_runner() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 10).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), ".runner_migrated", "{");
    let (opened, run) = open_with(&tls, ConfigStore::Dir(dir.path().to_path_buf())).await;
    opened.unwrap();
    assert!(run.lines.has("warning: Failed to load migrated settings: "));
    // Without ServerUrlV2 the session cannot be opened.
    let mut no_broker = migrated_runner(&tls);
    no_broker.as_object_mut().unwrap().remove("serverUrlV2");
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 10).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    let (opened, run) = open_with(&tls, store_with(&[(ConfigType::Runner, &no_broker)])).await;
    opened.unwrap();
    assert!(
        run.lines
            .has("warning: Cannot use the migrated settings: ServerUrlV2 is not set")
    );
    assert_eq!(requests(&tls, "POST", "/session").await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn the_token_comes_from_oauth_migrated_credentials() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token2", token_answer("token-2"), 10).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    let credentials = migrated_credentials(&tls, "OAuth");
    let (opened, _) = open_with(&tls, store_with(&[(ConfigType::Credentials, &credentials)])).await;
    opened.unwrap();
    assert!(requests(&tls, "POST", "/token").await.is_empty());
    assert_eq!(requests(&tls, "POST", "/token2").await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn the_runner_server_takes_its_token_from_migrated_credentials_too() {
    // The server credentials prefer `.credentials_migrated`.
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token2", token_answer("token-2"), 10).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    let updates = "/pipelines/_apis/distributedtask/pools/0/agents/7/updates";
    mount(&tls, "PUT", updates, json_answer(200, &json!({})), 1).await;
    let credentials = migrated_credentials(&tls, "OAuth");
    let store = store_with(&[(ConfigType::Credentials, &credentials)]);
    let mut registration = registration(&tls, false);
    registration.settings.server_url = Some(tls.url("/pipelines/"));
    let (sent, _) = with_listener_for(&tls, &registration, store, async |listener| {
        listener.open().await.unwrap();
        listener
            .pipelines(async |pipelines, client| pipelines.update_state(client, 0, 7, "x").await)
            .await
    })
    .await;
    sent.unwrap();
    assert!(requests(&tls, "POST", "/token").await.is_empty());
    let update = requests(&tls, "PUT", updates).await;
    assert_eq!(update[0].headers["authorization"], "Bearer token-2");
}

#[tokio::test(flavor = "current_thread")]
async fn unreadable_migrated_credentials_stop_the_listener() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 10).await;
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), ".credentials_migrated", "{");
    let (opened, _) = open_with(&tls, ConfigStore::Dir(dir.path().to_path_buf())).await;
    assert!(matches!(opened, Err(Ended::Files(_))), "{opened:?}");
    assert!(tls.server().received_requests().await.unwrap().is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn new_migrated_credentials_count_from_a_token_refresh_or_a_failed_poll() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 10).await;
    mount(&tls, "POST", "/token2", token_answer("token-2"), 10).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    // Five broker attempts make one failed poll.
    mount(&tls, "GET", "/message", ResponseTemplate::new(500), 5).await;
    let message = json_answer(
        200,
        &json!({ "messageId": 1, "messageType": "x", "body": "" }),
    );
    mount(&tls, "GET", "/message", message, 10).await;
    let registration = registration(&tls, false);
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::Dir(dir.path().to_path_buf());
    let file = |scheme| migrated_credentials(&tls, scheme).to_string();
    let (tokens, _) = with_listener_for(&tls, &registration, store, async |listener| {
        listener.open().await.unwrap();
        put(dir.path(), ".credentials_migrated", &file("OAuth"));
        // The failed poll reloads the credentials.
        listener.next_message().await.unwrap();
        let after_poll = requests(&tls, "POST", "/token2").await.len();
        // A scheme other than OAuth leaves .credentials.
        put(dir.path(), ".credentials_migrated", &file("oauth"));
        // A forced token refresh reloads them as well.
        listener.refresh_token().unwrap();
        listener.next_message().await.unwrap();
        (after_poll, requests(&tls, "POST", "/token").await.len())
    })
    .await;
    assert_eq!(tokens, (1, 2));
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_new_session_with_migrated_settings_stops_with_the_poll_error() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 20).await;
    mount(&tls, "POST", "/v2/session", ResponseTemplate::new(500), 2).await;
    mount(&tls, "POST", "/v2/session", session_answer(SESSION_A), 1).await;
    mount(&tls, "POST", "/v2/session", ResponseTemplate::new(500), 10).await;
    let invalid = json_answer(400, &fixture_body(SESSION_INVALID));
    mount(&tls, "GET", "/v2/message", invalid, 10).await;
    let store = store_with(&[(ConfigType::Runner, &migrated_runner(&tls))]);
    let registration = registration(&tls, false);
    let (ended, _) = with_listener_for(&tls, &registration, store, async |listener| {
        listener.open().await.unwrap();
        listener.next_message().await.unwrap_err()
    })
    .await;
    assert!(matches!(ended, Ended::PollFailed(_)), "{ended:?}");
    // The listener keeps its count: two failures of the first opening, so
    // the next one ends it.
    assert_eq!(requests(&tls, "POST", "/v2/session").await.len(), 4);
    assert!(requests(&tls, "POST", "/session").await.is_empty());
}
