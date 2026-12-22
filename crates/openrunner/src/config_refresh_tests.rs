use std::fs;
use std::os::unix::fs::PermissionsExt;

use openrunner_testkit::TlsMock;
use serde_json::{Value, json};
use wiremock::ResponseTemplate;

use super::*;
use crate::auth_migration::FAILURE_DEFERRAL;
use crate::config_store::ConfigStore;
use crate::listener::migration_tests::queued;
use crate::listener::tests::{
    Run, json_answer, mount, query, registration, requests, token_answer, with_listener_for,
};
use crate::registration::Registration;

const REFRESH_RUNNER: &str = "/pipelines/_apis/distributedtask/agents/7/runnerconfigrefresh/runner";
const REFRESH_CREDENTIALS: &str =
    "/pipelines/_apis/distributedtask/agents/7/runnerconfigrefresh/credentials";
const UPDATES: &str = "/pipelines/_apis/distributedtask/pools/3/agents/7/updates";
/// The message's refresh URL, on the mock so that a request to it shows.
const REFRESH_URL: &str = "/refresh-url";
const QUALIFIED_ID: &str = "/example-org/example-repo/runners/7";

/// The listener's registration: agent 7 named `runner` in pool 3, its
/// server under `/pipelines/`.
fn served(tls: &TlsMock) -> Registration {
    let mut registration = registration(tls, false);
    registration.settings.server_url = Some(tls.url("/pipelines/"));
    registration.settings.pool_id = 3;
    registration
}

/// `.runner` of the same registration, as registration writes it.
fn runner_file(tls: &TlsMock) -> Value {
    json!({
        "agentId": 7,
        "agentName": "runner",
        "poolId": 3,
        "serverUrl": tls.url("/pipelines/"),
        "serverUrlV2": tls.url("/")
    })
}

/// `.credentials` of the same registration with `data` merged in.
fn credentials_file(tls: &TlsMock, scheme: &str, data: &Value) -> Value {
    let mut all = json!({ "clientId": "client", "authorizationUrl": tls.url("/token") });
    for (key, value) in data.as_object().unwrap() {
        all[key] = value.clone();
    }
    json!({ "scheme": scheme, "data": all })
}

fn put(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    fs::write(&path, text).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
}

/// A mock with the token service and a registration directory.
async fn setup() -> (TlsMock, tempfile::TempDir) {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 100).await;
    let dir = tempfile::tempdir().unwrap();
    put(
        dir.path(),
        ".runner",
        &format!("\u{feff}{}", runner_file(&tls)),
    );
    let credentials = credentials_file(&tls, "OAuth", &json!({}));
    put(dir.path(), ".credentials", &credentials.to_string());
    (tls, dir)
}

fn message(tls: &TlsMock, config_type: &str, service_type: &str) -> Value {
    json!({
        "runnerQualifiedId": QUALIFIED_ID,
        "configType": config_type,
        "serviceType": service_type,
        "configRefreshURL": tls.url(REFRESH_URL)
    })
}

/// The wrapped answer of a refresh with `text` as the new file.
fn new_file(text: &str) -> ResponseTemplate {
    let value = BASE64.encode(text);
    json_answer(200, &json!({ "count": value.len(), "value": value }))
}

async fn run_refresh(
    tls: &TlsMock,
    registration: &Registration,
    store: ConfigStore,
    body: &Value,
) -> Run {
    let text = body.to_string();
    let ((), run) = with_listener_for(tls, registration, store, async |listener| {
        refresh(listener, &text, REFRESH_LIMIT).await.unwrap();
    })
    .await;
    run
}

async fn refresh_dir(tls: &TlsMock, dir: &Path, body: &Value) -> Run {
    run_refresh(tls, &served(tls), ConfigStore::Dir(dir.to_path_buf()), body).await
}

#[tokio::test(flavor = "current_thread")]
async fn a_refreshed_file_is_not_written_next_to_the_files_of_another_registration() {
    let (tls, dir) = setup().await;
    let path = dir.path().join("registration");
    fs::create_dir(&path).unwrap();
    fs::copy(dir.path().join(".runner"), path.join(".runner")).unwrap();
    let refreshed = new_file(&runner_file(&tls).to_string());
    mount(&tls, "POST", REFRESH_RUNNER, refreshed, 1).await;
    mount(&tls, "PUT", UPDATES, json_answer(200, &json!({})), 1).await;
    let body = message(&tls, "runner", "pipelines").to_string();
    let store = ConfigStore::Dir(path.clone());
    with_listener_for(&tls, &served(&tls), store, async |listener| {
        // Another registration takes the path.
        fs::rename(&path, dir.path().join("old")).unwrap();
        fs::create_dir(&path).unwrap();
        fs::copy(dir.path().join(".runner"), path.join(".runner")).unwrap();
        refresh(listener, &body, REFRESH_LIMIT).await.unwrap();
    })
    .await;
    assert_eq!(names(&path), [".runner"]);
    assert_eq!(traces(&tls).await.len(), 1);
}

/// The traces the registration reported, in order; each update carries the
/// `RefreshConfig` state.
async fn traces(tls: &TlsMock) -> Vec<String> {
    requests(tls, "PUT", UPDATES)
        .await
        .iter()
        .map(|request| {
            assert_eq!(query(request, "currentState"), "RefreshConfig");
            query(request, "updateTrace")
        })
        .collect()
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[tokio::test(flavor = "current_thread")]
async fn a_refreshed_runner_file_is_kept_and_reported() {
    let (tls, dir) = setup().await;
    let mut refreshed = runner_file(&tls);
    refreshed["serverUrlV2"] = json!(tls.url("/v2/"));
    mount(
        &tls,
        "POST",
        REFRESH_RUNNER,
        new_file(&refreshed.to_string()),
        1,
    )
    .await;
    mount(&tls, "PUT", UPDATES, json_answer(200, &json!({})), 1).await;
    let run = refresh_dir(&tls, dir.path(), &message(&tls, "runner", "pipelines")).await;
    // The body is the base64 of the file text without the byte order mark.
    let sent = requests(&tls, "POST", REFRESH_RUNNER).await;
    let original = runner_file(&tls).to_string();
    assert_eq!(
        sent[0].body,
        serde_json::to_vec(&BASE64.encode(&original)).unwrap()
    );
    let kept = dir.path().join(".runner_migrated");
    assert_eq!(fs::read_to_string(&kept).unwrap(), refreshed.to_string());
    assert_eq!(
        fs::metadata(&kept).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        traces(&tls).await,
        ["Runner settings updated successfully."]
    );
    assert!(
        run.lines
            .has("Received RunnerRefreshConfigMessage for 'runner' config file")
    );
    assert!(
        run.lines
            .has("Config refresh: Runner settings updated successfully.")
    );
    // The refresh URL of the message is never opened.
    assert!(requests(&tls, "GET", REFRESH_URL).await.is_empty());
    assert!(requests(&tls, "POST", REFRESH_URL).await.is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn the_unchanged_file_github_hands_back_is_kept() {
    // github.com answers with the file that was sent.
    let (tls, dir) = setup().await;
    mount(
        &tls,
        "POST",
        REFRESH_RUNNER,
        new_file(&runner_file(&tls).to_string()),
        1,
    )
    .await;
    mount(&tls, "PUT", UPDATES, json_answer(200, &json!({})), 1).await;
    refresh_dir(&tls, dir.path(), &message(&tls, "runner", "pipelines")).await;
    let kept = fs::read_to_string(dir.path().join(".runner_migrated")).unwrap();
    assert_eq!(kept, runner_file(&tls).to_string());
    assert_eq!(
        traces(&tls).await,
        ["Runner settings updated successfully."]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn no_new_file_is_neither_kept_nor_reported() {
    // An empty answer means no change, and the refresh ends without a
    // trace.
    for answer in [
        json!({ "count": 0, "value": "" }),
        json!({ "count": 0, "value": null }),
    ] {
        let (tls, dir) = setup().await;
        mount(&tls, "POST", REFRESH_RUNNER, json_answer(200, &answer), 1).await;
        let run = refresh_dir(&tls, dir.path(), &message(&tls, "runner", "pipelines")).await;
        assert_eq!(names(dir.path()), [".credentials", ".runner"]);
        assert!(requests(&tls, "PUT", UPDATES).await.is_empty());
        assert!(!run.lines.has("Config refresh:"));
    }
}

/// Messages the refresh refuses before it calls the service, with the
/// trace of each.
fn refused_messages(tls: &TlsMock) -> Vec<(Value, String)> {
    let mut no_url = message(tls, "runner", "pipelines");
    no_url["configRefreshURL"] = json!("");
    let with_id = |id: &str| {
        let mut body = message(tls, "runner", "pipelines");
        body["runnerQualifiedId"] = json!(id);
        body
    };
    vec![
        (no_url, "Failed to update runner 'runner' config: configRefreshUrl is empty.".to_owned()),
        (
            with_id("/example-org/example-repo/runners/07"),
            "Runner qualified id '/example-org/example-repo/runners/07' does not match the current runner '7'.".to_owned(),
        ),
        (
            with_id("example-org/runners/7"),
            "Runner qualified id 'example-org/runners/7' does not match the current runner '7'.".to_owned(),
        ),
        (message(tls, "settings", "pipelines"), "Invalid config type 'settings'.".to_owned()),
        (
            message(tls, "Runner", "runner-admin"),
            "Failed to update runner 'Runner' config: Runner admin service is not supported.".to_owned(),
        ),
        (message(tls, "credentials", "other"), "Invalid service type 'other'.".to_owned()),
    ]
}

#[tokio::test(flavor = "current_thread")]
async fn a_message_for_another_runner_or_service_is_refused_before_any_call() {
    let count = refused_messages(&setup().await.0).len();
    for index in 0..count {
        let (tls, dir) = setup().await;
        let (body, expected) = refused_messages(&tls).swap_remove(index);
        mount(&tls, "PUT", UPDATES, json_answer(200, &json!({})), 1).await;
        refresh_dir(&tls, dir.path(), &body).await;
        assert_eq!(traces(&tls).await, std::slice::from_ref(&expected));
        assert!(
            requests(&tls, "POST", REFRESH_RUNNER).await.is_empty(),
            "{expected}"
        );
        assert!(
            requests(&tls, "POST", REFRESH_CREDENTIALS).await.is_empty(),
            "{expected}"
        );
        assert_eq!(names(dir.path()), [".credentials", ".runner"]);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn types_match_without_case_and_empty_id_parts_are_dropped() {
    // configType and serviceType compare without case; empty parts of the
    // qualified id are dropped.
    let (tls, dir) = setup().await;
    mount(
        &tls,
        "POST",
        REFRESH_RUNNER,
        new_file(&runner_file(&tls).to_string()),
        1,
    )
    .await;
    mount(&tls, "PUT", UPDATES, json_answer(200, &json!({})), 1).await;
    let mut body = message(&tls, "rUNNEr", "Pipelines");
    body["RunnerQualifiedId"] = json!("//example-org//example-repo/runners/7/");
    body.as_object_mut().unwrap().remove("runnerQualifiedId");
    refresh_dir(&tls, dir.path(), &body).await;
    assert_eq!(
        traces(&tls).await,
        ["Runner settings updated successfully."]
    );
}

/// Refreshed `.runner` files of another registration, with the start of
/// each trace.
fn refused_runner_files(tls: &TlsMock) -> Vec<(String, String)> {
    let with = |key: &str, value: Value| {
        let mut file = runner_file(tls);
        file[key] = value;
        BASE64.encode(file.to_string())
    };
    let repeated = r#"{"agentId": 7, "AgentId": 7, "agentName": "runner"}"#;
    vec![
        (with("agentId", json!(8)), "Runner id in refreshed config '8' does not match the current runner '7'.".to_owned()),
        (
            with("agentName", json!("other")),
            "Runner name in refreshed config 'other' does not match the current runner 'runner'.".to_owned(),
        ),
        (
            with("serverUrlV2", json!("http://broker.example.com/")),
            "Failed to convert runner config from json: refreshed .runner: serverUrlV2 is not an https URL".to_owned(),
        ),
        (BASE64.encode(repeated), "Failed to convert runner config from json: refreshed .runner: AgentId appears twice".to_owned()),
        ("@@".to_owned(), "Failed to update runner 'runner' config: refreshed .runner: not base64".to_owned()),
    ]
}

#[tokio::test(flavor = "current_thread")]
async fn a_refreshed_runner_file_that_is_not_this_runners_is_refused() {
    let count = refused_runner_files(&setup().await.0).len();
    for index in 0..count {
        let (tls, dir) = setup().await;
        let (value, expected) = refused_runner_files(&tls).swap_remove(index);
        let answer = json_answer(200, &json!({ "count": value.len(), "value": value }));
        mount(&tls, "POST", REFRESH_RUNNER, answer, 1).await;
        mount(&tls, "PUT", UPDATES, json_answer(200, &json!({})), 1).await;
        refresh_dir(&tls, dir.path(), &message(&tls, "runner", "pipelines")).await;
        let sent = traces(&tls).await;
        assert!(sent[0].starts_with(&expected), "{sent:?}");
        // The trace names no local path.
        assert!(!sent[0].contains(dir.path().to_str().unwrap()), "{sent:?}");
        assert_eq!(names(dir.path()), [".credentials", ".runner"]);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn refreshed_credentials_are_kept_and_say_whether_migration_starts() {
    // The presence of authorizationUrlV2 enables the migration, even for an
    // empty value.
    let cases = [
        (
            json!({ "AuthorizationURLv2": "" }),
            "Runner credentials updated successfully. Auth migration is enabled.",
        ),
        (
            json!({ "requireFipsCryptography": "False" }),
            "Runner credentials updated successfully. Auth migration is disabled.",
        ),
    ];
    for (data, expected) in cases {
        let (tls, dir) = setup().await;
        let refreshed = credentials_file(&tls, "OAuth", &data).to_string();
        mount(&tls, "POST", REFRESH_CREDENTIALS, new_file(&refreshed), 1).await;
        mount(&tls, "PUT", UPDATES, json_answer(200, &json!({})), 1).await;
        refresh_dir(&tls, dir.path(), &message(&tls, "credentials", "pipelines")).await;
        let original = credentials_file(&tls, "OAuth", &json!({})).to_string();
        let sent = requests(&tls, "POST", REFRESH_CREDENTIALS).await;
        assert_eq!(
            sent[0].body,
            serde_json::to_vec(&BASE64.encode(&original)).unwrap()
        );
        let kept = fs::read_to_string(dir.path().join(".credentials_migrated")).unwrap();
        assert_eq!(kept, refreshed);
        assert_eq!(traces(&tls).await, [expected]);
    }
}

/// The migration state after a credentials refresh with `data`, the
/// migration first allowed or not: now, after an hour and after a year.
async fn migration_after(
    data: &Value,
    allowed_first: bool,
    saved: bool,
) -> ([bool; 3], Vec<String>) {
    let (tls, dir) = setup().await;
    let refreshed = credentials_file(&tls, "OAuth", data).to_string();
    mount(&tls, "POST", REFRESH_CREDENTIALS, new_file(&refreshed), 1).await;
    mount(&tls, "PUT", UPDATES, json_answer(200, &json!({})), 1).await;
    let mut registration = served(&tls);
    registration.credentials.enable_auth_migration_by_default = allowed_first;
    let store = ConfigStore::Dir(dir.path().to_path_buf());
    let text = message(&tls, "credentials", "pipelines").to_string();
    if !saved {
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o500)).unwrap();
    }
    let (states, _) = with_listener_for(&tls, &registration, store, async |listener| {
        refresh(listener, &text, REFRESH_LIMIT).await.unwrap();
        let now = Instant::now();
        let migration = listener.migration();
        let traces = queued(migration);
        let second = Duration::from_secs(1);
        let states = [
            migration.allowed(now),
            migration.allowed(now + FAILURE_DEFERRAL + second),
            migration.allowed(now + NO_V2_DEFERRAL + second),
        ];
        (states, traces)
    })
    .await;
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    states
}

#[tokio::test(flavor = "current_thread")]
async fn saved_credentials_enable_the_migration_or_defer_it_for_a_year() {
    // After the save, authorizationUrlV2
    // enables the migration and its absence defers it for 365 days.
    let v2 = json!({ "authorizationUrlV2": "" });
    let enabled = migration_after(&v2, false, true).await;
    assert_eq!(
        enabled,
        ([true; 3], vec!["Credential file updated".to_owned()])
    );
    let none = json!({});
    let (states, traces) = migration_after(&none, true, true).await;
    assert_eq!(states, [false, false, true]);
    let deferred = "Credential file does not contain authorizationUrlV2";
    assert_eq!(traces, ["EnableAuthMigrationByDefault", deferred]);
    // A file that cannot be saved changes nothing (:212 throws first).
    assert_eq!(
        migration_after(&v2, false, false).await,
        ([false; 3], vec![])
    );
    let (states, traces) = migration_after(&none, true, false).await;
    assert_eq!(states, [true; 3]);
    assert_eq!(traces, ["EnableAuthMigrationByDefault"]);
}

/// Refreshed credentials of another client, with each trace.
fn refused_credentials(tls: &TlsMock) -> Vec<(Value, String)> {
    let mut no_scheme = credentials_file(tls, "OAuth", &json!({}));
    no_scheme.as_object_mut().unwrap().remove("scheme");
    let other_url = "https://tokenghub.actions.githubusercontent.com/other";
    vec![
        (
            credentials_file(tls, "oauth", &json!({})),
            "Credential scheme in refreshed config 'oauth' does not match the current credential scheme 'OAuth'.".to_owned(),
        ),
        (no_scheme, "Credential scheme in refreshed config 'Empty' does not match the current credential scheme 'OAuth'.".to_owned()),
        (
            credentials_file(tls, "OAuth", &json!({ "clientId": "other" })),
            "Credential clientId in refreshed config 'other' does not match the current credential clientId 'client'.".to_owned(),
        ),
        (
            credentials_file(tls, "OAuth", &json!({ "authorizationUrl": other_url })),
            format!(
                "Credential authorizationUrl in refreshed config '{other_url}' does not match the current credential authorizationUrl '{}'.",
                tls.url("/token")
            ),
        ),
    ]
}

#[tokio::test(flavor = "current_thread")]
async fn refreshed_credentials_of_another_client_are_refused() {
    let count = refused_credentials(&setup().await.0).len();
    for index in 0..count {
        // Each case is built for the mock it runs against.
        let (tls, dir) = setup().await;
        let (file, expected) = refused_credentials(&tls).swap_remove(index);
        mount(
            &tls,
            "POST",
            REFRESH_CREDENTIALS,
            new_file(&file.to_string()),
            1,
        )
        .await;
        mount(&tls, "PUT", UPDATES, json_answer(200, &json!({})), 1).await;
        refresh_dir(&tls, dir.path(), &message(&tls, "credentials", "pipelines")).await;
        assert_eq!(traces(&tls).await, [expected]);
        assert_eq!(names(dir.path()), [".credentials", ".runner"]);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn credentials_with_a_scheme_other_than_oauth_are_not_sent() {
    // The current scheme compares with case.
    let (tls, dir) = setup().await;
    let credentials = credentials_file(&tls, "oauth", &json!({}));
    put(dir.path(), ".credentials", &credentials.to_string());
    mount(&tls, "PUT", UPDATES, json_answer(200, &json!({})), 1).await;
    refresh_dir(&tls, dir.path(), &message(&tls, "credentials", "pipelines")).await;
    assert_eq!(
        traces(&tls).await,
        ["Not supported credential scheme 'oauth'."]
    );
    assert!(requests(&tls, "POST", REFRESH_CREDENTIALS).await.is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn a_refused_or_slow_refresh_is_reported() {
    let (tls, dir) = setup().await;
    mount(&tls, "POST", REFRESH_RUNNER, ResponseTemplate::new(400), 1).await;
    mount(&tls, "PUT", UPDATES, json_answer(200, &json!({})), 1).await;
    refresh_dir(&tls, dir.path(), &message(&tls, "runner", "pipelines")).await;
    let sent = traces(&tls).await;
    assert!(
        sent[0].starts_with("Failed to refresh runner config: "),
        "{sent:?}"
    );
    assert!(sent[0].contains("400"), "{sent:?}");

    let (tls, dir) = setup().await;
    let slow = new_file("{}").set_delay(Duration::from_secs(5));
    mount(&tls, "POST", REFRESH_RUNNER, slow, 1).await;
    mount(&tls, "PUT", UPDATES, json_answer(200, &json!({})), 1).await;
    let text = message(&tls, "runner", "pipelines").to_string();
    let store = ConfigStore::Dir(dir.path().to_path_buf());
    with_listener_for(&tls, &served(&tls), store, async |listener| {
        refresh(listener, &text, Duration::from_millis(300))
            .await
            .unwrap();
    })
    .await;
    assert_eq!(
        traces(&tls).await,
        ["Failed to refresh runner config: no answer within 300ms"]
    );
    assert_eq!(names(dir.path()), [".credentials", ".runner"]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_file_that_cannot_be_saved_is_reported_without_its_path() {
    let (tls, dir) = setup().await;
    mount(
        &tls,
        "POST",
        REFRESH_RUNNER,
        new_file(&runner_file(&tls).to_string()),
        1,
    )
    .await;
    mount(&tls, "PUT", UPDATES, json_answer(200, &json!({})), 1).await;
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o500)).unwrap();
    let run = refresh_dir(&tls, dir.path(), &message(&tls, "runner", "pipelines")).await;
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        traces(&tls).await,
        ["Failed to update runner 'runner' config: the refreshed runner file cannot be saved."]
    );
    // The error line names the local path for the user.
    let prefix = format!(
        "error: Cannot keep the refreshed file: {}/",
        dir.path().display()
    );
    assert!(run.lines.has(&prefix));
    assert_eq!(names(dir.path()), [".credentials", ".runner"]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_report_is_written_and_nothing_else_stops() {
    // A failed report is written and the refresh goes on.
    let (tls, dir) = setup().await;
    mount(&tls, "PUT", UPDATES, ResponseTemplate::new(400), 1).await;
    let run = refresh_dir(&tls, dir.path(), &message(&tls, "settings", "pipelines")).await;
    assert!(
        run.lines
            .has("Config refresh: Invalid config type 'settings'.")
    );
    assert!(run.lines.has("error: Failed to report telemetry: "));
}

#[tokio::test(flavor = "current_thread")]
async fn without_a_runner_server_no_request_is_sent() {
    // The pipelines connection opens only for a ServerUrl other than
    // ServerUrlV2, without regard to case.
    for server_url in [None, Some("same")] {
        let (tls, dir) = setup().await;
        let mut registration = served(&tls);
        registration.settings.server_url = server_url.map(|_| tls.url("/").to_uppercase());
        let store = ConfigStore::Dir(dir.path().to_path_buf());
        let run = run_refresh(
            &tls,
            &registration,
            store,
            &message(&tls, "runner", "pipelines"),
        )
        .await;
        assert!(run.lines.has("Config refresh: Failed to refresh runner config: the runner has no pipelines connection"));
        assert!(
            run.lines
                .has("error: Failed to report telemetry: the runner has no pipelines connection")
        );
        assert!(tls.server().received_requests().await.unwrap().is_empty());
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_refused_token_is_renewed_once() {
    let (tls, dir) = setup().await;
    mount(&tls, "POST", REFRESH_RUNNER, ResponseTemplate::new(401), 1).await;
    mount(
        &tls,
        "POST",
        REFRESH_RUNNER,
        new_file(&runner_file(&tls).to_string()),
        1,
    )
    .await;
    mount(&tls, "PUT", UPDATES, json_answer(200, &json!({})), 1).await;
    refresh_dir(&tls, dir.path(), &message(&tls, "runner", "pipelines")).await;
    assert_eq!(requests(&tls, "POST", "/token").await.len(), 2);
    assert_eq!(
        traces(&tls).await,
        ["Runner settings updated successfully."]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_jit_registration_keeps_the_new_file_in_memory() {
    let (tls, _) = setup().await;
    let mut refreshed = runner_file(&tls);
    refreshed["serverUrlV2"] = json!(tls.url("/v2/"));
    mount(
        &tls,
        "POST",
        REFRESH_RUNNER,
        new_file(&refreshed.to_string()),
        1,
    )
    .await;
    mount(&tls, "PUT", UPDATES, json_answer(200, &json!({})), 1).await;
    let credentials = credentials_file(&tls, "OAuth", &json!({})).to_string();
    let store = ConfigStore::memory(runner_file(&tls).to_string(), credentials);
    let text = message(&tls, "runner", "pipelines").to_string();
    let (kept, _) = with_listener_for(&tls, &served(&tls), store, async |listener| {
        refresh(listener, &text, REFRESH_LIMIT).await.unwrap();
        listener.store().migrated_settings().unwrap()
    })
    .await;
    assert_eq!(kept.unwrap().server_url_v2, Some(tls.url("/v2/")));
    assert_eq!(
        traces(&tls).await,
        ["Runner settings updated successfully."]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn message_values_cannot_forge_lines_and_must_be_text() {
    let (tls, dir) = setup().await;
    mount(&tls, "PUT", UPDATES, json_answer(200, &json!({})), 2).await;
    let forged = message(&tls, "x\n[other] y", "pipelines");
    let run = refresh_dir(&tls, dir.path(), &forged).await;
    assert!(
        run.lines
            .has("Received RunnerRefreshConfigMessage for 'x\\n[other] y' config file")
    );
    assert_eq!(traces(&tls).await, ["Invalid config type 'x\n[other] y'."]);
    let mut number = message(&tls, "runner", "pipelines");
    number["configType"] = json!(5);
    let run = refresh_dir(&tls, dir.path(), &number).await;
    assert!(
        run.lines
            .has("error: Cannot read the RunnerRefreshConfig message: configType is not text.")
    );
    assert_eq!(traces(&tls).await.len(), 1);
}

/// Whether `body` restarts the session, with the files of `store`.
async fn restarts(tls: &TlsMock, store: ConfigStore, body: &str) -> bool {
    let (restart, _) = with_listener_for(tls, &served(tls), store, async |listener| {
        refresh(listener, body, Duration::from_millis(300))
            .await
            .unwrap()
    })
    .await;
    restart
}

#[tokio::test(flavor = "current_thread")]
async fn a_runner_message_restarts_the_session_whatever_the_update_gave() {
    // The restart flag is set after the refresh, comparing the type without
    // case; the outcome of the refresh does not count.
    let (tls, dir) = setup().await;
    mount(&tls, "PUT", UPDATES, ResponseTemplate::new(400), 10).await;
    let on_disk = || ConfigStore::Dir(dir.path().to_path_buf());
    let refused = message(&tls, "Runner", "other").to_string();
    assert!(restarts(&tls, on_disk(), &refused).await);
    let credentials = message(&tls, "credentials", "other").to_string();
    assert!(!restarts(&tls, on_disk(), &credentials).await);
    // .runner cannot be read: no update, still a restart.
    let empty = ConfigStore::memory(String::new(), String::new());
    assert!(restarts(&tls, empty, &refused).await);
    // A body that cannot be read names no type.
    assert!(!restarts(&tls, on_disk(), "[1]").await);
}
