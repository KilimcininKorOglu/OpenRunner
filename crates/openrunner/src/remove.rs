//! `openrunner remove`: `config.sh remove` (`ConfigurationManager.cs:496-618`,
//! `Runner.cs:167-186`) for one registration directory.
//!
//! The runner is deleted on GitHub with a remove token, then its files are
//! deleted. With `--local` only the files are deleted. The official runner
//! has one registration; `OpenRunner` takes the one `--registration` names,
//! or the only one there is.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use openrunner_protocol::github::{
    Api, GitHubUrl, RequestError, RunnerEvent, Secret, TokenKind, UrlError,
};
use openrunner_protocol::pipelines::Pipelines;
use openrunner_protocol::vss;
use reqwest::Client;

use crate::command::{CommandSettings, PromptError, Terminal};
use crate::registration::{
    CREDENTIALS_FILE, CREDENTIALS_MIGRATED_FILE, RSA_PARAMS_FILE, RUNNER_FILE,
    RUNNER_MIGRATED_FILE, RegistrationDir, RegistrationError, RunnerSettings,
};
use crate::registrations::{Registrations, StoreError, check_name};

/// The `currentAction` of every failure `UnconfigureAsync` reports.
const SERVER_ACTION: &str = "Removing runner from the server";

#[derive(Debug, thiserror::Error)]
pub enum RemoveError {
    #[error(transparent)]
    Prompt(#[from] PromptError),
    #[error(transparent)]
    Url(#[from] UrlError),
    #[error(transparent)]
    Request(#[from] RequestError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Registration(#[from] RegistrationError),
    #[error("there is no registration in {0}")]
    NoRegistration(PathBuf),
    #[error("there are several registrations ({0}); pass --registration with the one to remove")]
    Several(String),
    /// A JIT config writes no `gitHubUrl`; the official runner then asks
    /// for development credentials, which `OpenRunner` does not support.
    #[error(
        "{0} has no gitHubUrl, so the runner cannot be removed from the server; pass --local to remove only its files"
    )]
    NoGitHubUrl(PathBuf),
    #[error("{path}: {source}")]
    Io { path: PathBuf, source: io::Error },
}

fn io_error(path: &Path, source: io::Error) -> RemoveError {
    RemoveError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// One removal.
pub struct Remove<T> {
    pub command: CommandSettings<T>,
    pub api: Api,
    pub client: Client,
    pub store: Registrations,
    /// The retries of the pipelines connection.
    pub policy: vss::Policy,
    /// Turns each pipelines retry wait into the time slept; tests sleep zero.
    pub pause: fn(Duration) -> Duration,
}

impl<T: Terminal> Remove<T> {
    /// Runs the removal.
    ///
    /// # Errors
    ///
    /// Fails like `config.sh remove` does, after printing
    /// `Failed: Removing runner from the server`.
    pub async fn run(mut self) -> Result<(), RemoveError> {
        let dir = self.directory()?;
        if self.command.remove_local() {
            return self.delete_local(&dir);
        }
        self.command.write_section("Runner removal")?;
        if let Err(error) = self.unconfigure(&dir).await {
            self.command
                .write_error(&format!("Failed: {SERVER_ACTION}"))?;
            return Err(error);
        }
        Ok(self.command.write_line("")?)
    }

    /// The directory `--registration` names, else the only registration.
    fn directory(&self) -> Result<PathBuf, RemoveError> {
        if let Some(name) = self.command.get_registration() {
            check_name(&name)?;
            return Ok(self.store.dir(&name));
        }
        match self.store.names()?.as_slice() {
            [] => Err(RemoveError::NoRegistration(self.store.root().to_path_buf())),
            [name] => Ok(self.store.dir(name)),
            names => Err(RemoveError::Several(names.join(", "))),
        }
    }

    /// `UnconfigureAsync` without the service step.
    async fn unconfigure(&mut self, dir: &Path) -> Result<(), RemoveError> {
        let (configured, has_credentials) = presence(dir)?;
        if configured && has_credentials {
            let settings = RegistrationDir::new(dir).load_settings()?;
            self.remove_from_server(dir, &settings).await?;
            self.command.write_line("")?;
            self.command.write_success("Runner removed successfully")?;
        } else {
            self.command.write_line(
                "Cannot connect to server, because config files are missing. Skipping removing runner from the server.",
            )?;
        }
        self.delete_local(dir)
    }

    async fn remove_from_server(
        &mut self,
        dir: &Path,
        settings: &RunnerSettings,
    ) -> Result<(), RemoveError> {
        let Some(text) = settings.github_url.as_deref().filter(|url| !url.is_empty()) else {
            return Err(RemoveError::NoGitHubUrl(dir.to_path_buf()));
        };
        let url = GitHubUrl::parse(text)?;
        let token = self.remove_token(&url).await?;
        if settings.flow.use_runner_admin_flow {
            return Ok(self
                .api
                .delete_runner(&self.client, &url, &token, settings.agent_id)
                .await?);
        }
        self.remove_on_pipelines(&url, &token, settings).await
    }

    /// The pipelines path (`ConfigurationManager.cs:579-598`).
    async fn remove_on_pipelines(
        &mut self,
        url: &GitHubUrl,
        token: &Secret,
        settings: &RunnerSettings,
    ) -> Result<(), RemoveError> {
        let tenant = self
            .api
            .tenant(&self.client, url, token, RunnerEvent::Remove)
            .await?;
        let pipelines = Pipelines::with_pause(&tenant, self.policy, self.pause);
        pipelines.connect(&self.client).await?;
        // The search only decides whether to delete; the delete takes the
        // id of the settings (`ConfigurationManager.cs:588-598`).
        if pipelines
            .find_agent(&self.client, &settings.agent_name)
            .await?
            .is_none()
        {
            return Ok(self
                .command
                .write_line(&format!("Does not exist. Skipping {SERVER_ACTION}"))?);
        }
        Ok(pipelines
            .delete_agent(&self.client, settings.agent_id)
            .await?)
    }

    /// `GetRunnerTokenAsync(..., "remove")`: from `--pat`, else asked.
    async fn remove_token(&mut self, url: &GitHubUrl) -> Result<Secret, RemoveError> {
        let Some(pat) = self.command.get_pat() else {
            return Ok(Secret::new(self.command.get_runner_deletion_token()?));
        };
        let pat = Secret::new(pat);
        Ok(self
            .api
            .runner_token(&self.client, url, &pat, TokenKind::Remove)
            .await?)
    }

    fn delete_local(&mut self, dir: &Path) -> Result<(), RemoveError> {
        let command = &mut self.command;
        delete_local_config(dir, &mut |step| {
            match step {
                Step::Removed(_) => command.write_success(&step.to_string())?,
                Step::Missing(_) => command.write_line(&step.to_string())?,
            }
            Ok(())
        })
    }
}

/// What [`delete_local_config`] did with one file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Removed(&'static str),
    Missing(&'static str),
}

impl std::fmt::Display for Step {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Removed(file) => write!(f, "Removed {file}"),
            Self::Missing(file) => write!(f, "Does not exist. Skipping Removing {file}"),
        }
    }
}

/// `DeleteLocalRunnerConfig`, then the directory itself; `report` gets each
/// step as it is done. A file left in the directory, the key file of a
/// registration without `.credentials` included, keeps the directory.
///
/// # Errors
///
/// Fails when a file cannot be deleted or `report` fails.
pub fn delete_local_config(
    dir: &Path,
    report: &mut dyn FnMut(Step) -> Result<(), RemoveError>,
) -> Result<(), RemoveError> {
    let (configured, has_credentials) = presence(dir)?;
    // The migrated file goes with the original (`ConfigurationStore.cs:378-393`)
    // and the key with the credentials (`IRSAKeyManager.DeleteKey`).
    delete(
        has_credentials,
        dir,
        &[CREDENTIALS_FILE, CREDENTIALS_MIGRATED_FILE, RSA_PARAMS_FILE],
        report,
    )?;
    delete(
        configured,
        dir,
        &[RUNNER_FILE, RUNNER_MIGRATED_FILE],
        report,
    )?;
    remove_dir(dir)
}

/// `IsConfigured` and `HasCredentials`: the original or the migrated file
/// is there (`ConfigurationStore.cs:229-241`).
fn presence(dir: &Path) -> Result<(bool, bool), RemoveError> {
    let configured = exists(&dir.join(RUNNER_FILE))? || exists(&dir.join(RUNNER_MIGRATED_FILE))?;
    let has_credentials =
        exists(&dir.join(CREDENTIALS_FILE))? || exists(&dir.join(CREDENTIALS_MIGRATED_FILE))?;
    Ok((configured, has_credentials))
}

/// Deletes `files` and reports the first, or reports it missing.
fn delete(
    present: bool,
    dir: &Path,
    files: &[&'static str],
    report: &mut dyn FnMut(Step) -> Result<(), RemoveError>,
) -> Result<(), RemoveError> {
    let Some(&first) = files.first() else {
        return Ok(());
    };
    if !present {
        return report(Step::Missing(first));
    }
    for file in files {
        remove_file(&dir.join(file))?;
    }
    report(Step::Removed(first))
}

/// Removes the empty directory `dir`; a missing one is not an error.
fn remove_dir(dir: &Path) -> Result<(), RemoveError> {
    match fs::remove_dir(dir) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(io_error(dir, e)),
        _ => Ok(()),
    }
}

/// `File.Exists`: a file is there; a directory is not a file.
fn exists(path: &Path) -> Result<bool, RemoveError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(!metadata.is_dir()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io_error(path, e)),
    }
}

/// `IOUtil.DeleteFile`: a missing file is not an error.
fn remove_file(path: &Path) -> Result<(), RemoveError> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(io_error(path, e)),
        _ => Ok(()),
    }
}

#[cfg(test)]
#[path = "remove_tests.rs"]
mod tests;
