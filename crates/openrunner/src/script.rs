//! A `run:` step in the job container.
//!
//! The step writes the event payload file, sets up its file command files,
//! evaluates its inputs, writes its details, writes its script to a new file
//! in `_temp` and runs that file through `docker exec` in the job container.
//! The step's variables go to the docker process by value and to
//! `docker exec` by name, so no value appears in an argument.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use openrunner_expr::ordinal_upper;
use openrunner_protocol::guid::new_guid;
use openrunner_protocol::job_message::{ContextData, Endpoint, JobBody, Step};
use openrunner_protocol::run_service::{AnnotationLevel, Telemetry};
use openrunner_template::{Functions, Templates};
use openrunner_worker::container::{Directories, JobContainer};
use openrunner_worker::env_names::EnvNames;
use openrunner_worker::event;
use openrunner_worker::file_commands::{
    self, SET_ENV_BLOCKLIST, SummaryOutcome, append_prepend_path, blocked_env_message,
    for_each_env_entry, is_blocked_env, parse_path_file, scrub_summary_file, summary_size_error,
};
use openrunner_worker::mask;
use openrunner_worker::matcher::{IssueMatchersConfig, MatchContext, MatcherSet};
use openrunner_worker::node::{self, NodeArch, NodeLocks};
use openrunner_worker::output::file_text;
use openrunner_worker::process::{self, Cancel, Command, Ended, Stream, Waits};
use openrunner_worker::script::{self as text, Exec, Shell};
use openrunner_worker::timeline::Issue;
use openrunner_worker::which;
use openrunner_worker::workflow_commands::{
    CommandConfig, CommandEffect, CommandOutcome, CommandState, IssueLevel, ParsedIssue,
};

use crate::action_exec::apply_node_extra_lib_env;
use crate::contexts::{self, JobContexts};
use crate::expression_log::ExpressionLog;
use crate::steps::CANCELED;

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
const ALLOW_UNSECURE_COMMANDS: &str = "ACTIONS_ALLOW_UNSECURE_COMMANDS";
const ALLOW_UNSECURE_STOP_TOKENS: &str = "ACTIONS_ALLOW_UNSECURE_STOPCOMMAND_TOKENS";
const ENHANCED_ANNOTATIONS: &str = "DistributedTask.EnhancedAnnotations";
const DEPRECATE_STEP_OUTPUT: &str = "DistributedTask.DeprecateStepOutputCommands";

/// Which stage a host job hook runs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookStage {
    Pre,
    Post,
}

/// Host execution context for job hook scripts.
pub struct HookHost<'a> {
    pub directories: &'a Directories,
    pub cwd: &'a str,
    pub env: &'a [(String, String)],
    pub waits: Waits,
    pub node_locks: &'a NodeLocks,
    pub http_client: &'a reqwest::Client,
    pub pause: fn(Duration) -> Duration,
}

/// Parameters describing one hook execution.
pub struct HookSpec<'a> {
    pub stage: HookStage,
    pub path: &'a str,
    pub step_id: &'a str,
}

/// Runs a host job hook script described by `spec`, returning its step result.
pub async fn run_hook(
    host: &HookHost<'_>,
    job: &mut Job<'_>,
    spec: HookSpec<'_>,
    contexts: &mut JobContexts,
    cancel: &mut Cancel<'_>,
    log: &mut dyn Sink,
) -> Ran {
    let label = match spec.stage {
        HookStage::Pre => "job started hook",
        HookStage::Post => "job completed hook",
    };
    log.output(&format!(
        "A {label} has been configured by the self-hosted runner administrator"
    ));
    let mut command_failed = false;
    let outcome = match run_hook_inner(
        host,
        job,
        spec.path,
        spec.step_id,
        contexts,
        cancel,
        log,
        &mut command_failed,
    )
    .await
    {
        Ok(outcome) | Err(outcome) => outcome,
    };
    Ran {
        outcome,
        shell: None,
        entered_handler: true,
        command_failed,
    }
}

#[expect(clippy::too_many_arguments, reason = "internal hook runner")]
async fn run_hook_inner(
    host: &HookHost<'_>,
    job: &mut Job<'_>,
    script_path: &str,
    step_id: &str,
    contexts: &mut JobContexts,
    cancel: &mut Cancel<'_>,
    log: &mut dyn Sink,
    command_failed: &mut bool,
) -> Result<Outcome, Outcome> {
    if !Path::new(script_path).is_file() {
        return Err(error(&"File doesn't exist"));
    }
    write_event(host.directories, contexts)?;
    job.command_state.set_echo(contexts.step_debug());
    let shell = resolve_hook_shell(host, &job.prepend_path, script_path).await?;
    log.output(&format!("##[group]Run '{script_path}'"));
    log.output(&format!(
        "shell: {} {}",
        shell.program, shell.details_format
    ));
    log.output("##[endgroup]");
    initialize_files(host.directories, contexts).map_err(|failure| error(&failure))?;
    let arguments = text::Shell {
        command: String::new(),
        program: shell.program.clone(),
        format: shell.exec_format.to_owned(),
    }
    .arguments(&text::quoted_path(script_path))
    .map_err(|failure| error(&failure))?;
    let workdir = github_text(contexts, "workspace")?;
    let mut process_env = build_hook_env(host, job, contexts, log)?;
    if shell.is_node {
        apply_node_extra_lib_env(None, Path::new(&shell.program), &mut process_env);
    }
    log.debug(&format!("{} {arguments}", shell.program));
    let outcome = run_hook_process(
        host,
        job,
        &shell.program,
        (&arguments, &workdir, &process_env),
        (step_id, contexts, cancel, log, command_failed),
    )
    .await;
    FileRunner { job, contexts, log }.process_files(step_id, step_id, "", command_failed);
    outcome
}

struct HookShell {
    program: String,
    details_format: &'static str,
    exec_format: &'static str,
    is_node: bool,
}

/// The most UTF-16 units that the value of a variable can have on Windows.
const LONGEST_VALUE: usize = 32_766;

fn lookup_env(env: &[(String, String)], name: &str) -> Option<String> {
    EnvNames::HOST.get(env, name)
}

/// `paths` in front of `current`, or `None` without `paths`.
fn prepended(paths: &[String], current: Option<&str>) -> Option<String> {
    file_commands::format_prepend_path(EnvNames::HOST, paths, current)
}

/// Puts the directories that the job added in front of the search path of
/// `env`. A job variable with the name of the search path replaces the one
/// of `env` then. A search path that starts with these directories stays as
/// it is.
fn prepend_to_path(env: &mut Vec<(String, String)>, job: &Job<'_>, log: &mut dyn Sink) {
    let Some(added) = prepended(&job.prepend_path, None) else {
        return;
    };
    let name = EnvNames::HOST.path();
    let separator = EnvNames::HOST.path_separator();
    let current = contexts::variable(job.body, name)
        .map(str::to_owned)
        .or_else(|| lookup_env(env, name))
        .unwrap_or_default();
    let updated = if current.is_empty() {
        added
    } else if path_starts_with(&current, &format!("{added}{separator}")) {
        current
    } else {
        format!("{added}{separator}{current}")
    };
    warn_of_long_value(name, &updated, log);
    set(env, name.to_owned(), updated);
}

/// Writes a warning when `value` is too long for the variable `name`. Only
/// Windows has a limit.
pub(crate) fn warn_of_long_value(name: &str, value: &str, log: &mut dyn Sink) {
    if cfg!(windows)
        && let Some(text) = long_value(name, value)
    {
        log.warning(&text);
    }
}

/// The warning for a value of more than [`LONGEST_VALUE`] UTF-16 units.
fn long_value(name: &str, value: &str) -> Option<String> {
    let length = value.encode_utf16().count();
    (length > LONGEST_VALUE).then(|| {
        format!(
            "Environment variable '{name}' exceeds the maximum supported length. Environment variable length: {length} , Maximum supported length: {LONGEST_VALUE}"
        )
    })
}

/// Whether `path` starts with `lead`. Only Linux tells the case of file names
/// apart.
fn path_starts_with(path: &str, lead: &str) -> bool {
    if cfg!(target_os = "linux") {
        path.starts_with(lead)
    } else {
        openrunner_expr::starts_with_ignore_case(path, lead)
    }
}

fn find_host_cmd(
    host: &HookHost<'_>,
    path: Option<&str>,
    command: &str,
) -> Result<String, Outcome> {
    which::find_command(command, path, host.cwd, &|name| lookup_env(host.env, name))
        .map_err(|failure| error(&failure))
}

async fn resolve_hook_shell(
    host: &HookHost<'_>,
    prepend_path: &[String],
    script_path: &str,
) -> Result<HookShell, Outcome> {
    let host_path = lookup_env(host.env, EnvNames::HOST.path());
    let effective = prepended(prepend_path, host_path.as_deref()).or(host_path);
    let path_ref = effective.as_deref();
    match Path::new(script_path).extension().and_then(OsStr::to_str) {
        Some("sh") => resolve_sh_hook(host, path_ref),
        Some("ps1") => {
            let program = find_host_cmd(host, path_ref, "pwsh")
                .or_else(|_| find_host_cmd(host, path_ref, "powershell"))?;
            Ok(HookShell {
                program,
                details_format: text::arguments_format("pwsh"),
                exec_format: text::arguments_format("pwsh"),
                is_node: false,
            })
        }
        Some("js") => resolve_js_hook(host).await,
        _ => Err(error(&format!(
            "{script_path} is not a valid path to a script. Make sure it ends in '.sh', '.ps1' or '.js'."
        ))),
    }
}

/// The Node.js runtime of this machine, downloaded first when it is missing.
async fn resolve_js_hook(host: &HookHost<'_>) -> Result<HookShell, Outcome> {
    let spec = NodeArch::host()
        .and_then(|arch| node::host_bundle_spec(arch, node::host_libc()))
        .map_err(|failure| error(&failure))?;
    let program = node::ensure_node(
        &host.directories.externals,
        spec,
        host.http_client,
        host.node_locks,
        host.pause,
    )
    .await
    .map_err(|failure| error(&failure))?;
    Ok(HookShell {
        program: program.to_string_lossy().into_owned(),
        details_format: "{0}",
        exec_format: "{0}",
        is_node: true,
    })
}

fn resolve_sh_hook(host: &HookHost<'_>, path_ref: Option<&str>) -> Result<HookShell, Outcome> {
    if let Ok(program) = find_host_cmd(host, path_ref, "bash") {
        return Ok(HookShell {
            program,
            details_format: text::arguments_format("bash"),
            exec_format: text::arguments_format("sh"),
            is_node: false,
        });
    }
    let program = find_host_cmd(host, path_ref, "sh")?;
    Ok(HookShell {
        program,
        details_format: text::arguments_format("sh"),
        exec_format: text::arguments_format("sh"),
        is_node: false,
    })
}

fn build_hook_env(
    host: &HookHost<'_>,
    job: &Job<'_>,
    contexts: &JobContexts,
    log: &mut dyn Sink,
) -> Result<Vec<(String, String)>, Outcome> {
    let mut env = host.env.to_vec();
    prepend_to_path(&mut env, job, log);
    for (name, value) in contexts.step_variables() {
        set(&mut env, name, value);
    }
    id_token(job.body, &mut env)?;
    orchestration_id(job.body, &mut env);
    Ok(env)
}

async fn run_hook_process(
    host: &HookHost<'_>,
    job: &mut Job<'_>,
    program: &str,
    (arguments, workdir, env): (&str, &str, &[(String, String)]),
    (step_id, contexts, cancel, log, command_failed): (
        &str,
        &mut JobContexts,
        &mut Cancel<'_>,
        &mut dyn Sink,
        &mut bool,
    ),
) -> Result<Outcome, Outcome> {
    let command = Command {
        program,
        arguments,
        directory: Path::new(workdir),
        env,
    };
    let config = command_config(job.body, host.env, &[]);
    let mut runtime = OutputRuntime {
        container: None,
        job,
        contexts,
        log,
        state_id: step_id,
        step_name: "",
        config,
        command_failed,
    };
    let mut write = |_, line: String| handle_output_line(&mut runtime, &line);
    let ended = process::run(&command, host.waits, Some(cancel), &mut write).await;
    Ok(match ended.map_err(|failure| error(&failure))? {
        Ended::Exited(0) => Outcome::Succeeded,
        Ended::Exited(code) => Outcome::Failed(code),
        Ended::Canceled => Outcome::Canceled,
    })
}

/// Where a script step runs.
pub struct Host<'a> {
    /// The docker path found in `PATH` (empty in host mode).
    pub docker: &'a str,
    pub directories: &'a Directories,
    pub container: Option<&'a JobContainer>,
    /// The id of the running job container (`None` in host mode).
    pub id: Option<&'a str>,
    /// Container default runtime `PATH` inspected at container startup.
    pub runtime_path: Option<&'a str>,
    /// Host current directory used when resolving relative `PATH` entries.
    pub cwd: &'a str,
    /// The environment of the process, before the step's variables.
    pub env: &'a [(String, String)],
    pub waits: Waits,
}

impl Host<'_> {
    fn resolve_path(&self, host_path: &str) -> String {
        self.container
            .map_or_else(|| host_path.to_owned(), |c| c.resolve(host_path))
    }
}

/// Output and command side-effect receiver for a running script step.
pub trait Sink {
    fn command(&mut self, text: &str);
    fn output(&mut self, line: &str);
    fn error(&mut self, text: &str);
    fn warning(&mut self, text: &str);
    fn debug(&mut self, text: &str);
    /// Whether [`Sink::debug`] keeps its lines.
    fn writes_debug(&self) -> bool;
    fn issue(&mut self, issue: Issue);
    fn mask(&self, text: &str) -> String;
    /// Adds `value` to the runtime secret masker.
    ///
    /// # Errors
    ///
    /// Fails when the masker rejects `value`.
    fn add_mask(&mut self, value: &str) -> Result<bool, mask::Error>;
    fn queue_summary(&mut self, step_id: &str, path: PathBuf);
}

/// What every script step of a job shares.
pub struct Job<'a> {
    pub body: &'a JobBody,
    /// The `run` defaults of the job.
    pub defaults: Option<&'a [(String, String)]>,
    /// The program of the default shell: the path of `bash` in the job
    /// container, or `sh`; found by the first step that needs it.
    pub default_shell: Option<String>,
    /// Job-scoped environment variables mutated by `GITHUB_ENV` or `::set-env::`.
    pub env: Vec<(String, String)>,
    /// Directories prepended to container `PATH` via `GITHUB_PATH` or `::add-path::`.
    pub prepend_path: Vec<String>,
    /// Per-step saved state keyed by step id (`GITHUB_STATE` / `::save-state::`).
    pub step_states: HashMap<String, Vec<(String, String)>>,
    /// Workflow command parser state preserved across steps of a job.
    pub command_state: CommandState,
    /// Active problem matchers preserved across steps of a job.
    pub matchers: MatcherSet,
    /// Telemetry entries emitted by workflow commands during the job.
    pub telemetry: Vec<Telemetry>,
}

/// How a script step ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Succeeded,
    /// The script exited with this code, not 0.
    Failed(i32),
    /// The step could not run; the text says why.
    Error(String),
    /// The step failed, and its log has the errors already.
    Reported,
    /// The cancel stopped the step.
    Canceled,
    /// The cancel stopped a part of the step, and its log says so already.
    CanceledReported,
}

impl Outcome {
    /// The error line the step's log gets, if any.
    #[must_use]
    pub fn error(&self) -> Option<String> {
        match self {
            Outcome::Failed(code) => Some(format!("Process completed with exit code {code}.")),
            Outcome::Error(text) => Some(text.clone()),
            Outcome::Canceled => Some(CANCELED.to_owned()),
            Outcome::Succeeded | Outcome::Reported | Outcome::CanceledReported => None,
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
    /// True when processing file or workflow commands failed.
    pub command_failed: bool,
}

impl Ran {
    /// How the step ended when a failed command fails it too.
    #[must_use]
    pub fn merged(self) -> Outcome {
        match self.outcome {
            Outcome::Succeeded if self.command_failed => Outcome::Reported,
            outcome => outcome,
        }
    }
}

/// What a script step works with.
struct Run<'r, 'h, 'j, 'c> {
    host: &'r Host<'h>,
    job: &'r mut Job<'j>,
    contexts: &'r mut JobContexts,
    cancel: &'r mut Cancel<'c>,
    log: &'r mut dyn Sink,
}

/// Runs the script step `step` of `job` on `host`, writing its lines to
/// `log`.
pub async fn run(
    host: &Host<'_>,
    job: &mut Job<'_>,
    step: &Step,
    contexts: &mut JobContexts,
    cancel: &mut Cancel<'_>,
    log: &mut dyn Sink,
) -> Ran {
    let mut shell = None;
    let mut entered_handler = false;
    let mut command_failed = false;
    let mut run = Run {
        host,
        job,
        contexts,
        cancel,
        log,
    };
    let outcome = match run
        .step(step, &mut shell, &mut entered_handler, &mut command_failed)
        .await
    {
        Ok(outcome) | Err(outcome) => outcome,
    };
    Ran {
        outcome,
        shell,
        entered_handler,
        command_failed,
    }
}

impl Run<'_, '_, '_, '_> {
    async fn step(
        &mut self,
        step: &Step,
        shell_command: &mut Option<String>,
        entered_handler: &mut bool,
        command_failed: &mut bool,
    ) -> Result<Outcome, Outcome> {
        write_event(self.host.directories, self.contexts)?;
        self.contexts.set_github("action_repository", None);
        self.contexts.set_github("action_ref", None);
        self.job.command_state.set_echo(self.contexts.step_debug());
        initialize_files(self.host.directories, self.contexts)
            .map_err(|failure| error(&failure))?;
        self.log.debug("Loading inputs");
        let inputs = self.inputs(step)?;
        *entered_handler = true;
        self.log.debug("Loading env");
        let env = env_context(self.contexts);
        let script = input(&inputs, "script").unwrap_or_default();
        for line in text::script_lines(script) {
            self.log.output(&line);
        }
        let shell = self.shell(&inputs).await?;
        self.log_details(&shell, &env);
        let workdir = self.working_directory(&inputs)?;
        self.log_shell_default(&inputs);
        if shell.command.is_empty() {
            return Err(error(&EMPTY_COMMAND));
        }
        *shell_command = Some(shell.command.clone());
        let arguments = self.script_file(&shell, script)?;
        let env = self.variables(&step.id, env)?;
        self.log.debug(&format!("{} {arguments}", shell.program));
        let step_name = step.context_name.as_deref().unwrap_or_default().to_owned();
        let outcome = run_container_command(
            self.host,
            self.job,
            self.contexts,
            self.cancel,
            self.log,
            ContainerExecSpec {
                program: &shell.program,
                arguments: &arguments,
                workdir: &workdir,
                env: &env,
                state_id: &step.id,
                step_name: &step_name,
            },
            command_failed,
        )
        .await;
        FileRunner {
            job: self.job,
            contexts: self.contexts,
            log: self.log,
        }
        .process_files(&step.id, &step.id, &step_name, command_failed);
        outcome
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

    /// Writes the step's shell and env detail lines to the log.
    fn log_details(&mut self, shell: &Shell, env: &[(String, String)]) {
        self.log.output(&shell.line());
        for line in text::env_lines(env) {
            self.log.output(&line);
        }
        self.log.output("##[endgroup]");
    }

    /// The step inputs, evaluated against the contexts, translating `github`
    /// and `runner` paths when `DistributedTask.UseContainerPathForTemplate`
    /// is enabled.
    fn inputs(&mut self, step: &Step) -> Result<Vec<(String, String)>, Outcome> {
        let use_container =
            contexts::variable(self.job.body, contexts::USE_CONTAINER_PATH_FOR_TEMPLATE)
                .is_some_and(contexts::is_true);
        let translated = self.host.container.and_then(|container| {
            use_container.then(|| {
                self.contexts
                    .resolved_for_container(&|path| container.resolve(path))
            })
        });
        let contexts = translated.as_ref().unwrap_or(&*self.contexts);
        let values = contexts.contexts();
        let log = ExpressionLog::new(&mut *self.log);
        Templates::new(&self.job.body.file_table, &values, Functions::Step)
            .with_trace(log.trace())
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
        let option = given.or(defaults).filter(|shell| !shell.is_empty());
        let Some(id) = self.host.id else {
            return host_shell(self.host, &self.job.prepend_path, option);
        };
        match option {
            Some(option) => Ok(Shell::from_option(option)),
            None => Ok(Shell::default_with(
                text::DEFAULT_COMMAND,
                &self.default_shell(id).await?,
            )),
        }
    }

    /// The program of the default shell of the job container `id`, looked up
    /// once per job.
    async fn default_shell(&mut self, id: &str) -> Result<String, Outcome> {
        if let Some(program) = &self.job.default_shell {
            return Ok(program.clone());
        }
        let program = self.container_default_shell(id).await?;
        self.job.default_shell = Some(program.clone());
        Ok(program)
    }

    async fn container_default_shell(&mut self, id: &str) -> Result<String, Outcome> {
        let host = self.host;
        let arguments = format!("exec {id} {}", text::BASH_LOOKUP);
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
        Ok(text::found_bash(code, &stdout)
            .unwrap_or(text::DEFAULT_COMMAND)
            .to_owned())
    }

    /// Writes the script to a new file in `_temp` and gives the arguments
    /// that run it.
    fn script_file(&self, shell: &Shell, script: &str) -> Result<String, Outcome> {
        let name = format!(
            "{}{}",
            new_guid().map_err(|failure| error(&failure))?,
            shell.extension()
        );
        let path = self.host.directories.temp().join(name);
        let resolved = self.host.resolve_path(&path.to_string_lossy());
        let arguments = shell
            .arguments(&text::quoted_path(&resolved))
            .map_err(|failure| error(&failure))?;
        write_new(&path, &shell.fix_up(script, text::LINE_END))
            .map_err(|failure| error(&failure))?;
        Ok(arguments)
    }

    /// The working directory: the `workingDirectory` input, else the job's
    /// default one, under the workspace.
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
        Ok(self.host.resolve_path(&directory))
    }

    /// The step's variables: `env`, `STATE_*`, `GITHUB_` and `RUNNER_`
    /// variables, the id token request and the orchestration id.
    fn variables(
        &self,
        step_id: &str,
        mut env: Vec<(String, String)>,
    ) -> Result<Vec<(String, String)>, Outcome> {
        if let Some(states) = self.job.step_states.get(step_id) {
            for (key, value) in states {
                set(&mut env, format!("STATE_{key}"), value.clone());
            }
        }
        for (name, value) in self.contexts.step_variables() {
            set(&mut env, name, value);
        }
        id_token(self.job.body, &mut env)?;
        orchestration_id(self.job.body, &mut env);
        Ok(env)
    }
}

pub(crate) struct ContainerExecSpec<'a> {
    pub program: &'a str,
    pub arguments: &'a str,
    pub workdir: &'a str,
    pub env: &'a [(String, String)],
    pub state_id: &'a str,
    pub step_name: &'a str,
}

/// The shell of a step that runs on the machine itself: the shell option
/// `option`, or the default shell. Its program is looked up in the added
/// directories `added` and then in the search path of `host`; the
/// environment of the step does not count.
fn host_shell(host: &Host<'_>, added: &[String], option: Option<&str>) -> Result<Shell, Outcome> {
    let existing = lookup_env(host.env, EnvNames::HOST.path());
    let path = prepended(added, existing.as_deref()).or(existing);
    let find = |command: &str| {
        let var = |name: &str| lookup_env(host.env, name);
        which::find_command(command, path.as_deref(), host.cwd, &var)
            .map_err(|failure| error(&failure))
    };
    let Some(option) = option else {
        let [(first, preferred), (second, fallback)] = text::HOST_DEFAULTS;
        return match find(preferred) {
            Ok(program) => Ok(Shell::default_with(first, &program)),
            Err(_) => Ok(Shell::default_with(second, &find(fallback)?)),
        };
    };
    let mut shell = Shell::from_option(option);
    if shell.command.is_empty() {
        return Err(error(&EMPTY_COMMAND));
    }
    shell.program = find(&shell.command)?;
    Ok(shell)
}

pub(crate) async fn run_container_command(
    host: &Host<'_>,
    job: &mut Job<'_>,
    contexts: &mut JobContexts,
    cancel: &mut Cancel<'_>,
    log: &mut dyn Sink,
    spec: ContainerExecSpec<'_>,
    command_failed: &mut bool,
) -> Result<Outcome, Outcome> {
    let (Some(container), Some(id)) = (host.container, host.id) else {
        return run_host_command(host, job, contexts, cancel, log, &spec, command_failed).await;
    };
    let names: Vec<&str> = spec.env.iter().map(|(name, _)| name.as_str()).collect();
    let prepend_path = prepended(&job.prepend_path, host.runtime_path);
    let exec = Exec {
        workdir: spec.workdir,
        names: &names,
        prepend_path: prepend_path.as_deref(),
        container: id,
        program: spec.program,
        arguments: spec.arguments,
    }
    .text();
    let mut process_env = host.env.to_vec();
    for (name, value) in spec.env {
        set(&mut process_env, name.clone(), container.translate(value));
    }
    let run_spec = DockerProcessSpec {
        program: host.docker,
        arguments: &exec,
        env: &process_env,
        state_id: spec.state_id,
        step_name: spec.step_name,
        emit_command: false,
    };
    run_docker_output_process(
        host,
        job,
        contexts,
        container,
        cancel,
        log,
        &run_spec,
        command_failed,
    )
    .await
}

async fn run_host_command(
    host: &Host<'_>,
    job: &mut Job<'_>,
    contexts: &mut JobContexts,
    cancel: &mut Cancel<'_>,
    log: &mut dyn Sink,
    spec: &ContainerExecSpec<'_>,
    command_failed: &mut bool,
) -> Result<Outcome, Outcome> {
    let mut process_env = host.env.to_vec();
    for (name, value) in spec.env {
        set(&mut process_env, name.clone(), value.clone());
    }
    prepend_to_path(&mut process_env, job, log);
    let run_spec = DockerProcessSpec {
        program: spec.program,
        arguments: spec.arguments,
        env: &process_env,
        state_id: spec.state_id,
        step_name: spec.step_name,
        emit_command: false,
    };
    run_output_process(
        host,
        job,
        contexts,
        None,
        Path::new(spec.workdir),
        cancel,
        log,
        &run_spec,
        command_failed,
    )
    .await
}

pub(crate) struct DockerProcessSpec<'a> {
    pub program: &'a str,
    pub arguments: &'a str,
    pub env: &'a [(String, String)],
    pub state_id: &'a str,
    pub step_name: &'a str,
    pub emit_command: bool,
}

#[expect(clippy::too_many_arguments, reason = "docker output command runner")]
pub(crate) async fn run_docker_output_process(
    host: &Host<'_>,
    job: &mut Job<'_>,
    contexts: &mut JobContexts,
    action_container: &JobContainer,
    cancel: &mut Cancel<'_>,
    log: &mut dyn Sink,
    spec: &DockerProcessSpec<'_>,
    command_failed: &mut bool,
) -> Result<Outcome, Outcome> {
    run_output_process(
        host,
        job,
        contexts,
        Some(action_container),
        &host.directories.work,
        cancel,
        log,
        spec,
        command_failed,
    )
    .await
}

#[expect(clippy::too_many_arguments, reason = "command output runner")]
async fn run_output_process(
    host: &Host<'_>,
    job: &mut Job<'_>,
    contexts: &mut JobContexts,
    action_container: Option<&JobContainer>,
    directory: &Path,
    cancel: &mut Cancel<'_>,
    log: &mut dyn Sink,
    spec: &DockerProcessSpec<'_>,
    command_failed: &mut bool,
) -> Result<Outcome, Outcome> {
    if spec.emit_command {
        log.command(&format!("{} {}", spec.program, spec.arguments));
    }
    let command = Command {
        program: spec.program,
        arguments: spec.arguments,
        directory,
        env: spec.env,
    };
    let config = command_config(job.body, host.env, spec.env);
    let mut runtime = OutputRuntime {
        container: action_container,
        job,
        contexts,
        log,
        state_id: spec.state_id,
        step_name: spec.step_name,
        config,
        command_failed,
    };
    let mut write = |_, line: String| handle_output_line(&mut runtime, &line);
    let ended = process::run(&command, host.waits, Some(cancel), &mut write).await;
    Ok(match ended.map_err(|failure| error(&failure))? {
        Ended::Exited(0) => Outcome::Succeeded,
        Ended::Exited(code) => Outcome::Failed(code),
        Ended::Canceled => Outcome::Canceled,
    })
}

struct OutputRuntime<'a, 'j> {
    container: Option<&'a JobContainer>,
    job: &'a mut Job<'j>,
    contexts: &'a mut JobContexts,
    log: &'a mut dyn Sink,
    state_id: &'a str,
    step_name: &'a str,
    config: CommandConfig,
    command_failed: &'a mut bool,
}

fn command_config(
    body: &JobBody,
    host_env: &[(String, String)],
    step_env: &[(String, String)],
) -> CommandConfig {
    CommandConfig {
        allow_unsecure_commands: flag_from_env(host_env, step_env, ALLOW_UNSECURE_COMMANDS),
        allow_unsecure_stop_tokens: flag_from_env(host_env, step_env, ALLOW_UNSECURE_STOP_TOKENS),
        enhanced_annotations: contexts::variable(body, ENHANCED_ANNOTATIONS)
            .is_some_and(contexts::is_true),
        deprecate_step_output: contexts::variable(body, DEPRECATE_STEP_OUTPUT)
            .is_some_and(contexts::is_true),
    }
}

fn flag_from_env(host_env: &[(String, String)], step_env: &[(String, String)], name: &str) -> bool {
    [host_env, step_env]
        .into_iter()
        .any(|env| lookup_env(env, name).is_some_and(|value| contexts::is_true(&value)))
}

fn handle_output_line(rt: &mut OutputRuntime<'_, '_>, line: &str) {
    if !line.is_empty() && (line.contains("##[") || line.contains("::")) {
        match rt.job.command_state.process(line, rt.config) {
            CommandOutcome::Handled(effects) => {
                for effect in effects {
                    apply_effect(rt, line, effect);
                }
                return;
            }
            CommandOutcome::NotHandled { debug } => {
                if let Some(msg) = debug {
                    rt.log.debug(&msg);
                }
            }
        }
    }
    let escaped = text::output_line(line);
    if !rt.job.matchers.is_empty() && emit_matcher_issue(rt, &escaped) {
        return;
    }
    rt.log.output(&escaped);
}

fn emit_matcher_issue(rt: &mut OutputRuntime<'_, '_>, escaped: &str) -> bool {
    let workspace = github_text(rt.contexts, "workspace").unwrap_or_default();
    let server_url = github_text(rt.contexts, "server_url").unwrap_or_default();
    let repository = github_text(rt.contexts, "repository").unwrap_or_default();
    let ctx = MatchContext {
        container: rt.container,
        workspace: &workspace,
        server_url: &server_url,
        repository: &repository,
    };
    let resolved = rt.job.matchers.match_line(escaped, &ctx);
    for text in resolved.warnings {
        rt.log.warning(&text);
    }
    for msg in resolved.debug {
        rt.log.debug(&msg);
    }
    let Some(issue) = resolved.issue else {
        return false;
    };
    rt.log.issue(issue);
    true
}

fn apply_effect(rt: &mut OutputRuntime<'_, '_>, raw_line: &str, effect: CommandEffect) {
    match effect {
        CommandEffect::Output(s) => rt.log.output(&s),
        CommandEffect::Debug(s) => rt.log.debug(&s),
        CommandEffect::AddMask { data } => {
            if let Err(err) = rt.log.add_mask(&data) {
                rt.log.error(&err.to_string());
            }
        }
        CommandEffect::Issue(parsed) => {
            let workspace = github_text(rt.contexts, "workspace").ok();
            rt.log.issue(to_timeline_issue(
                parsed,
                rt.container,
                workspace.as_deref(),
            ));
        }
        CommandEffect::Telemetry(message) => rt.job.telemetry.push(Telemetry {
            message,
            telemetry_type: "ActionCommand".to_owned(),
        }),
        CommandEffect::FailCommand => *rt.command_failed = true,
        other => apply_state_effect(rt, raw_line, other),
    }
}

fn apply_state_effect(rt: &mut OutputRuntime<'_, '_>, raw_line: &str, effect: CommandEffect) {
    match effect {
        CommandEffect::SetOutput { name, value } => {
            rt.contexts.set_step_output(rt.step_name, &name, &value);
            rt.log.debug(&format!("Set output {name} = {value}"));
        }
        CommandEffect::SaveState { name, value } => {
            let entry = rt
                .job
                .step_states
                .entry(rt.state_id.to_owned())
                .or_default();
            set_ignore_case(entry, name.clone(), value.clone());
            rt.log
                .debug(&format!("Save intra-action state {name} = {value}"));
        }
        CommandEffect::SetEnv { name, value } => {
            set(&mut rt.job.env, name.clone(), value.clone());
            rt.contexts.set_env(&name, &value);
        }
        CommandEffect::AddPath(path) => append_prepend_path(&mut rt.job.prepend_path, &path),
        CommandEffect::AddMatcher(path) => handle_add_matcher(rt, raw_line, &path),
        CommandEffect::RemoveMatcher { owner, file } => {
            handle_remove_matcher(rt, raw_line, owner.as_deref(), file.as_deref());
        }
        _ => {}
    }
}

fn resolve_matcher_path(rt: &OutputRuntime<'_, '_>, raw: &str) -> PathBuf {
    let translated = rt
        .container
        .map_or_else(|| raw.to_owned(), |c| c.translate_to_host(raw));
    let path = PathBuf::from(&translated);
    if path.is_absolute() {
        return path;
    }
    let workspace = github_text(rt.contexts, "workspace").unwrap_or_default();
    Path::new(&workspace).join(path)
}

fn handle_add_matcher(rt: &mut OutputRuntime<'_, '_>, raw_line: &str, raw_path: &str) {
    if raw_path.is_empty() {
        rt.log.warning("File path must be specified.");
        return;
    }
    let path = resolve_matcher_path(rt, raw_path);
    match add_matcher_from_file(rt, &path) {
        Ok(owners) if !owners.is_empty() => {
            let joined = format_owner_list(&owners);
            rt.log.debug(&format!(
                "Added matchers: {joined}. Problem matchers scan action output for known warning or error strings and report these inline."
            ));
        }
        Ok(_) => {}
        Err(err) => fail_matcher_command(rt, raw_line, &err),
    }
}

fn add_matcher_from_file(
    rt: &mut OutputRuntime<'_, '_>,
    path: &Path,
) -> Result<Vec<String>, String> {
    let contents = fs::read(path).map_err(|err| err.to_string())?;
    let config =
        IssueMatchersConfig::parse_json(&file_text(&contents)).map_err(|err| err.to_string())?;
    if config.matchers.is_empty() {
        return Ok(Vec::new());
    }
    rt.job
        .matchers
        .add_config(&config)
        .map_err(|err| err.to_string())
}

fn handle_remove_matcher(
    rt: &mut OutputRuntime<'_, '_>,
    raw_line: &str,
    owner: Option<&str>,
    file: Option<&str>,
) {
    let has_owner = owner.is_some_and(|s| !s.is_empty());
    let has_file = file.is_some_and(|s| !s.is_empty());
    if has_owner && has_file {
        rt.log.warning(
            "Either specify an owner name or a file path in ##[remove-matcher] command. Both values cannot be set.",
        );
        return;
    }
    if !has_owner && !has_file {
        rt.log.warning(
            "Either an owner name or a file path must be specified in ##[remove-matcher] command.",
        );
        return;
    }
    let owners = match (owner.filter(|_| has_owner), file.filter(|_| has_file)) {
        (Some(name), _) => vec![name.to_owned()],
        (None, Some(raw_path)) => {
            let path = resolve_matcher_path(rt, raw_path);
            match load_matcher_owners(&path) {
                Ok(found) => found,
                Err(err) => return fail_matcher_command(rt, raw_line, &err),
            }
        }
        (None, None) => return,
    };
    if !owners.is_empty() {
        let removed = rt.job.matchers.remove_owners(&owners);
        let joined = format_owner_list(&removed);
        rt.log.debug(&format!("Removed matchers: {joined}"));
    }
}

fn load_matcher_owners(path: &Path) -> Result<Vec<String>, String> {
    let contents = fs::read(path).map_err(|err| err.to_string())?;
    IssueMatchersConfig::parse_json_owners(&file_text(&contents)).map_err(|err| err.to_string())
}

fn format_owner_list(owners: &[String]) -> String {
    owners
        .iter()
        .map(|owner| format!("'{owner}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn fail_matcher_command(rt: &mut OutputRuntime<'_, '_>, raw_line: &str, err: &str) {
    rt.log.error(&format!(
        "Unable to process command '{raw_line}' successfully."
    ));
    rt.log.error(err);
    *rt.command_failed = true;
}

fn to_timeline_issue(
    parsed: ParsedIssue,
    container: Option<&JobContainer>,
    workspace: Option<&str>,
) -> Issue {
    let level = match parsed.level {
        IssueLevel::Error => AnnotationLevel::Failure,
        IssueLevel::Warning => AnnotationLevel::Warning,
        IssueLevel::Notice => AnnotationLevel::Notice,
    };
    let file = parsed
        .file
        .map(|raw| translate_issue_file(&raw, container, workspace));
    Issue {
        level,
        message: parsed.message,
        file,
        start_line: parsed.line.unwrap_or(0),
        end_line: parsed.end_line.unwrap_or(0),
        start_column: parsed.col.unwrap_or(0),
        end_column: parsed.end_col.unwrap_or(0),
        title: parsed.title,
        log_override: None,
    }
}

fn translate_issue_file(
    raw: &str,
    container: Option<&JobContainer>,
    workspace: Option<&str>,
) -> String {
    let translated = container.map_or_else(|| raw.to_owned(), |c| c.translate_to_host(raw));
    match workspace.filter(|dir| !dir.is_empty()) {
        Some(dir) => issue_path(&translated, dir, cfg!(windows), !cfg!(target_os = "linux")),
        None => translated,
    }
}

/// `file` relative to `workspace` when it is inside, else `file`. With
/// `backslashes`, both kinds of slash separate the parts of a path, and the
/// answer has `/` between them.
fn issue_path(file: &str, workspace: &str, backslashes: bool, ignore_case: bool) -> String {
    let slashes = |path: &str| {
        if backslashes {
            path.replace('\\', "/")
        } else {
            path.to_owned()
        }
    };
    let (path, dir) = (slashes(file), slashes(workspace));
    let rest = strip_start(&path, &dir, ignore_case);
    let relative = match rest {
        Some(rest) if !rest.is_empty() && !dir.ends_with('/') => rest.strip_prefix('/'),
        rest => rest,
    };
    match relative {
        // The workspace itself.
        Some("") => file.to_owned(),
        Some(relative) => relative.to_owned(),
        None if file.contains('/') => path,
        None => file.to_owned(),
    }
}

/// What follows `start` in `text`, `None` when `text` does not start with it.
fn strip_start<'a>(text: &'a str, start: &str, ignore_case: bool) -> Option<&'a str> {
    let mut rest = text.chars();
    for expected in start.chars() {
        let found = rest.next()?;
        let same =
            found == expected || ignore_case && ordinal_upper(found) == ordinal_upper(expected);
        if !same {
            return None;
        }
    }
    Some(rest.as_str())
}

pub(crate) struct FileRunner<'a, 'j> {
    pub job: &'a mut Job<'j>,
    pub contexts: &'a mut JobContexts,
    pub log: &'a mut dyn Sink,
}

impl FileRunner<'_, '_> {
    pub(crate) fn process_files(
        &mut self,
        record_id: &str,
        state_id: &str,
        step_name: &str,
        command_failed: &mut bool,
    ) {
        self.process_path_file();
        if let Err(err) = self.process_env_file() {
            report_file_error(self.log, "env", &err, command_failed);
        }
        self.process_summary_file(record_id);
        if let Err(err) = self.process_state_file(state_id) {
            report_file_error(self.log, "state", &err, command_failed);
        }
        if let Err(err) = self.process_output_file(step_name) {
            report_file_error(self.log, "output", &err, command_failed);
        }
    }

    fn process_path_file(&mut self) {
        let Ok(path) = github_text(self.contexts, "path") else {
            return;
        };
        let Ok(contents) = fs::read(&path) else {
            return;
        };
        for entry in parse_path_file(&file_text(&contents)) {
            append_prepend_path(&mut self.job.prepend_path, &entry);
        }
    }

    fn process_env_file(&mut self) -> Result<(), String> {
        let Ok(path) = github_text(self.contexts, "env") else {
            return Ok(());
        };
        let Some(contents) = read_env_text(&path, self.log)? else {
            return Ok(());
        };
        for_each_env_entry(&contents, text::LINE_END, |key, value| {
            if is_blocked_env(&key) {
                let canonical = SET_ENV_BLOCKLIST
                    .iter()
                    .find(|blocked| blocked.eq_ignore_ascii_case(&key))
                    .copied()
                    .unwrap_or(&key);
                self.log.error(&blocked_env_message(canonical));
                return;
            }
            set(&mut self.job.env, key.clone(), value.clone());
            self.contexts.set_env(&key, &value);
            self.log.debug(&format!("{key}='{value}'"));
        })
        .map_err(|err| err.to_string())
    }

    fn process_summary_file(&mut self, step_id: &str) {
        let Ok(path) = github_text(self.contexts, "step_summary") else {
            return;
        };
        let src = PathBuf::from(&path);
        let dst = PathBuf::from(format!("{path}-scrubbed"));
        match scrub_summary_file(&src, &dst, |line| self.log.mask(line)) {
            Ok(SummaryOutcome::Empty) => {}
            Ok(SummaryOutcome::TooLarge {
                limit_kib,
                actual_kib,
            }) => self.log.error(&summary_size_error(limit_kib, actual_kib)),
            Ok(SummaryOutcome::Written { .. }) => self.log.queue_summary(step_id, dst),
            Err(err) => self.log.error(&format!(
                "Failed to create step summary using 'GITHUB_STEP_SUMMARY': {err}"
            )),
        }
    }

    fn process_state_file(&mut self, step_id: &str) -> Result<(), String> {
        let Ok(path) = github_text(self.contexts, "state") else {
            return Ok(());
        };
        let Some(contents) = read_env_text(&path, self.log)? else {
            return Ok(());
        };
        let entry = self.job.step_states.entry(step_id.to_owned()).or_default();
        for_each_env_entry(&contents, text::LINE_END, |key, value| {
            set_ignore_case(entry, key.clone(), value.clone());
            self.log
                .debug(&format!("Save intra-action state {key} = {value}"));
        })
        .map_err(|err| err.to_string())
    }

    fn process_output_file(&mut self, step_name: &str) -> Result<(), String> {
        let Ok(path) = github_text(self.contexts, "output") else {
            return Ok(());
        };
        let Some(contents) = read_env_text(&path, self.log)? else {
            return Ok(());
        };
        for_each_env_entry(&contents, text::LINE_END, |key, value| {
            self.contexts.set_step_output(step_name, &key, &value);
            self.log.debug(&format!("Set output {key} = {value}"));
        })
        .map_err(|err| err.to_string())
    }
}

fn read_env_text(path: &str, log: &mut dyn Sink) -> Result<Option<String>, String> {
    match fs::read(path) {
        Ok(contents) => Ok(Some(file_text(&contents))),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            log.debug(&format!("File does not exist '{path}'"));
            Ok(None)
        }
        Err(err) => Err(err.to_string()),
    }
}

fn report_file_error(log: &mut dyn Sink, context_name: &str, err: &str, failed: &mut bool) {
    log.error(&format!(
        "Unable to process file command '{context_name}' successfully."
    ));
    log.error(err);
    *failed = true;
}

fn set_ignore_case(pairs: &mut Vec<(String, String)>, name: String, value: String) {
    match pairs
        .iter_mut()
        .find(|(key, _)| key.eq_ignore_ascii_case(&name))
    {
        Some((_, held)) => *held = value,
        None => pairs.push((name, value)),
    }
}

pub(crate) fn error(failure: &dyn fmt::Display) -> Outcome {
    Outcome::Error(failure.to_string())
}

/// Makes the event payload directory under `_temp`. When the `github`
/// context has an `event` value, writes its text to the event payload file
/// and points `github.event_path` at that file.
pub(crate) fn write_event(
    directories: &Directories,
    contexts: &mut JobContexts,
) -> Result<(), Outcome> {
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
pub(crate) fn initialize_files(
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

/// Sets the environment variable `name` to `value`: a held name keeps its
/// place.
pub(crate) fn set(pairs: &mut Vec<(String, String)>, name: String, value: String) {
    EnvNames::HOST.set(pairs, name, value);
}

/// The text pairs of the `env` context, which holds text values only.
pub(crate) fn env_context(contexts: &JobContexts) -> Vec<(String, String)> {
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
pub(crate) fn github_text(contexts: &JobContexts, name: &str) -> Result<String, Outcome> {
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
pub(crate) fn id_token(body: &JobBody, env: &mut Vec<(String, String)>) -> Result<(), Outcome> {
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
pub(crate) fn system_connection(body: &JobBody) -> Result<&Endpoint, Outcome> {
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
pub(crate) fn orchestration_id(body: &JobBody, env: &mut Vec<(String, String)>) {
    if !contexts::variable(body, ORCHESTRATION_FLAG).is_some_and(contexts::is_true) {
        return;
    }
    if let Some(id) = contexts::variable(body, ORCHESTRATION_ID).filter(|id| !id.is_empty()) {
        set(env, "ACTIONS_ORCHESTRATION_ID".to_owned(), id.to_owned());
    }
}

#[cfg(test)]
#[path = "script_tests.rs"]
pub(crate) mod tests;
