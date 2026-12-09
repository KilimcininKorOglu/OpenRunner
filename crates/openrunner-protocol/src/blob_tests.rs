use std::cell::RefCell;
use std::time::UNIX_EPOCH;

use openrunner_testkit::{SilentServer, TlsMock, time_to_fail};
use reqwest::Url;
use serde_json::Value;
use wiremock::matchers::method;
use wiremock::{Mock, ResponseTemplate};

use super::*;
use crate::proxy::Proxies;

const PUT_BLOB: &str = include_str!("../../../tests/fixtures/protocol/official/put-root-201.json");

/// A value planted in the signed query; no error or `Debug` text may hold it.
const PLANTED: &str = "planted-credential";

/// A log block as the runner writes it: a BOM and one line.
const CONTENT: &[u8] = b"\xef\xbb\xbf2000-02-29T12:34:56.7890000Z line\n";

const LOG: Block<'static> = Block {
    content: CONTENT,
    content_type: Some(ContentType::TextPlain),
};

const BARE: Block<'static> = Block {
    content: CONTENT,
    content_type: None,
};

fn no_pause(_: Duration) -> Duration {
    Duration::ZERO
}

thread_local! {
    static WAITS: RefCell<Vec<Duration>> = const { RefCell::new(Vec::new()) };
}

/// Keeps each wait it is given and sleeps none.
fn recording_pause(wait: Duration) -> Duration {
    WAITS.with(|waits| waits.borrow_mut().push(wait));
    Duration::ZERO
}

fn recorded() -> Value {
    serde_json::from_str(PUT_BLOB).unwrap()
}

/// The path and query of the recorded upload URL.
fn recorded_target() -> (String, String) {
    let url = Url::parse(recorded()["request"]["url"].as_str().unwrap()).unwrap();
    (url.path().to_owned(), url.query().unwrap().to_owned())
}

fn upload_to(url: &str, storage: Option<&str>) -> LogUpload {
    LogUpload {
        url: SignedUrl::parse(url).unwrap(),
        soft_size_limit: None,
        blob_storage_type: storage.map(str::to_owned),
    }
}

fn planted_at(tls: &TlsMock, storage: Option<&str>) -> LogUpload {
    upload_to(
        &tls.url(&format!("/container/blob?sp=cw&sig={PLANTED}")),
        storage,
    )
}

async fn upload(
    tls: &TlsMock,
    target: &LogUpload,
    use_sdk: bool,
    block: Block<'_>,
) -> Result<(), ResultsError> {
    let client = tls.trusting_client();
    upload_block(&client, target, use_sdk, block, vss::CONNECTION, no_pause).await
}

async fn answered(template: ResponseTemplate) -> TlsMock {
    let tls = TlsMock::start().await;
    Mock::given(method("PUT"))
        .respond_with(template)
        .mount(tls.server())
        .await;
    tls
}

async fn received(tls: &TlsMock) -> Vec<wiremock::Request> {
    tls.server().received_requests().await.unwrap()
}

fn header<'a>(request: &'a wiremock::Request, name: &str) -> Option<&'a str> {
    request
        .headers
        .get(name)
        .map(|value| value.to_str().unwrap())
}

/// The lower-case `D` form of a version 4 GUID (`Guid.NewGuid`).
fn is_guid_v4(text: &str) -> bool {
    let parts: Vec<&str> = text.split('-').collect();
    let lengths: Vec<usize> = parts.iter().map(|part| part.len()).collect();
    lengths == [8, 4, 4, 4, 12]
        && text
            .chars()
            .all(|c| c == '-' || c.is_ascii_digit() || ('a'..='f').contains(&c))
        && parts[2].starts_with('4')
        && parts[3].starts_with(['8', '9', 'a', 'b'])
}

fn assert_hides_planted(error: &ResultsError) {
    let text = format!("{error} {error:?}");
    assert!(!text.contains(PLANTED), "{text}");
    assert!(text.contains("/container/blob"), "{text}");
}

// The SDK upload (`m_useSdk` and an Azure blob).

#[tokio::test(flavor = "current_thread")]
async fn the_sdk_upload_sends_what_the_runner_sends() {
    let recorded = recorded();
    let (path, query) = recorded_target();
    let tls = answered(ResponseTemplate::new(201)).await;
    let target = upload_to(&tls.url(&format!("{path}?{query}")), Some(AZURE));
    upload(&tls, &target, true, LOG).await.unwrap();
    let requests = received(&tls).await;
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method.as_str(), "PUT");
    assert_eq!(request.url.path(), path);
    assert_eq!(request.url.query(), Some(query.as_str()));
    assert_eq!(request.body, CONTENT);
    for (name, value) in recorded["request"]["headers"].as_object().unwrap() {
        match name.as_str() {
            // The SDK names itself; OpenRunner sends its own agent.
            "User-Agent" => {}
            // A new GUID for each upload.
            "x-ms-client-request-id" => assert!(is_guid_v4(header(request, name).unwrap())),
            _ => assert_eq!(header(request, name), value.as_str(), "{name}"),
        }
    }
    assert_eq!(header(request, "authorization"), None);
}

#[tokio::test(flavor = "current_thread")]
async fn a_block_without_a_content_type_names_none() {
    let tls = answered(ResponseTemplate::new(201)).await;
    upload(&tls, &planted_at(&tls, Some(AZURE)), true, BARE)
        .await
        .unwrap();
    upload(&tls, &planted_at(&tls, Some(AZURE)), false, BARE)
        .await
        .unwrap();
    let requests = received(&tls).await;
    assert_eq!(header(&requests[0], "x-ms-blob-content-type"), None);
    assert_eq!(
        header(&requests[0], "content-type"),
        Some("application/octet-stream")
    );
    assert_eq!(header(&requests[1], "content-type"), None);
}

#[tokio::test(flavor = "current_thread")]
async fn the_sdk_retries_keep_the_request_id_and_the_body() {
    // HttpClientTransport.Request.cs:34-36: the id is made once per request,
    // and the retry policy sends the same message again.
    let tls = TlsMock::start().await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(2)
        .mount(tls.server())
        .await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(201))
        .mount(tls.server())
        .await;
    let target = planted_at(&tls, Some(AZURE));
    upload(&tls, &target, true, LOG).await.unwrap();
    upload(&tls, &target, true, LOG).await.unwrap();
    let requests = received(&tls).await;
    assert_eq!(requests.len(), 4);
    let ids: Vec<&str> = requests
        .iter()
        .map(|request| header(request, "x-ms-client-request-id").unwrap())
        .collect();
    assert_eq!(ids[0], ids[1]);
    assert_eq!(ids[1], ids[2]);
    assert_ne!(ids[2], ids[3]);
    assert!(requests.iter().all(|request| request.body == CONTENT));
}

#[test]
fn each_request_id_is_a_new_version_4_guid() {
    let ids: Vec<String> = (0..64).map(|_| request_id()).collect();
    for id in &ids {
        assert!(is_guid_v4(id), "{id}");
    }
    let mut distinct = ids.clone();
    distinct.sort();
    distinct.dedup();
    assert_eq!(distinct.len(), ids.len());
}

/// The result of an SDK upload answered with `template` every time, and the
/// number of requests sent.
async fn sdk_attempts(template: ResponseTemplate) -> (Result<(), ResultsError>, usize) {
    let tls = answered(template).await;
    let result = upload(&tls, &planted_at(&tls, Some(AZURE)), true, LOG).await;
    (result, received(&tls).await.len())
}

fn failed_with(result: &Result<(), ResultsError>, expected: u16) -> bool {
    matches!(result, Err(ResultsError::Status { status, .. }) if *status == expected)
}

#[tokio::test(flavor = "current_thread")]
async fn the_sdk_retries_the_statuses_its_classifier_retries() {
    // ResponseClassifier.cs:20-34; the first attempt and MaxRetries 3.
    for status in [408, 429, 500, 502, 503, 504] {
        let (result, sent) = sdk_attempts(ResponseTemplate::new(status)).await;
        assert!(failed_with(&result, status), "{status}");
        assert_eq!(sent, 4, "{status}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_sdk_takes_only_201_and_does_not_retry_other_statuses() {
    // BlockBlobRestClient.cs:210-215. 409 is what a retry after a lost 201
    // meets under If-None-Match: *.
    for status in [200, 202, 204, 400, 401, 403, 404, 409, 412, 501] {
        let (result, sent) = sdk_attempts(ResponseTemplate::new(status)).await;
        assert!(failed_with(&result, status), "{status}");
        assert_eq!(sent, 1, "{status}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_sdk_retries_the_storage_error_codes_it_names() {
    // StorageResponseClassifier.cs:33-56.
    for name in ["x-ms-error-code", "x-ms-copy-source-error-code"] {
        for code in ["InternalError", "OperationTimedOut", "ServerBusy"] {
            let template = ResponseTemplate::new(400).insert_header(name, code);
            let (result, sent) = sdk_attempts(template).await;
            assert!(failed_with(&result, 400), "{name} {code}");
            assert_eq!(sent, 4, "{name} {code}");
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn other_error_codes_are_not_retried() {
    // The codes are compared as written; any other code is final.
    for (status, code) in [
        (400, "serverbusy"),
        (403, "AuthorizationFailure"),
        (409, "BlobAlreadyExists"),
    ] {
        let template = ResponseTemplate::new(status).insert_header("x-ms-error-code", code);
        let (result, sent) = sdk_attempts(template).await;
        assert!(failed_with(&result, status), "{code}");
        assert_eq!(sent, 1, "{code}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_repeated_error_code_is_not_retried() {
    // TryGetValue joins repeated values with a comma
    // (HttpClientTransport.Request.cs:404-439), so "ServerBusy,ServerBusy"
    // matches no retried code.
    for name in ["x-ms-error-code", "x-ms-copy-source-error-code"] {
        let template = ResponseTemplate::new(400)
            .append_header(name, "ServerBusy")
            .append_header(name, "ServerBusy");
        let (result, sent) = sdk_attempts(template).await;
        assert!(failed_with(&result, 400), "{name}");
        assert_eq!(sent, 1, "{name}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_created_answer_with_an_error_code_is_not_retried() {
    // RetryPolicy.cs:117: only an error answer is classified.
    let template = ResponseTemplate::new(201).insert_header("x-ms-error-code", "ServerBusy");
    let (result, sent) = sdk_attempts(template).await;
    assert!(result.is_ok());
    assert_eq!(sent, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn the_sdk_waits_grow_from_eight_tenths_of_a_second_with_jitter() {
    // ExponentialDelayStrategy.cs:18-19 and DelayStrategy.cs:86-96: retry n
    // waits 0.8 s * 2^(n-1), 80 to 120 percent of it.
    WAITS.with(|waits| waits.borrow_mut().clear());
    let tls = answered(ResponseTemplate::new(503)).await;
    let target = planted_at(&tls, Some(AZURE));
    let client = tls.trusting_client();
    let result = upload_block(
        &client,
        &target,
        true,
        LOG,
        vss::CONNECTION,
        recording_pause,
    )
    .await;
    assert!(result.is_err());
    let waits = WAITS.with(|waits| waits.borrow().clone());
    let bounds = [(640, 960), (1_280, 1_920), (2_560, 3_840)];
    assert_eq!(waits.len(), bounds.len());
    for (wait, (low, high)) in waits.iter().zip(bounds) {
        let range = Duration::from_millis(low)..Duration::from_millis(high);
        assert!(range.contains(wait), "{wait:?}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_sdk_waits_as_long_as_the_server_asks() {
    WAITS.with(|waits| waits.borrow_mut().clear());
    let template = ResponseTemplate::new(503).insert_header("retry-after-ms", "5000");
    let tls = answered(template).await;
    let target = planted_at(&tls, Some(AZURE));
    let client = tls.trusting_client();
    let result = upload_block(
        &client,
        &target,
        true,
        LOG,
        vss::CONNECTION,
        recording_pause,
    )
    .await;
    assert!(result.is_err());
    let waits = WAITS.with(|waits| waits.borrow().clone());
    assert_eq!(waits, [Duration::from_secs(5); 3]);
}

#[test]
fn the_computed_wait_doubles_scales_with_the_jitter_and_stops_at_a_minute() {
    assert_eq!(sdk_delay(1, 1_000, None), Duration::from_millis(800));
    assert_eq!(sdk_delay(2, 1_000, None), Duration::from_millis(1_600));
    assert_eq!(sdk_delay(3, 1_000, None), Duration::from_millis(3_200));
    assert_eq!(sdk_delay(1, 800, None), Duration::from_millis(640));
    assert_eq!(sdk_delay(3, 1_199, None), Duration::from_micros(3_836_800));
    // 0.8 s * 2^7 is 102.4 s; RetryOptions.MaxDelay is one minute.
    assert_eq!(sdk_delay(8, 1_000, None), Duration::from_secs(60));
    assert_eq!(sdk_delay(u32::MAX, 1_199, None), Duration::from_secs(60));
}

#[test]
fn the_server_wait_wins_when_longer_and_has_no_upper_bound() {
    // DelayStrategy.cs:83: Max(retryAfter, cappedDefault).
    let longest = Duration::from_secs(2_147_483_647);
    assert_eq!(
        sdk_delay(1, 1_000, Some(Duration::from_secs(5))),
        Duration::from_secs(5)
    );
    assert_eq!(
        sdk_delay(1, 1_000, Some(Duration::from_millis(100))),
        Duration::from_millis(800)
    );
    assert_eq!(
        sdk_delay(1, 1_000, Some(Duration::ZERO)),
        Duration::from_millis(800)
    );
    assert_eq!(sdk_delay(8, 1_000, Some(longest)), longest);
}

fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (name, value) in pairs {
        map.append(*name, HeaderValue::from_str(value).unwrap());
    }
    map
}

/// Response headers and the wait the SDK reads from them.
type WaitCase<'a> = (&'a [(&'static str, &'a str)], Option<Duration>);

#[test]
fn the_server_wait_is_read_as_the_sdk_reads_it() {
    // ResponseHeaders.cs:81-108 with int.TryParse (NumberStyles.Integer).
    let now = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    let later = httpdate::fmt_http_date(now + Duration::from_secs(90));
    let earlier = httpdate::fmt_http_date(now - Duration::from_secs(90));
    let secs = |seconds| Some(Duration::from_secs(seconds));
    let millis = |millis| Some(Duration::from_millis(millis));
    let cases: [WaitCase; 19] = [
        // A repeated header reads as its values joined with a comma
        // (HttpClientTransport.Request.cs:404-439), which int.TryParse
        // refuses; a present retry-after-ms still hides x-ms-retry-after-ms.
        (
            &[
                ("retry-after-ms", "100"),
                ("retry-after-ms", "100"),
                ("x-ms-retry-after-ms", "900"),
                ("retry-after", "7"),
            ],
            secs(7),
        ),
        (
            &[
                ("x-ms-retry-after-ms", "250"),
                ("x-ms-retry-after-ms", "250"),
            ],
            None,
        ),
        // A repeated retry-after joins to "7,7", which DateTimeOffset.TryParse
        // (ResponseHeaders.cs:101) reads as 7 July of the current year
        // (measured in the SDK image tools/expr-probe/run.sh pins).
        // OpenRunner reads HTTP-dates only, so it waits the computed delay:
        // the SDK waits the same once that date has passed and until it
        // otherwise (plan.md deviation).
        (&[("retry-after", "7"), ("retry-after", "7")], None),
        (&[("retry-after-ms", "1500")], millis(1_500)),
        (&[("x-ms-retry-after-ms", "250")], millis(250)),
        (
            &[("retry-after-ms", "100"), ("x-ms-retry-after-ms", "900")],
            millis(100),
        ),
        // An unreadable retry-after-ms is not replaced by x-ms-retry-after-ms.
        (
            &[
                ("retry-after-ms", "soon"),
                ("x-ms-retry-after-ms", "900"),
                ("retry-after", "7"),
            ],
            secs(7),
        ),
        // A readable negative value ends the search.
        (&[("retry-after-ms", "-5"), ("retry-after", "7")], secs(0)),
        (
            &[("retry-after-ms", "100"), ("retry-after", "7")],
            millis(100),
        ),
        (&[("retry-after", "7")], secs(7)),
        (&[("retry-after", " +7 ")], secs(7)),
        (&[("retry-after", "-3")], secs(0)),
        (&[("retry-after", "2147483647")], secs(2_147_483_647)),
        (&[("retry-after", "2147483648")], None),
        (&[("retry-after", "7.5")], None),
        (&[("retry-after", later.as_str())], secs(90)),
        (&[("retry-after", earlier.as_str())], None),
        (&[("retry-after", "later")], None),
        (&[], None),
    ];
    for (pairs, expected) in cases {
        assert_eq!(server_delay(&headers(pairs), now), expected, "{pairs:?}");
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn each_sdk_attempt_gives_up_after_thirty_seconds() {
    // NetworkTimeout 30 s per attempt, four attempts, no wait between them
    // in this test: 120 s, under the client's own 100 s timeout per request.
    let silent = SilentServer::start().await;
    let client = http::client(&Proxies::default(), &http::Settings::default()).unwrap();
    let target = upload_to(&silent.url("/container/blob?sig=x"), Some(AZURE));
    let call = upload_block(&client, &target, true, LOG, vss::CONNECTION, no_pause);
    assert_eq!(time_to_fail(call).await, Duration::from_secs(120));
}

// The plain upload.

#[tokio::test(flavor = "current_thread")]
async fn the_plain_upload_sends_the_blob_type_and_the_content_type_only() {
    // ResultsHttpClient.cs:260-288: the custom header is the content type,
    // and nothing of the SDK request is sent.
    let tls = answered(ResponseTemplate::new(201)).await;
    upload(&tls, &planted_at(&tls, Some(AZURE)), false, LOG)
        .await
        .unwrap();
    let requests = received(&tls).await;
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method.as_str(), "PUT");
    assert_eq!(request.body, CONTENT);
    assert_eq!(header(request, "x-ms-blob-type"), Some("BlockBlob"));
    assert_eq!(header(request, "content-type"), Some("text/plain"));
    for name in [
        "if-none-match",
        "x-ms-version",
        "x-ms-blob-content-type",
        "x-ms-client-request-id",
        "x-ms-return-client-request-id",
        "authorization",
    ] {
        assert_eq!(header(request, name), None, "{name}");
    }
    assert_ne!(header(request, "accept"), Some("application/xml"));
}

#[tokio::test(flavor = "current_thread")]
async fn the_sdk_is_used_only_when_on_and_the_blob_is_azure() {
    let cases = [
        (true, None),
        (true, Some("BLOB_STORAGE_TYPE_UNSPECIFIED")),
        (true, Some("blob_storage_type_azure")),
        (false, Some(AZURE)),
        (false, None),
    ];
    for (use_sdk, storage) in cases {
        let tls = answered(ResponseTemplate::new(201)).await;
        upload(&tls, &planted_at(&tls, storage), use_sdk, LOG)
            .await
            .unwrap();
        let request = &received(&tls).await[0];
        assert_eq!(
            header(request, "if-none-match"),
            None,
            "{use_sdk} {storage:?}"
        );
        let blob_type = (storage == Some(AZURE)).then_some("BlockBlob");
        assert_eq!(
            header(request, "x-ms-blob-type"),
            blob_type,
            "{use_sdk} {storage:?}"
        );
    }
}

/// The result of a plain upload answered with `template` every time, and the
/// number of requests sent.
async fn plain_attempts(template: ResponseTemplate) -> (Result<(), ResultsError>, usize) {
    let tls = answered(template).await;
    let result = upload(&tls, &planted_at(&tls, Some(AZURE)), false, LOG).await;
    (result, received(&tls).await.len())
}

#[tokio::test(flavor = "current_thread")]
async fn the_plain_upload_takes_any_success_and_retries_as_the_results_client() {
    for status in [200, 201, 202, 204] {
        let (result, sent) = plain_attempts(ResponseTemplate::new(status)).await;
        assert!(result.is_ok(), "{status}");
        assert_eq!(sent, 1, "{status}");
    }
    // The VSS connection policy: 503 is retried, 500 and 408 are not.
    for (status, attempts) in [(503, 4), (500, 1), (408, 1), (409, 1)] {
        let (result, sent) = plain_attempts(ResponseTemplate::new(status)).await;
        assert!(failed_with(&result, status), "{status}");
        assert_eq!(sent, attempts, "{status}");
    }
}

// Hostile answers and the credential in the URL.

#[tokio::test(flavor = "current_thread")]
async fn a_failed_status_is_an_error_without_the_query_or_the_body() {
    let body = format!("<Error><Url>https://blob.example.com/b?sig={PLANTED}</Url></Error>");
    let template = ResponseTemplate::new(403).set_body_string(body);
    let (result, _) = sdk_attempts(template.clone()).await;
    assert_hides_planted(&result.unwrap_err());
    let (result, _) = plain_attempts(template).await;
    assert_hides_planted(&result.unwrap_err());
}

#[tokio::test(flavor = "current_thread")]
async fn a_transport_error_does_not_show_the_signed_query() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let target = upload_to(
        &format!("https://127.0.0.1:{port}/container/blob?sig={PLANTED}"),
        Some(AZURE),
    );
    let client = http::client(&Proxies::default(), &http::Settings::default()).unwrap();
    for use_sdk in [true, false] {
        let result = upload_block(&client, &target, use_sdk, LOG, vss::CONNECTION, no_pause).await;
        let error = result.unwrap_err();
        assert!(matches!(error, ResultsError::Http(_)), "{error:?}");
        assert_hides_planted(&error);
    }
}

#[path = "blob_append_tests.rs"]
mod append_tests;
