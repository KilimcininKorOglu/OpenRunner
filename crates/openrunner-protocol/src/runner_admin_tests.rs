use std::time::Duration;

use openrunner_testkit::{SilentServer, TlsMock, time_to_fail};
use serde_json::{Value, json};
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, ResponseTemplate};

use super::*;
use crate::key::PublicKey;

const GROUPS: &str =
    include_str!("../../../tests/fixtures/protocol/source/get-actions-runner-groups.json");
const BY_NAME: &str =
    include_str!("../../../tests/fixtures/protocol/source/get-actions-runners-by-name.json");
const REGISTER: &str =
    include_str!("../../../tests/fixtures/protocol/source/post-actions-runners-register.json");

const REGISTRATION: &str = "registration-value-for-tests";
const REPO_ACTIONS: &str = "/repos/example-owner/example-repo/actions";

fn fixture(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn no_wait() -> Duration {
    Duration::ZERO
}

fn api(tls: &TlsMock) -> Api {
    Api::with_base(tls.url("/"), no_wait)
}

fn client(tls: &TlsMock) -> Client {
    tls.trusting(crate::http::client_builder()).build().unwrap()
}

fn repo_url() -> GitHubUrl {
    GitHubUrl::parse("https://github.com/example-owner/example-repo").unwrap()
}

fn token() -> Secret {
    Secret::new(REGISTRATION.to_owned())
}

fn remote_auth() -> String {
    format!("RemoteAuth {REGISTRATION}")
}

fn answer(exchange: &Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(&exchange["response"]["body"])
}

async fn requests(tls: &TlsMock) -> Vec<wiremock::Request> {
    tls.server().received_requests().await.unwrap()
}

// Runner groups (RunnerDotcomServer.cs:52-57, RunnerGroup.cs:82-87).

async fn groups_answered(tls: &TlsMock, body: ResponseTemplate) -> Result<Vec<Pool>, RequestError> {
    Mock::given(method("GET"))
        .and(path(format!("{REPO_ACTIONS}/runner-groups")))
        .and(header("Authorization", remote_auth().as_str()))
        .respond_with(body)
        .mount(tls.server())
        .await;
    api(tls)
        .runner_groups(&client(tls), &repo_url(), &token())
        .await
}

#[tokio::test(flavor = "current_thread")]
async fn the_default_group_is_the_internal_pool() {
    let tls = TlsMock::start().await;
    let pools = groups_answered(&tls, answer(&fixture(GROUPS)))
        .await
        .unwrap();
    let expected = Pool {
        id: 1,
        name: "Default".to_owned(),
        is_hosted: false,
        is_internal: true,
    };
    assert_eq!(pools, [expected]);
    assert_eq!(pipelines::choose_pool(&pools, None).unwrap().id, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn every_scope_has_its_own_actions_path() {
    // GetEntityUrl: orgs/{org}/actions and enterprises/{enterprise}/actions.
    for (text, expected) in [
        (
            "https://github.com/example-org",
            "/orgs/example-org/actions/runner-groups",
        ),
        (
            "https://github.com/enterprises/example-enterprise",
            "/enterprises/example-enterprise/actions/runner-groups",
        ),
    ] {
        let tls = TlsMock::start().await;
        Mock::given(path(expected))
            .respond_with(answer(&fixture(GROUPS)))
            .expect(1)
            .mount(tls.server())
            .await;
        let url = GitHubUrl::parse(text).unwrap();
        api(&tls)
            .runner_groups(&client(&tls), &url, &token())
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "current_thread")]
async fn an_answer_without_a_group_list_is_refused_at_once() {
    // ToAgentPoolList runs after RetryRequest, so the official runner fails
    // without a second request.
    let tls = TlsMock::start().await;
    let body = ResponseTemplate::new(200).set_body_json(json!({ "total_count": 0 }));
    let error = groups_answered(&tls, body).await.unwrap_err();
    assert!(matches!(error, RequestError::Invalid { .. }), "{error}");
    assert_eq!(requests(&tls).await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn the_group_call_is_tried_three_times_but_not_after_404() {
    // RetryRequest: three attempts on any error but NotFound, parsing included.
    for (body, calls) in [
        (ResponseTemplate::new(500), 3),
        (ResponseTemplate::new(200).set_body_string("not json"), 3),
        (ResponseTemplate::new(404), 1),
    ] {
        let tls = TlsMock::start().await;
        groups_answered(&tls, body).await.unwrap_err();
        assert_eq!(requests(&tls).await.len(), calls);
    }
}

// Removal (RunnerDotcomServer.cs:106-110, RetryRequest 112-171).

const DELETE: &str =
    include_str!("../../../tests/fixtures/protocol/source/delete-actions-runners.json");

async fn delete_answered(tls: &TlsMock, body: ResponseTemplate) -> Result<(), RequestError> {
    Mock::given(method("DELETE"))
        .and(path(format!("{REPO_ACTIONS}/runners/7")))
        .and(header("Authorization", remote_auth().as_str()))
        .respond_with(body)
        .mount(tls.server())
        .await;
    api(tls)
        .delete_runner(&client(tls), &repo_url(), &token(), 7)
        .await
}

#[tokio::test(flavor = "current_thread")]
async fn delete_runner_sends_the_source_request() {
    let exchange = fixture(DELETE);
    assert_eq!(exchange["request"]["method"], "DELETE");
    assert_eq!(
        exchange["request"]["url"],
        format!("https://api.github.com{REPO_ACTIONS}/runners/1")
    );
    let tls = TlsMock::start().await;
    delete_answered(&tls, ResponseTemplate::new(204))
        .await
        .unwrap();
    assert_eq!(requests(&tls).await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_success_with_a_json_body_also_ends_the_delete() {
    let tls = TlsMock::start().await;
    let body = ResponseTemplate::new(200).set_body_json(json!({ "id": 7 }));
    delete_answered(&tls, body).await.unwrap();
    assert_eq!(requests(&tls).await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn the_delete_is_tried_three_times_but_not_after_404() {
    // RetryRequest: ConvertFromJson of a body that is not JSON throws, and
    // the call is tried again like any error but NotFound.
    for (body, calls) in [
        (ResponseTemplate::new(500), 3),
        (ResponseTemplate::new(200).set_body_string("not json"), 3),
        (ResponseTemplate::new(404), 1),
    ] {
        let tls = TlsMock::start().await;
        delete_answered(&tls, body).await.unwrap_err();
        assert_eq!(requests(&tls).await.len(), calls);
    }
}

// The name search (RunnerDotcomServer.cs:45-50).

#[tokio::test(flavor = "current_thread")]
async fn an_empty_runner_list_means_a_new_runner() {
    let tls = TlsMock::start().await;
    Mock::given(method("GET"))
        .and(path(format!("{REPO_ACTIONS}/runners")))
        .and(header("Authorization", remote_auth().as_str()))
        .respond_with(answer(&fixture(BY_NAME)))
        .expect(1)
        .mount(tls.server())
        .await;
    let found = api(&tls)
        .find_runner(&client(&tls), &repo_url(), &token(), "example-runner")
        .await
        .unwrap();
    assert_eq!(found, None);
    let query = requests(&tls).await[0].url.query().map(str::to_owned);
    assert_eq!(query.as_deref(), Some("name=example-runner"));
}

#[tokio::test(flavor = "current_thread")]
async fn the_name_is_escaped_like_uri_escape_data_string() {
    // [Uri]::EscapeDataString of the same text, run on .NET.
    let tls = TlsMock::start().await;
    Mock::given(method("GET"))
        .respond_with(answer(&fixture(BY_NAME)))
        .mount(tls.server())
        .await;
    api(&tls)
        .find_runner(
            &client(&tls),
            &repo_url(),
            &token(),
            "a b&c=d+e/f~g.h_i-j\u{e9}\u{130}",
        )
        .await
        .unwrap();
    let query = requests(&tls).await[0].url.query().map(str::to_owned);
    assert_eq!(
        query.as_deref(),
        Some("name=a%20b%26c%3Dd%2Be%2Ff~g.h_i-j%C3%A9%C4%B0")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn the_first_runner_found_is_returned() {
    let tls = TlsMock::start().await;
    let mut exchange = fixture(BY_NAME);
    exchange["response"]["body"] = json!({
        "total_count": 2,
        "runners": [{ "id": 4_294_967_297_u64, "name": "example-runner" }, { "id": 8, "name": "x" }]
    });
    Mock::given(method("GET"))
        .respond_with(answer(&exchange))
        .mount(tls.server())
        .await;
    let found = api(&tls)
        .find_runner(&client(&tls), &repo_url(), &token(), "example-runner")
        .await
        .unwrap();
    let expected = ExistingRunner {
        id: 4_294_967_297,
        name: "example-runner".to_owned(),
    };
    assert_eq!(found, Some(expected));
}

#[tokio::test(flavor = "current_thread")]
async fn an_answer_without_a_runner_list_is_refused_at_once() {
    let tls = TlsMock::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "total_count": 0 })))
        .mount(tls.server())
        .await;
    let error = api(&tls)
        .find_runner(&client(&tls), &repo_url(), &token(), "example-runner")
        .await
        .unwrap_err();
    assert!(matches!(error, RequestError::Invalid { .. }), "{error}");
    assert_eq!(requests(&tls).await.len(), 1);
}

// Register and replace (RunnerDotcomServer.cs:69-104, ConfigurationManager.cs:288-299, 346-360).

fn new_agent(ephemeral: bool, disable_update: bool) -> NewAgent {
    NewAgent {
        name: "example-runner".to_owned(),
        labels: pipelines::labels("X64", "openrunner", &["gpu".to_owned()], false).unwrap(),
        public_key: PublicKey {
            modulus: vec![0xc0, 0x01],
            exponent: vec![0x01, 0x00, 0x01],
        },
        version: "3.0.0".to_owned(),
        os_description: "Linux 6.1.0".to_owned(),
        ephemeral,
        disable_update,
    }
}

/// The fixture body with the test's own values in place of the example ones.
fn register_body(agent: &NewAgent) -> Value {
    let mut body = fixture(REGISTER)["request"]["body"].clone();
    body["name"] = json!(agent.name);
    body["version"] = json!(agent.version);
    body["updates_disabled"] = json!(agent.disable_update);
    body["ephemeral"] = json!(agent.ephemeral);
    body["labels"] = serde_json::to_value(&agent.labels).unwrap();
    body["public_key"] =
        json!("<RSAKeyValue><Modulus>wAE=</Modulus><Exponent>AQAB</Exponent></RSAKeyValue>");
    body
}

fn recorded_answer() -> Value {
    fixture(REGISTER)["response"]["body"].clone()
}

async fn register_mock(tls: &TlsMock, body: Value, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path("/actions/runners/register"))
        .and(header("Authorization", remote_auth().as_str()))
        .and(header("Content-Type", "application/json; charset=utf-8"))
        .and(body_json(body))
        .respond_with(response)
        .expect(1)
        .mount(tls.server())
        .await;
}

async fn add(tls: &TlsMock, agent: &NewAgent) -> Result<Registered, AgentError> {
    api(tls)
        .add_runner(&client(tls), &repo_url(), &token(), 1, agent)
        .await
}

#[tokio::test(flavor = "current_thread")]
async fn add_sends_the_source_body_and_keeps_the_broker_url() {
    let tls = TlsMock::start().await;
    let agent = new_agent(false, false);
    let reply = recorded_answer();
    register_mock(
        &tls,
        register_body(&agent),
        ResponseTemplate::new(200).set_body_json(&reply),
    )
    .await;
    let registered = add(&tls, &agent).await.unwrap();
    let authorization = &reply["authorization"];
    assert_eq!(registered.pool_id, 1);
    assert_eq!(json!(registered.agent_id), reply["id"]);
    assert_eq!(registered.name, agent.name);
    assert_eq!(json!(registered.client_id), authorization["client_id"]);
    assert_eq!(
        json!(registered.authorization_url.as_str()),
        authorization["authorization_url"]
    );
    assert_eq!(registered.authorization_url_v2, None);
    assert_eq!(
        json!(registered.server_url_v2.as_ref().map(Url::as_str)),
        authorization["server_url"]
    );
    assert!(registered.use_v2_flow);
    assert!(registered.require_fips_cryptography);
}

#[tokio::test(flavor = "current_thread")]
async fn the_flags_are_sent_and_not_checked_against_the_answer() {
    // The official runner compares the flags with its own agent, so an answer
    // without them is accepted. Each flag is sent on its own: ephemeral and
    // updates_disabled must not trade places.
    for (ephemeral, disable_update) in [(true, false), (false, true)] {
        let tls = TlsMock::start().await;
        let agent = new_agent(ephemeral, disable_update);
        register_mock(
            &tls,
            register_body(&agent),
            ResponseTemplate::new(200).set_body_json(recorded_answer()),
        )
        .await;
        add(&tls, &agent).await.unwrap();
    }
}

#[tokio::test(flavor = "current_thread")]
async fn replace_adds_the_runner_id_and_the_replace_flag() {
    let tls = TlsMock::start().await;
    let agent = new_agent(false, false);
    let mut body = register_body(&agent);
    body["runner_id"] = json!(4_294_967_297_u64);
    body["replace"] = json!(true);
    register_mock(
        &tls,
        body,
        ResponseTemplate::new(200).set_body_json(recorded_answer()),
    )
    .await;
    let existing = ExistingRunner {
        id: 4_294_967_297,
        name: "example-runner".to_owned(),
    };
    api(&tls)
        .replace_runner(&client(&tls), &repo_url(), &token(), 1, &existing, &agent)
        .await
        .unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn a_legacy_token_url_is_used_and_the_new_one_kept() {
    let tls = TlsMock::start().await;
    let agent = new_agent(false, false);
    let mut reply = recorded_answer();
    reply["authorization"]["legacy_authorization_url"] = json!("https://example.com/legacy");
    register_mock(
        &tls,
        register_body(&agent),
        ResponseTemplate::new(200).set_body_json(&reply),
    )
    .await;
    let registered = add(&tls, &agent).await.unwrap();
    assert_eq!(
        registered.authorization_url.as_str(),
        "https://example.com/legacy"
    );
    assert_eq!(
        json!(registered.authorization_url_v2.as_ref().map(Url::as_str)),
        reply["authorization"]["authorization_url"]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn an_empty_legacy_url_is_no_legacy_url() {
    let tls = TlsMock::start().await;
    let agent = new_agent(false, false);
    let mut reply = recorded_answer();
    reply["authorization"]["legacy_authorization_url"] = json!("");
    register_mock(
        &tls,
        register_body(&agent),
        ResponseTemplate::new(200).set_body_json(&reply),
    )
    .await;
    let registered = add(&tls, &agent).await.unwrap();
    assert_eq!(registered.authorization_url_v2, None);
}

#[tokio::test(flavor = "current_thread")]
async fn an_unreadable_answer_sends_the_registration_again() {
    // ConvertFromJson runs inside RetryRequest.
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
        .mount(tls.server())
        .await;
    let error = add(&tls, &new_agent(false, false)).await.unwrap_err();
    assert!(
        matches!(error, AgentError::Request(RequestError::Json { .. })),
        "{error}"
    );
    assert_eq!(requests(&tls).await.len(), 3);
}

// Hostile answers: the runner exists, so the error names it and the
// registration is sent once.

async fn add_answered(reply: Value) -> AgentError {
    let tls = TlsMock::start().await;
    let agent = new_agent(false, false);
    register_mock(
        &tls,
        register_body(&agent),
        ResponseTemplate::new(200).set_body_json(reply),
    )
    .await;
    add(&tls, &agent).await.unwrap_err()
}

async fn assert_unusable(reply: Value, reason: &str) {
    match add_answered(reply).await {
        AgentError::Unusable(unusable) => {
            assert_eq!(unusable.pool_id, 1);
            assert_eq!(json!(unusable.agent_id), recorded_answer()["id"]);
            assert_eq!(unusable.name, "example-runner");
            assert_eq!(unusable.reason, reason);
        }
        other @ AgentError::Request(_) => panic!("{other}"),
    }
}

fn with_authorization(field: &str, value: Value) -> Value {
    let mut reply = recorded_answer();
    reply["authorization"][field] = value;
    reply
}

#[tokio::test(flavor = "current_thread")]
async fn token_and_broker_urls_must_be_https() {
    for value in [
        json!("http://example.com/x"),
        json!("not a url"),
        json!(""),
        json!(null),
    ] {
        assert_unusable(
            with_authorization("authorization_url", value.clone()),
            "the authorization URL is not an https URL",
        )
        .await;
        assert_unusable(
            with_authorization("server_url", value),
            "the server URL is not an https URL",
        )
        .await;
    }
    assert_unusable(
        with_authorization(
            "legacy_authorization_url",
            json!("http://example.com/legacy"),
        ),
        "the legacy authorization URL is not an https URL",
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn the_client_id_must_be_a_guid_that_is_not_empty() {
    assert_unusable(
        with_authorization("client_id", json!("not-a-guid")),
        "the client id is not a GUID",
    )
    .await;
    assert_unusable(
        with_authorization("client_id", json!("00000000-0000-0000-0000-000000000000")),
        "the client id is empty",
    )
    .await;
    assert_unusable(
        with_authorization("client_id", json!(null)),
        "the answer has no client id",
    )
    .await;
    let mut reply = recorded_answer();
    reply.as_object_mut().unwrap().remove("authorization");
    assert_unusable(reply, "the answer has no authorization").await;
}

#[tokio::test(flavor = "current_thread")]
async fn an_answer_without_a_runner_id_is_refused() {
    for id in [json!(null), json!(0)] {
        let mut reply = recorded_answer();
        reply["id"] = id;
        let error = add_answered(reply).await;
        assert!(
            matches!(error, AgentError::Request(RequestError::Invalid { .. })),
            "{error}"
        );
    }
}

// Timeout: RetryRequest builds a plain HttpClient, whose timeout stays at its
// default of 100 s (RunnerDotcomServer.cs:118-119), even when
// GITHUB_ACTIONS_RUNNER_HTTP_TIMEOUT gives the other connections 1200 s.
// Each call makes three attempts (`RetryRequest(..., 3, ...)`,
// RunnerDotcomServer.cs:48-109); the waits between them are zero here.

fn client_with_the_longest_timeout() -> Client {
    let settings = http::Settings {
        // 1200 s, the top of the variable's range.
        timeout: Duration::from_mins(20),
        max_retries: 3,
    };
    http::client(&crate::proxy::Proxies::default(), &settings).unwrap()
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_read_gives_up_after_the_default_timeout() {
    let silent = SilentServer::start().await;
    let api = Api::with_base(silent.url("/"), no_wait);
    let client = client_with_the_longest_timeout();
    let (url, token) = (repo_url(), token());
    let call = api.runner_groups(&client, &url, &token);
    assert_eq!(time_to_fail(call).await, Duration::from_secs(100) * 3);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn adding_a_runner_gives_up_after_the_default_timeout() {
    let silent = SilentServer::start().await;
    let api = Api::with_base(silent.url("/"), no_wait);
    let client = client_with_the_longest_timeout();
    let agent = new_agent(false, false);
    let (url, token) = (repo_url(), token());
    let call = api.add_runner(&client, &url, &token, 1, &agent);
    assert_eq!(time_to_fail(call).await, Duration::from_secs(100) * 3);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn deleting_a_runner_gives_up_after_the_default_timeout() {
    let silent = SilentServer::start().await;
    let api = Api::with_base(silent.url("/"), no_wait);
    let client = client_with_the_longest_timeout();
    let (url, token) = (repo_url(), token());
    let call = api.delete_runner(&client, &url, &token, 1);
    assert_eq!(time_to_fail(call).await, Duration::from_secs(100) * 3);
}
