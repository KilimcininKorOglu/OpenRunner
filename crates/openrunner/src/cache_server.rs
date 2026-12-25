//! The local cache server: it keeps the dependency caches of the jobs on the
//! disk of this machine.
//!
//! A job gets an address with a secret of its own in the path. The secret is
//! the only thing that opens the server, since every container of the machine
//! reaches the port. It ends with the job. What a job may read and write comes
//! from the token in the message of the job, never from a request.
//!
//! The server listens on the address of the bridge network of docker, which
//! the host and the containers both reach, or on the loopback address. It
//! starts with the first job that uses it.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::convert::Infallible;
use std::fs::{File, OpenOptions};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
#[cfg(unix)]
use std::os::unix::fs::FileExt as _;
#[cfg(windows)]
use std::os::windows::fs::FileExt as _;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, ready};
use std::time::{Duration, SystemTime};

use http_body_util::{BodyExt as _, Limited};
use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use openrunner_protocol::guid::new_guid;
use openrunner_protocol::timestamp::iso_utc;
use openrunner_worker::which::{self, WhichError};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, mpsc, watch};
use tokio::task::JoinSet;

use crate::app::lookup;
use crate::auth_migration::token_claims;
use crate::cache_store::{self, Found, Record, Refused, Store};
use crate::doctor::ask_docker;
use crate::token;

const API: &str = "_apis/artifactcache/";

/// The addresses of the bridge network of docker, each with its subnet.
const BRIDGE: &str = r#"network inspect bridge --format "{{range .IPAM.Config}}{{println .Gateway .Subnet}}{{end}}""#;
const DOCKER_LIMIT: Duration = Duration::from_secs(10);

/// The name of the host in a container when docker runs in a virtual machine.
const DESKTOP_HOST: &str = "host.docker.internal";

const MAX_CONNECTIONS: usize = 256;
const MAX_JSON: usize = 16 * 1024;
const MAX_BUFFER: usize = 128 * 1024;
const MAX_KEYS: usize = 64;

/// How long a client may take for a request head, also for the next one on an
/// open connection.
const HEADER_LIMIT: Duration = Duration::from_secs(60);

/// How long a client may take for the next piece of a body.
const BODY_LIMIT: Duration = Duration::from_secs(60);

/// The wait after a connection that could not be accepted.
const ACCEPT_WAIT: Duration = Duration::from_secs(1);

const READ_SIZE: usize = 128 * 1024;

/// The pieces of a body that wait for the disk or the network.
const PIECES: usize = 2;

/// The most failures that wait for a job to report them.
const MAX_FAILURES: usize = 20;

const READ: u32 = 1;
const WRITE: u32 = 2;

/// Which jobs use the local cache server.
#[derive(Clone, Default)]
pub struct CacheServing {
    /// None in a process that does not own the data directory.
    pub server: Option<CacheServer>,
    pub is_on: bool,
    /// The registrations with a value of their own.
    pub registrations: BTreeMap<String, bool>,
    /// The use of the server by the job that has these settings.
    pub lease: Option<Rc<Lease>>,
}

impl CacheServing {
    /// The server, when the jobs of `registration` use it.
    #[must_use]
    pub fn server_for(&self, registration: &str) -> Option<&CacheServer> {
        let own = self.registrations.get(registration).copied();
        self.server.as_ref().filter(|_| own.unwrap_or(self.is_on))
    }
}

/// The local cache server; a clone is the same server.
#[derive(Clone)]
pub struct CacheServer(Rc<Shared>);

struct Shared {
    dir: PathBuf,
    max_bytes: Cell<u64>,
    /// None until the first job uses the server.
    store: RefCell<Option<Store>>,
    /// The address it listens on; held while the server starts.
    address: Mutex<Option<SocketAddr>>,
    /// The running jobs that use the server, each by its secret.
    leases: RefCell<HashMap<String, Rc<Session>>>,
    /// Takes the directories that go away; none until the entries are read.
    removals: RefCell<Option<mpsc::UnboundedSender<PathBuf>>>,
    failures: RefCell<Vec<String>>,
}

/// What a running job may do.
struct Session {
    access: Access,
    uploads: RefCell<BTreeSet<u64>>,
    /// True once the job ended, which cuts its connections.
    ended: watch::Sender<bool>,
}

/// The repository of a job and the refs whose entries it may use.
#[derive(Debug, PartialEq, Eq)]
struct Access {
    repository: String,
    readable: Vec<String>,
    writable: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Scope {
    scope: String,
    permission: u32,
}

/// The use of the server by one job. The secret stops working when it is
/// dropped.
pub struct Lease {
    server: CacheServer,
    address: SocketAddr,
    secret: String,
}

impl CacheServer {
    /// The server that keeps its entries in `dir`, at most `max_bytes`.
    #[must_use]
    pub fn new(dir: PathBuf, max_bytes: u64) -> Self {
        Self(Rc::new(Shared {
            dir,
            max_bytes: Cell::new(max_bytes),
            store: RefCell::new(None),
            address: Mutex::new(None),
            leases: RefCell::default(),
            removals: RefCell::default(),
            failures: RefCell::default(),
        }))
    }

    /// The directory of the entries.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.0.dir
    }

    /// Puts another limit in use; what is over it goes at once.
    pub fn set_max_bytes(&self, max_bytes: u64) {
        self.0.max_bytes.set(max_bytes);
        let removed = match &mut *self.0.store.borrow_mut() {
            Some(store) => store.set_max_bytes(max_bytes),
            None => Vec::new(),
        };
        self.remove(removed);
    }

    /// Gives a job the use of the server. `token` is the token in the message
    /// of the job, `mode` the cache mode there, and `env` leads to docker.
    ///
    /// # Errors
    ///
    /// Tells why the server cannot be used.
    pub async fn open(
        &self,
        token: &str,
        mode: Option<&str>,
        env: &[(String, String)],
    ) -> Result<Lease, String> {
        let access = access_of(token, mode)?;
        let address = self.start(env).await?;
        let secret = token::random().map_err(|error| error.to_string())?;
        let session = Session {
            access,
            uploads: RefCell::default(),
            ended: watch::Sender::new(false),
        };
        let mut leases = self.0.leases.borrow_mut();
        leases.insert(secret.clone(), Rc::new(session));
        Ok(Lease {
            server: self.clone(),
            address,
            secret,
        })
    }

    /// Reads the entries and listens, unless it does already.
    async fn start(&self, env: &[(String, String)]) -> Result<SocketAddr, String> {
        let mut address = self.0.address.lock().await;
        if let Some(address) = *address {
            return Ok(address);
        }
        if self.0.store.borrow().is_none() {
            let (dir, max_bytes) = (self.0.dir.clone(), self.0.max_bytes.get());
            let store = on_disk(move || Store::load(&dir, max_bytes)).await;
            let store = store.map_err(|error| format!("its files cannot be read: {error}"))?;
            self.0.store.replace(Some(store));
            let (removals, removed) = mpsc::unbounded_channel();
            self.0.removals.replace(Some(removals));
            tokio::task::spawn_local(remove_all(removed, self.clone()));
            self.set_max_bytes(self.0.max_bytes.get());
        }
        let ip = listen_ip(env).await?;
        let failed = |error| format!("it cannot listen on {ip}: {error}");
        let listener = TcpListener::bind((ip, 0)).await.map_err(failed)?;
        let bound = listener.local_addr().map_err(failed)?;
        tokio::task::spawn_local(serve(listener, self.clone()));
        *address = Some(bound);
        Ok(bound)
    }

    /// Runs `work` on the index, which a job has only after it was read.
    fn with_store<T>(&self, work: impl FnOnce(&mut Store) -> T) -> Result<T, Refusal> {
        let mut store = self.0.store.borrow_mut();
        store.as_mut().map(work).ok_or(NOT_FOUND)
    }

    /// Removes `dirs` without waiting for it.
    fn remove(&self, dirs: impl IntoIterator<Item = PathBuf>) {
        if let Some(removals) = &*self.0.removals.borrow() {
            for dir in dirs {
                // The receiver is gone only when the process ends. The next
                // one removes what is left.
                removals.send(dir).ok();
            }
        }
    }

    /// Keeps `failure` for the end of a job, which reports it.
    fn failed(&self, failure: String) {
        let mut failures = self.0.failures.borrow_mut();
        if failures.len() < MAX_FAILURES && !failures.contains(&failure) {
            failures.push(failure);
        }
    }
}

impl Lease {
    /// The base address of the server under the name `host`.
    #[must_use]
    pub fn url(&self, host: &str) -> String {
        format!("http://{host}:{}/{}/", self.address.port(), self.secret)
    }

    /// The name of the server for a process of the job, `in_container` or on
    /// the host. A container does not reach the loopback address of the host,
    /// except where docker runs in a virtual machine and has a name for it.
    #[must_use]
    pub fn host(&self, in_container: bool) -> Option<String> {
        if !in_container || !self.address.ip().is_loopback() {
            return Some(self.address.ip().to_string());
        }
        cfg!(target_os = "macos").then(|| DESKTOP_HOST.to_owned())
    }

    /// The part of the address that no log may show.
    #[must_use]
    pub fn secret(&self) -> &str {
        &self.secret
    }

    /// Takes the failures of the server that no job reported yet.
    #[must_use]
    pub fn take_failures(&self) -> Vec<String> {
        self.server.0.failures.take()
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let shared = &self.server.0;
        let session = shared.leases.borrow_mut().remove(&self.secret);
        let Some(session) = session else {
            return;
        };
        session.ended.send_replace(true);
        let uploads = session.uploads.take();
        let left = self.server.with_store(|store| {
            let dirs = uploads.into_iter().filter_map(|id| store.drop_upload(id));
            dirs.collect::<Vec<_>>()
        });
        self.server.remove(left.unwrap_or_default());
    }
}

/// Removes each directory that `dirs` brings.
async fn remove_all(mut dirs: mpsc::UnboundedReceiver<PathBuf>, server: CacheServer) {
    while let Some(dir) = dirs.recv().await {
        if let Err(error) = on_disk(move || cache_store::remove(&dir)).await {
            server.failed(format!("a cache entry could not be removed: {error}"));
        }
    }
}

/// What the token of a job lets it do under the cache `mode`.
fn access_of(token: &str, mode: Option<&str>) -> Result<Access, String> {
    let claims = token_claims(token)?;
    let claim = |name: &str| claims.iter().find(|(key, _)| key == name);
    let repository = claim("repository_id")
        .map(|(_, id)| id.clone())
        .filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
        .ok_or("the token of the job names no repository")?;
    let (_, scopes) = claim("ac").ok_or("the token of the job has no cache permissions")?;
    let scopes: Vec<Scope> = serde_json::from_str(scopes)
        .map_err(|_| "the cache permissions of the job cannot be read".to_owned())?;
    let mode = mode.unwrap_or_default().trim().to_ascii_lowercase();
    let can_read = !matches!(mode.as_str(), "none" | "write-only");
    let can_write = !matches!(mode.as_str(), "none" | "read");
    let has = |scope: &&Scope, permission| scope.permission & permission != 0;
    let writable = scopes.iter().find(|scope| can_write && has(scope, WRITE));
    let readable = scopes.iter().filter(|scope| can_read && has(scope, READ));
    Ok(Access {
        repository,
        writable: writable.map(|scope| scope.scope.clone()),
        readable: readable.map(|scope| scope.scope.clone()).collect(),
    })
}

/// The address that the host and the containers reach; the loopback address
/// without docker, and where docker runs in a virtual machine. A docker that
/// does not answer is an error, so that a later job asks again.
async fn listen_ip(env: &[(String, String)]) -> Result<IpAddr, String> {
    if cfg!(target_os = "macos") || !has_docker(env) {
        return Ok(IpAddr::V4(Ipv4Addr::LOCALHOST));
    }
    let (_, lines) = ask_docker(env, BRIDGE, DOCKER_LIMIT).await?;
    let bridge = bridge_ip(&lines).ok_or("the bridge network of docker has no IPv4 address")?;
    Ok(IpAddr::V4(bridge))
}

/// Whether `env` leads to a docker program.
fn has_docker(env: &[(String, String)]) -> bool {
    let variable = |name: &str| lookup(env, name);
    let found = which::find_docker(variable("PATH").as_deref(), "/", &variable);
    !matches!(found, Err(WhichError::NotFound(_)))
}

/// The IPv4 address of the host in the answer to [`BRIDGE`]. Docker leaves the
/// gateway out in some versions; it is the first address of the subnet then.
fn bridge_ip(lines: &[String]) -> Option<Ipv4Addr> {
    let words = || lines.iter().flat_map(|line| line.split_whitespace());
    let gateway = words().find_map(|word| word.parse::<Ipv4Addr>().ok());
    let first = || {
        let mut subnets = words().filter_map(|word| word.split_once('/'));
        let subnet = subnets.find_map(|(subnet, _)| subnet.parse::<Ipv4Addr>().ok())?;
        u32::from(subnet).checked_add(1).map(Ipv4Addr::from)
    };
    gateway.or_else(first)
}

/// Runs `work`, which waits for the disk, off the runtime thread.
async fn on_disk<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(io::Error::other)?
}

async fn serve(listener: TcpListener, server: CacheServer) {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            Some(ended) = connections.join_next() => {
                if let Err(error) = ended {
                    server.failed(format!("a connection failed: {error}"));
                }
            }
            accepted = listener.accept(), if connections.len() < MAX_CONNECTIONS => {
                match accepted {
                    Ok((stream, _)) => {
                        connections.spawn_local(serve_connection(stream, server.clone()));
                    }
                    Err(error) => {
                        server.failed(format!("a connection could not be accepted: {error}"));
                        tokio::time::sleep(ACCEPT_WAIT).await;
                    }
                }
            }
        }
    }
}

/// Answers the requests of one connection until it closes or the job that uses
/// it ends.
async fn serve_connection(stream: TcpStream, server: CacheServer) {
    let user = watch::Sender::new(None);
    let mut seen = user.subscribe();
    let service = service_fn(|request| {
        let (server, user) = (server.clone(), &user);
        async move { Ok::<_, Infallible>(answer(request, &server, user).await) }
    });
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_LIMIT)
        .max_buf_size(MAX_BUFFER)
        .serve_connection(TokioIo::new(stream), service);
    tokio::select! {
        // It fails when the client goes away, and then nobody is left to
        // answer.
        _ = connection => {}
        () = job_ended(&mut seen) => {}
    }
}

/// Tells when the job ends that uses a connection; none before its first
/// request.
type Owner = Option<watch::Receiver<bool>>;

/// Waits until a job uses the connection and then until that job ends.
async fn job_ended(user: &mut watch::Receiver<Owner>) {
    let job = match user.wait_for(Option::is_some).await {
        Ok(job) => job.clone(),
        Err(_) => None,
    };
    if let Some(mut ended) = job {
        // Without its sender the job is gone too.
        ended.wait_for(|has_ended| *has_ended).await.ok();
    }
}

type Answer = Response<Content>;

/// Why a request is refused.
struct Refusal {
    status: StatusCode,
    kind: &'static str,
    message: String,
}

const NOT_FOUND: Refusal = Refusal {
    status: StatusCode::NOT_FOUND,
    kind: "NotFoundException",
    message: String::new(),
};

impl Refusal {
    fn invalid(message: &str) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            kind: "InvalidRequestException",
            message: message.to_owned(),
        }
    }

    fn denied(what: &str) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            kind: "AccessDeniedException",
            message: format!("cache {what} denied: the job has no permission for it"),
        }
    }
}

impl From<Refused> for Refusal {
    fn from(refused: Refused) -> Self {
        let (status, kind) = match refused {
            Refused::AlreadyExists => (
                StatusCode::CONFLICT,
                "ArtifactCacheItemAlreadyExistsException",
            ),
            Refused::Unknown => (StatusCode::NOT_FOUND, "NotFoundException"),
            Refused::TooLarge | Refused::TooMany | Refused::Invalid(_) => {
                (StatusCode::BAD_REQUEST, "InvalidRequestException")
            }
        };
        Self {
            status,
            kind,
            message: refused.to_string(),
        }
    }
}

async fn answer(
    request: Request<Incoming>,
    server: &CacheServer,
    owner: &watch::Sender<Owner>,
) -> Answer {
    let path = request.uri().path().to_owned();
    let mut parts = path.trim_start_matches('/').splitn(2, '/');
    let secret = parts.next().unwrap_or_default();
    let session = server.0.leases.borrow().get(secret).cloned();
    let resource = parts.next().and_then(|rest| rest.strip_prefix(API));
    let routed = match (session, resource) {
        (Some(session), Some(resource)) => {
            owner.send_replace(Some(session.ended.subscribe()));
            let job = Job {
                server,
                session: &session,
                base: format!("/{secret}/{API}"),
            };
            job.route(request, resource).await
        }
        _ => Err(NOT_FOUND),
    };
    routed.unwrap_or_else(|refusal| refused(&refusal))
}

/// The answer to a refused request. It closes the connection, because the body
/// of the request may not be read.
fn refused(refusal: &Refusal) -> Answer {
    let body = json!({ "typeKey": refusal.kind, "message": refusal.message });
    let mut answer = json_answer(refusal.status, &body);
    let close = HeaderValue::from_static("close");
    answer.headers_mut().insert(header::CONNECTION, close);
    answer
}

fn json_answer(status: StatusCode, value: &Value) -> Answer {
    let mut answer = Response::new(Content::Text(Some(value.to_string().into())));
    *answer.status_mut() = status;
    let kind = HeaderValue::from_static("application/json");
    answer.headers_mut().insert(header::CONTENT_TYPE, kind);
    answer
}

fn empty(status: StatusCode) -> Answer {
    let mut answer = Response::new(Content::Text(None));
    *answer.status_mut() = status;
    answer
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Reserve {
    key: String,
    version: String,
    cache_size: Option<u64>,
}

#[derive(Deserialize)]
struct Commit {
    size: u64,
}

/// A request of a job.
struct Job<'a> {
    server: &'a CacheServer,
    session: &'a Session,
    /// The path before the resource.
    base: String,
}

impl Job<'_> {
    async fn route(&self, request: Request<Incoming>, resource: &str) -> Result<Answer, Refusal> {
        let (kind, id) = match resource.split_once('/') {
            Some((kind, id)) => (kind, Some(id.parse().map_err(|_| NOT_FOUND)?)),
            None => (resource, None),
        };
        match (request.method(), kind, id) {
            (&Method::GET, "cache", None) => self.find(&request),
            (&Method::GET, "caches", None) => self.list(&request),
            (&Method::POST, "caches", None) => self.reserve(request).await,
            (&Method::PATCH, "caches", Some(id)) => self.write(id, request).await,
            (&Method::POST, "caches", Some(id)) => self.commit(id, request).await,
            (&Method::GET | &Method::HEAD, "artifacts", Some(id)) => self.read(id, &request).await,
            _ => Err(NOT_FOUND),
        }
    }

    /// The refs whose entries the job may read.
    fn readable(&self) -> Result<Vec<&str>, Refusal> {
        let scopes = &self.session.access.readable;
        if scopes.is_empty() {
            return Err(Refusal::denied("read"));
        }
        Ok(scopes.iter().map(String::as_str).collect())
    }

    fn find(&self, request: &Request<Incoming>) -> Result<Answer, Refusal> {
        let scopes = self.readable()?;
        let keys = parameter(request, "keys").unwrap_or_default();
        let version = parameter(request, "version").unwrap_or_default();
        let keys: Vec<&str> = keys.split(',').map(str::trim).collect();
        if keys.len() > MAX_KEYS {
            return Err(Refusal::invalid("too many keys"));
        }
        let repository = &self.session.access.repository;
        let found = self.server.with_store(|store| {
            let wanted = (keys.as_slice(), version.as_str());
            store.find(repository, &scopes, wanted, SystemTime::now())
        })?;
        let Some(Found { id, record, .. }) = found else {
            return Ok(empty(StatusCode::NO_CONTENT));
        };
        // The client reached the server under this name, so it is right for
        // the archive too.
        let host = request.headers().get(header::HOST);
        let host = host.and_then(|host| host.to_str().ok());
        let host = host.ok_or_else(|| Refusal::invalid("the request has no host"))?;
        let mut answer = shown(&record);
        answer["archiveLocation"] = format!("http://{host}{}artifacts/{id}", self.base).into();
        Ok(json_answer(StatusCode::OK, &answer))
    }

    fn list(&self, request: &Request<Incoming>) -> Result<Answer, Refusal> {
        let scopes = self.readable()?;
        let key = parameter(request, "key").unwrap_or_default();
        let repository = &self.session.access.repository;
        let records = self
            .server
            .with_store(|store| store.list(repository, &scopes, &key))?;
        let caches: Vec<Value> = records.iter().map(shown).collect();
        let answer = json!({ "totalCount": caches.len(), "artifactCaches": caches });
        Ok(json_answer(StatusCode::OK, &answer))
    }

    async fn reserve(&self, request: Request<Incoming>) -> Result<Answer, Refusal> {
        let access = &self.session.access;
        let scope = access.writable.clone();
        let scope = scope.ok_or_else(|| Refusal::denied("write"))?;
        let wanted: Reserve = read_json(request).await?;
        let record = Record {
            repository: access.repository.clone(),
            scope,
            key: wanted.key,
            version: wanted.version,
            size: wanted.cache_size.unwrap_or_default(),
            created: SystemTime::now(),
        };
        let name = new_guid().map_err(|error| self.failure(&error))?;
        let reserved = self
            .server
            .with_store(|store| store.reserve(record, &name))?;
        let (id, dir, removed) = reserved?;
        self.session.uploads.borrow_mut().insert(id);
        self.server.remove(removed);
        if let Err(error) = on_disk(move || cache_store::create_upload(&dir)).await {
            self.give_up(id);
            return Err(self.failure(&error));
        }
        Ok(json_answer(StatusCode::CREATED, &json!({ "cacheId": id })))
    }

    /// The upload `id` when it is one of this job.
    fn own(&self, id: u64) -> Result<u64, Refusal> {
        let is_own = self.session.uploads.borrow().contains(&id);
        is_own.then_some(id).ok_or(NOT_FOUND)
    }

    async fn write(&self, id: u64, request: Request<Incoming>) -> Result<Answer, Refusal> {
        let id = self.own(id)?;
        let (start, end) = content_range(request.headers())
            .ok_or_else(|| Refusal::invalid("the content range is not valid"))?;
        let begun = self
            .server
            .with_store(|store| store.begin_part(id, start, end))?;
        let (archive, removed) = begun?;
        self.server.remove(removed);
        let (pieces, received) = mpsc::channel(PIECES);
        let writing = on_disk(move || write_pieces(&archive, start, received));
        let sending = send_pieces(request.into_body(), end - start, pieces);
        let (written, sent) = tokio::join!(writing, sending);
        written.map_err(|error| self.failure(&error))?;
        sent?;
        self.server
            .with_store(|store| store.finish_part(id, start))?;
        Ok(empty(StatusCode::NO_CONTENT))
    }

    async fn commit(&self, id: u64, request: Request<Incoming>) -> Result<Answer, Refusal> {
        let id = self.own(id)?;
        let Commit { size } = read_json(request).await?;
        let now = SystemTime::now();
        let finished = self
            .server
            .with_store(|store| store.close(id, size, now))??;
        // The end of the job must not remove what is moved now.
        self.session.uploads.borrow_mut().remove(&id);
        let server = self.server.clone();
        let kept = tokio::task::spawn_local(async move {
            let kept = on_disk(move || finished.keep().map(|()| finished)).await;
            match kept {
                Ok(finished) => server.with_store(|store| store.add(id, finished)).is_ok(),
                Err(error) => {
                    server.failed(format!("a cache entry could not be written: {error}"));
                    let left = server.with_store(|store| store.drop_upload(id));
                    server.remove(left.ok().flatten());
                    false
                }
            }
        });
        if kept.await.is_ok_and(|kept| kept) {
            Ok(empty(StatusCode::NO_CONTENT))
        } else {
            Err(internal())
        }
    }

    async fn read(&self, id: u64, request: &Request<Incoming>) -> Result<Answer, Refusal> {
        let scopes = self.readable()?;
        let repository = &self.session.access.repository;
        let found = self
            .server
            .with_store(|store| store.get(id, repository, &scopes))?;
        let Found {
            record, archive, ..
        } = found.ok_or(NOT_FOUND)?;
        let range = request.headers().get(header::RANGE);
        let range = range.and_then(|range| byte_range(range.to_str().ok()?));
        if range.is_some_and(|(start, _)| start >= record.size) {
            let mut answer = empty(StatusCode::RANGE_NOT_SATISFIABLE);
            set_range(&mut answer, &format!("bytes */{}", record.size))?;
            return Ok(answer);
        }
        let file = on_disk(move || open_used(&archive)).await;
        let file = file.map_err(|error| self.failure(&error))?;
        let is_head = request.method() == Method::HEAD;
        archive_answer(file, record.size, range, is_head)
    }

    /// Forgets the upload `id` of this job.
    fn give_up(&self, id: u64) {
        self.session.uploads.borrow_mut().remove(&id);
        let left = self.server.with_store(|store| store.drop_upload(id));
        self.server.remove(left.ok().flatten());
    }

    /// Keeps `error` for the service log; the client learns only that it is
    /// there.
    fn failure(&self, error: &dyn std::fmt::Display) -> Refusal {
        self.server.failed(format!("a request failed: {error}"));
        internal()
    }
}

fn internal() -> Refusal {
    Refusal {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        kind: "InternalServerException",
        message: "the cache server had an error".to_owned(),
    }
}

/// `record` as a client reads it.
fn shown(record: &Record) -> Value {
    json!({
        "cacheKey": record.key,
        "cacheVersion": record.version,
        "scope": record.scope,
        "cacheSize": record.size,
        "creationTime": iso_utc(record.created),
    })
}

/// The answer with the bytes `range` of the archive `file`, which starts
/// before its end `size`, or with all of them without one.
fn archive_answer(
    file: File,
    size: u64,
    range: Option<(u64, u64)>,
    is_head: bool,
) -> Result<Answer, Refusal> {
    let (start, end) = range.map_or((0, size), |(start, end)| (start, end.min(size)));
    let mut answer = Response::new(Content::file(file, (start, end), is_head));
    let headers = answer.headers_mut();
    let kind = HeaderValue::from_static("application/octet-stream");
    headers.insert(header::CONTENT_TYPE, kind);
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(end - start));
    if range.is_some() {
        *answer.status_mut() = StatusCode::PARTIAL_CONTENT;
        set_range(&mut answer, &format!("bytes {start}-{}/{size}", end - 1))?;
    }
    Ok(answer)
}

fn set_range(answer: &mut Answer, range: &str) -> Result<(), Refusal> {
    let range = HeaderValue::from_str(range).map_err(|_| internal())?;
    answer.headers_mut().insert(header::CONTENT_RANGE, range);
    Ok(())
}

/// The value of `name` in the query of `request`.
fn parameter(request: &Request<Incoming>, name: &str) -> Option<String> {
    let query = request.uri().query()?;
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

async fn read_json<T: DeserializeOwned>(request: Request<Incoming>) -> Result<T, Refusal> {
    let body = Limited::new(request.into_body(), MAX_JSON).collect();
    let body = tokio::time::timeout(BODY_LIMIT, body).await;
    let body = body.ok().and_then(Result::ok);
    let body = body.ok_or_else(|| Refusal::invalid("the body is not complete or too large"))?;
    serde_json::from_slice(&body.to_bytes())
        .map_err(|_| Refusal::invalid("the body is not the expected JSON"))
}

/// The first byte and the one after the last of `bytes <first>-<last>/<size>`.
fn content_range(headers: &HeaderMap) -> Option<(u64, u64)> {
    let range = headers.get(header::CONTENT_RANGE)?.to_str().ok()?;
    let (range, _) = range.strip_prefix("bytes ")?.split_once('/')?;
    let (first, last) = range.split_once('-')?;
    let first = first.parse::<u64>().ok()?;
    let end = last.parse::<u64>().ok()?.checked_add(1)?;
    (first < end).then_some((first, end))
}

/// The first byte and the one after the last of `bytes=<first>-[<last>]`. A
/// range in another form counts as none, so the whole archive is the answer.
fn byte_range(range: &str) -> Option<(u64, u64)> {
    let (first, last) = range.strip_prefix("bytes=")?.split_once('-')?;
    let first = first.parse::<u64>().ok()?;
    let end = match last {
        "" => u64::MAX,
        last => last.parse::<u64>().ok()?.saturating_add(1),
    };
    (first < end).then_some((first, end))
}

/// Opens `archive` and notes that it is used. The note needs the right to
/// write.
fn open_used(archive: &Path) -> io::Result<File> {
    let file = OpenOptions::new().read(true).write(true).open(archive)?;
    file.set_modified(SystemTime::now())?;
    Ok(file)
}

/// Hands the `size` bytes of `body` over to the disk.
async fn send_pieces(
    mut body: Incoming,
    size: u64,
    pieces: mpsc::Sender<Bytes>,
) -> Result<(), Refusal> {
    let mut left = size;
    let wrong = || Refusal::invalid("the body does not have the size of the content range");
    loop {
        let next = tokio::time::timeout(BODY_LIMIT, body.frame()).await;
        let next = next.map_err(|_| Refusal::invalid("the body stopped"))?;
        let Some(frame) = next else {
            return if left == 0 { Ok(()) } else { Err(wrong()) };
        };
        let frame = frame.map_err(|_| Refusal::invalid("the body was cut"))?;
        let Ok(piece) = frame.into_data() else {
            continue;
        };
        left = left.checked_sub(piece.len() as u64).ok_or_else(wrong)?;
        if pieces.send(piece).await.is_err() {
            // The disk failed, and the writer tells why.
            return Ok(());
        }
    }
}

fn write_pieces(archive: &Path, start: u64, mut pieces: mpsc::Receiver<Bytes>) -> io::Result<()> {
    let file = OpenOptions::new().write(true).open(archive)?;
    let mut at = start;
    while let Some(piece) = pieces.blocking_recv() {
        write_at(&file, &piece, at)?;
        at += piece.len() as u64;
    }
    Ok(())
}

/// Writes all of `bytes` to `file` from the place `at`.
#[cfg(unix)]
fn write_at(file: &File, bytes: &[u8], at: u64) -> io::Result<()> {
    file.write_all_at(bytes, at)
}

/// Writes all of `bytes` to `file` from the place `at`.
#[cfg(windows)]
fn write_at(file: &File, mut bytes: &[u8], mut at: u64) -> io::Result<()> {
    while !bytes.is_empty() {
        let written = file.seek_write(bytes, at)?;
        if written == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        bytes = &bytes[written..];
        at += written as u64;
    }
    Ok(())
}

/// Fills `bytes` from the place `at` of `file`.
#[cfg(unix)]
fn read_at(file: &File, bytes: &mut [u8], at: u64) -> io::Result<()> {
    file.read_exact_at(bytes, at)
}

/// Fills `bytes` from the place `at` of `file`.
#[cfg(windows)]
fn read_at(file: &File, mut bytes: &mut [u8], mut at: u64) -> io::Result<()> {
    while !bytes.is_empty() {
        let read = file.seek_read(bytes, at)?;
        if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        bytes = &mut bytes[read..];
        at += read as u64;
    }
    Ok(())
}

/// Reads the bytes from `start` up to `end` of `file` for a client until it
/// goes away.
fn read_pieces(file: &File, (start, end): (u64, u64), pieces: &mpsc::Sender<io::Result<Bytes>>) {
    let mut at = start;
    while at < end {
        let size = usize::try_from(end - at).map_or(READ_SIZE, |left| left.min(READ_SIZE));
        let mut piece = vec![0; size];
        let read = read_at(file, &mut piece, at);
        let is_read = read.is_ok();
        let sent = pieces.blocking_send(read.map(|()| piece.into()));
        if !is_read || sent.is_err() {
            return;
        }
        at += size as u64;
    }
}

/// The body of an answer.
enum Content {
    Text(Option<Bytes>),
    File {
        pieces: mpsc::Receiver<io::Result<Bytes>>,
        left: u64,
    },
}

impl Content {
    /// The bytes of `part` in `file`; a request for the head reads none.
    fn file(file: File, part: (u64, u64), is_head: bool) -> Self {
        if is_head {
            return Self::Text(None);
        }
        let (sender, pieces) = mpsc::channel(PIECES);
        tokio::task::spawn_blocking(move || read_pieces(&file, part, &sender));
        Self::File {
            pieces,
            left: part.1 - part.0,
        }
    }
}

impl Body for Content {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        match &mut *self {
            Self::Text(text) => Poll::Ready(text.take().map(|text| Ok(Frame::data(text)))),
            Self::File { pieces, left } => {
                let piece = ready!(pieces.poll_recv(context));
                if let Some(Ok(piece)) = &piece {
                    *left = left.saturating_sub(piece.len() as u64);
                }
                Poll::Ready(piece.map(|piece| piece.map(Frame::data)))
            }
        }
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(match self {
            Self::Text(text) => text.as_ref().map_or(0, |text| text.len() as u64),
            Self::File { left, .. } => *left,
        })
    }
}

#[cfg(test)]
#[path = "cache_server_tests.rs"]
pub(crate) mod tests;
