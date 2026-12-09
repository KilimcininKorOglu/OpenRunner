use std::collections::VecDeque;
use std::rc::Rc;

use openrunner_testkit::{ConnectProxy, PROXIED_HOST, WsAnswer, WsFrame, WsServer};
use serde_json::Value;

use super::*;
use crate::http::upgrade_builder;
use crate::proxy::Proxies;

const TOKEN: &str = "synthetic-feed-token";

fn token() -> Secret {
    Secret::new(TOKEN.to_owned())
}

fn client(server: &WsServer) -> Client {
    server.trusting(upgrade_builder()).build().unwrap()
}

fn url(server: &WsServer) -> Url {
    feed_url(&server.url("/ingest.sock")).unwrap()
}

/// The fragments the runner's serializer gave for each case of
/// `tests/fixtures/feed/frames.jsonl`.
fn recorded_fragments() -> Vec<(String, Vec<Vec<u8>>)> {
    let text = include_str!("../../../tests/fixtures/feed/frames.jsonl");
    text.lines()
        .map(|line| {
            let case: Value = serde_json::from_str(line).unwrap();
            let fragments = case["fragments"]
                .as_array()
                .unwrap()
                .iter()
                .map(|fragment| STANDARD.decode(fragment.as_str().unwrap()).unwrap())
                .collect();
            (case["name"].as_str().unwrap().to_owned(), fragments)
        })
        .collect()
}

fn header(head: &str, name: &str) -> Option<String> {
    openrunner_testkit::ws_header(head, name)
}

// RFC 6455 section 4.1 and `CreateWebSocketClient` (`ResultsServer.cs:287-296`).
#[tokio::test(flavor = "current_thread")]
async fn the_upgrade_request_carries_the_websocket_headers_and_the_token() {
    let server = WsServer::start(WsAnswer::Upgrade, None).await;
    connect(&client(&server), &url(&server), &token())
        .await
        .unwrap();
    let heads = server.heads();
    assert_eq!(heads.len(), 1, "{heads:?}");
    let head = &heads[0];
    assert!(head.starts_with("GET /ingest.sock HTTP/1.1\r\n"), "{head}");
    assert_eq!(header(head, "upgrade").as_deref(), Some("websocket"));
    assert_eq!(header(head, "connection").as_deref(), Some("Upgrade"));
    assert_eq!(header(head, "sec-websocket-version").as_deref(), Some("13"));
    let bearer = format!("Bearer {TOKEN}");
    assert_eq!(
        header(head, "authorization").as_deref(),
        Some(bearer.as_str())
    );
    // The agent of every other OpenRunner call (`http::client_builder`).
    let agent = concat!("OpenRunner/", env!("CARGO_PKG_VERSION"));
    assert_eq!(header(head, "user-agent").as_deref(), Some(agent));
    let key = header(head, "sec-websocket-key").unwrap();
    assert_eq!(STANDARD.decode(key).unwrap().len(), 16);
}

#[tokio::test(flavor = "current_thread")]
async fn each_connection_sends_a_new_key() {
    let server = WsServer::start(WsAnswer::Upgrade, None).await;
    let client = client(&server);
    connect(&client, &url(&server), &token()).await.unwrap();
    connect(&client, &url(&server), &token()).await.unwrap();
    let keys: Vec<_> = server
        .heads()
        .iter()
        .map(|head| header(head, "sec-websocket-key").unwrap())
        .collect();
    assert_eq!(keys.len(), 2);
    assert_ne!(keys[0], keys[1]);
}

// `ResultsServer.cs:244-258`; the bytes are the runner's own (`frames.jsonl`).
#[tokio::test(flavor = "current_thread")]
async fn a_message_goes_in_the_fragments_the_runner_sends() {
    let server = WsServer::start(WsAnswer::Upgrade, None).await;
    let mut socket = connect(&client(&server), &url(&server), &token())
        .await
        .unwrap();
    let cases = recorded_fragments();
    let mut expected = Vec::new();
    for (name, fragments) in &cases {
        socket.send(&fragments.concat()).await.unwrap();
        for (index, fragment) in fragments.iter().enumerate() {
            expected.push((
                name.clone(),
                WsFrame {
                    fin: index + 1 == fragments.len(),
                    // A text frame (1), then continuation frames (0).
                    opcode: u8::from(index == 0),
                    masked: true,
                    payload: fragment.clone(),
                },
            ));
        }
    }
    let frames = server.wait(0, expected.len()).await;
    assert_eq!(frames.len(), expected.len());
    for (frame, (name, want)) in frames.iter().zip(&expected) {
        assert_eq!(frame, want, "case {name}");
    }
}

// reqwest's timeout covers the request up to the `101` answer only.
#[tokio::test(flavor = "current_thread")]
async fn the_socket_outlives_the_request_timeout() {
    let server = WsServer::start(WsAnswer::Upgrade, None).await;
    let client = server
        .trusting(upgrade_builder().timeout(Duration::from_millis(200)))
        .build()
        .unwrap();
    let mut socket = connect(&client, &url(&server), &token()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    socket.send(b"late").await.unwrap();
    let frames = server.wait(0, 1).await;
    assert_eq!(frames[0].payload, b"late");
}

#[tokio::test(flavor = "current_thread")]
async fn the_feed_goes_through_the_https_proxy() {
    let server = WsServer::start(WsAnswer::Upgrade, None).await;
    let proxy = ConnectProxy::start(server.port()).await;
    let (proxies, unusable) =
        Proxies::from_env(&|name| (name == "https_proxy").then(|| proxy.url()));
    assert_eq!(unusable, []);
    let client = server
        .trusting(proxies.apply(upgrade_builder()))
        .build()
        .unwrap();
    // The name does not resolve: only the proxy can reach it.
    let url = feed_url(&format!(
        "wss://{PROXIED_HOST}:{}/ingest.sock",
        server.port()
    ))
    .unwrap();
    let mut socket = connect(&client, &url, &token()).await.unwrap();
    socket.send(b"through").await.unwrap();
    assert_eq!(server.wait(0, 1).await[0].payload, b"through");
    let heads = proxy.heads();
    assert_eq!(heads.len(), 1, "{heads:?}");
    let connect_line = format!("CONNECT {PROXIED_HOST}:{} HTTP/1.1\r\n", server.port());
    assert!(heads[0].starts_with(&connect_line), "{}", heads[0]);
}

#[test]
fn only_a_wss_url_is_taken() {
    let url = feed_url("wss://results.example.com/ingest.sock?x=1").unwrap();
    assert_eq!(url.as_str(), "https://results.example.com/ingest.sock?x=1");
    for text in [
        "ws://results.example.com/ingest.sock",
        "https://results.example.com/ingest.sock",
        "http://results.example.com/ingest.sock",
        "file:///ingest.sock",
        "wss://",
        "wss://:443/ingest.sock",
        "not a url",
        "",
    ] {
        assert!(
            matches!(feed_url(text), Err(FeedError::NotWss)),
            "{text:?} was taken"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn an_answer_without_an_upgrade_is_refused() {
    let server = WsServer::start(WsAnswer::NoUpgrade, None).await;
    let error = connect(&client(&server), &url(&server), &token())
        .await
        .err()
        .unwrap();
    assert!(
        matches!(error, FeedError::Status(StatusCode::OK)),
        "{error:?}"
    );
    assert_eq!(server.connections(), Vec::<Vec<WsFrame>>::new());
}

#[tokio::test(flavor = "current_thread")]
async fn an_answer_with_the_wrong_accept_value_is_refused() {
    let server = WsServer::start(WsAnswer::WrongAccept, None).await;
    let error = connect(&client(&server), &url(&server), &token())
        .await
        .err()
        .unwrap();
    assert!(matches!(error, FeedError::Accept), "{error:?}");
}

// RFC 6455 section 4.1: without `Upgrade: websocket` or `Connection:
// Upgrade` the client fails the connection.
#[tokio::test(flavor = "current_thread")]
async fn an_answer_without_the_upgrade_headers_is_refused() {
    for answer in [WsAnswer::NoUpgradeHeader, WsAnswer::NoConnectionHeader] {
        let server = WsServer::start(answer, None).await;
        let error = connect(&client(&server), &url(&server), &token())
            .await
            .err()
            .unwrap();
        assert!(
            matches!(error, FeedError::NotUpgraded),
            "{answer:?}: {error:?}"
        );
        assert_eq!(server.heads().len(), 1);
    }
}

#[test]
fn an_upgrade_token_in_a_connection_list_is_taken() {
    let mut headers = HeaderMap::new();
    headers.insert(UPGRADE, HeaderValue::from_static("WebSocket"));
    headers.insert(CONNECTION, HeaderValue::from_static("keep-alive, UPGRADE"));
    assert!(upgrades(&headers));
    headers.insert(CONNECTION, HeaderValue::from_static("keep-alive, upgraded"));
    assert!(!upgrades(&headers));
    headers.insert(CONNECTION, HeaderValue::from_static("Upgrade"));
    headers.insert(UPGRADE, HeaderValue::from_static("h2c"));
    assert!(!upgrades(&headers));
}

// The runner never reads the socket, so the server has only control frames
// to send (RFC 6455 section 5.5: at most 125 bytes). A text frame of 126
// bytes ends the socket before anything is written.
#[tokio::test(flavor = "current_thread")]
async fn a_frame_larger_than_a_control_frame_ends_the_socket() {
    let mut frame = vec![0x81, 126, 0, 126];
    frame.extend_from_slice(&[b'a'; 126]);
    let server = WsServer::start_sending(WsAnswer::Upgrade, None, &frame).await;
    let mut socket = connect(&client(&server), &url(&server), &token())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let error = socket.send(b"after").await.err().unwrap();
    assert!(matches!(error, FeedError::Closed), "{error:?}");
    assert_eq!(server.connections(), [Vec::<WsFrame>::new()]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_control_frame_from_the_server_does_not_end_the_socket() {
    // A ping with 125 bytes, the most a control frame holds.
    let mut ping = vec![0x89, 125];
    ping.extend_from_slice(&[b'p'; 125]);
    let server = WsServer::start_sending(WsAnswer::Upgrade, None, &ping).await;
    let mut socket = connect(&client(&server), &url(&server), &token())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    socket.send(b"after").await.unwrap();
    let frames = server.wait(0, 2).await;
    // The pong goes out before the message.
    assert_eq!((frames[0].opcode, frames[0].payload.len()), (10, 125));
    assert_eq!(frames[1].payload, b"after");
}

#[tokio::test(flavor = "current_thread")]
async fn a_token_a_header_cannot_carry_is_refused_before_a_request() {
    let server = WsServer::start(WsAnswer::Upgrade, None).await;
    let bad = Secret::new(format!("{TOKEN}\r\nX-Injected: 1"));
    let error = connect(&client(&server), &url(&server), &bad)
        .await
        .err()
        .unwrap();
    assert!(matches!(error, FeedError::Token), "{error:?}");
    assert!(!format!("{error} {error:?}").contains(TOKEN));
    assert_eq!(server.heads(), Vec::<String>::new());
}

#[test]
fn the_authorization_header_is_marked_sensitive() {
    let value = bearer(&token()).unwrap();
    assert!(value.is_sensitive());
    assert_eq!(value, format!("Bearer {TOKEN}").as_str());
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_connection_names_neither_the_url_nor_the_token() {
    let server = WsServer::start(WsAnswer::Upgrade, None).await;
    let port = server.port();
    drop(server);
    let url = feed_url(&format!("wss://localhost:{port}/ingest.sock?sig=hidden")).unwrap();
    let client = upgrade_builder().build().unwrap();
    let error = connect(&client, &url, &token()).await.err().unwrap();
    let text = format!("{error} {error:?} {:?}", std::error::Error::source(&error));
    assert!(!text.contains(TOKEN), "{text}");
    assert!(!text.contains("hidden"), "{text}");
    assert!(!text.contains("ingest.sock"), "{text}");
}

// The runner never reads the socket; OpenRunner reads what has arrived, so a
// close from the server costs no message.
#[tokio::test(flavor = "current_thread")]
async fn a_close_from_the_server_is_seen_and_the_message_goes_on_a_new_socket() {
    let server = WsServer::start(WsAnswer::Upgrade, Some(1)).await;
    let feed = Feed::new(Wss::new(client(&server), url(&server), token()));
    assert!(feed.append(b"one").await.delivered);
    server.wait(0, 1).await;
    // The close frame and the end of the stream reach the client.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let outcome = feed.append(b"two").await;
    assert!(outcome.delivered, "{:?}", outcome.errors);
    assert!(
        matches!(outcome.errors[..], [FeedError::Closed]),
        "{:?}",
        outcome.errors
    );
    assert_eq!(server.wait(1, 1).await[0].payload, b"two");
}

#[tokio::test(flavor = "current_thread")]
async fn close_sends_a_normal_close_frame() {
    let server = WsServer::start(WsAnswer::Upgrade, None).await;
    let feed = Feed::new(Wss::new(client(&server), url(&server), token()));
    assert!(feed.start().await.is_empty());
    assert!(feed.close().is_none());
    let frames = server.wait(0, 1).await;
    let mut payload = vec![0x03, 0xe8];
    payload.extend_from_slice(b"Closing websocket");
    assert_eq!(frames[0].opcode, 8);
    assert_eq!(frames[0].payload, payload);
    assert!(feed.close().is_none());
}

/// What a fake connection does.
#[derive(Clone, Copy)]
enum Plan {
    /// The attempt never ends.
    Hang,
    Refuse,
    /// A socket whose first `fail` sends fail; with `hang`, sends never end.
    Open {
        fail: usize,
        hang: bool,
    },
}

const OPEN: Plan = Plan::Open {
    fail: 0,
    hang: false,
};

fn failing(fail: usize) -> Plan {
    Plan::Open { fail, hang: false }
}

#[derive(Default)]
struct Log {
    connects: Vec<Instant>,
    /// The connection number and the message of each delivered send.
    sent: Vec<(usize, Vec<u8>)>,
    closed: Vec<usize>,
}

struct Fake {
    plans: RefCell<VecDeque<Plan>>,
    log: Rc<RefCell<Log>>,
}

fn fake(plans: &[Plan]) -> (Feed<Fake>, Rc<RefCell<Log>>) {
    let log = Rc::new(RefCell::new(Log::default()));
    let connector = Fake {
        plans: RefCell::new(plans.iter().copied().collect()),
        log: Rc::clone(&log),
    };
    (Feed::new(connector), log)
}

impl Connect for Fake {
    type Link = FakeLink;

    async fn connect(&self) -> Result<FakeLink, FeedError> {
        let number = {
            let mut log = self.log.borrow_mut();
            log.connects.push(Instant::now());
            log.connects.len()
        };
        let plan = self.plans.borrow_mut().pop_front().unwrap_or(Plan::Refuse);
        match plan {
            Plan::Hang => std::future::pending().await,
            Plan::Refuse => Err(FeedError::Accept),
            Plan::Open { fail, hang } => Ok(FakeLink {
                number,
                fail,
                hang,
                log: Rc::clone(&self.log),
            }),
        }
    }
}

struct FakeLink {
    number: usize,
    fail: usize,
    hang: bool,
    log: Rc<RefCell<Log>>,
}

impl Link for FakeLink {
    async fn send(&mut self, message: &[u8]) -> Result<(), FeedError> {
        if self.hang {
            std::future::pending::<()>().await;
        }
        if self.fail > 0 {
            self.fail -= 1;
            return Err(FeedError::Closed);
        }
        self.log
            .borrow_mut()
            .sent
            .push((self.number, message.to_vec()));
        Ok(())
    }

    fn close(self) -> impl Future<Output = Result<(), FeedError>> {
        self.log.borrow_mut().closed.push(self.number);
        let hang = self.hang;
        async move {
            if hang {
                std::future::pending::<()>().await;
            }
            Ok(())
        }
    }
}

fn connects(log: &Rc<RefCell<Log>>) -> usize {
    log.borrow().connects.len()
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn start_makes_three_attempts_of_thirty_seconds() {
    let (feed, log) = fake(&[Plan::Hang, Plan::Hang, Plan::Hang, OPEN]);
    let started = Instant::now();
    let errors = feed.start().await;
    assert_eq!(started.elapsed(), Duration::from_secs(90));
    assert_eq!(connects(&log), 3);
    assert_eq!(errors.len(), 3);
    assert!(errors
        .iter()
        .all(|error| matches!(error, FeedError::ConnectTimeout(limit) if *limit == Duration::from_secs(30))));
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn start_stops_at_the_first_socket_and_runs_once() {
    let (feed, log) = fake(&[Plan::Refuse, OPEN, OPEN]);
    assert_eq!(feed.start().await.len(), 1);
    assert!(feed.start().await.is_empty());
    assert_eq!(connects(&log), 2);
    assert!(feed.append(b"line").await.delivered);
    assert_eq!(log.borrow().sent, [(2, b"line".to_vec())]);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn append_starts_a_feed_that_was_not_started() {
    let (feed, log) = fake(&[OPEN]);
    let outcome = feed.append(b"first").await;
    assert!(outcome.delivered);
    assert_eq!(log.borrow().sent, [(1, b"first".to_vec())]);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_failed_send_waits_connects_again_and_sends_the_whole_message() {
    let (feed, log) = fake(&[failing(1), OPEN]);
    let outcome = feed.append(b"whole message").await;
    assert!(outcome.delivered);
    assert!(matches!(outcome.errors[..], [FeedError::Closed]));
    let log = log.borrow();
    assert_eq!(log.sent, [(2, b"whole message".to_vec())]);
    let wait = log.connects[1] - log.connects[0];
    assert!(wait >= BACKOFF_MIN && wait < BACKOFF_MAX, "{wait:?}");
}

// `Random.Next(100, 500)` takes 100 and leaves 500 out.
#[test]
fn the_wait_takes_the_lower_bound_and_leaves_out_the_upper() {
    assert_eq!(wait_for(0), Duration::from_millis(100));
    assert_eq!(wait_for(399), Duration::from_millis(499));
    assert_eq!(wait_for(400), Duration::from_millis(100));
    // The last four digits of u64::MAX are 1615, and 400 divides 10_000.
    assert_eq!(wait_for(u64::MAX), Duration::from_millis(115));
}

// `Random.Next(100, 500)`: 64 draws all fall in [100, 500) ms.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn every_wait_falls_in_the_source_range() {
    for _ in 0..64 {
        let (feed, log) = fake(&[failing(1), OPEN]);
        assert!(feed.append(b"x").await.delivered);
        let log = log.borrow();
        let wait = log.connects[1] - log.connects[0];
        assert!(
            wait >= Duration::from_millis(100) && wait < Duration::from_millis(500),
            "{wait:?}"
        );
    }
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_message_is_given_up_after_three_sends() {
    let (feed, log) = fake(&[failing(9), failing(9), failing(9), OPEN]);
    let outcome = feed.append(b"lost").await;
    assert!(!outcome.delivered);
    assert_eq!(outcome.errors.len(), 3);
    assert_eq!(connects(&log), 3);
    assert_eq!(log.borrow().sent, Vec::<(usize, Vec<u8>)>::new());
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_failed_new_connection_gives_the_message_up() {
    let (feed, log) = fake(&[failing(1), Plan::Refuse, OPEN]);
    let outcome = feed.append(b"lost").await;
    assert!(!outcome.delivered);
    assert!(matches!(
        outcome.errors[..],
        [FeedError::Closed, FeedError::Accept]
    ));
    assert_eq!(connects(&log), 2);
}

/// A feed that lost its socket at the current time, with an open socket
/// as the next plan.
async fn lost_feed() -> (Feed<Fake>, Rc<RefCell<Log>>) {
    let (feed, log) = fake(&[failing(9), failing(9), failing(9), OPEN]);
    assert!(!feed.append(b"lost").await.delivered);
    (feed, log)
}

// `ResultsServer.cs:276-281`: after ten minutes, one new attempt.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn the_feed_connects_again_once_ten_minutes_have_passed() {
    let (feed, log) = lost_feed().await;
    tokio::time::advance(RECONNECT_AFTER).await;
    assert!(!feed.append(b"skipped").await.delivered);
    assert_eq!(connects(&log), 3);
    tokio::time::advance(Duration::from_millis(1)).await;
    let outcome = feed.append(b"skipped too").await;
    assert!(!outcome.delivered);
    assert_eq!(connects(&log), 4);
    assert!(feed.append(b"back").await.delivered);
    assert_eq!(log.borrow().sent, [(4, b"back".to_vec())]);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_failed_new_attempt_waits_ten_more_minutes() {
    let (feed, log) = fake(&[Plan::Refuse, Plan::Refuse, Plan::Refuse, Plan::Refuse, OPEN]);
    assert_eq!(feed.start().await.len(), 3);
    tokio::time::advance(RECONNECT_AFTER + Duration::from_millis(1)).await;
    assert!(!feed.append(b"a").await.delivered);
    assert_eq!(connects(&log), 4);
    tokio::time::advance(RECONNECT_AFTER).await;
    assert!(!feed.append(b"b").await.delivered);
    assert_eq!(connects(&log), 4);
    tokio::time::advance(Duration::from_millis(1)).await;
    assert!(!feed.append(b"c").await.delivered);
    assert_eq!(connects(&log), 5);
}

// The queue bounds each call; a call it drops leaves no socket behind, and
// the loss starts the ten minutes.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_call_dropped_during_a_send_counts_as_a_lost_socket() {
    let (feed, log) = fake(&[
        Plan::Open {
            fail: 0,
            hang: true,
        },
        OPEN,
    ]);
    let call = tokio::time::timeout(Duration::from_secs(60), feed.append(b"stuck")).await;
    assert!(call.is_err());
    assert!(!feed.append(b"no socket").await.delivered);
    assert_eq!(connects(&log), 1);
    tokio::time::advance(RECONNECT_AFTER + Duration::from_millis(1)).await;
    assert!(!feed.append(b"reconnects").await.delivered);
    assert_eq!(connects(&log), 2);
    assert!(feed.append(b"back").await.delivered);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_start_dropped_before_an_answer_counts_as_a_lost_socket() {
    let (feed, log) = fake(&[Plan::Hang, OPEN]);
    let call = tokio::time::timeout(Duration::from_secs(10), feed.start()).await;
    assert!(call.is_err());
    assert!(!feed.append(b"no socket").await.delivered);
    assert_eq!(connects(&log), 1);
    tokio::time::advance(RECONNECT_AFTER + Duration::from_millis(1)).await;
    assert!(!feed.append(b"reconnects").await.delivered);
    assert_eq!(connects(&log), 2);
    assert!(feed.append(b"back").await.delivered);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn close_closes_the_open_socket_once() {
    let (feed, log) = fake(&[OPEN]);
    assert!(feed.start().await.is_empty());
    assert!(feed.close().is_none());
    assert!(feed.close().is_none());
    assert_eq!(log.borrow().closed, [1]);
}

// The close comes last (`JobServerQueue.cs:201-232`), so nothing connects
// after it.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_closed_feed_does_not_connect_again() {
    let (feed, log) = fake(&[OPEN, OPEN]);
    assert!(feed.append(b"line").await.delivered);
    assert!(feed.close().is_none());
    tokio::time::advance(RECONNECT_AFTER + Duration::from_millis(1)).await;
    let outcome = feed.append(b"late").await;
    assert!(!outcome.delivered);
    assert_eq!(connects(&log), 1);
    assert_eq!(log.borrow().sent, [(1, b"line".to_vec())]);
}

// The source keeps the time of a failure for good
// (`ResultsServer.cs:218`); a close still ends the feed.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_feed_closed_after_a_loss_does_not_connect_again() {
    let (feed, log) = lost_feed().await;
    tokio::time::advance(RECONNECT_AFTER + Duration::from_millis(1)).await;
    assert!(!feed.append(b"reconnects").await.delivered);
    assert!(feed.append(b"back").await.delivered);
    assert_eq!(connects(&log), 4);
    assert!(feed.close().is_none());
    tokio::time::advance(RECONNECT_AFTER + Duration::from_millis(1)).await;
    assert!(!feed.append(b"late").await.delivered);
    assert_eq!(connects(&log), 4);
    assert_eq!(log.borrow().sent, [(4, b"back".to_vec())]);
}

#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn a_feed_closed_before_it_started_does_not_connect() {
    let (feed, log) = fake(&[OPEN]);
    assert!(feed.close().is_none());
    assert!(!feed.append(b"late").await.delivered);
    assert!(feed.start().await.is_empty());
    assert_eq!(connects(&log), 0);
}

// `ResultsServer.cs:298-309` does not await the close.
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn close_does_not_wait_for_a_stalled_socket() {
    let (feed, log) = fake(&[Plan::Open {
        fail: 0,
        hang: true,
    }]);
    assert!(feed.start().await.is_empty());
    assert!(matches!(feed.close(), Some(FeedError::CloseHeld)));
    assert_eq!(log.borrow().closed, [1]);
    assert!(feed.close().is_none());
}

// The sample key and accept value of RFC 6455 section 1.3; the test
// server computes its answer with its own code, so only a known answer
// catches a wrong GUID in both.
#[test]
fn the_accept_value_is_the_one_rfc_6455_gives_for_its_sample_key() {
    assert_eq!(
        accept_of("dGhlIHNhbXBsZSBub25jZQ=="),
        "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
    );
}
