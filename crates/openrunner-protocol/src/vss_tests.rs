use std::cell::{Cell, RefCell};

use openrunner_testkit::TlsMock;
use wiremock::matchers::{body_string, method};
use wiremock::{Mock, ResponseTemplate};

use super::*;

// exponential_backoff: 10 s + (2^attempt - 1) * delta, at most 10 minutes.

#[test]
fn the_first_wait_is_ten_seconds_plus_one_step() {
    assert_eq!(exponential_backoff(1, 800), Duration::from_millis(10_800));
}

#[test]
fn each_attempt_doubles_the_steps() {
    assert_eq!(exponential_backoff(2, 1_000), Duration::from_secs(13));
    assert_eq!(exponential_backoff(3, 1_199), Duration::from_millis(18_393));
}

#[test]
fn the_wait_never_passes_ten_minutes() {
    assert_eq!(exponential_backoff(20, 1_199), Duration::from_secs(600));
    assert_eq!(
        exponential_backoff(u32::MAX, 1_199),
        Duration::from_secs(600)
    );
}

// retry_after: the wait the Retry-After header gives.

#[test]
fn seconds_inside_the_range_are_used_as_given() {
    assert_eq!(
        retry_after("120", SystemTime::now()),
        Some(Duration::from_secs(120))
    );
}

#[test]
fn the_range_edges_are_used_as_given() {
    assert_eq!(
        retry_after("10", SystemTime::now()),
        Some(Duration::from_secs(10))
    );
    assert_eq!(
        retry_after("600", SystemTime::now()),
        Some(Duration::from_secs(600))
    );
}

#[test]
fn a_short_wait_becomes_ten_to_forty_seconds() {
    for value in ["0", "9"] {
        let wait = retry_after(value, SystemTime::now()).unwrap();
        assert!(
            (Duration::from_secs(10)..Duration::from_secs(40)).contains(&wait),
            "{wait:?}"
        );
    }
}

#[test]
fn a_long_wait_becomes_ten_minutes_to_ten_and_a_half() {
    let wait = retry_after("3600", SystemTime::now()).unwrap();
    assert!(
        (Duration::from_secs(600)..Duration::from_secs(630)).contains(&wait),
        "{wait:?}"
    );
}

#[test]
fn a_future_date_gives_the_time_until_it() {
    let now = httpdate::parse_http_date("Wed, 21 Oct 2026 07:28:00 GMT").unwrap();
    let wait = retry_after("Wed, 21 Oct 2026 07:30:00 GMT", now);
    assert_eq!(wait, Some(Duration::from_secs(120)));
}

#[test]
fn a_past_or_present_date_and_unreadable_text_are_ignored() {
    let now = httpdate::parse_http_date("Wed, 21 Oct 2026 07:28:00 GMT").unwrap();
    assert_eq!(retry_after("Wed, 21 Oct 2026 07:00:00 GMT", now), None);
    assert_eq!(retry_after("Wed, 21 Oct 2026 07:28:00 GMT", now), None);
    assert_eq!(retry_after("soon", now), None);
    assert_eq!(retry_after("-5", now), None);
}

// send

async fn answering(tls: &TlsMock, statuses: &[u16]) {
    for (index, status) in statuses.iter().enumerate() {
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(*status))
            .up_to_n_times(1)
            .with_priority(u8::try_from(index + 1).unwrap())
            .expect(1)
            .mount(tls.server())
            .await;
    }
}

async fn post(tls: &TlsMock, waits: &RefCell<Vec<Duration>>) -> Result<Response, HttpError> {
    let client = tls.trusting(crate::http::client_builder()).build().unwrap();
    let url = tls.url("/item");
    send_with(
        CONNECTION,
        &url,
        || client.post(&url).body("payload"),
        |wait| {
            waits.borrow_mut().push(wait);
            Duration::ZERO
        },
    )
    .await
}

#[tokio::test(flavor = "current_thread")]
async fn each_retryable_status_is_tried_again() {
    for status in [429, 502, 503, 504] {
        let tls = TlsMock::start().await;
        answering(&tls, &[status, 200]).await;
        let waits = RefCell::new(Vec::new());
        assert_eq!(post(&tls, &waits).await.unwrap().status(), 200, "{status}");
        assert_eq!(waits.borrow().len(), 1, "{status}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn four_attempts_end_with_the_last_answer() {
    let tls = TlsMock::start().await;
    answering(&tls, &[503, 503, 503, 502]).await;
    let waits = RefCell::new(Vec::new());
    assert_eq!(post(&tls, &waits).await.unwrap().status(), 502);
    assert_eq!(tls.retry_marks().await, "-111");
    let waits = waits.borrow();
    assert_eq!(waits.len(), 3);
    // Attempt n waits 10 s + (2^n - 1) * 0.8..1.2 s.
    for (attempt, wait) in (1_u32..).zip(waits.iter()) {
        let steps = 2_u64.pow(attempt) - 1;
        let low = Duration::from_millis(10_000 + steps * 800);
        let high = Duration::from_millis(10_000 + steps * 1_200);
        assert!((low..high).contains(wait), "attempt {attempt}: {wait:?}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_connection_policy_sends_the_request_and_each_retry() {
    // The retry sends the request and then up to the set
    // number of retries; GITHUB_ACTIONS_RUNNER_HTTP_RETRY allows 10.
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .expect(11)
        .mount(tls.server())
        .await;
    let client = tls.trusting(crate::http::client_builder()).build().unwrap();
    let url = tls.url("/item");
    let response = send_with(
        Policy::connection(10),
        &url,
        || client.post(&url),
        |_| Duration::ZERO,
    )
    .await
    .unwrap();
    assert_eq!(response.status(), 503);
}

#[tokio::test(flavor = "current_thread")]
async fn other_statuses_are_not_tried_again() {
    for status in [400, 401, 404, 409, 500] {
        let tls = TlsMock::start().await;
        answering(&tls, &[status]).await;
        let waits = RefCell::new(Vec::new());
        assert_eq!(post(&tls, &waits).await.unwrap().status(), status);
        assert!(waits.borrow().is_empty(), "{status}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_post_body_is_sent_again_on_each_attempt() {
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .and(body_string("payload"))
        .respond_with(ResponseTemplate::new(503))
        .expect(4)
        .mount(tls.server())
        .await;
    let waits = RefCell::new(Vec::new());
    post(&tls, &waits).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn retry_after_seconds_set_the_wait() {
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "42"))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(tls.server())
        .await;
    answering(&tls, &[200]).await;
    let waits = RefCell::new(Vec::new());
    post(&tls, &waits).await.unwrap();
    assert_eq!(*waits.borrow(), [Duration::from_secs(42)]);
}

#[tokio::test(flavor = "current_thread")]
async fn the_host_offline_header_stops_the_retries() {
    // An answer marked host offline is not retried.
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503).insert_header("X-VSS-HostOfflineError", "true"))
        .expect(1)
        .mount(tls.server())
        .await;
    let waits = RefCell::new(Vec::new());
    assert_eq!(post(&tls, &waits).await.unwrap().status(), 503);
    assert!(waits.borrow().is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn an_unreadable_retry_after_falls_back_to_the_exponential_wait() {
    let tls = TlsMock::start().await;
    let value = reqwest::header::HeaderValue::from_bytes(&[0xff, 0xfe]).unwrap();
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503).insert_header("Retry-After", value))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(tls.server())
        .await;
    answering(&tls, &[200]).await;
    let waits = RefCell::new(Vec::new());
    post(&tls, &waits).await.unwrap();
    let waits = waits.borrow();
    let range = Duration::from_millis(10_800)..Duration::from_millis(11_200);
    assert!(waits.len() == 1 && range.contains(&waits[0]), "{waits:?}");
}

async fn count_sends(client: &reqwest::Client, url: &str) -> (Result<Response, HttpError>, u32) {
    let sent = Cell::new(0);
    let result = send_with(
        CONNECTION,
        url,
        || {
            sent.set(sent.get() + 1);
            client.post(url)
        },
        |_| Duration::ZERO,
    )
    .await;
    (result, sent.get())
}

#[tokio::test(flavor = "current_thread")]
async fn a_refused_connection_is_not_tried_again() {
    // A refused connection is not in the transient socket error list.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "https://127.0.0.1:{}/item",
        listener.local_addr().unwrap().port()
    );
    drop(listener);
    let (result, sent) = count_sends(&production_client(), &url).await;
    assert!(
        matches!(result, Err(HttpError::Transport { .. })),
        "{result:?}"
    );
    assert_eq!(sent, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_transport_error_does_not_show_the_url_it_was_sent_to() {
    // reqwest adds the request URL to a send error (client.rs with_url); a
    // signed upload URL carries its credential in the query.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let signed = format!("https://127.0.0.1:{port}/item?sig=planted-credential");
    let client = production_client();
    let shown = format!("https://127.0.0.1:{port}/item");
    let result = send_with(
        CONNECTION,
        &shown,
        || client.put(&signed),
        |_| Duration::ZERO,
    )
    .await;
    let error = result.unwrap_err();
    for text in [error.to_string(), format!("{error:?}")] {
        assert!(!text.contains("planted"), "{text}");
    }
}

/// The production client with no proxy.
fn production_client() -> reqwest::Client {
    crate::http::client(
        &crate::proxy::Proxies::default(),
        &crate::http::Settings::default(),
    )
    .unwrap()
}

/// Accepts four connections and closes each with the `ClientHello` unread,
/// so the kernel answers with a reset.
fn resetting_server() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().take(4) {
            let stream = stream.unwrap();
            stream.peek(&mut [0_u8; 1]).unwrap();
            drop(stream);
        }
    });
    port
}

#[tokio::test(flavor = "current_thread")]
async fn a_reset_connection_is_tried_four_times() {
    let url = format!("https://127.0.0.1:{}/item", resetting_server());
    let (result, sent) = count_sends(&production_client(), &url).await;
    assert!(
        matches!(result, Err(HttpError::Transport { .. })),
        "{result:?}"
    );
    assert_eq!(sent, 4, "{result:?}");
}

struct NoNames;

impl reqwest::dns::Resolve for NoNames {
    fn resolve(&self, _: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async { Err(std::io::Error::other("no such host").into()) })
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_name_lookup_is_tried_four_times() {
    // A host not found and a try-again answer are in the socket error list.
    let client = crate::http::client_builder()
        .dns_resolver(NoNames)
        .build()
        .unwrap();
    let (result, sent) = count_sends(&client, "https://openrunner.invalid/item").await;
    assert!(
        matches!(result, Err(HttpError::Transport { .. })),
        "{result:?}"
    );
    assert_eq!(sent, 4);
}

#[tokio::test(flavor = "current_thread")]
async fn an_untrusted_certificate_is_not_tried_again() {
    let tls = TlsMock::start().await;
    let (result, sent) = count_sends(&production_client(), &tls.url("/item")).await;
    assert!(
        matches!(result, Err(HttpError::Transport { .. })),
        "{result:?}"
    );
    assert_eq!(sent, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_client_timeout_is_not_tried_again() {
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
        .mount(tls.server())
        .await;
    let client = tls
        .trusting(crate::http::client_builder())
        .timeout(Duration::from_millis(200))
        .build()
        .unwrap();
    let (result, sent) = count_sends(&client, &tls.url("/item")).await;
    assert!(
        matches!(result, Err(HttpError::Transport { .. })),
        "{result:?}"
    );
    assert_eq!(sent, 1);
}

// is_transient_io: the transient socket error list.

/// `ENETRESET` and `EHOSTDOWN` from `sys/errno.h` and `asm-generic/errno.h`,
/// `WSAENETRESET` and `WSAEHOSTDOWN` from `winsock2.h`.
#[cfg(windows)]
const RESET_AND_HOST_DOWN: [i32; 2] = [10052, 10064];
#[cfg(target_os = "macos")]
const RESET_AND_HOST_DOWN: [i32; 2] = [52, 64];
#[cfg(target_os = "linux")]
const RESET_AND_HOST_DOWN: [i32; 2] = [102, 112];

#[test]
fn the_listed_socket_errors_are_transient() {
    let kinds = [
        ErrorKind::Interrupted,
        ErrorKind::NetworkDown,
        ErrorKind::NetworkUnreachable,
        ErrorKind::ConnectionAborted,
        ErrorKind::ConnectionReset,
        ErrorKind::TimedOut,
        ErrorKind::HostUnreachable,
    ];
    for kind in kinds {
        assert!(is_transient_io(&std::io::Error::from(kind)), "{kind:?}");
    }
    for code in RESET_AND_HOST_DOWN {
        assert!(
            is_transient_io(&std::io::Error::from_raw_os_error(code)),
            "{code}"
        );
    }
}

#[test]
fn other_socket_errors_are_final() {
    let kinds = [
        ErrorKind::ConnectionRefused,
        ErrorKind::InvalidData,
        ErrorKind::UnexpectedEof,
        ErrorKind::PermissionDenied,
        ErrorKind::Other,
    ];
    for kind in kinds {
        assert!(!is_transient_io(&std::io::Error::from(kind)), "{kind:?}");
    }
}
