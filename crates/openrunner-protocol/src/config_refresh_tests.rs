use std::time::Duration;

use openrunner_testkit::TlsMock;
use serde_json::{Value, json};
use wiremock::matchers::method;
use wiremock::{Mock, Request, ResponseTemplate};

use super::*;
use crate::github::{Secret, Tenant};
use crate::http::{HttpError, MAX_BODY_BYTES};

const REFRESH: &str = include_str!(
    "../../../tests/fixtures/protocol/source/post-apis-distributedtask-agents-runnerconfigrefresh-200.json"
);
const UNCHANGED: &str = include_str!(
    "../../../tests/fixtures/protocol/source/post-apis-distributedtask-agents-runnerconfigrefresh-200-unchanged.json"
);
const UPDATES: &str = include_str!(
    "../../../tests/fixtures/protocol/source/put-apis-distributedtask-pools-agents-updates-200.json"
);

const TENANT_TOKEN: &str = "tenant-value-for-tests";
const TENANT_PATH: &str = "/example-tenant";
/// The tenant path of the fixtures, which the mock replaces with its own.
const FIXTURE_TENANT: &str = "/example-3e44d43635ee";

fn fixture(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn no_pause(_: Duration) -> Duration {
    Duration::ZERO
}

fn pipelines(tls: &TlsMock) -> Pipelines {
    let tenant = Tenant {
        url: Url::parse(&tls.url(TENANT_PATH)).unwrap(),
        token: Secret::new(TENANT_TOKEN.to_owned()),
        use_runner_admin_flow: false,
    };
    Pipelines::with_pause(&tenant, crate::vss::CONNECTION, no_pause)
}

fn client(tls: &TlsMock) -> Client {
    tls.trusting(http::client_builder()).build().unwrap()
}

/// The path and query of the fixture request, on the mock's tenant.
fn route(exchange: &Value) -> String {
    let url = Url::parse(exchange["request"]["url"].as_str().unwrap()).unwrap();
    let path = url.path().strip_prefix(FIXTURE_TENANT).unwrap();
    match url.query() {
        Some(query) => format!("{TENANT_PATH}{path}?{query}"),
        None => format!("{TENANT_PATH}{path}"),
    }
}

fn sent_route(request: &Request) -> String {
    match request.url.query() {
        Some(query) => format!("{}?{query}", request.url.path()),
        None => request.url.path().to_owned(),
    }
}

fn header<'a>(request: &'a Request, name: &str) -> &'a str {
    request.headers[name].to_str().unwrap()
}

fn json_answer(body: &Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body.to_string(), "application/json; charset=utf-8")
}

async fn answer_with(tls: &TlsMock, template: ResponseTemplate) {
    Mock::given(method("POST"))
        .respond_with(template)
        .mount(tls.server())
        .await;
}

async fn requests(tls: &TlsMock) -> Vec<Request> {
    tls.server().received_requests().await.unwrap()
}

async fn refresh(tls: &TlsMock, config_type: ConfigType) -> Result<Option<String>, RequestError> {
    let encoded = fixture(REFRESH)["request"]["body"]
        .as_str()
        .unwrap()
        .to_owned();
    pipelines(tls)
        .refresh_config(&client(tls), 1, config_type, &encoded)
        .await
}

#[tokio::test(flavor = "current_thread")]
async fn a_refresh_sends_the_file_as_a_json_string_and_reads_the_new_one() {
    let tls = TlsMock::start().await;
    let exchange = fixture(REFRESH);
    answer_with(&tls, json_answer(&exchange["response"]["body"])).await;
    let new = refresh(&tls, ConfigType::Runner).await.unwrap();
    assert_eq!(
        new.as_deref(),
        exchange["response"]["body"]["value"].as_str()
    );
    let sent = &requests(&tls).await[0];
    let recorded = &exchange["request"];
    assert_eq!(sent.method.as_str(), recorded["method"]);
    assert_eq!(sent_route(sent), route(&exchange));
    assert_eq!(header(sent, "accept"), recorded["headers"]["Accept"]);
    assert_eq!(
        header(sent, "content-type"),
        recorded["headers"]["Content-Type"]
    );
    assert_eq!(
        header(sent, "authorization"),
        format!("Bearer {TENANT_TOKEN}")
    );
    let body: Value = serde_json::from_slice(&sent.body).unwrap();
    assert_eq!(body, recorded["body"]);
}

#[tokio::test(flavor = "current_thread")]
async fn the_value_member_is_matched_without_case() {
    // Json.NET matches member names without case.
    let tls = TlsMock::start().await;
    answer_with(&tls, json_answer(&json!({ "Count": 4, "VALUE": "e30=" }))).await;
    let new = refresh(&tls, ConfigType::Runner).await.unwrap();
    assert_eq!(new.as_deref(), Some("e30="));
}

#[tokio::test(flavor = "current_thread")]
async fn an_empty_or_null_value_and_no_content_mean_no_change() {
    let exchange = fixture(UNCHANGED);
    let answers = [
        json_answer(&exchange["response"]["body"]),
        json_answer(&json!({ "count": 0, "value": null })),
        json_answer(&json!({ "count": 0 })),
        ResponseTemplate::new(200),
    ];
    for answer in answers {
        let tls = TlsMock::start().await;
        answer_with(&tls, answer).await;
        assert_eq!(refresh(&tls, ConfigType::Credentials).await.unwrap(), None);
        let sent = &requests(&tls).await[0];
        assert_eq!(sent_route(sent), route(&exchange));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn an_answer_that_is_not_a_wrapped_string_is_refused() {
    let answers = [
        // A good wrapper under another media type: the SDK reads only
        // application/json (VssHttpClientBase.cs:1106-1117).
        ResponseTemplate::new(200).set_body_raw(r#"{"count":4,"value":"e30="}"#, "text/plain"),
        // A bare string is not the wrapper the SDK reads.
        json_answer(&json!("e30=")),
        json_answer(&json!({ "count": 1, "value": 7 })),
        json_answer(&json!({ "count": 1, "value": ["e30="] })),
        ResponseTemplate::new(200).set_body_raw("{\"value\":", "application/json"),
    ];
    for answer in answers {
        let tls = TlsMock::start().await;
        answer_with(&tls, answer).await;
        let error = refresh(&tls, ConfigType::Runner).await.unwrap_err();
        assert!(
            matches!(
                error,
                RequestError::Invalid { .. } | RequestError::Json { .. }
            ),
            "{error}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn an_answer_over_the_body_limit_is_refused() {
    let tls = TlsMock::start().await;
    let large = json!({ "count": MAX_BODY_BYTES, "value": "A".repeat(MAX_BODY_BYTES) });
    answer_with(&tls, json_answer(&large)).await;
    let error = refresh(&tls, ConfigType::Runner).await.unwrap_err();
    assert!(
        matches!(error, RequestError::Http(HttpError::TooLarge { .. })),
        "{error}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_refused_refresh_is_an_error_with_the_status() {
    let tls = TlsMock::start().await;
    answer_with(&tls, ResponseTemplate::new(400).set_body_string("bad")).await;
    let error = refresh(&tls, ConfigType::Runner).await.unwrap_err();
    assert!(
        matches!(error, RequestError::Http(HttpError::Status { status, .. }) if status == 400),
        "{error}"
    );
    // 400 is not one of the statuses the VSS policy tries again.
    assert_eq!(requests(&tls).await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_refresh_is_tried_again_after_503_with_the_same_body() {
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(tls.server())
        .await;
    answer_with(&tls, json_answer(&json!({ "count": 0, "value": "" }))).await;
    assert_eq!(refresh(&tls, ConfigType::Runner).await.unwrap(), None);
    let sent = requests(&tls).await;
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].body, sent[1].body);
}

async fn update(tls: &TlsMock, trace: &str) -> Result<(), RequestError> {
    pipelines(tls).update_state(&client(tls), 1, 1, trace).await
}

#[tokio::test(flavor = "current_thread")]
async fn an_update_puts_the_state_and_trace_in_the_query_without_a_body() {
    let tls = TlsMock::start().await;
    let exchange = fixture(UPDATES);
    Mock::given(method("PUT"))
        .respond_with(json_answer(&exchange["response"]["body"]))
        .mount(tls.server())
        .await;
    update(&tls, "Runner settings updated successfully.")
        .await
        .unwrap();
    let sent = &requests(&tls).await[0];
    let recorded = &exchange["request"];
    assert_eq!(sent.method.as_str(), recorded["method"]);
    assert_eq!(sent_route(sent), route(&exchange));
    assert_eq!(header(sent, "accept"), recorded["headers"]["Accept"]);
    assert_eq!(
        header(sent, "authorization"),
        format!("Bearer {TENANT_TOKEN}")
    );
    assert_eq!(sent.body, b"");
    assert!(!sent.headers.contains_key("content-type"));
}

#[tokio::test(flavor = "current_thread")]
async fn the_trace_is_escaped_like_uri_escape_data_string() {
    // [Uri]::EscapeDataString of the same text, run on .NET (the value of
    // the runner-admin name test).
    let tls = TlsMock::start().await;
    Mock::given(method("PUT"))
        .respond_with(json_answer(&json!({})))
        .mount(tls.server())
        .await;
    update(&tls, "a b&c=d+e/f~g.h_i-j\u{e9}\u{130}")
        .await
        .unwrap();
    let query = requests(&tls).await[0].url.query().map(str::to_owned);
    assert_eq!(
        query.as_deref(),
        Some("currentState=RefreshConfig&updateTrace=a%20b%26c%3Dd%2Be%2Ff~g.h_i-j%C3%A9%C4%B0")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_refused_update_is_an_error() {
    let tls = TlsMock::start().await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(404))
        .mount(tls.server())
        .await;
    let error = update(&tls, "text").await.unwrap_err();
    assert!(
        matches!(error, RequestError::Http(HttpError::Status { status, .. }) if status == 404),
        "{error}"
    );
}
