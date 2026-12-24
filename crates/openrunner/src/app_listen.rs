//! The command `app connect`. It serves the pages that connect a GitHub App
//! on a port of this host until GitHub sent the browser of the admin back,
//! so the code of the App reaches no other server. The browser is on this
//! host or reaches the port through a tunnel.

use std::convert::Infallible;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::rc::Rc;
use std::time::Duration;

use hyper::body::Incoming;
use hyper::header::{self, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use openrunner_protocol::github::Api;
use reqwest::Client;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::app_connect::{CREATED, Created, Pending, START, STATE_LIFE, exchange};
use crate::app_page::{self, STYLE_PATH, Told};
use crate::command::Terminal;
use crate::github_app::{AppStore, AppStoreError, ConnectedApp};
use crate::password::PasswordError;
use crate::serve::one_line;
use crate::web::{ACCEPT_WAIT, Answer, HEADER_LIMIT, HEADERS, MAX_BUFFER, local_names, only_value};

const MAX_CONNECTIONS: usize = 16;
/// How long the browser may take to read the page that tells the end.
const LAST_ANSWER: Duration = Duration::from_secs(5);

const TAKEN: &str = "This server has a GitHub App already.";
const NOT_CONNECTED: &str = "No GitHub App was connected within one hour. Nothing was changed \
                             on this server.";
const APP_LEFT: &str = "If your GitHub account shows the new App under Settings > Developer \
                        settings > GitHub Apps, delete it there before you start again.";

/// How the exchange of the code ended; the text tells why it failed.
type Ended = Result<ConnectedApp, String>;

/// What each connection needs of the command.
struct Flow {
    pending: Pending,
    /// The `host:port` names of the listener.
    names: [String; 2],
    api: Api,
    client: Client,
    apps: AppStore,
    ended: mpsc::UnboundedSender<Ended>,
    /// Gets a word each time a page asks for its style.
    styled: mpsc::UnboundedSender<()>,
}

/// The command `app connect` for the server `machine`: writes the address
/// of the page that registers the App, serves that page and takes the App
/// when GitHub sends the browser back. Returns whether the server has the
/// App now. It runs in a `LocalSet`.
///
/// # Errors
///
/// Fails when the terminal cannot be used, no port can be opened or the
/// system gives no random bytes.
pub async fn connect<T: Terminal>(
    api: &Api,
    client: &Client,
    apps: &AppStore,
    machine: &str,
    terminal: &mut T,
) -> Result<bool, PasswordError> {
    // GitHub registers the App before the server gets it, so no address is
    // written while the server could not keep the App.
    if let Err(error) = apps.check_room() {
        terminal.write_error(&match error {
            AppStoreError::Connected => TAKEN.to_owned(),
            other => format!("This server cannot keep a GitHub App: {other}."),
        })?;
        return Ok(false);
    }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let names = local_names(address);
    let pending = Pending::default();
    let start = pending.open_page(machine, &format!("http://{}", names[0]))?;
    let (ended, end) = mpsc::unbounded_channel();
    let (styled, style) = mpsc::unbounded_channel();
    let flow = Rc::new(Flow {
        pending,
        names,
        api: api.clone(),
        client: client.clone(),
        apps: apps.clone(),
        ended,
        styled,
    });
    let mut ends = Ends { end, styled: style };
    terminal.write(&invitation(&start, address.port()))?;
    let served = tokio::time::timeout(STATE_LIFE, serve(&listener, &flow, &mut ends)).await;
    Ok(tell(served.ok(), terminal)?)
}

/// What the admin does with the address `start` of the page on `port`.
fn invitation(start: &str, port: u16) -> String {
    format!(
        "Open this address in a browser on this computer:\n\n  {start}\n\n\
         From another computer, open a tunnel to this server first and keep it open. Write \
         the name that you use for this server with ssh in the place of SERVER:\n\n  \
         ssh -L {port}:127.0.0.1:{port} SERVER\n\n\
         GitHub registers an App for this server in your account and sends the browser back \
         to this address. The command ends then, or after one hour.\n"
    )
}

/// What the connections tell the command.
struct Ends {
    end: mpsc::UnboundedReceiver<Ended>,
    styled: mpsc::UnboundedReceiver<()>,
}

/// Serves the pages until the code of the App was exchanged and the browser
/// has the page that tells so.
async fn serve(listener: &TcpListener, flow: &Rc<Flow>, ends: &mut Ends) -> Ended {
    let mut connections = JoinSet::new();
    let ended = loop {
        tokio::select! {
            Some(ended) = ends.end.recv() => break ended,
            Some(_) = connections.join_next() => {}
            accepted = listener.accept(), if connections.len() < MAX_CONNECTIONS => {
                admit(accepted, &mut connections, flow).await;
            }
        }
    };
    // The style that the pages before the end asked for.
    while ends.styled.try_recv().is_ok() {}
    let last = last_page(listener, flow, &mut ends.styled, &mut connections);
    tokio::time::timeout(LAST_ANSWER, last).await.ok();
    ended
}

/// Serves the browser that reads the page that tells the end: that page
/// asks for its style on a connection of its own.
async fn last_page(
    listener: &TcpListener,
    flow: &Rc<Flow>,
    styled: &mut mpsc::UnboundedReceiver<()>,
    connections: &mut JoinSet<()>,
) {
    loop {
        tokio::select! {
            Some(()) = styled.recv() => break,
            Some(_) = connections.join_next() => {}
            accepted = listener.accept(), if connections.len() < MAX_CONNECTIONS => {
                admit(accepted, connections, flow).await;
            }
        }
    }
    while connections.join_next().await.is_some() {}
}

/// Serves the connection that was accepted.
async fn admit(
    accepted: io::Result<(TcpStream, SocketAddr)>,
    connections: &mut JoinSet<()>,
    flow: &Rc<Flow>,
) {
    match accepted {
        Ok((stream, _)) => {
            connections.spawn_local(serve_connection(stream, Rc::clone(flow)));
        }
        // The next connection may fail at once too.
        Err(_) => tokio::time::sleep(ACCEPT_WAIT).await,
    }
}

/// Answers one request of the connection and closes it.
async fn serve_connection(stream: TcpStream, flow: Rc<Flow>) {
    let service = service_fn(|request| {
        let flow = Rc::clone(&flow);
        async move { Ok::<_, Infallible>(answer(&request, &flow).await) }
    });
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_LIMIT)
        .max_buf_size(MAX_BUFFER)
        .keep_alive(false)
        .serve_connection(TokioIo::new(stream), service);
    // It fails when the client goes away or sends no request, and then
    // nobody is left to answer.
    connection.await.ok();
}

async fn answer(request: &Request<Incoming>, flow: &Flow) -> Answer {
    let mut answer = if is_ours(request, flow) && request.uri().path() == STYLE_PATH {
        // The receiver is gone only when the command ends.
        flow.styled.send(()).ok();
        app_page::style()
    } else {
        let (status, told) = told(request, flow).await;
        told.answer(status, request.headers())
    };
    for (name, value) in HEADERS {
        answer
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    answer
}

/// Whether a browser asks for a page under a name of this listener. A page
/// of another site that knows the port has another name for it.
fn is_ours<B>(request: &Request<B>, flow: &Flow) -> bool {
    let host = only_value(request.headers(), &header::HOST);
    let named = host.is_some_and(|host| flow.names.iter().any(|name| name == host));
    named && request.method() == Method::GET
}

/// What the request is told. The answer of GitHub to the form that is out
/// is exchanged for the App, once.
async fn told<B>(request: &Request<B>, flow: &Flow) -> (StatusCode, Told) {
    const UNKNOWN: (StatusCode, Told) = (StatusCode::NOT_FOUND, Told::Unknown);
    if !is_ours(request, flow) {
        return UNKNOWN;
    }
    let path = request.uri().path();
    if let Some(secret) = path.strip_prefix(START) {
        let form = flow.pending.page(secret);
        return form.map_or(UNKNOWN, |form| (StatusCode::OK, Told::Start(form)));
    }
    let created = request.uri().query().and_then(Created::of_query);
    let created = created.filter(|created| path == CREATED && flow.pending.holds(&created.state));
    let Some(created) = created else {
        return UNKNOWN;
    };
    flow.pending.end();
    let exchanged = exchange(&flow.api, &flow.client, &flow.apps, &created.code).await;
    // The answer of a server may repeat the code and hold any character.
    let exchanged =
        exchanged.map_err(|error| one_line(&error.to_string().replace(&created.code, "***")));
    let told = match &exchanged {
        Ok(app) => (StatusCode::OK, Told::Connected(app.clone())),
        Err(_) => (StatusCode::BAD_GATEWAY, Told::Failed),
    };
    // The receiver is gone only when the command ends.
    flow.ended.send(exchanged).ok();
    told
}

/// Writes how the command ended; whether the server has the App.
fn tell<T: Terminal>(ended: Option<Ended>, terminal: &mut T) -> io::Result<bool> {
    match ended {
        Some(Ok(app)) => {
            terminal.write(&format!(
                "The GitHub App {} of {} is connected.\nChoose its repositories: {}\n",
                one_line(&app.slug),
                one_line(&app.owner),
                app.install()
            ))?;
            Ok(true)
        }
        Some(Err(error)) => {
            terminal.write_error(&format!("The GitHub App was not connected: {error}."))?;
            terminal.write_error(APP_LEFT)?;
            Ok(false)
        }
        None => {
            terminal.write_error(NOT_CONNECTED)?;
            terminal.write_error(APP_LEFT)?;
            Ok(false)
        }
    }
}

#[cfg(test)]
#[path = "app_listen_tests.rs"]
mod tests;
