//! The "Initialize containers" and "Stop containers" steps of a job with a
//! job container and no services (`ContainerOperationProvider.cs:46-164`,
//! `:166-291`, `:329-356`, `:417-430`, `:550-603`): the docker commands
//! the runner runs, in its order, and the lines it writes for them.
//!
//! Every command first writes its `##[command]` line with the docker path
//! and the runner's argument text (`DockerCommandManager.cs:393-394`,
//! `:418-419`, `:450-451`). The runner reads the commands of
//! `ExecuteDockerCommandAsync` that return an exit code by writing every
//! line of both streams; the ones that return lines write and keep the
//! lines that are not empty and throw on an exit code other than 0. The
//! runner gets each line as the process writes it; `OpenRunner` gets the
//! output of a command whose output does not stream at its end and writes
//! its stdout lines before its stderr lines (deviation, not runner
//! behaviour).

use std::fmt;
use std::time::Duration;

use crate::command::{self, BadName, ContainerId, Create, Name, Output, Ps, Stream, VersionPart};
use crate::container::JobContainer;
use crate::daemon::Daemon;
use crate::engine::{self, VersionError};
use crate::output::LineReader;

#[path = "containers_args.rs"]
mod args;

pub use args::create_arguments;

/// How many times the runner pulls the image (`:197-214`).
const PULL_TRIES: u32 = 3;

/// The writer of the step's log lines.
pub trait Log {
    /// `IExecutionContext.Command`: the caller writes `##[command]` and
    /// `text`.
    fn command(&mut self, text: &str);
    /// `IExecutionContext.Output`: a plain line.
    fn output(&mut self, line: &str);
    /// `IExecutionContext.Warning`: a warning line and its annotation.
    fn warning(&mut self, text: &str);
}

/// What the steps learned about the job's containers. "Stop containers"
/// reads what "Initialize containers" wrote, however far it came.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct State {
    /// The job network, once `docker network create` succeeded
    /// (`ContainerInfo.ContainerNetwork`, set at `:103`).
    pub network: Option<Name>,
    /// The job container, once `docker create` named it
    /// (`ContainerInfo.ContainerId`, set at `:233`).
    pub id: Option<ContainerId>,
    /// The container's `PATH`, once read (`ContainerRuntimePath`, `:287`).
    pub path: Option<String>,
}

/// What the runner's exception messages say when a step fails. The text
/// is the message the runner writes as the step's error.
#[derive(PartialEq, Eq, thiserror::Error)]
pub enum ContainerError {
    /// `/proc/1/cgroup` shows a runner inside a docker container (`:553-556`).
    #[error("{}", engine::IN_CONTAINER)]
    InContainer,
    #[error(transparent)]
    Version(#[from] VersionError),
    /// `ProcessExitCodeException` (`ProcessInvoker.cs:907`): a command that
    /// returns lines exited with another code than 0.
    #[error(
        "Exit code {code} returned from process: file name '{docker}', arguments '{arguments}'."
    )]
    Exit {
        code: i32,
        docker: String,
        arguments: String,
    },
    /// `:410-413`.
    #[error("Docker network create failed with exit code {0}")]
    NetworkCreate(i32),
    /// `:219-222`.
    #[error("Docker pull failed with exit code {0}")]
    Pull(i32),
    /// `ArgUtil.NotNullOrEmpty(container.ContainerId)` (`:234`).
    #[error("Value cannot be null. (Parameter 'ContainerId')")]
    NoContainerId,
    /// `:238-241`.
    #[error("Docker start fail with exit code {0}")]
    Start(i32),
    /// `ArgUtil.NotNull(network)` (`:421`): the network was never created.
    #[error("Value cannot be null. (Parameter 'network')")]
    NoNetwork,
    /// The engine named a container `OpenRunner` does not send back to it
    /// (deviation, not runner behaviour).
    #[error(transparent)]
    BadName(#[from] BadName),
    /// The host directories the container mounts could not be made. The
    /// runner writes the .NET exception text; `OpenRunner` writes its own
    /// (deviation, not runner behaviour).
    #[error("{0}")]
    Mount(String),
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

/// What "Initialize containers" needs besides the engine.
pub struct Start<'a> {
    /// The docker path the runner found (`DockerPath`).
    pub docker: &'a str,
    /// The contents of `/proc/1/cgroup`.
    pub cgroup: &'a [u8],
    pub container: &'a JobContainer,
    /// Whether the binds get the `SELinux` relabel option.
    pub selinux: bool,
    /// The value of a bare `-e NAME` from the environment.
    pub lookup: &'a dyn Fn(&str) -> Option<String>,
    /// The wait before the next pull, in milliseconds from 1000 up to but
    /// not including 10000 (`GetRandomBackoff(1 s, 10 s)`).
    pub backoff: &'a mut dyn FnMut() -> u64,
    /// Makes the host directories the job container mounts; it runs after
    /// the pull and before the create, where `MountWellKnownDirectories`
    /// makes `_github_home` and `_github_workflow` (`:230`, `:311`, `:317`).
    pub mount: &'a mut dyn FnMut() -> Result<(), String>,
}

/// "Initialize containers" (`StartContainersAsync`).
///
/// # Errors
///
/// The [`ContainerError`] whose text the runner writes as the step's error.
/// The open group stays open, as the runner leaves it.
pub async fn start(
    daemon: &Daemon,
    start: &mut Start<'_>,
    state: &mut State,
    log: &mut dyn Log,
) -> Result<(), ContainerError> {
    run_start(daemon, start, state, log).await
}

/// "Stop containers" (`StopContainersAsync`).
///
/// # Errors
///
/// [`ContainerError::NoNetwork`] when the network was never created.
pub async fn stop(
    daemon: &Daemon,
    docker: &str,
    container: &JobContainer,
    state: &State,
    log: &mut dyn Log,
) -> Result<(), ContainerError> {
    run_stop(daemon, docker, container, state, log).await
}

/// The docker commands the steps run. [`Daemon`] runs them as the CLI
/// does; the tests script them.
pub(crate) trait Engine {
    async fn version(&self, part: VersionPart) -> Output;
    async fn ps(&self, query: &Ps) -> Output;
    async fn rm(&self, id: &ContainerId) -> Output;
    async fn network_prune(&self, label: &Name) -> Output;
    async fn network_create(&self, label: &Name, network: &Name) -> Output;
    async fn network_rm(&self, network: &Name) -> Output;
    async fn pull(&self, image: &str, stdout: &mut dyn FnMut(&[u8])) -> Output;
    async fn create(
        &self,
        spec: &Create,
        lookup: &dyn Fn(&str) -> Option<String>,
        stderr: &mut dyn FnMut(&[u8]),
    ) -> Output;
    async fn start(&self, id: &ContainerId) -> Output;
    async fn logs(&self, id: &ContainerId, out: &mut dyn FnMut(Stream, &[u8])) -> Output;
    async fn inspect_env(&self, id: &ContainerId) -> Output;
}

impl Engine for Daemon {
    async fn version(&self, part: VersionPart) -> Output {
        command::version(self, part).await
    }
    async fn ps(&self, query: &Ps) -> Output {
        command::ps(self, query).await
    }
    async fn rm(&self, id: &ContainerId) -> Output {
        command::rm(self, id).await
    }
    async fn network_prune(&self, label: &Name) -> Output {
        command::network_prune(self, label).await
    }
    async fn network_create(&self, label: &Name, network: &Name) -> Output {
        command::network_create(self, label, network).await
    }
    async fn network_rm(&self, network: &Name) -> Output {
        command::network_rm(self, network).await
    }
    async fn pull(&self, image: &str, stdout: &mut dyn FnMut(&[u8])) -> Output {
        command::pull(self, image, stdout).await
    }
    async fn create(
        &self,
        spec: &Create,
        lookup: &dyn Fn(&str) -> Option<String>,
        stderr: &mut dyn FnMut(&[u8]),
    ) -> Output {
        command::create(self, spec, lookup, stderr).await
    }
    async fn start(&self, id: &ContainerId) -> Output {
        command::start(self, id).await
    }
    async fn logs(&self, id: &ContainerId, out: &mut dyn FnMut(Stream, &[u8])) -> Output {
        command::logs(self, id, out).await
    }
    async fn inspect_env(&self, id: &ContainerId) -> Output {
        command::inspect_env(self, id).await
    }
}

/// The engine, the docker path and the log of one step.
struct Docker<'a, E> {
    engine: &'a E,
    path: &'a str,
    log: &'a mut dyn Log,
}

impl<E: Engine> Docker<'_, E> {
    /// Writes the `##[command]` line of `arguments`.
    fn announce(&mut self, arguments: &str) {
        self.log.command(&format!("{} {arguments}", self.path));
    }

    /// The end of a command that returns its exit code: every line of both
    /// streams.
    fn code(&mut self, output: &Output) -> i32 {
        for line in lines(&output.stdout).iter().chain(&lines(&output.stderr)) {
            self.log.output(line);
        }
        output.code
    }

    /// The end of a command that returns lines: the lines that are not
    /// empty, and an exception for an exit code other than 0.
    fn listed(&mut self, output: &Output, arguments: &str) -> Result<Vec<String>, ContainerError> {
        let stdout = kept(&output.stdout);
        for line in stdout.iter().chain(&kept(&output.stderr)) {
            self.log.output(line);
        }
        if output.code == 0 {
            Ok(stdout)
        } else {
            Err(ContainerError::Exit {
                code: output.code,
                docker: self.path.to_owned(),
                arguments: arguments.to_owned(),
            })
        }
    }

    async fn ps(&mut self, query: &Ps) -> Result<Vec<String>, ContainerError> {
        let arguments = args::ps(query);
        self.announce(&arguments);
        let output = self.engine.ps(query).await;
        self.listed(&output, &arguments)
    }

    async fn rm(&mut self, id: &ContainerId) -> i32 {
        self.announce(&format!("rm --force {id}"));
        let output = self.engine.rm(id).await;
        self.code(&output)
    }

    async fn logs(&mut self, id: &ContainerId) -> i32 {
        self.announce(&format!("logs --details {id}"));
        let (mut stdout, mut stderr) = (LineReader::default(), LineReader::default());
        let mut parts: Vec<String> = Vec::new();
        let output = {
            let log = &mut *self.log;
            let mut write = |stream: Stream, bytes: &[u8]| {
                let reader = match stream {
                    Stream::Stdout => &mut stdout,
                    Stream::Stderr => &mut stderr,
                };
                reader.read(bytes, &mut parts);
                for line in parts.drain(..) {
                    log.output(&line);
                }
            };
            self.engine.logs(id, &mut write).await
        };
        stdout.finish(&mut parts);
        stderr.finish(&mut parts);
        for line in parts {
            self.log.output(&line);
        }
        self.code(&output)
    }
}

/// The lines `StreamReader.ReadLine` gives for `bytes`.
fn lines(bytes: &[u8]) -> Vec<String> {
    let mut reader = LineReader::default();
    let mut lines = Vec::new();
    reader.read(bytes, &mut lines);
    reader.finish(&mut lines);
    lines
}

/// The lines of `bytes` that are not empty.
fn kept(bytes: &[u8]) -> Vec<String> {
    let mut lines = lines(bytes);
    lines.retain(|line| !line.is_empty());
    lines
}

/// Writes the lines a streamed output completes as they come.
struct Streamed<'a> {
    reader: LineReader,
    log: &'a mut dyn Log,
    parts: Vec<String>,
}

impl<'a> Streamed<'a> {
    fn new(log: &'a mut dyn Log) -> Self {
        Self {
            reader: LineReader::default(),
            log,
            parts: Vec::new(),
        }
    }

    /// Writes every line `bytes` completes; `keep_empty` is false for a
    /// command that returns lines.
    fn write(&mut self, bytes: &[u8], keep_empty: bool) {
        self.reader.read(bytes, &mut self.parts);
        for line in self.parts.drain(..) {
            if keep_empty || !line.is_empty() {
                self.log.output(&line);
            }
        }
    }

    /// Writes the line the end of the stream completes, which is never empty.
    fn finish(mut self) {
        self.reader.finish(&mut self.parts);
        for line in self.parts {
            self.log.output(&line);
        }
    }
}

pub(crate) async fn run_start<E: Engine>(
    engine: &E,
    start: &mut Start<'_>,
    state: &mut State,
    log: &mut dyn Log,
) -> Result<(), ContainerError> {
    let mut docker = Docker {
        engine,
        path: start.docker,
        log,
    };
    assert_compatible(&mut docker, start.cgroup).await?;
    let container = start.container;
    let label = Name::new(&container.label)?;
    clean_up(&mut docker, &label).await?;
    docker.log.output("##[group]Create local container network");
    let network = Name::new(&container.network)?;
    docker.announce(&format!("network create --label {label} {network}"));
    let output = engine.network_create(&label, &network).await;
    let code = docker.code(&output);
    if code != 0 {
        return Err(ContainerError::NetworkCreate(code));
    }
    docker.log.output("##[endgroup]");
    state.network = Some(network);
    start_container(&mut docker, start, state).await?;
    docker
        .log
        .output("##[group]Waiting for all services to be ready");
    docker.log.output("##[endgroup]");
    Ok(())
}

/// `AssertCompatibleOS` (`:550-603`).
async fn assert_compatible<E: Engine>(
    docker: &mut Docker<'_, E>,
    cgroup: &[u8],
) -> Result<(), ContainerError> {
    if engine::runs_in_container(cgroup) {
        return Err(ContainerError::InContainer);
    }
    docker.log.output("##[group]Checking docker version");
    let server = version(docker, VersionPart::Server).await?;
    let server = engine::server_line(&server)?.to_owned();
    docker.log.output(&engine::daemon_line(&server));
    let client = version(docker, VersionPart::Client).await?;
    docker
        .log
        .output(&engine::client_line(client.first().map(String::as_str)));
    docker.log.output("##[endgroup]");
    engine::check_version(&server, docker.path)?;
    Ok(())
}

async fn version<E: Engine>(
    docker: &mut Docker<'_, E>,
    part: VersionPart,
) -> Result<Vec<String>, ContainerError> {
    let arguments = args::version(part);
    docker.announce(&arguments);
    let output = docker.engine.version(part).await;
    docker.listed(&output, &arguments)
}

/// The containers and networks earlier jobs of the registration left
/// (`:73-90`).
async fn clean_up<E: Engine>(
    docker: &mut Docker<'_, E>,
    label: &Name,
) -> Result<(), ContainerError> {
    docker
        .log
        .output("##[group]Clean up resources from previous jobs");
    let stale = docker.ps(&Ps::label(&label.to_string())?).await?;
    for id in stale {
        let code = docker.rm(&ContainerId::new(&id)?).await;
        if code != 0 {
            docker.log.warning(&format!(
                "Delete stale containers failed, docker rm fail with exit code {code} for container {id}"
            ));
        }
    }
    docker.announce(&format!("network prune --force --filter \"label={label}\""));
    let output = docker.engine.network_prune(label).await;
    let code = docker.code(&output);
    if code != 0 {
        docker.log.warning(&format!(
            "Delete stale container networks failed, docker network prune fail with exit code {code}"
        ));
    }
    docker.log.output("##[endgroup]");
    Ok(())
}

/// `StartContainerAsync` for the job container (`:166-291`).
async fn start_container<E: Engine>(
    docker: &mut Docker<'_, E>,
    start: &mut Start<'_>,
    state: &mut State,
) -> Result<(), ContainerError> {
    docker.log.output("##[group]Starting job container");
    pull(docker, &start.container.image, start.backoff).await?;
    (start.mount)().map_err(ContainerError::Mount)?;
    let id = create(docker, start).await?;
    state.id = Some(id.clone());
    docker.announce(&format!("start {id}"));
    let output = docker.engine.start(&id).await;
    let code = docker.code(&output);
    if code != 0 {
        return Err(ContainerError::Start(code));
    }
    check_running(docker, &id).await;
    let arguments =
        format!("inspect --format \"{{{{range .Config.Env}}}}{{{{println .}}}}{{{{end}}}}\" {id}");
    docker.announce(&arguments);
    let output = docker.engine.inspect_env(&id).await;
    let env = docker.listed(&output, &arguments)?;
    state.path = Some(engine::path_from_env(&env).to_owned());
    docker.log.output("##[endgroup]");
    Ok(())
}

/// The pull with its retries (`:196-223`).
async fn pull<E: Engine>(
    docker: &mut Docker<'_, E>,
    image: &str,
    backoff: &mut dyn FnMut() -> u64,
) -> Result<(), ContainerError> {
    let mut tries = 0;
    loop {
        let code = pull_once(docker, image).await;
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

/// `TimeSpan.TotalSeconds` of `ms` milliseconds as .NET writes a double:
/// the shortest text that reads back as the same value. For a whole number
/// of milliseconds that is the exact decimal with its trailing zeros cut, so
/// it is built from integers. The runner writes it with the host's culture;
/// `OpenRunner` always writes a `.` (deviation, not runner behaviour).
fn total_seconds(ms: u64) -> String {
    let (whole, fraction) = (ms / 1000, ms % 1000);
    if fraction == 0 {
        return whole.to_string();
    }
    let digits = format!("{fraction:03}");
    format!("{whole}.{}", digits.trim_end_matches('0'))
}

async fn pull_once<E: Engine>(docker: &mut Docker<'_, E>, image: &str) -> i32 {
    docker.announce(&args::trimmed(&format!("pull {image}")));
    let mut stdout = Streamed::new(&mut *docker.log);
    let output = docker
        .engine
        .pull(image, &mut |bytes| stdout.write(bytes, true))
        .await;
    stdout.finish();
    docker.code(&output)
}

/// `DockerCreate` and the id check after it (`:231-234`).
async fn create<E: Engine>(
    docker: &mut Docker<'_, E>,
    start: &Start<'_>,
) -> Result<ContainerId, ContainerError> {
    let arguments = args::trimmed(&format!(
        "create {}",
        create_arguments(start.container, start.selinux)
    ));
    docker.announce(&arguments);
    let spec = Create::job(start.container, start.selinux);
    let mut stderr = Streamed::new(&mut *docker.log);
    let output = docker
        .engine
        .create(&spec, start.lookup, &mut |bytes| stderr.write(bytes, false))
        .await;
    stderr.finish();
    let lines = docker.listed(&output, &arguments)?;
    let first = lines.first().ok_or(ContainerError::NoContainerId)?;
    Ok(ContainerId::new(first)?)
}

/// The best effort check that the container runs (`:243-265`). A failed
/// listing ends the check without a warning, as the runner's catch does.
async fn check_running<E: Engine>(docker: &mut Docker<'_, E>, id: &ContainerId) {
    let Ok(running) = docker.ps(&Ps::Running(id.clone())).await else {
        return;
    };
    let up = running
        .first()
        .is_some_and(|line| line.starts_with(&id.to_string()));
    if up {
        return;
    }
    if docker.ps(&Ps::Any(id.clone())).await.is_err() {
        return;
    }
    let code = docker.logs(id).await;
    if code != 0 {
        docker
            .log
            .warning(&format!("Docker logs fail with exit code {code}"));
    }
    docker
        .log
        .warning(&format!("Docker container {id} is not in running state."));
}

pub(crate) async fn run_stop<E: Engine>(
    engine: &E,
    path: &str,
    container: &JobContainer,
    state: &State,
    log: &mut dyn Log,
) -> Result<(), ContainerError> {
    let mut docker = Docker { engine, path, log };
    if let Some(id) = &state.id {
        docker
            .log
            .output(&format!("Stop and remove container: {}", container.name));
        let code = docker.rm(id).await;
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
    docker.announce(&format!("network rm {network}"));
    let output = engine.network_rm(network).await;
    let code = docker.code(&output);
    if code != 0 {
        docker
            .log
            .warning(&format!("Docker network rm failed with exit code {code}"));
    }
    Ok(())
}

#[cfg(test)]
#[path = "containers_tests.rs"]
mod tests;
