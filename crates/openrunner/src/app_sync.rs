//! The registrations that the GitHub App of the server leads to. While the
//! setting `github_app_sync` is on, a serving process reads now and then
//! which repositories the owner chose for the App. A chosen repository
//! without a registration on this machine gets one, and a registration that
//! was opened here in this way is closed when its repository is chosen no
//! more. A registration that somebody else added is never changed.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use openrunner_protocol::github::{Api, GitHubUrl, Scope, Secret, TokenKind};
use openrunner_protocol::jwt;
use openrunner_protocol::timestamp::millisecond_utc;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, watch};

use crate::auto_update::turned_on;
use crate::command::Terminal;
use crate::config::LogLevel;
use crate::files::{self, Access, FileError};
use crate::github_app::AppStore;
use crate::manage::Manager;
use crate::operation::{OperationError, Outcome, State};
use crate::registration::RegistrationDir;
use crate::registrations::Registrations;
use crate::serve::{one_line, turned};

const FILE: &str = "github-app-registrations.json";

/// The most registrations that the file of the marks is read for.
const MARK_LIMIT: usize = 1000;

/// The largest file of the marks: [`MARK_LIMIT`] marks of 512 bytes.
const FILE_BYTES: u64 = 512 * 1024;

/// The most failures that are kept as written.
const TOLD_LIMIT: usize = 1000;

/// When a serving process reads the repositories of the App.
#[derive(Clone, Copy)]
pub struct Pace {
    /// The wait before the first read.
    pub first: Duration,
    pub interval: Duration,
    /// The wait between two registrations that are opened, in which the
    /// admin can start an operation, and before another try while one runs.
    pub between: Duration,
    /// How often a start is tried while another operation runs.
    pub tries: u32,
}

impl Pace {
    pub const USUAL: Self = Self {
        first: Duration::from_secs(20),
        interval: Duration::from_mins(5),
        between: Duration::from_secs(2),
        tries: 30,
    };
}

/// A registration that was opened here for a repository of the App.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mark {
    /// The name of its directory.
    pub name: String,
    pub url: String,
    /// Its number on GitHub. A registration that was added later under the
    /// same name has another one.
    pub agent_id: u64,
    /// Whether it was closed here. GitHub still lists it then, and only
    /// the one with this number may be taken over under the name again.
    #[serde(default)]
    pub closed: bool,
}

/// The marks of `marks` that fit in the file: the oldest closed ones go
/// first.
fn fitting(marks: &[Mark]) -> Vec<Mark> {
    let mut over = marks.len().saturating_sub(MARK_LIMIT);
    let keeps = |mark: &&Mark| {
        let goes = over > 0 && mark.closed;
        over -= usize::from(goes);
        !goes
    };
    marks.iter().filter(keeps).cloned().collect()
}

/// The file of the marks. Without a mark no registration is ever closed,
/// so a file that cannot be read stops the work instead.
#[derive(Clone, Debug)]
pub struct Marks {
    path: PathBuf,
}

impl Marks {
    #[must_use]
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(FILE),
        }
    }

    /// The marks; none without the file.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read, another account can read it, or
    /// it does not hold marks.
    pub fn read(&self) -> Result<Vec<Mark>, String> {
        let text = match files::read_text_within(&self.path, Access::Private, FILE_BYTES) {
            Ok(text) => text,
            Err(FileError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
                return Ok(Vec::new());
            }
            Err(error) => return Err(error.to_string()),
        };
        let marks: Vec<Mark> = serde_json::from_str(&text)
            .map_err(|_| format!("{}: not the file of the marks", self.path.display()))?;
        if marks.len() > MARK_LIMIT {
            return Err(format!("{}: too many marks", self.path.display()));
        }
        Ok(marks)
    }

    /// Replaces the marks.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be written; the old marks stay then.
    pub fn write(&self, marks: &[Mark]) -> Result<(), String> {
        let text = serde_json::to_string(&fitting(marks)).map_err(|error| error.to_string())?;
        files::write_private_for_owner(&self.path, text.as_bytes())
            .map_err(|error| error.to_string())
    }
}

/// What a registration of this machine tells about itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Local {
    pub name: String,
    /// The address and the number on GitHub; none when its files cannot be
    /// read.
    pub known: Option<(String, u64)>,
}

/// A registration that a repository gets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Addition {
    pub url: GitHubUrl,
    pub name: String,
    /// The number on GitHub of the registration of this name that is taken
    /// over: the one that was closed here for the same repository. One
    /// with another number is the one of another machine and stays.
    pub replace: Option<u64>,
}

/// What one look does.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub adds: Vec<Addition>,
    /// The registrations that are closed.
    pub closes: Vec<Mark>,
    /// The marks that still hold: of a registration that is still the one
    /// that was opened, and of a closed one whose name nothing else has.
    pub kept: Vec<Mark>,
    /// The names that a chosen repository needs and another registration
    /// has.
    pub taken: Vec<String>,
    /// The registrations that cannot be read. While there is one, no
    /// repository gets a registration.
    pub unread: Vec<String>,
}

/// Whether two addresses name the same repository. GitHub tells no upper
/// from lower case in them.
fn is_same(one: &str, other: &str) -> bool {
    one.trim_end_matches('/')
        .eq_ignore_ascii_case(other.trim_end_matches('/'))
}

/// The name of the registration that `machine` opens for `repo`, with only
/// the characters that the name of a registration may hold.
#[must_use]
pub fn name_for(machine: &str, repo: &str) -> String {
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    let name: String = [machine, "-", repo]
        .concat()
        .chars()
        .map(|c| if allowed(c) { c } else { '-' })
        .collect();
    // A name that starts with a dot is the name of no registration.
    match name.strip_prefix('.') {
        Some(rest) => ["-", rest].concat(),
        None => name,
    }
}

/// What to do when the App may see `selected`, this machine has `local` and
/// opened `marks` itself. Only a mark whose registration is still the one
/// that was opened leads to a close, and a repository that has any
/// registration here gets no second one.
#[must_use]
pub fn plan(machine: &str, selected: &[GitHubUrl], local: &[Local], marks: &[Mark]) -> Plan {
    let fits =
        |mark: &Mark, (url, id): &(String, u64)| is_same(url, &mark.url) && *id == mark.agent_id;
    let found = |mark: &Mark| local.iter().find(|local| local.name == mark.name);
    // A registration that cannot be read now keeps its mark for later, and
    // a closed one keeps it until something else has its name.
    let is_kept = |mark: &Mark| match found(mark) {
        None => mark.closed,
        Some(_) if mark.closed => false,
        Some(local) => local.known.as_ref().is_none_or(|known| fits(mark, known)),
    };
    let is_ours = |mark: &Mark| {
        let known = found(mark).and_then(|local| local.known.as_ref());
        !mark.closed && known.is_some_and(|known| fits(mark, known))
    };
    let is_selected = |url: &str| selected.iter().any(|one| is_same(one.as_str(), url));
    let kept: Vec<Mark> = marks.iter().filter(|mark| is_kept(mark)).cloned().collect();
    let closes = kept
        .iter()
        .filter(|mark| is_ours(mark) && !is_selected(&mark.url));
    let unread = local.iter().filter(|local| local.known.is_none());
    let mut plan = Plan {
        closes: closes.cloned().collect(),
        unread: unread.map(|local| local.name.clone()).collect(),
        kept,
        ..Plan::default()
    };
    // A registration that cannot be read may be the one of any repository.
    if !plan.unread.is_empty() {
        return plan;
    }
    let mut names: Vec<String> = local.iter().map(|local| local.name.clone()).collect();
    for url in selected {
        let Scope::Repository { repo, .. } = url.scope() else {
            continue;
        };
        let has_one = |local: &Local| {
            let known = local.known.as_ref();
            known.is_some_and(|(known, _)| is_same(known, url.as_str()))
        };
        if local.iter().any(has_one) {
            continue;
        }
        let name = name_for(machine, repo);
        if names.iter().any(|taken| taken.eq_ignore_ascii_case(&name)) {
            plan.taken.push(name);
        } else {
            names.push(name.clone());
            let was_closed =
                |mark: &Mark| mark.closed && mark.name == name && is_same(&mark.url, url.as_str());
            plan.adds.push(Addition {
                replace: plan
                    .kept
                    .iter()
                    .find(|mark| was_closed(mark))
                    .map(|mark| mark.agent_id),
                url: url.clone(),
                name,
            });
        }
    }
    plan
}

/// The repositories that the owner chose for the App.
pub struct Selection {
    /// Acts as the App in the account of the owner; none while the App is
    /// installed nowhere.
    pub token: Option<Secret>,
    pub repositories: Vec<GitHubUrl>,
}

/// What a look needs from GitHub and from the operations of the process.
pub(crate) trait Work {
    /// The repositories of the App; none while the server has no App.
    async fn read(&self) -> Result<Option<Selection>, String>;

    /// A registration token for `url`.
    async fn token(&self, selection: &Selection, url: &GitHubUrl) -> Result<Secret, String>;

    fn add(
        &self,
        addition: &Addition,
        token: Secret,
    ) -> Result<oneshot::Receiver<Outcome>, OperationError>;

    fn close(&self, name: &str) -> Result<oneshot::Receiver<Outcome>, OperationError>;
}

/// GitHub as the App of the server sees it.
pub struct Source {
    pub api: Api,
    pub client: Client,
    pub apps: AppStore,
    pub clock: fn() -> SystemTime,
}

impl Source {
    /// The repositories of the App; none while the server has no App. An
    /// App that the owner of it has installed nowhere may see none.
    ///
    /// # Errors
    ///
    /// Fails when the file of the App cannot be used or GitHub does not
    /// answer every question.
    pub async fn read(&self) -> Result<Option<Selection>, String> {
        // Another process may have connected the App since the last look.
        let Some((app, key)) = self.apps.key().map_err(|error| error.to_string())? else {
            return Ok(None);
        };
        let assertion = jwt::app_assertion(&key, &app.client_id, (self.clock)());
        let assertion = Secret::new(assertion.map_err(|error| error.to_string())?);
        let (api, client) = (&self.api, &self.client);
        let installations = api.app_installations(client, &assertion).await;
        let installations = installations.map_err(|error| error.to_string())?;
        let owned = installations
            .into_iter()
            .find(|installation| installation.account.eq_ignore_ascii_case(&app.owner));
        let Some(owned) = owned else {
            return Ok(Some(Selection {
                token: None,
                repositories: Vec::new(),
            }));
        };
        let token = api.installation_token(client, &assertion, owned.id).await;
        let token = token.map_err(|error| error.to_string())?;
        let repositories = api.installation_repositories(client, &token).await;
        Ok(Some(Selection {
            repositories: repositories.map_err(|error| error.to_string())?,
            token: Some(token),
        }))
    }

    /// A registration token for `url`.
    ///
    /// # Errors
    ///
    /// Fails when the App is not installed or GitHub gives no token.
    pub async fn token(&self, selection: &Selection, url: &GitHubUrl) -> Result<Secret, String> {
        let Some(token) = &selection.token else {
            return Err("the GitHub App is not installed".to_owned());
        };
        let kind = TokenKind::Registration;
        let asked = self.api.app_runner_token(&self.client, url, token, kind);
        asked.await.map_err(|error| error.to_string())
    }
}

/// GitHub and the operations of a serving process.
pub struct Live {
    pub source: Source,
    pub manager: Rc<Manager>,
}

impl Work for Live {
    async fn read(&self) -> Result<Option<Selection>, String> {
        self.source.read().await
    }

    async fn token(&self, selection: &Selection, url: &GitHubUrl) -> Result<Secret, String> {
        self.source.token(selection, url).await
    }

    fn add(
        &self,
        addition: &Addition,
        token: Secret,
    ) -> Result<oneshot::Receiver<Outcome>, OperationError> {
        let Addition { url, name, replace } = addition;
        self.manager
            .add_quietly(url.as_str(), name, token, *replace)
    }

    fn close(&self, name: &str) -> Result<oneshot::Receiver<Outcome>, OperationError> {
        self.manager.close_quietly(name)
    }
}

/// The last look, for the status.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LastRead {
    pub at: String,
    /// How many repositories the App may see; none when the look failed.
    pub repositories: Option<usize>,
    pub failure: Option<String>,
}

/// Where the status finds the last look.
pub type Seen = Rc<RefCell<Option<LastRead>>>;

/// What keeps the registrations of the App in step with its repositories.
pub(crate) struct AppSync<W> {
    pub work: W,
    pub store: Registrations,
    pub marks: Marks,
    /// The name of the machine, with which each name starts.
    pub machine: String,
    /// The setting `github_app_sync`.
    pub is_on: watch::Receiver<bool>,
    pub seen: Seen,
    pub clock: fn() -> SystemTime,
    /// The failures that the log has, so that a failure that comes with
    /// every look is written once.
    pub told: BTreeSet<String>,
}

impl<W: Work> AppSync<W> {
    /// Looks now and then as `pace` tells while the setting is on, and at
    /// once when it is turned on. A look that fails is written and comes
    /// again.
    ///
    /// # Errors
    ///
    /// Fails when a line cannot be written to `terminal`.
    pub async fn follow<T: Terminal>(
        mut self,
        pace: Pace,
        terminal: &Rc<RefCell<T>>,
    ) -> io::Result<()> {
        tokio::time::sleep(pace.first).await;
        loop {
            turned(&mut self.is_on).await;
            self.is_on.borrow_and_update();
            let read = self.look(pace, terminal).await?;
            if let Some(read) = read {
                self.seen.replace(Some(read));
            }
            tokio::select! {
                () = tokio::time::sleep(pace.interval) => {}
                () = turned_on(&mut self.is_on) => {}
            }
        }
    }

    /// One look; none while the server has no App.
    async fn look<T: Terminal>(
        &mut self,
        pace: Pace,
        terminal: &Rc<RefCell<T>>,
    ) -> io::Result<Option<LastRead>> {
        let at = millisecond_utc((self.clock)());
        let done = match self.carry_out(pace, terminal).await? {
            Ok(None) => {
                self.seen.replace(None);
                return Ok(None);
            }
            Ok(Some(repositories)) => {
                // The next failure of a read is news again.
                self.told.retain(|told| !told.starts_with('\n'));
                (Some(repositories), None)
            }
            Err(failure) => {
                let failure = one_line(&failure);
                let line = format!("The repositories of the GitHub App were not read: {failure}");
                self.tell_once("", &failure, &line, terminal)?;
                (None, Some(failure))
            }
        };
        Ok(Some(LastRead {
            at,
            repositories: done.0,
            failure: done.1,
        }))
    }

    /// Reads everything and changes the registrations. Returns how many
    /// repositories the App may see, or why nothing was changed.
    async fn carry_out<T: Terminal>(
        &mut self,
        pace: Pace,
        terminal: &Rc<RefCell<T>>,
    ) -> io::Result<Result<Option<usize>, String>> {
        let (selection, plan) = match self.planned().await {
            Ok(Some(planned)) => planned,
            Ok(None) => return Ok(Ok(None)),
            Err(failure) => return Ok(Err(failure)),
        };
        let count = selection.repositories.len();
        self.change(&selection, plan, pace, terminal).await?;
        Ok(Ok(Some(count)))
    }

    /// Reads the repositories, the marks and the registrations, and drops
    /// the marks that lead to their registration no more. None while the
    /// server has no App.
    async fn planned(&self) -> Result<Option<(Selection, Plan)>, String> {
        let Some(selection) = self.work.read().await? else {
            return Ok(None);
        };
        let marks = self.marks.read()?;
        let local = self.local()?;
        let plan = plan(&self.machine, &selection.repositories, &local, &marks);
        if plan.kept.len() != marks.len() {
            self.marks.write(&plan.kept)?;
        }
        Ok(Some((selection, plan)))
    }

    /// Closes and opens the registrations of `plan`.
    async fn change<T: Terminal>(
        &mut self,
        selection: &Selection,
        plan: Plan,
        pace: Pace,
        terminal: &Rc<RefCell<T>>,
    ) -> io::Result<()> {
        let mut kept = plan.kept;
        for name in &plan.taken {
            let line = format!(
                "A repository of the GitHub App gets no registration: the name {name} is taken."
            );
            self.tell_once(name, "name_taken", &line, terminal)?;
        }
        for name in &plan.unread {
            let line = format!(
                "No registration is added for the GitHub App while the registration {name} \
                 cannot be read."
            );
            self.tell_once(name, "unread", &line, terminal)?;
        }
        let closes = self.confirmed(plan.closes).await;
        for mark in closes {
            self.close(&mark, &mut kept, pace, terminal).await?;
        }
        for addition in &plan.adds {
            if !*self.is_on.borrow() {
                break;
            }
            self.add(selection, addition, &mut kept, pace, terminal)
                .await?;
            tokio::time::sleep(pace.between).await;
        }
        Ok(())
    }

    /// The registrations of `closes` whose repository a second read does
    /// not hold either. A read that fails closes none.
    async fn confirmed(&self, closes: Vec<Mark>) -> Vec<Mark> {
        if closes.is_empty() {
            return closes;
        }
        let Ok(Some(again)) = self.work.read().await else {
            return Vec::new();
        };
        let is_back = |mark: &Mark| {
            let mut repositories = again.repositories.iter();
            repositories.any(|url| is_same(url.as_str(), &mark.url))
        };
        closes.into_iter().filter(|mark| !is_back(mark)).collect()
    }

    /// What the registrations of this machine tell about themselves.
    fn local(&self) -> Result<Vec<Local>, String> {
        let names = self.store.names().map_err(|error| error.to_string())?;
        Ok(names.into_iter().map(|name| self.local_of(name)).collect())
    }

    fn local_of(&self, name: String) -> Local {
        let settings = RegistrationDir::new(self.store.dir(&name)).load_settings();
        let known = settings.ok().and_then(|settings| {
            let id = settings.agent_id;
            settings.github_url.map(|url| (url, id))
        });
        Local { name, known }
    }

    /// Starts `start` and waits for its end. While another operation runs
    /// it is tried again; none when it could not start.
    async fn ended(
        &self,
        pace: Pace,
        start: impl Fn() -> Result<oneshot::Receiver<Outcome>, OperationError>,
    ) -> Option<Outcome> {
        for _ in 0..pace.tries {
            match start() {
                Ok(ended) => return ended.await.ok(),
                Err(OperationError::Busy) => tokio::time::sleep(pace.between).await,
                Err(_) => return None,
            }
        }
        None
    }

    async fn add<T: Terminal>(
        &mut self,
        selection: &Selection,
        addition: &Addition,
        kept: &mut Vec<Mark>,
        pace: Pace,
        terminal: &Rc<RefCell<T>>,
    ) -> io::Result<()> {
        let name = addition.name.as_str();
        // What came under this name since the read of the names must stay.
        if self.store.dir(name).exists() {
            return Ok(());
        }
        let token = match self.work.token(selection, &addition.url).await {
            Ok(token) => token,
            Err(failure) => return self.not_added(name, "no_token", &failure, terminal),
        };
        let start = || self.work.add(addition, token.clone());
        let Some(outcome) = self.ended(pace, start).await else {
            return Ok(());
        };
        if outcome.state == State::Failed {
            let code = outcome.code.unwrap_or("internal");
            let failure = outcome.failure.unwrap_or_default();
            return self.not_added(name, code, &failure, terminal);
        }
        let Some((url, agent_id)) = self.local_of(name.to_owned()).known else {
            return Ok(());
        };
        kept.retain(|mark| mark.name != name);
        kept.push(Mark {
            name: name.to_owned(),
            url,
            agent_id,
            closed: false,
        });
        if let Err(failure) = self.marks.write(kept) {
            return self.not_added(name, "no_mark", &failure, terminal);
        }
        self.told
            .retain(|told| !told.starts_with(&[name, "\n"].concat()));
        let line = format!(
            "The registration {name} was added, because the GitHub App may see its repository."
        );
        terminal.borrow_mut().log(LogLevel::Info, &line)
    }

    fn not_added<T: Terminal>(
        &mut self,
        name: &str,
        code: &str,
        failure: &str,
        terminal: &Rc<RefCell<T>>,
    ) -> io::Result<()> {
        let failure = one_line(failure);
        let line = format!("The registration {name} for the GitHub App was not added: {failure}");
        self.tell_once(name, code, &line, terminal)
    }

    async fn close<T: Terminal>(
        &mut self,
        mark: &Mark,
        kept: &mut Vec<Mark>,
        pace: Pace,
        terminal: &Rc<RefCell<T>>,
    ) -> io::Result<()> {
        let name = &mark.name;
        let outcome = self.ended(pace, || self.work.close(name)).await;
        let Some(outcome) = outcome else {
            return Ok(());
        };
        if outcome.state == State::Failed {
            let failure = one_line(&outcome.failure.unwrap_or_default());
            let line = format!("The registration {name} was not closed: {failure}");
            return self.tell_once(name, "not_closed", &line, terminal);
        }
        kept.retain(|kept| kept != mark);
        // Files that are not of the registration keep its directory.
        if self.store.dir(name).exists() {
            let line = format!(
                "The registration {name} was closed, but its directory holds other files and \
                 stays."
            );
            self.tell_once(name, "directory_stays", &line, terminal)?;
        } else {
            kept.push(Mark {
                closed: true,
                ..mark.clone()
            });
        }
        if let Err(failure) = self.marks.write(kept) {
            let line = format!("The mark of the registration {name} stays: {failure}");
            return self.tell_once(name, "mark_stays", &line, terminal);
        }
        let line = format!(
            "The registration {name} was closed, because the GitHub App may see its repository \
             no more. GitHub still lists it as offline."
        );
        terminal.borrow_mut().log(LogLevel::Info, &line)
    }

    /// Writes `line` unless the log has this failure of `name` already.
    fn tell_once<T: Terminal>(
        &mut self,
        name: &str,
        cause: &str,
        line: &str,
        terminal: &Rc<RefCell<T>>,
    ) -> io::Result<()> {
        if self.told.len() >= TOLD_LIMIT {
            self.told.clear();
        }
        if !self.told.insert([name, "\n", cause].concat()) {
            return Ok(());
        }
        terminal.borrow_mut().log(LogLevel::Warn, line)
    }
}

#[cfg(test)]
#[path = "app_sync_tests.rs"]
mod tests;
