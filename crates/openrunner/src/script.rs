//! A `run:` step in the job container.
//!
//! The step writes the event payload file, sets up its file command files,
//! evaluates its inputs, writes its details, writes its script to a new file
//! in `_temp` and runs that file through `docker exec` in the job container.
//! The step's variables go to the docker process by value and to
//! `docker exec` by name, so no value appears in an argument.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::Path;

use openrunner_protocol::guid::new_guid;
use openrunner_protocol::job_message::{ContextData, Endpoint, JobBody, Step};
use openrunner_template::{Functions, Templates};
use openrunner_worker::container::{Directories, JobContainer};
use openrunner_worker::containers::Log;
use openrunner_worker::event;
use openrunner_worker::process::{self, Cancel, Command, Ended, Stream, Waits};
use openrunner_worker::script::{self as text, Exec, Shell};

use crate::contexts::{self, JobContexts};

/// The directory of the file command files, under `_temp`.
const FILE_COMMANDS: &str = "_runner_file_commands";

/// The directory of the event payload file, under `_temp`, and the file.
const WORKFLOW: &str = "_github_workflow";
const EVENT_FILE: &str = "event.json";

/// The file command files of a step, in order: the prefix of the file name
/// and the `github` context name that holds the file's path.
const FILE_COMMAND_FILES: [(&str, &str); 7] = [
    ("add_path_", "path"),
    ("set_env_", "env"),
    ("step_summary_", "step_summary"),
    ("save_state_", "state"),
    ("set_output_", "output"),
    ("artifacts_", "artifacts"),
    ("artifacts_list_", "artifacts_list"),
];

/// The endpoint that names the id token service.
const SYSTEM_CONNECTION: &str = "SystemVssConnection";
const ID_TOKEN_URL: &str = "GenerateIdTokenUrl";
const ACCESS_TOKEN: &str = "AccessToken";
/// The job variable that turns `ACTIONS_ORCHESTRATION_ID` on.
const ORCHESTRATION_FLAG: &str = "actions_set_orchestration_id_env_for_actions";
const ORCHESTRATION_ID: &str = "system.orchestrationId";
/// The error of a shell option whose command is empty.
const EMPTY_COMMAND: &str = "Value cannot be null. (Parameter 'command')";

/// Where a script step runs.
pub struct Host<'a> {
    /// The docker path found in `PATH`.
    pub docker: &'a str,
    pub directories: &'a Directories,
    pub container: &'a JobContainer,
    /// The id of the running job container.
    pub id: &'a str,
    /// The environment of the docker process, before the step's variables.
    pub env: &'a [(String, String)],
    pub waits: Waits,
}

/// What every script step of a job shares.
pub struct Job<'a> {
    pub body: &'a JobBody,
    /// The `run` defaults of the job.
    pub defaults: Option<&'a [(String, String)]>,
    /// The program of the default shell: the path of `bash` in the job
    /// container, or `sh`; found by the first step that needs it.
    pub default_shell: Option<String>,
}

/// How a script step ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Succeeded,
    /// The script exited with this code, not 0.
    Failed(i32),
    /// The step could not run; the text says why.
    Error(String),
    /// The cancel stopped the step.
    Canceled,
}

impl Outcome {
    /// The error line the step's log gets, if any.
    #[must_use]
    pub fn error(&self) -> Option<String> {
        match self {
            Outcome::Failed(code) => Some(format!("Process completed with exit code {code}.")),
            Outcome::Error(text) => Some(text.clone()),
            Outcome::Succeeded | Outcome::Canceled => None,
        }
    }
}

/// A script step that ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ran {
    pub outcome: Outcome,
    /// The command of the step's shell, once the step read its shell.
    pub shell: Option<String>,
    /// True once step inputs succeeded and execution entered the script handler.
    pub entered_handler: bool,
}

/// What a script step works with.
struct Run<'r, 'h, 'j, 'c> {
    host: &'r Host<'h>,
    job: &'r mut Job<'j>,
    contexts: &'r mut JobContexts,
    cancel: &'r mut Cancel<'c>,
    log: &'r mut dyn Log,
}

/// Runs the script step `step` of `job` on `host`, writing its lines to
/// `log`.
pub async fn run(
    host: &Host<'_>,
    job: &mut Job<'_>,
    step: &Step,
    contexts: &mut JobContexts,
    cancel: &mut Cancel<'_>,
    log: &mut dyn Log,
) -> Ran {
    let mut shell = None;
    let mut entered_handler = false;
    let mut run = Run {
        host,
        job,
        contexts,
        cancel,
        log,
    };
    let outcome = match run.step(step, &mut shell, &mut entered_handler).await {
        Ok(outcome) | Err(outcome) => outcome,
    };
    Ran {
        outcome,
        shell,
        entered_handler,
    }
}

impl Run<'_, '_, '_, '_> {
    async fn step(
        &mut self,
        step: &Step,
        shell_command: &mut Option<String>,
        entered_handler: &mut bool,
    ) -> Result<Outcome, Outcome> {
        write_event(self.host.directories, self.contexts)?;
        self.contexts.set_github("action_repository", None);
        self.contexts.set_github("action_ref", None);
        initialize_files(self.host.directories, self.contexts)
            .map_err(|failure| error(&failure))?;
        self.log.debug("Loading inputs");
        let inputs = self.inputs(step)?;
        *entered_handler = true;
        self.log.debug("Loading env");
        let env = env_context(self.contexts);
        let script = input(&inputs, "script").unwrap_or_default();
        let shell = self.shell(&inputs).await?;
        self.log_details(script, &shell, &env);
        let workdir = self.working_directory(&inputs)?;
        self.log_shell_default(&inputs);
        if shell.command.is_empty() {
            return Err(error(&EMPTY_COMMAND));
        }
        *shell_command = Some(shell.command.clone());
        let arguments = self.script_file(&shell, script)?;
        let env = self.variables(env)?;
        self.log.debug(&format!("{} {arguments}", shell.program));
        self.execute(&shell, &arguments, &workdir, &env).await
    }

    fn log_shell_default(&mut self, inputs: &[(String, String)]) {
        let from_defaults = input(inputs, "shell").is_none_or(str::is_empty)
            && self
                .job
                .defaults
                .and_then(|defaults| input(defaults, "shell"))
                .is_some();
        if from_defaults {
            self.log.debug("Overwrite 'shell' base on job defaults.");
        }
    }

    /// Writes the step's script, shell and env detail lines to the log.
    fn log_details(&mut self, script: &str, shell: &Shell, env: &[(String, String)]) {
        for line in text::script_lines(script) {
            self.log.output(&line);
        }
        self.log.output(&shell.line());
        for line in text::env_lines(env) {
            self.log.output(&line);
        }
        self.log.output("##[endgroup]");
    }

    /// The step inputs, evaluated against the contexts, translating `github`
    /// and `runner` paths when `DistributedTask.UseContainerPathForTemplate`
    /// is enabled.
    fn inputs(&self, step: &Step) -> Result<Vec<(String, String)>, Outcome> {
        let use_container =
            contexts::variable(self.job.body, contexts::USE_CONTAINER_PATH_FOR_TEMPLATE)
                .is_some_and(contexts::is_true);
        let translated = use_container.then(|| {
            self.contexts
                .resolved_for_container(&|path| self.host.container.resolve(path))
        });
        let contexts = translated.as_ref().unwrap_or(self.contexts);
        let values = contexts.contexts();
        let templates = Templates::new(&self.job.body.file_table, &values, Functions::Step);
        templates
            .step_inputs(step.inputs.as_ref())
            .map_err(|failure| error(&failure))
    }

    /// The step's shell: the `shell` input, else the job's default shell,
    /// else the default shell.
    async fn shell(&mut self, inputs: &[(String, String)]) -> Result<Shell, Outcome> {
        let given = input(inputs, "shell").filter(|shell| !shell.is_empty());
        let defaults = self
            .job
            .defaults
            .and_then(|defaults| input(defaults, "shell"));
        match given.or(defaults).filter(|shell| !shell.is_empty()) {
            Some(option) => Ok(Shell::from_option(option)),
            None => Ok(Shell::default_with(&self.default_shell().await?)),
        }
    }

    /// The program of the default shell, looked up in the job container
    /// once per job.
    async fn default_shell(&mut self) -> Result<String, Outcome> {
        if let Some(program) = &self.job.default_shell {
            return Ok(program.clone());
        }
        let host = self.host;
        let arguments = format!("exec {} {}", host.id, text::BASH_LOOKUP);
        let command = Command {
            program: host.docker,
            arguments: &arguments,
            directory: &host.directories.work,
            env: host.env,
        };
        let mut stdout = Vec::new();
        let mut keep = |stream, line| {
            if stream == Stream::Stdout {
                stdout.push(line);
            }
        };
        let ended = process::run(&command, host.waits, Some(&mut *self.cancel), &mut keep).await;
        let code = match ended.map_err(|failure| error(&failure))? {
            Ended::Exited(code) => code,
            Ended::Canceled => return Err(Outcome::Canceled),
        };
        let program = text::found_bash(code, &stdout).unwrap_or(text::DEFAULT_COMMAND);
        self.job.default_shell = Some(program.to_owned());
        Ok(program.to_owned())
    }

    /// Writes the script to a new file in `_temp` and gives the arguments
    /// that run it in the container.
    fn script_file(&self, shell: &Shell, script: &str) -> Result<String, Outcome> {
        let name = format!(
            "{}{}",
            new_guid().map_err(|failure| error(&failure))?,
            shell.extension()
        );
        let path = self.host.directories.temp().join(name);
        let resolved = self.host.container.resolve(&path.to_string_lossy());
        let arguments = shell
            .arguments(&text::quoted_path(&resolved))
            .map_err(|failure| error(&failure))?;
        write_new(&path, &shell.fix_up(script)).map_err(|failure| error(&failure))?;
        Ok(arguments)
    }

    /// The working directory in the container: the `workingDirectory`
    /// input, else the job's default one, under the workspace.
    fn working_directory(&mut self, inputs: &[(String, String)]) -> Result<String, Outcome> {
        let given = input(inputs, "workingDirectory").or_else(|| {
            let default = self
                .job
                .defaults
                .and_then(|defaults| input(defaults, "working-directory"));
            if default.is_some() {
                self.log
                    .debug("Overwrite 'working-directory' base on job defaults.");
            }
            default
        });
        let workspace = github_text(self.contexts, "workspace")?;
        let directory = combine(&workspace, given.unwrap_or_default());
        Ok(self.host.container.resolve(&directory))
    }

    /// The step's variables: `env` with the `GITHUB_` and `RUNNER_`
    /// variables, the id token request and the orchestration id.
    fn variables(&self, mut env: Vec<(String, String)>) -> Result<Vec<(String, String)>, Outcome> {
        for (name, value) in self.contexts.step_variables() {
            set(&mut env, name, value);
        }
        id_token(self.job.body, &mut env)?;
        orchestration_id(self.job.body, &mut env);
        Ok(env)
    }

    async fn execute(
        &mut self,
        shell: &Shell,
        arguments: &str,
        workdir: &str,
        env: &[(String, String)],
    ) -> Result<Outcome, Outcome> {
        let host = self.host;
        let names: Vec<&str> = env.iter().map(|(name, _)| name.as_str()).collect();
        let exec = Exec {
            workdir,
            names: &names,
            prepend_path: None,
            container: host.id,
            program: &shell.program,
            arguments,
        }
        .text();
        let mut process_env = host.env.to_vec();
        for (name, value) in env {
            set(
                &mut process_env,
                name.clone(),
                host.container.translate(value),
            );
        }
        let command = Command {
            program: host.docker,
            arguments: &exec,
            directory: &host.directories.work,
            env: &process_env,
        };
        let log = &mut *self.log;
        let mut write = |_, line: String| log.output(&text::output_line(&line));
        let ended = process::run(&command, host.waits, Some(&mut *self.cancel), &mut write).await;
        Ok(match ended.map_err(|failure| error(&failure))? {
            Ended::Exited(0) => Outcome::Succeeded,
            Ended::Exited(code) => Outcome::Failed(code),
            Ended::Canceled => Outcome::Canceled,
        })
    }
}

fn error(failure: &dyn fmt::Display) -> Outcome {
    Outcome::Error(failure.to_string())
}

/// Makes the event payload directory under `_temp`. When the `github`
/// context has an `event` value, writes its text to the event payload file
/// and points `github.event_path` at that file.
fn write_event(directories: &Directories, contexts: &mut JobContexts) -> Result<(), Outcome> {
    let directory = directories.temp().join(WORKFLOW);
    fs::create_dir_all(&directory).map_err(|failure| error(&failure))?;
    let Some((_, value)) = github_pairs(contexts)
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("event"))
    else {
        return Ok(());
    };
    let text =
        event::payload(value.as_ref(), event::TWO_63_INTEGER).map_err(|failure| error(&failure))?;
    let path = directory.join(EVENT_FILE);
    write_replacing(&path, &text).map_err(|failure| error(&failure))?;
    let path = ContextData::String(path.to_string_lossy().into_owned());
    contexts.set_github("event_path", Some(path));
    Ok(())
}

/// Writes `contents` to a new file beside `path`, flushes it to disk and
/// moves it over `path`. A failed write can leave the new file beside
/// `path`.
fn write_replacing(path: &Path, contents: &str) -> Result<(), std::io::Error> {
    let name = format!(".{}.tmp", new_guid().map_err(std::io::Error::other)?);
    let temporary = path.with_file_name(name);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    file.write_all(contents.as_bytes())?;
    file.sync_all()?;
    fs::rename(&temporary, path)
}

/// Makes the empty file command files of a step under one new name and
/// points the `github` context at them.
fn initialize_files(
    directories: &Directories,
    contexts: &mut JobContexts,
) -> Result<(), std::io::Error> {
    let directory = directories.temp().join(FILE_COMMANDS);
    fs::create_dir_all(&directory)?;
    let suffix = new_guid().map_err(std::io::Error::other)?;
    for (prefix, name) in FILE_COMMAND_FILES {
        let path = directory.join(format!("{prefix}{suffix}"));
        File::create(&path)?;
        let value = ContextData::String(path.to_string_lossy().into_owned());
        contexts.set_github(name, Some(value));
    }
    Ok(())
}

/// Writes `contents` to the new file `path`.
fn write_new(path: &Path, contents: &str) -> Result<(), std::io::Error> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(contents.as_bytes())
}

/// The value of `name` among `pairs`, compared without ASCII case.
fn input<'p>(pairs: &'p [(String, String)], name: &str) -> Option<&'p str> {
    pairs
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// Sets `name` to `value`: a held name keeps its place.
fn set(pairs: &mut Vec<(String, String)>, name: String, value: String) {
    match pairs.iter_mut().find(|(key, _)| *key == name) {
        Some((_, held)) => *held = value,
        None => pairs.push((name, value)),
    }
}

/// The text pairs of the `env` context, which holds text values only.
fn env_context(contexts: &JobContexts) -> Vec<(String, String)> {
    let mut env = Vec::new();
    if let Some(ContextData::CaseSensitiveDictionary(pairs) | ContextData::Dictionary(pairs)) =
        contexts.get("env")
    {
        for (name, value) in pairs {
            if let Some(ContextData::String(value)) = value {
                set(&mut env, name.clone(), value.clone());
            }
        }
    }
    env
}

/// The pairs of the `github` context.
fn github_pairs(contexts: &JobContexts) -> &[(String, Option<ContextData>)] {
    match contexts.get("github") {
        Some(ContextData::Dictionary(pairs) | ContextData::CaseSensitiveDictionary(pairs)) => {
            pairs.as_slice()
        }
        _ => &[],
    }
}

/// The text value `name` of the `github` context.
fn github_text(contexts: &JobContexts, name: &str) -> Result<String, Outcome> {
    github_pairs(contexts)
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .and_then(|(_, value)| match value {
            Some(ContextData::String(text)) => Some(text.clone()),
            _ => None,
        })
        .ok_or_else(|| {
            error(&format!(
                "The given key '{name}' was not present in the dictionary."
            ))
        })
}

/// `second` under `first`: `first` when `second` is empty, `second` when it
/// is absolute or `first` is empty, else the two joined by one `/`.
fn combine(first: &str, second: &str) -> String {
    if second.is_empty() {
        return first.to_owned();
    }
    if first.is_empty() || second.starts_with('/') {
        return second.to_owned();
    }
    if first.ends_with('/') {
        format!("{first}{second}")
    } else {
        format!("{first}/{second}")
    }
}

/// The id token request variables, when the system connection names the
/// id token service.
fn id_token(body: &JobBody, env: &mut Vec<(String, String)>) -> Result<(), Outcome> {
    let connection = system_connection(body)?;
    let url = connection
        .data
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(ID_TOKEN_URL))
        .map(|(_, url)| url)
        .filter(|url| !url.is_empty());
    let Some(url) = url else {
        return Ok(());
    };
    let token = connection
        .parameters
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(ACCESS_TOKEN))
        .map(|(_, token)| token.expose())
        .ok_or_else(|| {
            error(&format!(
                "The given key '{ACCESS_TOKEN}' was not present in the dictionary."
            ))
        })?;
    set(env, "ACTIONS_ID_TOKEN_REQUEST_URL".to_owned(), url.clone());
    set(
        env,
        "ACTIONS_ID_TOKEN_REQUEST_TOKEN".to_owned(),
        token.to_owned(),
    );
    Ok(())
}

/// The one endpoint named the system connection.
fn system_connection(body: &JobBody) -> Result<&Endpoint, Outcome> {
    let mut named = body.endpoints.iter().filter(|endpoint| {
        endpoint
            .name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(SYSTEM_CONNECTION))
    });
    match (named.next(), named.next()) {
        (Some(endpoint), None) => Ok(endpoint),
        (None, _) => Err(error(&"Sequence contains no matching element")),
        (Some(_), Some(_)) => Err(error(&"Sequence contains more than one matching element")),
    }
}

/// `ACTIONS_ORCHESTRATION_ID`, when the job turns it on and has one.
fn orchestration_id(body: &JobBody, env: &mut Vec<(String, String)>) {
    if !contexts::variable(body, ORCHESTRATION_FLAG).is_some_and(contexts::is_true) {
        return;
    }
    if let Some(id) = contexts::variable(body, ORCHESTRATION_ID).filter(|id| !id.is_empty()) {
        set(env, "ACTIONS_ORCHESTRATION_ID".to_owned(), id.to_owned());
    }
}

#[cfg(test)]
#[path = "script_tests.rs"]
mod tests;
