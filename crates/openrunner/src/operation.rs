//! What the admin of a serving process starts: the registrations it adds and
//! removes and the version it installs. All of them load for longer than a
//! request may take, so the work runs beside the serving, one operation at a
//! time, and its state can be read meanwhile and afterwards.

use std::cell::{Cell, RefCell};
use std::fmt::Display;
use std::io;
use std::rc::Rc;
use std::time::Duration;

use openrunner_protocol::github::{Api, RequestError, Secret};
use openrunner_protocol::http::HttpError;
use openrunner_protocol::pipelines::AgentError;
use openrunner_protocol::vss;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

use crate::app_connect::{ExchangeError, exchange};
use crate::command::{CommandSettings, PromptError, Silent, Terminal, are_labels};
use crate::configure::{Configure, ConfigureError, Host};
use crate::github_app::{AppStore, AppStoreError};
use crate::password::PasswordError;
use crate::registrations::{Registrations, StoreError};
use crate::remove::{Remove, RemoveError};
use crate::restart::RestartError;
use crate::serve::one_line;
use crate::settings::SettingsStore;
use crate::update::UpdateError;
use crate::updates::Updates;

/// How long a process that ends waits for the running operation, counted
/// from the stop. The service manager kills the process after 90 seconds.
pub const END_LIMIT: Duration = Duration::from_secs(75);

/// Why an operation did not start.
#[derive(Debug, thiserror::Error)]
pub enum OperationError {
    #[error("another operation runs")]
    Busy,
    #[error("the process takes no operation before its restart")]
    Restarting,
    #[error("there is no such registration")]
    Unknown,
    #[error("one token is needed: a registration token or a personal access token")]
    Token,
    #[error("a label is too long")]
    Label,
    #[error("no new version is known")]
    NoNewVersion,
    #[error("the service cannot write to the directory of its installed versions or of its link")]
    CannotInstall,
    #[error("a GitHub App is connected already")]
    Connected,
    #[error("the answer does not belong to the form that this server gave out last")]
    State,
    #[error(transparent)]
    Random(#[from] PasswordError),
    #[error(transparent)]
    Restart(#[from] RestartError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("the operations have ended")]
    Ended,
}

/// A registration to add. A text that is empty counts as left out.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(clippy::struct_excessive_bools, reason = "independent options")]
pub struct Addition {
    url: String,
    token: Option<String>,
    pat: Option<String>,
    /// The name on GitHub; the name of the machine without one.
    name: Option<String>,
    /// The name of the directory; the name on GitHub without one.
    registration: Option<String>,
    runner_group: Option<String>,
    /// Labels with a comma between them.
    labels: Option<String>,
    work: Option<String>,
    #[serde(default)]
    no_default_labels: bool,
    #[serde(default)]
    replace: bool,
    #[serde(default)]
    disable_update: bool,
    #[serde(default)]
    ephemeral: bool,
}

/// How a registration is removed.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Removal {
    registration: String,
    token: Option<String>,
    pat: Option<String>,
    /// Deletes only the files; GitHub is not asked and needs no token.
    #[serde(default)]
    local: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Add,
    Remove,
    Update,
    /// Takes the GitHub App that was registered for this server.
    Connect,
}

/// The name of the operation that connects the GitHub App.
pub const APP: &str = "github-app";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Running,
    Done,
    Failed,
}

/// A registration that GitHub has and this machine does not.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OnGitHub {
    pub name: String,
    pub id: u64,
}

/// The running operation or the last one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Operation {
    /// Tells it from the others of this process.
    pub id: u64,
    pub kind: Kind,
    /// The registration, or the version of an update.
    pub name: String,
    pub state: State,
    /// Why it failed, or what a done one could not do.
    pub code: Option<&'static str>,
    pub on_github: Option<OnGitHub>,
}

/// The state that the one who asks and the one who works share.
#[derive(Clone, Default)]
pub struct Current(Rc<RefCell<Option<Operation>>>);

impl Current {
    #[must_use]
    pub fn get(&self) -> Option<Operation> {
        self.0.borrow().clone()
    }

    /// The line for the log when the process ends before the operation; none
    /// when no operation runs.
    #[must_use]
    pub fn given_up(&self) -> Option<String> {
        let operation = self.get().filter(|last| last.state == State::Running)?;
        let name = one_line(&operation.name);
        let work = match operation.kind {
            Kind::Add => "Adding",
            Kind::Remove => "Removing",
            Kind::Update => {
                return Some(format!(
                    "The update to version {name} was given up, because the service ends."
                ));
            }
            Kind::Connect => {
                return Some(
                    "Connecting the GitHub App was given up, because the service ends: when the \
                     service has no App after its start, delete the App on GitHub and connect \
                     again."
                        .to_owned(),
                );
            }
        };
        Some(format!(
            "{work} the registration {name} was given up, because the service ends: check whether \
             GitHub lists it. A directory of it that starts with '.' and ends with '.new' must be \
             deleted before it is added again."
        ))
    }
}

/// How an operation that the service started for itself ended.
#[derive(Debug, PartialEq, Eq)]
pub struct Outcome {
    pub state: State,
    pub code: Option<&'static str>,
    /// What failed, in one line and without the token.
    pub failure: Option<String>,
}

/// The work of one operation. The one on a registration has the arguments
/// and flags of a command.
struct Task {
    kind: Kind,
    name: String,
    /// The kind of the token and the token.
    secret: Option<(&'static str, Secret)>,
    args: Vec<(&'static str, String)>,
    flags: Vec<&'static str>,
    /// Who waits for the end of an operation that the service started for
    /// itself. Such an operation is not the one that the admin is told of.
    reply: Option<oneshot::Sender<Outcome>>,
    /// The number on GitHub of the one registration that an addition may
    /// replace; any one when absent.
    replace_only: Option<u64>,
}

impl Task {
    fn command(&self) -> CommandSettings<Silent> {
        let secret = self.secret.iter();
        let secret = secret.map(|(name, secret)| (*name, secret.expose().to_owned()));
        let args = self.args.iter().cloned().chain(secret);
        CommandSettings::new(
            args.map(|(name, value)| (name.to_owned(), value)),
            self.flags.iter().map(|flag| (*flag).to_owned()),
            Vec::new(),
            Silent,
        )
    }

    /// `text` without the token, which the answer of a server may repeat.
    fn without_secret(&self, text: &str) -> String {
        match &self.secret {
            // An empty secret is found between all letters of a text.
            Some((_, secret)) if !secret.expose().is_empty() => {
                text.replace(secret.expose(), "***")
            }
            _ => text.to_owned(),
        }
    }
}

/// How GitHub is reached.
pub struct GitHub {
    pub api: Api,
    pub client: Client,
    pub policy: vss::Policy,
    /// Turns each retry wait into the time slept.
    pub pause: fn(Duration) -> Duration,
}

/// Starts operations and tells how they go.
pub struct Operations {
    store: Registrations,
    apps: AppStore,
    /// The name of a registration that is given none.
    default_name: String,
    updates: Rc<Updates>,
    current: Current,
    /// Whether an operation runs that the service started for itself.
    quiet: Rc<Cell<bool>>,
    tasks: mpsc::UnboundedSender<Task>,
}

/// Carries the operations out.
pub struct Worker {
    github: GitHub,
    store: Registrations,
    apps: AppStore,
    /// What a new registration tells about this machine now.
    host: Rc<RefCell<Host>>,
    settings: Rc<SettingsStore>,
    updates: Rc<Updates>,
    current: Current,
    quiet: Rc<Cell<bool>>,
    tasks: mpsc::UnboundedReceiver<Task>,
}

/// The operations on the registrations of `store`, for a machine that
/// `host` tells about, and the installs of `updates`. `settings` holds the
/// values of a registration and makes the process take a change. `apps`
/// keeps the GitHub App of the server.
#[must_use]
pub fn operations(
    github: GitHub,
    store: Registrations,
    apps: AppStore,
    host: Rc<RefCell<Host>>,
    settings: Rc<SettingsStore>,
    updates: Rc<Updates>,
) -> (Operations, Worker) {
    let (tasks, received) = mpsc::unbounded_channel();
    let current = Current::default();
    let quiet = Rc::new(Cell::new(false));
    let operations = Operations {
        store: store.clone(),
        apps: apps.clone(),
        default_name: host.borrow().default_name.clone(),
        updates: Rc::clone(&updates),
        current: current.clone(),
        quiet: Rc::clone(&quiet),
        tasks,
    };
    let worker = Worker {
        github,
        store,
        apps,
        host,
        settings,
        updates,
        current,
        quiet,
        tasks: received,
    };
    (operations, worker)
}

impl Operations {
    /// The running operation or the last one.
    #[must_use]
    pub fn current(&self) -> Option<Operation> {
        self.current.get()
    }

    /// The new versions of this program.
    #[must_use]
    pub fn updates(&self) -> &Updates {
        &self.updates
    }

    /// Starts to add a registration.
    ///
    /// # Errors
    ///
    /// Fails when another operation runs or an argument is wrong that the
    /// command would leave out.
    pub fn add(&self, addition: Addition) -> Result<Operation, OperationError> {
        let secret = one_secret(addition.token, addition.pat)?;
        let labels = given(addition.labels);
        if !labels.as_deref().is_none_or(are_labels) {
            return Err(OperationError::Label);
        }
        let name = given(addition.name);
        let registration = given(addition.registration)
            .or_else(|| name.clone())
            .unwrap_or_else(|| self.default_name.clone());
        let args = [
            ("url", given(Some(addition.url))),
            ("name", name),
            ("runnergroup", given(addition.runner_group)),
            ("labels", labels),
            ("work", given(addition.work)),
        ];
        let flags = [
            ("unattended", true),
            ("no-default-labels", addition.no_default_labels),
            ("replace", addition.replace),
            ("disableupdate", addition.disable_update),
            ("ephemeral", addition.ephemeral),
        ];
        self.start(Task {
            kind: Kind::Add,
            name: registration,
            secret: Some(secret),
            args: args
                .into_iter()
                .filter_map(|(name, value)| Some((name, value?)))
                .collect(),
            flags: set(&flags),
            reply: None,
            replace_only: None,
        })
    }

    /// Starts to remove a registration.
    ///
    /// # Errors
    ///
    /// Fails when another operation runs, there is no such registration or
    /// the token is missing.
    pub fn remove(&self, removal: Removal) -> Result<Operation, OperationError> {
        let name = removal.registration;
        if !self.store.names()?.contains(&name) {
            return Err(OperationError::Unknown);
        }
        let secret = if removal.local {
            None
        } else {
            Some(one_secret(removal.token, removal.pat)?)
        };
        self.start(Task {
            kind: Kind::Remove,
            name: name.clone(),
            secret,
            args: vec![("registration", name)],
            flags: set(&[("unattended", true), ("local", removal.local)]),
            reply: None,
            replace_only: None,
        })
    }

    /// Starts to install the new version that was found.
    ///
    /// # Errors
    ///
    /// Fails when another operation runs, no new version is known or it
    /// cannot be written.
    pub fn update(&self) -> Result<Operation, OperationError> {
        if !self.updates.can_install() {
            return Err(OperationError::CannotInstall);
        }
        let version = self.updates.new_version();
        self.start(Task {
            kind: Kind::Update,
            name: version.ok_or(OperationError::NoNewVersion)?,
            secret: None,
            args: Vec::new(),
            flags: Vec::new(),
            reply: None,
            replace_only: None,
        })
    }

    /// Where the GitHub App of the server is kept.
    #[must_use]
    pub fn apps(&self) -> &AppStore {
        &self.apps
    }

    /// Starts to take the GitHub App that GitHub registered and gave `code`
    /// for.
    ///
    /// # Errors
    ///
    /// Fails when another operation runs or the server has an App already.
    pub fn connect(&self, code: String) -> Result<Operation, OperationError> {
        if self.apps.is_taken() {
            return Err(OperationError::Connected);
        }
        self.start(Task {
            kind: Kind::Connect,
            name: APP.to_owned(),
            secret: Some(("code", Secret::new(code))),
            args: Vec::new(),
            flags: Vec::new(),
            reply: None,
            replace_only: None,
        })
    }

    /// The registrations that the operations work on.
    #[must_use]
    pub fn store(&self) -> &Registrations {
        &self.store
    }

    /// Starts to add the registration `name` for `url` with a registration
    /// `token` that the service asked for itself. The registration of that
    /// name that GitHub still lists for `url` is taken over only when it
    /// has the number `replace`, so the caller gives the number of one that
    /// this machine closed, and makes sure that this machine has no
    /// registration `name`.
    ///
    /// # Errors
    ///
    /// Fails when another operation runs.
    pub fn add_quietly(
        &self,
        url: &str,
        name: &str,
        token: Secret,
        replace: Option<u64>,
    ) -> Result<oneshot::Receiver<Outcome>, OperationError> {
        self.start_quietly(Task {
            kind: Kind::Add,
            name: name.to_owned(),
            secret: Some(("token", token)),
            args: vec![("url", url.to_owned()), ("name", name.to_owned())],
            flags: set(&[("unattended", true), ("replace", replace.is_some())]),
            reply: None,
            replace_only: replace,
        })
    }

    /// Starts to delete the files of the registration `name`. GitHub is not
    /// asked.
    ///
    /// # Errors
    ///
    /// Fails when another operation runs.
    pub fn close_quietly(&self, name: &str) -> Result<oneshot::Receiver<Outcome>, OperationError> {
        self.start_quietly(Task {
            kind: Kind::Remove,
            name: name.to_owned(),
            secret: None,
            args: vec![("registration", name.to_owned())],
            flags: vec!["unattended", "local"],
            reply: None,
            replace_only: None,
        })
    }

    /// Whether an operation runs, of the admin or of the service.
    fn is_busy(&self) -> bool {
        let last = self.current.get();
        self.quiet.get() || last.is_some_and(|last| last.state == State::Running)
    }

    /// Starts an operation that the admin is not told of: the last
    /// operation of the admin stays the one that is shown.
    fn start_quietly(&self, mut task: Task) -> Result<oneshot::Receiver<Outcome>, OperationError> {
        if self.is_busy() {
            return Err(OperationError::Busy);
        }
        let (reply, ended) = oneshot::channel();
        task.reply = Some(reply);
        self.tasks.send(task).map_err(|_| OperationError::Ended)?;
        self.quiet.set(true);
        Ok(ended)
    }

    fn start(&self, task: Task) -> Result<Operation, OperationError> {
        let last = self.current.get();
        if self.is_busy() {
            return Err(OperationError::Busy);
        }
        let operation = Operation {
            id: last.map_or(0, |last| last.id) + 1,
            kind: task.kind,
            name: task.name.clone(),
            state: State::Running,
            code: None,
            on_github: None,
        };
        self.tasks.send(task).map_err(|_| OperationError::Ended)?;
        self.current.0.replace(Some(operation.clone()));
        Ok(operation)
    }
}

/// The names of the flags that are on.
fn set(flags: &[(&'static str, bool)]) -> Vec<&'static str> {
    flags
        .iter()
        .filter(|(_, on)| *on)
        .map(|(name, _)| *name)
        .collect()
}

/// `text` without the space around it, unless nothing is left.
fn given(text: Option<String>) -> Option<String> {
    text.map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// The one token that is given, with its kind.
fn one_secret(
    token: Option<String>,
    pat: Option<String>,
) -> Result<(&'static str, Secret), OperationError> {
    match (given(token), given(pat)) {
        (Some(token), None) => Ok(("token", Secret::new(token))),
        (None, Some(pat)) => Ok(("pat", Secret::new(pat))),
        _ => Err(OperationError::Token),
    }
}

/// How an operation ended.
struct Ended {
    state: State,
    code: Option<&'static str>,
    on_github: Option<OnGitHub>,
    /// What failed, for the log.
    failure: Option<String>,
}

impl Ended {
    const DONE: Self = Self {
        state: State::Done,
        code: None,
        on_github: None,
        failure: None,
    };

    fn failed(code: &'static str, error: &impl Display) -> Self {
        Self {
            state: State::Failed,
            code: Some(code),
            on_github: None,
            failure: Some(error.to_string()),
        }
    }
}

impl Worker {
    /// The state of the operations, which outlives the worker.
    #[must_use]
    pub fn current(&self) -> Current {
        self.current.clone()
    }

    /// Carries out one operation after the other until nobody can start one
    /// any more.
    ///
    /// # Errors
    ///
    /// Fails when a line cannot be written to `terminal`.
    pub async fn run<T: Terminal>(mut self, terminal: &Rc<RefCell<T>>) -> io::Result<()> {
        while let Some(mut task) = self.tasks.recv().await {
            let ended = match task.kind {
                Kind::Add => Box::pin(self.add(&task)).await,
                Kind::Remove => Box::pin(self.remove(&task)).await,
                Kind::Update => Box::pin(self.update(&task)).await,
                Kind::Connect => Box::pin(self.connect(&task)).await,
            };
            if let Some(reply) = task.reply.take() {
                self.quiet.set(false);
                let failure = ended.failure.as_deref();
                // Nobody waits any more when the service ends.
                reply
                    .send(Outcome {
                        state: ended.state,
                        code: ended.code,
                        failure: failure.map(|failure| one_line(&task.without_secret(failure))),
                    })
                    .ok();
                continue;
            }
            if let Some(operation) = self.current.0.borrow_mut().as_mut() {
                operation.state = ended.state;
                operation.code = ended.code;
                operation.on_github = ended.on_github;
            }
            if let Some(failure) = ended.failure {
                let failure = one_line(&task.without_secret(&failure));
                let name = one_line(&task.name);
                terminal.borrow_mut().write_error(&match task.kind {
                    Kind::Add => format!("The registration {name} was not added: {failure}"),
                    Kind::Remove => format!("Removing the registration {name} failed: {failure}"),
                    Kind::Update => format!("The update to version {name} failed: {failure}"),
                    Kind::Connect => format!("The GitHub App was not connected: {failure}"),
                })?;
            }
        }
        Ok(())
    }

    async fn add(&self, task: &Task) -> Ended {
        let configure = Configure {
            command: task.command(),
            api: self.github.api.clone(),
            client: self.github.client.clone(),
            store: self.store.clone(),
            host: self.host.borrow().clone(),
            registration: Some(task.name.clone()),
            replace_only: task.replace_only,
            policy: self.github.policy,
            pause: self.github.pause,
        };
        match configure.run().await {
            Ok(_) => {
                self.settings.reload().await;
                Ended::DONE
            }
            Err(error) => not_added(&error),
        }
    }

    async fn remove(&self, task: &Task) -> Ended {
        let remove = Remove {
            command: task.command(),
            api: self.github.api.clone(),
            client: self.github.client.clone(),
            store: self.store.clone(),
            policy: self.github.policy,
            pause: self.github.pause,
        };
        if let Err(error) = remove.run().await {
            return Ended::failed(removal_code(&error), &error);
        }
        // It takes no new job before it loses its settings, since one of
        // them may refuse jobs.
        self.settings.reload().await;
        // What the service closed for itself may come back under the same
        // name, and then it has the settings that the admin gave it.
        if task.reply.is_some() {
            return Ended::DONE;
        }
        match self.settings.forget(&task.name) {
            Ok(false) => Ended::DONE,
            Ok(true) => {
                self.settings.reload().await;
                Ended::DONE
            }
            Err(error) => Ended {
                code: Some("settings_kept"),
                failure: Some(format!(
                    "it is removed, but its settings stay in the config file: {error}"
                )),
                ..Ended::DONE
            },
        }
    }

    async fn update(&self, task: &Task) -> Ended {
        match self.updates.install(&task.name).await {
            Ok(()) => Ended::DONE,
            Err(error) => Ended::failed(update_code(&error), &error),
        }
    }
}

impl Worker {
    /// Changes the code of the task for the App and its key, and keeps
    /// them. The code is good for one exchange, so it is not spent while
    /// the server has an App.
    async fn connect(&self, task: &Task) -> Ended {
        let code = task.secret.as_ref().map(|(_, code)| code.expose());
        let (api, client) = (&self.github.api, &self.github.client);
        match exchange(api, client, &self.apps, code.unwrap_or_default()).await {
            Ok(_) => Ended::DONE,
            Err(ExchangeError::Store(error)) => Ended::failed(app_code(&error), &error),
            Err(ExchangeError::Request(error)) => Ended::failed(conversion_code(&error), &error),
        }
    }
}

/// Only the code goes to GitHub, so a request that GitHub refuses had a
/// code that it does not take.
fn conversion_code(error: &RequestError) -> &'static str {
    match error {
        RequestError::Http(HttpError::Status { status, .. }) if status.is_client_error() => {
            "code_refused"
        }
        error => request_code(error),
    }
}

fn app_code(error: &AppStoreError) -> &'static str {
    match error {
        AppStoreError::Connected => "app_connected",
        AppStoreError::Answer | AppStoreError::Key(_) => "github_failed",
        AppStoreError::File(_) | AppStoreError::Broken(_) => "internal",
    }
}

fn not_added(error: &ConfigureError) -> Ended {
    let code = addition_code(error);
    match error {
        // The error repeats the address, which may hold a password.
        ConfigureError::Url(_) => Ended::failed(
            code,
            &"its address is not a repository, an organization or an enterprise on \
              https://github.com",
        ),
        ConfigureError::NotSaved { name, agent_id, .. } => Ended {
            on_github: Some(OnGitHub {
                name: name.clone(),
                id: *agent_id,
            }),
            ..Ended::failed(code, error)
        },
        _ => Ended::failed(code, error),
    }
}

fn addition_code(error: &ConfigureError) -> &'static str {
    match error {
        ConfigureError::Prompt(PromptError::Unattended("url")) | ConfigureError::Url(_) => {
            "wrong_url"
        }
        ConfigureError::Request(error) | ConfigureError::Agent(AgentError::Request(error)) => {
            request_code(error)
        }
        ConfigureError::Agent(AgentError::Unusable(_)) => "github_failed",
        ConfigureError::Pool(_) => "no_group",
        ConfigureError::Labels(_) => "no_labels",
        ConfigureError::Store(error) => store_code(error),
        ConfigureError::RunnerExists(_) => "taken_on_github",
        ConfigureError::Cleanup { error, .. } => addition_code(error),
        ConfigureError::NotSaved { .. } => "not_saved",
        ConfigureError::Prompt(_) | ConfigureError::Key(_) | ConfigureError::KeyTask(_) => {
            "internal"
        }
    }
}

fn removal_code(error: &RemoveError) -> &'static str {
    match error {
        RemoveError::Request(error) => request_code(error),
        RemoveError::Url(_) | RemoveError::NoGitHubUrl(_) | RemoveError::Registration(_) => {
            "broken_registration"
        }
        RemoveError::Io { .. } => "files_left",
        RemoveError::Store(error) => store_code(error),
        RemoveError::Prompt(_) | RemoveError::NoRegistration(_) | RemoveError::Several(_) => {
            "internal"
        }
    }
}

fn update_code(error: &UpdateError) -> &'static str {
    match error {
        UpdateError::Request { .. } | UpdateError::Http(HttpError::Transport { .. }) => {
            "release_unreachable"
        }
        UpdateError::Http(_)
        | UpdateError::Json(_)
        | UpdateError::InvalidVersion(_)
        | UpdateError::Downgrade { .. }
        | UpdateError::TagMismatch { .. }
        | UpdateError::MissingAsset(_)
        | UpdateError::InvalidAssetUrl(_) => "bad_release",
        UpdateError::InvalidChecksumLine(_)
        | UpdateError::MissingChecksum(_)
        | UpdateError::ChecksumMismatch { .. }
        | UpdateError::Signature(_)
        | UpdateError::NotElf
        | UpdateError::NotMachO
        | UpdateError::NotPe => "not_trusted",
        UpdateError::Io { .. } | UpdateError::LinkIsDirectory(_) => "not_installed",
        UpdateError::Config(_) | UpdateError::UnsupportedArch(_) | UpdateError::Terminal(_) => {
            "internal"
        }
    }
}

fn store_code(error: &StoreError) -> &'static str {
    match error {
        StoreError::BadName(_) => "wrong_name",
        StoreError::Exists { .. } => "name_taken",
        StoreError::Leftover { .. } => "leftover",
        StoreError::Io { .. } | StoreError::Registration(_) => "internal",
    }
}

/// GitHub answers a wrong token and a token of another address in the same
/// way as an address that does not exist.
fn request_code(error: &RequestError) -> &'static str {
    match error {
        RequestError::Http(HttpError::Status { status, .. })
            if matches!(status.as_u16(), 401 | 403 | 404) =>
        {
            "token_refused"
        }
        RequestError::Http(HttpError::Transport { .. }) => "github_unreachable",
        _ => "github_failed",
    }
}

#[cfg(test)]
#[path = "operation_tests.rs"]
pub(crate) mod tests;
