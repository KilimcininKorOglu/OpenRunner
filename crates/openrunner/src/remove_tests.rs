//! Expected behavior: the registration is deleted on GitHub with a remove
//! token, then its files are deleted, as in the recorded removal.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use openrunner_testkit::TlsMock;
use serde_json::{Value, json};
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, ResponseTemplate};

use super::*;

const TENANT: &str = include_str!(
    "../../../tests/fixtures/protocol/official/post-actions-runner-registration-200.json"
);
const CONNECTION: &str =
    include_str!("../../../tests/fixtures/protocol/official/get-apis-connectionData-200.json");
const NO_AGENT: &str = include_str!(
    "../../../tests/fixtures/protocol/official/get-apis-distributedtask-pools-agents-200.json"
);
const EXISTING: &str = include_str!(
    "../../../tests/fixtures/protocol/official/get-apis-distributedtask-pools-agents-200-existing.json"
);
const PAT_TOKEN: &str = include_str!(
    "../../../tests/fixtures/protocol/source/post-repos-actions-runners-registration-token.json"
);

const URL: &str = "https://github.com/example-owner/example-repo";
const REPO_ACTIONS: &str = "/repos/example-owner/example-repo/actions";
pub(crate) const REMOVE_TOKEN: &str = "remove-value-for-tests";
const TENANT_TOKEN: &str = "tenant-value-for-tests";
const TENANT_APIS: &str = "/example-tenant/_apis";
const NAME: &str = "example-runner";
/// The agent id in `.runner`; the recorded search answers id 36, and the
/// delete must take this one.
const AGENT_ID: u64 = 7;

fn body(text: &str) -> Value {
    let exchange: Value = serde_json::from_str(text).unwrap();
    exchange["response"]["body"].clone()
}

fn answer(value: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(value)
}

#[derive(Default)]
struct Transcript {
    input: VecDeque<String>,
    output: String,
    errors: Vec<String>,
    secret_reads: usize,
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
        self.0.borrow_mut().output.push_str(text);
        Ok(())
    }

    fn write_error(&mut self, line: &str) -> io::Result<()> {
        self.0.borrow_mut().errors.push(line.to_owned());
        Ok(())
    }

    fn read_line(&mut self) -> io::Result<Option<String>> {
        Ok(self.0.borrow_mut().input.pop_front())
    }

    fn read_secret(&mut self) -> io::Result<Option<String>> {
        self.0.borrow_mut().secret_reads += 1;
        self.read_line()
    }
}

fn no_wait() -> Duration {
    Duration::ZERO
}

fn no_pause(_: Duration) -> Duration {
    Duration::ZERO
}

fn remover(
    tls: &TlsMock,
    data: &Path,
    args: &[(&str, &str)],
    flags: &[&str],
    input: &[&str],
) -> (Remove<Console>, Console) {
    let console = Console::default();
    console.0.borrow_mut().input = input.iter().map(|line| (*line).to_owned()).collect();
    let args: Vec<(String, String)> = args
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    let flags = flags.iter().map(|flag| (*flag).to_owned());
    let remove = Remove {
        command: CommandSettings::new(args, flags, Vec::new(), console.clone()),
        api: Api::with_base(tls.url("/"), no_wait),
        client: tls
            .trusting(openrunner_protocol::http::client_builder())
            .build()
            .unwrap(),
        store: Registrations::new(data),
        policy: openrunner_protocol::vss::CONNECTION,
        pause: no_pause,
    };
    (remove, console)
}

/// Runs `remove` under a timeout: a prompt that asks again fails the test.
async fn run(remove: Remove<Console>) -> Result<(), RemoveError> {
    tokio::time::timeout(Duration::from_secs(10), remove.run())
        .await
        .expect("the removal asked again")
}

fn write_private(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

/// A registration as a configure leaves it: the three files, `.runner`
/// with `settings`.
pub(crate) fn registration(data: &Path, name: &str, settings: &Value) -> PathBuf {
    let dir = data.join("registrations").join(name);
    fs::create_dir_all(&dir).unwrap();
    write_private(&dir.join(".runner"), &settings.to_string());
    write_private(&dir.join(".credentials"), r#"{"scheme":"OAuth","data":{}}"#);
    write_private(&dir.join(".credentials_rsaparams"), "{}");
    dir
}

pub(crate) fn settings(runner_admin: bool) -> Value {
    let mut settings = json!({
        "agentId": AGENT_ID,
        "agentName": NAME,
        "poolId": 4,
        "serverUrl": "https://pipelines.example.com/example-tenant/",
        "gitHubUrl": URL,
        "workFolder": "_work",
        "useV2Flow": true,
    });
    if runner_admin {
        settings["useRunnerAdminFlow"] = json!(true);
    }
    settings
}

async fn mount(tls: &TlsMock, verb: &str, at: &str, response: ResponseTemplate) {
    Mock::given(method(verb))
        .and(path(at))
        .respond_with(response)
        .mount(tls.server())
        .await;
}

/// runner-registration for a removal, then the connection check.
pub(crate) async fn tenant(tls: &TlsMock) {
    exchange(tls).await;
    let connection = format!("{TENANT_APIS}/connectionData");
    mount(tls, "GET", &connection, answer(body(CONNECTION))).await;
}

/// runner-registration for a removal.
async fn exchange(tls: &TlsMock) {
    let mut value = body(TENANT);
    value["url"] = json!(tls.url("/example-tenant/"));
    value["token"] = json!(TENANT_TOKEN);
    Mock::given(method("POST"))
        .and(path("/actions/runner-registration"))
        .and(header(
            "Authorization",
            format!("RemoteAuth {REMOVE_TOKEN}").as_str(),
        ))
        .and(body_json(json!({ "url": URL, "runner_event": "remove" })))
        .respond_with(answer(value))
        .mount(tls.server())
        .await;
}

pub(crate) async fn search(tls: &TlsMock, found: Value) {
    Mock::given(method("GET"))
        .and(path(format!(
            "{TENANT_APIS}/distributedtask/pools/0/agents"
        )))
        .and(query_param("agentName", NAME))
        .respond_with(answer(found))
        .mount(tls.server())
        .await;
}

pub(crate) async fn delete(tls: &TlsMock) {
    let at = format!("{TENANT_APIS}/distributedtask/pools/0/agents/{AGENT_ID}");
    mount(tls, "DELETE", &at, ResponseTemplate::new(204)).await;
}

async fn calls(tls: &TlsMock) -> Vec<String> {
    tls.server()
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|request| format!("{} {}", request.method, request.url.path()))
        .collect()
}

pub(crate) fn files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = match fs::read_dir(dir) {
        Ok(entries) => entries
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("{error}"),
    };
    names.sort();
    names
}

pub(crate) const ALL_FILES: [&str; 3] = [".credentials", ".credentials_rsaparams", ".runner"];
const TOKEN_ARGS: [(&str, &str); 1] = [("token", REMOVE_TOKEN)];

#[tokio::test(flavor = "current_thread")]
async fn the_pipelines_path_deletes_the_runner_then_the_files() {
    let tls = TlsMock::start().await;
    tenant(&tls).await;
    search(&tls, body(EXISTING)).await;
    delete(&tls).await;
    let data = tempfile::tempdir().unwrap();
    let dir = registration(data.path(), "repo-a", &settings(false));
    let (remove, console) = remover(&tls, data.path(), &TOKEN_ARGS, &[], &[]);
    run(remove).await.unwrap();
    assert_eq!(
        calls(&tls).await,
        [
            "POST /actions/runner-registration",
            "GET /example-tenant/_apis/connectionData",
            "GET /example-tenant/_apis/distributedtask/pools/0/agents",
            "DELETE /example-tenant/_apis/distributedtask/pools/0/agents/7",
        ]
    );
    let expected = [
        "\n# Runner removal\n\n",
        "\n\u{221a} Runner removed successfully\n",
        "\u{221a} Removed .credentials\n",
        "\u{221a} Removed .runner\n",
        "\n",
    ];
    assert_eq!(console.output(), expected.concat());
    assert!(!dir.exists());
    assert_eq!(
        files(&data.path().join("registrations")),
        Vec::<String>::new()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_runner_the_server_does_not_know_is_skipped() {
    let tls = TlsMock::start().await;
    tenant(&tls).await;
    search(&tls, body(NO_AGENT)).await;
    let data = tempfile::tempdir().unwrap();
    let dir = registration(data.path(), "repo-a", &settings(false));
    let (remove, console) = remover(&tls, data.path(), &TOKEN_ARGS, &[], &[]);
    run(remove).await.unwrap();
    assert!(
        !calls(&tls)
            .await
            .iter()
            .any(|call| call.starts_with("DELETE"))
    );
    assert!(
        console.output().contains(
            "Does not exist. Skipping Removing runner from the server\n\n\u{221a} Runner removed successfully\n"
        ),
        "{}",
        console.output()
    );
    assert!(!dir.exists());
}

#[tokio::test(flavor = "current_thread")]
async fn the_runner_admin_path_deletes_with_the_remove_token_alone() {
    let tls = TlsMock::start().await;
    Mock::given(method("DELETE"))
        .and(path(format!("{REPO_ACTIONS}/runners/{AGENT_ID}")))
        .and(header(
            "Authorization",
            format!("RemoteAuth {REMOVE_TOKEN}").as_str(),
        ))
        .respond_with(ResponseTemplate::new(204))
        .mount(tls.server())
        .await;
    let data = tempfile::tempdir().unwrap();
    let dir = registration(data.path(), "repo-a", &settings(true));
    let (remove, _) = remover(&tls, data.path(), &TOKEN_ARGS, &[], &[]);
    run(remove).await.unwrap();
    assert_eq!(
        calls(&tls).await,
        ["DELETE /repos/example-owner/example-repo/actions/runners/7"]
    );
    assert!(!dir.exists());
}

#[tokio::test(flavor = "current_thread")]
async fn a_pat_is_exchanged_for_a_remove_token() {
    let tls = TlsMock::start().await;
    let mut token = body(PAT_TOKEN);
    token["token"] = json!(REMOVE_TOKEN);
    Mock::given(method("POST"))
        .and(path(format!("{REPO_ACTIONS}/runners/remove-token")))
        .respond_with(ResponseTemplate::new(201).set_body_json(token))
        .expect(1)
        .mount(tls.server())
        .await;
    tenant(&tls).await;
    search(&tls, body(EXISTING)).await;
    delete(&tls).await;
    let data = tempfile::tempdir().unwrap();
    registration(data.path(), "repo-a", &settings(false));
    let (remove, console) = remover(
        &tls,
        data.path(),
        &[("pat", "pat-value-for-tests")],
        &[],
        &[],
    );
    run(remove).await.unwrap();
    assert_eq!(console.0.borrow().secret_reads, 0);
}

#[tokio::test(flavor = "current_thread")]
async fn without_a_token_the_remove_token_is_asked_as_a_secret() {
    let tls = TlsMock::start().await;
    tenant(&tls).await;
    search(&tls, body(EXISTING)).await;
    delete(&tls).await;
    let data = tempfile::tempdir().unwrap();
    registration(data.path(), "repo-a", &settings(false));
    let (remove, console) = remover(&tls, data.path(), &[], &[], &[REMOVE_TOKEN]);
    run(remove).await.unwrap();
    assert!(
        console
            .output()
            .starts_with("\n# Runner removal\n\nEnter runner remove token: \n"),
        "{}",
        console.output()
    );
    assert_eq!(console.0.borrow().secret_reads, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn unattended_without_a_token_ends_with_the_missing_value_message() {
    let tls = TlsMock::start().await;
    let data = tempfile::tempdir().unwrap();
    let dir = registration(data.path(), "repo-a", &settings(false));
    let (remove, console) = remover(&tls, data.path(), &[], &["unattended"], &[]);
    let error = run(remove).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Invalid configuration provided for token. Terminating unattended configuration."
    );
    assert_eq!(
        console.errors(),
        ["Failed: Removing runner from the server"]
    );
    assert_eq!(files(&dir), ALL_FILES);
}

// The retry policy of the pipelines calls: GITHUB_ACTIONS_RUNNER_HTTP_RETRY
// retries plus the first attempt.

#[tokio::test(flavor = "current_thread")]
async fn the_connection_check_retries_as_the_policy_says() {
    let tls = TlsMock::start().await;
    exchange(&tls).await;
    let connection = format!("{TENANT_APIS}/connectionData");
    mount(&tls, "GET", &connection, ResponseTemplate::new(503)).await;
    let data = tempfile::tempdir().unwrap();
    let dir = registration(data.path(), "repo-a", &settings(false));
    let (mut remove, _) = remover(&tls, data.path(), &TOKEN_ARGS, &[], &[]);
    remove.policy = openrunner_protocol::vss::Policy::connection(5);
    let error = run(remove).await.unwrap_err();
    assert!(matches!(error, RemoveError::Request(_)), "{error}");
    let check = format!("GET {connection}");
    let checks = calls(&tls).await.iter().filter(|c| **c == check).count();
    assert_eq!(checks, 6);
    assert_eq!(files(&dir), ALL_FILES);
}

#[tokio::test(flavor = "current_thread")]
async fn a_server_failure_keeps_the_files() {
    let tls = TlsMock::start().await;
    mount(
        &tls,
        "POST",
        "/actions/runner-registration",
        ResponseTemplate::new(500),
    )
    .await;
    let data = tempfile::tempdir().unwrap();
    let dir = registration(data.path(), "repo-a", &settings(false));
    let (remove, console) = remover(&tls, data.path(), &TOKEN_ARGS, &[], &[]);
    let error = run(remove).await.unwrap_err();
    assert!(matches!(error, RemoveError::Request(_)), "{error}");
    assert_eq!(
        console.errors(),
        ["Failed: Removing runner from the server"]
    );
    assert_eq!(files(&dir), ALL_FILES);
}

#[tokio::test(flavor = "current_thread")]
async fn local_deletes_only_the_files() {
    let tls = TlsMock::start().await;
    let data = tempfile::tempdir().unwrap();
    let dir = registration(data.path(), "repo-a", &settings(false));
    let (remove, console) = remover(&tls, data.path(), &[], &["local"], &[]);
    run(remove).await.unwrap();
    assert_eq!(calls(&tls).await, Vec::<String>::new());
    assert_eq!(
        console.output(),
        "\u{221a} Removed .credentials\n\u{221a} Removed .runner\n"
    );
    assert!(!dir.exists());
}

#[tokio::test(flavor = "current_thread")]
async fn the_migrated_files_go_with_the_originals() {
    // Deleting the credentials and the settings deletes both files; the
    // lines stay the same.
    let tls = TlsMock::start().await;
    let data = tempfile::tempdir().unwrap();
    let dir = registration(data.path(), "repo-a", &settings(false));
    write_private(&dir.join(".runner_migrated"), "{}");
    write_private(&dir.join(".credentials_migrated"), "{}");
    let (remove, console) = remover(&tls, data.path(), &[], &["local"], &[]);
    run(remove).await.unwrap();
    assert_eq!(
        console.output(),
        "\u{221a} Removed .credentials\n\u{221a} Removed .runner\n"
    );
    assert!(!dir.exists());
}

#[tokio::test(flavor = "current_thread")]
async fn a_migrated_file_alone_counts_as_the_file() {
    // Either file counts as settings and as credentials, so the key goes
    // with the migrated credentials too.
    let tls = TlsMock::start().await;
    let data = tempfile::tempdir().unwrap();
    let dir = registration(data.path(), "repo-a", &settings(false));
    fs::rename(dir.join(".runner"), dir.join(".runner_migrated")).unwrap();
    fs::rename(dir.join(".credentials"), dir.join(".credentials_migrated")).unwrap();
    let (remove, console) = remover(&tls, data.path(), &[], &["local"], &[]);
    run(remove).await.unwrap();
    assert_eq!(
        console.output(),
        "\u{221a} Removed .credentials\n\u{221a} Removed .runner\n"
    );
    assert!(!dir.exists());
}

#[tokio::test(flavor = "current_thread")]
async fn without_credentials_the_server_is_skipped() {
    let tls = TlsMock::start().await;
    let data = tempfile::tempdir().unwrap();
    let dir = registration(data.path(), "repo-a", &settings(false));
    fs::remove_file(dir.join(".credentials")).unwrap();
    let (remove, console) = remover(&tls, data.path(), &TOKEN_ARGS, &[], &[]);
    let error = run(remove).await.unwrap_err();
    assert_eq!(calls(&tls).await, Vec::<String>::new());
    let expected = [
        "\n# Runner removal\n\n",
        "Cannot connect to server, because config files are missing. Skipping removing runner from the server.\n",
        "Does not exist. Skipping Removing .credentials\n",
        "\u{221a} Removed .runner\n",
    ];
    assert_eq!(console.output(), expected.concat());
    // Only a present .credentials deletes the key file; the directory that
    // still holds it stays and is reported.
    assert!(matches!(error, RemoveError::Io { .. }), "{error}");
    assert_eq!(files(&dir), [".credentials_rsaparams"]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_named_registration_that_does_not_exist_is_reported_and_skipped() {
    let tls = TlsMock::start().await;
    let data = tempfile::tempdir().unwrap();
    let other = registration(data.path(), "repo-b", &settings(false));
    let args = [("token", REMOVE_TOKEN), ("registration", "repo-a")];
    let (remove, console) = remover(&tls, data.path(), &args, &[], &[]);
    run(remove).await.unwrap();
    assert!(
        console
            .output()
            .contains("Does not exist. Skipping Removing .runner\n")
    );
    assert_eq!(files(&other), ALL_FILES);
}

#[tokio::test(flavor = "current_thread")]
async fn several_registrations_need_a_name() {
    let tls = TlsMock::start().await;
    let data = tempfile::tempdir().unwrap();
    let a = registration(data.path(), "repo-a", &settings(false));
    let b = registration(data.path(), "repo-b", &settings(false));
    let (remove, console) = remover(&tls, data.path(), &TOKEN_ARGS, &["local"], &[]);
    let error = run(remove).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "there are several registrations (repo-a, repo-b); pass --registration with the one to remove"
    );
    assert_eq!(console.output(), "");
    assert_eq!(files(&a), ALL_FILES);
    assert_eq!(files(&b), ALL_FILES);
}

#[tokio::test(flavor = "current_thread")]
async fn the_only_registration_is_taken_and_none_is_an_error() {
    let tls = TlsMock::start().await;
    let data = tempfile::tempdir().unwrap();
    let (remove, _) = remover(&tls, data.path(), &[], &["local"], &[]);
    let error = run(remove).await.unwrap_err();
    assert!(matches!(error, RemoveError::NoRegistration(_)), "{error}");
    let dir = registration(data.path(), "repo-a", &settings(false));
    // A leftover of a stopped configure is not a registration.
    fs::create_dir_all(data.path().join("registrations/.repo-b.new")).unwrap();
    let (remove, _) = remover(&tls, data.path(), &[], &["local"], &[]);
    run(remove).await.unwrap();
    assert!(!dir.exists());
}

#[tokio::test(flavor = "current_thread")]
async fn a_registration_that_is_not_listed_is_removed_by_its_name() {
    let tls = TlsMock::start().await;
    let data = tempfile::tempdir().unwrap();
    let dir = registration(data.path(), ".repo-a", &settings(false));
    let args = [("registration", ".repo-a")];
    let (remove, _) = remover(&tls, data.path(), &args, &["local"], &[]);
    run(remove).await.unwrap();
    assert!(!dir.exists());
}

#[tokio::test(flavor = "current_thread")]
async fn a_registration_name_outside_the_directory_is_refused() {
    let tls = TlsMock::start().await;
    let data = tempfile::tempdir().unwrap();
    let outside = data.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    write_private(&outside.join(".runner"), &settings(false).to_string());
    let args = [("registration", "../outside")];
    let (remove, _) = remover(&tls, data.path(), &args, &["local"], &[]);
    let error = run(remove).await.unwrap_err();
    assert!(
        matches!(error, RemoveError::Store(StoreError::BadName(_))),
        "{error}"
    );
    assert_eq!(files(&outside), [".runner"]);
}

#[tokio::test(flavor = "current_thread")]
async fn hostile_settings_stop_before_any_request() {
    let mut other_host = settings(false);
    other_host["gitHubUrl"] = json!("https://example.com/example-owner/example-repo");
    let mut no_url = settings(false);
    no_url.as_object_mut().unwrap().remove("gitHubUrl");
    for settings in [other_host, no_url] {
        let tls = TlsMock::start().await;
        let data = tempfile::tempdir().unwrap();
        let dir = registration(data.path(), "repo-a", &settings);
        let (remove, console) = remover(&tls, data.path(), &TOKEN_ARGS, &[], &[]);
        let error = run(remove).await.unwrap_err();
        assert!(
            matches!(error, RemoveError::Url(_) | RemoveError::NoGitHubUrl(_)),
            "{error}"
        );
        assert_eq!(calls(&tls).await, Vec::<String>::new());
        assert_eq!(
            console.errors(),
            ["Failed: Removing runner from the server"]
        );
        assert_eq!(files(&dir), ALL_FILES);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_settings_file_others_can_read_is_refused() {
    let tls = TlsMock::start().await;
    let data = tempfile::tempdir().unwrap();
    let dir = registration(data.path(), "repo-a", &settings(false));
    fs::set_permissions(dir.join(".runner"), fs::Permissions::from_mode(0o644)).unwrap();
    let (remove, _) = remover(&tls, data.path(), &TOKEN_ARGS, &[], &[]);
    let error = run(remove).await.unwrap_err();
    assert!(matches!(error, RemoveError::Registration(_)), "{error}");
    assert_eq!(calls(&tls).await, Vec::<String>::new());
    assert_eq!(files(&dir), ALL_FILES);
}

#[tokio::test(flavor = "current_thread")]
async fn a_file_openrunner_did_not_write_stays() {
    let tls = TlsMock::start().await;
    let data = tempfile::tempdir().unwrap();
    let dir = registration(data.path(), "repo-a", &settings(false));
    fs::write(dir.join("notes.txt"), b"kept").unwrap();
    let (remove, _) = remover(&tls, data.path(), &[], &["local"], &[]);
    let error = run(remove).await.unwrap_err();
    assert!(matches!(error, RemoveError::Io { .. }), "{error}");
    assert_eq!(files(&dir), ["notes.txt"]);
}
