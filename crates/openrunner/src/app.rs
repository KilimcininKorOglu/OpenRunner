//! The process: the command line, the environment and the command
//! (`Program.cs`, `Runner.ExecuteCommand`).

use std::ffi::OsString;
use std::io;
use std::path::Path;

use openrunner_protocol::github::Api;
use openrunner_protocol::http::{self, HttpError};

use crate::cli::{self, CommandLine, NotText};
use crate::command::{CommandSettings, Terminal};
use crate::config::{Config, ConfigError};
use crate::configure::{Configure, ConfigureError};
use crate::host::{self, HostError};
use crate::registrations::Registrations;
use crate::remove::{Remove, RemoveError};

/// `Constants.Runner.ReturnCode.TerminatedError`.
pub const TERMINATED_ERROR: u8 = 1;

/// The prefixes of the environment values `OpenRunner` reads.
const READ_PREFIXES: [&str; 2] = ["ACTIONS_RUNNER_INPUT_", "OPENRUNNER_"];

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error(transparent)]
    Arguments(#[from] NotText),
    #[error("the environment variable {0} is not UTF-8 text")]
    Environment(String),
    #[error(transparent)]
    Terminal(#[from] io::Error),
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Host(#[from] HostError),
    #[error(transparent)]
    Http(#[from] HttpError),
    #[error(transparent)]
    Configure(#[from] ConfigureError),
    #[error(transparent)]
    Remove(#[from] RemoveError),
}

/// Runs the command `words` names with `terminal`; returns the exit code.
///
/// # Errors
///
/// Fails on input that is not UTF-8 text, a bad `config_path` or
/// environment value, and when the command fails.
pub fn run<T: Terminal>(
    words: impl IntoIterator<Item = OsString>,
    vars: impl IntoIterator<Item = (OsString, OsString)>,
    config_path: &Path,
    mut terminal: T,
) -> Result<u8, AppError> {
    let line = cli::parse(words)?;
    let env = environment(vars)?;
    if line.has_flag("help") {
        terminal.write(cli::USAGE)?;
        return Ok(0);
    }
    if line.has_flag("version") {
        terminal.write(&format!("{}\n", env!("CARGO_PKG_VERSION")))?;
        return Ok(0);
    }
    dispatch(line, env, config_path, terminal)
}

/// Reports unknown input, then runs the command.
fn dispatch<T: Terminal>(
    line: CommandLine,
    env: Vec<(String, String)>,
    config_path: &Path,
    mut terminal: T,
) -> Result<u8, AppError> {
    let unknown = line.unknown();
    if !unknown.is_empty() {
        terminal.write_error(&cli::unknown_message(&line, &unknown))?;
    }
    // Runner.ExecuteCommand tests configure before remove.
    if line.has_command(cli::CONFIGURE) {
        return configure(line, env, config_path, terminal);
    }
    if line.has_command(cli::REMOVE) {
        return remove(line, env, config_path, terminal);
    }
    terminal.write(cli::USAGE)?;
    Ok(TERMINATED_ERROR)
}

/// The UTF-8 environment. A value `OpenRunner` reads that is not text is
/// refused; any other such value is not looked at.
fn environment(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
) -> Result<Vec<(String, String)>, AppError> {
    let mut env = Vec::new();
    for (name, value) in vars {
        let Ok(name) = name.into_string() else {
            continue;
        };
        match value.into_string() {
            Ok(value) => env.push((name, value)),
            Err(_) if is_read(&name) => return Err(AppError::Environment(name)),
            Err(_) => {}
        }
    }
    Ok(env)
}

fn is_read(name: &str) -> bool {
    READ_PREFIXES.iter().any(|prefix| {
        name.get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    })
}

fn load_config(config_path: &Path, env: &[(String, String)]) -> Result<Config, ConfigError> {
    Config::load(config_path, false, &|name: &str| {
        env.iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    })
}

fn runtime() -> io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
}

fn remove<T: Terminal>(
    line: CommandLine,
    env: Vec<(String, String)>,
    config_path: &Path,
    terminal: T,
) -> Result<u8, AppError> {
    let config = load_config(config_path, &env)?;
    let remove = Remove {
        command: CommandSettings::new(line.args, line.flags, env, terminal),
        api: Api::github(),
        client: http::client()?,
        store: Registrations::new(&config.data_dir),
        pause: |wait| wait,
    };
    runtime()?.block_on(remove.run())?;
    Ok(0)
}

fn configure<T: Terminal>(
    line: CommandLine,
    env: Vec<(String, String)>,
    config_path: &Path,
    terminal: T,
) -> Result<u8, AppError> {
    let config = load_config(config_path, &env)?;
    let host = host::detect(&config)?;
    let client = http::client()?;
    let command = CommandSettings::new(line.args, line.flags, env, terminal);
    let configure = Configure {
        registration: command.get_registration(),
        command,
        api: Api::github(),
        client,
        store: Registrations::new(&config.data_dir),
        host,
        pause: |wait| wait,
    };
    runtime()?.block_on(configure.run())?;
    Ok(0)
}

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
