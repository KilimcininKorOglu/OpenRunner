//! The broker listener with the auth migration allowed
//! (`BrokerMessageListener.cs`, `OAuthCredential.cs:25-53`).

use openrunner_testkit::TlsMock;
use serde_json::json;
use wiremock::ResponseTemplate;

use super::tests::{
    RUNNER_NOT_FOUND, Run, SESSION_A, fixture_body, json_answer, mount, no_files, registration,
    requests, session_answer, token_answer, with_listener_for,
};
use super::*;
use crate::auth_migration::FAILURE_DEFERRAL;

const UPDATES: &str = "/pipelines/_apis/distributedtask/pools/0/agents/7/updates";
const DEPROVISIONED: &str = include_str!(
    "../../../tests/fixtures/protocol/source/get-message-error-HostedRunnerDeprovisioned.json"
);

/// A registration whose `.credentials` allows the migration from the
/// start, with `/token2` as its V2 URL and a runner server.
pub(crate) fn migrating(tls: &TlsMock) -> Registration {
    let mut registration = registration(tls, false);
    registration.credentials.enable_auth_migration_by_default = true;
    registration.credentials.authorization_url_v2 = Some(tls.url("/token2"));
    registration.settings.server_url = Some(tls.url("/pipelines/"));
    registration
}

/// Mounts both token URLs, `/token2` answering `token-2`.
pub(crate) async fn both_tokens(tls: &TlsMock) {
    mount(tls, "POST", "/token", token_answer("token-1"), 100).await;
    mount(tls, "POST", "/token2", token_answer("token-2"), 100).await;
}

/// The token URLs asked, in order.
async fn token_urls(tls: &TlsMock) -> Vec<String> {
    tls.server()
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .map(|request| request.url.path().to_owned())
        .filter(|path| path.starts_with("/token"))
        .collect()
}

fn bearer(request: &wiremock::Request) -> &str {
    request.headers["authorization"].to_str().unwrap()
}

fn a_message() -> ResponseTemplate {
    json_answer(
        200,
        &json!({ "messageId": 1, "messageType": "x", "body": "" }),
    )
}

async fn listen(tls: &TlsMock, registration: &Registration) -> (Result<Message, Ended>, Run) {
    with_listener_for(tls, registration, no_files(), async |listener| {
        listener.next_message().await
    })
    .await
}

#[tokio::test(flavor = "current_thread")]
async fn the_broker_takes_the_v2_url_and_the_runner_server_the_v1_url() {
    // BrokerMessageListener.cs:96 loads `_creds` without the V2 URL, :122
    // `_credsV2` with it; Runner.cs:318-325 allows it from the start.
    let tls = TlsMock::start().await;
    both_tokens(&tls).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    mount(&tls, "PUT", UPDATES, json_answer(200, &json!({})), 1).await;
    let (sent, _) = with_listener_for(&tls, &migrating(&tls), no_files(), async |listener| {
        listener.open().await.unwrap();
        listener
            .pipelines(async |pipelines, client| pipelines.update_state(client, 0, 7, "x").await)
            .await
    })
    .await;
    sent.unwrap();
    assert_eq!(token_urls(&tls).await, ["/token2", "/token"]);
    let session = requests(&tls, "POST", "/session").await;
    assert_eq!(bearer(&session[0]), "Bearer token-2");
    let update = requests(&tls, "PUT", UPDATES).await;
    assert_eq!(bearer(&update[0]), "Bearer token-1");
}

#[tokio::test(flavor = "current_thread")]
async fn a_v2_url_waits_for_the_migration() {
    // OAuthCredential.cs:31-33: the URL alone does not move the token.
    let tls = TlsMock::start().await;
    both_tokens(&tls).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    let mut registration = migrating(&tls);
    registration.credentials.enable_auth_migration_by_default = false;
    let (opened, _) = with_listener_for(&tls, &registration, no_files(), async |listener| {
        listener.open().await
    })
    .await;
    opened.unwrap();
    assert_eq!(token_urls(&tls).await, ["/token"]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_session_defers_the_migration_and_the_next_one_counts_as_usual() {
    // BrokerMessageListener.cs:189-227: with the migration allowed a 403
    // is retried and defers it; the next attempt has the V1 URL, and its
    // 403 stops as without the migration.
    let tls = TlsMock::start().await;
    both_tokens(&tls).await;
    let refused = json_answer(403, &json!({ "message": "denied" }));
    mount(&tls, "POST", "/session", refused, 2).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    let (opened, run) = with_listener_for(&tls, &migrating(&tls), no_files(), async |listener| {
        listener.open().await
    })
    .await;
    assert!(matches!(opened, Err(Ended::SessionFailed(_))), "{opened:?}");
    assert_eq!(token_urls(&tls).await, ["/token2", "/token"]);
    assert_eq!(run.waits, [SESSION_RETRY_WAIT]);
    assert_eq!(run.lines.count("Runner connect error"), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_poll_is_retried_with_the_v1_url() {
    // BrokerMessageListener.cs:338: RunnerNotFound stops only without the
    // migration; :384-393 defers it and reconnects before the next poll.
    let tls = TlsMock::start().await;
    both_tokens(&tls).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    let gone = json_answer(404, &fixture_body(RUNNER_NOT_FOUND));
    mount(&tls, "GET", "/message", gone, 1).await;
    mount(&tls, "GET", "/message", a_message(), 1).await;
    let (message, run) = listen(&tls, &migrating(&tls)).await;
    assert_eq!(message.unwrap().message_id, 1);
    assert_eq!(token_urls(&tls).await, ["/token2", "/token"]);
    assert_eq!(run.waits.len(), 1);
    let polls = requests(&tls, "GET", "/message").await;
    assert_eq!(bearer(&polls[1]), "Bearer token-1");
}

#[tokio::test(flavor = "current_thread")]
async fn the_second_failed_poll_meets_the_usual_rules() {
    let tls = TlsMock::start().await;
    both_tokens(&tls).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    let gone = json_answer(404, &fixture_body(RUNNER_NOT_FOUND));
    mount(&tls, "GET", "/message", gone, 2).await;
    mount(&tls, "GET", "/message", a_message(), 1).await;
    let (message, _) = listen(&tls, &migrating(&tls)).await;
    assert!(matches!(message, Err(Ended::RunnerNotFound)), "{message:?}");
    assert_eq!(requests(&tls, "GET", "/message").await.len(), 2);
}

#[tokio::test(flavor = "current_thread")]
async fn a_deprovisioned_runner_stops_with_the_migration_too() {
    // BrokerMessageListener.cs:329-333 rethrows it whatever the migration.
    let tls = TlsMock::start().await;
    both_tokens(&tls).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    let gone = json_answer(404, &fixture_body(DEPROVISIONED));
    mount(&tls, "GET", "/message", gone, 1).await;
    mount(&tls, "GET", "/message", a_message(), 1).await;
    let (message, _) = listen(&tls, &migrating(&tls)).await;
    assert!(matches!(message, Err(Ended::Deprovisioned)), "{message:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn a_changed_migration_gets_a_new_broker_token_before_the_next_poll() {
    // BrokerMessageListener.cs:292-297, :547-551.
    let tls = TlsMock::start().await;
    both_tokens(&tls).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    mount(&tls, "GET", "/message", a_message(), 1).await;
    let (message, _) = with_listener_for(&tls, &migrating(&tls), no_files(), async |listener| {
        listener.open().await.unwrap();
        listener.migration().defer(Instant::now(), FAILURE_DEFERRAL);
        listener.next_message().await
    })
    .await;
    message.unwrap();
    assert_eq!(token_urls(&tls).await, ["/token2", "/token"]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_session_opened_again_does_not_see_the_earlier_changes() {
    // A restart builds a new BrokerMessageListener (Runner.cs:428-486),
    // whose handler starts with its first session.
    let tls = TlsMock::start().await;
    both_tokens(&tls).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 2).await;
    mount(&tls, "DELETE", "/session", ResponseTemplate::new(200), 1).await;
    mount(&tls, "GET", "/message", a_message(), 1).await;
    let (message, _) = with_listener_for(&tls, &migrating(&tls), no_files(), async |listener| {
        listener.open().await.unwrap();
        listener.close().await.unwrap();
        listener.migration().defer(Instant::now(), FAILURE_DEFERRAL);
        listener.open().await.unwrap();
        listener.next_message().await
    })
    .await;
    message.unwrap();
    assert_eq!(token_urls(&tls).await, ["/token2", "/token"]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_change_before_the_first_session_asks_for_no_new_token() {
    // The handler is registered after the first session
    // (BrokerMessageListener.cs:148-153), so the enable at the start is
    // not seen.
    let tls = TlsMock::start().await;
    both_tokens(&tls).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    mount(&tls, "GET", "/message", a_message(), 1).await;
    let (message, _) = listen(&tls, &migrating(&tls)).await;
    message.unwrap();
    assert_eq!(token_urls(&tls).await, ["/token2"]);
}
