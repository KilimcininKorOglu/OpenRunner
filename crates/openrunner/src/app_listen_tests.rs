//! The command as its admin meets it: a browser opens the address that the
//! command wrote, and GitHub sends that browser back with `code` and
//! `state` in the query (GitHub documentation of the App manifest flow).
//! Every other request is one of another program or another site, and must
//! change nothing.

use std::cell::RefCell;
use std::fs;
use std::path::Path;

use openrunner_testkit::TlsMock;
use reqwest::RequestBuilder;
use serde_json::Value;
use tempfile::TempDir;
use tokio::task::LocalSet;
use wiremock::ResponseTemplate;

use super::*;
use crate::configure::tests as adding;
use crate::github_app::tests::{connect_example, example_app, new_pem, registered};

/// A code as GitHub gives one for a registered App.
const CODE: &str = "0123456789abcdef0123456789abcdef01234567";
const INSTALL: &str = "https://github.com/apps/example-app/installations/new";

/// The terminal of the admin, which the test reads while the command runs.
#[derive(Clone, Default)]
struct Admin {
    output: Rc<RefCell<String>>,
    errors: Rc<RefCell<Vec<String>>>,
}

impl Admin {
    /// The address that the command wrote; none before it did.
    fn start(&self) -> Option<String> {
        let output = self.output.borrow();
        let mut lines = output.lines().map(str::trim);
        lines
            .find(|line| line.starts_with("http://"))
            .map(str::to_owned)
    }

    fn errors(&self) -> Vec<String> {
        self.errors.borrow().clone()
    }
}

impl Terminal for Admin {
    fn write(&mut self, text: &str) -> io::Result<()> {
        self.output.borrow_mut().push_str(text);
        Ok(())
    }

    fn write_error(&mut self, line: &str) -> io::Result<()> {
        self.errors.borrow_mut().push(line.to_owned());
        Ok(())
    }

    fn read_line(&mut self) -> io::Result<Option<String>> {
        Ok(None)
    }

    fn read_secret(&mut self) -> io::Result<Option<String>> {
        Ok(None)
    }
}

/// The browser of the admin at the address that the command wrote.
struct Browser {
    client: Client,
    /// The address of the page that sends the form.
    start: String,
}

impl Browser {
    fn origin(&self) -> &str {
        let (origin, _) = self.start.split_once("/github-app/").unwrap();
        origin
    }

    /// The `host:port` of the command.
    fn host(&self) -> &str {
        self.origin().strip_prefix("http://").unwrap()
    }

    fn get(&self, path: &str) -> RequestBuilder {
        self.client.get(format!("{}{path}", self.origin()))
    }

    /// Opens the page of the command and gives the secret of its form.
    async fn state(&self) -> String {
        let (status, page) = shown(self.client.get(&self.start)).await;
        assert_eq!(status, 200, "{page}");
        let (_, action) = page
            .split_once("action=\"https://github.com/settings/apps/new?state=")
            .unwrap();
        action.split_once('"').unwrap().0.to_owned()
    }

    /// The path that GitHub sends the browser back to with `code`.
    fn created(code: &str, state: &str) -> String {
        format!("/github-app/created?code={code}&state={state}")
    }
}

/// The status and the text of the answer to `request`.
async fn shown(request: RequestBuilder) -> (u16, String) {
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    (status, response.text().await.unwrap())
}

/// A server with an empty data directory and GitHub at `tls`, which gives
/// `answer` for [`CODE`].
async fn server(tls: &TlsMock, answer: ResponseTemplate) -> (TempDir, Api, Client) {
    let conversions = format!("/app-manifests/{CODE}/conversions");
    adding::mount(tls, "POST", &conversions, answer).await;
    let api = Api::with_base(tls.url("/"), adding::no_wait);
    let client = tls.trusting(openrunner_protocol::http::client_builder());
    (TempDir::new().unwrap(), api, client.build().unwrap())
}

fn registered_app() -> ResponseTemplate {
    ResponseTemplate::new(201).set_body_json(registered(&new_pem()))
}

/// Runs the command for the server while `browse` plays the admin. The
/// command ends only with an answer of GitHub to its form, so `browse` must
/// bring one.
async fn command<T>(
    (data, api, client): &(TempDir, Api, Client),
    browse: impl AsyncFnOnce(Browser) -> T,
) -> (bool, Admin, T) {
    let apps = AppStore::new(data.path());
    let admin = Admin::default();
    let mut terminal = admin.clone();
    let browsing = async {
        let mut tries = 0;
        let start = loop {
            if let Some(start) = admin.start() {
                break start;
            }
            tries += 1;
            assert!(tries < 500, "the command wrote no address");
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let client = Client::builder().no_proxy().build().unwrap();
        browse(Browser { client, start }).await
    };
    let running = async {
        let command = connect(api, client, &apps, "Example-Host", &mut terminal);
        tokio::join!(command, browsing)
    };
    let (connected, browsed) = LocalSet::new().run_until(running).await;
    (connected.unwrap(), admin, browsed)
}

/// GitHub answers the code with the App and its key (201).
#[tokio::test(flavor = "current_thread")]
async fn the_command_keeps_the_app_that_github_sent_the_browser_back_with() {
    let tls = TlsMock::start().await;
    let github = server(&tls, registered_app()).await;

    let (connected, admin, (origin, page)) = command(&github, async |browser| {
        let response = browser.client.get(&browser.start).send().await.unwrap();
        // The address of the page holds a secret, and the form goes to
        // GitHub: neither may reach another site or a later reader.
        let headers = response.headers().clone();
        let policy = headers["content-security-policy"].to_str().unwrap();
        assert!(policy.contains("form-action https://github.com"));
        assert!(policy.contains("default-src 'none'"), "{policy}");
        assert_eq!(headers["referrer-policy"], "no-referrer");
        assert_eq!(headers["cache-control"], "no-store");
        let page = response.text().await.unwrap();
        let (_, manifest) = page.split_once("name=\"manifest\" value=\"").unwrap();
        let manifest = manifest.split_once('"').unwrap().0.replace("&quot;", "\"");
        let manifest: Value = serde_json::from_str(&manifest).unwrap();
        let back = format!("{}/github-app/created", browser.origin());
        assert_eq!(manifest["redirect_url"], Value::String(back));
        let name = manifest["name"].as_str().unwrap();
        assert!(name.starts_with("openrunner-examplehost-"), "{name}");

        let (status, style) = shown(browser.get("/github-app/page.css")).await;
        assert_eq!(status, 200);
        assert!(style.contains("font"), "{style}");

        let state = browser.state().await;
        let answer = shown(browser.get(&Browser::created(CODE, &state))).await;
        // The page that tells the end asks for its style after the command
        // has its answer.
        let (status, style) = shown(browser.get("/github-app/page.css")).await;
        assert_eq!(status, 200);
        assert!(style.contains("font"), "{style}");
        (browser.origin().to_owned(), answer)
    })
    .await;

    assert!(connected);
    assert_eq!(page.0, 200);
    assert!(page.1.contains(INSTALL), "{}", page.1);
    assert!(!page.1.contains(CODE));
    assert_eq!(
        AppStore::new(github.0.path()).app().unwrap(),
        Some(example_app())
    );
    assert_eq!(admin.errors(), Vec::<String>::new());
    let output = admin.output.borrow().clone();
    assert!(output.contains(INSTALL), "{output}");
    assert!(!output.contains(CODE));
    // The address of this host, and the tunnel that brings its port to the
    // computer of the admin.
    let port = origin.strip_prefix("http://127.0.0.1:").unwrap();
    let tunnel = format!("ssh -L {port}:127.0.0.1:{port} SERVER");
    assert!(output.contains(&tunnel), "{output}");
    assert_eq!(
        adding::calls(&tls).await,
        [format!("POST /app-manifests/{CODE}/conversions")]
    );
    // The command took its answer and listens no more.
    let late = Client::builder().no_proxy().build().unwrap();
    assert!(late.get(format!("{origin}/")).send().await.is_err());
}

/// Each of these comes from another program of the host or from a page of
/// another site that found the port. None may spend a code, read the form
/// or end the wait of the admin.
#[tokio::test(flavor = "current_thread")]
async fn a_request_that_is_not_the_answer_to_the_form_changes_nothing() {
    let tls = TlsMock::start().await;
    let github = server(&tls, registered_app()).await;

    let (connected, admin, ()) = command(&github, async |browser| {
        let state = browser.state().await;
        let right = Browser::created(CODE, &state);
        let long = "a".repeat(129);
        let paths = [
            "/".to_owned(),
            "/github-app/start/".to_owned(),
            "/github-app/start/x".to_owned(),
            format!("/github-app/start/{state}"),
            "/github-app/created".to_owned(),
            format!("/github-app/created?code={CODE}"),
            format!("/github-app/created?state={state}"),
            Browser::created(CODE, "wrong"),
            Browser::created(CODE, &state[..42]),
            Browser::created(&long, &state),
            Browser::created("..%2F..%2Fuser", &state),
            format!("{right}&state={state}"),
        ];
        for path in paths {
            let (status, page) = shown(browser.get(&path)).await;
            assert_eq!(status, 404, "{path}");
            assert!(!page.contains(&state), "{path}");
        }
        let port = browser.host().strip_prefix("127.0.0.1").unwrap();
        let hosts = [
            "attacker.example".to_owned(),
            format!("attacker.example{port}"),
            format!("localhost.attacker.example{port}"),
            "127.0.0.1".to_owned(),
            "127.0.0.1:1".to_owned(),
        ];
        let start = browser.start.strip_prefix(browser.origin()).unwrap();
        for host in hosts {
            for path in [start, right.as_str()] {
                let named = browser.get(path).header(header::HOST, &host);
                let (status, page) = shown(named).await;
                assert_eq!(status, 404, "{host} {path}");
                assert!(!page.contains(&state), "{host} {path}");
            }
        }
        let url = format!("{}{right}", browser.origin());
        for posted in [browser.client.post(&url), browser.client.put(&url)] {
            assert_eq!(shown(posted).await.0, 404);
        }
        assert_eq!(adding::calls(&tls).await, Vec::<String>::new());
        assert_eq!(fs::read_dir(github.0.path()).unwrap().count(), 0);

        // The other name of this host, and the answer that is still good.
        let local = format!("localhost{port}");
        let named = browser.get(start).header(header::HOST, &local);
        assert_eq!(shown(named).await.0, 200);
        assert_eq!(shown(browser.get(&right)).await.0, 200);
        assert_eq!(shown(browser.get("/github-app/page.css")).await.0, 200);
    })
    .await;

    assert!(connected);
    assert_eq!(admin.errors(), Vec::<String>::new());
    assert_eq!(
        adding::calls(&tls).await,
        [format!("POST /app-manifests/{CODE}/conversions")]
    );
}

/// GitHub has the App in the account before it gives the code, so a failed
/// exchange leaves an App there that only its owner can delete.
#[tokio::test(flavor = "current_thread")]
async fn a_refused_code_keeps_no_app_and_names_the_one_at_github() {
    // An answer that repeats the code and tries to write on the terminal.
    let body = format!("no: {CODE}\n\u{1b}[2J");
    let refused = |status| ResponseTemplate::new(status).set_body_string(body.clone());
    let no_key = ResponseTemplate::new(201).set_body_json(registered("no key"));
    for answer in [refused(404), refused(500), no_key] {
        let tls = TlsMock::start().await;
        let github = server(&tls, answer).await;

        let (connected, admin, page) = command(&github, async |browser| {
            let state = browser.state().await;
            let page = shown(browser.get(&Browser::created(CODE, &state))).await;
            let (status, _) = shown(browser.get("/github-app/page.css")).await;
            assert_eq!(status, 200);
            page
        })
        .await;

        assert!(!connected);
        assert_eq!(page.0, 502);
        assert!(!page.1.contains(CODE), "{}", page.1);
        let errors = admin.errors();
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(errors[0].starts_with("The GitHub App was not connected: "));
        assert_eq!(errors[1], APP_LEFT);
        assert!(!errors[0].contains(char::is_control));
        assert!(!format!("{errors:?} {}", admin.output.borrow()).contains(CODE));
        assert_eq!(fs::read_dir(github.0.path()).unwrap().count(), 0);
    }
}

/// The command for a server that can keep no App: it must write no address,
/// since GitHub registers the App before the server can refuse it.
async fn refused_at_once(github: &(TempDir, Api, Client), data: &Path) -> Admin {
    let apps = AppStore::new(data);
    let admin = Admin::default();
    let mut terminal = admin.clone();
    let (_, api, client) = github;
    let command = connect(api, client, &apps, "example-host", &mut terminal);
    let connected = LocalSet::new().run_until(command).await;
    assert!(!connected.unwrap());
    assert_eq!(admin.output.borrow().as_str(), "");
    admin
}

/// A second App would take the place of the key that the registrations of
/// the first one need.
#[tokio::test(flavor = "current_thread")]
async fn a_server_with_an_app_gets_no_address() {
    let tls = TlsMock::start().await;
    let github = server(&tls, registered_app()).await;
    connect_example(github.0.path());
    let file = github.0.path().join("github-app.json");
    let before = fs::read(&file).unwrap();

    let admin = refused_at_once(&github, github.0.path()).await;

    assert_eq!(admin.errors(), [TAKEN]);
    assert_eq!(fs::read(&file).unwrap(), before);
    assert_eq!(adding::calls(&tls).await, Vec::<String>::new());
}

#[tokio::test(flavor = "current_thread")]
async fn a_server_without_its_data_directory_gets_no_address() {
    let tls = TlsMock::start().await;
    let github = server(&tls, registered_app()).await;
    let missing = github.0.path().join("missing");

    let admin = refused_at_once(&github, &missing).await;

    let errors = admin.errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].starts_with("This server cannot keep a GitHub App: "));
    assert!(!missing.exists());
    assert_eq!(adding::calls(&tls).await, Vec::<String>::new());
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn a_data_directory_that_takes_no_file_gets_no_address() {
    use std::os::unix::fs::PermissionsExt as _;

    // Root writes to every directory.
    if rustix::process::geteuid().is_root() {
        return;
    }
    let tls = TlsMock::start().await;
    let github = server(&tls, registered_app()).await;
    let closed = github.0.path().join("closed");
    fs::create_dir(&closed).unwrap();
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o500)).unwrap();

    let admin = refused_at_once(&github, &closed).await;

    let errors = admin.errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].starts_with("This server cannot keep a GitHub App: "));
    assert_eq!(fs::read_dir(&closed).unwrap().count(), 0);
    assert_eq!(adding::calls(&tls).await, Vec::<String>::new());
}

/// GitHub takes a code for one hour, so a command that waits longer could
/// keep no App.
#[tokio::test(flavor = "current_thread")]
async fn the_command_ends_without_an_app_after_one_hour() {
    let tls = TlsMock::start().await;
    let (data, api, client) = server(&tls, registered_app()).await;
    let apps = AppStore::new(data.path());
    let admin = Admin::default();
    let mut terminal = admin.clone();
    tokio::time::pause();
    let before = tokio::time::Instant::now();

    let command = connect(&api, &client, &apps, "example-host", &mut terminal);
    let connected = LocalSet::new().run_until(command).await;

    assert!(!connected.unwrap());
    let waited = before.elapsed();
    assert!(waited >= STATE_LIFE && waited < STATE_LIFE + Duration::from_secs(1));
    assert_eq!(admin.errors(), [NOT_CONNECTED, APP_LEFT]);
    assert!(admin.start().is_some());
    assert_eq!(fs::read_dir(data.path()).unwrap().count(), 0);
    tokio::time::resume();
    assert_eq!(adding::calls(&tls).await, Vec::<String>::new());
}
