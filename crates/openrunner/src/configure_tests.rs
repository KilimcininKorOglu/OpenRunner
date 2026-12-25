use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use openrunner_testkit::TlsMock;
use serde_json::{Value, json};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, ResponseTemplate};

use super::*;
use crate::registration::{CREDENTIALS_FILE, RSA_PARAMS_FILE, RUNNER_FILE, RegistrationDir};

const TENANT: &str = include_str!(
    "../../../tests/fixtures/protocol/official/post-actions-runner-registration-200.json"
);
const CONNECTION: &str =
    include_str!("../../../tests/fixtures/protocol/official/get-apis-connectionData-200.json");
const POOLS: &str = include_str!(
    "../../../tests/fixtures/protocol/official/get-apis-distributedtask-pools-200.json"
);
pub(crate) const NO_AGENT: &str = include_str!(
    "../../../tests/fixtures/protocol/official/get-apis-distributedtask-pools-agents-200.json"
);
pub(crate) const EXISTING: &str = include_str!(
    "../../../tests/fixtures/protocol/official/get-apis-distributedtask-pools-agents-200-existing.json"
);
pub(crate) const ADD: &str = include_str!(
    "../../../tests/fixtures/protocol/official/post-apis-distributedtask-pools-agents-200.json"
);
pub(crate) const REPLACE: &str = include_str!(
    "../../../tests/fixtures/protocol/official/put-apis-distributedtask-pools-agents-200.json"
);
pub(crate) const PAT_TOKEN: &str = include_str!(
    "../../../tests/fixtures/protocol/source/post-repos-actions-runners-registration-token.json"
);
const GROUPS: &str =
    include_str!("../../../tests/fixtures/protocol/source/get-actions-runner-groups.json");
const BY_NAME: &str =
    include_str!("../../../tests/fixtures/protocol/source/get-actions-runners-by-name.json");
const REGISTER: &str =
    include_str!("../../../tests/fixtures/protocol/source/post-actions-runners-register.json");

pub(crate) const URL: &str = "https://github.com/example-owner/example-repo";
pub(crate) const REPO_ACTIONS: &str = "/repos/example-owner/example-repo/actions";
pub(crate) const REGISTRATION_TOKEN: &str = "registration-value-for-tests";
const TYPED_TOKEN: &str = "typed-value-for-tests";
const TENANT_TOKEN: &str = "tenant-value-for-tests";
const TENANT_APIS: &str = "/example-tenant/_apis";
pub(crate) const NAME: &str = "example-runner";
/// The agents of the pool the recorded pool list marks internal and self-hosted.
pub(crate) const POOL_AGENTS: &str = "/example-tenant/_apis/distributedtask/pools/4/agents";
pub(crate) const SEARCH: &str = "/example-tenant/_apis/distributedtask/pools/0/agents";
const ADD_CALL: &str = "POST /example-tenant/_apis/distributedtask/pools/4/agents";

pub(crate) fn body(text: &str) -> Value {
    let exchange: Value = serde_json::from_str(text).unwrap();
    exchange["response"]["body"].clone()
}

pub(crate) fn answer(value: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(value)
}

/// What the user types and what the configure prints.
#[derive(Default)]
struct Transcript {
    input: VecDeque<String>,
    output: String,
    errors: Vec<String>,
    /// A write of this text fails.
    failing_write: Option<&'static str>,
    /// Created with a file inside when the work folder is asked.
    appears_at_work_prompt: Option<PathBuf>,
}

#[derive(Clone, Default)]
struct Console(Rc<RefCell<Transcript>>);

impl Console {
    fn output(&self) -> String {
        self.0.borrow().output.clone()
    }

    fn errors(&self) -> Vec<String> {
        self.0.borrow().errors.clone()
    }
}

impl Terminal for Console {
    fn write(&mut self, text: &str) -> io::Result<()> {
        let mut transcript = self.0.borrow_mut();
        if transcript.failing_write == Some(text) {
            return Err(io::Error::other("the terminal is gone"));
        }
        transcript.output.push_str(text);
        Ok(())
    }

    fn write_error(&mut self, line: &str) -> io::Result<()> {
        self.0.borrow_mut().errors.push(line.to_owned());
        Ok(())
    }

    fn read_line(&mut self) -> io::Result<Option<String>> {
        let mut transcript = self.0.borrow_mut();
        if transcript
            .output
            .ends_with("Enter name of work folder: [press Enter for _work] ")
            && let Some(dir) = transcript.appears_at_work_prompt.take()
        {
            fs::create_dir_all(&dir)?;
            fs::write(dir.join("keep"), b"other")?;
        }
        Ok(transcript.input.pop_front())
    }

    fn read_secret(&mut self) -> io::Result<Option<String>> {
        self.read_line()
    }
}

pub(crate) fn host() -> Host {
    Host {
        default_name: "example-host".to_owned(),
        version: "3.0.0".to_owned(),
        os: "Linux".to_owned(),
        os_description: "Linux 6.1.0".to_owned(),
        architecture: "ARM64".to_owned(),
        label: "openrunner".to_owned(),
    }
}

pub(crate) fn no_wait() -> Duration {
    Duration::ZERO
}

pub(crate) fn no_pause(_: Duration) -> Duration {
    Duration::ZERO
}

/// Runs `configure`; a configure that asks again on the same answers or
/// defaults would never end, so it fails the test after ten seconds.
async fn run(configure: Configure<Console>) -> Result<PathBuf, ConfigureError> {
    tokio::time::timeout(Duration::from_secs(10), configure.run())
        .await
        .expect("the configure asked again")
}

/// A configure against `tls` that keeps its registrations in `data`.
fn configure(
    tls: &TlsMock,
    data: &Path,
    args: &[(&str, &str)],
    flags: &[&str],
    input: &[&str],
) -> (Configure<Console>, Console) {
    let console = Console::default();
    console.0.borrow_mut().input = input.iter().map(|line| (*line).to_owned()).collect();
    let args: Vec<(String, String)> = args
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    let flags = flags.iter().map(|flag| (*flag).to_owned());
    let command = CommandSettings::new(args, flags, Vec::new(), console.clone());
    let configure = Configure {
        command,
        api: Api::with_base(tls.url("/"), no_wait),
        client: tls
            .trusting(openrunner_protocol::http::client_builder())
            .build()
            .unwrap(),
        store: Registrations::new(data),
        host: host(),
        registration: None,
        replace_only: None,
        policy: openrunner_protocol::vss::CONNECTION,
        pause: no_pause,
    };
    (configure, console)
}

const ARGS: [(&str, &str); 3] = [("url", URL), ("token", REGISTRATION_TOKEN), ("name", NAME)];

/// `ARGS` with `extra`.
fn args_with<'a>(extra: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    ARGS.iter().chain(extra).copied().collect()
}

pub(crate) async fn mount(tls: &TlsMock, verb: &str, at: &str, response: ResponseTemplate) {
    Mock::given(method(verb))
        .and(path(at))
        .respond_with(response)
        .mount(tls.server())
        .await;
}

/// `response` for the first call only; later calls fall through.
async fn mount_once(tls: &TlsMock, verb: &str, at: &str, response: ResponseTemplate) {
    Mock::given(method(verb))
        .and(path(at))
        .respond_with(response)
        .up_to_n_times(1)
        .with_priority(1)
        .mount(tls.server())
        .await;
}

/// runner-registration selecting the pipelines or the runner-admin path.
async fn tenant(tls: &TlsMock, runner_admin: bool) {
    let mut value = body(TENANT);
    value["url"] = json!(tls.url("/example-tenant/"));
    value["token"] = json!(TENANT_TOKEN);
    if runner_admin {
        value["use_v2_flow"] = json!(true);
    }
    mount(tls, "POST", "/actions/runner-registration", answer(value)).await;
}

/// The pipelines path up to the name search.
pub(crate) async fn pipelines(tls: &TlsMock) {
    pipelines_with_pools(tls, body(POOLS)).await;
}

/// The pipelines path up to the name search, with this pool list.
async fn pipelines_with_pools(tls: &TlsMock, pools: Value) {
    tenant(tls, false).await;
    let connection = format!("{TENANT_APIS}/connectionData");
    mount(tls, "GET", &connection, answer(body(CONNECTION))).await;
    let at = format!("{TENANT_APIS}/distributedtask/pools");
    mount(tls, "GET", &at, answer(pools)).await;
}

/// The pipelines path where the name search finds no registration and the add
/// answers `added`.
pub(crate) async fn pipelines_adding(tls: &TlsMock, added: Value) {
    pipelines(tls).await;
    mount(tls, "GET", SEARCH, answer(body(NO_AGENT))).await;
    mount(tls, "POST", POOL_AGENTS, answer(added)).await;
}

pub(crate) async fn requests(tls: &TlsMock) -> Vec<wiremock::Request> {
    tls.server().received_requests().await.unwrap()
}

/// `METHOD /path` of each request, in order.
pub(crate) async fn calls(tls: &TlsMock) -> Vec<String> {
    requests(tls)
        .await
        .iter()
        .map(|request| format!("{} {}", request.method, request.url.path()))
        .collect()
}

fn read_json(path: &Path) -> Value {
    let text = fs::read_to_string(path).unwrap();
    serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap()
}

/// The entries of `data/registrations`; none when it does not exist.
pub(crate) fn registrations(data: &Path) -> Vec<String> {
    let mut names: Vec<String> = match fs::read_dir(data.join("registrations")) {
        Ok(entries) => entries
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("{error}"),
    };
    names.sort();
    names
}

#[tokio::test(flavor = "current_thread")]
async fn the_pipelines_path_registers_and_writes_the_files_config_sh_writes() {
    let tls = TlsMock::start().await;
    pipelines_adding(&tls, body(ADD)).await;
    let data = tempfile::tempdir().unwrap();
    let (configure, _) = configure(&tls, data.path(), &ARGS, &["unattended"], &[]);
    let dir = run(configure).await.unwrap();

    assert_eq!(dir, data.path().join("registrations").join(NAME));
    assert_eq!(
        calls(&tls).await,
        [
            "POST /actions/runner-registration",
            "GET /example-tenant/_apis/connectionData",
            "GET /example-tenant/_apis/distributedtask/pools",
            "GET /example-tenant/_apis/distributedtask/pools/0/agents",
            ADD_CALL,
        ]
    );
    // The name is the one given; the server answered another.
    let added = body(ADD);
    assert_ne!(added["name"], NAME);
    assert_eq!(
        read_json(&dir.join(RUNNER_FILE)),
        json!({
            "isHostedServer": true,
            "agentId": 1,
            "agentName": NAME,
            "poolId": 4,
            "poolName": "example-7281fd9bd278",
            "serverUrl": tls.url("/example-tenant/"),
            "gitHubUrl": URL,
            "workFolder": "_work",
            "useV2Flow": true,
            "serverUrlV2": "https://broker.actions.githubusercontent.com/",
        })
    );
    assert_eq!(
        read_json(&dir.join(CREDENTIALS_FILE)),
        json!({
            "scheme": "OAuth",
            "data": {
                "clientId": added["authorization"]["clientId"],
                "authorizationUrl": added["authorization"]["authorizationUrl"],
                "requireFipsCryptography": "True",
            },
        })
    );
    // The saved key is the one whose public half was sent.
    let sent: Value = serde_json::from_slice(&requests(&tls).await[4].body).unwrap();
    let rsa = crate::files::read_sealed(&dir.join(RSA_PARAMS_FILE)).unwrap();
    let rsa: Value = serde_json::from_str(&rsa).unwrap();
    assert_eq!(
        sent["authorization"]["publicKey"]["modulus"],
        rsa["modulus"]
    );
    assert_eq!(
        sent["authorization"]["publicKey"]["exponent"],
        rsa["exponent"]
    );
    assert_eq!(sent["name"], NAME);
    RegistrationDir::new(&dir).load().unwrap();
    assert_eq!(registrations(data.path()), [NAME]);
}

#[tokio::test(flavor = "current_thread")]
async fn the_runner_admin_path_uses_runner_groups_and_register() {
    let tls = TlsMock::start().await;
    tenant(&tls, true).await;
    let groups = format!("{REPO_ACTIONS}/runner-groups");
    mount(&tls, "GET", &groups, answer(body(GROUPS))).await;
    let runners = format!("{REPO_ACTIONS}/runners");
    mount(&tls, "GET", &runners, answer(body(BY_NAME))).await;
    let registered = body(REGISTER);
    let register = "/actions/runners/register";
    mount(&tls, "POST", register, answer(registered.clone())).await;
    let data = tempfile::tempdir().unwrap();
    let (configure, _) = configure(&tls, data.path(), &ARGS, &["unattended"], &[]);
    let dir = run(configure).await.unwrap();

    // No connection check on this path.
    assert_eq!(
        calls(&tls).await,
        [
            "POST /actions/runner-registration",
            "GET /repos/example-owner/example-repo/actions/runner-groups",
            "GET /repos/example-owner/example-repo/actions/runners",
            "POST /actions/runners/register",
        ]
    );
    let runner = read_json(&dir.join(RUNNER_FILE));
    assert_eq!(runner["agentId"], 1);
    assert_eq!(runner["poolId"], 1);
    assert_eq!(runner["poolName"], "Default");
    assert_eq!(runner["useV2Flow"], true);
    assert_eq!(runner["useRunnerAdminFlow"], true);
    let authorization = &registered["authorization"];
    assert_eq!(runner["serverUrlV2"], authorization["server_url"]);
    let credentials = read_json(&dir.join(CREDENTIALS_FILE));
    assert_eq!(
        credentials["data"]["authorizationUrl"],
        authorization["authorization_url"]
    );
    assert_eq!(credentials["data"]["clientId"], authorization["client_id"]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_pat_gets_the_registration_token_without_a_prompt() {
    let tls = TlsMock::start().await;
    pipelines_adding(&tls, body(ADD)).await;
    let mut token = body(PAT_TOKEN);
    token["token"] = json!(REGISTRATION_TOKEN);
    let at = format!("{REPO_ACTIONS}/runners/registration-token");
    mount(&tls, "POST", &at, answer(token)).await;
    let data = tempfile::tempdir().unwrap();
    let args = [("url", URL), ("pat", "pat-value-for-tests"), ("name", NAME)];
    let (configure, _) = configure(&tls, data.path(), &args, &["unattended"], &[]);
    run(configure).await.unwrap();
    let requests = requests(&tls).await;
    assert_eq!(requests[0].url.path(), at);
    // The token from the PAT goes to runner-registration.
    assert_eq!(
        requests[1].headers["authorization"],
        format!("RemoteAuth {REGISTRATION_TOKEN}").as_str()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn an_existing_runner_without_replace_ends_an_unattended_configure() {
    let tls = TlsMock::start().await;
    pipelines(&tls).await;
    mount(&tls, "GET", SEARCH, answer(body(EXISTING))).await;
    let data = tempfile::tempdir().unwrap();
    let (configure, console) = configure(&tls, data.path(), &ARGS, &["unattended"], &[]);
    let error = run(configure).await.unwrap_err();
    // A registration with the name exists already.
    assert_eq!(
        error.to_string(),
        "A runner exists with the same name example-runner."
    );
    assert!(
        console
            .output()
            .contains("A runner exists with the same name\n")
    );
    assert_eq!(calls(&tls).await.len(), 4);
    assert_eq!(registrations(data.path()), Vec::<String>::new());
}

#[tokio::test(flavor = "current_thread")]
async fn replace_puts_the_found_runner_and_keeps_the_given_name() {
    let tls = TlsMock::start().await;
    pipelines(&tls).await;
    mount(&tls, "GET", SEARCH, answer(body(EXISTING))).await;
    let at = format!("{POOL_AGENTS}/36");
    mount(&tls, "PUT", &at, answer(body(REPLACE))).await;
    let data = tempfile::tempdir().unwrap();
    let flags = ["unattended", "replace"];
    let (configure, console) = configure(&tls, data.path(), &ARGS, &flags, &[]);
    let dir = run(configure).await.unwrap();
    assert_eq!(
        calls(&tls).await.last().map(String::as_str),
        Some("PUT /example-tenant/_apis/distributedtask/pools/4/agents/36")
    );
    let runner = read_json(&dir.join(RUNNER_FILE));
    assert_eq!(runner["agentId"], 36);
    assert_eq!(runner["agentName"], NAME);
    assert!(
        console
            .output()
            .contains("Successfully replaced the runner\n")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_declined_replace_asks_the_name_again() {
    let tls = TlsMock::start().await;
    pipelines(&tls).await;
    for (name, found) in [(NAME, EXISTING), ("second-runner", NO_AGENT)] {
        Mock::given(method("GET"))
            .and(path(SEARCH))
            .and(query_param("agentName", name))
            .respond_with(answer(body(found)))
            .mount(tls.server())
            .await;
    }
    mount(&tls, "POST", POOL_AGENTS, answer(body(ADD))).await;
    let data = tempfile::tempdir().unwrap();
    let args = [("url", URL), ("token", REGISTRATION_TOKEN), ("name", NAME)];
    // Group, labels, replace, then name and labels again, then work folder.
    let input = ["", "", "n", "second-runner", "", ""];
    let (configure, console) = configure(&tls, data.path(), &args, &[], &input);
    let dir = run(configure).await.unwrap();
    assert_eq!(
        read_json(&dir.join(RUNNER_FILE))["agentName"],
        "second-runner"
    );
    assert_eq!(registrations(data.path()), ["second-runner"]);
    let output = console.output();
    assert!(
        output
            .contains("Would you like to replace the existing runner? (Y/N) [press Enter for N] ")
    );
    assert!(output.contains("Enter the name of runner: [press Enter for example-host] "));
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_add_is_reported_and_asks_the_name_again() {
    let tls = TlsMock::start().await;
    pipelines(&tls).await;
    mount(&tls, "GET", SEARCH, answer(body(NO_AGENT))).await;
    mount_once(&tls, "POST", POOL_AGENTS, ResponseTemplate::new(400)).await;
    mount(&tls, "POST", POOL_AGENTS, answer(body(ADD))).await;
    let data = tempfile::tempdir().unwrap();
    // Group, labels, then name and labels again, then work folder.
    let input = ["", "", NAME, "", ""];
    let (configure, console) = configure(&tls, data.path(), &ARGS, &[], &input);
    run(configure).await.unwrap();
    let errors = console.errors();
    assert_eq!(
        errors.last().map(String::as_str),
        Some("Failed to add the runner. Try again or ctrl-c to quit")
    );
    let adds = calls(&tls).await.iter().filter(|c| *c == ADD_CALL).count();
    assert_eq!(adds, 2);
    // The staging directory of the failed add is gone.
    assert_eq!(registrations(data.path()), [NAME]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_add_ends_an_unattended_configure_without_files() {
    let tls = TlsMock::start().await;
    pipelines(&tls).await;
    mount(&tls, "GET", SEARCH, answer(body(NO_AGENT))).await;
    mount(&tls, "POST", POOL_AGENTS, ResponseTemplate::new(400)).await;
    let data = tempfile::tempdir().unwrap();
    let (configure, _) = configure(&tls, data.path(), &ARGS, &["unattended"], &[]);
    let error = run(configure).await.unwrap_err();
    assert!(matches!(error, ConfigureError::Agent(_)), "{error}");
    assert_eq!(registrations(data.path()), Vec::<String>::new());
}

#[tokio::test(flavor = "current_thread")]
async fn an_unusable_answer_names_the_runner_and_leaves_no_files() {
    let tls = TlsMock::start().await;
    let mut added = body(ADD);
    added
        .as_object_mut()
        .unwrap()
        .remove("authorization")
        .unwrap();
    pipelines_adding(&tls, added).await;
    let data = tempfile::tempdir().unwrap();
    let (configure, _) = configure(&tls, data.path(), &ARGS, &["unattended"], &[]);
    let error = run(configure).await.unwrap_err().to_string();
    assert!(
        error.starts_with("runner example-3840f2384c08 (id 1) is registered in runner group 4"),
        "{error}"
    );
    assert_eq!(registrations(data.path()), Vec::<String>::new());
}

#[tokio::test(flavor = "current_thread")]
async fn an_existing_directory_without_replace_stops_before_the_add() {
    let tls = TlsMock::start().await;
    pipelines_adding(&tls, body(ADD)).await;
    let data = tempfile::tempdir().unwrap();
    let existing = data.path().join("registrations").join(NAME);
    fs::create_dir_all(&existing).unwrap();
    fs::write(existing.join("keep"), b"other").unwrap();
    let (configure, _) = configure(&tls, data.path(), &ARGS, &["unattended"], &[]);
    let error = run(configure).await.unwrap_err();
    assert!(
        matches!(error, ConfigureError::Store(StoreError::Exists { .. })),
        "{error}"
    );
    assert!(!calls(&tls).await.iter().any(|call| call == ADD_CALL));
    assert_eq!(fs::read(existing.join("keep")).unwrap(), b"other");
    assert_eq!(registrations(data.path()), [NAME]);
}

#[tokio::test(flavor = "current_thread")]
async fn replace_writes_over_an_existing_directory() {
    let tls = TlsMock::start().await;
    pipelines_adding(&tls, body(ADD)).await;
    let data = tempfile::tempdir().unwrap();
    let existing = data.path().join("registrations").join(NAME);
    fs::create_dir_all(&existing).unwrap();
    fs::write(existing.join("keep"), b"other").unwrap();
    let flags = ["unattended", "replace"];
    let (configure, _) = configure(&tls, data.path(), &ARGS, &flags, &[]);
    let dir = run(configure).await.unwrap();
    assert!(!dir.join("keep").exists());
    RegistrationDir::new(&dir).load().unwrap();
    assert_eq!(registrations(data.path()), [NAME]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_connection_check_asks_the_url_and_token_again() {
    let tls = TlsMock::start().await;
    let connection = format!("{TENANT_APIS}/connectionData");
    mount_once(&tls, "GET", &connection, ResponseTemplate::new(401)).await;
    pipelines_adding(&tls, body(ADD)).await;
    let data = tempfile::tempdir().unwrap();
    // URL and token again, then group, labels and work folder.
    let input = [URL, TYPED_TOKEN, "", "", ""];
    let (configure, console) = configure(&tls, data.path(), &ARGS, &[], &input);
    run(configure).await.unwrap();
    let errors = console.errors();
    assert_eq!(
        errors.get(1).map(String::as_str),
        Some("Failed to connect.  Try again or ctrl-c to quit")
    );
    let requests = requests(&tls).await;
    let tokens: Vec<_> = requests
        .iter()
        .filter(|request| request.url.path() == "/actions/runner-registration")
        .map(|request| request.headers["authorization"].clone())
        .collect();
    assert_eq!(
        tokens,
        [
            format!("RemoteAuth {REGISTRATION_TOKEN}"),
            format!("RemoteAuth {TYPED_TOKEN}")
        ]
    );
    // No token reaches the terminal.
    let printed = format!("{}{}", console.output(), errors.join("\n"));
    for secret in [REGISTRATION_TOKEN, TYPED_TOKEN, TENANT_TOKEN] {
        assert!(!printed.contains(secret), "{printed}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_connection_check_ends_an_unattended_configure() {
    let tls = TlsMock::start().await;
    let connection = format!("{TENANT_APIS}/connectionData");
    mount_once(&tls, "GET", &connection, ResponseTemplate::new(401)).await;
    pipelines_adding(&tls, body(ADD)).await;
    let data = tempfile::tempdir().unwrap();
    let (configure, _) = configure(&tls, data.path(), &ARGS, &["unattended"], &[]);
    let error = run(configure).await.unwrap_err();
    assert!(matches!(error, ConfigureError::Request(_)), "{error}");
    assert_eq!(calls(&tls).await.len(), 2);
    assert_eq!(registrations(data.path()), Vec::<String>::new());
}

// The retry policy of the pipelines calls: GITHUB_ACTIONS_RUNNER_HTTP_RETRY
// retries plus the first attempt.

/// How often `verb path` was sent.
async fn sent(tls: &TlsMock, verb: &str, at: &str) -> usize {
    let call = format!("{verb} {at}");
    calls(tls)
        .await
        .iter()
        .filter(|sent| **sent == call)
        .count()
}

#[tokio::test(flavor = "current_thread")]
async fn the_connection_check_retries_as_the_policy_says() {
    let tls = TlsMock::start().await;
    tenant(&tls, false).await;
    let connection = format!("{TENANT_APIS}/connectionData");
    mount(&tls, "GET", &connection, ResponseTemplate::new(503)).await;
    let data = tempfile::tempdir().unwrap();
    let (mut configure, _) = configure(&tls, data.path(), &ARGS, &["unattended"], &[]);
    configure.policy = openrunner_protocol::vss::Policy::connection(5);
    let error = run(configure).await.unwrap_err();
    assert!(matches!(error, ConfigureError::Request(_)), "{error}");
    assert_eq!(sent(&tls, "GET", &connection).await, 6);
    assert_eq!(registrations(data.path()), Vec::<String>::new());
}

#[tokio::test(flavor = "current_thread")]
async fn the_registration_calls_retry_as_the_policy_says() {
    let tls = TlsMock::start().await;
    tenant(&tls, false).await;
    let connection = format!("{TENANT_APIS}/connectionData");
    mount(&tls, "GET", &connection, answer(body(CONNECTION))).await;
    let pools = format!("{TENANT_APIS}/distributedtask/pools");
    mount(&tls, "GET", &pools, ResponseTemplate::new(503)).await;
    let data = tempfile::tempdir().unwrap();
    let (mut configure, _) = configure(&tls, data.path(), &ARGS, &["unattended"], &[]);
    configure.policy = openrunner_protocol::vss::Policy::connection(5);
    let error = run(configure).await.unwrap_err();
    assert!(matches!(error, ConfigureError::Request(_)), "{error}");
    assert_eq!(sent(&tls, "GET", &pools).await, 6);
    assert_eq!(registrations(data.path()), Vec::<String>::new());
}

#[tokio::test(flavor = "current_thread")]
async fn flags_and_the_work_folder_reach_the_server_and_the_files() {
    let tls = TlsMock::start().await;
    let mut added = body(ADD);
    added["ephemeral"] = json!(true);
    added["disableUpdate"] = json!(true);
    pipelines_adding(&tls, added).await;
    let data = tempfile::tempdir().unwrap();
    let args = args_with(&[("work", "custom-work")]);
    let flags = ["unattended", "ephemeral", "disableupdate"];
    let (configure, _) = configure(&tls, data.path(), &args, &flags, &[]);
    let dir = run(configure).await.unwrap();
    let sent: Value = serde_json::from_slice(&requests(&tls).await[4].body).unwrap();
    assert_eq!(
        (&sent["ephemeral"], &sent["disableUpdate"]),
        (&json!(true), &json!(true))
    );
    let runner = read_json(&dir.join(RUNNER_FILE));
    assert_eq!(runner["ephemeral"], true);
    assert_eq!(runner["disableUpdate"], true);
    assert_eq!(runner["workFolder"], "custom-work");
}

#[tokio::test(flavor = "current_thread")]
async fn no_default_labels_without_labels_ends_before_the_add() {
    let tls = TlsMock::start().await;
    pipelines_adding(&tls, body(ADD)).await;
    let data = tempfile::tempdir().unwrap();
    let flags = ["unattended", "no-default-labels"];
    let (configure, _) = configure(&tls, data.path(), &ARGS, &flags, &[]);
    let error = run(configure).await.unwrap_err();
    assert!(matches!(error, ConfigureError::Labels(_)), "{error}");
    assert!(!calls(&tls).await.iter().any(|call| call == ADD_CALL));
    assert_eq!(registrations(data.path()), Vec::<String>::new());
}

#[tokio::test(flavor = "current_thread")]
async fn labels_reach_the_add_after_the_system_labels() {
    let tls = TlsMock::start().await;
    pipelines_adding(&tls, body(ADD)).await;
    let data = tempfile::tempdir().unwrap();
    let args = args_with(&[("labels", "gpu,large")]);
    let (configure, _) = configure(&tls, data.path(), &args, &["unattended"], &[]);
    run(configure).await.unwrap();
    let sent: Value = serde_json::from_slice(&requests(&tls).await[4].body).unwrap();
    let names: Vec<&str> = sent["labels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|label| label["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "self-hosted",
            "Linux",
            "ARM64",
            "openrunner",
            "gpu",
            "large"
        ]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn macos_host_sends_macos_arm64_system_labels() {
    let tls = TlsMock::start().await;
    pipelines_adding(&tls, body(ADD)).await;
    let Ok(data) = tempfile::tempdir() else {
        panic!("tempdir");
    };
    let mut mac_host = host();
    mac_host.os = "macOS".to_owned();
    mac_host.os_description = "Darwin 24.3.0".to_owned();
    let (mut cfg, _) = configure(&tls, data.path(), &ARGS, &["unattended"], &[]);
    cfg.host = mac_host;
    assert!(run(cfg).await.is_ok());
    let Ok(sent) = serde_json::from_slice::<Value>(&requests(&tls).await[4].body) else {
        panic!("valid json");
    };
    let Some(items) = sent["labels"].as_array() else {
        panic!("labels array");
    };
    let names: Vec<&str> = items
        .iter()
        .filter_map(|label| label["name"].as_str())
        .collect();
    assert_eq!(names, ["self-hosted", "macOS", "ARM64", "openrunner"]);
}

#[tokio::test(flavor = "current_thread")]
async fn the_registration_directory_may_differ_from_the_runner_name() {
    let tls = TlsMock::start().await;
    pipelines_adding(&tls, body(ADD)).await;
    let data = tempfile::tempdir().unwrap();
    let (mut configure, _) = configure(&tls, data.path(), &ARGS, &["unattended"], &[]);
    configure.registration = Some("repo-a".to_owned());
    let dir = run(configure).await.unwrap();
    assert_eq!(dir, data.path().join("registrations/repo-a"));
    assert_eq!(read_json(&dir.join(RUNNER_FILE))["agentName"], NAME);
}

#[tokio::test(flavor = "current_thread")]
async fn an_existing_registration_directory_stops_before_any_request() {
    let tls = TlsMock::start().await;
    pipelines_adding(&tls, body(ADD)).await;
    let data = tempfile::tempdir().unwrap();
    let existing = data.path().join("registrations/repo-a");
    fs::create_dir_all(&existing).unwrap();
    // Interactive: a check inside the add loop would ask for a registration name
    // again and again, while the directory name stays the same.
    let (mut configure, _) = configure(&tls, data.path(), &ARGS, &[], &[]);
    configure.registration = Some("repo-a".to_owned());
    let error = run(configure).await.unwrap_err();
    assert!(
        matches!(error, ConfigureError::Store(StoreError::Exists { .. })),
        "{error}"
    );
    assert_eq!(calls(&tls).await, Vec::<String>::new());
    assert_eq!(registrations(data.path()), ["repo-a"]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_registration_name_that_is_never_listed_stops_before_any_request() {
    let tls = TlsMock::start().await;
    pipelines_adding(&tls, body(ADD)).await;
    let data = tempfile::tempdir().unwrap();
    let (mut configure, _) = configure(&tls, data.path(), &ARGS, &["unattended"], &[]);
    configure.registration = Some(".repo-a".to_owned());
    let error = run(configure).await.unwrap_err();
    assert!(
        matches!(error, ConfigureError::Store(StoreError::BadName(_))),
        "{error}"
    );
    assert_eq!(calls(&tls).await, Vec::<String>::new());
    assert!(!data.path().join("registrations").exists());
}

#[tokio::test(flavor = "current_thread")]
async fn an_unknown_runner_group_ends_the_configure() {
    let tls = TlsMock::start().await;
    pipelines_adding(&tls, body(ADD)).await;
    let data = tempfile::tempdir().unwrap();
    let args = args_with(&[("runnergroup", "missing")]);
    let (configure, _) = configure(&tls, data.path(), &args, &["unattended"], &[]);
    let error = run(configure).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "could not find any self-hosted runner group named \"missing\""
    );
    assert_eq!(calls(&tls).await.len(), 3);
}

#[tokio::test(flavor = "current_thread")]
async fn the_token_url_migration_reaches_the_credentials() {
    let tls = TlsMock::start().await;
    let mut added = body(ADD);
    added["properties"]["EnableAuthMigrationByDefault"] =
        json!({"$type": "System.Boolean", "$value": true});
    added["properties"]["AuthorizationUrlV2"] =
        json!({"$type": "System.String", "$value": "https://token.example.com/v2"});
    pipelines_adding(&tls, added).await;
    let data = tempfile::tempdir().unwrap();
    let (configure, _) = configure(&tls, data.path(), &ARGS, &["unattended"], &[]);
    let dir = run(configure).await.unwrap();
    let data_keys = &read_json(&dir.join(CREDENTIALS_FILE))["data"];
    assert_eq!(data_keys["enableAuthMigrationByDefault"], "true");
    assert_eq!(
        data_keys["authorizationUrlV2"],
        "https://token.example.com/v2"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_false_fips_property_is_written_as_false() {
    let tls = TlsMock::start().await;
    let mut added = body(ADD);
    added["properties"]["RequireFipsCryptography"]["$value"] = json!(false);
    pipelines_adding(&tls, added).await;
    let data = tempfile::tempdir().unwrap();
    let (configure, _) = configure(&tls, data.path(), &ARGS, &["unattended"], &[]);
    let dir = run(configure).await.unwrap();
    // A bool is written as `True` or `False`.
    let credentials = read_json(&dir.join(CREDENTIALS_FILE));
    assert_eq!(credentials["data"]["requireFipsCryptography"], "False");
}

#[tokio::test(flavor = "current_thread")]
async fn an_interactive_configure_prints_what_config_sh_prints() {
    let tls = TlsMock::start().await;
    pipelines_adding(&tls, body(ADD)).await;
    let data = tempfile::tempdir().unwrap();
    // URL, token, then the defaults for group, name, labels and work folder.
    let input = [URL, TYPED_TOKEN, "", "", "", ""];
    let (configure, console) = configure(&tls, data.path(), &[], &[], &input);
    let dir = run(configure).await.unwrap();
    assert_eq!(dir, data.path().join("registrations/example-host"));
    let expected = [
        "\n# Authentication\n\n",
        "What is the URL of your repository? ",
        "What is your runner register token? ",
        "\n\u{221a} Connected to GitHub\n",
        "\n# Runner Registration\n\n",
        "Enter the name of the runner group to add this runner to: [press Enter for example-7281fd9bd278] \n",
        "Enter the name of runner: [press Enter for example-host] \n",
        "This runner will have the following labels: 'self-hosted', 'Linux', 'ARM64', 'openrunner' \n",
        "Enter any additional labels (ex. label-1,label-2): [press Enter to skip] \n",
        "\u{221a} Runner successfully added\n",
        "\n# Runner settings\n\n",
        "Enter name of work folder: [press Enter for _work] ",
        "\n\u{221a} Settings Saved.\n\n",
    ];
    assert_eq!(console.output(), expected.concat());
    assert_eq!(console.errors(), Vec::<String>::new());
}

#[tokio::test(flavor = "current_thread")]
async fn the_runner_admin_path_replaces_the_found_runner() {
    let tls = TlsMock::start().await;
    tenant(&tls, true).await;
    let groups = format!("{REPO_ACTIONS}/runner-groups");
    mount(&tls, "GET", &groups, answer(body(GROUPS))).await;
    let found = json!({"total_count": 1, "runners": [{"id": 7, "name": NAME}]});
    let runners = format!("{REPO_ACTIONS}/runners");
    mount(&tls, "GET", &runners, answer(found)).await;
    let register = "/actions/runners/register";
    mount(&tls, "POST", register, answer(body(REGISTER))).await;
    let data = tempfile::tempdir().unwrap();
    let flags = ["unattended", "replace"];
    let (configure, _) = configure(&tls, data.path(), &ARGS, &flags, &[]);
    run(configure).await.unwrap();
    let sent: Value = serde_json::from_slice(&requests(&tls).await[3].body).unwrap();
    assert_eq!(
        (&sent["runner_id"], &sent["replace"]),
        (&json!(7), &json!(true))
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_replace_answered_yes_writes_over_the_directory_and_retries_a_failure() {
    let tls = TlsMock::start().await;
    pipelines(&tls).await;
    mount(&tls, "GET", SEARCH, answer(body(EXISTING))).await;
    let at = format!("{POOL_AGENTS}/36");
    mount_once(&tls, "PUT", &at, ResponseTemplate::new(400)).await;
    mount(&tls, "PUT", &at, answer(body(REPLACE))).await;
    let data = tempfile::tempdir().unwrap();
    let existing = data.path().join("registrations").join(NAME);
    fs::create_dir_all(&existing).unwrap();
    fs::write(existing.join("keep"), b"other").unwrap();
    // Group, labels, yes; after the failure name, labels, yes; work folder.
    let input = ["", "", "y", NAME, "", "y", ""];
    let (configure, console) = configure(&tls, data.path(), &ARGS, &[], &input);
    let dir = run(configure).await.unwrap();
    assert_eq!(
        console.errors().last().map(String::as_str),
        Some("Failed to replace the runner.  Try again or ctrl-c to quit")
    );
    assert!(!dir.join("keep").exists());
    assert_eq!(read_json(&dir.join(RUNNER_FILE))["agentId"], 36);
    assert_eq!(registrations(data.path()), [NAME]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_failure_after_the_add_names_the_runner_and_leaves_no_files() {
    for failing in [
        "\u{221a} Runner successfully added\n",
        "\n# Runner settings\n\n",
    ] {
        let tls = TlsMock::start().await;
        pipelines_adding(&tls, body(ADD)).await;
        let data = tempfile::tempdir().unwrap();
        let (configure, console) = configure(&tls, data.path(), &ARGS, &["unattended"], &[]);
        console.0.borrow_mut().failing_write = Some(failing);
        let error = run(configure).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "runner example-runner (id 1) is registered in runner group 4, but its files were not saved: cannot use the terminal: the terminal is gone; remove it before you configure again",
            "{failing:?}"
        );
        assert_eq!(registrations(data.path()), Vec::<String>::new());
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_directory_that_appears_after_the_add_is_kept_and_named() {
    let tls = TlsMock::start().await;
    pipelines_adding(&tls, body(ADD)).await;
    let data = tempfile::tempdir().unwrap();
    let target = data.path().join("registrations").join(NAME);
    // Group, labels and work folder.
    let (configure, console) = configure(&tls, data.path(), &ARGS, &[], &["", "", ""]);
    console.0.borrow_mut().appears_at_work_prompt = Some(target.clone());
    let error = run(configure).await.unwrap_err();
    let ConfigureError::NotSaved {
        name,
        agent_id,
        source,
        ..
    } = error
    else {
        panic!("expected NotSaved, got {error}");
    };
    assert_eq!((name.as_str(), agent_id), (NAME, 1));
    assert!(
        matches!(*source, ConfigureError::Store(StoreError::Exists { .. })),
        "{source}"
    );
    assert_eq!(fs::read(target.join("keep")).unwrap(), b"other");
    assert_eq!(registrations(data.path()), [NAME]);
}

#[tokio::test(flavor = "current_thread")]
async fn without_a_self_hosted_group_the_group_is_not_asked() {
    let tls = TlsMock::start().await;
    let mut pools = body(POOLS);
    for pool in pools["value"].as_array_mut().unwrap() {
        pool["isHosted"] = json!(true);
    }
    pipelines_with_pools(&tls, pools).await;
    mount(&tls, "GET", SEARCH, answer(body(NO_AGENT))).await;
    mount(&tls, "POST", POOL_AGENTS, answer(body(ADD))).await;
    let data = tempfile::tempdir().unwrap();
    // Name, labels and work folder; no group.
    let input = [NAME, "", ""];
    let (configure, console) = configure(&tls, data.path(), &ARGS[..2], &[], &input);
    let dir = run(configure).await.unwrap();
    assert!(!console.output().contains("runner group"));
    // The internal pool.
    assert_eq!(read_json(&dir.join(RUNNER_FILE))["poolId"], 4);
}
