use std::fs;
use std::net::SocketAddr;
use std::path::Path;
use std::time::SystemTime;

use reqwest::{Client, RequestBuilder};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::LocalSet;

use super::*;
use crate::access::tests::{PASSWORD, USER, settings};
use crate::config::Config;
use crate::github_app::tests::connect_example;
use crate::history::tests::{empty_record, started};
use crate::history::{History, Limits, Recorder, Verdict};
use crate::job::{Canceller, Stop};
use crate::listener::tests::hosting;
use crate::live::{Link, Live};
use crate::operation::tests::offline;
use crate::password::tests::Console;
use crate::restart::{Restarter, StartCheck};
use crate::settings::tests::store;
use crate::setup::JobSettings;
use crate::setup::tests::settings as job_settings;
use crate::token::TokenHash;
use crate::token::tests::TOKEN as MCP_TOKEN;
use crate::updates::Updates;
use crate::updates::tests::{NEW, find, updates};

#[path = "web_tests_mcp.rs"]
mod mcp;

const URL: &str = "https://runner.example.com";
const SESSION: &str = "/api/session";
const RESTART: &str = "/api/restart";
const SETTINGS: &str = "/api/settings";
const OPERATION: &str = "/api/operation";
const ADD: &str = "/api/registrations/add";
const REMOVE: &str = "/api/registrations/remove";
const UPDATE: &str = "/api/update";
const CONNECT: &str = "/api/github-app/connect";
const CREATED: &str = "/api/github-app/created";
/// A code as GitHub gives one for a registered App.
const CODE: &str = "0123456789abcdef0123456789abcdef01234567";
const TOKEN: &str = "registration-value-for-tests";
const STEP: &str = "8d9e0f1a-2b3c-4d4e-8f5a-6b7c8d9e0f1a";
/// The config file in the directory of the process.
const CONFIG: &str = "config.toml";

/// The settings of a web interface with an MCP server and [`URL`] as its
/// address outside of the host.
fn config() -> Config {
    Config {
        mcp_token_hash: Some(TokenHash::of(MCP_TOKEN)),
        ..settings(Some(URL))
    }
}

/// A served web interface with the settings of [`config`].
struct Server {
    address: SocketAddr,
    client: Client,
    history: History,
    live: Rc<Live>,
    /// Whether a restart of the process was requested.
    requested: watch::Receiver<bool>,
    terminal: Rc<RefCell<Console>>,
    updates: Rc<Updates>,
    /// The directory of the process.
    root: TempDir,
}

impl Server {
    /// Runs `work` while the server answers, which must report no failure
    /// that `work` has not taken from the terminal.
    async fn run<T>(work: impl AsyncFnOnce(Self) -> T) -> T {
        Self::run_with(true, work).await
    }

    /// As [`Self::run`], for a process that restarts only if `can_restart`.
    async fn run_with<T>(can_restart: bool, work: impl AsyncFnOnce(Self) -> T) -> T {
        Self::run_as(&config(), can_restart, work).await
    }

    /// As [`Self::run_with`], for a process with `config`.
    async fn run_as<T>(config: &Config, can_restart: bool, work: impl AsyncFnOnce(Self) -> T) -> T {
        let terminal = Rc::new(RefCell::new(Console::default()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = TempDir::new().unwrap();
        let jobs = JobSettings {
            history: History::new(root.path().join("history"), Limits::default(), true),
            ..job_settings(root.path())
        };
        let (request, requested) = watch::channel(false);
        let check = StartCheck::new(&root.path().join(CONFIG), false, config, &[]);
        let restarter = Restarter::new(can_restart.then_some(check), request);
        let store = Rc::new(store(&root.path().join(CONFIG), config));
        let updates = updates(root.path(), Rc::clone(&store), Client::new());
        // Nobody carries the operations out, so a started one goes on.
        let (operations, _worker) = offline(root.path(), Rc::clone(&store), Rc::clone(&updates));
        let server = Self {
            address: listener.local_addr().unwrap(),
            client: Client::builder().no_proxy().build().unwrap(),
            history: jobs.history.clone(),
            live: Rc::clone(&jobs.live),
            requested,
            terminal: Rc::clone(&terminal),
            updates,
            root,
        };
        let now = SystemTime::UNIX_EPOCH;
        let manager = Manager::new(&hosting(jobs), now, restarter, store, operations);
        let manager = Rc::new(manager);
        let access = Rc::new(Access::new(config));
        let (_stop, shutdown) = watch::channel(false);
        let local = LocalSet::new();
        let done = local
            .run_until(async {
                tokio::select! {
                    ended = serve(listener, access, manager, shutdown, &terminal) => {
                        panic!("the server ended: {ended:?}")
                    }
                    done = work(server) => done,
                }
            })
            .await;
        assert_eq!(terminal.borrow().errors, Vec::<String>::new());
        done
    }

    fn own_origin(&self) -> String {
        format!("http://{}", self.address)
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.own_origin()))
    }

    fn post(&self, path: &str) -> RequestBuilder {
        self.request(Method::POST, path)
            .header(header::ORIGIN, self.own_origin())
    }

    fn login(&self, password: &str) -> RequestBuilder {
        let body = json!({ "user": USER, "password": password });
        self.post(LOGIN)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
    }

    /// The cookie of a new session, as `name=value`.
    async fn cookie(&self) -> String {
        let (status, headers, _) = send(self.login(PASSWORD)).await;
        assert_eq!(status, 200);
        let cookie = headers[header::SET_COOKIE].to_str().unwrap();
        cookie.split(';').next().unwrap().to_owned()
    }

    async fn session(&self, cookie: &str) -> (u16, Value) {
        self.get(SESSION, cookie).await
    }

    async fn get(&self, path: &str, cookie: &str) -> (u16, Value) {
        let request = self.request(Method::GET, path);
        let (status, _, body) = send(request.header(header::COOKIE, cookie)).await;
        (status, body)
    }

    /// Puts an ended job in the history whose step [`STEP`] has a log and a
    /// summary, and returns its id.
    async fn ended_job(&self) -> String {
        let recorder = started(&self.history, empty_record()).await;
        let ended = recorder.finish(Verdict::Success, SystemTime::now()).await;
        assert!(ended.is_none(), "{ended:?}");
        let dir = recorder.dir();
        fs::write(dir.join(format!("{STEP}.1")), "one\n").unwrap();
        fs::write(dir.join(format!("{STEP}.summary")), "<b>two</b>").unwrap();
        dir.file_name().unwrap().to_str().unwrap().to_owned()
    }

    /// A running job, the path that cancels it, and what the job is told.
    async fn running_job(&self) -> (Rc<Recorder>, String, watch::Receiver<Stop>) {
        let canceller = Canceller::new(|_| Duration::from_secs(60));
        let told = canceller.subscribe();
        let recorder = self.history.start(empty_record(), canceller).await.unwrap();
        let id = recorder.dir().file_name().unwrap().to_str().unwrap();
        let path = format!("/api/jobs/{id}/cancel");
        (recorder, path, told)
    }

    /// Asks for `settings` on the content of the file with `revision`.
    fn change(&self, revision: &Value, settings: &Value) -> RequestBuilder {
        let body = json!({ "revision": revision, "settings": settings });
        self.request(Method::PUT, SETTINGS)
            .header(header::ORIGIN, self.own_origin())
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
    }

    /// Posts `body` to `path` from the page.
    fn ask(&self, path: &str, body: &Value) -> RequestBuilder {
        self.post(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
    }

    /// Makes the directory for new versions, and [`NEW`] known.
    fn make_updatable(&self) {
        fs::create_dir(self.root.path().join("versions")).unwrap();
        find(&self.updates, NEW);
    }

    /// The operation the admin sees.
    async fn operation(&self, cookie: &str) -> Value {
        let (status, mut body) = self.get(OPERATION, cookie).await;
        assert_eq!(status, 200);
        body["operation"].take()
    }

    fn prefer(&self, body: &str) -> RequestBuilder {
        self.post(PREFERENCES)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_owned())
    }

    /// The page for a browser with these headers.
    async fn page(&self, headers: &[(HeaderName, &str)]) -> String {
        let mut request = self.request(Method::GET, "/");
        for (name, value) in headers {
            request = request.header(name, *value);
        }
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), 200);
        response.text().await.unwrap()
    }
}

async fn send(request: RequestBuilder) -> (u16, HeaderMap, Value) {
    let response = request.send().await.unwrap();
    let (status, headers) = (response.status().as_u16(), response.headers().clone());
    let body = response.bytes().await.unwrap();
    (status, headers, serde_json::from_slice(&body).unwrap())
}

/// The status and the code of the refusal of `request`, which opens no
/// session.
async fn refusal(request: RequestBuilder) -> (u16, String) {
    let (status, headers, body) = send(request).await;
    assert!(!headers.contains_key(header::SET_COOKIE));
    (status, body["error"].as_str().unwrap().to_owned())
}

fn refused_with(status: u16, code: &str) -> (u16, String) {
    (status, code.to_owned())
}

#[tokio::test(flavor = "current_thread")]
async fn a_right_login_opens_a_session_until_the_logout() {
    Server::run(async |server| {
        let (status, headers, body) = send(server.login(PASSWORD)).await;
        assert_eq!((status, body), (200, json!({ "user": USER })));
        let cookie = headers[header::SET_COOKIE].to_str().unwrap().to_owned();
        let mut parts: Vec<&str> = cookie.split("; ").collect();
        let pair = parts.remove(0);
        assert!(pair.starts_with("__Host-openrunner="), "{pair}");
        parts.sort_unstable();
        // Seven days.
        let attributes = [
            "HttpOnly",
            "Max-Age=604800",
            "Path=/",
            "SameSite=Strict",
            "Secure",
        ];
        assert_eq!(parts, attributes);

        let kept = format!("theme=dark; {pair}");
        assert_eq!(server.session(&kept).await, (200, json!({ "user": USER })));
        let (status, headers, _) = send(server.post(LOGOUT).header(header::COOKIE, pair)).await;
        assert_eq!(status, 200);
        let ended = headers[header::SET_COOKIE].to_str().unwrap();
        assert!(ended.starts_with("__Host-openrunner=;"), "{ended}");
        assert!(ended.contains("Max-Age=0;"), "{ended}");
        assert_eq!(server.session(pair).await.0, 401);
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_look_at_the_session_renews_its_cookie() {
    Server::run(async |server| {
        let pair = server.cookie().await;
        let request = server.request(Method::GET, SESSION);
        let (_, headers, _) = send(request.header(header::COOKIE, &pair)).await;
        let renewed = headers[header::SET_COOKIE].to_str().unwrap();
        assert!(renewed.starts_with(&format!("{pair};")), "{renewed}");
        assert!(renewed.contains("Max-Age=604800"), "{renewed}");
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_request_without_an_open_session_is_signed_out() {
    Server::run(async |server| {
        let request = server.request(Method::GET, SESSION);
        assert_eq!(refusal(request).await, refused_with(401, "signed_out"));
        for cookie in [
            "__Host-openrunner=",
            "__Host-openrunner=guess",
            "openrunner=x",
        ] {
            assert_eq!(server.session(cookie).await.0, 401, "{cookie}");
        }
        let (status, headers, body) = send(server.login("wrong password here")).await;
        assert_eq!((status, body), (401, json!({ "error": "wrong_login" })));
        assert!(!headers.contains_key(header::SET_COOKIE));
    })
    .await;
}

/// A name that was pointed at the loopback address reaches the server with
/// its own `Host`.
#[tokio::test(flavor = "current_thread")]
async fn a_request_under_another_name_is_refused() {
    Server::run(async |server| {
        let pair = server.cookie().await;
        let with_host = |host: &str| {
            server
                .request(Method::GET, SESSION)
                .header(header::COOKIE, &pair)
                .header(header::HOST, host)
        };
        for host in [
            "attacker.example",
            "attacker.example:8090",
            "localhost.attacker.example",
            "127.0.0.1.attacker.example",
            "localhost@attacker.example",
            "attacker@localhost",
            "192.0.2.1",
            "0.0.0.0",
            "runner.example.com.attacker.example",
            "runner.example.com:8443",
            "localhost",
            "127.0.0.1",
            "localhost:9",
            "[::1]:9",
        ] {
            let refused = refusal(with_host(host)).await;
            assert_eq!(refused, refused_with(403, "unknown_host"), "{host}");
        }
        let localhost = format!("localhost:{}", server.address.port());
        for host in [
            localhost.as_str(),
            "runner.example.com",
            "Runner.Example.com",
        ] {
            assert_eq!(send(with_host(host)).await.0, 200, "{host}");
        }
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_change_that_another_page_asks_for_is_refused_and_not_made() {
    Server::run(async |server| {
        let pair = server.cookie().await;
        let logout = || {
            server
                .request(Method::POST, LOGOUT)
                .header(header::COOKIE, &pair)
        };
        let wrong_origin = refused_with(403, "wrong_origin");
        assert_eq!(refusal(logout()).await, wrong_origin);
        let other_port = format!("http://127.0.0.1:{}", server.address.port() ^ 1);
        for origin in [
            "null",
            "https://attacker.example",
            "http://runner.example.com",
            "https://runner.example.com.attacker.example",
            other_port.as_str(),
        ] {
            let refused = refusal(logout().header(header::ORIGIN, origin)).await;
            assert_eq!(refused, wrong_origin, "{origin}");
        }
        assert_eq!(server.session(&pair).await.0, 200);

        // The page of the outside address, through a proxy that sends its
        // own name for the server.
        assert_eq!(send(logout().header(header::ORIGIN, URL)).await.0, 200);
        assert_eq!(server.session(&pair).await.0, 401);
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_login_that_is_no_small_json_object_is_refused() {
    Server::run(async |server| {
        let login = |kind: &str, body: String| {
            server
                .post(LOGIN)
                .header(header::CONTENT_TYPE, kind)
                .body(body)
        };
        let json_kind = "application/json; charset=utf-8";
        let right = json!({ "user": USER, "password": PASSWORD }).to_string();
        assert_eq!(send(login(json_kind, right.clone())).await.0, 200);
        // A form of another page can send these kinds without a question.
        for kind in ["text/plain", "application/x-www-form-urlencoded", ""] {
            let refused = refusal(login(kind, right.clone())).await;
            assert_eq!(refused, refused_with(415, "not_json"), "{kind}");
        }
        for body in [
            "",
            "{",
            "[]",
            "{\"user\":\"admin\"}",
            "{\"user\":1,\"password\":2}",
        ] {
            let refused = refusal(login(json_kind, body.to_owned())).await;
            assert_eq!(refused, refused_with(400, "bad_request"), "{body}");
        }
        let long = json!({ "user": USER, "password": "x".repeat(64 * 1024) }).to_string();
        assert_eq!(
            refusal(login(json_kind, long)).await,
            refused_with(413, "too_large")
        );
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn another_method_or_path_is_refused() {
    Server::run(async |server| {
        for (method, path, allowed) in [
            (Method::GET, LOGIN, "POST"),
            (Method::GET, LOGOUT, "POST"),
            (Method::DELETE, SESSION, "GET"),
            (Method::POST, SETTINGS, "GET, PUT"),
            (Method::POST, OPERATION, "GET"),
            (Method::GET, ADD, "POST"),
            (Method::DELETE, REMOVE, "POST"),
            (Method::GET, UPDATE, "POST"),
        ] {
            let request = server
                .request(method, path)
                .header(header::ORIGIN, server.own_origin());
            let (status, headers, _) = send(request).await;
            assert_eq!(
                (status, &headers[header::ALLOW]),
                (405, &HeaderValue::from_static(allowed))
            );
        }
        for path in [
            "/index.html",
            "/../Cargo.toml",
            "/api/jobs/x/logs",
            "/api",
            "/api/login/",
            "/api/../api/session2",
            "/metrics",
        ] {
            let refused = refusal(server.request(Method::GET, path)).await;
            assert_eq!(refused, refused_with(404, "not_found"), "{path}");
        }
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn every_answer_keeps_browsers_from_storing_or_framing_it() {
    Server::run(async |server| {
        for request in [
            server.login(PASSWORD),
            server.request(Method::GET, SESSION),
            server.request(Method::GET, "/missing"),
        ] {
            let (_, headers, _) = send(request).await;
            assert_eq!(headers[header::CACHE_CONTROL], "no-store");
            assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
            assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
            assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
            let policy = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
            assert!(policy.contains("default-src 'none'"), "{policy}");
            assert!(policy.contains("frame-ancestors 'none'"), "{policy}");
            // No script of a job runs, even when one gets into the page.
            assert!(policy.contains("script-src 'self';"), "{policy}");
            assert!(!policy.contains("unsafe"), "{policy}");
            // The one form of the page registers the GitHub App.
            assert!(
                policy.ends_with("form-action https://github.com"),
                "{policy}"
            );
        }
    })
    .await;
}

/// Everything about the jobs and the process is only for the admin.
#[tokio::test(flavor = "current_thread")]
async fn every_path_with_data_needs_an_open_session() {
    Server::run(async |server| {
        let job = server.ended_job().await;
        let pair = server.cookie().await;
        for path in [
            SESSION.to_owned(),
            "/api/status".to_owned(),
            SETTINGS.to_owned(),
            OPERATION.to_owned(),
            "/api/jobs".to_owned(),
            format!("/api/jobs/{job}"),
            format!("/api/jobs/{job}/logs/{STEP}"),
            format!("/api/jobs/{job}/summaries/{STEP}"),
        ] {
            let refused = refusal(server.request(Method::GET, &path)).await;
            assert_eq!(refused, refused_with(401, "signed_out"), "{path}");
            assert_eq!(server.get(&path, &pair).await.0, 200, "{path}");
        }
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn every_path_that_changes_something_needs_its_own_page() {
    Server::run(async |server| {
        let pair = server.cookie().await;
        let (_job, cancel, told) = server.running_job().await;
        server.make_updatable();
        let (_, shown) = server.get(SETTINGS, &pair).await;
        let change = json!({ "revision": shown["revision"], "settings": { "label": "x" } });
        for (method, path, body) in [
            (
                Method::POST,
                LOGIN,
                json!({ "user": USER, "password": PASSWORD }),
            ),
            (Method::POST, LOGOUT, json!({})),
            (Method::POST, PREFERENCES, json!({ "theme": "dark" })),
            (Method::POST, cancel.as_str(), json!({})),
            (Method::POST, RESTART, json!({})),
            (Method::POST, UPDATE, json!({})),
            (Method::PUT, SETTINGS, change),
            (Method::POST, ADD, addition()),
            (
                Method::POST,
                REMOVE,
                json!({ "registration": "repo-a", "local": true }),
            ),
            (Method::POST, CONNECT, json!({})),
            (Method::POST, CREATED, json!({ "code": CODE, "state": "x" })),
        ] {
            for origin in [None, Some("https://attacker.example")] {
                let mut request = server
                    .request(method.clone(), path)
                    .header(header::COOKIE, &pair)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(body.to_string());
                if let Some(origin) = origin {
                    request = request.header(header::ORIGIN, origin);
                }
                let (status, headers, body) = send(request).await;
                let refused = (status, &body["error"]);
                assert_eq!(refused, (403, &json!("wrong_origin")), "{path}");
                assert!(!headers.contains_key(header::SET_COOKIE), "{path}");
            }
        }
        assert_eq!(server.session(&pair).await.0, 200);
        assert_eq!(*told.borrow(), Stop::Run);
        assert!(!*server.requested.borrow());
        assert!(!server.root.path().join(CONFIG).exists());
        assert_eq!(server.operation(&pair).await, Value::Null);
    })
    .await;
}

/// The body of a request for a new registration.
fn addition() -> Value {
    json!({ "url": "https://github.com/example-owner/example-repo", "token": TOKEN, "name": "repo-a" })
}

#[tokio::test(flavor = "current_thread")]
async fn only_the_admin_adds_and_removes_a_registration() {
    Server::run(async |server| {
        let pair = server.cookie().await;
        let kept = server.root.path().join("registrations/kept");
        fs::create_dir_all(&kept).unwrap();
        let local = json!({ "registration": "kept", "local": true });
        for (path, body) in [(ADD, addition()), (REMOVE, local.clone())] {
            let refused = refusal(server.ask(path, &body)).await;
            assert_eq!(refused, refused_with(401, "signed_out"), "{path}");
            assert_eq!(server.get(path, &pair).await.0, 405, "{path}");
        }
        assert_eq!(server.operation(&pair).await, Value::Null);

        // The answer does not wait for the end of the operation.
        let ask = |path: &str, body: &Value| server.ask(path, body).header(header::COOKIE, &pair);
        let (status, _, answer) = send(ask(ADD, &addition())).await;
        let running = json!({
            "id": 1,
            "kind": "add",
            "name": "repo-a",
            "state": "running",
            "code": null,
            "on_github": null,
        });
        assert_eq!((status, &answer["operation"]), (200, &running));
        for (path, body) in [(ADD, addition()), (REMOVE, local)] {
            let refused = refusal(ask(path, &body)).await;
            assert_eq!(refused, refused_with(409, "operation_runs"), "{path}");
        }
        assert_eq!(server.operation(&pair).await, running);
        assert!(kept.exists());
    })
    .await;
}

/// The page gets the form that registers a GitHub App, and GitHub sends the
/// browser back to this page with a code and the secret of the form.
#[tokio::test(flavor = "current_thread")]
async fn only_the_admin_connects_a_github_app_and_only_with_the_answer_to_its_form() {
    Server::run(async |server| {
        let pair = server.cookie().await;
        let answer = |state: &str| json!({ "code": CODE, "state": state });
        for (path, body) in [(CONNECT, json!({})), (CREATED, answer("x"))] {
            let refused = refusal(server.ask(path, &body)).await;
            assert_eq!(refused, refused_with(401, "signed_out"), "{path}");
            assert_eq!(server.get(path, &pair).await.0, 405, "{path}");
        }
        let (_, status) = server.get("/api/status", &pair).await;
        assert_eq!(status["github_app"], json!({ "state": "none" }));

        let ask = |path: &str, body: &Value| server.ask(path, body).header(header::COOKIE, &pair);
        let form = async || {
            let (status, _, form) = send(ask(CONNECT, &json!({}))).await;
            assert_eq!(status, 200);
            let action = form["action"].as_str().unwrap();
            let (to, state) = action.split_once("?state=").unwrap();
            assert_eq!(to, "https://github.com/settings/apps/new");
            let manifest: Value = serde_json::from_str(form["manifest"].as_str().unwrap()).unwrap();
            let back = format!("{}/", server.own_origin());
            assert_eq!(manifest["redirect_url"], json!(back));
            state.to_owned()
        };
        let old = form().await;
        let state = form().await;
        for (body, refused) in [
            (answer("a-wrong-state"), refused_with(403, "wrong_state")),
            // The form before the last one is out no more.
            (answer(&old), refused_with(403, "wrong_state")),
            (json!({ "code": CODE }), refused_with(400, "bad_request")),
        ] {
            assert_eq!(refusal(ask(CREATED, &body)).await, refused, "{body}");
        }
        assert_eq!(server.operation(&pair).await, Value::Null);

        // A wrong answer does not end the form of the admin.
        let (status, _, started) = send(ask(CREATED, &answer(&state))).await;
        let running = json!({
            "id": 1,
            "kind": "connect",
            "name": "github-app",
            "state": "running",
            "code": null,
            "on_github": null,
        });
        assert_eq!((status, &started["operation"]), (200, &running));
        assert!(!started.to_string().contains(CODE), "{started}");
        // The form is good for one answer that starts the connection.
        let again = refusal(ask(CREATED, &answer(&state))).await;
        assert_eq!(again, refused_with(403, "wrong_state"));
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_server_with_a_github_app_shows_it_and_gives_out_no_form() {
    Server::run(async |server| {
        connect_example(server.root.path());
        let pair = server.cookie().await;
        let (_, status) = server.get("/api/status", &pair).await;
        let connected = json!({
            "state": "connected",
            "slug": "example-app",
            "owner": "example-owner",
            "install": "https://github.com/apps/example-app/installations/new",
        });
        assert_eq!(status["github_app"], connected);
        let key = fs::read_to_string(server.root.path().join("github-app.json")).unwrap();
        let key: Value = serde_json::from_str(&key).unwrap();
        let line = key["pem"].as_str().unwrap().lines().nth(1).unwrap();
        assert!(!status.to_string().contains(line), "{status}");

        let ask = server
            .ask(CONNECT, &json!({}))
            .header(header::COOKIE, &pair);
        assert_eq!(refusal(ask).await, refused_with(409, "app_connected"));
    })
    .await;
}

/// The body holds a token, so no answer may repeat it.
#[tokio::test(flavor = "current_thread")]
async fn a_wrong_request_about_a_registration_is_refused_without_its_text() {
    Server::run(async |server| {
        let pair = server.cookie().await;
        let with = |key: &str, value: Value| {
            let mut body = addition();
            body[key] = value;
            body
        };
        for (path, body, status, code) in [
            (ADD, json!({ "token": TOKEN }), 400, "bad_request"),
            (ADD, with("url", json!(1)), 400, "bad_request"),
            (ADD, with(TOKEN, json!(true)), 400, "bad_request"),
            (ADD, with("replace", json!(TOKEN)), 400, "bad_request"),
            (ADD, with("pat", json!(TOKEN)), 422, "one_token"),
            (ADD, with("token", json!("")), 422, "one_token"),
            (
                ADD,
                with("labels", json!("x".repeat(257))),
                422,
                "long_label",
            ),
            (REMOVE, json!({ "token": TOKEN }), 400, "bad_request"),
            (
                REMOVE,
                json!({ "registration": "../a", "token": TOKEN }),
                404,
                "unknown_registration",
            ),
        ] {
            let request = server.ask(path, &body).header(header::COOKIE, &pair);
            let (got, _, answer) = send(request).await;
            assert_eq!((got, answer), (status, json!({ "error": code })), "{body}");
        }
        let form = server
            .post(ADD)
            .header(header::COOKIE, &pair)
            .header(header::CONTENT_TYPE, "text/plain")
            .body(addition().to_string());
        assert_eq!(refusal(form).await, refused_with(415, "not_json"));
        assert_eq!(server.operation(&pair).await, Value::Null);
    })
    .await;
}

/// The process would end in the middle of it.
#[tokio::test(flavor = "current_thread")]
async fn no_operation_starts_before_a_restart() {
    Server::run(async |server| {
        let pair = server.cookie().await;
        let kept = server.root.path().join("registrations/kept");
        fs::create_dir_all(&kept).unwrap();
        server.make_updatable();
        let restart = server.post(RESTART).header(header::COOKIE, &pair);
        assert_eq!(send(restart).await.0, 200);
        let local = json!({ "registration": "kept", "local": true });
        for (path, body) in [(ADD, addition()), (REMOVE, local), (UPDATE, json!({}))] {
            let request = server.ask(path, &body).header(header::COOKIE, &pair);
            let refused = refusal(request).await;
            assert_eq!(refused, refused_with(409, "restarting"), "{path}");
        }
        assert_eq!(server.operation(&pair).await, Value::Null);
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn only_the_admin_installs_a_new_version_and_only_the_one_that_was_found() {
    Server::run(async |server| {
        let pair = server.cookie().await;
        let known = async || {
            let (_, status) = server.get("/api/status", &pair).await;
            (status["new_version"].clone(), status["can_update"].clone())
        };
        let hostile = json!({ "version": "0.0.1", "url": "https://attacker.example" });
        let ask = || server.ask(UPDATE, &hostile).header(header::COOKIE, &pair);
        assert_eq!(known().await, (Value::Null, json!(false)));
        let refused = refusal(ask()).await;
        assert_eq!(refused, refused_with(409, "cannot_install"));

        fs::create_dir(server.root.path().join("versions")).unwrap();
        assert_eq!(known().await, (Value::Null, json!(true)));
        let refused = refusal(ask()).await;
        assert_eq!(refused, refused_with(409, "no_new_version"));

        find(&server.updates, NEW);
        assert_eq!(known().await, (json!(NEW), json!(true)));
        let refused = refusal(server.ask(UPDATE, &json!({}))).await;
        assert_eq!(refused, refused_with(401, "signed_out"));
        assert_eq!(server.operation(&pair).await, Value::Null);

        let (status, _, answer) = send(ask()).await;
        let running = json!({
            "id": 1,
            "kind": "update",
            "name": NEW,
            "state": "running",
            "code": null,
            "on_github": null,
        });
        assert_eq!((status, &answer["operation"]), (200, &running));
        let refused = refusal(ask()).await;
        assert_eq!(refused, refused_with(409, "operation_runs"));
        assert_eq!(server.operation(&pair).await, running);
    })
    .await;
}

/// The new version would be installed and nothing would run it.
#[tokio::test(flavor = "current_thread")]
async fn a_process_that_cannot_start_again_installs_nothing() {
    Server::run_with(false, async |server| {
        let pair = server.cookie().await;
        server.make_updatable();
        let update = server.post(UPDATE).header(header::COOKIE, &pair);
        assert_eq!(refusal(update).await, refused_with(409, "no_restart"));
        assert_eq!(server.operation(&pair).await, Value::Null);
    })
    .await;
    Server::run(async |server| {
        let pair = server.cookie().await;
        server.make_updatable();
        fs::write(server.root.path().join(CONFIG), "log_level = \"x\"").unwrap();
        let update = server.post(UPDATE).header(header::COOKIE, &pair);
        assert_eq!(refusal(update).await, refused_with(409, "cannot_start"));
        assert_eq!(server.operation(&pair).await, Value::Null);
        let reasons = std::mem::take(&mut server.terminal.borrow_mut().errors);
        assert_eq!(reasons.len(), 1, "{reasons:?}");
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn only_the_admin_changes_the_settings_and_never_the_login() {
    Server::run(async |server| {
        let pair = server.cookie().await;
        let file = server.root.path().join(CONFIG);
        server.live.enter("served");
        let (_, shown) = server.get(SETTINGS, &pair).await;
        assert_eq!(shown["registrations"][0]["name"], "served");
        let revision = &shown["revision"];
        let label = json!({ "label": "team" });
        let signed_out = refusal(server.change(revision, &label)).await;
        assert_eq!(signed_out, refused_with(401, "signed_out"));
        let change = |settings: &Value| {
            server
                .change(revision, settings)
                .header(header::COOKIE, &pair)
        };
        for (settings, status, refused) in [
            (
                json!({ "web_admin_password_hash": "x" }),
                400,
                json!({ "error": "bad_request" }),
            ),
            (
                json!({ "history_max_days": 0 }),
                422,
                json!({ "error": "invalid_setting", "key": "history_max_days" }),
            ),
        ] {
            let (got, _, body) = send(change(&settings)).await;
            assert_eq!((got, body), (status, refused), "{settings}");
        }
        assert!(!file.exists());

        let (status, _, after) = send(change(&label)).await;
        assert_eq!(status, 200);
        assert_eq!(fs::read_to_string(&file).unwrap(), "label = \"team\"\n");
        // The answer is the state the next change starts from.
        assert_eq!(server.get(SETTINGS, &pair).await.1, after);
        let (status, _, body) = send(change(&label)).await;
        assert_eq!((status, body), (409, json!({ "error": "file_changed" })));
    })
    .await;
}

/// The hash is in the file, and an error of the file quotes its line.
#[tokio::test(flavor = "current_thread")]
async fn no_answer_about_the_settings_holds_the_password_hash() {
    Server::run(async |server| {
        let pair = server.cookie().await;
        let file = server.root.path().join(CONFIG);
        let hash = settings(None).web_admin_password_hash.unwrap().to_string();
        let line = format!("web_admin_password_hash = \"{hash}\"");
        fs::write(&file, format!("{line}\n")).unwrap();
        let (status, shown) = server.get(SETTINGS, &pair).await;
        assert_eq!(status, 200);
        assert!(!shown.to_string().contains(&hash), "{shown}");
        assert!(!shown.to_string().contains("web_admin"), "{shown}");

        for text in [format!("{line} x\n"), format!("{line}\nlabel = 1\n")] {
            fs::write(&file, text).unwrap();
            let (status, body) = server.get(SETTINGS, &pair).await;
            assert_eq!((status, body), (409, json!({ "error": "broken_file" })));
        }
        // The log of the service has the reasons.
        let reasons = std::mem::take(&mut server.terminal.borrow_mut().errors);
        assert_eq!(reasons.len(), 2, "{reasons:?}");
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_change_of_the_settings_that_is_no_known_json_is_refused() {
    Server::run(async |server| {
        let pair = server.cookie().await;
        let put = |kind: &str, body: &str| {
            server
                .request(Method::PUT, SETTINGS)
                .header(header::ORIGIN, server.own_origin())
                .header(header::COOKIE, &pair)
                .header(header::CONTENT_TYPE, kind)
                .body(body.to_owned())
        };
        let json_kind = "application/json";
        for body in [
            "",
            "[]",
            "{}",
            "{\"revision\":1}",
            "{\"revision\":\"x\",\"admin\":true}",
            "{\"revision\":\"x\",\"registrations\":{\"a\":{\"cpus\":2}}}",
        ] {
            assert_eq!(send(put(json_kind, body)).await.0, 400, "{body}");
        }
        assert_eq!(send(put("text/plain", "{}")).await.0, 415);
        let long = format!("{{\"revision\":\"{}\"}}", "x".repeat(64 * 1024));
        assert_eq!(send(put(json_kind, &long)).await.0, 413);
        assert!(!server.root.path().join(CONFIG).exists());
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn only_the_admin_restarts_the_process() {
    Server::run(async |server| {
        let pair = server.cookie().await;
        let refused = refusal(server.post(RESTART)).await;
        assert_eq!(refused, refused_with(401, "signed_out"));
        assert_eq!(server.get(RESTART, &pair).await.0, 405);
        assert!(!*server.requested.borrow());
        let (_, status) = server.get("/api/status", &pair).await;
        assert_eq!(status["can_restart"], true);
        assert_eq!(status["restarting"], false);

        let restart = server.post(RESTART).header(header::COOKIE, &pair);
        assert_eq!(send(restart).await.0, 200);
        assert!(*server.requested.borrow());
        let (_, status) = server.get("/api/status", &pair).await;
        assert_eq!(status["restarting"], true);
    })
    .await;
}

/// The config file holds the hash of the password, and an error in it quotes
/// the line that is wrong.
#[tokio::test(flavor = "current_thread")]
async fn a_restart_that_would_end_the_service_is_refused_without_the_text_of_the_file() {
    Server::run(async |server| {
        let pair = server.cookie().await;
        for (text, key) in [
            ("web_admin_password_hash = \"SECRET", None),
            ("log_level = \"SECRET\"", Some("log_level")),
        ] {
            fs::write(server.root.path().join(CONFIG), text).unwrap();
            let restart = server.post(RESTART).header(header::COOKIE, &pair);
            let (status, _, body) = send(restart).await;
            let expected = match key {
                Some(key) => json!({ "error": "cannot_start", "key": key }),
                None => json!({ "error": "cannot_start" }),
            };
            assert_eq!((status, body), (409, expected), "{text}");
            assert!(!*server.requested.borrow(), "{text}");
        }
        // The log of the service has the reasons.
        let reasons = std::mem::take(&mut server.terminal.borrow_mut().errors);
        assert_eq!(reasons.len(), 2, "{reasons:?}");
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_process_that_cannot_replace_itself_refuses_a_restart() {
    Server::run_with(false, async |server| {
        let pair = server.cookie().await;
        let restart = server.post(RESTART).header(header::COOKIE, &pair);
        assert_eq!(refusal(restart).await, refused_with(409, "no_restart"));
        assert!(!*server.requested.borrow());
        let (_, status) = server.get("/api/status", &pair).await;
        assert_eq!(status["can_restart"], false);
        assert_eq!(status["restarting"], false);
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn only_the_admin_cancels_a_job_and_only_the_named_one() {
    Server::run(async |server| {
        let pair = server.cookie().await;
        let (_job, path, told) = server.running_job().await;
        let (_other, _, other_told) = server.running_job().await;
        assert_eq!(
            refusal(server.post(&path)).await,
            refused_with(401, "signed_out")
        );
        assert_eq!(server.get(&path, &pair).await.0, 405);
        assert_eq!(*told.borrow(), Stop::Run);

        let cancel = |path: &str| server.post(path).header(header::COOKIE, &pair);
        // A second click changes nothing.
        for _ in 0..2 {
            assert_eq!(send(cancel(&path)).await.0, 200);
            assert_eq!(*told.borrow(), Stop::Cancel);
        }
        let ended = server.ended_job().await;
        for id in [ended.as_str(), STEP, "..%2f..", ""] {
            let refused = refusal(cancel(&format!("/api/jobs/{id}/cancel"))).await;
            assert_eq!(refused, refused_with(409, "not_running"), "{id}");
        }
        assert_eq!(*other_told.borrow(), Stop::Run);
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn the_admin_reads_a_job_with_its_log_and_its_summary() {
    Server::run(async |server| {
        let job = server.ended_job().await;
        let pair = server.cookie().await;
        let (_, jobs) = server.get("/api/jobs?page=1", &pair).await;
        assert_eq!(
            (&jobs["total"], &jobs["jobs"][0]["id"]),
            (&json!(1), &json!(job))
        );
        assert_eq!(jobs["jobs"][0]["record"]["conclusion"], "success");
        let (_, shown) = server.get(&format!("/api/jobs/{job}"), &pair).await;
        assert_eq!(shown["summaries"], json!([STEP]));
        let log = format!("/api/jobs/{job}/logs/{STEP}");
        let (_, part) = server.get(&log, &pair).await;
        let next = json!({ "block": 1, "offset": 4 });
        assert_eq!(
            part,
            json!({ "text": "one\n", "next": next, "more": false })
        );
        let (_, rest) = server.get(&format!("{log}?block=1&offset=2"), &pair).await;
        assert_eq!(rest["text"], "e\n");
        // The summary is data for the page, never a document of its own.
        let path = format!("/api/jobs/{job}/summaries/{STEP}");
        let request = server.request(Method::GET, &path);
        let (_, headers, body) = send(request.header(header::COOKIE, &pair)).await;
        assert_eq!(headers[header::CONTENT_TYPE], "application/json");
        assert_eq!(
            body,
            json!({ "text": "<b>two</b>", "next": 10, "more": false })
        );
        let (_, rest) = server.get(&format!("{path}?offset=6"), &pair).await;
        assert_eq!(rest, json!({ "text": "</b>", "next": 10, "more": false }));
        let (status, _) = server.get(&format!("{path}?offset=-1"), &pair).await;
        assert_eq!(status, 400);
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_wrong_number_or_an_unknown_job_is_refused() {
    Server::run(async |server| {
        let job = server.ended_job().await;
        let pair = server.cookie().await;
        for query in [
            "page=0",
            "page=-1",
            "page=x",
            "page=",
            "page=99999999999999999999",
        ] {
            let (status, body) = server.get(&format!("/api/jobs?{query}"), &pair).await;
            assert_eq!(
                (status, &body["error"]),
                (400, &json!("bad_request")),
                "{query}"
            );
        }
        for query in ["block=0", "block=4294967296", "offset=-1", "offset=x"] {
            let path = format!("/api/jobs/{job}/logs/{STEP}?{query}");
            assert_eq!(server.get(&path, &pair).await.0, 400, "{query}");
        }
        for path in [
            format!("/api/jobs/{STEP}"),
            "/api/jobs/..%2f..%2fetc".to_owned(),
            format!("/api/jobs/{job}/logs/..%2fjob.json"),
            format!("/api/jobs/{job}/summaries/{job}"),
        ] {
            let (status, body) = server.get(&path, &pair).await;
            assert_eq!(
                (status, &body["error"]),
                (404, &json!("not_found")),
                "{path}"
            );
        }
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn the_status_names_the_registrations_and_the_job_that_runs() {
    Server::run(async |server| {
        let (_busy, runs) = watch::channel(true);
        server.live.follow("a", runs);
        server.live.set("a", Link::Connected);
        server.live.enter("b");
        let mut record = empty_record();
        record.registration = "a".to_owned();
        let recorder = started(&server.history, record).await;
        let job = recorder.dir().file_name().unwrap().to_str().unwrap();
        let pair = server.cookie().await;
        let (_, status) = server.get("/api/status", &pair).await;
        assert_eq!(
            status["registrations"],
            json!([
                { "name": "a", "link": "connected", "busy": true, "job": job },
                { "name": "b", "link": "disconnected", "busy": false, "job": null },
            ])
        );
        assert_eq!(status["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(status["started_at"], "1970-01-01T00:00:00.000Z");
    })
    .await;
}

/// The language of the browser counts until the reader chooses one, and the
/// theme is the one of the system.
#[tokio::test(flavor = "current_thread")]
async fn the_page_comes_in_the_language_and_the_theme_of_the_reader() {
    Server::run(async |server| {
        let marks = |language: &str, theme: &str| {
            format!("<html lang=\"{language}\" data-theme=\"{theme}\">")
        };
        let accept = header::ACCEPT_LANGUAGE;
        for (accepted, language) in [
            ("tr-TR,tr;q=0.9,en-US;q=0.8", "tr"),
            ("en-US,en;q=0.9,tr;q=0.8", "en"),
            ("de,en;q=0.3,TR;q=0.5", "tr"),
            ("tr;q=0,de", "en"),
            ("de", "en"),
            (";;q=,", "en"),
        ] {
            let page = server.page(&[(accept.clone(), accepted)]).await;
            assert!(page.contains(&marks(language, "system")), "{accepted}");
        }
        let chosen = "__Host-openrunner-theme=dark; __Host-openrunner-language=en";
        let headers = [(accept.clone(), "tr"), (header::COOKIE, chosen)];
        assert!(server.page(&headers).await.contains(&marks("en", "dark")));
        // Another program of the host may set cookies.
        let hostile = "__Host-openrunner-theme=\"><script>; __Host-openrunner-language=xx";
        let page = server.page(&[(header::COOKIE, hostile)]).await;
        assert!(page.contains(&marks("en", "system")), "{page}");
        assert!(!page.contains("\"><script>"), "{page}");
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_choice_is_kept_in_a_cookie_only_when_it_is_a_known_one() {
    Server::run(async |server| {
        let (status, headers, _) = send(server.prefer("{\"theme\":\"dark\"}")).await;
        assert_eq!(status, 200);
        let cookies: Vec<_> = headers.get_all(header::SET_COOKIE).iter().collect();
        // One year.
        let kept = "__Host-openrunner-theme=dark; Path=/; Max-Age=31536000; HttpOnly; Secure; SameSite=Strict";
        assert_eq!(cookies, [kept]);
        let both = "{\"theme\":\"system\",\"language\":\"tr\"}";
        let (_, headers, _) = send(server.prefer(both)).await;
        assert_eq!(headers.get_all(header::SET_COOKIE).iter().count(), 2);
        for body in [
            "{\"theme\":\"blue\"}",
            "{\"theme\":\"dark; Domain=example.com\"}",
            "{\"language\":\"de\"}",
            "{\"user\":\"admin\"}",
            "[]",
        ] {
            let refused = refusal(server.prefer(body)).await;
            assert_eq!(refused, refused_with(400, "bad_request"), "{body}");
        }
    })
    .await;
}

/// The files of the page, which are all in the program.
#[tokio::test(flavor = "current_thread")]
async fn every_file_of_the_page_is_served_with_its_kind() {
    Server::run(async |server| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("web");
        let mut served = 0;
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap();
            if path.is_dir() || name == "index.html" {
                continue;
            }
            let kind = match path.extension().unwrap().to_str().unwrap() {
                "js" => "text/javascript; charset=utf-8",
                "css" => "text/css; charset=utf-8",
                "svg" => "image/svg+xml",
                other => panic!("no kind for {other}"),
            };
            let request = server.request(Method::GET, &format!("/{name}"));
            let response = request.send().await.unwrap();
            assert_eq!(response.status(), 200, "{name}");
            assert_eq!(response.headers()[header::CONTENT_TYPE], kind, "{name}");
            let text = response.text().await.unwrap();
            assert_eq!(text, fs::read_to_string(&path).unwrap(), "{name}");
            served += 1;
        }
        assert!(served > 0);
    })
    .await;
}

/// Clients that connect and stay silent take every place until their
/// headers are due; the next client is answered then.
#[tokio::test(flavor = "current_thread")]
async fn silent_connections_lose_their_places() {
    Server::run(async |server| {
        let mut silent = Vec::new();
        for _ in 0..64 {
            silent.push(TcpStream::connect(server.address).await.unwrap());
        }
        let next = refusal(server.request(Method::GET, SESSION));
        tokio::pin!(next);
        let early = tokio::time::timeout(Duration::from_secs(2), &mut next).await;
        assert!(early.is_err(), "{early:?}");
        let answered = tokio::time::timeout(Duration::from_secs(20), next).await;
        assert_eq!(answered.unwrap(), refused_with(401, "signed_out"));
    })
    .await;
}

/// The names a browser sends for the server; it leaves port 80 out.
#[test]
fn the_local_names_are_the_ones_a_browser_sends() {
    let names = |address: &str| local_names(address.parse().unwrap());
    assert_eq!(
        names("127.0.0.1:8090"),
        ["127.0.0.1:8090", "localhost:8090"]
    );
    assert_eq!(names("[::1]:8090"), ["[::1]:8090", "localhost:8090"]);
    assert_eq!(names("127.0.0.1:80"), ["127.0.0.1", "localhost"]);
}

/// A client that never sends the body it announced must not keep its place.
#[tokio::test(flavor = "current_thread")]
async fn a_body_that_does_not_come_ends_the_request() {
    Server::run(async |server| {
        let address = server.address;
        let mut stream = TcpStream::connect(address).await.unwrap();
        let head = format!(
            "POST {LOGIN} HTTP/1.1\r\nHost: {address}\r\nOrigin: http://{address}\r\nContent-Type: application/json\r\nContent-Length: 10\r\nExpect: 100-continue\r\n\r\n"
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        // The server says so once it waits for the body.
        let mut waits = [0; b"HTTP/1.1 100 Continue\r\n\r\n".len()];
        stream.read_exact(&mut waits).await.unwrap();
        assert!(waits.starts_with(b"HTTP/1.1 100 "), "{waits:?}");
        tokio::time::pause();
        let started = Instant::now();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with("HTTP/1.1 408 "), "{answer}");
        let waited = started.elapsed();
        // The limit is 30 s; a timer rounds up to its next tick.
        assert!(waited < Duration::from_secs(31), "{waited:?}");
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn headers_over_the_limit_get_no_answer_of_a_page() {
    Server::run(async |server| {
        let mut stream = TcpStream::connect(server.address).await.unwrap();
        let request = format!(
            "GET {SESSION} HTTP/1.1\r\nHost: {}\r\nX-Long: {}\r\n\r\n",
            server.address,
            "x".repeat(MAX_BUFFER)
        );
        // The server may close before it has read everything.
        let written = stream.write_all(request.as_bytes()).await;
        let mut answer = Vec::new();
        let read = stream.read_to_end(&mut answer).await;
        let answer = String::from_utf8(answer).unwrap();
        assert!(
            answer.starts_with("HTTP/1.1 431 ") || written.is_err() || read.is_err(),
            "{answer}"
        );
        assert!(!answer.contains("signed_out"), "{answer}");
    })
    .await;
}
