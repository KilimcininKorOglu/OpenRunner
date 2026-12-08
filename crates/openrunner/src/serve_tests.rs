use openrunner_testkit::TlsMock;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

use super::*;
use crate::listener::tests::{
    Lines, RUNNER_NOT_FOUND, SESSION_A, TEST_LIMIT, fixture_body, identity, json_answer, mount,
    query, registration, requests, session_answer, token_answer,
};

const DEPROVISIONED: &str = include_str!(
    "../../../tests/fixtures/protocol/source/get-message-error-HostedRunnerDeprovisioned.json"
);

fn no_wait(_: Duration) -> Duration {
    Duration::ZERO
}

/// Serves the registration of `tls` with `ephemeral`; `stop` gets the
/// shutdown sender once the listener runs.
async fn serve_one(
    tls: &TlsMock,
    ephemeral: bool,
    stop: impl AsyncFnOnce(watch::Sender<bool>),
) -> (u8, Lines) {
    let lines = Lines::default();
    let listener = Listener::new(
        tls.trusting_client(),
        &registration(tls, false),
        identity(),
        lines.clone(),
        no_wait as fn(Duration) -> Duration,
    )
    .unwrap();
    let (sender, shutdown) = watch::channel(false);
    let both = async {
        let serving = serve(listener, ephemeral, shutdown);
        tokio::pin!(serving);
        tokio::select! {
            code = &mut serving => code,
            () = stop(sender) => serving.await,
        }
    };
    let code = tokio::time::timeout(TEST_LIMIT, both)
        .await
        .expect("serve did not stop");
    (code, lines)
}

/// Sends the stop once the first poll has reached the broker.
async fn stop_while_polling(tls: &TlsMock, sender: watch::Sender<bool>) {
    while requests(tls, "GET", "/message").await.is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    sender.send_replace(true);
}

/// Keeps the sender, so no stop comes.
async fn never_stop(sender: watch::Sender<bool>) {
    let _keep = sender;
    std::future::pending::<()>().await;
}

async fn session_and_token(tls: &TlsMock) {
    mount(tls, "POST", "/token", token_answer("token-1"), 100).await;
    mount(tls, "POST", "/session", session_answer(SESSION_A), 1).await;
}

async fn delete_answer(tls: &TlsMock, status: u16) {
    Mock::given(method("DELETE"))
        .and(path("/session"))
        .respond_with(ResponseTemplate::new(status))
        .mount(tls.server())
        .await;
}

fn held_poll() -> ResponseTemplate {
    // Longer than the test may run, like the broker's 65 s long poll.
    ResponseTemplate::new(202).set_delay(Duration::from_secs(60))
}

#[tokio::test(flavor = "current_thread")]
async fn a_stop_during_a_held_poll_deletes_the_session_once() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(&tls, "GET", "/message", held_poll(), 1).await;
    delete_answer(&tls, 204).await;
    let (code, lines) = serve_one(&tls, false, async |sender| {
        stop_while_polling(&tls, sender).await;
    })
    .await;
    assert_eq!(code, SUCCESS);
    let deletes = requests(&tls, "DELETE", "/session").await;
    assert_eq!(deletes.len(), 1);
    assert_eq!(query(&deletes[0], "sessionId"), SESSION_A);
    // Runner.cs:490-491.
    assert!(lines.has("Current runner version: '3.0.0'"));
    assert!(lines.has("Listening for Jobs"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_removed_runner_ends_with_success_and_keeps_its_session() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    let gone = json_answer(404, &fixture_body(RUNNER_NOT_FOUND));
    mount(&tls, "GET", "/message", gone, 100).await;
    delete_answer(&tls, 204).await;
    let (code, _) = serve_one(&tls, false, async |sender| never_stop(sender).await).await;
    assert_eq!(code, SUCCESS);
    assert_eq!(requests(&tls, "DELETE", "/session").await.len(), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn a_deprovisioned_runner_deletes_its_session_and_ends_with_success() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    let gone = json_answer(400, &fixture_body(DEPROVISIONED));
    mount(&tls, "GET", "/message", gone, 100).await;
    delete_answer(&tls, 204).await;
    let (code, _) = serve_one(&tls, false, async |sender| never_stop(sender).await).await;
    assert_eq!(code, SUCCESS);
    assert_eq!(requests(&tls, "DELETE", "/session").await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_delete_fails_the_runner() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(&tls, "GET", "/message", held_poll(), 1).await;
    delete_answer(&tls, 500).await;
    let (code, lines) = serve_one(&tls, false, async |sender| {
        stop_while_polling(&tls, sender).await;
    })
    .await;
    assert_eq!(code, TERMINATED_ERROR);
    assert!(lines.has("error: Failed to delete the session"));
}

#[tokio::test(flavor = "current_thread")]
async fn an_ephemeral_runner_ignores_a_failed_delete() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(&tls, "GET", "/message", held_poll(), 1).await;
    delete_answer(&tls, 500).await;
    let (code, lines) = serve_one(&tls, true, async |sender| {
        stop_while_polling(&tls, sender).await;
    })
    .await;
    assert_eq!(code, SUCCESS);
    assert!(!lines.has("error:"));
    assert_eq!(requests(&tls, "DELETE", "/session").await.len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_session_conflict_ends_with_its_own_code() {
    let tls = TlsMock::start().await;
    mount(&tls, "POST", "/token", token_answer("token-1"), 100).await;
    mount(&tls, "POST", "/session", ResponseTemplate::new(409), 100).await;
    delete_answer(&tls, 204).await;
    let (code, _) = serve_one(&tls, false, async |sender| never_stop(sender).await).await;
    assert_eq!(code, SESSION_CONFLICT);
    // No session was opened, so none is deleted.
    assert_eq!(requests(&tls, "DELETE", "/session").await.len(), 0);
}

// The process.

#[derive(Clone, Default)]
struct Screen(Rc<RefCell<Vec<String>>>);

impl Terminal for Screen {
    fn write(&mut self, text: &str) -> io::Result<()> {
        self.0.borrow_mut().push(text.to_owned());
        Ok(())
    }

    fn write_error(&mut self, line: &str) -> io::Result<()> {
        self.0.borrow_mut().push(format!("error: {line}"));
        Ok(())
    }

    fn read_line(&mut self) -> io::Result<Option<String>> {
        Ok(None)
    }

    fn read_secret(&mut self) -> io::Result<Option<String>> {
        Ok(None)
    }
}

#[tokio::test(flavor = "current_thread")]
async fn one_broken_registration_fails_the_process_and_the_others_run_on() {
    let tls = TlsMock::start().await;
    session_and_token(&tls).await;
    mount(&tls, "GET", "/message", held_poll(), 1).await;
    delete_answer(&tls, 204).await;
    let mut broken = registration(&tls, false);
    broken.settings.server_url_v2 = None;
    let served = vec![
        Served {
            name: "first".to_owned(),
            registration: broken,
        },
        Served {
            name: "second".to_owned(),
            registration: registration(&tls, false),
        },
    ];
    let screen = Screen::default();
    let terminal = Rc::new(RefCell::new(screen.clone()));
    let (sender, shutdown) = watch::channel(false);
    let client = tls.trusting_client();
    let identity = identity();
    let serving = serve_all(served, &client, &identity, terminal, &shutdown, no_wait);
    let both = async { tokio::join!(serving, stop_while_polling(&tls, sender)).0 };
    let code = tokio::time::timeout(TEST_LIMIT, both).await.unwrap();
    assert_eq!(code, TERMINATED_ERROR);
    let shown = screen.0.borrow().clone();
    assert!(
        shown.contains(&"error: [first] ServerUrlV2 is not set".to_owned()),
        "{shown:?}"
    );
    assert!(
        shown.contains(&"[second] Listening for Jobs\n".to_owned()),
        "{shown:?}"
    );
    // The second registration ran until the stop and closed its session.
    assert_eq!(requests(&tls, "DELETE", "/session").await.len(), 1);
}
