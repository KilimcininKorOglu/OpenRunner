//! The "Initialize containers" and "Stop containers" steps of a job with a
//! job container and no services: the docker commands they run, in order,
//! and the lines they write for them.
//!
//! Every command first writes its `##[command]` line with the docker path
//! and the argument text, then runs. A command that returns an exit code
//! writes every line of both streams as it comes, and the step's cancel
//! stops it. A command that returns lines writes the lines that are not
//! empty, keeps those of its standard output, runs to its end whatever the
//! cancel, and fails on an exit code other than 0.

use std::fmt;
use std::path::Path;
use std::time::Duration;

use crate::container::JobContainer;
use crate::engine::{self, VersionError};
use crate::process::{self, Cancel, Command, Ended, ProcessError, Stream, Waits};

#[path = "containers_args.rs"]
mod args;

pub(crate) use args::escape;
pub use args::{
    ActionRunArgs, action_build_arguments, action_run_arguments, create_arguments, is_dockerfile,
};
use args::{Ps, VersionPart};

/// How many times the image is pulled before the step fails.
const PULL_TRIES: u32 = 3;

/// The writer of the step's log lines.
pub trait Log {
    /// A command line: the caller writes `##[command]` and `text`.
    fn command(&mut self, text: &str);
    /// A plain line.
    fn output(&mut self, line: &str);
    /// A warning line and its annotation.
    fn warning(&mut self, text: &str);
    /// A debug line, written when step debug output is enabled.
    fn debug(&mut self, text: &str);
}

/// What the steps learned about the job's containers. "Stop containers"
/// reads what "Initialize containers" wrote, however far it came.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct State {
    /// The job network, once `docker network create` succeeded.
    pub network: Option<String>,
    /// The job container, once `docker create` named it.
    pub id: Option<String>,
    /// The container's `PATH`, once read.
    pub path: Option<String>,
}

/// Why a step failed. The text is written as the step's error.
#[derive(PartialEq, Eq, thiserror::Error)]
pub enum ContainerError {
    /// `/proc/1/cgroup` shows that this process runs inside a docker
    /// container.
    #[error("{}", engine::IN_CONTAINER)]
    InContainer,
    #[error(transparent)]
    Version(#[from] VersionError),
    /// A command that returns lines exited with another code than 0.
    #[error(
        "Exit code {code} returned from process: file name '{docker}', arguments '{arguments}'."
    )]
    Exit {
        code: i32,
        docker: String,
        arguments: String,
    },
    /// `docker network create` exited with another code than 0.
    #[error("Docker network create failed with exit code {0}")]
    NetworkCreate(i32),
    /// The last pull exited with another code than 0.
    #[error("Docker pull failed with exit code {0}")]
    Pull(i32),
    /// `docker create` printed no container id.
    #[error("Value cannot be null. (Parameter 'ContainerId')")]
    NoContainerId,
    /// `docker start` exited with another code than 0.
    #[error("Docker start fail with exit code {0}")]
    Start(i32),
    /// The network was never created.
    #[error("Value cannot be null. (Parameter 'network')")]
    NoNetwork,
    /// A host file the step reads or a directory the job container mounts
    /// could not be used; the text says why.
    #[error("{0}")]
    Mount(String),
    /// The step's cancel stopped a command.
    #[error("The operation was canceled.")]
    Canceled,
    /// Workspace entries remained or could not be verified after cleanup.
    #[error("{0}")]
    WorkspaceCleanup(String),
    /// A command could not run; the text says why.
    #[error("{0}")]
    Process(String),
}

impl fmt::Debug for ContainerError {
    /// The arguments of `docker create` hold the proxy credentials, so
    /// `Debug` names the command alone.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exit {
                code, arguments, ..
            } => f
                .debug_struct("Exit")
                .field("code", code)
                .field("command", &arguments.split(' ').next().unwrap_or_default())
                .finish_non_exhaustive(),
            other => write!(f, "{other}"),
        }
    }
}

/// The docker program of a step and how its commands run: in `directory`
/// with `env`, and the commands that return an exit code stopped by
/// `cancel` after `waits`.
pub struct Cli<'a, 'c> {
    /// The docker path found in `PATH`.
    pub docker: &'a str,
    pub directory: &'a Path,
    pub env: &'a [(String, String)],
    pub waits: Waits,
    pub cancel: &'a mut Cancel<'c>,
}

/// Runs one docker command. [`Cli`] starts the process; the tests script
/// the commands.
pub(crate) trait Run {
    /// Runs the command `arguments` and gives each line of its output to
    /// `line`; the cancel stops it only when it is `cancellable`.
    async fn run(
        &mut self,
        arguments: &str,
        cancellable: bool,
        line: &mut dyn FnMut(Stream, String),
    ) -> Result<Ended, ProcessError>;
}

impl Run for Cli<'_, '_> {
    async fn run(
        &mut self,
        arguments: &str,
        cancellable: bool,
        line: &mut dyn FnMut(Stream, String),
    ) -> Result<Ended, ProcessError> {
        let command = Command {
            program: self.docker,
            arguments,
            directory: self.directory,
            env: self.env,
        };
        let cancel = cancellable.then_some(&mut *self.cancel);
        process::run(&command, self.waits, cancel, line).await
    }
}

/// What "Initialize containers" needs besides the docker program.
pub struct Start<'a> {
    /// The contents of `/proc/1/cgroup`.
    pub cgroup: &'a [u8],
    pub container: &'a JobContainer,
    /// Whether the binds get the `SELinux` relabel option.
    pub selinux: bool,
    /// The wait before the next pull, in milliseconds from 1000 up to but
    /// not including 10000.
    pub backoff: &'a mut dyn FnMut() -> u64,
    /// Makes the host directories the job container mounts, such as
    /// `_github_home` and `_github_workflow`; it runs after the pull and
    /// before the create.
    pub mount: &'a mut dyn FnMut() -> Result<(), String>,
}

/// "Initialize containers".
///
/// # Errors
///
/// The [`ContainerError`] whose text is written as the step's error, and
/// [`ContainerError::Canceled`] when the cancel stopped a command. The open
/// group stays open.
pub async fn start(
    cli: &mut Cli<'_, '_>,
    start: &mut Start<'_>,
    state: &mut State,
    log: &mut dyn Log,
) -> Result<(), ContainerError> {
    let docker = cli.docker;
    run_start(cli, docker, start, state, log).await
}

/// Options for workspace cleanup during "Stop containers".
#[derive(Clone, Copy)]
pub struct StopOptions<'a> {
    /// Host workspace directory for the job.
    pub workspace: &'a Path,
    /// Whether `SELinux` relabeling (`:z`) is required for bind mounts.
    pub selinux: bool,
}

/// "Stop containers".
///
/// # Errors
///
/// [`ContainerError::NoNetwork`] when the network was never created,
/// [`ContainerError::WorkspaceCleanup`] when files remain in workspace, and
/// [`ContainerError::Canceled`] when the cancel stopped a command.
pub async fn stop(
    cli: &mut Cli<'_, '_>,
    container: &JobContainer,
    state: &State,
    options: StopOptions<'_>,
    log: &mut dyn Log,
) -> Result<(), ContainerError> {
    let docker = cli.docker;
    run_stop(cli, docker, container, state, options, log).await
}

/// The commands, the docker path and the log of one step.
struct Docker<'a, R> {
    runner: &'a mut R,
    path: &'a str,
    log: &'a mut dyn Log,
}

impl<R: Run> Docker<'_, R> {
    /// Writes the `##[command]` line of `arguments`.
    fn announce(&mut self, arguments: &str) {
        self.log.command(&format!("{} {arguments}", self.path));
    }

    /// A command that returns its exit code: every line of both streams.
    async fn code(&mut self, arguments: &str) -> Result<i32, ContainerError> {
        self.announce(arguments);
        let log = &mut *self.log;
        let ended = self
            .runner
            .run(arguments, true, &mut |_, line| log.output(&line))
            .await;
        exit_code(ended)
    }

    /// A command that returns lines: the lines that are not empty, and an
    /// error for an exit code other than 0.
    async fn listed(&mut self, arguments: &str) -> Result<Vec<String>, ContainerError> {
        self.announce(arguments);
        let log = &mut *self.log;
        let mut kept = Vec::new();
        let ended = self
            .runner
            .run(arguments, false, &mut |stream, line| {
                if line.is_empty() {
                    return;
                }
                log.output(&line);
                if stream == Stream::Stdout {
                    kept.push(line);
                }
            })
            .await;
        match exit_code(ended)? {
            0 => Ok(kept),
            code => Err(ContainerError::Exit {
                code,
                docker: self.path.to_owned(),
                arguments: arguments.to_owned(),
            }),
        }
    }
}

fn exit_code(ended: Result<Ended, ProcessError>) -> Result<i32, ContainerError> {
    match ended {
        Ok(Ended::Exited(code)) => Ok(code),
        Ok(Ended::Canceled) => Err(ContainerError::Canceled),
        Err(error) => Err(ContainerError::Process(error.to_string())),
    }
}

pub(crate) async fn run_start<R: Run>(
    runner: &mut R,
    path: &str,
    start: &mut Start<'_>,
    state: &mut State,
    log: &mut dyn Log,
) -> Result<(), ContainerError> {
    let mut docker = Docker { runner, path, log };
    assert_compatible(&mut docker, start.cgroup).await?;
    let container = start.container;
    clean_up(&mut docker, &container.label).await?;
    docker.log.output("##[group]Create local container network");
    let network = &container.network;
    let code = docker
        .code(&format!(
            "network create --label {} {network}",
            container.label
        ))
        .await?;
    if code != 0 {
        return Err(ContainerError::NetworkCreate(code));
    }
    docker.log.output("##[endgroup]");
    state.network = Some(network.clone());
    start_container(&mut docker, start, state).await?;
    docker
        .log
        .output("##[group]Waiting for all services to be ready");
    docker.log.output("##[endgroup]");
    Ok(())
}

/// The check that a job container can run: this process is not inside a
/// container and the engine is new enough.
async fn assert_compatible<R: Run>(
    docker: &mut Docker<'_, R>,
    cgroup: &[u8],
) -> Result<(), ContainerError> {
    if engine::runs_in_container(cgroup) {
        return Err(ContainerError::InContainer);
    }
    docker.log.output("##[group]Checking docker version");
    let server = docker.listed(&args::version(VersionPart::Server)).await?;
    let server = engine::server_line(&server)?.to_owned();
    docker.log.output(&engine::daemon_line(&server));
    let client = docker.listed(&args::version(VersionPart::Client)).await?;
    docker
        .log
        .output(&engine::client_line(client.first().map(String::as_str)));
    docker.log.output("##[endgroup]");
    engine::check_version(&server, docker.path)?;
    Ok(())
}

/// The containers and networks earlier jobs of the registration left.
async fn clean_up<R: Run>(docker: &mut Docker<'_, R>, label: &str) -> Result<(), ContainerError> {
    docker
        .log
        .output("##[group]Clean up resources from previous jobs");
    let stale = docker.listed(&args::ps(Ps::Label(label))).await?;
    for id in stale {
        let code = docker.code(&format!("rm --force {id}")).await?;
        if code != 0 {
            docker.log.warning(&format!(
                "Delete stale containers failed, docker rm fail with exit code {code} for container {id}"
            ));
        }
    }
    let code = docker
        .code(&format!("network prune --force --filter \"label={label}\""))
        .await?;
    if code != 0 {
        docker.log.warning(&format!(
            "Delete stale container networks failed, docker network prune fail with exit code {code}"
        ));
    }
    docker.log.output("##[endgroup]");
    Ok(())
}

/// The start of the job container: pull, create, start, check and the
/// read of its `PATH`.
async fn start_container<R: Run>(
    docker: &mut Docker<'_, R>,
    start: &mut Start<'_>,
    state: &mut State,
) -> Result<(), ContainerError> {
    docker.log.output("##[group]Starting job container");
    pull(docker, &start.container.image, start.backoff).await?;
    (start.mount)().map_err(ContainerError::Mount)?;
    let id = create(docker, start).await?;
    state.id = Some(id.clone());
    let code = docker.code(&format!("start {id}")).await?;
    if code != 0 {
        return Err(ContainerError::Start(code));
    }
    // The check is best effort: its failure, a cancel included, ends it
    // without a line of its own.
    let _ = check_running(docker, &id).await;
    let env = docker
        .listed(&format!(
            "inspect --format \"{{{{range .Config.Env}}}}{{{{println .}}}}{{{{end}}}}\" {id}"
        ))
        .await?;
    state.path = Some(engine::path_from_env(&env).to_owned());
    docker.log.output("##[endgroup]");
    Ok(())
}

/// The pull with its retries. The wait between two tries is not cut by the
/// cancel; the next try is.
async fn pull<R: Run>(
    docker: &mut Docker<'_, R>,
    image: &str,
    backoff: &mut dyn FnMut() -> u64,
) -> Result<(), ContainerError> {
    let arguments = args::trimmed(&format!("pull {image}"));
    let mut tries = 0;
    loop {
        let code = docker.code(&arguments).await?;
        if code == 0 {
            return Ok(());
        }
        tries += 1;
        if tries == PULL_TRIES {
            return Err(ContainerError::Pull(code));
        }
        let wait = backoff();
        docker.log.warning(&format!(
            "Docker pull failed with exit code {code}, back off {} seconds before retry.",
            total_seconds(wait)
        ));
        tokio::time::sleep(Duration::from_millis(wait)).await;
    }
}

/// The seconds of `ms` milliseconds as the shortest text that reads back as
/// the same value: the exact decimal with its trailing zeros cut, built from
/// integers, with `.` as the decimal point.
fn total_seconds(ms: u64) -> String {
    let (whole, fraction) = (ms / 1000, ms % 1000);
    if fraction == 0 {
        return whole.to_string();
    }
    let digits = format!("{fraction:03}");
    format!("{whole}.{}", digits.trim_end_matches('0'))
}

/// `docker create` and the id it printed first.
async fn create<R: Run>(
    docker: &mut Docker<'_, R>,
    start: &Start<'_>,
) -> Result<String, ContainerError> {
    let arguments = args::trimmed(&format!(
        "create {}",
        create_arguments(start.container, start.selinux)
    ));
    let lines = docker.listed(&arguments).await?;
    lines
        .into_iter()
        .next()
        .ok_or(ContainerError::NoContainerId)
}

/// The check that the container runs; for one that does not, its status,
/// its logs and two warnings.
async fn check_running<R: Run>(docker: &mut Docker<'_, R>, id: &str) -> Result<(), ContainerError> {
    let running = docker.listed(&args::ps(Ps::Running(id))).await?;
    if running.first().is_some_and(|line| line.starts_with(id)) {
        return Ok(());
    }
    docker.listed(&args::ps(Ps::Any(id))).await?;
    let code = docker.code(&format!("logs --details {id}")).await?;
    if code != 0 {
        docker
            .log
            .warning(&format!("Docker logs fail with exit code {code}"));
    }
    docker
        .log
        .warning(&format!("Docker container {id} is not in running state."));
    Ok(())
}

pub(crate) async fn run_stop<R: Run>(
    runner: &mut R,
    path: &str,
    container: &JobContainer,
    state: &State,
    options: StopOptions<'_>,
    log: &mut dyn Log,
) -> Result<(), ContainerError> {
    let mut docker = Docker { runner, path, log };
    clean_workspace(&mut docker, container, state, options).await?;
    if let Some(id) = &state.id {
        docker
            .log
            .output(&format!("Stop and remove container: {}", container.name));
        let code = docker.code(&format!("rm --force {id}")).await?;
        if code != 0 {
            docker
                .log
                .warning(&format!("Docker rm fail with exit code {code}"));
        }
    }
    let network = state.network.as_ref().ok_or(ContainerError::NoNetwork)?;
    docker
        .log
        .output(&format!("Remove container network: {network}"));
    let code = docker.code(&format!("network rm {network}")).await?;
    if code != 0 {
        docker
            .log
            .warning(&format!("Docker network rm failed with exit code {code}"));
    }
    crate::prepare::check_workspace_empty(options.workspace)
        .map_err(|error| ContainerError::WorkspaceCleanup(error.to_string()))
}

async fn clean_workspace<R: Run>(
    docker: &mut Docker<'_, R>,
    container: &JobContainer,
    state: &State,
    options: StopOptions<'_>,
) -> Result<(), ContainerError> {
    if matches!(crate::prepare::is_dir_empty(options.workspace), Ok(true)) {
        return Ok(());
    }
    if let Some(id) = &state.id {
        docker
            .log
            .output(&format!("Clean workspace: {}", container.workdir));
        let code = docker
            .code(&args::clean_workspace_exec_arguments(
                id,
                &container.workdir,
            ))
            .await?;
        if code != 0 {
            docker.log.warning(&format!(
                "Workspace cleanup via container exec failed with exit code {code}"
            ));
        }
    }
    if !matches!(crate::prepare::is_dir_empty(options.workspace), Ok(true)) {
        docker.log.output(&format!(
            "Clean workspace with fallback container: {}",
            container.workdir
        ));
        let host_ws = options.workspace.to_string_lossy();
        let code = docker
            .code(&args::clean_workspace_run_arguments(
                container,
                &host_ws,
                options.selinux,
            ))
            .await?;
        if code != 0 {
            docker.log.warning(&format!(
                "Workspace cleanup container failed with exit code {code}"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "containers_tests.rs"]
mod tests;
