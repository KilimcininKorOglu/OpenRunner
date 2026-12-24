//! The HTTP server of the web interface and of MCP. It listens on a loopback
//! address; HTTPS and the address outside of the host come from a proxy in
//! front of it.
//!
//! A request is answered only under a name the server knows, so that a page
//! whose name was pointed at this host cannot use it, and a request that
//! changes something must come from a page of the server itself or from an
//! MCP client with the token. The web interface is there only with a login,
//! and MCP only with a token.

use std::cell::RefCell;
use std::convert::Infallible;
use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::num::{NonZeroU32, NonZeroUsize};
use std::rc::Rc;
use std::str::FromStr;
use std::time::Duration;

use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::access::{Access, SESSION_LIFE};
use crate::app_connect::{self, Created};
use crate::app_page::{self, Told};
use crate::command::Terminal;
use crate::history_reader::{Cursor, ReadError};
use crate::manage::Manager;
use crate::mcp;
use crate::operation::{Operation, OperationError};
use crate::restart::RestartError;
use crate::serve::turned;
use crate::settings::SettingsError;
use crate::web_page::{
    self, Asset, LANGUAGE_COOKIE, Language, Preferences, THEME_COOKIE, Theme, asset,
};

const LOGIN: &str = "/api/login";
const LOGOUT: &str = "/api/logout";
const PREFERENCES: &str = "/api/preferences";

/// The prefix binds the cookie to this one host name and to HTTPS.
const COOKIE: &str = "__Host-openrunner";

/// How long the browser keeps the theme and the language.
const PREFERENCE_LIFE: Duration = Duration::from_hours(365 * 24);

const MAX_CONNECTIONS: usize = 64;
const MAX_BODY: usize = 64 * 1024;
/// The most a connection keeps of a request that is read, headers included.
pub(crate) const MAX_BUFFER: usize = 16 * 1024;
/// The most bytes of a log or a summary in one answer to the page.
const TEXT_PART: u64 = 256 * 1024;
/// How long a client may take to send the headers of its next request.
pub(crate) const HEADER_LIMIT: Duration = Duration::from_secs(10);
/// How long a request may take from its headers to its answer.
const REQUEST_LIMIT: Duration = Duration::from_secs(30);
/// The wait after a connection could not be taken, since the next one may
/// fail at once too.
pub(crate) const ACCEPT_WAIT: Duration = Duration::from_secs(1);

/// The headers of every answer.
pub(crate) const HEADERS: [(HeaderName, &str); 5] = [
    (
        header::CONTENT_SECURITY_POLICY,
        "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; \
         img-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action https://github.com",
    ),
    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    (header::X_FRAME_OPTIONS, "DENY"),
    (header::REFERRER_POLICY, "no-referrer"),
    (header::CACHE_CONTROL, "no-store"),
];

pub(crate) type Answer = Response<Full<Bytes>>;

/// A request that is not carried out. The code names the reason for the
/// page, which has the text in the language of the reader, and for an MCP
/// client.
pub(crate) struct Refusal {
    status: StatusCode,
    code: &'static str,
    /// The setting the reason is about.
    key: Option<&'static str>,
    /// A header that tells how the path is used.
    header: Option<(HeaderName, &'static str)>,
    /// What failed in the server, for its log and not for the client.
    pub(crate) failure: Option<String>,
}

impl Refusal {
    const fn new(status: StatusCode, code: &'static str) -> Self {
        Self {
            status,
            code,
            key: None,
            header: None,
            failure: None,
        }
    }

    pub(crate) fn internal(failure: &impl fmt::Display) -> Self {
        Self {
            failure: Some(failure.to_string()),
            ..Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")
        }
    }

    /// What the client is told.
    pub(crate) fn shown(&self) -> Value {
        match self.key {
            Some(key) => json!({ "error": self.code, "key": key }),
            None => json!({ "error": self.code }),
        }
    }
}

impl From<ReadError> for Refusal {
    fn from(error: ReadError) -> Self {
        match error {
            ReadError::NotFound => NOT_FOUND,
            error => Self::internal(&error),
        }
    }
}

impl From<RestartError> for Refusal {
    fn from(error: RestartError) -> Self {
        match error {
            RestartError::NoLink => NO_RESTART,
            RestartError::Settings(reason) => Self {
                key: reason.key(),
                failure: Some(reason.to_string()),
                ..CANNOT_START
            },
        }
    }
}

impl From<SettingsError> for Refusal {
    fn from(error: SettingsError) -> Self {
        let reason = Some(error.to_string());
        let of = |key, refusal| Self { key, ..refusal };
        let logged = |key, refusal| Self {
            key,
            failure: reason,
            ..refusal
        };
        match error {
            SettingsError::Unusable(error) => logged(error.key(), BROKEN_FILE),
            SettingsError::Start(error) => logged(error.key(), CANNOT_SERVE),
            SettingsError::File(error) => Self::internal(&error),
            SettingsError::Locked(key) => of(Some(key), LOCKED),
            SettingsError::Type(key) => of(Some(key), INVALID_SETTING),
            SettingsError::Invalid(error) => of(error.key(), INVALID_SETTING),
            SettingsError::Changed => FILE_CHANGED,
            SettingsError::ReadOnly => READ_ONLY,
            SettingsError::Unknown => BAD_REQUEST,
            SettingsError::TooLarge => TOO_LARGE,
        }
    }
}

impl From<OperationError> for Refusal {
    fn from(error: OperationError) -> Self {
        match error {
            OperationError::Busy => OPERATION_RUNS,
            OperationError::Restarting => RESTARTING,
            OperationError::Unknown => UNKNOWN_REGISTRATION,
            OperationError::Token => ONE_TOKEN,
            OperationError::Label => LONG_LABEL,
            OperationError::NoNewVersion => NO_NEW_VERSION,
            OperationError::CannotInstall => CANNOT_INSTALL,
            OperationError::Connected => APP_CONNECTED,
            OperationError::State => WRONG_STATE,
            OperationError::Restart(error) => error.into(),
            error @ (OperationError::Store(_)
            | OperationError::Random(_)
            | OperationError::Ended) => Self::internal(&error),
        }
    }
}

pub(crate) const BAD_REQUEST: Refusal = Refusal::new(StatusCode::BAD_REQUEST, "bad_request");
const WRONG_LOGIN: Refusal = Refusal::new(StatusCode::UNAUTHORIZED, "wrong_login");
const SIGNED_OUT: Refusal = Refusal::new(StatusCode::UNAUTHORIZED, "signed_out");
const UNKNOWN_HOST: Refusal = Refusal::new(StatusCode::FORBIDDEN, "unknown_host");
const WRONG_ORIGIN: Refusal = Refusal::new(StatusCode::FORBIDDEN, "wrong_origin");
const NOT_FOUND: Refusal = Refusal::new(StatusCode::NOT_FOUND, "not_found");
pub(crate) const NOT_RUNNING: Refusal = Refusal::new(StatusCode::CONFLICT, "not_running");
const NO_RESTART: Refusal = Refusal::new(StatusCode::CONFLICT, "no_restart");
const CANNOT_START: Refusal = Refusal::new(StatusCode::CONFLICT, "cannot_start");
const BROKEN_FILE: Refusal = Refusal::new(StatusCode::CONFLICT, "broken_file");
const CANNOT_SERVE: Refusal = Refusal::new(StatusCode::CONFLICT, "cannot_serve");
const LOCKED: Refusal = Refusal::new(StatusCode::CONFLICT, "locked");
const FILE_CHANGED: Refusal = Refusal::new(StatusCode::CONFLICT, "file_changed");
const READ_ONLY: Refusal = Refusal::new(StatusCode::CONFLICT, "read_only");
const INVALID_SETTING: Refusal = Refusal::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_setting");
const OPERATION_RUNS: Refusal = Refusal::new(StatusCode::CONFLICT, "operation_runs");
const RESTARTING: Refusal = Refusal::new(StatusCode::CONFLICT, "restarting");
const UNKNOWN_REGISTRATION: Refusal = Refusal::new(StatusCode::NOT_FOUND, "unknown_registration");
const ONE_TOKEN: Refusal = Refusal::new(StatusCode::UNPROCESSABLE_ENTITY, "one_token");
const LONG_LABEL: Refusal = Refusal::new(StatusCode::UNPROCESSABLE_ENTITY, "long_label");
const NO_NEW_VERSION: Refusal = Refusal::new(StatusCode::CONFLICT, "no_new_version");
const CANNOT_INSTALL: Refusal = Refusal::new(StatusCode::CONFLICT, "cannot_install");
const APP_CONNECTED: Refusal = Refusal::new(StatusCode::CONFLICT, "app_connected");
const WRONG_STATE: Refusal = Refusal::new(StatusCode::FORBIDDEN, "wrong_state");
const TIMEOUT: Refusal = Refusal::new(StatusCode::REQUEST_TIMEOUT, "timeout");
const TOO_LARGE: Refusal = Refusal::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large");
const NOT_JSON: Refusal = Refusal::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "not_json");

#[derive(Deserialize)]
struct Login {
    user: String,
    password: String,
}

/// What each connection needs of the server.
struct Site {
    access: Rc<Access>,
    manager: Rc<Manager>,
    /// The `host:port` names of the listener.
    names: [String; 2],
    failures: mpsc::UnboundedSender<String>,
}

impl Site {
    fn is_host(&self, host: &str) -> bool {
        let url = self.access.url();
        let outside = url.as_deref().and_then(|url| url.strip_prefix("https://"));
        self.names
            .iter()
            .map(String::as_str)
            .chain(outside)
            .any(|name| name.eq_ignore_ascii_case(host))
    }

    /// The port counts: another server of this host is another origin.
    fn is_origin(&self, origin: &str) -> bool {
        let local = origin.strip_prefix("http://");
        self.names.iter().any(|name| local == Some(name))
            || self.access.url().as_deref() == Some(origin)
    }

    /// The origin of the pages for a browser that names the server `host`,
    /// which is a name of the server.
    fn origin_of(&self, host: &str) -> String {
        let local = self
            .names
            .iter()
            .find(|name| name.eq_ignore_ascii_case(host));
        match (local, self.access.url()) {
            (None, Some(url)) => url,
            (Some(name), _) => format!("http://{name}"),
            (None, None) => format!("http://{host}"),
        }
    }
}

/// The names a browser on this host has for the server at `address`; it
/// leaves the default port out.
pub(crate) fn local_names(address: SocketAddr) -> [String; 2] {
    let ip = match address {
        SocketAddr::V4(address) => address.ip().to_string(),
        SocketAddr::V6(address) => format!("[{}]", address.ip()),
    };
    let port = match address.port() {
        80 => String::new(),
        port => format!(":{port}"),
    };
    [format!("{ip}{port}"), format!("localhost{port}")]
}

/// Serves until `shutdown` turns true, which also cuts the open
/// connections. It runs in a `LocalSet`. What fails is written to
/// `terminal`, and the server goes on.
///
/// # Errors
///
/// Fails when the listener has no address or a line cannot be written.
pub async fn serve<T: Terminal>(
    listener: TcpListener,
    access: Rc<Access>,
    manager: Rc<Manager>,
    mut shutdown: watch::Receiver<bool>,
    terminal: &Rc<RefCell<T>>,
) -> io::Result<()> {
    let (failures, mut failed) = mpsc::unbounded_channel();
    let site = Rc::new(Site {
        access,
        manager,
        names: local_names(listener.local_addr()?),
        failures,
    });
    let mut connections = JoinSet::new();
    let mut accept_from = Instant::now();
    loop {
        let failure = tokio::select! {
            () = turned(&mut shutdown) => return Ok(()),
            Some(ended) = connections.join_next() => ended.err().map(|error| error.to_string()),
            Some(failure) = failed.recv() => Some(failure),
            stream = accept(&listener, accept_from), if connections.len() < MAX_CONNECTIONS => {
                match stream {
                    Ok(stream) => {
                        connections.spawn_local(serve_connection(stream, Rc::clone(&site)));
                        None
                    }
                    Err(error) => {
                        accept_from = Instant::now() + ACCEPT_WAIT;
                        Some(error.to_string())
                    }
                }
            }
        };
        if let Some(failure) = failure {
            terminal
                .borrow_mut()
                .write_error(&format!("The web server had an error: {failure}"))?;
        }
    }
}

async fn accept(listener: &TcpListener, from: Instant) -> io::Result<TcpStream> {
    tokio::time::sleep_until(from).await;
    listener.accept().await.map(|(stream, _)| stream)
}

async fn serve_connection(stream: TcpStream, site: Rc<Site>) {
    let service = service_fn(|request| {
        let site = Rc::clone(&site);
        async move { Ok::<_, Infallible>(answer(request, &site).await) }
    });
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_LIMIT)
        .max_buf_size(MAX_BUFFER)
        .serve_connection(TokioIo::new(stream), service);
    // It fails when the client goes away or sends no request, and then
    // nobody is left to answer.
    connection.await.ok();
}

async fn answer(request: Request<Incoming>, site: &Site) -> Answer {
    let routed = tokio::time::timeout(REQUEST_LIMIT, route(request, site)).await;
    let mut answer = match routed.unwrap_or(Err(TIMEOUT)) {
        Ok(answer) => answer,
        Err(refusal) => {
            let answer = refused(&refusal);
            if let Some(failure) = refusal.failure {
                // The receiver is gone only when the server ends.
                site.failures.send(failure).ok();
            }
            answer
        }
    };
    for (name, value) in HEADERS {
        answer
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    answer
}

/// The answer to a refused request. It closes the connection, which gives
/// its place to the next client.
fn refused(refusal: &Refusal) -> Answer {
    let mut answer = json_answer(&refusal.shown());
    *answer.status_mut() = refusal.status;
    let headers = answer.headers_mut();
    headers.insert(header::CONNECTION, HeaderValue::from_static("close"));
    if let Some((name, value)) = &refusal.header {
        headers.insert(name, HeaderValue::from_static(value));
    }
    answer
}

fn json_answer(value: &Value) -> Answer {
    text_answer("application/json", value.to_string())
}

fn serialized(read: Result<impl Serialize, ReadError>) -> Result<Answer, Refusal> {
    let text = serde_json::to_string(&read?).map_err(|error| Refusal::internal(&error))?;
    Ok(text_answer("application/json", text))
}

pub(crate) fn text_answer(kind: &'static str, text: impl Into<Bytes>) -> Answer {
    let mut answer = Response::new(Full::new(text.into()));
    answer
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
    answer
}

/// What a path stands for.
enum Target {
    /// It is there for everyone.
    Open(Open),
    /// It needs an open session.
    Guarded(Guarded),
}

enum Open {
    Page,
    Asset(&'static Asset),
    Login,
    Logout,
    Preferences,
}

enum Guarded {
    Session,
    Status,
    Jobs,
    Job(String),
    Log(String, String),
    Summary(String, String),
    Cancel(String),
    Restart,
    Settings,
    Operation,
    Start(Start),
    ConnectApp,
}

/// A path that starts an operation.
enum Start {
    AddRegistration,
    RemoveRegistration,
    Update,
    /// Takes the GitHub App that was registered.
    App,
}

impl Target {
    fn of(path: &str) -> Option<Self> {
        let open = match path {
            "/" => Some(Open::Page),
            LOGIN => Some(Open::Login),
            LOGOUT => Some(Open::Logout),
            PREFERENCES => Some(Open::Preferences),
            _ => asset(path).map(Open::Asset),
        };
        open.map(Self::Open)
            .or_else(|| Guarded::of(path).map(Self::Guarded))
    }

    /// The methods it takes, as the `Allow` header names them.
    fn methods(&self) -> &'static str {
        match self {
            Self::Guarded(Guarded::Settings) => "GET, PUT",
            Self::Open(Open::Login | Open::Logout | Open::Preferences)
            | Self::Guarded(
                Guarded::Cancel(_) | Guarded::Restart | Guarded::Start(_) | Guarded::ConnectApp,
            ) => "POST",
            Self::Open(Open::Page | Open::Asset(_))
            | Self::Guarded(
                Guarded::Session
                | Guarded::Status
                | Guarded::Jobs
                | Guarded::Job(_)
                | Guarded::Log(..)
                | Guarded::Summary(..)
                | Guarded::Operation,
            ) => "GET",
        }
    }
}

impl Guarded {
    fn of(path: &str) -> Option<Self> {
        let parts: Vec<&str> = path.strip_prefix("/api/")?.split('/').collect();
        match parts[..] {
            ["session"] => Some(Self::Session),
            ["status"] => Some(Self::Status),
            ["restart"] => Some(Self::Restart),
            ["settings"] => Some(Self::Settings),
            ["operation"] => Some(Self::Operation),
            ["update"] => Some(Self::Start(Start::Update)),
            ["registrations", "add"] => Some(Self::Start(Start::AddRegistration)),
            ["registrations", "remove"] => Some(Self::Start(Start::RemoveRegistration)),
            ["github-app", "connect"] => Some(Self::ConnectApp),
            ["github-app", "created"] => Some(Self::Start(Start::App)),
            ["jobs"] => Some(Self::Jobs),
            ["jobs", id] => Some(Self::Job(id.to_owned())),
            ["jobs", id, "cancel"] => Some(Self::Cancel(id.to_owned())),
            ["jobs", id, "logs", step] => Some(Self::Log(id.to_owned(), step.to_owned())),
            ["jobs", id, "summaries", step] => Some(Self::Summary(id.to_owned(), step.to_owned())),
            _ => None,
        }
    }
}

/// Refuses a request that does not come from an MCP client with the token. A
/// client that is no browser has no origin to name. The body is not read
/// before.
fn check_client<B>(request: &Request<B>, site: &Site) -> Result<(), Refusal> {
    let headers = request.headers();
    check_host(headers, site)?;
    if headers.contains_key(header::ORIGIN) {
        check_origin(headers, site)?;
    }
    if !site.access.has_mcp_token() {
        return Err(NOT_FOUND);
    }
    check_method(request, "POST")?;
    if bearer(headers).is_some_and(|token| site.access.is_mcp_token(token)) {
        return Ok(());
    }
    Err(Refusal {
        header: Some((header::WWW_AUTHENTICATE, "Bearer")),
        ..Refusal::new(StatusCode::UNAUTHORIZED, "wrong_token")
    })
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let (scheme, token) = only_value(headers, &header::AUTHORIZATION)?.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then_some(token)
}

/// Answers an MCP client.
async fn answer_mcp(request: Request<Incoming>, site: &Site) -> Result<Answer, Refusal> {
    check_client(&request, site)?;
    let headers = request.headers().clone();
    // The client reaches the server under this name, which was checked.
    let host = only_value(&headers, &header::HOST).unwrap_or_default();
    let origin = site.origin_of(host);
    let body = read_json(request).await?;
    let reply = mcp::answer(&headers, &body, &site.manager, &origin).await;
    if let Some(failure) = reply.failure {
        // The receiver is gone only when the server ends.
        site.failures.send(failure).ok();
    }
    let mut answer = match reply.body {
        Some(body) => json_answer(&body),
        None => Response::new(Full::default()),
    };
    *answer.status_mut() = reply.status;
    Ok(answer)
}

async fn route(request: Request<Incoming>, site: &Site) -> Result<Answer, Refusal> {
    if request.uri().path() == mcp::PATH {
        return answer_mcp(request, site).await;
    }
    check_source(&request, site)?;
    if let Some(answer) = app_page(&request, site)? {
        return Ok(answer);
    }
    if !site.access.has_login() {
        return Err(NOT_FOUND);
    }
    let target = Target::of(request.uri().path()).ok_or(NOT_FOUND)?;
    check_method(&request, target.methods())?;
    match target {
        Target::Open(open) => answer_open(open, request, &site.access).await,
        Target::Guarded(guarded) => answer_guarded(guarded, request, site).await,
    }
}

/// Answers a page that connects a GitHub App for an admin without an open
/// session; none for another path. A secret of the address stands for the
/// session: the one of the page that sends the form, and the one of the
/// form in the answer of GitHub. Without a form that is out, no address
/// leads to a page.
fn app_page<B>(request: &Request<B>, site: &Site) -> Result<Option<Answer>, Refusal> {
    const UNKNOWN: (StatusCode, Told) = (StatusCode::NOT_FOUND, Told::Unknown);
    let path = request.uri().path();
    let start = path.strip_prefix(app_connect::START);
    if start.is_none() && path != app_connect::CREATED && path != app_page::STYLE_PATH {
        return Ok(None);
    }
    check_method(request, "GET")?;
    if path == app_page::STYLE_PATH {
        return Ok(Some(app_page::style()));
    }
    let (status, told) = if let Some(secret) = start {
        let form = site.manager.connect_page(secret);
        form.map_or(UNKNOWN, |form| (StatusCode::OK, Told::Start(form)))
    } else {
        let created = request.uri().query().and_then(Created::of_query);
        created.map_or(UNKNOWN, |created| taken(created, site))
    };
    Ok(Some(told.answer(status, request.headers())))
}

/// Starts to take the App that GitHub `created`, and tells the browser how
/// that went.
fn taken(created: Created, site: &Site) -> (StatusCode, Told) {
    match site.manager.finish_connect(created) {
        Ok(_) => (StatusCode::OK, Told::Taking),
        Err(OperationError::State) => (StatusCode::NOT_FOUND, Told::Unknown),
        // The form stays out, so the same address is good again.
        Err(OperationError::Busy) => (StatusCode::SERVICE_UNAVAILABLE, Told::Busy),
        Err(error) => {
            let failure = format!("the GitHub App was not connected: {error}");
            // The receiver is gone only when the server ends.
            site.failures.send(failure).ok();
            (StatusCode::CONFLICT, Told::Failed)
        }
    }
}

async fn answer_open(
    open: Open,
    request: Request<Incoming>,
    access: &Access,
) -> Result<Answer, Refusal> {
    match open {
        Open::Page => Ok(text_answer(
            "text/html; charset=utf-8",
            web_page::page(request.headers()),
        )),
        Open::Asset(asset) => Ok(text_answer(asset.kind, asset.text)),
        Open::Login => login(request, access).await,
        Open::Logout => logout(request.headers(), access),
        Open::Preferences => preferences(request).await,
    }
}

/// Answers a request that has an open session, and only that. The cookie is
/// set again, so that it lasts as long as the session does.
async fn answer_guarded(
    guarded: Guarded,
    request: Request<Incoming>,
    site: &Site,
) -> Result<Answer, Refusal> {
    let token = cookie(request.headers(), COOKIE).ok_or(SIGNED_OUT)?;
    let token = token.to_owned();
    let user = site.access.user(&token).ok_or(SIGNED_OUT)?;
    let mut answer = carry_out(guarded, request, &user, &site.manager).await?;
    set_cookie(&mut answer, COOKIE, &token, SESSION_LIFE)?;
    Ok(answer)
}

/// Shows the settings, after a change with `PUT`.
async fn settings(request: Request<Incoming>, manager: &Manager) -> Result<Answer, Refusal> {
    if request.method() != Method::PUT {
        return serialized(Ok(manager.settings()?));
    }
    let change = read_as(request).await?;
    serialized(Ok(manager.change_settings(&change).await?))
}

async fn carry_out(
    guarded: Guarded,
    request: Request<Incoming>,
    user: &str,
    manager: &Manager,
) -> Result<Answer, Refusal> {
    let query = request.uri().query().unwrap_or_default();
    match guarded {
        Guarded::Settings => settings(request, manager).await,
        Guarded::Operation => operation(manager.operation().as_ref()),
        // The answer comes before the operation ends.
        Guarded::Start(start) => operation(Some(&started(start, request, manager).await?)),
        Guarded::ConnectApp => connect_app(request.headers(), manager),
        Guarded::Session => Ok(json_answer(&json!({ "user": user }))),
        Guarded::Status => serialized(Ok(manager.status())),
        Guarded::Jobs => {
            let page = number(query, "page")?.map_or(1, NonZeroUsize::get);
            serialized(manager.jobs(page).await)
        }
        Guarded::Job(id) => serialized(manager.job(id).await),
        Guarded::Log(id, step) => {
            serialized(manager.log(id, step, cursor(query)?, TEXT_PART).await)
        }
        Guarded::Summary(id, step) => summary(id, step, query, manager).await,
        Guarded::Cancel(id) => cancel(&id, manager),
        Guarded::Restart => {
            manager.restart()?;
            Ok(json_answer(&json!({})))
        }
    }
}

/// The operation that `start` starts with the body of `request`.
async fn started(
    start: Start,
    request: Request<Incoming>,
    manager: &Manager,
) -> Result<Operation, Refusal> {
    Ok(match start {
        Start::AddRegistration => manager.add_registration(read_as(request).await?)?,
        Start::RemoveRegistration => manager.remove_registration(read_as(request).await?)?,
        Start::Update => manager.update()?,
        Start::App => manager.finish_connect(read_as(request).await?)?,
    })
}

/// The form that registers a GitHub App. GitHub sends the browser back to
/// the page that asks, which the checked `Origin` names.
fn connect_app(headers: &HeaderMap, manager: &Manager) -> Result<Answer, Refusal> {
    let origin = only_value(headers, &header::ORIGIN).ok_or(WRONG_ORIGIN)?;
    serialized(Ok(manager.start_connect(origin)?))
}

fn operation(operation: Option<&Operation>) -> Result<Answer, Refusal> {
    serialized(Ok(json!({ "operation": operation })))
}

/// The part of a summary from the byte that `query` names on.
async fn summary(
    id: String,
    step: String,
    query: &str,
    manager: &Manager,
) -> Result<Answer, Refusal> {
    let offset = number(query, "offset")?.unwrap_or(0);
    serialized(manager.summary(id, step, offset, TEXT_PART).await)
}

/// The answer says that the job was asked to stop; its steps end after it.
fn cancel(id: &str, manager: &Manager) -> Result<Answer, Refusal> {
    if manager.cancel(id) {
        Ok(json_answer(&json!({})))
    } else {
        Err(NOT_RUNNING)
    }
}

/// The place in a log that `query` names; the start of the log without one.
fn cursor(query: &str) -> Result<Cursor, Refusal> {
    let block: Option<NonZeroU32> = number(query, "block")?;
    Ok(Cursor {
        block: block.map_or(Cursor::START.block, NonZeroU32::get),
        offset: number(query, "offset")?.unwrap_or(Cursor::START.offset),
    })
}

/// The number `name` of `query`; none when it is left out.
fn number<T: FromStr>(query: &str, name: &str) -> Result<Option<T>, Refusal> {
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.parse().map_err(|_| BAD_REQUEST))
        .transpose()
}

fn check_method<B>(request: &Request<B>, allow: &'static str) -> Result<(), Refusal> {
    let method = request.method().as_str();
    if allow.split(", ").any(|allowed| allowed == method) {
        return Ok(());
    }
    Err(Refusal {
        header: Some((header::ALLOW, allow)),
        ..Refusal::new(StatusCode::METHOD_NOT_ALLOWED, "wrong_method")
    })
}

/// Refuses a request under another name than the server has, and one that
/// may change something and was not sent by a page of the server.
fn check_source<B>(request: &Request<B>, site: &Site) -> Result<(), Refusal> {
    check_host(request.headers(), site)?;
    if matches!(*request.method(), Method::GET | Method::HEAD) {
        return Ok(());
    }
    check_origin(request.headers(), site)
}

fn check_host(headers: &HeaderMap, site: &Site) -> Result<(), Refusal> {
    let host = only_value(headers, &header::HOST);
    host.filter(|host| site.is_host(host))
        .map(|_| ())
        .ok_or(UNKNOWN_HOST)
}

fn check_origin(headers: &HeaderMap, site: &Site) -> Result<(), Refusal> {
    let origin = only_value(headers, &header::ORIGIN);
    origin
        .filter(|origin| site.is_origin(origin))
        .map(|_| ())
        .ok_or(WRONG_ORIGIN)
}

/// The value of a header that is there once.
pub(crate) fn only_value<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (Some(value), None) => value.to_str().ok(),
        _ => None,
    }
}

async fn login(request: Request<Incoming>, access: &Access) -> Result<Answer, Refusal> {
    let login: Login = read_as(request).await?;
    let token = access
        .login(&login.user, login.password)
        .await
        .map_err(|error| Refusal::internal(&error))?
        .ok_or(WRONG_LOGIN)?;
    let mut answer = json_answer(&json!({ "user": login.user }));
    set_cookie(&mut answer, COOKIE, &token, SESSION_LIFE)?;
    Ok(answer)
}

fn logout(headers: &HeaderMap, access: &Access) -> Result<Answer, Refusal> {
    if let Some(token) = cookie(headers, COOKIE) {
        access.logout(token);
    }
    let mut answer = json_answer(&json!({}));
    set_cookie(&mut answer, COOKIE, "", Duration::ZERO)?;
    Ok(answer)
}

/// Keeps the theme and the language in cookies, also before a login.
async fn preferences(request: Request<Incoming>) -> Result<Answer, Refusal> {
    let chosen: Preferences = read_as(request).await?;
    let mut answer = json_answer(&json!({}));
    for (name, value) in [
        (THEME_COOKIE, chosen.theme.map(Theme::name)),
        (LANGUAGE_COOKIE, chosen.language.map(Language::name)),
    ] {
        if let Some(value) = value {
            set_cookie(&mut answer, name, value, PREFERENCE_LIFE)?;
        }
    }
    Ok(answer)
}

fn set_cookie(answer: &mut Answer, name: &str, value: &str, life: Duration) -> Result<(), Refusal> {
    let cookie = format!(
        "{name}={value}; Path=/; Max-Age={}; HttpOnly; Secure; SameSite=Strict",
        life.as_secs()
    );
    let cookie = HeaderValue::from_str(&cookie).map_err(|error| Refusal::internal(&error))?;
    answer.headers_mut().append(header::SET_COOKIE, cookie);
    Ok(())
}

/// The value of the cookie `name` of the request.
pub(crate) fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(known, _)| *known == name)
        .map(|(_, value)| value)
}

/// The JSON body of `request`. What is wrong with it is not told, since the
/// body may hold a secret.
async fn read_as<T: DeserializeOwned>(request: Request<Incoming>) -> Result<T, Refusal> {
    let body = read_json(request).await?;
    serde_json::from_slice(&body).map_err(|_| BAD_REQUEST)
}

async fn read_json(request: Request<Incoming>) -> Result<Bytes, Refusal> {
    let kind = only_value(request.headers(), &header::CONTENT_TYPE).unwrap_or_default();
    let kind = kind.split(';').next().unwrap_or_default().trim();
    if !kind.eq_ignore_ascii_case("application/json") {
        return Err(NOT_JSON);
    }
    match Limited::new(request.into_body(), MAX_BODY).collect().await {
        Ok(body) => Ok(body.to_bytes()),
        Err(error) if error.is::<LengthLimitError>() => Err(TOO_LARGE),
        Err(_) => Err(BAD_REQUEST),
    }
}

#[cfg(test)]
#[path = "web_tests.rs"]
mod tests;
