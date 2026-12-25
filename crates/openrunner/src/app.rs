//! The process: the command line, the environment and the command.

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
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
use openrunner_worker::env_names::EnvNames;
use openrunner_worker::process::Waits;
use tokio::net::TcpListener;
#[cfg(unix)]
use tokio::signal::unix::{SignalKind, signal};
#[cfg(windows)]
use tokio::signal::windows::{ctrl_break, ctrl_c};
use tokio::sync::{mpsc, watch};
use tokio::task::LocalSet;

use crate::access::Access;
use crate::app_sync::{AppSync, Live, Marks, Pace, Source};
use crate::auto_update::AutoUpdate;
use crate::cache_server::{CacheServer, CacheServing};
use crate::cli::{self, CommandLine, NotText};
use crate::command::{CommandSettings, Terminal};
use crate::config::{Config, ConfigError, LogFormat, LogLevel};
use crate::configure::{Configure, ConfigureError};
use crate::crash_cleanup;
use crate::doctor::{self, Doctor};
use crate::followed::Followed;
use crate::gate::Gate;
use crate::github_app::AppStore;
use crate::history::History;
use crate::host::{self, HostError};
use crate::job_images::JobImages;
use crate::list::{self, ListError};
use crate::listener::{Host, Identity};
use crate::manage::Manager;
use crate::metrics::{self, Metrics};
#[cfg(unix)]
use crate::open_files;
use crate::operation::{END_LIMIT, GitHub, Operations, Worker, operations};
use crate::password::{self, PasswordError};
use crate::registration::{self, RegistrationError};
use crate::registrations::{Registrations, StoreError};
use crate::reload::{FileState, InUse, Reloader, Request, RequestError};
use crate::remove::{Remove, RemoveError};
use crate::restart::{Installed, Restarter, StartCheck};
use crate::roster::{self, Changes, Service, serve_all};
use crate::serve::{Exit, Served, Signals, turned};
use crate::service_log::ServiceLog;
use crate::settings::SettingsStore;
use crate::settings_command::{self, SetError};
use crate::setup::{CurrentSettings, JobSettings};
use crate::updates::{Download, Looks, Updates};
use crate::{app_listen, jit, job, job_images, mcp, reload, token, update, web};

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
/// `<data_dir>/actions-cache`: the entries of the local cache server.
const ACTIONS_CACHE: &str = "actions-cache";

/// The file that tells whether `SELinux` enforces.
const SELINUX_ENFORCE: &str = "/sys/fs/selinux/enforce";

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

/// The request setting, server and hook variables `OpenRunner` reads, by their exact names.
const HTTP_VARIABLES: [&str; 6] = [
    http::RETRY_VARIABLE,
    http::TIMEOUT_VARIABLE,
    registration::FORCE_GHES,
    registration::FORCE_HOSTED,
    "ACTIONS_RUNNER_HOOK_JOB_STARTED",
    "ACTIONS_RUNNER_HOOK_JOB_COMPLETED",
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
    Request(#[from] RequestError),
    #[error(transparent)]
    List(#[from] ListError),
    #[error(transparent)]
    Set(#[from] SetError),
    #[error(transparent)]
    Password(#[from] PasswordError),
    #[error("cannot listen on {address} of {key}: {source}")]
    Listen {
        key: &'static str,
        address: SocketAddr,
        #[source]
        source: io::Error,
    },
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
    report_unknown(&line, &mut terminal)?;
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
    if line.has_command(cli::APP) && line.has_command(cli::CONNECT) {
        return connect_app(&env, config_path, terminal);
    }
    inspect(&line, &env, config_path, terminal)
}

/// Runs the commands that look at this installation or ask its service.
fn inspect<T: Terminal>(
    line: &CommandLine,
    env: &[(String, String)],
    config_path: &Path,
    mut terminal: T,
) -> Result<u8, AppError> {
    if line.has_command(cli::RELOAD) {
        return ask_service(Request::Reload, env, config_path, terminal);
    }
    if line.has_command(cli::STATUS) {
        return ask_service(Request::Status, env, config_path, terminal);
    }
    if line.has_command(cli::LIST) {
        let config = load_config(config_path, env)?;
        return Ok(exit_code(list::list(&config, &mut terminal)?));
    }
    if line.has_command(cli::DOCTOR) {
        return diagnose(env, config_path, terminal);
    }
    if line.has_command(cli::SETTINGS) || line.has_command(cli::SET) {
        return use_settings(line, env, config_path, terminal);
    }
    make_secret(line, terminal)
}

/// `app connect`: the exit code tells whether the server has its App now.
fn connect_app<T: Terminal>(
    env: &[(String, String)],
    config_path: &Path,
    mut terminal: T,
) -> Result<u8, AppError> {
    let config = load_config(config_path, env)?;
    let machine = host::detect(&config)?.default_name;
    let (_, client, _) = client(env, &mut terminal)?;
    let apps = AppStore::new(&config.data_dir);
    let api = Api::github();
    let connect = app_listen::connect(&api, &client, &apps, &machine, &mut terminal);
    let connected = runtime()?.block_on(LocalSet::new().run_until(connect))?;
    Ok(exit_code(connected))
}

/// `settings` and `set`.
fn use_settings<T: Terminal>(
    line: &CommandLine,
    env: &[(String, String)],
    config_path: &Path,
    mut terminal: T,
) -> Result<u8, AppError> {
    let config = load_config(config_path, env)?;
    let store = SettingsStore::for_command(config_path, env, &config);
    if line.has_command(cli::SETTINGS) {
        settings_command::show(&store, &mut terminal)?;
        return Ok(0);
    }
    let set = settings_command::set(&store, &config, line, &mut terminal);
    Ok(exit_code(runtime()?.block_on(set)?))
}

/// `doctor`: the exit code tells whether no check found an error.
fn diagnose<T: Terminal>(
    env: &[(String, String)],
    config_path: &Path,
    mut terminal: T,
) -> Result<u8, AppError> {
    let (_, client, _) = client(env, &mut terminal)?;
    let doctor = Doctor {
        config_path,
        env,
        client,
        addresses: &doctor::ADDRESSES,
        containers: cfg!(target_os = "linux"),
        selinux_enforce: Path::new(SELINUX_ENFORCE),
        label: doctor::label,
        limit: doctor::LIMIT,
    };
    let runtime = runtime()?;
    let well = runtime.block_on(doctor.run(&mut terminal));
    // A name that is still looked up holds the command no longer.
    runtime.shutdown_background();
    Ok(exit_code(well?))
}

/// The exit code of a command that tells whether all is `well`.
fn exit_code(well: bool) -> u8 {
    if well { 0 } else { TERMINATED_ERROR }
}

/// Runs the commands that make a line of the config file; writes the usage
/// when `line` names none.
fn make_secret<T: Terminal>(line: &CommandLine, mut terminal: T) -> Result<u8, AppError> {
    if line.has_command(cli::WEB_PASSWORD) {
        password::ask(&mut terminal)?;
        return Ok(0);
    }
    if line.has_command(cli::MCP_TOKEN) {
        token::make(&mut terminal)?;
        return Ok(0);
    }
    terminal.write(cli::USAGE)?;
    Ok(TERMINATED_ERROR)
}

fn report_unknown<T: Terminal>(line: &CommandLine, terminal: &mut T) -> io::Result<()> {
    let unknown = line.unknown();
    if unknown.is_empty() {
        return Ok(());
    }
    terminal.write_error(&cli::unknown_message(line, &unknown))
}

/// Sends `request` to the process that serves the data directory; the exit
/// code tells whether it did what was asked.
fn ask_service<T: Terminal>(
    request: Request,
    env: &[(String, String)],
    config_path: &Path,
    mut terminal: T,
) -> Result<u8, AppError> {
    let config = load_config(config_path, env)?;
    let answered = reload::ask(&config.data_dir, request, &mut terminal);
    Ok(exit_code(runtime()?.block_on(answered)?))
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

/// The value of the variable `name` in `env`.
pub(crate) fn lookup(env: &[(String, String)], name: &str) -> Option<String> {
    env.iter()
        .find(|(key, _)| EnvNames::HOST.same(key, name))
        .map(|(_, value)| value.clone())
}

/// The settings of the file at `config_path`, which may be missing, and of
/// `env`.
pub(crate) fn load_config(
    config_path: &Path,
    env: &[(String, String)],
) -> Result<Config, ConfigError> {
    Config::load(config_path, false, &|name: &str| lookup(env, name))
}

/// The proxies of the environment, the client that uses them with the request
/// settings of the environment, and the retry policy of its VSS connections.
/// Each proxy variable that cannot be used is written by name.
fn client<T: Terminal>(
    env: &[(String, String)],
    terminal: &mut T,
) -> Result<(Proxies, reqwest::Client, vss::Policy), AppError> {
    let proxies = proxies(env, terminal)?;
    let settings = http::Settings::from_env(&|name| lookup(env, name));
    let client = http::client(&proxies, &settings)?;
    let policy = vss::Policy::connection(settings.max_retries);
    Ok((proxies, client, policy))
}

/// The proxies of the environment; each variable that cannot be used is
/// written by name.
fn proxies<T: Terminal>(env: &[(String, String)], terminal: &mut T) -> io::Result<Proxies> {
    let (proxies, unusable) = Proxies::from_env(&|name| lookup(env, name));
    for variable in unusable {
        terminal.log(LogLevel::Warn, &variable.to_string())?;
    }
    Ok(proxies)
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
    let (_, client, policy) = client(&env, &mut terminal)?;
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
    let (_, client, policy) = client(&env, &mut terminal)?;
    let command = CommandSettings::new(line.args, line.flags, env, terminal);
    let configure = Configure {
        registration: command.get_registration(),
        replace_only: None,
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
    let client = download(env, proxies)()?;
    runtime()?.block_on(update::run(&client, &options, &mut terminal))?;
    Ok(0)
}

/// `run`: serves every registration until each one ends or a stop signal
/// comes, and waits for one while there is none. A new binary behind the
/// link of this process drains the registrations, and the process then runs
/// that binary. A JIT config is served once, so its process is not restarted,
/// follows neither the config file nor the registrations, and has no web
/// interface.
fn run_registrations<T: Terminal + 'static>(
    jit_config: Option<&str>,
    env: &[(String, String)],
    config_path: &Path,
    terminal: T,
) -> Result<u8, AppError> {
    // Before the read, so that a change during the start is seen later.
    let config_file = FileState::of(config_path);
    let config = load_config(config_path, env)?;
    #[cfg(windows)]
    crate::hosted::check_free(&config.data_dir)?;
    let log_level = Rc::new(Cell::new(config.log_level));
    let log_format = Rc::new(Cell::new(config.log_format));
    let terminal = Rc::new(RefCell::new(ServiceLog::new(
        terminal,
        Rc::clone(&log_level),
        Rc::clone(&log_format),
        SystemTime::now,
    )));
    // Only these systems start a service with a low limit.
    #[cfg(unix)]
    if let Err(error) = open_files::raise_limit() {
        let line = format!("The limit of open files stays as it is: {error}");
        terminal.borrow_mut().log(LogLevel::Warn, &line)?;
    }
    let settings = Read {
        config_file,
        config,
        log_level,
        log_format,
    };
    match start_serving(jit_config, env, config_path, settings, &terminal) {
        Ok(code) => Ok(code),
        // The settings are known, so this line has their format too.
        Err(error) => {
            terminal.borrow_mut().write_error(&error.to_string())?;
            Ok(TERMINATED_ERROR)
        }
    }
}

/// The settings a process starts with.
struct Read {
    /// The state of the file before it was read.
    config_file: Option<FileState>,
    config: Config,
    /// What the log of the process follows.
    log_level: Rc<Cell<LogLevel>>,
    log_format: Rc<Cell<LogFormat>>,
}

/// Prepares what the registrations are served with and serves them.
fn start_serving<T: Terminal + 'static>(
    jit_config: Option<&str>,
    env: &[(String, String)],
    config_path: &Path,
    settings: Read,
    terminal: &Rc<RefCell<T>>,
) -> Result<u8, AppError> {
    let Read {
        config_file,
        config,
        log_level,
        log_format,
    } = settings;
    let listen = Listen::of(jit_config, &config)?;
    let installed = watched_binary(jit_config, &config);
    let store = Registrations::new(&config.data_dir);
    let (followed, changes) = follow(jit_config, &store)?;
    let served = match to_serve(jit_config, &store)? {
        Ok(served) => served,
        Err(refused) => {
            terminal.borrow_mut().write_error(&refused.to_string())?;
            return Ok(TERMINATED_ERROR);
        }
    };
    let (proxies, client, policy) = client(env, &mut *terminal.borrow_mut())?;
    let host = runner_host(&config, env, &proxies, policy, &listen)?;
    let machine = Rc::new(RefCell::new(host::detect(&config)?));
    let (auto_update, updates_itself) = watch::channel(may_update(jit_config, &config));
    let (github_app_sync, syncs_app) = watch::channel(config.github_app_sync);
    let in_use = InUse {
        jobs: host.jobs.clone(),
        access: Rc::clone(&listen.access),
        log_level,
        log_format,
        auto_update,
        github_app_sync,
        host: Rc::clone(&machine),
    };
    let check = StartCheck::new(config_path, config_file.is_some(), &config, env);
    let (reload, requests) = mpsc::channel(1);
    let settings = Rc::new(SettingsStore::new(
        config_path,
        config_file.is_some(),
        env,
        config.clone(),
        check.clone(),
        reload,
    ));
    let github = GitHub {
        api: Api::github(),
        client: client.clone(),
        policy,
        pause: |wait| wait,
    };
    let updates = Rc::new(Updates::new(
        installed.as_ref().map(Installed::link),
        &config.data_dir,
        Rc::clone(&settings),
        download(env, proxies),
    ));
    // Only the process that follows the registrations opens and closes
    // them for the GitHub App.
    let app_sync = followed.as_ref().map(|_| AppFollowing {
        api: Api::github(),
        apps: AppStore::new(&config.data_dir),
        marks: Marks::new(&config.data_dir),
        is_on: syncs_app,
    });
    let (operations, worker) = operations(
        github,
        store,
        AppStore::new(&config.data_dir),
        machine,
        Rc::clone(&settings),
        Rc::clone(&updates),
    );
    let watched = Watched {
        app_sync,
        installed: installed.as_ref(),
        start_check: installed.as_ref().map(|_| check),
        settings,
        operations,
        worker,
        updates,
        updates_itself,
        reloader: followed.map(|followed| {
            Reloader::new(config_path, config_file, config, in_use, followed, requests)
        }),
        changes,
    };
    let exit = serve_until_stopped(served, &client, policy, &host, listen, watched, terminal)?;
    after_serving(installed.as_ref(), exit, terminal)
}

/// Whether the process starts with `auto_update` on. The process of a JIT
/// config serves once and never restarts, so it installs nothing.
fn may_update(jit_config: Option<&str>, config: &Config) -> bool {
    jit_config.is_none() && config.auto_update
}

/// Makes the client that loads new versions through `proxies` with the
/// request settings of `env`.
fn download(env: &[(String, String)], proxies: Proxies) -> Download {
    let settings = http::Settings::from_env(&|name| lookup(env, name));
    Box::new(move || http::download_client(&proxies, &settings, update::MAX_REDIRECTS))
}

/// The local cache server of `config`, which starts with the first job that
/// uses it. Only the process that owns the data directory has one.
fn cache_serving(config: &Config, owns_data: bool) -> CacheServing {
    let dir = config.data_dir.join(ACTIONS_CACHE);
    CacheServing {
        server: owns_data.then(|| CacheServer::new(dir, config.cache_server_max_size)),
        is_on: config.cache_server,
        registrations: config.registration_cache_servers.clone(),
        lease: None,
    }
}

/// The addresses other clients reach the process at.
struct Listen {
    metrics: Option<SocketAddr>,
    web: Option<SocketAddr>,
    access: Rc<Access>,
    /// Whether the data directory is the one of this process. A process with
    /// a JIT config uses the one of a service that may run beside it.
    owns_data: bool,
}

impl Listen {
    /// Fails when the web interface is on and has no login. A JIT config has
    /// no web interface, so its login is not looked at.
    fn of(jit_config: Option<&str>, config: &Config) -> Result<Self, ConfigError> {
        if jit_config.is_none() {
            config.check_serving()?;
        }
        Ok(Self {
            metrics: config.metrics_listen,
            web: config.web_listen.filter(|_| jit_config.is_none()),
            access: Rc::new(Access::new(config)),
            owns_data: jit_config.is_none(),
        })
    }
}

/// The HTTP servers of the process.
#[derive(Default)]
struct Servers {
    metrics: Option<(TcpListener, Rc<Metrics>)>,
    web: Option<(TcpListener, Rc<Access>, Rc<Manager>)>,
}

impl Servers {
    /// The servers of `listen`, which count with `metrics` and are managed
    /// through `manager`.
    async fn bind(
        listen: Listen,
        metrics: &Rc<Metrics>,
        manager: Rc<Manager>,
    ) -> Result<Self, AppError> {
        let for_metrics = bind("metrics_listen", listen.metrics).await?;
        let for_web = bind("web_listen", listen.web).await?;
        Ok(Self {
            metrics: for_metrics.map(|listener| (listener, Rc::clone(metrics))),
            web: for_web.map(|listener| (listener, listen.access, manager)),
        })
    }

    /// Tells where the web interface and the MCP server are, since the port
    /// may be a free one the system chose.
    fn announce<T: Terminal>(&self, terminal: &Rc<RefCell<T>>) -> io::Result<()> {
        let Some((listener, access, _)) = &self.web else {
            return Ok(());
        };
        let address = listener.local_addr()?;
        let mut terminal = terminal.borrow_mut();
        if access.has_login() {
            terminal.write(&format!("The web interface is at http://{address}/\n"))?;
        }
        if access.has_mcp_token() {
            let path = mcp::PATH;
            terminal.write(&format!("The MCP server is at http://{address}{path}\n"))?;
        }
        Ok(())
    }

    /// Serves until `shutdown` turns true.
    async fn serve<T: Terminal>(
        self,
        shutdown: watch::Receiver<bool>,
        terminal: &Rc<RefCell<T>>,
    ) -> io::Result<()> {
        let metrics = async {
            if let Some((listener, metrics)) = self.metrics {
                metrics::serve(listener, metrics, shutdown.clone()).await;
            }
        };
        let web = async {
            match self.web {
                Some((listener, access, manager)) => {
                    web::serve(listener, access, manager, shutdown.clone(), terminal).await
                }
                None => Ok(()),
            }
        };
        let ((), served) = LocalSet::new()
            .run_until(async { tokio::join!(metrics, web) })
            .await;
        served
    }
}

/// A listener on the address of the setting `key`; none without one.
async fn bind(
    key: &'static str,
    address: Option<SocketAddr>,
) -> Result<Option<TcpListener>, AppError> {
    let Some(address) = address else {
        return Ok(None);
    };
    match TcpListener::bind(address).await {
        Ok(listener) => Ok(Some(listener)),
        Err(source) => Err(AppError::Listen {
            key,
            address,
            source,
        }),
    }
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
    /// There when `installed` is, which a restart needs.
    start_check: Option<StartCheck>,
    settings: Rc<SettingsStore>,
    operations: Operations,
    worker: Worker,
    updates: Rc<Updates>,
    /// Whether the process installs a new version without a request.
    updates_itself: watch::Receiver<bool>,
    /// There in the process that keeps the registrations of the GitHub App.
    app_sync: Option<AppFollowing>,
    reloader: Option<Reloader>,
    changes: Option<Changes>,
}

/// What the registrations of the GitHub App are kept with.
struct AppFollowing {
    api: Api,
    apps: AppStore,
    marks: Marks,
    /// The setting `github_app_sync`.
    is_on: watch::Receiver<bool>,
}

/// Keeps the registrations of the GitHub App in step with its repositories;
/// a process without `following` never does.
async fn follow_app<T: Terminal>(
    following: Option<AppFollowing>,
    manager: Rc<Manager>,
    client: &reqwest::Client,
    clock: fn() -> SystemTime,
    terminal: &Rc<RefCell<T>>,
) -> io::Result<()> {
    let Some(following) = following else {
        return Ok(());
    };
    let sync = AppSync {
        store: manager.registrations().clone(),
        marks: following.marks,
        machine: manager.machine().to_owned(),
        is_on: following.is_on,
        seen: manager.app_read(),
        clock,
        told: BTreeSet::new(),
        work: Live {
            source: Source {
                api: following.api,
                client: client.clone(),
                apps: following.apps,
                clock,
            },
            manager,
        },
    };
    sync.follow(Pace::USUAL, terminal).await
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

/// The last line before the installed binary runs.
const RESTARTING: &str = "No job runs any more. Restarting.\n";

/// Replaces this process with the installed binary; returns only when that
/// fails.
#[cfg(unix)]
fn restart<T: Terminal>(installed: &Installed, terminal: &Rc<RefCell<T>>) -> Result<u8, AppError> {
    terminal.borrow_mut().write(RESTARTING)?;
    Err(AppError::Restart {
        link: installed.link().to_path_buf(),
        source: installed.restart(),
    })
}

/// Gives the exit code that asks the service process for the installed
/// binary.
#[cfg(windows)]
fn restart<T: Terminal>(_: &Installed, terminal: &Rc<RefCell<T>>) -> Result<u8, AppError> {
    terminal.borrow_mut().write(RESTARTING)?;
    Ok(crate::hosted::RESTART)
}

/// What every listener reports about this host, and what its jobs share:
/// the jobs' results calls retry as `policy` says, and their masker starts
/// with the proxy passwords. Their containers take the image, the work and
/// externals directories of `config`, and the docker path is looked up in
/// the `PATH` of `env`. The jobs are recorded when `listen` has a web
/// interface that shows them.
fn runner_host(
    config: &Config,
    env: &[(String, String)],
    proxies: &Proxies,
    policy: vss::Policy,
    listen: &Listen,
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
        selinux_enforce: PathBuf::from(SELINUX_ENFORCE),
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
        registration_extra_env: config.registration_extra_env.clone(),
        metrics: Rc::new(Metrics::new()),
        live: Rc::default(),
        gate: Rc::new(Gate::new(config.gate, &config.data_dir)),
        history: History::new(
            config.data_dir.join(HISTORY),
            config.history,
            listen.web.is_some(),
        ),
        cache_server: cache_serving(config, listen.owns_data),
        images: JobImages::new(config.data_dir.join(job_images::FILE)),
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
/// starts the drain, and changed settings and registrations are reloaded. The
/// servers answer from the start, also while the clean-up runs that every
/// registration waits for.
fn serve_until_stopped<T: Terminal + 'static>(
    served: Vec<Served>,
    client: &reqwest::Client,
    policy: vss::Policy,
    host: &Host,
    listen: Listen,
    watched: Watched<'_>,
    terminal: &Rc<RefCell<T>>,
) -> Result<Exit, AppError> {
    let runtime = runtime()?;
    let exit = runtime.block_on(async {
        let jobs = host.jobs.get();
        let (stop, shutdown) = watch::channel(false);
        let (start_drain, drain) = watch::channel(false);
        let (requested, _) = watch::channel(false);
        let restarter = Restarter::new(watched.start_check, requested.clone());
        let manager = Rc::new(Manager::new(
            host,
            (jobs.clock)(),
            restarter,
            watched.settings,
            watched.operations,
        ));
        // The operations end when the last owner of the manager is gone, so
        // these two go with the watching.
        let asked = Rc::clone(&manager);
        let status = move || asked.status().text();
        let app_sync = follow_app(
            watched.app_sync,
            Rc::clone(&manager),
            client,
            jobs.clock,
            terminal,
        );
        let auto_update = AutoUpdate {
            manager: Rc::clone(&manager),
            updates: watched.updates,
            is_on: watched.updates_itself,
            is_shown: listen.web.is_some(),
        };
        let servers = Servers::bind(listen, &jobs.metrics, manager).await?;
        servers.announce(terminal)?;
        let service = Service {
            client: client.clone(),
            policy,
            host: host.clone(),
            terminal: Rc::clone(terminal),
            signals: Signals::new(shutdown.clone(), drain),
            pause: |wait| wait,
            retry: roster::RETRY,
        };
        let clean_up = async |served: &[Served]| {
            let cleanup = Box::pin(crash_cleanup::run(served, &jobs, terminal)).await?;
            jobs.metrics.add_crash_cleanups(cleanup.cleaned_items());
            Ok(())
        };
        let serving = Box::pin(serve_all(service, served, watched.changes, clean_up));
        // A process without a reloader does not own the data directory: the
        // jobs of another process may run in the history.
        let history = watched.reloader.as_ref().map(|_| &jobs.history);
        let watching = Box::pin(async {
            tokio::try_join!(
                drain_before_restart(watched.installed, &requested, &start_drain, terminal),
                follow_settings(watched.reloader, status, terminal),
                prune_history(history, jobs.clock, terminal),
                jobs.gate.follow(&jobs.env, terminal),
                auto_update.follow(Looks::DAILY, terminal),
                Box::pin(app_sync),
            )
            .map(|_| ())
        });
        let operating = operate(watched.worker, shutdown.clone(), END_LIMIT, terminal);
        let served = run_serving_and_servers(
            serving_to_the_end(serving, watching),
            stop_signal(terminal),
            Box::pin(servers.serve(shutdown, terminal)),
            &stop,
        );
        // A process that ends or replaces itself cuts what still runs.
        let (exit, operated) = tokio::join!(served, Box::pin(operating));
        let exit = exit??;
        operated?;
        Ok(exit)
    });
    // A stop does not wait for the files a cut clean-up still looks at.
    runtime.shutdown_background();
    exit
}

/// Carries out the operations of the admin until no more can come. The one
/// that runs when `shutdown` turns true may go on for `limit`; after it the
/// registration is named, since GitHub may have it by then.
async fn operate<T: Terminal>(
    worker: Worker,
    mut shutdown: watch::Receiver<bool>,
    limit: Duration,
    terminal: &Rc<RefCell<T>>,
) -> io::Result<()> {
    let current = worker.current();
    let too_late = async {
        turned(&mut shutdown).await;
        tokio::time::sleep(limit).await;
    };
    tokio::select! {
        ended = worker.run(terminal) => ended,
        () = too_late => match current.given_up() {
            Some(line) => terminal.borrow_mut().write_error(&line),
            None => Ok(()),
        },
    }
}

/// Starts the drain once another binary is behind the link of this process
/// or a restart is `requested`; without `installed` it never does.
async fn drain_before_restart<T: Terminal>(
    installed: Option<&Installed>,
    requested: &watch::Sender<bool>,
    start_drain: &watch::Sender<bool>,
    terminal: &Rc<RefCell<T>>,
) -> io::Result<()> {
    let Some(installed) = installed else {
        return std::future::pending().await;
    };
    let mut request = requested.subscribe();
    let reason = tokio::select! {
        () = installed.replaced() => "A new version is installed.",
        () = turned(&mut request) => "A restart was requested.",
    };
    requested.send_replace(true);
    // Before the drain, which ends this task at once when nothing runs.
    terminal.borrow_mut().write(&format!(
        "{reason} No new job is taken; the restart waits for the running jobs.\n"
    ))?;
    start_drain.send_replace(true);
    Ok(())
}

/// Reloads the settings and the registrations while the process serves, and
/// tells `status` to a command; without `reloader` it does neither.
async fn follow_settings<T: Terminal>(
    reloader: Option<Reloader>,
    status: impl Fn() -> String,
    terminal: &Rc<RefCell<T>>,
) -> io::Result<()> {
    match reloader {
        Some(reloader) => reloader.run(status, terminal).await,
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

/// The end of `serving`, with `servers` run beside it until `stop` is sent. A
/// failure of `servers` cuts no job: it is returned after both have ended.
async fn run_serving_and_servers<F, S>(
    serving: F,
    stop_sig: S,
    servers: impl std::future::Future<Output = io::Result<()>>,
    stop: &watch::Sender<bool>,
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
    let run_both = async {
        let (code, served) = tokio::join!(run_serve, servers);
        served.map(|()| code)
    };
    tokio::pin!(run_both);
    tokio::select! {
        code = &mut run_both => return Ok(code?),
        signal = stop_sig => signal?,
    }
    stop.send_replace(true);
    Ok(run_both.await?)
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

/// Waits for Ctrl-C, Ctrl-Break or the stop of the service, and writes a
/// line.
#[cfg(windows)]
async fn stop_signal<T: Terminal>(terminal: &Rc<RefCell<T>>) -> io::Result<()> {
    let mut interrupt = ctrl_c()?;
    let mut stop = ctrl_break()?;
    tokio::select! {
        _ = interrupt.recv() => {}
        _ = stop.recv() => {}
        () = crate::hosted::stopped() => {}
    }
    terminal.borrow_mut().write("Exiting...\n")
}

/// Waits for SIGINT or SIGTERM. Ctrl-C also writes a line.
#[cfg(unix)]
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
