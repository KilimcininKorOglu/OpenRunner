use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use openrunner_testkit::TlsMock;
use serde_json::{Value, json};
use tempfile::tempdir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, Request, Respond, ResponseTemplate};

use super::*;

const RESOLVED_FIXTURE: &str = include_str!(
    "../../../tests/fixtures/protocol/official/post-actions-build-jobs-runnerresolve-actions-200.json"
);

fn no_pause(_: Duration) -> Duration {
    Duration::ZERO
}

fn secret(value: &str) -> Secret {
    Secret::new(value.to_owned())
}

struct SequenceResponder {
    hits: AtomicUsize,
    responses: Vec<ResponseTemplate>,
}

impl SequenceResponder {
    fn new(responses: Vec<ResponseTemplate>) -> Self {
        Self {
            hits: AtomicUsize::new(0),
            responses,
        }
    }
}

impl Respond for SequenceResponder {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        let idx = self.hits.fetch_add(1, Ordering::SeqCst);
        self.responses
            .get(idx)
            .or_else(|| self.responses.last())
            .cloned()
            .unwrap_or_else(|| ResponseTemplate::new(500))
    }
}

#[test]
fn non_https_launch_url_is_refused() {
    let url = "http://launch.example.com/";
    let err = LaunchService::new(url, secret("tok"), vss::CONNECTION, no_pause);
    assert!(matches!(err, Err(LaunchError::NotHttps(_))));
}

#[tokio::test(flavor = "current_thread")]
async fn resolve_actions_reads_recorded_response_and_sends_dependencies() {
    let tls = TlsMock::start().await;
    let fixture: Value = match serde_json::from_str(RESOLVED_FIXTURE) {
        Ok(value) => value,
        Err(err) => panic!("invalid fixture JSON: {err}"),
    };
    let response_body = fixture["response"]["body"].clone();
    Mock::given(method("POST"))
        .and(path(
            "/actions/build/acfe4fcc-d7bc-413f-80b7-5880032f2b3e/jobs/6af768fd-4f3e-4224-8824-7fa128870921/runnerresolve/actions",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(response_body))
        .mount(tls.server())
        .await;

    let Ok(service) =
        LaunchService::new(&tls.url("/"), secret("jwt-tok"), vss::CONNECTION, no_pause)
    else {
        panic!("valid launch URL must succeed");
    };
    let refs = [ActionReference {
        name_with_owner: "actions/checkout".to_owned(),
        git_ref: "3d3c42e5aac5ba805825da76410c181273ba90b1".to_owned(),
        path: Some("sub".to_owned()),
    }];
    let deps = vec!["actions/checkout@v4".to_owned()];
    let resolved = service
        .resolve_actions(
            &tls.trusting_client(),
            "acfe4fcc-d7bc-413f-80b7-5880032f2b3e",
            "6af768fd-4f3e-4224-8824-7fa128870921",
            &refs,
            Some(&deps),
        )
        .await;
    let Ok(map) = resolved else {
        panic!("expected resolved map, got: {resolved:?}");
    };
    let Some(entry) = map.get("actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1") else {
        panic!("missing checkout entry");
    };
    assert_eq!(entry.name_with_owner, "example-c99eab948b33");
    assert_eq!(entry.resolved_sha, "example-7256687e6543");

    let Some(requests) = tls.server().received_requests().await else {
        panic!("received_requests failed");
    };
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].headers["Authorization"], "Bearer jwt-tok");
    let Ok(sent) = requests[0].body_json::<Value>() else {
        panic!("sent JSON invalid");
    };
    assert_eq!(
        sent,
        json!({
            "actions": [{
                "action": "actions/checkout",
                "version": "3d3c42e5aac5ba805825da76410c181273ba90b1",
                "path": "sub",
            }],
            "actions_dependencies": ["actions/checkout@v4"],
        })
    );
}

#[tokio::test(flavor = "current_thread")]
async fn resolve_actions_stops_on_422_and_on_a_429_that_outlasts_the_connection() {
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .and(path("/actions/build/p1/jobs/j1/runnerresolve/actions"))
        .respond_with(ResponseTemplate::new(422).set_body_json(json!({
            "errors": {
                "a/b@v1": { "message": "Unable to resolve action" },
                "c/d@v2": { "message": "Repository not found" }
            }
        })))
        .mount(tls.server())
        .await;

    Mock::given(method("POST"))
        .and(path("/actions/build/p2/jobs/j2/runnerresolve/actions"))
        .respond_with(ResponseTemplate::new(429))
        .mount(tls.server())
        .await;

    let Ok(service) = LaunchService::new(&tls.url("/"), secret("tok"), vss::CONNECTION, no_pause)
    else {
        panic!("service init");
    };
    let refs = [ActionReference {
        name_with_owner: "a/b".to_owned(),
        git_ref: "v1".to_owned(),
        path: None,
    }];
    let client = tls.trusting_client();

    let err422 = service
        .resolve_actions(&client, "p1", "j1", &refs, None)
        .await;
    let Err(LaunchError::Unresolvable(msg)) = err422 else {
        panic!("expected Unresolvable, got {err422:?}");
    };
    assert!(msg.contains("Unable to resolve action"), "{msg}");
    assert!(msg.contains("Repository not found"), "{msg}");

    let err429 = service
        .resolve_actions(&client, "p2", "j2", &refs, None)
        .await;
    let Err(LaunchError::RateLimited(msg)) = err429 else {
        panic!("expected RateLimited, got {err429:?}");
    };
    assert!(msg.contains("internal rate limit"), "{msg}");

    // One request for the 422; the connection sends the other one four times.
    let Some(requests) = tls.server().received_requests().await else {
        panic!("received_requests");
    };
    assert_eq!(requests.len(), 5);
}

#[tokio::test(flavor = "current_thread")]
async fn each_resolve_attempt_asks_a_busy_service_four_times() {
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .expect(12)
        .mount(tls.server())
        .await;
    let Ok(service) = LaunchService::new(&tls.url("/"), secret("tok"), vss::CONNECTION, no_pause)
    else {
        panic!("service init");
    };
    let result = service
        .resolve_actions(&tls.trusting_client(), "p1", "j1", &[], None)
        .await;
    assert!(result.is_err(), "{result:?}");
    // Each of the three attempts starts with a request that repeats nothing.
    assert_eq!(tls.retry_marks().await, "-111-111-111");
}

#[tokio::test(flavor = "current_thread")]
async fn resolve_actions_retries_500_then_succeeds() {
    let tls = TlsMock::start().await;
    let responder = SequenceResponder::new(vec![
        ResponseTemplate::new(500),
        ResponseTemplate::new(200).set_body_json(json!({
            "actions": {
                "a/b@v1": {
                    "name": "a/b",
                    "resolved_name": "a/b",
                    "version": "v1",
                    "resolved_sha": "deadbeef",
                    "tar_url": "https://codeload.example/tar"
                }
            }
        })),
    ]);
    Mock::given(method("POST"))
        .and(path("/actions/build/p1/jobs/j1/runnerresolve/actions"))
        .respond_with(responder)
        .mount(tls.server())
        .await;

    let Ok(service) = LaunchService::new(&tls.url("/"), secret("tok"), vss::CONNECTION, no_pause)
    else {
        panic!("service init");
    };
    let refs = [ActionReference {
        name_with_owner: "a/b".to_owned(),
        git_ref: "v1".to_owned(),
        path: None,
    }];
    let result = service
        .resolve_actions(&tls.trusting_client(), "p1", "j1", &refs, None)
        .await;
    assert!(result.is_ok(), "expected retry success: {result:?}");

    let Some(requests) = tls.server().received_requests().await else {
        panic!("received_requests");
    };
    assert_eq!(requests.len(), 2);
}

#[tokio::test(flavor = "current_thread")]
async fn resolve_actions_refuses_non_https_tar_url_and_missing_fields() {
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .and(path("/actions/build/p1/jobs/j1/runnerresolve/actions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "actions": {
                "a/b@v1": {
                    "name": "a/b",
                    "version": "v1",
                    "resolved_sha": "abc",
                    "tar_url": "http://insecure.example/a.tar.gz"
                }
            }
        })))
        .mount(tls.server())
        .await;

    let Ok(service) = LaunchService::new(&tls.url("/"), secret("tok"), vss::CONNECTION, no_pause)
    else {
        panic!("service init");
    };
    let refs = [ActionReference {
        name_with_owner: "a/b".to_owned(),
        git_ref: "v1".to_owned(),
        path: None,
    }];
    let err = service
        .resolve_actions(&tls.trusting_client(), "p1", "j1", &refs, None)
        .await;
    assert!(matches!(err, Err(LaunchError::DownloadNotHttps(_))));
}

#[tokio::test(flavor = "current_thread")]
async fn download_tarball_streams_and_uses_basic_or_bearer_codeload_auth() {
    let tls = TlsMock::start().await;
    Mock::given(method("GET"))
        .and(path("/_codeload/a/b/tar.gz/v1"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"tarball-bytes".to_vec()))
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/other/a/b/tar.gz/v1"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"basic-bytes".to_vec()))
        .mount(tls.server())
        .await;

    let Ok(dir) = tempdir() else {
        panic!("tempdir");
    };
    let token = secret("ghs_test_secret");
    let client = tls.trusting_client();

    let dest1 = dir.path().join("bearer.tar.gz");
    let res1 = download_tarball(
        &client,
        &tls.url("/_codeload/a/b/tar.gz/v1"),
        DownloadAuth {
            token: Some(&token),
            use_bearer_for_codeload: true,
        },
        &dest1,
        1024,
        no_pause,
    )
    .await;
    assert_eq!(res1.ok(), Some(13));
    assert_eq!(
        std::fs::read(&dest1).ok().as_deref(),
        Some(&b"tarball-bytes"[..])
    );

    let dest2 = dir.path().join("basic.tar.gz");
    let res2 = download_tarball(
        &client,
        &tls.url("/other/a/b/tar.gz/v1"),
        DownloadAuth {
            token: Some(&token),
            use_bearer_for_codeload: true,
        },
        &dest2,
        1024,
        no_pause,
    )
    .await;
    assert_eq!(res2.ok(), Some(11));

    let Some(requests) = tls.server().received_requests().await else {
        panic!("received_requests");
    };
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0].headers["Authorization"],
        "Bearer ghs_test_secret"
    );
    let expected_basic = "Basic Z2hzX3Rlc3Rfc2VjcmV0".to_owned();
    let encoded = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        "x-access-token:ghs_test_secret",
    );
    assert_ne!(expected_basic, encoded);
    assert_eq!(
        requests[1].headers["Authorization"],
        format!("Basic {encoded}")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn download_tarball_strips_auth_on_cross_origin_redirect_and_blocks_http_redirect() {
    let origin = TlsMock::start().await;
    let target = TlsMock::start().await;

    Mock::given(method("GET"))
        .and(path("/redirect-cross"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("Location", target.url("/final.tar.gz")),
        )
        .mount(origin.server())
        .await;

    Mock::given(method("GET"))
        .and(path("/redirect-http"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("Location", "http://evil.example/a.tar.gz"),
        )
        .mount(origin.server())
        .await;

    Mock::given(method("GET"))
        .and(path("/final.tar.gz"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"ok".to_vec()))
        .mount(target.server())
        .await;

    let Ok(dir) = tempdir() else {
        panic!("tempdir");
    };
    let client = reqwest::Client::builder()
        .tls_certs_only([origin.root(), target.root()])
        .redirect(reqwest::redirect::Policy::none())
        .build();
    let Ok(client) = client else {
        panic!("client build");
    };
    let token = secret("secret-tok");

    let dest = dir.path().join("cross.tar.gz");
    let res = download_tarball(
        &client,
        &origin.url("/redirect-cross"),
        DownloadAuth {
            token: Some(&token),
            use_bearer_for_codeload: false,
        },
        &dest,
        1024,
        no_pause,
    )
    .await;
    assert_eq!(res.ok(), Some(2));

    let Some(origin_reqs) = origin.server().received_requests().await else {
        panic!("origin requests");
    };
    assert!(origin_reqs[0].headers.contains_key("Authorization"));

    let Some(target_reqs) = target.server().received_requests().await else {
        panic!("target requests");
    };
    assert_eq!(target_reqs.len(), 1);
    assert!(
        !target_reqs[0].headers.contains_key("Authorization"),
        "Authorization must be stripped on cross-port/host redirect"
    );

    let err_http = download_tarball(
        &client,
        &origin.url("/redirect-http"),
        DownloadAuth {
            token: Some(&token),
            use_bearer_for_codeload: false,
        },
        &dir.path().join("http.tar.gz"),
        1024,
        no_pause,
    )
    .await;
    assert!(matches!(err_http, Err(LaunchError::DownloadNotHttps(_))));
}

#[tokio::test(flavor = "current_thread")]
async fn download_tarball_does_not_retry_404_403_or_oversized_and_retries_429() {
    let tls = TlsMock::start().await;
    Mock::given(method("GET"))
        .and(path("/missing"))
        .respond_with(ResponseTemplate::new(404))
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/forbidden"))
        .respond_with(ResponseTemplate::new(403))
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/too-big"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; 20]))
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/throttled"))
        .respond_with(SequenceResponder::new(vec![
            ResponseTemplate::new(429).insert_header("Retry-After", "1"),
            ResponseTemplate::new(200).set_body_bytes(b"done".to_vec()),
        ]))
        .mount(tls.server())
        .await;

    let Ok(dir) = tempdir() else {
        panic!("tempdir");
    };
    let Ok(client) = tls.trusting(crate::http::client_builder()).build() else {
        panic!("client build");
    };
    let auth = DownloadAuth {
        token: None,
        use_bearer_for_codeload: false,
    };

    let err404 = download_tarball(
        &client,
        &tls.url("/missing"),
        auth,
        &dir.path().join("404.tar.gz"),
        1024,
        no_pause,
    )
    .await;
    assert!(matches!(err404, Err(LaunchError::NotFound { .. })));

    let err403 = download_tarball(
        &client,
        &tls.url("/forbidden"),
        auth,
        &dir.path().join("403.tar.gz"),
        1024,
        no_pause,
    )
    .await;
    assert!(matches!(err403, Err(LaunchError::AccessDenied { .. })));

    let big_path = dir.path().join("big.tar.gz");
    let err_big =
        download_tarball(&client, &tls.url("/too-big"), auth, &big_path, 10, no_pause).await;
    assert!(matches!(
        err_big,
        Err(LaunchError::TooLarge { limit: 10, .. })
    ));
    assert!(!big_path.exists(), "partial oversized file must be removed");

    let ok429 = download_tarball(
        &client,
        &tls.url("/throttled"),
        auth,
        &dir.path().join("429.tar.gz"),
        1024,
        no_pause,
    )
    .await;
    assert_eq!(ok429.ok(), Some(4));

    let Some(requests) = tls.server().received_requests().await else {
        panic!("received_requests");
    };
    assert_eq!(requests.len(), 5);
}

#[tokio::test(flavor = "current_thread")]
async fn a_repeated_download_says_so_on_every_hop() {
    let tls = TlsMock::start().await;
    Mock::given(method("GET"))
        .and(path("/start"))
        .respond_with(SequenceResponder::new(vec![
            ResponseTemplate::new(429).insert_header("Retry-After", "1"),
            ResponseTemplate::new(302).insert_header("Location", "/final"),
        ]))
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/final"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"done".to_vec()))
        .mount(tls.server())
        .await;
    let dir = tempdir().unwrap();
    let written = download_tarball(
        &tls.trusting(crate::http::client_builder()).build().unwrap(),
        &tls.url("/start"),
        DownloadAuth {
            token: None,
            use_bearer_for_codeload: false,
        },
        &dir.path().join("a.tar.gz"),
        1024,
        no_pause,
    )
    .await;
    assert_eq!(written.ok(), Some(4));
    assert_eq!(tls.retry_marks().await, "-11");
}

#[tokio::test(flavor = "current_thread")]
async fn download_tarball_blocks_http_url_too_many_redirects_and_bad_ids() {
    let tls = TlsMock::start().await;
    Mock::given(method("GET"))
        .and(path("/loop"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", "/loop"))
        .mount(tls.server())
        .await;

    let Ok(dir) = tempdir() else {
        panic!("tempdir");
    };
    let Ok(client) = tls.trusting(crate::http::client_builder()).build() else {
        panic!("client build");
    };
    let auth = DownloadAuth {
        token: None,
        use_bearer_for_codeload: false,
    };
    let err_http = download_tarball(
        &client,
        "http://example.com/a.tar.gz",
        auth,
        &dir.path().join("x.tar.gz"),
        1024,
        no_pause,
    )
    .await;
    assert!(matches!(err_http, Err(LaunchError::DownloadNotHttps(_))));

    let err_loop = download_tarball(
        &client,
        &tls.url("/loop"),
        auth,
        &dir.path().join("loop.tar.gz"),
        1024,
        no_pause,
    )
    .await;
    assert!(matches!(
        err_loop,
        Err(LaunchError::TooManyRedirects { .. })
    ));

    let planted = secret("planted-launch-secret");
    let Ok(service) = LaunchService::new(&tls.url("/"), planted, vss::CONNECTION, no_pause) else {
        panic!("service init");
    };
    assert!(!format!("{service:?}").contains("planted-launch-secret"));
    let bad_plan = service
        .resolve_actions(&client, "../escape", "j1", &[], None)
        .await;
    assert!(matches!(bad_plan, Err(LaunchError::Invalid { .. })));
}
