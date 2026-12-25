//! Runs the `openrunner` binary through a link, installs another program
//! behind that link, changes the config file or the registrations, uses the
//! web interface, and checks what the running process does.
#![cfg(unix)]

use std::error::Error;
use std::fs;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use openrunner::registration::{
    OAuthCredentials, Registration, RegistrationDir, RunnerOptions, RunnerSettings,
};
use openrunner_protocol::key::RunnerKey;

/// Longer than the wait between two looks at the link.
const LIMIT: Duration = Duration::from_secs(30);

/// Nothing listens there, so the registration tries to connect forever.
const NO_SERVER: &str = "https://127.0.0.1:1/";

/// Stands for the new version: it writes its process id and arguments.
const NEXT: &str = "#!/bin/sh\nprintf '%s %s\\n' \"$$\" \"$*\" > \"$NEXT_LOG.tmp\"\nmv \"$NEXT_LOG.tmp\" \"$NEXT_LOG\"\n";

/// Stands for a slow `docker`: it writes its process id and runs until the
/// file `released` is beside it, but never longer than a minute or so.
const SLOW_DOCKER: &str = "#!/bin/sh\ncd \"$(dirname \"$0\")\" || exit 1\necho $$ > pid.tmp\nmv pid.tmp pid\nn=0\nwhile [ ! -e released ] && [ $n -lt 600 ]; do sleep 0.1; n=$((n + 1)); done\n";

/// A data directory with one registration, and a link to the binary.
struct Service {
    root: tempfile::TempDir,
}

/// A started process that does not outlive its test.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let ended = self.0.kill().and_then(|()| self.0.wait());
        // A second panic would hide the failure of the test itself.
        if !std::thread::panicking() {
            assert!(ended.is_ok(), "end the process: {ended:?}");
        }
    }
}

impl Service {
    fn new() -> Result<Self, Box<dyn Error>> {
        let root = tempfile::tempdir()?;
        let service = Self { root };
        service.register()?;
        fs::write(service.path("next"), NEXT)?;
        fs::set_permissions(service.path("next"), fs::Permissions::from_mode(0o755))?;
        symlink(env!("CARGO_BIN_EXE_openrunner"), service.path("link"))?;
        Ok(service)
    }

    /// Writes the registration directory.
    fn register(&self) -> Result<(), Box<dyn Error>> {
        let registration = self.path("registrations/example");
        fs::create_dir_all(&registration)?;
        fs::set_permissions(&registration, fs::Permissions::from_mode(0o700))?;
        RegistrationDir::new(&registration).save(&example()?)?;
        Ok(())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    /// Starts `run` from `program`.
    fn start(&self, program: &Path) -> io::Result<Running> {
        self.start_with(program, &[])
    }

    /// Starts `run` through the link; its clean-up lasts as long as
    /// [`SLOW_DOCKER`] does.
    fn start_cleaning(&self) -> Result<Running, Box<dyn Error>> {
        let docker = self.path("bin/docker");
        fs::create_dir(self.path("bin"))?;
        fs::write(&docker, SLOW_DOCKER)?;
        fs::set_permissions(&docker, fs::Permissions::from_mode(0o755))?;
        let path = format!("{}:/usr/bin:/bin", self.path("bin").display());
        let settings = [("PATH", &*path), ("OPENRUNNER_EXECUTION_MODE", "container")];
        Ok(self.start_with(&self.path("link"), &settings)?)
    }

    /// Starts `run` from `program` with `settings` over the usual ones.
    fn start_with(&self, program: &Path, settings: &[(&str, &str)]) -> io::Result<Running> {
        let output = fs::File::create(self.path("out.log"))?;
        Command::new(program)
            .arg("run")
            .env("OPENRUNNER_CONFIG", self.path("config.toml"))
            .env("OPENRUNNER_DATA_DIR", self.root.path())
            .env("OPENRUNNER_BIN_LINK", self.path("link"))
            .env("OPENRUNNER_EXECUTION_MODE", "host")
            // The start repairs the owner of this directory before it serves;
            // the one of the machine can take longer than the limit.
            .env("RUNNER_TOOL_CACHE", self.path("tools"))
            .env("NEXT_LOG", self.path("next.log"))
            .envs(settings.iter().copied())
            .stderr(output.try_clone()?)
            .stdout(output)
            .spawn()
            .map(Running)
    }

    /// Runs `reload` with the config file and data directory of the process.
    fn reload(&self) -> io::Result<Output> {
        self.ask("reload")
    }

    /// Runs `command` with the config file and data directory of the process.
    fn ask(&self, command: &str) -> io::Result<Output> {
        Command::new(self.path("link"))
            .arg(command)
            .env("OPENRUNNER_CONFIG", self.path("config.toml"))
            .env("OPENRUNNER_DATA_DIR", self.root.path())
            .output()
    }

    /// The line `web-password` writes for `password`, which it reads twice.
    fn password_line(&self, password: &str) -> Result<String, Box<dyn Error>> {
        let mut command = Command::new(self.path("link"))
            .arg("web-password")
            .env("OPENRUNNER_CONFIG", self.path("config.toml"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut input = command.stdin.take().ok_or("no input")?;
        input.write_all(format!("{password}\n{password}\n").as_bytes())?;
        drop(input);
        let output = command.wait_with_output()?;
        assert!(output.status.success(), "{output:?}");
        Ok(String::from_utf8(output.stdout)?)
    }

    /// A new token of `mcp-token` and the line it writes for the config file.
    fn mcp_token(&self) -> Result<(String, String), Box<dyn Error>> {
        let made = Command::new(self.path("link"))
            .arg("mcp-token")
            .env("OPENRUNNER_CONFIG", self.path("config.toml"))
            .output()?;
        assert!(made.status.success(), "{made:?}");
        let told = String::from_utf8(made.stderr)?;
        let token = told.lines().nth(1).ok_or("no token")?.to_owned();
        Ok((token, String::from_utf8(made.stdout)?))
    }

    /// Turns the web interface on, with `password_line` in the config file.
    fn write_web_settings(&self, password_line: &str) -> io::Result<()> {
        fs::write(
            self.path("config.toml"),
            format!("web_listen = \"127.0.0.1:0\"\nweb_admin_user = \"admin\"\n{password_line}"),
        )
    }

    /// The last `host:port` the process has written for its web interface.
    fn web_address(&self) -> Result<String, Box<dyn Error>> {
        self.wait_until_shown("/\n", 1)?;
        let log = fs::read_to_string(self.path("out.log"))?;
        let (_, rest) = log
            .rsplit_once("web interface is at http://")
            .ok_or("no address")?;
        let (address, _) = rest.split_once('/').ok_or("no end of the address")?;
        Ok(address.to_owned())
    }

    /// Waits until the process serves its registration.
    fn wait_until_serving(&self) -> io::Result<()> {
        self.wait_until_shown("[example]", 1)
    }

    /// Waits until the process has written `part` `count` times.
    fn wait_until_shown(&self, part: &str, count: usize) -> io::Result<()> {
        let started = Instant::now();
        loop {
            let shown = fs::read_to_string(self.path("out.log"))?;
            if shown.matches(part).count() >= count {
                return Ok(());
            }
            if started.elapsed() > LIMIT {
                return Err(io::Error::other(format!("no {part:?} in {shown:?}")));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Points the link to the next version in one step.
    fn install_next(&self) -> io::Result<()> {
        symlink(self.path("next"), self.path("link.tmp"))?;
        fs::rename(self.path("link.tmp"), self.path("link"))
    }

    /// What the next version wrote within `limit`.
    fn next_log(&self, limit: Duration) -> io::Result<Option<String>> {
        let started = Instant::now();
        while started.elapsed() < limit {
            if self.path("next.log").try_exists()? {
                return fs::read_to_string(self.path("next.log")).map(Some);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(None)
    }
}

/// The whole answer of the server at `address` to a request with `head`,
/// its request line and own headers, and `body`.
fn ask(address: &str, head: &str, body: &str) -> io::Result<String> {
    let mut stream = TcpStream::connect(address)?;
    stream.set_read_timeout(Some(LIMIT))?;
    let length = body.len();
    write!(
        stream,
        "{head}\r\nHost: {address}\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n{body}"
    )?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    Ok(answer)
}

/// The cookie of a new login with `password`; none when it is refused.
fn login(address: &str, password: &str) -> io::Result<Option<String>> {
    let head = format!(
        "POST /api/login HTTP/1.1\r\nOrigin: http://{address}\r\nContent-Type: application/json"
    );
    let body = format!("{{\"user\":\"admin\",\"password\":\"{password}\"}}");
    let answer = ask(address, &head, &body)?;
    let cookie = answer
        .lines()
        .find_map(|line| line.strip_prefix("set-cookie: "))
        .and_then(|cookie| cookie.split(';').next());
    Ok(cookie.map(str::to_owned))
}

/// The status line of the session of `cookie`.
fn session(address: &str, cookie: &str) -> io::Result<String> {
    let head = format!("GET /api/session HTTP/1.1\r\nCookie: {cookie}");
    let answer = ask(address, &head, "")?;
    Ok(answer.lines().next().unwrap_or_default().to_owned())
}

fn example() -> Result<Registration, Box<dyn Error>> {
    Ok(Registration {
        settings: RunnerSettings {
            agent_id: 7,
            agent_name: "example".to_owned(),
            options: RunnerOptions::default(),
            server_url_v2: Some(NO_SERVER.to_owned()),
            ..RunnerSettings::default()
        },
        credentials: OAuthCredentials {
            client_id: "client".to_owned(),
            authorization_url: format!("{NO_SERVER}token"),
            oauth_endpoint_url: None,
            require_fips_cryptography: false,
            enable_auth_migration_by_default: false,
            authorization_url_v2: None,
        },
        rsa: RunnerKey::generate()?.parameters().clone(),
    })
}

#[test]
fn an_idle_process_runs_the_newly_installed_binary_with_the_same_process_id() {
    let service = Service::new().unwrap();
    let running = service.start(&service.path("link")).unwrap();
    service.wait_until_serving().unwrap();
    service.install_next().unwrap();
    let expected = format!("{} run\n", running.0.id());
    assert_eq!(service.next_log(LIMIT).unwrap(), Some(expected));
}

/// A service manager starts the process with a low soft limit of open files.
/// The next version stands for every program that the process starts.
#[test]
fn a_started_program_may_open_as_many_files_as_the_hard_limit_allows() {
    let service = Service::new().unwrap();
    let scripts = [
        (
            "limited",
            "#!/bin/sh\nulimit -Sn 256 && ulimit -Hn 4096 && exec \"$OPENRUNNER_BIN_LINK\" \"$@\"\n",
        ),
        (
            "next",
            "#!/bin/sh\nulimit -Sn > \"$NEXT_LOG.tmp\"\nmv \"$NEXT_LOG.tmp\" \"$NEXT_LOG\"\n",
        ),
    ];
    for (name, script) in scripts {
        fs::write(service.path(name), script).unwrap();
        fs::set_permissions(service.path(name), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let _running = service.start(&service.path("limited")).unwrap();
    service.wait_until_serving().unwrap();
    service.install_next().unwrap();
    let limit = service.next_log(LIMIT).unwrap();
    assert_eq!(limit.as_deref(), Some("4096\n"));
}

#[test]
fn the_reload_command_gives_the_running_process_the_changed_settings() {
    let service = Service::new().unwrap();
    let without_process = service.reload().unwrap();
    assert_eq!(without_process.status.code(), Some(1));
    let _running = service.start(&service.path("link")).unwrap();
    service.wait_until_serving().unwrap();
    fs::write(
        service.path("config.toml"),
        "default_image = \"example/next:1\"\n",
    )
    .unwrap();
    let reloaded = service.reload().unwrap();
    assert_eq!(reloaded.status.code(), Some(0), "{reloaded:?}");
    let shown = String::from_utf8(reloaded.stdout).unwrap();
    assert!(shown.contains("default_image"), "{shown}");
    // The process writes the same line to its own log.
    let log = fs::read_to_string(service.path("out.log")).unwrap();
    assert!(log.contains(shown.trim_end()), "{log}");
}

/// The web interface is off here, so the command is the only way to ask.
#[test]
fn the_status_command_shows_the_registrations_of_the_running_process() {
    let service = Service::new().unwrap();
    let without_process = service.ask("status").unwrap();
    assert_eq!(without_process.status.code(), Some(1));
    assert_eq!(without_process.stdout, b"");
    let _running = service.start(&service.path("link")).unwrap();
    service.wait_until_serving().unwrap();
    let asked = service.ask("status").unwrap();
    assert_eq!(asked.status.code(), Some(0), "{asked:?}");
    let shown = String::from_utf8(asked.stdout).unwrap();
    assert!(shown.contains(env!("CARGO_PKG_VERSION")), "{shown}");
    let line = shown.lines().find(|line| line.starts_with("example "));
    let words: Vec<_> = line.unwrap_or_default().split_whitespace().collect();
    assert_eq!(words, ["example", "disconnected"], "{shown}");
}

#[test]
fn a_new_password_signs_the_web_interface_out_and_a_missing_one_changes_nothing() {
    let (old, new) = (
        "correct horse battery staple",
        "another long enough password",
    );
    let service = Service::new().unwrap();
    service
        .write_web_settings(&service.password_line(old).unwrap())
        .unwrap();
    let _running = service.start(&service.path("link")).unwrap();
    service.wait_until_serving().unwrap();
    let address = service.web_address().unwrap();
    assert_eq!(login(&address, new).unwrap(), None);
    let cookie = login(&address, old).unwrap().unwrap();
    assert_eq!(session(&address, &cookie).unwrap(), "HTTP/1.1 200 OK");

    service
        .write_web_settings(&service.password_line(new).unwrap())
        .unwrap();
    let reloaded = service.reload().unwrap();
    assert_eq!(reloaded.status.code(), Some(0), "{reloaded:?}");
    let shown = String::from_utf8(reloaded.stdout).unwrap();
    assert!(shown.contains("web_admin_password_hash"), "{shown}");
    let ended = session(&address, &cookie).unwrap();
    assert_eq!(ended, "HTTP/1.1 401 Unauthorized");
    assert_eq!(login(&address, old).unwrap(), None);
    let cookie = login(&address, new).unwrap().unwrap();

    service.write_web_settings("").unwrap();
    let refused = service.reload().unwrap();
    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert_eq!(session(&address, &cookie).unwrap(), "HTTP/1.1 200 OK");
}

/// The status line of the answer to an MCP client with `token`.
fn discover(address: &str, token: &str) -> io::Result<String> {
    let head = format!(
        "POST /mcp HTTP/1.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\n\
         MCP-Protocol-Version: 2026-07-28\r\nMcp-Method: server/discover"
    );
    let body = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"server/discover\",\"params\":{\"_meta\":{\
                \"io.modelcontextprotocol/protocolVersion\":\"2026-07-28\",\
                \"io.modelcontextprotocol/clientCapabilities\":{}}}}";
    let answer = ask(address, &head, body)?;
    Ok(answer.lines().next().unwrap_or_default().to_owned())
}

/// MCP needs no login for the web interface, and a token that was given away
/// must be of no use after a reload.
#[test]
fn a_new_token_takes_the_place_of_the_old_one_and_the_web_interface_stays_off() {
    let service = Service::new().unwrap();
    let write = |line: &str| {
        let text = format!("web_listen = \"127.0.0.1:0\"\n{line}");
        fs::write(service.path("config.toml"), text).unwrap();
    };
    let (old, line) = service.mcp_token().unwrap();
    write(&line);
    let _running = service.start(&service.path("link")).unwrap();
    service.wait_until_shown("/mcp\n", 1).unwrap();
    let log = fs::read_to_string(service.path("out.log")).unwrap();
    assert!(!log.contains("web interface"), "{log}");
    let (_, rest) = log.split_once("MCP server is at http://").unwrap();
    let (address, _) = rest.split_once('/').unwrap();
    assert_eq!(discover(address, &old).unwrap(), "HTTP/1.1 200 OK");
    let page = ask(address, "GET / HTTP/1.1", "").unwrap();
    assert!(page.starts_with("HTTP/1.1 404 Not Found"), "{page}");

    let (new, line) = service.mcp_token().unwrap();
    write(&line);
    let reloaded = service.reload().unwrap();
    assert_eq!(reloaded.status.code(), Some(0), "{reloaded:?}");
    assert_eq!(
        discover(address, &old).unwrap(),
        "HTTP/1.1 401 Unauthorized"
    );
    assert_eq!(discover(address, &new).unwrap(), "HTTP/1.1 200 OK");
}

/// The status line of the answer to a restart that the session of `cookie`
/// asks for.
fn restart(address: &str, cookie: &str) -> io::Result<String> {
    let head = format!(
        "POST /api/restart HTTP/1.1\r\nOrigin: http://{address}\r\nCookie: {cookie}\r\nContent-Type: application/json"
    );
    let answer = ask(address, &head, "{}")?;
    Ok(answer.lines().next().unwrap_or_default().to_owned())
}

#[test]
fn the_web_interface_restarts_the_process_with_and_without_a_registration() {
    let password = "correct horse battery staple";
    for (served, line) in [(true, "[example]"), (false, "No registration to serve.")] {
        let service = Service::new().unwrap();
        if !served {
            fs::remove_dir_all(service.path("registrations")).unwrap();
        }
        let hash = service.password_line(password).unwrap();
        service.write_web_settings(&hash).unwrap();
        let mut running = service.start(&service.path("link")).unwrap();
        service.wait_until_shown(line, 1).unwrap();
        let address = service.web_address().unwrap();
        let cookie = login(&address, password).unwrap().unwrap();

        // The next process could not start with this file.
        service.write_web_settings("").unwrap();
        let refused = restart(&address, &cookie).unwrap();
        assert_eq!(refused, "HTTP/1.1 409 Conflict");
        assert_eq!(session(&address, &cookie).unwrap(), "HTTP/1.1 200 OK");

        service.write_web_settings(&hash).unwrap();
        let accepted = restart(&address, &cookie).unwrap();
        assert_eq!(accepted, "HTTP/1.1 200 OK");
        let shown = "A restart was requested.";
        service.wait_until_shown(shown, 1).unwrap();
        let shown = "The web interface is at";
        service.wait_until_shown(shown, 2).unwrap();
        // The same process serves again, and it knows no session of before.
        assert!(running.0.try_wait().unwrap().is_none());
        let address = service.web_address().unwrap();
        let ended = session(&address, &cookie).unwrap();
        assert_eq!(ended, "HTTP/1.1 401 Unauthorized");
        assert!(login(&address, password).unwrap().is_some());
        let log = fs::read_to_string(service.path("out.log")).unwrap();
        let (before, _) = log.split_once("Restarting.").unwrap();
        let count = before.matches(line).count() + 1;
        service.wait_until_shown(line, count).unwrap();
    }
}

/// The answer to a change of the settings with `body` that the session of
/// `cookie` asks for.
fn change_settings(address: &str, cookie: &str, body: &str) -> io::Result<String> {
    let head = format!(
        "PUT /api/settings HTTP/1.1\r\nOrigin: http://{address}\r\nCookie: {cookie}\r\nContent-Type: application/json"
    );
    ask(address, &head, body)
}

/// The revision in an answer about the settings.
fn revision(answer: &str) -> Option<&str> {
    let (_, rest) = answer.split_once("\"revision\":\"")?;
    rest.split_once('"').map(|(revision, _)| revision)
}

#[test]
fn a_change_from_the_web_interface_is_in_use_when_its_answer_comes() {
    let password = "correct horse battery staple";
    let service = Service::new().unwrap();
    let hash = service.password_line(password).unwrap();
    service.write_web_settings(&hash).unwrap();
    let _running = service.start(&service.path("link")).unwrap();
    service.wait_until_serving().unwrap();
    let address = service.web_address().unwrap();
    let cookie = login(&address, password).unwrap().unwrap();
    let head = format!("GET /api/settings HTTP/1.1\r\nCookie: {cookie}");
    let shown = ask(&address, &head, "").unwrap();
    let seen = revision(&shown).unwrap();

    let change = |setting: &str| {
        let body = format!("{{\"revision\":\"{seen}\",\"settings\":{{{setting}}}}}");
        change_settings(&address, &cookie, &body).unwrap()
    };
    let before = fs::read_to_string(service.path("config.toml")).unwrap();
    // The environment of the process sets this one.
    let locked = change("\"execution_mode\":\"container\"");
    assert!(locked.starts_with("HTTP/1.1 409 "), "{locked}");
    assert!(locked.contains("\"locked\""), "{locked}");
    let file = fs::read_to_string(service.path("config.toml")).unwrap();
    assert_eq!(file, before);

    let changed = change("\"default_image\":\"example/next:1\"");
    assert!(changed.starts_with("HTTP/1.1 200 "), "{changed}");
    let log = fs::read_to_string(service.path("out.log")).unwrap();
    assert!(log.contains("Settings reloaded: default_image."), "{log}");
    let file = fs::read_to_string(service.path("config.toml")).unwrap();
    assert_eq!(
        file,
        format!("{before}default_image = \"example/next:1\"\n")
    );
}

/// The level holds for the log of the running process, in both directions.
#[test]
fn a_changed_log_level_picks_the_lines_of_the_running_process() {
    let password = "correct horse battery staple";
    let service = Service::new().unwrap();
    let hash = service.password_line(password).unwrap();
    service.write_web_settings(&hash).unwrap();
    let _running = service.start(&service.path("link")).unwrap();
    service.wait_until_serving().unwrap();
    let address = service.web_address().unwrap();
    let cookie = login(&address, password).unwrap().unwrap();
    let head = format!("GET /api/settings HTTP/1.1\r\nCookie: {cookie}");
    for setting in [
        "\"log_level\":\"error\"",
        "\"default_image\":\"example/next:1\"",
        "\"log_level\":\"info\"",
    ] {
        let shown = ask(&address, &head, "").unwrap();
        let seen = revision(&shown).unwrap();
        let body = format!("{{\"revision\":\"{seen}\",\"settings\":{{{setting}}}}}");
        let changed = change_settings(&address, &cookie, &body).unwrap();
        assert!(changed.starts_with("HTTP/1.1 200 "), "{changed}");
    }
    let log = fs::read_to_string(service.path("out.log")).unwrap();
    let reloads: Vec<&str> = log
        .lines()
        .filter(|line| line.contains("Settings reloaded"))
        .collect();
    assert_eq!(reloads.len(), 1, "{log}");
    assert!(reloads[0].contains("log_level"), "{log}");
}

#[test]
fn a_web_interface_without_a_password_stops_the_start() {
    let service = Service::new().unwrap();
    service.write_web_settings("").unwrap();
    let mut running = service.start(&service.path("link")).unwrap();
    service
        .wait_until_shown("openrunner web-password", 1)
        .unwrap();
    assert_eq!(running.0.wait().unwrap().code(), Some(1));
    let log = fs::read_to_string(service.path("out.log")).unwrap();
    assert!(!log.contains("[example]"), "{log}");
}

/// Sends SIGTERM to `running` and returns its exit code, or none when it
/// still runs after `limit`.
fn terminate(running: &mut Running, limit: Duration) -> Result<Option<i32>, Box<dyn Error>> {
    let id = running.0.id().to_string();
    let sent = Command::new("kill").args(["-TERM", &id]).status()?;
    assert!(sent.success());
    let started = Instant::now();
    while started.elapsed() < limit {
        if let Some(ended) = running.0.try_wait()? {
            return Ok(ended.code());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(None)
}

/// Each line of the log of `service` as JSON.
fn json_log(service: &Service) -> Result<Vec<serde_json::Value>, Box<dyn Error>> {
    let log = fs::read_to_string(service.path("out.log"))?;
    log.lines()
        .map(|line| serde_json::from_str(line).map_err(|error| format!("{line:?}: {error}").into()))
        .collect()
}

/// A log collector reads both streams, so no line may be plain text.
#[test]
fn every_line_of_a_json_log_is_json_from_the_start_to_the_end() {
    let service = Service::new().unwrap();
    let file = service.path("config.toml");
    let format = "log_format = \"json\"\n";
    fs::write(&file, format).unwrap();
    let mut running = service.start(&service.path("link")).unwrap();
    service
        .wait_until_shown("\"registration\":\"example\"", 1)
        .unwrap();
    fs::write(&file, format!("{format}default_image = \"next:1\"\n")).unwrap();
    let reloaded = service.reload().unwrap();
    assert_eq!(reloaded.status.code(), Some(0), "{reloaded:?}");
    fs::write(&file, format!("{format}default_image = 1\n")).unwrap();
    // The process finds this change by itself.
    service.wait_until_shown("not reloaded", 1).unwrap();
    assert_eq!(terminate(&mut running, LIMIT).unwrap(), Some(0));

    let log = json_log(&service).unwrap();
    let find = |part: &str| {
        let has = |record: &&serde_json::Value| record["message"].to_string().contains(part);
        let found = log.iter().find(has);
        found
            .ok_or_else(|| format!("no {part:?} in {log:?}"))
            .unwrap()
    };
    let reload = find("Settings reloaded: default_image.");
    assert_eq!(reload["level"], "info");
    assert!(reload.get("registration").is_none(), "{reload}");
    assert_eq!(find("not reloaded")["level"], "error");
}

#[test]
fn a_start_that_fails_tells_why_in_the_format_of_the_log() {
    let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = held.local_addr().unwrap();
    let no_login = "web_listen = \"127.0.0.1:0\"\n".to_owned();
    let held_address = format!("metrics_listen = \"{address}\"\n");
    let reasons = ["openrunner web-password".to_owned(), address.to_string()];
    for (setting, reason) in [no_login, held_address].iter().zip(reasons) {
        let service = Service::new().unwrap();
        let settings = format!("log_format = \"json\"\n{setting}");
        fs::write(service.path("config.toml"), settings).unwrap();
        let mut running = service.start(&service.path("link")).unwrap();
        assert_eq!(running.0.wait().unwrap().code(), Some(1));
        let log = json_log(&service).unwrap();
        let last = log.last().unwrap();
        assert_eq!(last["level"], "error", "{last}");
        let message = last["message"].as_str().unwrap();
        assert!(message.contains(&reason), "{message}");
    }
}

/// Whether the process `id` is gone within a few seconds.
fn is_gone(id: &str) -> io::Result<bool> {
    for _ in 0..100 {
        let asked = Command::new("kill")
            .args(["-0", id])
            .stderr(Stdio::null())
            .status()?;
        if !asked.success() {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(false)
}

/// The admin must see that the service is alive while it cleans up, and a
/// stop must not wait for the clean-up.
#[test]
fn the_web_interface_answers_and_a_stop_works_while_the_start_cleans_up() {
    let password = "correct horse battery staple";
    for released in [true, false] {
        let service = Service::new().unwrap();
        let hash = service.password_line(password).unwrap();
        service.write_web_settings(&hash).unwrap();
        let mut running = service.start_cleaning().unwrap();
        service
            .wait_until_shown("No job is taken until this is done.", 1)
            .unwrap();
        let address = service.web_address().unwrap();
        let cookie = login(&address, password).unwrap().unwrap();
        let head = format!("GET /api/status HTTP/1.1\r\nCookie: {cookie}");
        let shown = ask(&address, &head, "").unwrap();
        assert!(shown.contains("\"link\":\"starting\""), "{shown}");
        let started = Instant::now();
        while !service.path("bin/pid").exists() && started.elapsed() < LIMIT {
            std::thread::sleep(Duration::from_millis(20));
        }
        let docker = fs::read_to_string(service.path("bin/pid")).unwrap();
        let log = fs::read_to_string(service.path("out.log")).unwrap();
        assert!(!log.contains("[example]"), "{log}");
        if released {
            fs::write(service.path("bin/released"), "").unwrap();
            service.wait_until_serving().unwrap();
        } else {
            let ended = terminate(&mut running, Duration::from_secs(5)).unwrap();
            assert_eq!(ended, Some(0));
            assert!(is_gone(docker.trim()).unwrap());
        }
    }
}

/// The new version must not start while the clean-up of the old one runs.
#[test]
fn a_version_installed_during_the_clean_up_runs_after_it() {
    let service = Service::new().unwrap();
    let running = service.start_cleaning().unwrap();
    service
        .wait_until_shown("No job is taken until this is done.", 1)
        .unwrap();
    service.install_next().unwrap();
    service.wait_until_shown("A new version", 1).unwrap();
    assert_eq!(service.next_log(Duration::from_secs(1)).unwrap(), None);
    fs::write(service.path("bin/released"), "").unwrap();
    let expected = format!("{} run\n", running.0.id());
    assert_eq!(service.next_log(LIMIT).unwrap(), Some(expected));
}

#[test]
fn a_process_without_a_registration_waits_for_one_and_outlives_it() {
    let service = Service::new().unwrap();
    fs::remove_dir_all(service.path("registrations")).unwrap();
    let mut running = service.start(&service.path("link")).unwrap();
    service
        .wait_until_shown("No registration to serve.", 1)
        .unwrap();
    // The process finds the registration by itself.
    service.register().unwrap();
    service.wait_until_serving().unwrap();
    fs::remove_dir_all(service.path("registrations/example")).unwrap();
    let reloaded = service.reload().unwrap();
    assert_eq!(reloaded.status.code(), Some(0), "{reloaded:?}");
    let shown = String::from_utf8(reloaded.stdout).unwrap();
    assert!(
        shown.contains("Registration example was removed"),
        "{shown}"
    );
    service
        .wait_until_shown("No registration to serve.", 2)
        .unwrap();
    // A stop signal ends it with success.
    let stopped = Command::new("kill")
        .args(["-TERM", &running.0.id().to_string()])
        .status()
        .unwrap();
    assert!(stopped.success());
    assert_eq!(running.0.wait().unwrap().code(), Some(0));
}

#[test]
fn a_process_whose_only_registration_is_broken_keeps_running_and_can_restart() {
    let service = Service::new().unwrap();
    let file = service.path("registrations/example/.runner");
    fs::write(&file, "{ not json").unwrap();
    let mut running = service.start(&service.path("link")).unwrap();
    service
        .wait_until_shown("[example] It is tried again in 60 seconds.", 1)
        .unwrap();
    let log = fs::read_to_string(service.path("out.log")).unwrap();
    assert!(
        log.contains("[example] ") && log.contains(".runner"),
        "{log}"
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), "{ not json");
    assert!(running.0.try_wait().unwrap().is_none());
    // A new version may be what repairs it.
    service.install_next().unwrap();
    let expected = format!("{} run\n", running.0.id());
    assert_eq!(service.next_log(LIMIT).unwrap(), Some(expected));
}

#[test]
fn a_process_not_started_through_the_link_keeps_running() {
    let service = Service::new().unwrap();
    let copy = service.path("copy");
    fs::copy(env!("CARGO_BIN_EXE_openrunner"), &copy).unwrap();
    let mut running = service.start(&copy).unwrap();
    service.wait_until_serving().unwrap();
    service.install_next().unwrap();
    // Longer than two looks at the link.
    assert_eq!(service.next_log(Duration::from_secs(12)).unwrap(), None);
    assert!(running.0.try_wait().unwrap().is_none());
}
