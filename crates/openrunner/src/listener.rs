//! The broker listener of one registration (`BrokerMessageListener.cs`):
//! it opens a session, waits for messages and closes the session.
//!
//! A new access token is requested for each session attempt and before each
//! retried poll, as the official runner does when it reconnects. A call the
//! broker refuses with 401 gets a new token and is sent once more, as
//! `RawHttpMessageHandler` does; a second 401 is final.

use std::io;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use openrunner_protocol::broker::{Agent, Broker, BrokerError, ErrorKind, Message, Report, Status};
use openrunner_protocol::github::{RequestError, Secret, Tenant};
use openrunner_protocol::http::HttpError;
use openrunner_protocol::jwt::{self, AssertionError};
use openrunner_protocol::key::{KeyError, RunnerKey, SigningAlgorithm};
use openrunner_protocol::oauth::{self, TokenError};
use openrunner_protocol::pipelines::Pipelines;
use openrunner_protocol::run_service::{AcquiredJob, JobRequest, RunService, RunServiceError};
use openrunner_protocol::vss;
use reqwest::{Client, StatusCode, Url};
use tokio::sync::watch;

use crate::auth_migration::{
    AuthMigration, FAILURE_DEFERRAL, claim_mismatch, credentials_for, token_claims,
};
use crate::config_store::ConfigStore;
use crate::job::JobInputs;
use crate::registration::{OAuthCredentials, Registration, RegistrationError, RunnerSettings};
use crate::retries::{
    PollRetries, PollStep, SESSION_RETRY_WAIT, SessionFailure, SessionRetries, SessionStep,
};
use crate::setup::JobSettings;

/// The lines a listener writes for the user (`Terminal`). A clone writes to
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
}

/// What the listener reports about this runner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    /// `{MachineName} (PID: {pid})`, the session owner.
    pub owner_name: String,
    /// Reported as the agent version and as `runnerVersion`.
    pub version: String,
    pub os_description: String,
    /// `VarUtil.OS`.
    pub os: String,
    /// `VarUtil.OSArchitecture`.
    pub architecture: String,
}

/// What every listener of the process shares about this runner.
#[derive(Clone)]
pub struct Host {
    pub identity: Identity,
    pub jobs: Rc<JobSettings>,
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
    /// The runner server connection is opened only for a `ServerUrl` other
    /// than `ServerUrlV2` (`BrokerMessageListener.cs:126-131`); without it
    /// every call throws (`RunnerServer.cs:185-194`).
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
    /// `CreateSessionAsync` throws `InvalidOperationException`.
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
    /// `RunnerShutdown`: the service stops the runner and keeps the session
    /// (`Runner.cs:783-790`).
    #[error("the service asked the runner to shut down")]
    Shutdown,
    /// A one-time runner has taken its job (`Runner.cs:568-602`).
    #[error("the one-time runner is done")]
    RunOnceDone,
    #[error("failed to get the next message: {0}")]
    PollFailed(CallError),
    /// `LoadCredentials` throws out of the message loop
    /// (`CredentialManager.cs:43-58`).
    #[error("cannot read the credentials: {0}")]
    Files(RegistrationError),
    #[error("cannot write the runner output: {0}")]
    Output(#[from] io::Error),
    /// The job could not write a line, or its task failed.
    #[error("the job could not finish: {0}")]
    Job(io::Error),
}

impl Ended {
    /// The official runner deletes the session on every stop but a removed
    /// runner and a shutdown request (`Runner.cs:783-790`, `:823-829`,
    /// `:852-866`).
    #[must_use]
    pub fn deletes_session(&self) -> bool {
        !matches!(self, Self::RunnerNotFound | Self::Shutdown)
    }

    /// The official runner deletes its local configuration after a removed
    /// runner and after the job of a one-time runner (`Runner.cs:877-880`).
    #[must_use]
    pub fn deletes_local_config(&self) -> bool {
        matches!(self, Self::RunnerNotFound | Self::RunOnceDone)
    }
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

/// A pipelines call refused with 401 gets a new token. `VssHttpMessageHandler`
/// asks for up to three (`VssHttpMessageHandler.cs:176-310`); one is asked
/// here, as for every other call of the listener.
impl Refusal for RequestError {
    fn is_unauthorized(&self) -> bool {
        matches!(
            self,
            Self::Http(HttpError::Status { status, .. }) if *status == StatusCode::UNAUTHORIZED
        )
    }
}

/// The access token of one `VssCredentials`, requested when first needed.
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

    /// A new token; the assertion is signed on the blocking pool.
    async fn request<P>(&self, pause: P) -> Result<Secret, CallError>
    where
        P: FnMut(Duration) -> Duration,
    {
        let key = Arc::clone(&self.key);
        let algorithm =
            SigningAlgorithm::for_credentials(self.credentials.require_fips_cryptography);
        let client_id = self.credentials.client_id.clone();
        let audience = self.credentials.authorization_url.clone();
        let assertion = tokio::task::spawn_blocking(move || {
            jwt::client_assertion(&key, algorithm, &client_id, &audience, SystemTime::now())
        })
        .await??;
        let token_url = self.credentials.token_url();
        Ok(oauth::access_token(&self.client, token_url, &Secret::new(assertion), pause).await?)
    }

    fn reset(&mut self) {
        self.cached = None;
    }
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
/// token requests (`Runner.cs:1007, :1088`).
const MIGRATION_CALL_LIMIT: Duration = Duration::from_secs(30);

/// `_maxMigratedSettingsRetries` (`BrokerMessageListener.cs:42`).
const MIGRATED_RETRIES: u32 = 3;

/// What a session takes from the settings it is opened with
/// (`BrokerMessageListener` keeps its `RunnerSettings`).
#[derive(Clone)]
struct Connection {
    broker: Broker,
    /// The runner server (`ServerUrl`), when the settings give one.
    pipelines_url: Option<Url>,
    agent: Agent,
    disable_update: bool,
    skip_session_recover: bool,
}

impl Connection {
    fn new(settings: &RunnerSettings, identity: &Identity) -> Result<Self, SetupError> {
        let server_url_v2 = settings
            .server_url_v2
            .as_deref()
            .filter(|url| !url.is_empty())
            .ok_or(SetupError::NoBroker)?;
        Ok(Self {
            broker: Broker::new(server_url_v2)?,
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
#[derive(Debug, PartialEq, Eq)]
enum Opening {
    Opened,
    /// The migrated settings failed; the original ones are next.
    FellBack,
}

/// What follows a failed session attempt.
enum Step {
    Retry,
    FallBack,
}

/// The listener of one registration. `pause` turns each wait into the time
/// actually slept, so tests need not wait. Clones of one [`Client`] share
/// its connections, so every listener of a process takes a clone.
pub struct Listener<O, P> {
    client: Client,
    /// The retries of the runner server connection.
    policy: vss::Policy,
    /// The settings of the open session.
    connection: Connection,
    /// The settings of `.runner`, which `LoadSettings` keeps
    /// (`ConfigurationStore.cs:280-297`).
    original: Connection,
    /// The credentials of `.credentials`.
    credentials: OAuthCredentials,
    /// `_credsV2`: the broker's, which the auth migration may move to
    /// `authorizationUrlV2`.
    tokens: Tokens,
    /// `_creds`: the runner server's, always from `authorizationUrl`.
    pipelines_tokens: Tokens,
    migration: AuthMigration,
    /// The pool of `.runner`, which the telemetry reports to.
    pool_id: i32,
    store: ConfigStore,
    identity: Identity,
    run_once: bool,
    session: Option<String>,
    session_retries: SessionRetries,
    /// The failed attempts with `.runner_migrated`; `None` with `.runner`.
    migrated: Option<u32>,
    /// `_handlerInitialized`: the listener of the mode has opened a session
    /// and so sees the changes of the migration.
    watching: bool,
    poll_retries: PollRetries,
    /// `AgentName` of `.runner`.
    agent_name: String,
    jobs: Rc<JobSettings>,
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
    /// A listener for `registration`, whose files `store` holds; its runner
    /// server calls retry as `policy` says.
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
        let original = Connection::new(settings, &identity)?;
        let key = Arc::new(RunnerKey::from_parameters(registration.rsa.clone())?);
        let tokens = Tokens {
            client: client.clone(),
            key,
            credentials: registration.credentials.clone(),
            cached: None,
        };
        // Runner.cs:318-325: only the key's presence in the original
        // `.credentials` counts, read once before the first session.
        let mut migration = AuthMigration::default();
        if registration.credentials.enable_auth_migration_by_default {
            migration.enable(Instant::now(), "EnableAuthMigrationByDefault");
        }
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
            store,
            identity,
            run_once: settings.options.ephemeral,
            session: None,
            session_retries: SessionRetries::default(),
            migrated: None,
            watching: false,
            poll_retries: PollRetries::default(),
            agent_name: settings.agent_name.clone(),
            jobs,
            busy: Rc::new(watch::channel(false).0),
            output,
            pause,
        })
    }

    /// Opens a session as `RunAsync` does: with `.runner_migrated` first
    /// when there is one, else or after its failure with `.runner`
    /// (`Runner.cs:428-485`). Each attempt retries like `CreateSessionAsync`.
    ///
    /// # Errors
    ///
    /// Stops when a failure with `.runner` is not worth another try.
    pub async fn open(&mut self) -> Result<(), Ended> {
        if self.open_migrated().await? == Opening::Opened {
            return Ok(());
        }
        self.start(self.original.clone(), None);
        self.open_session().await.map(drop)
    }

    /// A session with `.runner_migrated`; `FellBack` when there is none.
    async fn open_migrated(&mut self) -> Result<Opening, Ended> {
        let Some(connection) = self.migrated_connection()? else {
            return Ok(Opening::FellBack);
        };
        self.start(connection, Some(0));
        self.open_session().await
    }

    /// The settings of `.runner_migrated`. One that cannot be read or used
    /// leaves `.runner`; the source traces it, this listener writes it.
    fn migrated_connection(&mut self) -> io::Result<Option<Connection>> {
        let settings = match self.store.migrated_settings() {
            Ok(Some(settings)) => settings,
            Ok(None) => return Ok(None),
            Err(error) => {
                self.output
                    .error(&format!("Failed to load migrated settings: {error}"))?;
                return Ok(None);
            }
        };
        match Connection::new(&settings, &self.identity) {
            Ok(connection) => Ok(Some(connection)),
            Err(error) => {
                self.output
                    .error(&format!("Cannot use the migrated settings: {error}"))?;
                Ok(None)
            }
        }
    }

    /// A new `BrokerMessageListener` for `connection`: its retry counts
    /// start anew.
    fn start(&mut self, connection: Connection, migrated: Option<u32>) {
        self.connection = connection;
        self.migrated = migrated;
        self.watching = false;
        self.session_retries = SessionRetries::default();
    }

    /// `CreateSessionAsync` with the settings of the open mode.
    async fn open_session(&mut self) -> Result<Opening, Ended> {
        // `_creds` is loaded once per call, `_credsV2` per attempt
        // (`BrokerMessageListener.cs:96, :122`).
        if let Err(error) = self.reload_pipelines_credentials() {
            return self.fall_back(Ended::Files(error));
        }
        let mut failing = false;
        loop {
            // Each attempt connects anew and so gets a new token.
            if let Err(error) = self.reload_credentials() {
                return self.fall_back(Ended::Files(error));
            }
            self.output.line("\u{221a} Connected to GitHub")?;
            let error = match self.create_session().await {
                Ok(session) => return self.opened(session, failing).map(|()| Opening::Opened),
                Err(error) => error,
            };
            match self.session_failed(error, &mut failing).await {
                Ok(Step::Retry) => {}
                Ok(Step::FallBack) => return Ok(Opening::FellBack),
                Err(ended) => return self.fall_back(ended),
            }
        }
    }

    /// With `.runner_migrated` every result but `Success` leads to
    /// `.runner` (`Runner.cs:461-470`); a failed output stops either way.
    fn fall_back(&self, ended: Ended) -> Result<Opening, Ended> {
        if self.migrated.is_some() && !matches!(ended, Ended::Output(_)) {
            Ok(Opening::FellBack)
        } else {
            Err(ended)
        }
    }

    /// `LoadCredentials(allowAuthUrlV2: true)` for the broker; its next call
    /// gets a new token.
    fn reload_credentials(&mut self) -> Result<(), RegistrationError> {
        self.tokens.credentials = self.load_credentials(true)?;
        self.tokens.reset();
        Ok(())
    }

    /// `LoadCredentials(allowAuthUrlV2: false)` for the runner server.
    fn reload_pipelines_credentials(&mut self) -> Result<(), RegistrationError> {
        self.pipelines_tokens.credentials = self.load_credentials(false)?;
        self.pipelines_tokens.reset();
        Ok(())
    }

    /// `LoadCredentials`: the OAuth `.credentials_migrated` when there is
    /// one, else `.credentials` (`CredentialManager.cs:43-58`), with
    /// `authorizationUrlV2` when `allow_v2` and the migration allow it.
    fn load_credentials(&mut self, allow_v2: bool) -> Result<OAuthCredentials, RegistrationError> {
        let credentials = self
            .store
            .migrated_credentials()?
            .unwrap_or_else(|| self.credentials.clone());
        let use_v2 = allow_v2 && self.migration.allowed(Instant::now());
        Ok(credentials_for(credentials, use_v2))
    }

    fn opened(&mut self, session: String, failing: bool) -> Result<(), Ended> {
        self.session = Some(session);
        self.session_retries.opened();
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
        let owner_name = &self.identity.owner_name;
        authorized(&mut self.tokens, self.pause, async |token| {
            broker
                .create_session(client, token, owner_name, agent)
                .await
        })
        .await
    }

    /// Reports `error`, then waits for the next attempt, falls back or stops.
    async fn session_failed(
        &mut self,
        error: CallError,
        failing: &mut bool,
    ) -> Result<Step, Ended> {
        let failure = session_failure(&error);
        if self.migrated_retries_spent(failure) {
            return Ok(Step::FallBack);
        }
        // With the migration allowed no failure stops the attempts; each
        // one defers the migration (`BrokerMessageListener.cs:189-227`).
        let trace = format!("Session creation failed with exception: {error}");
        let error = if self.migration.defer_after_failure(Instant::now(), &trace) {
            error
        } else {
            self.session_stops(error, failure).await?
        };
        if !*failing {
            self.output.error(&format!(
                "Runner connect error: {error}. Retrying until reconnected."
            ))?;
            *failing = true;
        }
        tokio::time::sleep((self.pause)(SESSION_RETRY_WAIT)).await;
        Ok(Step::Retry)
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
    /// third leads to `.runner` at once, before any line or wait
    /// (`BrokerMessageListener.cs:177-187`).
    fn migrated_retries_spent(&mut self, failure: SessionFailure) -> bool {
        let Some(count) = self.migrated.as_mut() else {
            return false;
        };
        if matches!(failure, SessionFailure::Conflict) {
            return false;
        }
        *count += 1;
        *count >= MIGRATED_RETRIES
    }

    /// `invalid_client` from the token server, at once or when the
    /// credentials are tried again after another token error
    /// (`BrokerMessageListener.cs:189-210`).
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

    /// The lines `IsSessionCreationExceptionRetriable` writes.
    fn explain(&mut self, failure: SessionFailure) -> io::Result<()> {
        match failure {
            SessionFailure::Conflict => self
                .output
                .error("A session for this runner already exists."),
            SessionFailure::ClockSkew => self.output.error("The local machine's clock may be out of sync with the server time by more than five minutes. Please sync your clock with your domain or internet time and try again."),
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

    /// Waits for the next message, retrying like `GetNextMessageAsync`. An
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
            self.migration_duties(Instant::now()).await?;
            // A changed migration reloads the broker's credentials before
            // the next poll (`BrokerMessageListener.cs:292-297`).
            if self.migration.take_changed(Instant::now()) {
                self.reload_credentials().map_err(Ended::Files)?;
            }
            match self.poll().await {
                Ok(Some(message)) => {
                    self.poll_retries.delivered();
                    return Ok(message);
                }
                Ok(None) => {}
                Err(error) => self.poll_failed(error).await?,
            }
        }
    }

    /// The runner's telemetry and claims check tasks, run between polls
    /// (`Runner.cs:924-1114`).
    async fn migration_duties(&mut self, now: Instant) -> io::Result<()> {
        self.report_migration(now).await?;
        self.check_claims(now).await
    }

    /// `ReportAuthMigrationTelemetryAsync`: one text when due, within 30 s;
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
        self.output.error(&format!(
            "Failed to report auth migration telemetry: {error}"
        ))
    }

    /// `CheckOAuthTokenClaimsAsync`: every 100 min with the migration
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
        self.output.error(&format!(
            "Failed to fetch and check OAuth token claims: {error}"
        ))
    }

    /// The mismatch of the two issuers' tokens; none when both credentials
    /// get their tokens from one URL (`Runner.cs:985-1044`).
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

    /// A token from new credentials, as `GetTokenProvider` gives.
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
    /// the next poll goes out at once with the new status, as `OnJobStatus`
    /// cancels the poll's token (`BrokerMessageListener.cs:264-276,
    /// :313-317, :433-446`).
    async fn poll(&mut self) -> Result<Option<Message>, CallError> {
        let mut statuses = Statuses {
            busy: self.busy.subscribe(),
            full: self.jobs.slots.full(),
        };
        let status = statuses.current();
        let session = self.session.as_deref().unwrap_or_default();
        let report = Report {
            session_id: session,
            status,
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
            () = statuses.changed_from(status) => Ok(None),
        }
    }

    /// Opens a new session, stops, or waits before the next poll. A new
    /// session keeps the settings of the open one; when it fails with
    /// `.runner_migrated` the poll error stops the listener
    /// (`BrokerMessageListener.cs:348-357`).
    async fn poll_failed(&mut self, error: CallError) -> Result<(), Ended> {
        // With the migration allowed only a deprovisioned runner stops;
        // every other failure is retried (`BrokerMessageListener.cs:326-392`).
        let failure = match poll_failure(&error) {
            PollFailure::Deprovisioned => PollFailure::Deprovisioned,
            _ if self.migration.allowed(Instant::now()) => PollFailure::Retry,
            failure => failure,
        };
        match failure {
            PollFailure::SessionInvalid if !self.connection.skip_session_recover => {
                match self.open_session().await? {
                    Opening::Opened => Ok(()),
                    Opening::FellBack => Err(Ended::PollFailed(error)),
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
        if first {
            self.output.error(&format!(
                "Runner connect error: {error}. Retrying until reconnected."
            ))?;
        }
        let trace = format!("Get next message failed with exception: {error}");
        self.migration.defer_after_failure(Instant::now(), &trace);
        // The connection is created anew before the next poll
        // (`RefreshBrokerConnectionAsync`).
        self.reload_credentials().map_err(Ended::Files)?;
        tokio::time::sleep((self.pause)(wait)).await;
        Ok(())
    }

    /// Deletes the open session, if any (`DeleteSessionAsync`).
    ///
    /// # Errors
    ///
    /// Fails when the broker does not delete it.
    pub async fn close(&mut self) -> Result<(), CallError> {
        let Some(session) = self.session.take() else {
            return Ok(());
        };
        let (broker, client) = (&self.connection.broker, &self.client);
        authorized(&mut self.tokens, self.pause, async |token| {
            broker.delete_session(client, token, &session).await
        })
        .await
    }

    /// Acknowledges the job request with the current status
    /// (`AcknowledgeMessageAsync`, `BrokerMessageListener.cs:433-446`); no
    /// retry.
    ///
    /// # Errors
    ///
    /// Fails when the broker does not acknowledge it.
    pub async fn acknowledge(&mut self, runner_request_id: &str) -> Result<(), CallError> {
        let session = self.session.as_deref().unwrap_or_default();
        let report = Report {
            session_id: session,
            status: status_of(*self.busy.borrow() || *self.jobs.slots.full().borrow()),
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
    /// access token (`Runner.cs:724-731`; measured: a token request before
    /// every `acquirejob`). A 401 renews it like every listener call.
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

    /// Sends `call` to the runner server with the runner's access token,
    /// which a 401 renews like every listener call.
    ///
    /// # Errors
    ///
    /// Fails without a runner server, and when the call fails.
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

    /// The auth migration state of the registration.
    pub fn migration(&mut self) -> &mut AuthMigration {
        &mut self.migration
    }

    /// `ForceTokenRefresh`: the credentials are read again and the next call
    /// gets a new access token (`RefreshListenerTokenAsync`).
    ///
    /// # Errors
    ///
    /// Stops when the credentials cannot be read.
    pub fn refresh_token(&mut self) -> Result<(), Ended> {
        self.reload_credentials().map_err(Ended::Files)
    }

    /// `runOnce`: an ephemeral registration takes one job and stops
    /// (`Runner.cs:331`).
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

    /// The runner version the listener reports.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.identity.version
    }

    /// The runner name of the registration.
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
        JobInputs {
            output: self.output.clone(),
            client: self.client.clone(),
            settings: Rc::clone(&self.jobs),
            version: self.identity.version.clone(),
            agent_name: self.agent_name.clone(),
        }
    }

    /// Where the listener writes its lines.
    pub fn output(&mut self) -> &mut O {
        &mut self.output
    }
}

/// The status a registration reports: `Busy` while its job runs or waits
/// for a slot, or while every job slot of the process is taken.
fn status_of(busy: bool) -> Status {
    if busy { Status::Busy } else { Status::Online }
}

/// What the status of a registration is made of.
struct Statuses {
    /// True while a job of the registration runs or waits for a slot.
    busy: watch::Receiver<bool>,
    /// True while every job slot of the process is taken.
    full: watch::Receiver<bool>,
}

impl Statuses {
    /// The status now; later changes are seen by [`Statuses::changed_from`].
    fn current(&mut self) -> Status {
        status_of(*self.busy.borrow_and_update() || *self.full.borrow_and_update())
    }

    /// Returns once the status is no longer `status`; a change of one part
    /// that leaves the status as it was does not cancel the poll.
    async fn changed_from(&mut self, status: Status) {
        loop {
            tokio::select! {
                Ok(()) = self.busy.changed() => {}
                Ok(()) = self.full.changed() => {}
                else => return std::future::pending().await,
            }
            if self.current() != status {
                return;
            }
        }
    }
}

/// `AbsoluteUri` of both URLs compared without regard to case
/// (`Runner.cs:997`).
fn same_url(first: &str, second: &str) -> Result<bool, String> {
    let parse = |url: &str| Url::parse(url).map_err(|error| format!("{url} is not a URL: {error}"));
    Ok(parse(first)?
        .as_str()
        .eq_ignore_ascii_case(parse(second)?.as_str()))
}

/// `ServerUrl`, unless it is empty or names `ServerUrlV2` without regard to
/// case (`BrokerMessageListener.cs:126-131`).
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

/// How a failed session attempt counts (`IsSessionCreationExceptionRetriable`).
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

/// What a failed poll leads to (`GetNextMessageAsync`,
/// `IsGetNextMessageExceptionRetriable`).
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
