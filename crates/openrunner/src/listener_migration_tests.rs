//! The broker listener with the auth migration allowed
//! (`BrokerMessageListener.cs`, `OAuthCredential.cs:25-53`).

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use openrunner_testkit::TlsMock;
use serde_json::json;
use wiremock::ResponseTemplate;

use super::tests::{
    RUNNER_NOT_FOUND, Run, SESSION_A, fixture_body, json_answer, mount, no_files, registration,
    requests, session_answer, token_answer, with_listener_for,
};
use super::*;
use crate::auth_migration::{CLAIMS_INTERVAL, FAILURE_DEFERRAL, NO_V2_DEFERRAL, REPORT_GAP};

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
    let ((opened, traces), run) =
        with_listener_for(&tls, &migrating(&tls), no_files(), async |listener| {
            (listener.open().await, queued(listener.migration()))
        })
        .await;
    assert!(matches!(opened, Err(Ended::SessionFailed(_))), "{opened:?}");
    assert_eq!(token_urls(&tls).await, ["/token2", "/token"]);
    assert_eq!(run.waits, [SESSION_RETRY_WAIT]);
    assert_eq!(run.lines.count("Runner connect error"), 1);
    // BrokerMessageListener.cs:226 names the failure in the trace.
    assert_eq!(traces.len(), 2, "{traces:?}");
    assert_eq!(traces[0], "EnableAuthMigrationByDefault");
    let failed = "Session creation failed with exception: ";
    assert!(traces[1].starts_with(failed), "{traces:?}");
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
    let ((message, traces), run) =
        with_listener_for(&tls, &migrating(&tls), no_files(), async |listener| {
            (listener.next_message().await, queued(listener.migration()))
        })
        .await;
    assert_eq!(message.unwrap().message_id, 1);
    assert_eq!(token_urls(&tls).await, ["/token2", "/token"]);
    assert_eq!(run.waits.len(), 1);
    let polls = requests(&tls, "GET", "/message").await;
    assert_eq!(bearer(&polls[1]), "Bearer token-1");
    // BrokerMessageListener.cs:389.
    assert_eq!(traces.len(), 2, "{traces:?}");
    let failed = "Get next message failed with exception: ";
    assert!(traces[1].starts_with(failed), "{traces:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn the_poll_loop_sends_a_report_that_is_due() {
    // Runner.cs:1064-1114 runs beside the message loop; here the loop
    // sends what is due before each poll.
    let tls = TlsMock::start().await;
    both_tokens(&tls).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    mount(&tls, "PUT", UPDATES, json_answer(200, &json!({})), 1).await;
    mount(&tls, "GET", "/message", a_message(), 1).await;
    let (message, _) = with_listener_for(&tls, &migrating(&tls), no_files(), async |listener| {
        listener.open().await.unwrap();
        listener.migration().report_due(Instant::now());
        listener.next_message().await
    })
    .await;
    message.unwrap();
    assert_eq!(reported(&tls).await, ["EnableAuthMigrationByDefault"]);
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
        listener
            .migration()
            .defer(Instant::now(), FAILURE_DEFERRAL, "x");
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
        listener
            .migration()
            .defer(Instant::now(), FAILURE_DEFERRAL, "x");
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

/// A token whose payload is `payload`; the header and signature are not
/// read.
fn jwt(payload: &serde_json::Value) -> String {
    let payload = URL_SAFE_NO_PAD.encode(payload.to_string());
    format!("e30.{payload}.c2ln")
}

/// The traces queued for the telemetry, without their times.
pub(crate) fn queued(migration: &mut AuthMigration) -> Vec<String> {
    // Later than any report the tests make due.
    let mut at = Instant::now() + 2 * NO_V2_DEFERRAL;
    let mut traces = Vec::new();
    while let Some(report) = migration.take_report(at) {
        traces.push(report.split_once(": ").unwrap().1.to_owned());
        at += REPORT_GAP;
    }
    traces
}

/// The `updateTrace` of each telemetry report.
async fn reported(tls: &TlsMock) -> Vec<String> {
    requests(tls, "PUT", UPDATES)
        .await
        .iter()
        .map(|request| {
            let pairs: Vec<(String, String)> = request.url.query_pairs().into_owned().collect();
            assert!(pairs.contains(&("currentState".to_owned(), "RefreshConfig".to_owned())));
            let (_, trace) = pairs
                .into_iter()
                .find(|(key, _)| key == "updateTrace")
                .unwrap();
            trace.split_once(": ").unwrap().1.to_owned()
        })
        .collect()
}

/// Opens a session and runs the migration duties at each of `after`.
async fn duties(tls: &TlsMock, registration: &Registration, after: &[Duration]) -> (bool, Run) {
    with_listener_for(tls, registration, no_files(), async |listener| {
        listener.open().await.unwrap();
        let start = Instant::now();
        for wait in after {
            listener.migration_duties(start + *wait).await.unwrap();
        }
        listener.migration().allowed(Instant::now())
    })
    .await
}

const MINUTE: Duration = Duration::from_mins(1);

#[tokio::test(flavor = "current_thread")]
async fn the_first_change_is_reported_a_minute_later_to_the_runner_server() {
    // Runner.cs:324 enables it with "EnableAuthMigrationByDefault",
    // :926 queues it, :1069-1086 sends it after 60 s.
    let tls = TlsMock::start().await;
    both_tokens(&tls).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    mount(&tls, "PUT", UPDATES, json_answer(200, &json!({})), 1).await;
    let after = [Duration::from_secs(59), MINUTE, 2 * MINUTE];
    let (_, run) = duties(&tls, &migrating(&tls), &after).await;
    assert_eq!(reported(&tls).await, ["EnableAuthMigrationByDefault"]);
    let update = requests(&tls, "PUT", UPDATES).await;
    assert_eq!(bearer(&update[0]), "Bearer token-1");
    assert_eq!(run.lines.count("Failed"), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn a_report_the_server_refuses_is_sent_again() {
    // Runner.cs:1089-1094 writes the error and enqueues it again.
    let tls = TlsMock::start().await;
    both_tokens(&tls).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    let refused = json_answer(400, &json!({ "message": "no\nway" }));
    mount(&tls, "PUT", UPDATES, refused, 1).await;
    mount(&tls, "PUT", UPDATES, json_answer(200, &json!({})), 1).await;
    let after = [MINUTE, MINUTE + REPORT_GAP];
    let (_, run) = duties(&tls, &migrating(&tls), &after).await;
    let trace = "EnableAuthMigrationByDefault";
    assert_eq!(reported(&tls).await, [trace, trace]);
    assert_eq!(
        run.lines.count("Failed to report auth migration telemetry"),
        1
    );
}

#[tokio::test(flavor = "current_thread")]
async fn without_a_change_nothing_is_reported_or_checked() {
    // The tasks start with the first change (Runner.cs:928-943); an idle
    // registration sends nothing more than its session and polls.
    let tls = TlsMock::start().await;
    both_tokens(&tls).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    let mut registration = migrating(&tls);
    registration.credentials.enable_auth_migration_by_default = false;
    let after = [MINUTE, CLAIMS_INTERVAL, NO_V2_DEFERRAL];
    let (allowed, _) = duties(&tls, &registration, &after).await;
    assert!(!allowed);
    assert_eq!(token_urls(&tls).await, ["/token"]);
    assert!(requests(&tls, "PUT", UPDATES).await.is_empty());
}

/// Mounts both token URLs with JWT access tokens of these claims, and a
/// telemetry route.
async fn claim_tokens(tls: &TlsMock, v1: &serde_json::Value, v2: &serde_json::Value) {
    mount(tls, "POST", "/token", token_answer(&jwt(v1)), 100).await;
    mount(tls, "POST", "/token2", token_answer(&jwt(v2)), 100).await;
    mount(tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    mount(tls, "PUT", UPDATES, json_answer(200, &json!({})), 100).await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_claim_the_v2_token_does_not_share_defers_the_migration() {
    // Runner.cs:1025-1043: runner_id differs, so the migration waits an
    // hour, and the change is reported.
    let tls = TlsMock::start().await;
    let v1 = json!({ "owner_id": "1", "runner_id": 7 });
    claim_tokens(&tls, &v1, &json!({ "owner_id": "1", "runner_id": 8 })).await;
    let after = [CLAIMS_INTERVAL, CLAIMS_INTERVAL + REPORT_GAP];
    let (allowed, run) = duties(&tls, &migrating(&tls), &after).await;
    assert!(!allowed);
    let traces = reported(&tls).await;
    let mismatch = "Expected claim runner_id:7 does not match runner_id:8";
    assert_eq!(traces, ["EnableAuthMigrationByDefault", mismatch]);
    assert_eq!(run.lines.count("Failed"), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn matching_claims_keep_the_migration() {
    let tls = TlsMock::start().await;
    let claims = json!({ "owner_id": "1", "runner_id": 7, "is_ephemeral": false });
    claim_tokens(&tls, &claims, &claims).await;
    let (allowed, _) = duties(&tls, &migrating(&tls), &[CLAIMS_INTERVAL]).await;
    assert!(allowed);
    let urls = token_urls(&tls).await;
    assert_eq!(urls[urls.len() - 2..], ["/token", "/token2"]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_claims_check_that_fails_changes_nothing() {
    // Runner.cs:1048-1052 writes the error and goes on.
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("not-a-jwt"), 100).await;
    mount(&tls, "POST", "/token2", token_answer("not-a-jwt"), 100).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    mount(&tls, "PUT", UPDATES, json_answer(200, &json!({})), 100).await;
    let (allowed, run) = duties(&tls, &migrating(&tls), &[CLAIMS_INTERVAL]).await;
    assert!(allowed);
    assert_eq!(
        run.lines
            .count("Failed to fetch and check OAuth token claims"),
        1
    );
}

#[tokio::test(flavor = "current_thread")]
async fn one_token_url_for_both_skips_the_claims_check() {
    // Runner.cs:996: with oauthEndpointUrl both credentials ask one URL.
    let tls = TlsMock::start().await;
    let v1 = json!({ "runner_id": 7 });
    claim_tokens(&tls, &v1, &json!({ "runner_id": 8 })).await;
    let mut registration = migrating(&tls);
    registration.credentials.oauth_endpoint_url = Some(tls.url("/token"));
    let (allowed, _) = duties(&tls, &registration, &[CLAIMS_INTERVAL]).await;
    assert!(allowed);
    assert_eq!(token_urls(&tls).await, ["/token", "/token"]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_migration_allowed_again_after_its_deferral_is_checked() {
    // HostContext.cs:234-237 allows it again 60 min after a failure, so
    // the check at 100 min (Runner.cs:964-982) runs and defers it again.
    let tls = TlsMock::start().await;
    let v1 = json!({ "runner_id": 7 });
    claim_tokens(&tls, &v1, &json!({ "runner_id": 8 })).await;
    let (traces, _) = with_listener_for(&tls, &migrating(&tls), no_files(), async |listener| {
        listener.open().await.unwrap();
        let start = Instant::now();
        listener.migration().defer(start, FAILURE_DEFERRAL, "x");
        listener
            .migration_duties(start + CLAIMS_INTERVAL)
            .await
            .unwrap();
        queued(listener.migration())
    })
    .await;
    let mismatch = "Expected claim runner_id:7 does not match runner_id:8";
    let reenabled = "Auth migration defer timer expired.";
    assert_eq!(traces, ["x", reenabled, mismatch]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_deferred_migration_skips_the_claims_check() {
    // Runner.cs:978-982.
    let tls = TlsMock::start().await;
    let v1 = json!({ "runner_id": 7 });
    claim_tokens(&tls, &v1, &json!({ "runner_id": 8 })).await;
    let ((), _) = with_listener_for(&tls, &migrating(&tls), no_files(), async |listener| {
        listener.open().await.unwrap();
        let start = Instant::now();
        listener.migration().defer(start, NO_V2_DEFERRAL, "x");
        listener
            .migration_duties(start + CLAIMS_INTERVAL)
            .await
            .unwrap();
    })
    .await;
    let urls = token_urls(&tls).await;
    assert_eq!(urls, ["/token2", "/token"]);
}
