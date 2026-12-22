//! The process: the command line, the environment and the command.

use std::cell::RefCell;
use std::ffi::OsString;
use std::io;
use std::net::SocketAddr;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use openrunner_protocol::github::Api;
use openrunner_protocol::http::{self, HttpError};
use openrunner_protocol::proxy::Proxies;
use openrunner_protocol::retry::random_millis;
use openrunner_protocol::vss;
use openrunner_worker::cache::CacheManager;
use openrunner_worker::process::Waits;
use tokio::net::TcpListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;
use tokio::task::LocalSet;

use crate::cli::{self, CommandLine, NotText};
use crate::command::{CommandSettings, Terminal};
use crate::config::{Config, ConfigError};
use crate::configure::{Configure, ConfigureError};
use crate::crash_cleanup;
use crate::followed::Followed;
use crate::history::History;
use crate::host::{self, HostError};
use crate::listener::{Host, Identity};
use crate::metrics::{self, Metrics};
use crate::registration::RegistrationError;
use crate::registrations::{Registrations, StoreError};
use crate::reload::{FileState, ReloadError, Reloader};
use crate::remove::{Remove, RemoveError};
use crate::restart::Installed;
use crate::roster::{Changes, Service, serve_all};
use crate::serve::{Exit, Served, Signals};
use crate::setup::{CurrentSettings, JobSettings};
use crate::{jit, job, reload, update};

/// The directory under the data directory where each job writes its log
/// blocks until they are uploaded.
const PAGES: &str = "pages";
/// `<data_dir>/history`: the logs and records of the jobs.
const HISTORY: &str = "history";
/// `<data_dir>/work`: the work directory of each registration is under it.
const WORK: &str = "work";
/// `<data_dir>/externals`, the `externals` directory.
const EXTERNALS: &str = "externals";
/// `<data_dir>/cache/actions` and `<data_dir>/cache/tools`.
const CACHE: &str = "cache";
const CACHE_ACTIONS: &str = "actions";
const CACHE_TOOLS: &str = "tools";

/// The wait between two looks for jobs over the limits of the history.
const PRUNE_INTERVAL: Duration = Duration::from_hours(24);

/// The exit code of a process that ends with an error.
pub const TERMINATED_ERROR: u8 = 1;

/// The wait before a failed pull is tried again, in milliseconds: a random
/// wait of 1 to 10 s.
const PULL_BACKOFF_MS: Range<u64> = 1_000..10_000;

/// The prefixes of the environment values `OpenRunner` reads.
const READ_PREFIXES: [&str; 2] = ["ACTIONS_RUNNER_INPUT_", "OPENRUNNER_"];

/// The proxy variables `OpenRunner` reads, in either case.
const PROXY_VARIABLES: [&str; 3] = ["https_proxy", "http_proxy", "no_proxy"];

/// The request setting and hook variables `OpenRunner` reads, by their exact names.
const HTTP_VARIABLES: [&str; 5] = [
    http::RETRY_VARIABLE,
    http::TIMEOUT_VARIABLE,
    "ACTIONS_RUNNER_HOOK_JOB_STARTED",
    "ACTIONS_RUNNER_HOOK_JOB_COMPLETED",
    "ACTIONS_RUNNER_FORCE_INTERNAL_NODE_VERSION",
];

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
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Registration(#[from] RegistrationError),
    #[error(transparent)]
    Update(#[from] update::UpdateError),
    #[error(transparent)]
    Reload(#[from] ReloadError),
    #[error("cannot restart with {link}: {source}")]
    Restart {
        link: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// Runs the command `words` names with `terminal`; returns the exit code.
///
/// # Errors
///
/// Fails on input that is not UTF-8 text, a bad `config_path` or
/// environment value, and when the command fails.
pub fn run<T: Terminal + 'static>(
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
    if line.has_flag("version") && !line.has_command(cli::UPDATE) {
        terminal.write(&format!("{}\n", env!("CARGO_PKG_VERSION")))?;
        return Ok(0);
    }
    dispatch(line, env, config_path, terminal)
}

/// Reports unknown input, then runs the command.
fn dispatch<T: Terminal + 'static>(
    line: CommandLine,
    env: Vec<(String, String)>,
    config_path: &Path,
    mut terminal: T,
) -> Result<u8, AppError> {
    let unknown = line.unknown();
    if !unknown.is_empty() {
        terminal.write_error(&cli::unknown_message(&line, &unknown))?;
    }
    // configure is tested before remove.
    if line.has_command(cli::CONFIGURE) {
        return configure(line, env, config_path, terminal);
    }
    if line.has_command(cli::REMOVE) {
        return remove(line, env, config_path, terminal);
    }
    if line.has_command(cli::UPDATE) {
        return run_update(&line, &env, config_path, terminal);
    }
    if line.has_command(cli::RUN) {
        let command = CommandSettings::new(line.args, line.flags, env.clone(), terminal);
        let jit_config = command.get_jit_config();
        return run_registrations(
            jit_config.as_deref(),
            &env,
            config_path,
            command.into_terminal(),
        );
    }
    if line.has_command(cli::RELOAD) {
        return request_reload(&env, config_path, terminal);
    }
    terminal.write(cli::USAGE)?;
    Ok(TERMINATED_ERROR)
}

/// `reload`: asks the process that serves the data directory; the exit code
/// tells whether the settings were reloaded.
fn request_reload<T: Terminal>(
    env: &[(String, String)],
    config_path: &Path,
    mut terminal: T,
) -> Result<u8, AppError> {
    let config = load_config(config_path, env)?;
    let request = reload::request(&config.data_dir, &mut terminal);
    let reloaded = runtime()?.block_on(request)?;
    Ok(if reloaded { 0 } else { TERMINATED_ERROR })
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
    let prefixed = READ_PREFIXES.iter().any(|prefix| {
        name.get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    });
    prefixed
        || HTTP_VARIABLES.contains(&name)
        || PROXY_VARIABLES
            .iter()
            .any(|proxy| name.eq_ignore_ascii_case(proxy))
}

/// The value of `name` in `env`; the name matches with case.
pub(crate) fn lookup(env: &[(String, String)], name: &str) -> Option<String> {
    env.iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
}

fn load_config(config_path: &Path, env: &[(String, String)]) -> Result<Config, ConfigError> {
    Config::load(config_path, false, &|name: &str| lookup(env, name))
}

/// The client with the proxy and the request settings
/// of the environment, and the retry policy of its VSS connections. Each
/// proxy variable that cannot be used is written by name.
fn client<T: Terminal>(
    env: &[(String, String)],
    terminal: &mut T,
) -> Result<(reqwest::Client, vss::Policy), AppError> {
    let proxies = proxies(env, terminal)?;
    Ok(client_with(env, &proxies)?)
}

/// The proxies of the environment; each variable that cannot be used is
/// written by name.
fn proxies<T: Terminal>(env: &[(String, String)], terminal: &mut T) -> io::Result<Proxies> {
    let (proxies, unusable) = Proxies::from_env(&|name| lookup(env, name));
    for variable in unusable {
        terminal.write_error(&variable.to_string())?;
    }
    Ok(proxies)
}

/// [`client`] through `proxies`.
fn client_with(
    env: &[(String, String)],
    proxies: &Proxies,
) -> Result<(reqwest::Client, vss::Policy), HttpError> {
    let settings = http::Settings::from_env(&|name| lookup(env, name));
    let client = http::client(proxies, &settings)?;
    Ok((client, vss::Policy::connection(settings.max_retries)))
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
    mut terminal: T,
) -> Result<u8, AppError> {
    let config = load_config(config_path, &env)?;
    let (client, policy) = client(&env, &mut terminal)?;
    let remove = Remove {
        command: CommandSettings::new(line.args, line.flags, env, terminal),
        api: Api::github(),
        client,
        store: Registrations::new(&config.data_dir),
        policy,
        pause: |wait| wait,
    };
    runtime()?.block_on(remove.run())?;
    Ok(0)
}

fn configure<T: Terminal>(
    line: CommandLine,
    env: Vec<(String, String)>,
    config_path: &Path,
    mut terminal: T,
) -> Result<u8, AppError> {
    let config = load_config(config_path, &env)?;
    let host = host::detect(&config)?;
    let (client, policy) = client(&env, &mut terminal)?;
    let command = CommandSettings::new(line.args, line.flags, env, terminal);
    let configure = Configure {
        registration: command.get_registration(),
        command,
        api: Api::github(),
        client,
        store: Registrations::new(&config.data_dir),
        host,
        policy,
        pause: |wait| wait,
    };
    runtime()?.block_on(configure.run())?;
    Ok(0)
}

fn run_update<T: Terminal>(
    line: &CommandLine,
    env: &[(String, String)],
    config_path: &Path,
    mut terminal: T,
) -> Result<u8, AppError> {
    let config = load_config(config_path, env)?;
    let options = update::options_from_cli(
        line,
        &config,
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
    )?;
    let proxies = proxies(env, &mut terminal)?;
    let settings = http::Settings::from_env(&|name| lookup(env, name));
    let client = http::download_client(&proxies, &settings, update::MAX_REDIRECTS)?;
    runtime()?.block_on(update::run(&client, &options, &mut terminal))?;
    Ok(0)
}

/// `run`: serves every registration until each one ends or a stop signal
/// comes, and waits for one while there is none. A new binary behind the
/// link of this process drains the registrations, and the process then runs
/// that binary. A JIT config is served once, so its process is not restarted
/// and follows neither the config file nor the registrations.
fn run_registrations<T: Terminal + 'static>(
    jit_config: Option<&str>,
    env: &[(String, String)],
    config_path: &Path,
    mut terminal: T,
) -> Result<u8, AppError> {
    // Before the read, so that a change during the start is seen later.
    let config_file = FileState::of(config_path);
    let config = load_config(config_path, env)?;
    let installed = watched_binary(jit_config, &config);
    let store = Registrations::new(&config.data_dir);
    let (followed, changes) = follow(jit_config, &store)?;
    let served = match to_serve(jit_config, &store)? {
        Ok(served) => served,
        Err(refused) => {
            terminal.write_error(&refused.to_string())?;
            return Ok(TERMINATED_ERROR);
        }
    };
    let proxies = proxies(env, &mut terminal)?;
    let (client, policy) = client_with(env, &proxies)?;
    let host = runner_host(&config, env, &proxies, policy)?;
    let terminal = Rc::new(RefCell::new(terminal));
    let metrics_listen = config.metrics_listen;
    let jobs = host.jobs.clone();
    let watched = Watched {
        installed: installed.as_ref(),
        reloader: followed
            .map(|followed| Reloader::new(config_path, config_file, config, jobs, followed)),
        changes,
    };
    let exit = serve_until_stopped(
        served,
        &client,
        policy,
        &host,
        metrics_listen,
        watched,
        &terminal,
    )?;
    after_serving(installed.as_ref(), exit, &terminal)
}

/// Runs the installed binary when the drain ended the serving, else gives
/// the exit code.
fn after_serving<T: Terminal>(
    installed: Option<&Installed>,
    exit: Exit,
    terminal: &Rc<RefCell<T>>,
) -> Result<u8, AppError> {
    match installed {
        Some(installed) if exit.drained => restart(installed, terminal),
        _ => Ok(exit.code),
    }
}

/// What a serving process follows beside the messages of its registrations.
struct Watched<'a> {
    installed: Option<&'a Installed>,
    reloader: Option<Reloader>,
    changes: Option<Changes>,
}

/// Follows the registrations of `store`; a JIT config leaves the store
/// alone.
fn follow(
    jit_config: Option<&str>,
    store: &Registrations,
) -> Result<(Option<Followed>, Option<Changes>), StoreError> {
    if jit_config.is_some() {
        return Ok((None, None));
    }
    Followed::new(store).map(|(followed, changes)| (Some(followed), Some(changes)))
}

/// The binary whose replacement restarts this process; none for a JIT
/// config, which only this process holds.
fn watched_binary(jit_config: Option<&str>, config: &Config) -> Option<Installed> {
    match jit_config {
        Some(_) => None,
        None => Installed::running(&config.bin_link),
    }
}

/// Replaces this process with the installed binary; returns only when that
/// fails.
fn restart<T: Terminal>(installed: &Installed, terminal: &Rc<RefCell<T>>) -> Result<u8, AppError> {
    terminal
        .borrow_mut()
        .write("No job runs any more. Restarting on the new version.\n")?;
    Err(AppError::Restart {
        link: installed.link().to_path_buf(),
        source: installed.restart(),
    })
}

/// What every listener reports about this host, and what its jobs share:
/// the jobs' results calls retry as `policy` says, and their masker starts
/// with the proxy passwords. Their containers take the image, the work and
/// externals directories of `config`, and the docker path is looked up in
/// the `PATH` of `env`.
fn runner_host(
    config: &Config,
    env: &[(String, String)],
    proxies: &Proxies,
    policy: vss::Policy,
) -> Result<Host, AppError> {
    let detected = host::detect(config)?;
    let identity = Identity {
        owner_name: format!("{} (PID: {})", detected.default_name, std::process::id()),
        version: detected.version,
        os_description: detected.os_description,
        os: detected.os,
        architecture: detected.architecture,
    };
    let jobs = JobSettings {
        pages: config.data_dir.join(PAGES),
        feed_client: http::upgrade_client(proxies)?,
        host_secrets: proxies.passwords().into_iter().map(str::to_owned).collect(),
        policy,
        pause: |wait| wait,
        renew_interval: job::RENEW_INTERVAL,
        clock: SystemTime::now,
        machine_name: detected.default_name,
        image: config.default_image.clone(),
        env: env.to_vec(),
        cwd: current_dir()?,
        work: config.data_dir.join(WORK),
        externals: config.data_dir.join(EXTERNALS),
        proxies: proxies.clone(),
        docker_waits: Waits::default(),
        cgroup: PathBuf::from("/proc/1/cgroup"),
        selinux_enforce: PathBuf::from("/sys/fs/selinux/enforce"),
        backoff: || random_millis(PULL_BACKOFF_MS),
        cancel_timeout: openrunner_protocol::job_cancel::kill_after,
        step_timeout_unit: Duration::from_secs(60),
        fork_pull_requests_disabled: config.fork_pull_requests_disabled.clone(),
        cache: CacheManager::new(
            config.data_dir.join(CACHE).join(CACHE_ACTIONS),
            config.data_dir.join(CACHE).join(CACHE_TOOLS),
            config.cache_max_size,
        ),
        node_locks: openrunner_worker::node::NodeLocks::default(),
        registration_limits: config.registration_limits.clone(),
        execution_mode: config.execution_mode,
        registration_execution_modes: config.registration_execution_modes.clone(),
        metrics: Rc::new(Metrics::new()),
        history: History::new(config.data_dir.join(HISTORY), config.history, false),
    };
    Ok(Host {
        identity,
        jobs: CurrentSettings::new(jobs),
    })
}

/// The current directory, which a relative `PATH` part starts from.
fn current_dir() -> io::Result<String> {
    std::env::current_dir()?
        .into_os_string()
        .into_string()
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "the current directory is not UTF-8 text",
            )
        })
}

/// Serves until every registration ends, or until a stop signal comes and
/// every registration has closed its session. A replaced installed binary
/// starts the drain, and changed settings and registrations are reloaded.
fn serve_until_stopped<T: Terminal + 'static>(
    served: Vec<Served>,
    client: &reqwest::Client,
    policy: vss::Policy,
    host: &Host,
    metrics_listen: Option<SocketAddr>,
    watched: Watched<'_>,
    terminal: &Rc<RefCell<T>>,
) -> Result<Exit, AppError> {
    runtime()?.block_on(async {
        let jobs = host.jobs.get();
        let cleanup = crash_cleanup::run(&served, &jobs, terminal).await?;
        let metrics = Rc::clone(&jobs.metrics);
        metrics.add_crash_cleanups(cleanup.cleaned_items());
        let metrics_listener = match metrics_listen {
            Some(addr) => Some(TcpListener::bind(addr).await?),
            None => None,
        };
        let (stop, shutdown) = watch::channel(false);
        let (start_drain, drain) = watch::channel(false);
        let service = Service {
            client: client.clone(),
            policy,
            host: host.clone(),
            terminal: Rc::clone(terminal),
            signals: Signals::new(shutdown.clone(), drain),
            pause: |wait| wait,
        };
        let serving = Box::pin(serve_all(service, served, watched.changes));
        // A process without a reloader does not own the data directory: the
        // jobs of another process may run in the history.
        let history = watched.reloader.as_ref().map(|_| &jobs.history);
        let watching = Box::pin(async {
            tokio::try_join!(
                drain_when_replaced(watched.installed, &start_drain, terminal),
                follow_settings(watched.reloader, terminal),
                prune_history(history, jobs.clock, terminal),
            )
            .map(|_| ())
        });
        let exit = run_serving_and_metrics(
            serving_to_the_end(serving, watching),
            stop_signal(terminal),
            metrics_listener,
            metrics,
            &stop,
            &shutdown,
        )
        .await??;
        Ok(exit)
    })
}

/// Starts the drain once another binary is behind the link of this process;
/// without `installed` it never does.
async fn drain_when_replaced<T: Terminal>(
    installed: Option<&Installed>,
    start_drain: &watch::Sender<bool>,
    terminal: &Rc<RefCell<T>>,
) -> io::Result<()> {
    let Some(installed) = installed else {
        return std::future::pending().await;
    };
    installed.replaced().await;
    start_drain.send_replace(true);
    terminal.borrow_mut().write(
        "A new version is installed. No new job is taken; the restart waits for the running jobs.\n",
    )
}

/// Reloads the settings and the registrations while the process serves;
/// without `reloader` it never does.
async fn follow_settings<T: Terminal>(
    reloader: Option<Reloader>,
    terminal: &Rc<RefCell<T>>,
) -> io::Result<()> {
    match reloader {
        Some(reloader) => reloader.run(terminal).await,
        None => std::future::pending().await,
    }
}

/// Removes the jobs over the limits of `history` now and then every
/// [`PRUNE_INTERVAL`], also while no job is recorded; without `history` it
/// never does.
async fn prune_history<T: Terminal>(
    history: Option<&History>,
    clock: fn() -> SystemTime,
    terminal: &Rc<RefCell<T>>,
) -> io::Result<()> {
    let Some(history) = history else {
        return std::future::pending().await;
    };
    loop {
        for failure in history.prune(clock()).await {
            terminal
                .borrow_mut()
                .write_error(&job::history_failure(&failure))?;
        }
        tokio::time::sleep(PRUNE_INTERVAL).await;
    }
}

/// The end of `serving`, with `watching` run beside it. A failure of
/// `watching` cuts no job: it is returned after the serving has ended.
async fn serving_to_the_end<F, D>(serving: F, watching: D) -> io::Result<Exit>
where
    F: std::future::Future<Output = Exit>,
    D: std::future::Future<Output = io::Result<()>>,
{
    tokio::pin!(serving);
    tokio::select! {
        exit = &mut serving => Ok(exit),
        watched = watching => {
            let exit = serving.await;
            watched.map(|()| exit)
        }
    }
}

async fn run_serving_and_metrics<F, S>(
    serving: F,
    stop_sig: S,
    metrics_listener: Option<TcpListener>,
    metrics: Rc<Metrics>,
    stop: &watch::Sender<bool>,
    shutdown: &watch::Receiver<bool>,
) -> Result<F::Output, AppError>
where
    F: std::future::Future,
    S: std::future::Future<Output = io::Result<()>>,
{
    let run_serve = async {
        let code = serving.await;
        stop.send_replace(true);
        code
    };
    let metrics_task = async {
        if let Some(listener) = metrics_listener {
            let local = LocalSet::new();
            local
                .run_until(metrics::serve(listener, metrics, shutdown.clone()))
                .await;
        }
    };
    let run_both = async {
        let (code, ()) = tokio::join!(run_serve, metrics_task);
        code
    };
    tokio::pin!(run_both);
    tokio::select! {
        code = &mut run_both => return Ok(code),
        signal = stop_sig => signal?,
    }
    stop.send_replace(true);
    Ok(run_both.await)
}

/// The registration of `--jitconfig` alone, else every registration of the
/// store. A JIT config is served from memory and the store is left alone.
/// A JIT config that cannot be read is the inner error, which the process
/// reports and exits on.
fn to_serve(
    jit_config: Option<&str>,
    store: &Registrations,
) -> Result<Result<Vec<Served>, RegistrationError>, AppError> {
    let Some(value) = jit_config else {
        return Ok(Ok(load_registrations(store)?));
    };
    Ok(jit::decode_with_store(value).map(|(registration, store)| {
        vec![Served {
            name: registration.settings.agent_name.clone(),
            registration: Ok(registration),
            store,
        }]
    }))
}

/// Every registration of the store, in name order.
fn load_registrations(store: &Registrations) -> Result<Vec<Served>, StoreError> {
    let names = store.names()?;
    Ok(names
        .into_iter()
        .map(|name| Served::load(store, name))
        .collect())
}

/// Waits for SIGINT or SIGTERM. Ctrl-C also writes a line.
async fn stop_signal<T: Terminal>(terminal: &Rc<RefCell<T>>) -> io::Result<()> {
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        _ = interrupt.recv() => terminal.borrow_mut().write("Exiting...\n"),
        _ = terminate.recv() => Ok(()),
    }
}

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
