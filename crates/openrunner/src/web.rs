//! The HTTP server of the web interface. It listens on a loopback address;
//! HTTPS and the address outside of the host come from a proxy in front of
//! it.
//!
//! A request is answered only under a name the server knows, so that a page
//! whose name was pointed at this host cannot use it, and a request that
//! changes something must come from a page of the server itself.

use std::cell::RefCell;
use std::convert::Infallible;
use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::rc::Rc;
use std::time::Duration;

use http_body_util::{BodyExt, Full, LengthLimitError, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::Instant;

use crate::access::{Access, SESSION_LIFE};
use crate::command::Terminal;
use crate::serve::turned;

const LOGIN: &str = "/api/login";
const LOGOUT: &str = "/api/logout";
const SESSION: &str = "/api/session";

/// The prefix binds the cookie to this one host name and to HTTPS.
const COOKIE: &str = "__Host-openrunner";

const MAX_CONNECTIONS: usize = 64;
const MAX_BODY: usize = 64 * 1024;
/// The most a connection keeps of a request that is read, headers included.
const MAX_BUFFER: usize = 16 * 1024;
/// How long a client may take to send the headers of its next request.
const HEADER_LIMIT: Duration = Duration::from_secs(10);
/// How long a request may take from its headers to its answer.
const REQUEST_LIMIT: Duration = Duration::from_secs(30);
/// The wait after a connection could not be taken, since the next one may
/// fail at once too.
const ACCEPT_WAIT: Duration = Duration::from_secs(1);

/// The headers of every answer.
const HEADERS: [(HeaderName, &str); 5] = [
    (
        header::CONTENT_SECURITY_POLICY,
        "default-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
    ),
    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    (header::X_FRAME_OPTIONS, "DENY"),
    (header::REFERRER_POLICY, "no-referrer"),
    (header::CACHE_CONTROL, "no-store"),
];

type Answer = Response<Full<Bytes>>;

/// A request that is not carried out. The code names the reason for the
/// page, which has the text in the language of the reader.
struct Refusal {
    status: StatusCode,
    code: &'static str,
    /// The one method the path takes, for a request with another.
    allow: Option<&'static str>,
    /// What failed in the server, for its log and not for the client.
    failure: Option<String>,
}

impl Refusal {
    const fn new(status: StatusCode, code: &'static str) -> Self {
        Self {
            status,
            code,
            allow: None,
            failure: None,
        }
    }

    fn internal(failure: &impl fmt::Display) -> Self {
        Self {
            failure: Some(failure.to_string()),
            ..Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal")
        }
    }
}

const BAD_REQUEST: Refusal = Refusal::new(StatusCode::BAD_REQUEST, "bad_request");
const WRONG_LOGIN: Refusal = Refusal::new(StatusCode::UNAUTHORIZED, "wrong_login");
const SIGNED_OUT: Refusal = Refusal::new(StatusCode::UNAUTHORIZED, "signed_out");
const UNKNOWN_HOST: Refusal = Refusal::new(StatusCode::FORBIDDEN, "unknown_host");
const WRONG_ORIGIN: Refusal = Refusal::new(StatusCode::FORBIDDEN, "wrong_origin");
const NOT_FOUND: Refusal = Refusal::new(StatusCode::NOT_FOUND, "not_found");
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
}

/// The names a browser on this host has for the server at `address`; it
/// leaves the default port out.
fn local_names(address: SocketAddr) -> [String; 2] {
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
    mut shutdown: watch::Receiver<bool>,
    terminal: &Rc<RefCell<T>>,
) -> io::Result<()> {
    let (failures, mut failed) = mpsc::unbounded_channel();
    let site = Rc::new(Site {
        access,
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
                .write_error(&format!("The web interface had an error: {failure}"))?;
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
    let mut answer = json_answer(&json!({ "error": refusal.code }));
    *answer.status_mut() = refusal.status;
    let headers = answer.headers_mut();
    headers.insert(header::CONNECTION, HeaderValue::from_static("close"));
    if let Some(allow) = refusal.allow {
        headers.insert(header::ALLOW, HeaderValue::from_static(allow));
    }
    answer
}

fn json_answer(value: &Value) -> Answer {
    let mut answer = Response::new(Full::new(Bytes::from(value.to_string())));
    answer.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    answer
}

async fn route(request: Request<Incoming>, site: &Site) -> Result<Answer, Refusal> {
    check_source(&request, site)?;
    let access = &site.access;
    match request.uri().path() {
        LOGIN => {
            check_method(&request, &Method::POST, "POST")?;
            login(request, access).await
        }
        LOGOUT => {
            check_method(&request, &Method::POST, "POST")?;
            logout(request.headers(), access)
        }
        SESSION => {
            check_method(&request, &Method::GET, "GET")?;
            session(request.headers(), access)
        }
        _ => Err(NOT_FOUND),
    }
}

fn check_method<B>(
    request: &Request<B>,
    method: &Method,
    allow: &'static str,
) -> Result<(), Refusal> {
    if request.method() == method {
        return Ok(());
    }
    Err(Refusal {
        allow: Some(allow),
        ..Refusal::new(StatusCode::METHOD_NOT_ALLOWED, "wrong_method")
    })
}

/// Refuses a request under another name than the server has, and one that
/// may change something and was not sent by a page of the server.
fn check_source<B>(request: &Request<B>, site: &Site) -> Result<(), Refusal> {
    let headers = request.headers();
    if !only_value(headers, &header::HOST).is_some_and(|host| site.is_host(host)) {
        return Err(UNKNOWN_HOST);
    }
    if matches!(*request.method(), Method::GET | Method::HEAD) {
        return Ok(());
    }
    if !only_value(headers, &header::ORIGIN).is_some_and(|origin| site.is_origin(origin)) {
        return Err(WRONG_ORIGIN);
    }
    Ok(())
}

/// The value of a header that is there once.
fn only_value<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (Some(value), None) => value.to_str().ok(),
        _ => None,
    }
}

async fn login(request: Request<Incoming>, access: &Access) -> Result<Answer, Refusal> {
    let body = read_json(request).await?;
    let login: Login = serde_json::from_slice(&body).map_err(|_| BAD_REQUEST)?;
    let token = access
        .login(&login.user, login.password)
        .await
        .map_err(|error| Refusal::internal(&error))?
        .ok_or(WRONG_LOGIN)?;
    signed_in(&login.user, &token)
}

fn logout(headers: &HeaderMap, access: &Access) -> Result<Answer, Refusal> {
    if let Some(token) = token(headers) {
        access.logout(token);
    }
    let mut answer = json_answer(&json!({}));
    set_cookie(&mut answer, "", Duration::ZERO)?;
    Ok(answer)
}

/// The user of the open session. The cookie is set again, so that it lasts
/// as long as the session does.
fn session(headers: &HeaderMap, access: &Access) -> Result<Answer, Refusal> {
    let token = token(headers).ok_or(SIGNED_OUT)?;
    let user = access.user(token).ok_or(SIGNED_OUT)?;
    signed_in(&user, token)
}

fn signed_in(user: &str, token: &str) -> Result<Answer, Refusal> {
    let mut answer = json_answer(&json!({ "user": user }));
    set_cookie(&mut answer, token, SESSION_LIFE)?;
    Ok(answer)
}

fn set_cookie(answer: &mut Answer, token: &str, life: Duration) -> Result<(), Refusal> {
    let cookie = format!(
        "{COOKIE}={token}; Path=/; Max-Age={}; HttpOnly; Secure; SameSite=Strict",
        life.as_secs()
    );
    let cookie = HeaderValue::from_str(&cookie).map_err(|error| Refusal::internal(&error))?;
    answer.headers_mut().insert(header::SET_COOKIE, cookie);
    Ok(())
}

/// The session token of the request.
fn token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == COOKIE)
        .map(|(_, token)| token)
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
