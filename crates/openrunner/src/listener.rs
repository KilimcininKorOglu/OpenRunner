//! The broker listener of one registration: it opens a session, waits for
//! messages and closes the session.
//!
//! A new access token is requested for each session attempt and before each
//! retried poll. A call the broker refuses with 401 gets a new token and is
//! sent once more; a second 401 is final.

use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use openrunner_protocol::broker::{Agent, Broker, BrokerError, ErrorKind, Message, Report, Status};
use openrunner_protocol::config_refresh::ConfigType;
use openrunner_protocol::github::{RequestError, Secret, Tenant};
use openrunner_protocol::http::HttpError;
use openrunner_protocol::jwt::{self, AssertionError};
use openrunner_protocol::key::{KeyError, RunnerKey, SigningAlgorithm};
use openrunner_protocol::oauth::{self, TokenError};
use openrunner_protocol::pipelines::Pipelines;
use openrunner_protocol::run_service::{AcquiredJob, JobRequest, RunService, RunServiceError};
use openrunner_protocol::vss;
use openrunner_worker::container::instance_label;
use reqwest::{Client, StatusCode, Url};
use tokio::sync::watch;

use crate::auth_migration::{
    AuthMigration, FAILURE_DEFERRAL, claim_mismatch, credentials_for, token_claims,
};
use crate::config::LogLevel;
use crate::config_store::ConfigStore;
use crate::gate::Gate;
use crate::job::{Canceller, JobInputs};
use crate::live::Link;
use crate::registration::{OAuthCredentials, Registration, RegistrationError, RunnerSettings};
use crate::retries::{
    PollRetries, PollStep, SESSION_RETRY_WAIT, SessionFailure, SessionRetries, SessionStep,
};
use crate::service_log::JobEvent;
use crate::setup::{CurrentSettings, JobSettings, to_boolean};

/// The lines a listener writes for the user. A clone writes to
/// the same place, so a job can write while the listener polls.
pub trait Output: Clone {
    /// Writes `text` as one line to standard output.
    ///
    /// # Errors
    ///
    /// Fails when the output cannot be written.
    fn line(&mut self, text: &str) -> io::Result<()>;

    /// Writes `text` as one line to standard error.
    ///
    /// # Errors
    ///
    /// Fails when the output cannot be written.
    fn error(&mut self, text: &str) -> io::Result<()>;

    /// Writes `text` as one line of `level`: an error or a warning to
    /// standard error, any other to standard output. An output without a
    /// level of its own leaves the details out.
    ///
    /// # Errors
    ///
    /// Fails when the output cannot be written.
    fn log(&mut self, level: LogLevel, text: &str) -> io::Result<()> {
        match level {
            LogLevel::Error | LogLevel::Warn => self.error(text),
            LogLevel::Info => self.line(text),
            LogLevel::Debug | LogLevel::Trace => Ok(()),
        }
    }

    /// Writes `text` as one line of `level` that tells about `job`.
    ///
    /// # Errors
    ///
    /// Fails when the output cannot be written.
    fn log_job(&mut self, level: LogLevel, _job: JobEvent<'_>, text: &str) -> io::Result<()> {
        self.log(level, text)
    }
}

/// What the listener reports about this registration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    /// `{host name} (PID: {pid})`, the session owner.
    pub owner_name: String,
    /// Reported as the agent version and as `runnerVersion`.
    pub version: String,
    pub os_description: String,
    /// The operating system name.
    pub os: String,
    /// The processor architecture name.
    pub architecture: String,
}

/// "Set up job" fails with this when `.runner` cannot be read for the
/// instance label. The text names no path.
pub const UNREADABLE_RUNNER: &str = "The .runner file of the registration could not be read.";

/// How long a session stays open without a poll.
const SILENT_LIMIT: Duration = Duration::from_secs(30);

/// What every listener of the process shares about this process.
#[derive(Clone)]
pub struct Host {
    pub identity: Identity,
    pub jobs: CurrentSettings,
}

/// A failed call of the listener.
#[derive(Debug, thiserror::Error)]
pub enum CallError {
    #[error(transparent)]
    Token(#[from] TokenError),
    #[error(transparent)]
    Broker(#[from] BrokerError),
    #[error(transparent)]
    RunService(#[from] RunServiceError),
    #[error(transparent)]
    Pipelines(#[from] RequestError),
    /// The pipelines connection is opened only for a `ServerUrl` other
    /// than `ServerUrlV2`; without it every call fails.
    #[error("the runner has no pipelines connection: ServerUrl is empty or equals ServerUrlV2")]
    NoPipelines,
    #[error("cannot sign the token request: {0}")]
    Sign(#[from] AssertionError),
    #[error("the signing task failed: {0}")]
    Task(#[from] tokio::task::JoinError),
}

/// Why a listener cannot be built.
#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    /// No session can be opened without a broker URL.
    #[error("ServerUrlV2 is not set")]
    NoBroker,
    #[error(transparent)]
    Broker(#[from] BrokerError),
    #[error(transparent)]
    Key(#[from] KeyError),
    #[error("ServerUrl is not a URL: {0}")]
    ServerUrl(#[from] url::ParseError),
}

/// Why a listener stopped.
#[derive(Debug, thiserror::Error)]
pub enum Ended {
    #[error("a session for this runner already exists")]
    SessionConflict,
    #[error("the runner registration has been deleted from the server")]
    RegistrationDeleted,
    #[error("failed to create a session: {0}")]
    SessionFailed(CallError),
    #[error("the runner no longer exists on the server")]
    RunnerNotFound,
    #[error("the hosted runner has been deprovisioned")]
    Deprovisioned,
    /// `RunnerShutdown`: the service stops the process and the session
    /// stays.
    #[error("the service asked the runner to shut down")]
    Shutdown,
    /// A one-time registration has taken its job.
    #[error("the one-time runner is done")]
    RunOnceDone,
    #[error("failed to get the next message: {0}")]
    PollFailed(CallError),
    /// The credentials cannot be read; this ends the message loop.
    #[error("cannot read the credentials: {0}")]
    Files(RegistrationError),
    /// `.runner_migrated` of github.com has no usable server URL.
    #[error("cannot use the migrated settings: {0}")]
    MigratedSettings(SetupError),
    #[error("cannot write the runner output: {0}")]
    Output(#[from] io::Error),
    /// The job could not write a line, or its task failed.
    #[error("the job could not finish: {0}")]
    Job(io::Error),
}

impl Ended {
    /// The session is deleted on every stop but a removed registration and
    /// a shutdown request.
    #[must_use]
    pub fn deletes_session(&self) -> bool {
        !matches!(self, Self::RunnerNotFound | Self::Shutdown)
    }

    /// The local configuration is deleted after a removed registration and
    /// after the job of a one-time registration.
    #[must_use]
    pub fn deletes_local_config(&self) -> bool {
        matches!(self, Self::RunnerNotFound | Self::RunOnceDone)
    }
}

/// The device and the inode of a directory.
type DirectoryId = (u64, u64);

/// The registration directory of `store`; none in memory or when it is not
/// there.
fn directory_id(store: &ConfigStore) -> Option<DirectoryId> {
    let directory = fs::metadata(store.dir()?).ok()?;
    Some((directory.dev(), directory.ino()))
}

/// An error that tells whether the server refused the token (401).
trait Refusal {
    fn is_unauthorized(&self) -> bool;
}

impl Refusal for BrokerError {
    fn is_unauthorized(&self) -> bool {
        matches!(self, Self::Unauthorized { .. })
    }
}

impl Refusal for RunServiceError {
    fn is_unauthorized(&self) -> bool {
        matches!(self, Self::Unauthorized { .. })
    }
}

/// A pipelines call refused with 401 gets one new token, as every other
/// call of the listener.
impl Refusal for RequestError {
    fn is_unauthorized(&self) -> bool {
        matches!(
            self,
            Self::Http(HttpError::Status { status, .. }) if *status == StatusCode::UNAUTHORIZED
        )
    }
}

/// The access token of one set of credentials, requested when first needed.
#[derive(Clone)]
struct Tokens {
    client: Client,
    key: Arc<RunnerKey>,
    credentials: OAuthCredentials,
    cached: Option<Secret>,
}

impl Tokens {
    async fn get<P>(&mut self, pause: P) -> Result<Secret, CallError>
    where
        P: FnMut(Duration) -> Duration,
    {
        if let Some(token) = &self.cached {
            return Ok(token.clone());
        }
        let token = self.request(pause).await?;
        self.cached = Some(token.clone());
        Ok(token)
    }

    /// A new token.
    async fn request<P>(&self, pause: P) -> Result<Secret, CallError>
    where
        P: FnMut(Duration) -> Duration,
    {
        request_token(&self.client, &self.key, &self.credentials, pause).await
    }

    fn reset(&mut self) {
        self.cached = None;
    }
}

/// A new access token for `credentials`, whose key is `key`; the assertion is
/// signed on the blocking pool.
pub(crate) async fn request_token<P>(
    client: &Client,
    key: &Arc<RunnerKey>,
    credentials: &OAuthCredentials,
    pause: P,
) -> Result<Secret, CallError>
where
    P: FnMut(Duration) -> Duration,
{
    let key = Arc::clone(key);
    let algorithm = SigningAlgorithm::for_credentials(credentials.require_fips_cryptography);
    let client_id = credentials.client_id.clone();
    let audience = credentials.authorization_url.clone();
    let assertion = tokio::task::spawn_blocking(move || {
        jwt::client_assertion(&key, algorithm, &client_id, &audience, SystemTime::now())
    })
    .await??;
    let token_url = credentials.token_url();
    Ok(oauth::access_token(client, token_url, &Secret::new(assertion), pause).await?)
}

/// Sends `call` with the current token; on 401 once more with a new one.
async fn authorized<T, E, P>(
    tokens: &mut Tokens,
    pause: P,
    call: impl AsyncFn(&Secret) -> Result<T, E>,
) -> Result<T, CallError>
where
    E: Refusal + Into<CallError>,
    P: FnMut(Duration) -> Duration + Copy,
{
    let token = tokens.get(pause).await?;
    match call(&token).await {
        Err(error) if error.is_unauthorized() => {
            tokens.reset();
            let token = tokens.get(pause).await?;
            call(&token).await.map_err(Into::into)
        }
        outcome => outcome.map_err(Into::into),
    }
}

/// The cancellation of one telemetry report and of the claims check's two
/// token requests.
const MIGRATION_CALL_LIMIT: Duration = Duration::from_secs(30);

/// The failed session attempts that end an opening with `.runner_migrated`.
const MIGRATED_RETRIES: u32 = 3;

/// An opening with `.runner_migrated`.
struct Migrated {
    /// The failed attempts, conflicts aside.
    failures: u32,
    /// A registration of github.com that takes its messages from the broker
    /// never goes back to `.runner`.
    stays: bool,
}

/// What a session takes from the settings it is opened with.
#[derive(Clone)]
struct Connection {
    broker: Broker,
    /// The pipelines service (`ServerUrl`), when the settings give one.
    pipelines_url: Option<Url>,
    agent: Agent,
    disable_update: bool,
    skip_session_recover: bool,
}

impl Connection {
    fn new(
        settings: &RunnerSettings,
        identity: &Identity,
        policy: vss::Policy,
    ) -> Result<Self, SetupError> {
        let server_url_v2 = settings
            .server_url_v2
            .as_deref()
            .filter(|url| !url.is_empty())
            .ok_or(SetupError::NoBroker)?;
        Ok(Self {
            broker: Broker::new(server_url_v2, policy)?,
            pipelines_url: pipelines_url(settings)?,
            agent: Agent {
                id: settings.agent_id,
                name: settings.agent_name.clone(),
                version: identity.version.clone(),
                os_description: identity.os_description.clone(),
            },
            disable_update: settings.options.disable_update,
            skip_session_recover: settings.skip_session_recover,
        })
    }
}

/// How an opening ended.
enum Opening {
    Opened,
    /// The migrated settings failed, with the reason.
    MigratedFailed(Ended),
}

/// The listener of one registration. `pause` turns each wait into the time
/// actually slept, so tests need not wait. Clones of one [`Client`] share
/// its connections, so every listener of a process takes a clone.
pub struct Listener<O, P> {
    client: Client,
    /// The retries of every service connection.
    policy: vss::Policy,
    /// The settings of the open session.
    connection: Connection,
    /// The settings of `.runner`, read once.
    original: Connection,
    /// The credentials of `.credentials`.
    credentials: OAuthCredentials,
    /// The broker's tokens, which the auth migration may move to
    /// `authorizationUrlV2`.
    tokens: Tokens,
    /// The pipelines tokens, always from `authorizationUrl`.
    pipelines_tokens: Tokens,
    migration: AuthMigration,
    /// The pool of `.runner`, which the telemetry reports to.
    pool_id: i32,
    store: ConfigStore,
    /// The registration directory at the start.
    directory: Option<DirectoryId>,
    identity: Identity,
    run_once: bool,
    session: Option<String>,
    link: Link,
    session_retries: SessionRetries,
    /// `None` with `.runner`.
    migrated: Option<Migrated>,
    /// The listener of the mode has opened a session
    /// and so sees the changes of the migration.
    watching: bool,
    poll_retries: PollRetries,
    /// `AgentName` of `.runner`.
    agent_name: String,
    /// The name of its directory; without one, `agent_name`.
    name: String,
    jobs: CurrentSettings,
    /// True while a job of the registration runs: the poll and the
    /// acknowledge report `Busy`, and a change cancels the poll in flight.
    busy: Rc<watch::Sender<bool>>,
    output: O,
    pause: P,
}

impl<O, P> Listener<O, P>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    /// A listener for `registration`, whose files `store` holds; its
    /// service calls retry as `policy` says.
    ///
    /// # Errors
    ///
    /// Fails when the registration has no https `ServerUrlV2`, its
    /// `ServerUrl` is not a URL, or its key cannot be read.
    pub fn new(
        client: Client,
        policy: vss::Policy,
        registration: &Registration,
        store: ConfigStore,
        host: Host,
        output: O,
        pause: P,
    ) -> Result<Self, SetupError> {
        let Host { identity, jobs } = host;
        let settings = &registration.settings;
        let original = Connection::new(settings, &identity, policy)?;
        let key = Arc::new(RunnerKey::from_parameters(registration.rsa.clone())?);
        let tokens = Tokens {
            client: client.clone(),
            key,
            credentials: registration.credentials.clone(),
            cached: None,
        };
        // Only the key's presence in the original `.credentials` counts,
        // read once before the first session.
        let mut migration = AuthMigration::default();
        if registration.credentials.enable_auth_migration_by_default {
            migration.enable(Instant::now(), "EnableAuthMigrationByDefault");
        }
        let name = store.dir().and_then(Path::file_name).map_or_else(
            || settings.agent_name.clone(),
            |name| name.to_string_lossy().into_owned(),
        );
        let (busy, runs) = watch::channel(false);
        jobs.get().live.follow(&name, runs);
        Ok(Self {
            client,
            policy,
            connection: original.clone(),
            original,
            credentials: registration.credentials.clone(),
            pipelines_tokens: tokens.clone(),
            tokens,
            migration,
            pool_id: settings.pool_id,
            directory: directory_id(&store),
            store,
            identity,
            run_once: settings.options.ephemeral,
            session: None,
            link: Link::Disconnected,
            session_retries: SessionRetries::default(),
            migrated: None,
            watching: false,
            poll_retries: PollRetries::default(),
            agent_name: settings.agent_name.clone(),
            name,
            jobs,
            busy: Rc::new(busy),
            output,
            pause,
        })
    }

    /// Opens a session: with `.runner_migrated` when there is one, else with
    /// `.runner`. A failure with `.runner_migrated` leads to `.runner` only
    /// for a registration that is not of github.com. Each opening retries
    /// its attempts.
    ///
    /// # Errors
    ///
    /// Stops when a failure is not worth another try and no other settings
    /// are left.
    pub async fn open(&mut self) -> Result<(), Ended> {
        if self.open_migrated().await? {
            return Ok(());
        }
        self.start(self.original.clone(), None);
        self.open_session().await.map(drop)
    }

    /// Opens a session with `.runner_migrated`; false leads to `.runner`.
    async fn open_migrated(&mut self) -> Result<bool, Ended> {
        let Some((connection, stays)) = self.migrated_connection()? else {
            return Ok(false);
        };
        self.start(connection, Some(Migrated { failures: 0, stays }));
        match self.open_session().await? {
            Opening::Opened => Ok(true),
            Opening::MigratedFailed(ended) if stays => Err(ended),
            Opening::MigratedFailed(_) => Ok(false),
        }
    }

    /// The settings of `.runner_migrated`, and whether they allow no way
    /// back to `.runner`. A file that cannot be read leaves `.runner`, and so
    /// do unusable settings with a way back; the listener writes why.
    fn migrated_connection(&mut self) -> Result<Option<(Connection, bool)>, Ended> {
        let settings = match self.store.migrated_settings() {
            Ok(Some(settings)) => settings,
            Ok(None) => return Ok(None),
            Err(error) => {
                let text = format!("Failed to load migrated settings: {error}");
                self.output.log(LogLevel::Warn, &text)?;
                return Ok(None);
            }
        };
        let jobs = self.jobs.get();
        let is_on = |name: &str| to_boolean(jobs.variable(name).as_deref());
        let stays = settings.flow.use_v2_flow && settings.is_hosted(&is_on);
        match Connection::new(&settings, &self.identity, self.policy) {
            Ok(connection) => Ok(Some((connection, stays))),
            Err(error) if stays => Err(Ended::MigratedSettings(error)),
            Err(error) => {
                let text = format!("Cannot use the migrated settings: {error}");
                self.output.log(LogLevel::Warn, &text)?;
                Ok(None)
            }
        }
    }

    /// A new opening with `connection`: its retry counts start anew.
    fn start(&mut self, connection: Connection, migrated: Option<Migrated>) {
        self.connection = connection;
        self.migrated = migrated;
        self.watching = false;
        self.session_retries = SessionRetries::default();
    }

    /// The session attempts with the settings of the open mode.
    async fn open_session(&mut self) -> Result<Opening, Ended> {
        // The pipelines credentials are loaded once per opening, the
        // broker's per attempt.
        if let Err(error) = self.reload_pipelines_credentials() {
            return self.not_opened(Ended::Files(error));
        }
        let mut failing = false;
        loop {
            // Each attempt connects anew and so gets a new token.
            if let Err(error) = self.reload_credentials() {
                return self.not_opened(Ended::Files(error));
            }
            // The end of a wait is no news: it comes with the end of any job.
            let level = match self.link {
                Link::Waiting => LogLevel::Debug,
                _ => LogLevel::Info,
            };
            self.output.log(level, "\u{221a} Connected to GitHub")?;
            let error = match self.create_session().await {
                Ok(session) => return self.opened(session, failing).map(|()| Opening::Opened),
                Err(error) => error,
            };
            if let Err(ended) = self.session_failed(error, &mut failing).await {
                return self.not_opened(ended);
            }
        }
    }

    /// The end of an opening without a session: with `.runner_migrated` the
    /// caller decides what follows; a failed output stops either way.
    fn not_opened(&self, ended: Ended) -> Result<Opening, Ended> {
        if self.migrated.is_some() && !matches!(ended, Ended::Output(_)) {
            Ok(Opening::MigratedFailed(ended))
        } else {
            Err(ended)
        }
    }

    /// Reads the broker's credentials, the V2 URL allowed; its next call
    /// gets a new token.
    fn reload_credentials(&mut self) -> Result<(), RegistrationError> {
        self.tokens.credentials = self.load_credentials(true)?;
        self.tokens.reset();
        Ok(())
    }

    /// Reads the pipelines credentials, without the V2 URL.
    fn reload_pipelines_credentials(&mut self) -> Result<(), RegistrationError> {
        self.pipelines_tokens.credentials = self.load_credentials(false)?;
        self.pipelines_tokens.reset();
        Ok(())
    }

    /// The OAuth `.credentials_migrated` when there is one, else
    /// `.credentials`, with
    /// `authorizationUrlV2` when `allow_v2` and the migration allow it.
    fn load_credentials(&mut self, allow_v2: bool) -> Result<OAuthCredentials, RegistrationError> {
        let credentials = self
            .store
            .migrated_credentials()?
            .unwrap_or_else(|| self.credentials.clone());
        let use_v2 = allow_v2 && self.migration.allowed(Instant::now());
        Ok(credentials_for(credentials, use_v2))
    }

    fn mark_connected(&mut self, reconnected: bool) {
        let prev = self.link;
        if prev != Link::Connected {
            self.jobs.get().metrics.inc_connected();
        }
        if reconnected || prev == Link::Reconnecting {
            self.jobs.get().metrics.inc_reconnects();
        }
        self.set_link(Link::Connected);
    }

    fn mark_disconnected(&mut self, reopening: bool) {
        if self.link == Link::Connected {
            self.jobs.get().metrics.dec_connected();
        }
        self.set_link(if reopening {
            Link::Reconnecting
        } else {
            Link::Disconnected
        });
    }

    fn set_link(&mut self, link: Link) {
        self.link = link;
        self.jobs.get().live.set(&self.name, link);
    }

    fn opened(&mut self, session: String, failing: bool) -> Result<(), Ended> {
        self.session = Some(session);
        self.session_retries.opened();
        self.mark_connected(failing);
        if !self.watching {
            self.migration.forget_changes();
            self.watching = true;
        }
        if failing {
            self.output.line("Runner reconnected.")?;
        }
        Ok(())
    }

    async fn create_session(&mut self) -> Result<String, CallError> {
        let (broker, agent) = (&self.connection.broker, &self.connection.agent);
        let client = &self.client;
        let (owner_name, pause) = (&self.identity.owner_name, self.pause);
        authorized(&mut self.tokens, pause, async |token| {
            broker
                .create_session(client, token, owner_name, agent, pause)
                .await
        })
        .await
    }

    /// Reports `error`, then waits for the next attempt or stops.
    async fn session_failed(&mut self, error: CallError, failing: &mut bool) -> Result<(), Ended> {
        let failure = session_failure(&error);
        let trace = format!("Session creation failed with exception: {error}");
        if let Some(stays) = self.migrated_retries_spent(failure) {
            if stays {
                self.output
                    .error(&format!("Failed to create session. {error}"))?;
            } else {
                self.output.log(LogLevel::Debug, &trace)?;
            }
            return Err(Ended::SessionFailed(error));
        }
        // With the migration allowed no failure stops the attempts; each
        // one defers the migration.
        let error = if self.migration.defer_after_failure(Instant::now(), &trace) {
            error
        } else {
            self.session_stops(error, failure).await?
        };
        if *failing {
            self.output.log(LogLevel::Debug, &trace)?;
        } else {
            self.output.log(LogLevel::Warn, &connect_error(&error))?;
            *failing = true;
        }
        tokio::time::sleep((self.pause)(SESSION_RETRY_WAIT)).await;
        Ok(())
    }

    /// The rules that end the attempts while the migration is off: a
    /// deleted registration, and a failure that is not worth another try.
    async fn session_stops(
        &mut self,
        error: CallError,
        failure: SessionFailure,
    ) -> Result<CallError, Ended> {
        if self.registration_deleted(&error).await {
            self.output.error("Failed to create a session. The runner registration has been deleted from the server, please re-configure. Runner registrations are automatically deleted for runners that have not connected to the service recently.")?;
            return Err(Ended::RegistrationDeleted);
        }
        self.explain(failure)?;
        if self.session_retries.failed(failure) == SessionStep::GiveUp {
            return Err(self.give_up_session(failure, error)?);
        }
        Ok(error)
    }

    /// With `.runner_migrated` every failure but a conflict counts, and the
    /// third ends the opening at once, before any wait. The answer then tells
    /// whether there is no way back to `.runner`.
    fn migrated_retries_spent(&mut self, failure: SessionFailure) -> Option<bool> {
        let migrated = self.migrated.as_mut()?;
        if matches!(failure, SessionFailure::Conflict) {
            return None;
        }
        migrated.failures += 1;
        (migrated.failures >= MIGRATED_RETRIES).then_some(migrated.stays)
    }

    /// `invalid_client` from the token server, at once or when the
    /// credentials are tried again after another token error.
    async fn registration_deleted(&self, error: &CallError) -> bool {
        let CallError::Token(token_error) = error else {
            return false;
        };
        if token_error.is_invalid_client() {
            return true;
        }
        if !matches!(token_error, TokenError::Refused { .. }) {
            return false;
        }
        matches!(
            self.tokens.request(self.pause).await,
            Err(CallError::Token(error)) if error.is_invalid_client()
        )
    }

    /// The lines that explain a failed session attempt.
    fn explain(&mut self, failure: SessionFailure) -> io::Result<()> {
        match failure {
            SessionFailure::Conflict => self
                .output
                .log(LogLevel::Warn, "A session for this runner already exists."),
            SessionFailure::ClockSkew => self.output.log(LogLevel::Warn, "The local machine's clock may be out of sync with the server time by more than five minutes. Please sync your clock with your domain or internet time and try again."),
            SessionFailure::Fatal | SessionFailure::Other => Ok(()),
        }
    }

    fn give_up_session(&mut self, failure: SessionFailure, error: CallError) -> io::Result<Ended> {
        match failure {
            SessionFailure::Conflict => self
                .output
                .error("Stop retry on SessionConflictException after retried for 240 seconds.")?,
            SessionFailure::ClockSkew => self
                .output
                .error("Stopped retrying OAuth token request exception after 1800 seconds.")?,
            SessionFailure::Fatal | SessionFailure::Other => {}
        }
        self.output
            .error(&format!("Failed to create session. {error}"))?;
        Ok(match failure {
            SessionFailure::Conflict => Ended::SessionConflict,
            _ => Ended::SessionFailed(error),
        })
    }

    /// Waits for the next message and retries a failed poll. An
    /// empty poll is followed by the next one at once. A session is opened
    /// first when none is open.
    ///
    /// # Errors
    ///
    /// Stops when a failure is not worth another try.
    pub async fn next_message(&mut self) -> Result<Message, Ended> {
        if self.session.is_none() {
            self.open().await?;
        }
        loop {
            self.wait_for_gate().await?;
            self.migration_duties(Instant::now()).await?;
            // A changed migration reloads the broker's credentials before
            // the next poll.
            if self.migration.take_changed(Instant::now()) {
                self.reload_credentials().map_err(Ended::Files)?;
            }
            match self.poll().await {
                Ok(Some(message)) => {
                    self.mark_connected(false);
                    self.poll_retries.delivered();
                    return Ok(message);
                }
                Ok(None) => {
                    self.mark_connected(false);
                    self.output
                        .log(LogLevel::Trace, "The poll brought no message.")?;
                }
                Err(error) => self.poll_failed(error).await?,
            }
        }
    }

    /// Waits while the process takes no new job. Each poll of a registration
    /// that has a job in its queue brings that job again at once, so an idle
    /// one does not poll. The poll of a running job brings its cancellation
    /// and goes on.
    ///
    /// A session without a poll gets no job for minutes after its next poll,
    /// so a wait over [`SILENT_LIMIT`] closes it and opens a new one at the
    /// end.
    async fn wait_for_gate(&mut self) -> Result<(), Ended> {
        let gate = self.gate();
        while !*self.busy.borrow() && gate.hold().is_some() {
            let limit = (self.pause)(SILENT_LIMIT);
            if tokio::time::timeout(limit, gate.opened()).await.is_err() {
                self.stand_by().await?;
                gate.opened().await;
                self.open().await?;
            }
        }
        Ok(())
    }

    /// Closes the session until the process takes a new job.
    async fn stand_by(&mut self) -> io::Result<()> {
        self.mark_disconnected(false);
        self.set_link(Link::Waiting);
        match self.delete_session().await {
            Ok(()) => Ok(()),
            Err(error) => {
                let text =
                    format!("The session of the waiting registration was not deleted: {error}");
                self.output.log(LogLevel::Warn, &text)
            }
        }
    }

    /// Whether the process takes a new job.
    #[must_use]
    pub fn gate(&self) -> Rc<Gate> {
        Rc::clone(&self.jobs.get().gate)
    }

    /// The auth migration telemetry and claims check, run between polls.
    async fn migration_duties(&mut self, now: Instant) -> io::Result<()> {
        self.report_migration(now).await?;
        self.check_claims(now).await
    }

    /// Reports one auth migration text when due, within 30 s;
    /// a failed one goes back to the queue.
    async fn report_migration(&mut self, now: Instant) -> io::Result<()> {
        let Some(report) = self.migration.take_report(now) else {
            return Ok(());
        };
        let (pool_id, agent_id) = (self.pool_id, self.original.agent.id);
        let call = self.pipelines(async |pipelines, client| {
            pipelines
                .update_state(client, pool_id, agent_id, &report)
                .await
        });
        let error = match tokio::time::timeout(MIGRATION_CALL_LIMIT, call).await {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(error)) => error.to_string(),
            Err(_) => "the report timed out".to_owned(),
        };
        self.migration.report_failed(report);
        let text = format!("Failed to report auth migration telemetry: {error}");
        self.output.log(LogLevel::Warn, &text)
    }

    /// Compares the token claims every 100 min with the migration
    /// allowed, a claim the V2 token does not share defers it; an error is
    /// written and changes nothing.
    async fn check_claims(&mut self, now: Instant) -> io::Result<()> {
        if !self.migration.take_claims_check(now) || !self.migration.allowed(now) {
            return Ok(());
        }
        let error = match tokio::time::timeout(MIGRATION_CALL_LIMIT, self.compare_claims()).await {
            Ok(Ok(None)) => return Ok(()),
            Ok(Ok(Some(trace))) => {
                self.migration
                    .defer(Instant::now(), FAILURE_DEFERRAL, &trace);
                return Ok(());
            }
            Ok(Err(error)) => error,
            Err(_) => "the token requests timed out".to_owned(),
        };
        let text = format!("Failed to fetch and check OAuth token claims: {error}");
        self.output.log(LogLevel::Warn, &text)
    }

    /// The mismatch of the two issuers' tokens; none when both credentials
    /// get their tokens from one URL.
    async fn compare_claims(&mut self) -> Result<Option<String>, String> {
        let baseline = self.load_credentials(false).map_err(|e| e.to_string())?;
        let v2 = self.load_credentials(true).map_err(|e| e.to_string())?;
        if same_url(baseline.token_url(), v2.token_url())? {
            return Ok(None);
        }
        let baseline = self.new_token(baseline).await?;
        let v2 = self.new_token(v2).await?;
        let baseline = token_claims(baseline.expose())?;
        Ok(claim_mismatch(&baseline, &token_claims(v2.expose())?))
    }

    /// A token from new credentials.
    async fn new_token(&self, credentials: OAuthCredentials) -> Result<Secret, String> {
        let tokens = Tokens {
            client: self.client.clone(),
            key: Arc::clone(&self.tokens.key),
            credentials,
            cached: None,
        };
        tokens
            .request(self.pause)
            .await
            .map_err(|error| error.to_string())
    }

    /// One poll with the current status. A status change cancels it, and
    /// the next poll goes out at once with the new status. A closed gate
    /// cancels the poll of an idle registration.
    async fn poll(&mut self) -> Result<Option<Message>, CallError> {
        let gate = self.gate();
        let mut changes = self.busy.subscribe();
        let is_busy = *changes.borrow_and_update();
        let session = self.session.as_deref().unwrap_or_default();
        let report = Report {
            session_id: session,
            status: status_of(is_busy),
            runner_version: &self.identity.version,
            os: &self.identity.os,
            architecture: &self.identity.architecture,
        };
        let (broker, client, pause) = (&self.connection.broker, &self.client, self.pause);
        let disable_update = self.connection.disable_update;
        let polled = authorized(&mut self.tokens, pause, async |token| {
            broker
                .poll(client, token, &report, disable_update, pause)
                .await
        });
        tokio::select! {
            polled = polled => polled,
            Ok(()) = changes.changed() => Ok(None),
            () = gate.closed(), if !is_busy => Ok(None),
        }
    }

    /// Opens a new session, stops, or waits before the next poll. A new
    /// session keeps the settings of the open one; when it fails with
    /// `.runner_migrated` the poll error stops the listener.
    async fn poll_failed(&mut self, error: CallError) -> Result<(), Ended> {
        // With the migration allowed only a deprovisioned registration stops;
        // every other failure is retried.
        let failure = match poll_failure(&error) {
            PollFailure::Deprovisioned => PollFailure::Deprovisioned,
            _ if self.migration.allowed(Instant::now()) => PollFailure::Retry,
            failure => failure,
        };
        match failure {
            PollFailure::SessionInvalid if !self.connection.skip_session_recover => {
                self.mark_disconnected(true);
                match self.open_session().await? {
                    Opening::Opened => Ok(()),
                    Opening::MigratedFailed(_) => Err(Ended::PollFailed(error)),
                }
            }
            PollFailure::RunnerNotFound => {
                self.output.error(
                    "The runner no longer exists on the server. Cleaning up local configuration.",
                )?;
                Err(Ended::RunnerNotFound)
            }
            PollFailure::Deprovisioned => Err(Ended::Deprovisioned),
            PollFailure::SessionInvalid | PollFailure::Fatal => Err(Ended::PollFailed(error)),
            PollFailure::Retry => self.wait_to_poll(error).await,
        }
    }

    async fn wait_to_poll(&mut self, error: CallError) -> Result<(), Ended> {
        let first = !self.poll_retries.is_failing();
        let PollStep::Wait(wait) = self.poll_retries.failed() else {
            return Err(Ended::PollFailed(error));
        };
        let trace = format!("Get next message failed with exception: {error}");
        if first {
            self.mark_disconnected(true);
            self.output.log(LogLevel::Warn, &connect_error(&error))?;
        } else {
            self.output.log(LogLevel::Debug, &trace)?;
        }
        self.migration.defer_after_failure(Instant::now(), &trace);
        // The connection is created anew before the next poll.
        self.reload_credentials().map_err(Ended::Files)?;
        tokio::time::sleep((self.pause)(wait)).await;
        Ok(())
    }

    /// Deletes the open session, if any.
    ///
    /// # Errors
    ///
    /// Fails when the broker does not delete it.
    pub async fn close(&mut self) -> Result<(), CallError> {
        self.mark_disconnected(false);
        self.delete_session().await
    }

    /// The session is kept until the answer, so a call that is cut can be made
    /// again.
    async fn delete_session(&mut self) -> Result<(), CallError> {
        let Some(session) = self.session.as_deref() else {
            return Ok(());
        };
        let (broker, client, pause) = (&self.connection.broker, &self.client, self.pause);
        let deleted = authorized(&mut self.tokens, pause, async |token| {
            broker.delete_session(client, token, session, pause).await
        })
        .await;
        self.session = None;
        deleted
    }

    /// Acknowledges the job request with the current status; no retry.
    ///
    /// # Errors
    ///
    /// Fails when the broker does not acknowledge it.
    pub async fn acknowledge(&mut self, runner_request_id: &str) -> Result<(), CallError> {
        let session = self.session.as_deref().unwrap_or_default();
        let report = Report {
            session_id: session,
            status: status_of(*self.busy.borrow()),
            runner_version: &self.identity.version,
            os: &self.identity.os,
            architecture: &self.identity.architecture,
        };
        let (broker, client) = (&self.connection.broker, &self.client);
        authorized(&mut self.tokens, self.pause, async |token| {
            broker
                .acknowledge(client, token, runner_request_id, &report)
                .await
        })
        .await
    }

    /// Acquires the job with credentials loaded anew and so with a new
    /// access token. A 401 renews it like every listener call.
    ///
    /// # Errors
    ///
    /// The outer error: the credentials cannot be read, which stops the
    /// message loop. The inner one: the run service does not hand out the
    /// job.
    pub async fn acquire_job(
        &mut self,
        service: &RunService,
        job: &JobRequest<'_>,
    ) -> Result<Result<AcquiredJob, CallError>, RegistrationError> {
        let mut tokens = Tokens {
            client: self.client.clone(),
            key: Arc::clone(&self.tokens.key),
            credentials: self.load_credentials(true)?,
            cached: None,
        };
        let (client, pause) = (&self.client, self.pause);
        Ok(authorized(&mut tokens, pause, async |token| {
            service.acquire_job(client, token, job, pause).await
        })
        .await)
    }

    /// Sends `call` to the pipelines service with the pipelines access token,
    /// which a 401 renews like every listener call.
    ///
    /// # Errors
    ///
    /// Fails without a pipelines service, and when the call fails.
    pub async fn pipelines<T>(
        &mut self,
        call: impl AsyncFn(&Pipelines, &Client) -> Result<T, RequestError>,
    ) -> Result<T, CallError> {
        let Some(url) = &self.connection.pipelines_url else {
            return Err(CallError::NoPipelines);
        };
        let (client, policy) = (&self.client, self.policy);
        authorized(&mut self.pipelines_tokens, self.pause, async |token| {
            let tenant = Tenant {
                url: url.clone(),
                token: token.clone(),
                use_runner_admin_flow: false,
            };
            call(&Pipelines::new(&tenant, policy), client).await
        })
        .await
    }

    /// The files of the registration.
    pub fn store(&mut self) -> &mut ConfigStore {
        &mut self.store
    }

    /// Whether the registration directory is still the one of this
    /// registration. Another one at the same path belongs to a registration
    /// that replaced it, and nothing is written or deleted there.
    #[must_use]
    pub fn owns_directory(&self) -> bool {
        self.directory == directory_id(&self.store)
    }

    /// The auth migration state of the registration.
    pub fn migration(&mut self) -> &mut AuthMigration {
        &mut self.migration
    }

    /// The credentials are read again and the next call gets a new access
    /// token.
    ///
    /// # Errors
    ///
    /// Stops when the credentials cannot be read.
    pub fn refresh_token(&mut self) -> Result<(), Ended> {
        self.reload_credentials().map_err(Ended::Files)
    }

    /// An ephemeral registration takes one job and stops.
    #[must_use]
    pub fn run_once(&self) -> bool {
        self.run_once
    }

    /// The client the listener's calls share.
    #[must_use]
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// The pause the listener's waits go through.
    #[must_use]
    pub fn pause(&self) -> P {
        self.pause
    }

    /// The open session.
    #[must_use]
    pub fn session(&self) -> Option<&str> {
        self.session.as_deref()
    }

    /// The version the listener reports.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.identity.version
    }

    /// The name of the registration.
    #[must_use]
    pub fn agent_name(&self) -> &str {
        &self.agent_name
    }

    /// The flag that is true while a job of the registration runs.
    #[must_use]
    pub fn busy(&self) -> Rc<watch::Sender<bool>> {
        Rc::clone(&self.busy)
    }

    /// What a job of this registration takes with it.
    #[must_use]
    pub fn job_inputs(&self) -> JobInputs<O> {
        let label = self
            .store
            .original_text(ConfigType::Runner)
            .map(|text| instance_label(&text))
            .map_err(|_| UNREADABLE_RUNNER.to_owned());
        let settings = JobSettings::for_registration(self.jobs.get(), &self.name);
        JobInputs {
            output: self.output.clone(),
            client: self.client.clone(),
            canceller: Canceller::new(settings.cancel_timeout),
            settings,
            version: self.identity.version.clone(),
            agent_name: self.agent_name.clone(),
            os: self.identity.os.clone(),
            architecture: self.identity.architecture.clone(),
            work_name: self.name.clone(),
            label,
        }
    }

    /// The retries of every service connection.
    #[must_use]
    pub const fn policy(&self) -> vss::Policy {
        self.policy
    }

    /// Operating system label reported by this host (`Linux` or `macOS`).
    #[must_use]
    pub fn os(&self) -> &str {
        &self.identity.os
    }

    /// Where the listener writes its lines.
    pub fn output(&mut self) -> &mut O {
        &mut self.output
    }
}

/// The line of the first failure in a row.
fn connect_error(error: &CallError) -> String {
    format!("Runner connect error: {error}. Retrying until reconnected.")
}

impl<O, P> Drop for Listener<O, P> {
    fn drop(&mut self) {
        if self.link == Link::Connected {
            self.jobs.get().metrics.dec_connected();
        }
    }
}

/// The status a registration reports: `Busy` while its job runs.
fn status_of(busy: bool) -> Status {
    if busy { Status::Busy } else { Status::Online }
}

/// Both full URLs compared without regard to case.
fn same_url(first: &str, second: &str) -> Result<bool, String> {
    let parse = |url: &str| Url::parse(url).map_err(|error| format!("{url} is not a URL: {error}"));
    Ok(parse(first)?
        .as_str()
        .eq_ignore_ascii_case(parse(second)?.as_str()))
}

/// `ServerUrl`, unless it is empty or names `ServerUrlV2` without regard to
/// case.
fn pipelines_url(settings: &RunnerSettings) -> Result<Option<Url>, url::ParseError> {
    let Some(url) = settings.server_url.as_deref().filter(|url| !url.is_empty()) else {
        return Ok(None);
    };
    let broker = settings.server_url_v2.as_deref().unwrap_or_default();
    if url.eq_ignore_ascii_case(broker) {
        return Ok(None);
    }
    Url::parse(url).map(Some)
}

/// How a failed session attempt counts.
fn session_failure(error: &CallError) -> SessionFailure {
    match error {
        CallError::Token(error) if error.is_clock_skew() => SessionFailure::ClockSkew,
        CallError::Broker(BrokerError::SessionConflict) => SessionFailure::Conflict,
        CallError::Token(TokenError::NotHttps(_))
        | CallError::Broker(
            BrokerError::AccessDenied { .. }
            | BrokerError::Unauthorized { .. }
            | BrokerError::NotHttps(_),
        ) => SessionFailure::Fatal,
        _ => SessionFailure::Other,
    }
}

/// What a failed poll leads to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PollFailure {
    SessionInvalid,
    RunnerNotFound,
    Deprovisioned,
    Fatal,
    Retry,
}

fn poll_failure(error: &CallError) -> PollFailure {
    match error {
        CallError::Broker(BrokerError::Broker { kind, .. }) => match kind {
            ErrorKind::RunnerSessionInvalid => PollFailure::SessionInvalid,
            ErrorKind::RunnerNotFound => PollFailure::RunnerNotFound,
            ErrorKind::HostedRunnerDeprovisioned => PollFailure::Deprovisioned,
            ErrorKind::RunnerVersionTooOld | ErrorKind::AcknowledgeJobNotFound => {
                PollFailure::Fatal
            }
        },
        CallError::Broker(
            BrokerError::AccessDenied { .. }
            | BrokerError::Unauthorized { .. }
            | BrokerError::NotHttps(_),
        ) => PollFailure::Fatal,
        _ => PollFailure::Retry,
    }
}

#[cfg(test)]
#[path = "listener_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "listener_migrated_tests.rs"]
mod migrated_tests;

#[cfg(test)]
#[path = "listener_migration_tests.rs"]
pub(crate) mod migration_tests;
