use std::cell::RefCell;
use std::rc::Rc;
use std::sync::OnceLock;

use openrunner_protocol::http::HttpError;
use openrunner_protocol::key::RsaParameters;
use openrunner_testkit::TlsMock;
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, ResponseTemplate};

use super::*;
use crate::registration::RunnerSettings;
use crate::setup::JobSettings;

// The helpers before the tests are shared with the tests of `serve`.

pub(crate) const TEST_LIMIT: Duration = Duration::from_secs(20);
pub(crate) const SESSION_A: &str = "0f1e2d3c-4b5a-4968-8776-655443322110";
const SESSION_B: &str = "1a2b3c4d-5e6f-4a7b-8c9d-0e1f2a3b4c5d";
const SESSION_INVALID: &str = include_str!(
    "../../../tests/fixtures/protocol/github-act-runner/get-message-400-RunnerSessionInvalid.json"
);
pub(crate) const RUNNER_NOT_FOUND: &str =
    include_str!("../../../tests/fixtures/protocol/source/get-message-error-RunnerNotFound.json");
const JOB_REQUEST: &str =
    include_str!("../../../tests/fixtures/protocol/official/get-message-200-RunnerJobRequest.json");

/// One generated key for every test; generating one takes long.
fn rsa() -> RsaParameters {
    static KEY: OnceLock<RsaParameters> = OnceLock::new();
    KEY.get_or_init(|| RunnerKey::generate().unwrap().parameters().clone())
        .clone()
}

pub(crate) fn registration(tls: &TlsMock, skip_session_recover: bool) -> Registration {
    Registration {
        settings: RunnerSettings {
            agent_id: 7,
            agent_name: "runner".to_owned(),
            skip_session_recover,
            server_url_v2: Some(tls.url("/")),
            ..RunnerSettings::default()
        },
        credentials: OAuthCredentials {
            client_id: "client".to_owned(),
            authorization_url: tls.url("/token"),
            oauth_endpoint_url: None,
            require_fips_cryptography: false,
            enable_auth_migration_by_default: false,
            authorization_url_v2: None,
        },
        rsa: rsa(),
    }
}

/// The store of a listener whose test sends no config refresh.
pub(crate) fn no_files() -> ConfigStore {
    ConfigStore::memory(String::new(), String::new())
}

pub(crate) fn identity() -> Identity {
    Identity {
        owner_name: "host (PID: 1)".to_owned(),
        version: "3.0.0".to_owned(),
        os_description: "Linux 6.1.0-example".to_owned(),
        os: "Linux".to_owned(),
        architecture: "ARM64".to_owned(),
    }
}

/// The settings of a test whose jobs send nothing to a results service:
/// its pages, work and externals directories do not exist, its `PATH`
/// holds no docker, and its engine socket, cgroup and enforce files do not
/// exist.
pub(crate) fn no_results() -> JobSettings {
    JobSettings {
        pages: std::path::PathBuf::from("/nonexistent/openrunner-pages"),
        feed_client: Client::new(),
        host_secrets: Vec::new(),
        policy: vss::CONNECTION,
        pause: |_| Duration::ZERO,
        renew_interval: crate::job::RENEW_INTERVAL,
        clock: SystemTime::now,
        machine_name: "machine".to_owned(),
        image: "ubuntu:24.04".to_owned(),
        env: Vec::new(),
        cwd: "/".to_owned(),
        work: std::path::PathBuf::from("/nonexistent/openrunner-work"),
        externals: std::path::PathBuf::from("/nonexistent/openrunner-externals"),
        proxies: openrunner_protocol::proxy::Proxies::default(),
        docker_waits: openrunner_worker::process::Waits::default(),
        cgroup: std::path::PathBuf::from("/nonexistent/openrunner-cgroup"),
        selinux_enforce: std::path::PathBuf::from("/nonexistent/openrunner-enforce"),
        backoff: || 0,
        cancel_timeout: openrunner_protocol::job_cancel::kill_after,
        step_timeout_unit: Duration::from_secs(60),
        fork_pull_requests_disabled: Vec::new(),
        cache: openrunner_worker::cache::CacheManager::new(
            std::path::PathBuf::from("/nonexistent/openrunner-cache/actions"),
            std::path::PathBuf::from("/nonexistent/openrunner-cache/tools"),
            openrunner_worker::cache::DEFAULT_CACHE_MAX_BYTES,
        ),
        node_locks: openrunner_worker::node::NodeLocks::default(),
        registration_limits: std::collections::BTreeMap::new(),
        execution_mode: crate::config::ExecutionPolicy::Container,
        registration_execution_modes: std::collections::BTreeMap::new(),
        registration_extra_env: std::collections::BTreeMap::new(),
        metrics: Rc::new(crate::metrics::Metrics::new()),
        live: Rc::default(),
        gate: crate::gate::tests::open(),
        history: crate::history::History::new(
            std::path::PathBuf::from("/nonexistent/openrunner-history"),
            crate::history::Limits::default(),
            false,
        ),
        cache_server: crate::cache_server::CacheServing::default(),
        images: crate::job_images::JobImages::new("/nonexistent/job-images.json".into()),
    }
}

pub(crate) fn host() -> Host {
    hosting(no_results())
}

pub(crate) fn hosting(jobs: JobSettings) -> Host {
    Host {
        identity: identity(),
        jobs: CurrentSettings::new(jobs),
    }
}

#[derive(Clone, Default)]
pub(crate) struct Lines(
    Rc<RefCell<Vec<String>>>,
    /// The lines that only a more detailed log holds.
    Rc<RefCell<Vec<String>>>,
    /// The name and the result of each line about a job.
    Rc<RefCell<JobLines>>,
);

type JobLines = Vec<(String, Option<String>)>;

impl Output for Lines {
    fn log(&mut self, level: LogLevel, text: &str) -> io::Result<()> {
        match level {
            LogLevel::Error => return self.error(text),
            LogLevel::Info => return self.line(text),
            LogLevel::Warn => self.0.borrow_mut().push(format!("warning: {text}")),
            LogLevel::Debug | LogLevel::Trace => self
                .1
                .borrow_mut()
                .push(format!("{}: {text}", level.name())),
        }
        Ok(())
    }

    fn line(&mut self, text: &str) -> io::Result<()> {
        self.0.borrow_mut().push(text.to_owned());
        Ok(())
    }

    fn error(&mut self, text: &str) -> io::Result<()> {
        self.0.borrow_mut().push(format!("error: {text}"));
        Ok(())
    }

    fn log_job(&mut self, level: LogLevel, job: JobEvent<'_>, text: &str) -> io::Result<()> {
        let result = job.result.map(str::to_owned);
        self.2.borrow_mut().push((job.name.to_owned(), result));
        self.log(level, text)
    }
}

impl Lines {
    /// The result in each line about the job `name`, in order.
    pub(crate) fn results(&self, name: &str) -> Vec<Option<String>> {
        let events = self.2.borrow();
        let of_job = events.iter().filter(|(job, _)| job == name);
        of_job.map(|(_, result)| result.clone()).collect()
    }

    pub(crate) fn has(&self, part: &str) -> bool {
        self.0.borrow().iter().any(|line| line.contains(part))
    }

    pub(crate) fn count(&self, part: &str) -> usize {
        self.0
            .borrow()
            .iter()
            .filter(|line| line.contains(part))
            .count()
    }

    /// The number of detail lines that contain `part`, each with its level
    /// in front.
    pub(crate) fn details(&self, part: &str) -> usize {
        self.1
            .borrow()
            .iter()
            .filter(|line| line.contains(part))
            .count()
    }

    /// The index of each line that contains `part`, in order.
    pub(crate) fn positions(&self, part: &str) -> Vec<usize> {
        self.0
            .borrow()
            .iter()
            .enumerate()
            .filter(|(_, line)| line.contains(part))
            .map(|(index, _)| index)
            .collect()
    }
}

/// What one test sees of a listener run.
pub(crate) struct Run {
    pub(crate) lines: Lines,
    pub(crate) waits: Vec<Duration>,
}

/// Builds a listener for `tls` and runs `body` with it.
pub(crate) async fn with_listener<T>(
    tls: &TlsMock,
    skip_session_recover: bool,
    body: impl AsyncFnOnce(&mut Listener<Lines, &dyn Fn(Duration) -> Duration>) -> T,
) -> (T, Run) {
    let registration = registration(tls, skip_session_recover);
    with_listener_for(tls, &registration, no_files(), body).await
}

/// [`with_listener`] for `registration`, whose files `store` holds.
pub(crate) async fn with_listener_for<T>(
    tls: &TlsMock,
    registration: &Registration,
    store: ConfigStore,
    body: impl AsyncFnOnce(&mut Listener<Lines, &dyn Fn(Duration) -> Duration>) -> T,
) -> (T, Run) {
    with_listener_using(tls, registration, store, vss::CONNECTION, body).await
}

/// [`with_listener_for`] whose pipelines calls retry as `policy` says.
pub(crate) async fn with_listener_using<T>(
    tls: &TlsMock,
    registration: &Registration,
    store: ConfigStore,
    policy: vss::Policy,
    body: impl AsyncFnOnce(&mut Listener<Lines, &dyn Fn(Duration) -> Duration>) -> T,
) -> (T, Run) {
    with_host(tls, registration, store, policy, host(), body).await
}

/// [`with_listener_using`] whose jobs share what `host` holds.
pub(crate) async fn with_host<T>(
    tls: &TlsMock,
    registration: &Registration,
    store: ConfigStore,
    policy: vss::Policy,
    host: Host,
    body: impl AsyncFnOnce(&mut Listener<Lines, &dyn Fn(Duration) -> Duration>) -> T,
) -> (T, Run) {
    let client = tls.trusting_client();
    let lines = Lines::default();
    let waits = RefCell::new(Vec::new());
    let record = |wait| {
        waits.borrow_mut().push(wait);
        Duration::ZERO
    };
    let pause: &dyn Fn(Duration) -> Duration = &record;
    let mut listener = Listener::new(
        client,
        policy,
        registration,
        store,
        host,
        lines.clone(),
        pause,
    )
    .unwrap();
    // A listener that retries forever fails the test instead of hanging it.
    let value = tokio::time::timeout(TEST_LIMIT, body(&mut listener))
        .await
        .expect("the listener did not stop");
    drop(listener);
    (
        value,
        Run {
            lines,
            waits: waits.into_inner(),
        },
    )
}

pub(crate) fn token_answer(token: &str) -> ResponseTemplate {
    json_answer(
        200,
        &json!({ "access_token": token, "token_type": "bearer", "expires_in": 3600 }),
    )
}

pub(crate) fn json_answer(status: u16, body: &Value) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(body.to_string(), "application/json")
}

pub(crate) fn session_answer(session: &str) -> ResponseTemplate {
    json_answer(
        201,
        &json!({ "sessionId": session, "ownerName": "host (PID: 1)", "brokerSession": true }),
    )
}

pub(crate) fn fixture_body(text: &str) -> Value {
    serde_json::from_str::<Value>(text).unwrap()["response"]["body"].clone()
}

/// Mounts `answer` for `verb path`, used at most `times` times.
pub(crate) async fn mount(
    tls: &TlsMock,
    verb: &str,
    route: &str,
    answer: ResponseTemplate,
    times: u64,
) {
    Mock::given(method(verb))
        .and(path(route))
        .respond_with(answer)
        .up_to_n_times(times)
        .mount(tls.server())
        .await;
}

pub(crate) async fn requests(tls: &TlsMock, verb: &str, route: &str) -> Vec<wiremock::Request> {
    tls.server()
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|request| request.method.as_str() == verb && request.url.path() == route)
        .collect()
}

pub(crate) fn bearer(request: &wiremock::Request) -> String {
    request.headers["authorization"]
        .to_str()
        .unwrap()
        .to_owned()
}

pub(crate) fn query(request: &wiremock::Request, name: &str) -> String {
    request
        .url
        .query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
        .unwrap()
}

// Session and message.

#[tokio::test(flavor = "current_thread")]
async fn a_session_is_opened_and_the_first_message_returned() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 1).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    mount(&tls, "GET", "/message", ResponseTemplate::new(202), 1).await;
    mount(
        &tls,
        "GET",
        "/message",
        json_answer(200, &fixture_body(JOB_REQUEST)),
        1,
    )
    .await;
    let (message, run) = with_listener(&tls, false, async |listener| {
        listener.next_message().await.unwrap()
    })
    .await;
    assert_eq!(message.message_type, "RunnerJobRequest");
    let polls = requests(&tls, "GET", "/message").await;
    assert_eq!(polls.len(), 2);
    for poll in &polls {
        assert_eq!(bearer(poll), "Bearer token-1");
        assert_eq!(query(poll, "sessionId"), SESSION_A);
        // The reported version reaches the broker.
        assert_eq!(query(poll, "runnerVersion"), "3.0.0");
    }
    let session: Value = requests(&tls, "POST", "/session").await[0]
        .body_json()
        .unwrap();
    assert_eq!(session["agent"]["id"], 7);
    assert_eq!(session["agent"]["version"], "3.0.0");
    assert_eq!(session["ownerName"], "host (PID: 1)");
    assert!(run.lines.has("Connected to GitHub"));
    // One of the two polls brought nothing.
    let empty = "trace: The poll brought no message.";
    assert_eq!(run.lines.details(empty), 1);
    assert!(run.waits.is_empty(), "{:?}", run.waits);
}

#[tokio::test(flavor = "current_thread")]
async fn close_deletes_the_open_session() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 1).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    Mock::given(method("DELETE"))
        .and(path("/session"))
        .and(query_param("sessionId", SESSION_A))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(tls.server())
        .await;
    let (closed, _) = with_listener(&tls, false, async |listener| {
        listener.open().await.unwrap();
        let first = listener.close().await;
        // Nothing is left to delete.
        (
            first.is_ok(),
            listener.session().is_none(),
            listener.close().await.is_ok(),
        )
    })
    .await;
    assert_eq!(closed, (true, true, true));
}

// 401: one new token, then final.

#[tokio::test(flavor = "current_thread")]
async fn a_poll_refused_once_gets_a_new_token_without_an_error() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 1).await;
    mount(&tls, "POST", "/token", token_answer("token-2"), 1).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    Mock::given(method("GET"))
        .and(header("authorization", "Bearer token-1"))
        .respond_with(ResponseTemplate::new(401))
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(header("authorization", "Bearer token-2"))
        .respond_with(json_answer(200, &fixture_body(JOB_REQUEST)))
        .mount(tls.server())
        .await;
    let (message, run) = with_listener(&tls, false, async |listener| {
        listener.next_message().await.unwrap()
    })
    .await;
    assert_eq!(message.message_type, "RunnerJobRequest");
    assert_eq!(requests(&tls, "GET", "/message").await.len(), 2);
    assert!(!run.lines.has("error:"));
    assert!(run.waits.is_empty(), "{:?}", run.waits);
}

#[tokio::test(flavor = "current_thread")]
async fn a_second_401_stops_the_listener() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 10).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    mount(&tls, "GET", "/message", ResponseTemplate::new(401), 10).await;
    let (ended, _) = with_listener(&tls, false, async |listener| {
        listener.next_message().await.unwrap_err()
    })
    .await;
    assert!(
        matches!(
            ended,
            Ended::PollFailed(CallError::Broker(BrokerError::Unauthorized { .. }))
        ),
        "{ended:?}"
    );
    assert_eq!(requests(&tls, "GET", "/message").await.len(), 2);
}

// Broker kinds.

#[tokio::test(flavor = "current_thread")]
async fn an_invalid_session_opens_a_new_one_at_once() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 10).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_B), 1).await;
    let invalid = json_answer(400, &fixture_body(SESSION_INVALID));
    Mock::given(method("GET"))
        .and(query_param("sessionId", SESSION_A))
        .respond_with(invalid)
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(query_param("sessionId", SESSION_B))
        .respond_with(json_answer(200, &fixture_body(JOB_REQUEST)))
        .mount(tls.server())
        .await;
    let (session, run) = with_listener(&tls, false, async |listener| {
        listener.next_message().await.unwrap();
        listener.session().map(str::to_owned)
    })
    .await;
    assert_eq!(session.as_deref(), Some(SESSION_B));
    assert_eq!(requests(&tls, "POST", "/session").await.len(), 2);
    assert!(run.waits.is_empty(), "{:?}", run.waits);
}

#[tokio::test(flavor = "current_thread")]
async fn an_invalid_session_stops_when_recovery_is_skipped() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 10).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 10).await;
    let invalid = json_answer(400, &fixture_body(SESSION_INVALID));
    mount(&tls, "GET", "/message", invalid, 10).await;
    let (ended, _) = with_listener(&tls, true, async |listener| {
        listener.next_message().await.unwrap_err()
    })
    .await;
    assert!(matches!(ended, Ended::PollFailed(_)), "{ended:?}");
    assert_eq!(requests(&tls, "POST", "/session").await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_removed_runner_stops_and_keeps_its_session() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 10).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    let gone = json_answer(404, &fixture_body(RUNNER_NOT_FOUND));
    mount(&tls, "GET", "/message", gone, 10).await;
    let (ended, run) = with_listener(&tls, false, async |listener| {
        listener.next_message().await.unwrap_err()
    })
    .await;
    assert!(matches!(ended, Ended::RunnerNotFound), "{ended:?}");
    assert!(!ended.deletes_session());
    assert!(
        run.lines
            .has("The runner no longer exists on the server. Cleaning up local configuration.")
    );
}

// Other poll errors.

#[tokio::test(flavor = "current_thread")]
async fn failing_polls_wait_get_new_tokens_and_stop_on_the_tenth() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 100).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    mount(&tls, "GET", "/message", ResponseTemplate::new(500), 100).await;
    let (ended, run) = with_listener(&tls, false, async |listener| {
        listener.next_message().await.unwrap_err()
    })
    .await;
    assert!(matches!(ended, Ended::PollFailed(_)), "{ended:?}");
    // Ten outer errors, each after five broker attempts.
    assert_eq!(requests(&tls, "GET", "/message").await.len(), 50);
    // One token for the session, one more before each of the nine retries.
    assert_eq!(requests(&tls, "POST", "/token").await.len(), 10);
    let outer: Vec<&Duration> = run
        .waits
        .iter()
        .filter(|wait| **wait >= Duration::from_secs(15))
        .collect();
    assert_eq!(outer.len(), 9, "{:?}", run.waits);
    // The first failure is a warning, the last one ends the listener, and
    // the eight between them are details.
    assert_eq!(run.lines.count("warning: Runner connect error"), 1);
    assert_eq!(run.lines.details("debug: Get next message failed"), 8);
}

// Session errors.

#[tokio::test(flavor = "current_thread")]
async fn session_conflicts_retry_every_thirty_seconds_with_new_tokens_and_stop() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 100).await;
    mount(&tls, "POST", "/session", ResponseTemplate::new(409), 100).await;
    let (ended, run) = with_listener(&tls, false, async |listener| {
        listener.open().await.unwrap_err()
    })
    .await;
    assert!(matches!(ended, Ended::SessionConflict), "{ended:?}");
    assert_eq!(requests(&tls, "POST", "/session").await.len(), 8);
    assert_eq!(requests(&tls, "POST", "/token").await.len(), 8);
    assert_eq!(run.waits, vec![Duration::from_secs(30); 7]);
    assert!(run.lines.has("Stop retry on SessionConflictException"));
    assert!(run.lines.has("Failed to create session."));
}

#[tokio::test(flavor = "current_thread")]
async fn a_session_that_opens_after_errors_reports_the_reconnect() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 100).await;
    mount(&tls, "POST", "/session", ResponseTemplate::new(500), 2).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    let (session, run) = with_listener(&tls, false, async |listener| {
        listener.open().await.unwrap();
        listener.session().map(str::to_owned)
    })
    .await;
    assert_eq!(session.as_deref(), Some(SESSION_A));
    assert_eq!(run.waits, vec![Duration::from_secs(30); 2]);
    assert_eq!(run.lines.count("warning: Runner connect error"), 1);
    assert_eq!(run.lines.details("debug: Session creation failed"), 1);
    assert!(run.lines.has("Runner reconnected."));
}

#[tokio::test(flavor = "current_thread")]
async fn a_denied_session_stops_at_once() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 10).await;
    mount(&tls, "POST", "/session", ResponseTemplate::new(403), 10).await;
    let (ended, run) = with_listener(&tls, false, async |listener| {
        listener.open().await.unwrap_err()
    })
    .await;
    assert!(matches!(ended, Ended::SessionFailed(_)), "{ended:?}");
    assert_eq!(requests(&tls, "POST", "/session").await.len(), 1);
    assert_eq!(run.waits.len(), 0);
}

fn token_error(error: &str, description: &str) -> ResponseTemplate {
    json_answer(
        400,
        &json!({ "error": error, "error_description": description }),
    )
}

#[tokio::test(flavor = "current_thread")]
async fn invalid_client_means_the_registration_was_deleted() {
    let tls = TlsMock::start().await;
    mount(
        &tls,
        "POST",
        "/token",
        token_error("invalid_client", "gone"),
        10,
    )
    .await;
    let (ended, run) = with_listener(&tls, false, async |listener| {
        listener.open().await.unwrap_err()
    })
    .await;
    assert!(matches!(ended, Ended::RegistrationDeleted), "{ended:?}");
    assert!(requests(&tls, "POST", "/session").await.is_empty());
    assert!(run.lines.has("The runner registration has been deleted"));
}

#[tokio::test(flavor = "current_thread")]
async fn another_token_error_is_checked_once_more_for_invalid_client() {
    let tls = TlsMock::start().await;
    mount(
        &tls,
        "POST",
        "/token",
        token_error("unauthorized_client", "x"),
        1,
    )
    .await;
    mount(
        &tls,
        "POST",
        "/token",
        token_error("invalid_client", "gone"),
        1,
    )
    .await;
    let (ended, run) = with_listener(&tls, false, async |listener| {
        listener.open().await.unwrap_err()
    })
    .await;
    assert!(matches!(ended, Ended::RegistrationDeleted), "{ended:?}");
    // The check is part of the same attempt, before any wait.
    assert_eq!(run.waits.len(), 0, "{:?}", run.waits);
}

#[tokio::test(flavor = "current_thread")]
async fn a_token_error_that_stays_is_retried() {
    let tls = TlsMock::start().await;
    mount(
        &tls,
        "POST",
        "/token",
        token_error("unauthorized_client", "x"),
        4,
    )
    .await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 1).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    let (session, run) = with_listener(&tls, false, async |listener| {
        listener.open().await.unwrap();
        listener.session().map(str::to_owned)
    })
    .await;
    assert_eq!(session.as_deref(), Some(SESSION_A));
    // Two attempts, each with a token request and the check after it.
    assert_eq!(run.waits, vec![Duration::from_secs(30); 2]);
}

// The retry policy of the pipelines calls: GITHUB_ACTIONS_RUNNER_HTTP_RETRY
// retries plus the first attempt.
// The listener's pipelines waits are real (at least 10 s each), so the test
// reads the policy the call gets instead of counting retries.

#[tokio::test(flavor = "current_thread")]
async fn the_pipelines_calls_get_the_policy_of_the_listener() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 10).await;
    let mut registration = registration(&tls, false);
    registration.settings.server_url = Some(tls.url("/pipelines/"));
    let policy = vss::Policy::connection(5);
    let (given, _) = with_listener_using(&tls, &registration, no_files(), policy, async |l| {
        l.pipelines(async |pipelines, _| Ok(pipelines.policy()))
            .await
    })
    .await;
    assert_eq!(given.unwrap(), policy);
}

#[tokio::test(flavor = "current_thread")]
async fn a_busy_broker_is_asked_again_as_the_policy_of_the_listener_says() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 10).await;
    mount(&tls, "POST", "/session", ResponseTemplate::new(503), 5).await;
    mount(&tls, "POST", "/session", session_answer(SESSION_A), 1).await;
    let registration = registration(&tls, false);
    let policy = vss::Policy::connection(5);
    let (opened, run) = with_listener_using(&tls, &registration, no_files(), policy, async |l| {
        l.open().await
    })
    .await;
    opened.unwrap();
    // The session request and its five retries are one attempt, so no failure
    // is written and the access token stays.
    assert_eq!(requests(&tls, "POST", "/session").await.len(), 6);
    assert_eq!(requests(&tls, "POST", "/token").await.len(), 1);
    assert_eq!(run.lines.count("warning: Runner connect error"), 0);
}

// Setup.

#[tokio::test(flavor = "current_thread")]
async fn a_registration_without_an_https_broker_is_refused() {
    let tls = TlsMock::start().await;
    let client = tls.trusting_client();
    let mut registration = registration(&tls, false);
    registration.settings.server_url_v2 = None;
    let error = Listener::new(
        client.clone(),
        vss::CONNECTION,
        &registration,
        no_files(),
        host(),
        Lines::default(),
        |w| w,
    )
    .err()
    .unwrap();
    assert!(matches!(error, SetupError::NoBroker), "{error:?}");
    registration.settings.server_url_v2 = Some("http://broker.example.com/".to_owned());
    let error = Listener::new(
        client,
        vss::CONNECTION,
        &registration,
        no_files(),
        host(),
        Lines::default(),
        |w| w,
    )
    .err()
    .unwrap();
    assert!(
        matches!(error, SetupError::Broker(BrokerError::NotHttps(_))),
        "{error:?}"
    );
}

// Classification.

fn broker_kind(kind: ErrorKind) -> CallError {
    CallError::Broker(BrokerError::Broker {
        kind,
        message: String::new(),
    })
}

#[test]
fn a_too_old_version_on_a_poll_is_final() {
    // An access denied answer with error code 1 ends the listener.
    assert_eq!(
        poll_failure(&broker_kind(ErrorKind::RunnerVersionTooOld)),
        PollFailure::Fatal
    );
    assert_eq!(
        poll_failure(&broker_kind(ErrorKind::HostedRunnerDeprovisioned)),
        PollFailure::Deprovisioned
    );
}

#[test]
fn token_and_transport_errors_on_a_poll_are_retried() {
    let error = CallError::Token(TokenError::Refused {
        error: "invalid_client".to_owned(),
        description: String::new(),
    });
    assert_eq!(poll_failure(&error), PollFailure::Retry);
    let error = CallError::Broker(BrokerError::Http(HttpError::TooLarge {
        url: String::new(),
        limit: 0,
    }));
    assert_eq!(poll_failure(&error), PollFailure::Retry);
}

#[test]
fn clock_skew_is_counted_apart() {
    let error = CallError::Token(TokenError::Refused {
        error: "invalid_grant".to_owned(),
        description: "Current server time is 2026-01-01".to_owned(),
    });
    assert_eq!(session_failure(&error), SessionFailure::ClockSkew);
}

#[test]
fn only_a_removed_runner_keeps_its_session() {
    assert!(!Ended::RunnerNotFound.deletes_session());
    assert!(Ended::Deprovisioned.deletes_session());
    assert!(Ended::SessionConflict.deletes_session());
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_takes_the_settings_in_place_when_it_starts_and_keeps_them() {
    let tls = TlsMock::start().await;
    let registration = registration(&tls, false);
    let host = host();
    let settings = host.jobs.clone();
    let ((running, next), _) = with_host(
        &tls,
        &registration,
        no_files(),
        vss::CONNECTION,
        host,
        async |listener| {
            let running = listener.job_inputs();
            settings.replace(JobSettings {
                image: "example/other:1".to_owned(),
                ..no_results()
            });
            (running, listener.job_inputs())
        },
    )
    .await;
    assert_eq!(running.settings.image, "ubuntu:24.04");
    assert_eq!(next.settings.image, "example/other:1");
}

/// The work directory name and the label a job of `store` takes.
async fn job_inputs_of(store: ConfigStore) -> (String, Result<String, String>) {
    let tls = TlsMock::start().await;
    let registration = registration(&tls, false);
    let (inputs, _) = with_listener_for(&tls, &registration, store, async |listener| {
        listener.job_inputs()
    })
    .await;
    (inputs.work_name, inputs.label)
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_takes_the_label_of_the_runner_file_and_the_work_name_of_its_store() {
    use std::os::unix::fs::OpenOptionsExt;
    // The first six hex digits of the SHA-256 of the lower-case .runner
    // text. SHA-256("abc") starts ba7816 (FIPS
    // 180-2, appendix B.1).
    let root = tempfile::TempDir::new().unwrap();
    let dir = root.path().join("build-01");
    std::fs::create_dir(&dir).unwrap();
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dir.join(".runner"))
        .unwrap();
    std::io::Write::write_all(&mut file, b"ABC").unwrap();
    let (work_name, label) = job_inputs_of(ConfigStore::Dir(dir)).await;
    assert_eq!(work_name, "build-01");
    assert_eq!(label, Ok("ba7816".to_owned()));
    // A JIT registration works under its agent name, with the label of the
    // .runner text it came with.
    let memory = ConfigStore::memory("abc".to_owned(), String::new());
    let (work_name, label) = job_inputs_of(memory).await;
    assert_eq!(work_name, "runner");
    assert_eq!(label, Ok("ba7816".to_owned()));
    // A .runner that cannot be read names no path.
    let missing = ConfigStore::Dir(root.path().join("gone"));
    let (_, label) = job_inputs_of(missing).await;
    assert_eq!(label, Err(UNREADABLE_RUNNER.to_owned()));
}
