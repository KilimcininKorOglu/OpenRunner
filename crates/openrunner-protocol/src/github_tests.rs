use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use openrunner_testkit::{SilentServer, TlsMock, time_to_fail};
use reqwest::StatusCode;
use serde_json::Value;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, ResponseTemplate};

use super::*;

const TOKEN_FIXTURE: &str = include_str!(
    "../../../tests/fixtures/protocol/source/post-repos-actions-runners-registration-token.json"
);
const TENANT_FIXTURE: &str = include_str!(
    "../../../tests/fixtures/protocol/official/post-actions-runner-registration-200.json"
);

const PAT: &str = "pat-value-for-tests";
const REGISTRATION: &str = "registration-value-for-tests";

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

async fn token(tls: &TlsMock, url: &GitHubUrl, kind: TokenKind) -> Result<Secret, RequestError> {
    api(tls)
        .runner_token(&client(tls), url, &Secret::new(PAT.to_owned()), kind)
        .await
}

async fn tenant(tls: &TlsMock, event: RunnerEvent) -> Result<Tenant, RequestError> {
    api(tls)
        .tenant(
            &client(tls),
            &repo_url(),
            &Secret::new(REGISTRATION.to_owned()),
            event,
        )
        .await
}

async fn answer_token_calls(tls: &TlsMock, answer: ResponseTemplate, calls: u64) {
    Mock::given(method("POST"))
        .respond_with(answer)
        .expect(calls)
        .mount(tls.server())
        .await;
}

// GitHubUrl

#[test]
fn a_repository_an_organization_and_an_enterprise_url_are_read() {
    // ConfigurationManager.cs:743-771: one part is an org, two parts are a
    // repository, or an enterprise when the first part is "enterprises".
    let cases = [
        (
            "https://github.com/example-owner/example-repo",
            "repos/example-owner/example-repo",
        ),
        (
            "https://github.com/example-owner/example-repo/",
            "repos/example-owner/example-repo",
        ),
        ("https://github.com/example-org", "orgs/example-org"),
        (
            "https://github.com/enterprises/example-ent",
            "enterprises/example-ent",
        ),
        (
            "https://github.com/Enterprises/example-ent",
            "enterprises/example-ent",
        ),
    ];
    for (text, api_path) in cases {
        let url = GitHubUrl::parse(text).unwrap();
        assert_eq!(url.api_path(), api_path, "{text}");
        assert_eq!(url.as_str(), text);
    }
}

fn assert_not_github(text: &str) {
    assert!(
        matches!(GitHubUrl::parse(text), Err(UrlError::NotGitHub(_))),
        "{text}"
    );
}

#[test]
fn a_plain_http_url_is_refused() {
    assert_not_github("http://github.com/example-owner/example-repo");
}

#[test]
fn another_host_is_refused() {
    assert_not_github("https://github.com.example.com/example-owner/example-repo");
    assert_not_github("https://api.github.com/example-owner/example-repo");
}

#[test]
fn a_port_is_refused() {
    assert_not_github("https://github.com:8443/example-owner/example-repo");
}

#[test]
fn a_user_name_is_refused() {
    assert_not_github("https://someone@github.com/example-owner/example-repo");
}

#[test]
fn a_password_is_refused() {
    assert_not_github("https://:secret@github.com/example-owner/example-repo");
}

#[test]
fn a_query_is_refused() {
    assert_not_github("https://github.com/example-owner/example-repo?x=1");
}

#[test]
fn a_fragment_is_refused() {
    assert_not_github("https://github.com/example-owner/example-repo#x");
}

#[test]
fn a_path_that_names_no_scope_is_refused() {
    let cases = [
        "https://github.com",
        "https://github.com/",
        "https://github.com/a/b/c",
        "https://github.com/example-owner%2Fexample-repo",
        "https://github.com/example-owner/example%20repo",
    ];
    for text in cases {
        assert!(
            matches!(GitHubUrl::parse(text), Err(UrlError::NotScope(_))),
            "{text}"
        );
    }
}

#[test]
fn a_single_dot_name_is_refused() {
    // The URL parser would drop the segment and read an organization.
    for text in [
        "https://github.com/example-owner/.",
        "https://github.com/example-owner/%2E",
    ] {
        assert!(
            matches!(GitHubUrl::parse(text), Err(UrlError::NotScope(_))),
            "{text}"
        );
    }
}

#[test]
fn a_double_dot_name_is_refused() {
    // The URL parser would drop both segments and read an organization.
    for text in [
        "https://github.com/../example-org",
        "https://github.com/example-owner/example-repo/..",
    ] {
        assert!(
            matches!(GitHubUrl::parse(text), Err(UrlError::NotScope(_))),
            "{text}"
        );
    }
}

#[test]
fn whitespace_and_control_characters_are_refused() {
    // The URL parser strips them, but the text is sent unchanged to
    // runner-registration, so the parsed and the sent address would differ.
    let cases = [
        " https://github.com/example-owner/example-repo",
        "https://git\thub.com/example-owner/example-repo",
        "https://github.com/example-\nowner/example-repo",
        "https://github.com/example-owner/example-repo\r",
    ];
    for text in cases {
        assert!(
            matches!(GitHubUrl::parse(text), Err(UrlError::NotUrl(_))),
            "{text:?}"
        );
    }
}

#[test]
fn text_that_is_not_a_url_is_refused() {
    assert!(matches!(
        GitHubUrl::parse("example-owner/example-repo"),
        Err(UrlError::NotUrl(_))
    ));
}

// runner_token

#[tokio::test(flavor = "current_thread")]
async fn the_registration_token_request_matches_the_source() {
    let recorded = fixture(TOKEN_FIXTURE);
    let tls = TlsMock::start().await;
    let basic = format!("Basic {}", STANDARD.encode(format!("github:{PAT}")));
    Mock::given(method("POST"))
        .and(path(
            "/repos/example-owner/example-repo/actions/runners/registration-token",
        ))
        .and(header("authorization", basic.as_str()))
        .and(header(
            "accept",
            recorded["request"]["headers"]["Accept"].as_str().unwrap(),
        ))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "token": "token-from-github",
            "expires_at": recorded["response"]["body"]["expires_at"],
        })))
        .expect(1)
        .mount(tls.server())
        .await;
    let answer = token(&tls, &repo_url(), TokenKind::Registration)
        .await
        .unwrap();
    assert_eq!(answer.expose(), "token-from-github");
}

#[tokio::test(flavor = "current_thread")]
async fn each_scope_and_token_kind_has_its_own_path() {
    // ConfigurationManager.cs:743-771 and the remove flow (:562).
    let cases = [
        (
            "https://github.com/example-org",
            TokenKind::Registration,
            "/orgs/example-org/actions/runners/registration-token",
        ),
        (
            "https://github.com/enterprises/example-ent",
            TokenKind::Registration,
            "/enterprises/example-ent/actions/runners/registration-token",
        ),
        (
            "https://github.com/example-owner/example-repo",
            TokenKind::Remove,
            "/repos/example-owner/example-repo/actions/runners/remove-token",
        ),
    ];
    for (text, kind, expected) in cases {
        let tls = TlsMock::start().await;
        Mock::given(method("POST"))
            .and(path(expected))
            .respond_with(
                ResponseTemplate::new(201).set_body_json(serde_json::json!({"token": "t"})),
            )
            .expect(1)
            .mount(tls.server())
            .await;
        token(&tls, &GitHubUrl::parse(text).unwrap(), kind)
            .await
            .unwrap();
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_server_error_is_tried_three_times() {
    let tls = TlsMock::start().await;
    answer_token_calls(&tls, ResponseTemplate::new(500), 3).await;
    let error = token(&tls, &repo_url(), TokenKind::Registration)
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        RequestError::Http(HttpError::Status {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            ..
        })
    ));
}

#[tokio::test(flavor = "current_thread")]
async fn not_found_is_tried_once() {
    let tls = TlsMock::start().await;
    answer_token_calls(&tls, ResponseTemplate::new(404), 1).await;
    let error = token(&tls, &repo_url(), TokenKind::Registration)
        .await
        .unwrap_err();
    assert!(error.is_not_found());
}

#[tokio::test(flavor = "current_thread")]
async fn a_failure_then_a_success_returns_the_token() {
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(502))
        .up_to_n_times(1)
        .with_priority(1)
        .expect(1)
        .mount(tls.server())
        .await;
    answer_token_calls(
        &tls,
        ResponseTemplate::new(201).set_body_json(serde_json::json!({"token": "second"})),
        1,
    )
    .await;
    let answer = token(&tls, &repo_url(), TokenKind::Registration)
        .await
        .unwrap();
    assert_eq!(answer.expose(), "second");
}

#[tokio::test(flavor = "current_thread")]
async fn an_answer_without_a_token_is_refused() {
    // The source parses the answer inside its retry loop, so a bad answer is
    // also tried three times (ConfigurationManager.cs:790-812).
    for body in [r"{}", r#"{"token":""}"#, r#"{"token":null}"#] {
        let tls = TlsMock::start().await;
        answer_token_calls(&tls, ResponseTemplate::new(201).set_body_string(body), 3).await;
        let error = token(&tls, &repo_url(), TokenKind::Registration)
            .await
            .unwrap_err();
        assert!(
            matches!(error, RequestError::Invalid { .. }),
            "{body}: {error:?}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn an_answer_that_is_not_json_is_refused() {
    let tls = TlsMock::start().await;
    answer_token_calls(
        &tls,
        ResponseTemplate::new(201).set_body_string("<html>"),
        3,
    )
    .await;
    let error = token(&tls, &repo_url(), TokenKind::Registration)
        .await
        .unwrap_err();
    assert!(matches!(error, RequestError::Json { .. }), "{error:?}");
}

// tenant

#[tokio::test(flavor = "current_thread")]
async fn the_runner_registration_exchange_matches_the_recording() {
    let recorded = fixture(TENANT_FIXTURE);
    let request = &recorded["request"];
    let tls = TlsMock::start().await;
    let github_url = request["body"]["url"].as_str().unwrap();
    Mock::given(method("POST"))
        .and(path("/actions/runner-registration"))
        .and(header(
            "authorization",
            format!("RemoteAuth {REGISTRATION}").as_str(),
        ))
        .and(header(
            "content-type",
            request["headers"]["Content-Type"].as_str().unwrap(),
        ))
        .and(body_json(&request["body"]))
        .respond_with(ResponseTemplate::new(200).set_body_json(&recorded["response"]["body"]))
        .expect(1)
        .mount(tls.server())
        .await;
    let answer = api(&tls)
        .tenant(
            &client(&tls),
            &GitHubUrl::parse(github_url).unwrap(),
            &Secret::new(REGISTRATION.to_owned()),
            RunnerEvent::Register,
        )
        .await
        .unwrap();
    assert_eq!(
        answer.url.as_str(),
        recorded["response"]["body"]["url"].as_str().unwrap()
    );
    assert_eq!(
        answer.token.expose(),
        recorded["response"]["body"]["token"].as_str().unwrap()
    );
    // The recorded answer has no use_v2_flow; the C# bool defaults to false.
    assert!(!answer.use_runner_admin_flow);
}

#[tokio::test(flavor = "current_thread")]
async fn use_v2_flow_selects_the_runner_admin_path() {
    let tls = TlsMock::start().await;
    answer_token_calls(
        &tls,
        ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "url": "https://pipelines.example.com/tenant/",
            "token": "t",
            "use_v2_flow": true,
        })),
        1,
    )
    .await;
    assert!(
        tenant(&tls, RunnerEvent::Register)
            .await
            .unwrap()
            .use_runner_admin_flow
    );
}

#[tokio::test(flavor = "current_thread")]
async fn the_remove_event_is_sent_for_removal() {
    // Constants.RunnerEvent.Remove (Constants.cs:250).
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .and(body_json(serde_json::json!({
            "url": repo_url().as_str(),
            "runner_event": "remove",
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "url": "https://pipelines.example.com/tenant/",
            "token": "t",
        })))
        .expect(1)
        .mount(tls.server())
        .await;
    tenant(&tls, RunnerEvent::Remove).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn a_tenant_answer_without_an_https_url_or_a_token_is_refused() {
    let answers = [
        serde_json::json!({"url": "http://pipelines.example.com/tenant/", "token": "t"}),
        serde_json::json!({"url": "pipelines.example.com/tenant/", "token": "t"}),
        serde_json::json!({"token": "t"}),
        serde_json::json!({"url": "https://pipelines.example.com/tenant/"}),
        serde_json::json!({"url": "https://pipelines.example.com/tenant/", "token": ""}),
    ];
    for body in answers {
        let tls = TlsMock::start().await;
        answer_token_calls(&tls, ResponseTemplate::new(200).set_body_json(&body), 3).await;
        let error = tenant(&tls, RunnerEvent::Register).await.unwrap_err();
        assert!(
            matches!(error, RequestError::Invalid { .. }),
            "{body}: {error:?}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_token_a_header_cannot_carry_is_refused_before_any_request() {
    let tls = TlsMock::start().await;
    answer_token_calls(&tls, ResponseTemplate::new(200), 0).await;
    let error = api(&tls)
        .tenant(
            &client(&tls),
            &repo_url(),
            &Secret::new("line\nbreak".to_owned()),
            RunnerEvent::Register,
        )
        .await
        .unwrap_err();
    assert!(matches!(error, RequestError::Invalid { .. }), "{error:?}");
}

// Secrets

#[tokio::test(flavor = "current_thread")]
async fn errors_and_answers_never_show_a_token() {
    // A port with no listener gives a transport error.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let api = Api::with_base(format!("https://127.0.0.1:{port}/"), no_wait);
    let client = crate::http::client(
        &crate::proxy::Proxies::default(),
        &crate::http::Settings::default(),
    )
    .unwrap();
    let pat = Secret::new(PAT.to_owned());
    let error = api
        .runner_token(&client, &repo_url(), &pat, TokenKind::Registration)
        .await
        .unwrap_err();
    assert!(
        matches!(error, RequestError::Http(HttpError::Transport { .. })),
        "{error:?}"
    );
    let registration = Secret::new(REGISTRATION.to_owned());
    let tenant_error = api
        .tenant(&client, &repo_url(), &registration, RunnerEvent::Register)
        .await
        .unwrap_err();
    let tenant = Tenant {
        url: Url::parse("https://pipelines.example.com/").unwrap(),
        token: registration.clone(),
        use_runner_admin_flow: false,
    };
    let shown = format!("{error} {error:?} {tenant_error} {tenant_error:?} {tenant:?} {pat:?}");
    assert!(!shown.contains(PAT), "{shown}");
    assert!(!shown.contains(REGISTRATION), "{shown}");
}

// Timeout: these calls use a plain HttpClient, whose timeout stays at its
// default of 100 s (ConfigurationManager.cs:781-782, :841-842), even when
// GITHUB_ACTIONS_RUNNER_HTTP_TIMEOUT gives the other connections 1200 s.
// Each call makes three attempts (`retryCount < 3`); the waits between them
// are zero here.

fn client_with_the_longest_timeout() -> Client {
    let settings = crate::http::Settings {
        // 1200 s, the top of the variable's range.
        timeout: Duration::from_mins(20),
        max_retries: 3,
    };
    crate::http::client(&crate::proxy::Proxies::default(), &settings).unwrap()
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_token_call_gives_up_after_the_default_timeout() {
    let silent = SilentServer::start().await;
    let api = Api::with_base(silent.url("/"), no_wait);
    let client = client_with_the_longest_timeout();
    let pat = Secret::new(PAT.to_owned());
    let url = repo_url();
    let call = api.runner_token(&client, &url, &pat, TokenKind::Registration);
    assert_eq!(time_to_fail(call).await, Duration::from_secs(100) * 3);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_registration_exchange_gives_up_after_the_default_timeout() {
    let silent = SilentServer::start().await;
    let api = Api::with_base(silent.url("/"), no_wait);
    let client = client_with_the_longest_timeout();
    let token = Secret::new(REGISTRATION.to_owned());
    let url = repo_url();
    let call = api.tenant(&client, &url, &token, RunnerEvent::Register);
    assert_eq!(time_to_fail(call).await, Duration::from_secs(100) * 3);
}
