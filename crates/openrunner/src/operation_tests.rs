//! The admin gives an address and a token, and the registration is added on
//! GitHub and served, or removed there with everything that belongs to it
//! here. The token stays out of every answer, log line and file. The admin
//! also has a new version installed.

use std::cell::Cell;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use openrunner_testkit::TlsMock;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::oneshot;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

use super::*;
use crate::config::Config;
use crate::configure::tests as adding;
use crate::configure::tests::{NAME, REGISTRATION_TOKEN, URL};
use crate::github_app::tests::{example_app, new_pem, registered};
use crate::password::tests::Console;
use crate::remove::tests as removing;
use crate::remove::tests::REMOVE_TOKEN;
use crate::restart::StartCheck;
use crate::update::tests::{TestSigner, mount_here, sample_signer, trust_client};
use crate::updates::tests::{NEW, find, updates};

const PAT: &str = "pat-value-for-tests";
const TENANT_CALL: &str = "/actions/runner-registration";
/// Nothing listens on this port.
const NOWHERE: &str = "https://127.0.0.1:1/";

type Reloads = mpsc::Receiver<oneshot::Sender<()>>;

/// The operations of a process that has no GitHub to talk to.
pub(crate) fn offline(
    data: &Path,
    settings: Rc<SettingsStore>,
    updates: Rc<Updates>,
) -> (Operations, Worker) {
    let github = GitHub {
        api: Api::with_base(NOWHERE.to_owned(), adding::no_wait),
        client: Client::new(),
        policy: vss::CONNECTION,
        pause: adding::no_pause,
    };
    let host = Rc::new(RefCell::new(adding::host()));
    let apps = AppStore::new(data);
    operations(
        github,
        Registrations::new(data),
        apps,
        host,
        settings,
        updates,
    )
}

/// A serving process with a mock as its GitHub.
pub(crate) struct Machine {
    root: TempDir,
    host: Rc<RefCell<Host>>,
    pub(crate) operations: Operations,
    pub(crate) worker: Cell<Option<(Worker, Reloads)>>,
    pub(crate) log: Rc<RefCell<Console>>,
    updates: Rc<Updates>,
    /// The registrations and the config file that each reload found.
    reloads: RefCell<Vec<(Vec<String>, String)>>,
}

impl Machine {
    /// A process with `config` in its config file.
    pub(crate) fn new(tls: &TlsMock, config: &str) -> Self {
        Self::with_base(tls, tls.url("/"), config)
    }

    fn with_base(tls: &TlsMock, base: String, config: &str) -> Self {
        let root = TempDir::new().unwrap();
        fs::create_dir(root.path().join("etc")).unwrap();
        let path = root.path().join("etc/config.toml");
        fs::write(&path, config).unwrap();
        let started = Config::parse(config, &path, &|_| None).unwrap();
        let check = StartCheck::new(&path, true, &started, &[]);
        let (reload, requests) = mpsc::channel(1);
        let settings = SettingsStore::new(&path, true, &[], started, check, reload);
        let github = GitHub {
            api: Api::with_base(base, adding::no_wait),
            client: tls
                .trusting(openrunner_protocol::http::client_builder())
                .build()
                .unwrap(),
            policy: vss::CONNECTION,
            pause: adding::no_pause,
        };
        let host = Rc::new(RefCell::new(adding::host()));
        let data = root.path().join("data");
        let settings = Rc::new(settings);
        let updates = updates(&data, Rc::clone(&settings), trust_client(tls));
        let (operations, worker) = operations(
            github,
            Registrations::new(&data),
            AppStore::new(&data),
            Rc::clone(&host),
            settings,
            Rc::clone(&updates),
        );
        Self {
            root,
            host,
            operations,
            worker: Cell::new(Some((worker, requests))),
            log: Rc::default(),
            updates,
            reloads: RefCell::default(),
        }
    }

    fn data(&self) -> PathBuf {
        self.root.path().join("data")
    }

    fn registration(&self, name: &str) -> PathBuf {
        self.data().join("registrations").join(name)
    }

    fn registrations(&self) -> Vec<String> {
        adding::registrations(&self.data())
    }

    fn config(&self) -> String {
        fs::read_to_string(self.root.path().join("etc/config.toml")).unwrap()
    }

    fn logged(&self) -> Vec<String> {
        self.log.borrow().errors.clone()
    }

    /// Carries the operations out and reloads on request while `work` runs.
    async fn while_serving<T>(&self, work: impl Future<Output = T>) -> T {
        let (worker, mut requests) = self.worker.take().unwrap();
        let reloading = async {
            while let Some(done) = requests.recv().await {
                let found = (self.registrations(), self.config());
                self.reloads.borrow_mut().push(found);
                done.send(()).unwrap();
            }
        };
        tokio::select! {
            ended = worker.run(&self.log) => panic!("the worker ended: {ended:?}"),
            () = reloading => panic!("the settings are gone"),
            done = work => done,
        }
    }

    /// The end of the running operation.
    async fn end(&self) -> Operation {
        let ended = async {
            loop {
                let last = self.operations.current().unwrap();
                if last.state != State::Running {
                    return last;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), ended)
            .await
            .expect("the operation did not end")
    }

    /// The end of the operation that `started`.
    async fn carried_out(&self, started: Result<Operation, OperationError>) -> Operation {
        let started = started.unwrap();
        assert_eq!(started.state, State::Running);
        let ended = self.while_serving(self.end()).await;
        assert_eq!(ended.id, started.id);
        ended
    }
}

/// The registration [`NAME`] at [`URL`] with `more`, which replaces a field
/// of the same name.
pub(crate) fn addition(more: &Value) -> Addition {
    let mut body = json!({ "url": URL, "token": REGISTRATION_TOKEN, "name": NAME });
    for (key, value) in more.as_object().unwrap() {
        body[key] = value.clone();
    }
    serde_json::from_value(body).unwrap()
}

fn removal(body: Value) -> Removal {
    serde_json::from_value(body).unwrap()
}

fn done(id: u64, kind: Kind, name: &str) -> Operation {
    Operation {
        id,
        kind,
        name: name.to_owned(),
        state: State::Done,
        code: None,
        on_github: None,
    }
}

/// What the add call sent.
async fn sent_agent(tls: &TlsMock) -> Value {
    let requests = adding::requests(tls).await;
    let add = requests
        .iter()
        .find(|request| request.url.path() == adding::POOL_AGENTS)
        .unwrap();
    serde_json::from_slice(&add.body).unwrap()
}

fn label_names(agent: &Value) -> Vec<&str> {
    let labels = agent["labels"].as_array().unwrap().iter();
    labels
        .map(|label| label["name"].as_str().unwrap())
        .collect()
}

#[tokio::test(flavor = "current_thread")]
async fn an_added_registration_is_served_when_the_operation_is_done() {
    let tls = TlsMock::start().await;
    adding::pipelines_adding(&tls, adding::body(adding::ADD)).await;
    let machine = Machine::new(&tls, "");
    // The label of the config file may change while the process serves.
    machine.host.borrow_mut().label = "team".to_owned();
    assert_eq!(machine.operations.current(), None);
    let started = machine
        .operations
        .add(addition(&json!({ "registration": "repo-a" })));
    let ended = machine.carried_out(started).await;
    assert_eq!(ended, done(1, Kind::Add, "repo-a"));
    assert_eq!(machine.registrations(), ["repo-a"]);
    let found = [(vec!["repo-a".to_owned()], String::new())];
    assert_eq!(*machine.reloads.borrow(), found);
    assert_eq!(
        label_names(&sent_agent(&tls).await),
        ["self-hosted", "Linux", "ARM64", "team"]
    );
    assert_eq!(machine.logged(), Vec::<String>::new());
}

/// The page offers what the command takes.
#[tokio::test(flavor = "current_thread")]
async fn every_option_of_an_addition_is_used() {
    let tls = TlsMock::start().await;
    let mut added = adding::body(adding::ADD);
    added["ephemeral"] = json!(true);
    added["disableUpdate"] = json!(true);
    adding::pipelines_adding(&tls, added).await;
    let machine = Machine::new(&tls, "");
    let started = machine.operations.add(addition(&json!({
        "name": " ",
        "labels": " gpu,large ",
        "no_default_labels": true,
        "work": "custom-work",
        "ephemeral": true,
        "disable_update": true,
        "runner_group": "",
    })));
    let ended = machine.carried_out(started).await;
    // Without a name it has the one of the machine.
    assert_eq!(ended, done(1, Kind::Add, "example-host"));
    let agent = sent_agent(&tls).await;
    assert_eq!(agent["name"], "example-host");
    assert_eq!(label_names(&agent), ["gpu", "large"]);
    assert_eq!(
        (&agent["ephemeral"], &agent["disableUpdate"]),
        (&json!(true), &json!(true))
    );
    let file = machine.registration("example-host").join(".runner");
    let text = fs::read_to_string(file).unwrap();
    let written: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap();
    assert_eq!(written["workFolder"], "custom-work");
}

#[tokio::test(flavor = "current_thread")]
async fn replace_takes_the_place_of_the_one_on_github() {
    let tls = TlsMock::start().await;
    adding::pipelines(&tls).await;
    let found = adding::answer(adding::body(adding::EXISTING));
    adding::mount(&tls, "GET", adding::SEARCH, found).await;
    let at = format!("{}/36", adding::POOL_AGENTS);
    let replaced = adding::answer(adding::body(adding::REPLACE));
    adding::mount(&tls, "PUT", &at, replaced).await;
    let machine = Machine::new(&tls, "");
    let started = machine
        .operations
        .add(addition(&json!({ "replace": true })));
    let ended = machine.carried_out(started).await;
    assert_eq!(ended, done(1, Kind::Add, NAME));
    let calls = adding::calls(&tls).await;
    assert_eq!(calls.last(), Some(&format!("PUT {at}")));
}

#[tokio::test(flavor = "current_thread")]
async fn a_personal_access_token_gets_the_registration_token() {
    let tls = TlsMock::start().await;
    adding::pipelines_adding(&tls, adding::body(adding::ADD)).await;
    let at = format!("{}/runners/registration-token", adding::REPO_ACTIONS);
    let token = adding::answer(adding::body(adding::PAT_TOKEN));
    adding::mount(&tls, "POST", &at, token).await;
    let machine = Machine::new(&tls, "");
    let started = machine
        .operations
        .add(addition(&json!({ "token": null, "pat": PAT })));
    let ended = machine.carried_out(started).await;
    assert_eq!(ended, done(1, Kind::Add, NAME));
    assert_eq!(adding::requests(&tls).await[0].url.path(), at);
}

/// How the mock answers an addition.
enum Site {
    /// No request may come.
    Silent,
    Unreachable,
    /// It repeats the token it was given.
    Refuses(u16),
    Adds,
    HasTheName,
}

struct Failure {
    code: &'static str,
    site: Site,
    more: Value,
    /// A directory that is there before.
    there: Option<&'static str>,
}

fn failure(code: &'static str, site: Site, more: Value) -> Failure {
    Failure {
        code,
        site,
        more,
        there: None,
    }
}

impl Failure {
    async fn mock(&self, tls: &TlsMock) {
        match self.site {
            Site::Silent | Site::Unreachable => {}
            Site::Refuses(status) => {
                let given = self.more["pat"].as_str().unwrap_or(REGISTRATION_TOKEN);
                let text = format!("wrong: {given}");
                let refused = ResponseTemplate::new(status).set_body_string(text);
                let at = format!("{}/runners/registration-token", adding::REPO_ACTIONS);
                adding::mount(tls, "POST", TENANT_CALL, refused.clone()).await;
                adding::mount(tls, "POST", &at, refused).await;
            }
            Site::Adds => adding::pipelines_adding(tls, adding::body(adding::ADD)).await,
            Site::HasTheName => {
                adding::pipelines(tls).await;
                let found = adding::answer(adding::body(adding::EXISTING));
                adding::mount(tls, "GET", adding::SEARCH, found).await;
            }
        }
    }

    async fn check(self) {
        let tls = TlsMock::start().await;
        self.mock(&tls).await;
        let base = match self.site {
            Site::Unreachable => NOWHERE.to_owned(),
            _ => tls.url("/"),
        };
        let machine = Machine::with_base(&tls, base, "");
        if let Some(there) = self.there {
            fs::create_dir_all(machine.registration(there)).unwrap();
        }
        let before = machine.registrations();
        let started = machine.operations.add(addition(&self.more));
        let ended = machine.carried_out(started).await;
        let case = format!("{}: {}", self.code, self.more);
        assert_eq!(ended.state, State::Failed, "{case}");
        assert_eq!(ended.code, Some(self.code), "{case}");
        assert_eq!(ended.on_github, None, "{case}");
        assert_eq!(machine.registrations(), before, "{case}");
        assert_eq!(*machine.reloads.borrow(), [], "{case}");
        let log = machine.logged();
        assert_eq!(log.len(), 1, "{case}: {log:?}");
        assert!(log[0].contains("was not added"), "{case}: {log:?}");
        let shown = format!("{log:?} {}", json!(ended));
        for secret in [REGISTRATION_TOKEN, PAT, "typed-password"] {
            assert!(!shown.contains(secret), "{case}: {shown}");
        }
        if matches!(self.site, Site::Silent) {
            assert_eq!(adding::calls(&tls).await, Vec::<String>::new(), "{case}");
        }
    }
}

/// The admin learns what to change, and nothing is left behind.
#[tokio::test(flavor = "current_thread")]
async fn a_failed_addition_tells_why_and_leaves_nothing() {
    let with_password = "https://admin:typed-password@example.com/a/b";
    let failures = [
        failure("wrong_url", Site::Silent, json!({ "url": with_password })),
        failure("wrong_url", Site::Silent, json!({ "url": "" })),
        failure(
            "wrong_name",
            Site::Silent,
            json!({ "registration": "../a" }),
        ),
        failure("wrong_name", Site::Silent, json!({ "registration": ".a" })),
        failure("token_refused", Site::Refuses(401), json!({})),
        failure("token_refused", Site::Refuses(403), json!({})),
        failure("token_refused", Site::Refuses(404), json!({})),
        failure(
            "token_refused",
            Site::Refuses(401),
            json!({ "token": null, "pat": PAT }),
        ),
        failure("github_failed", Site::Refuses(500), json!({})),
        failure("github_unreachable", Site::Unreachable, json!({})),
        failure("no_group", Site::Adds, json!({ "runner_group": "missing" })),
        failure(
            "no_labels",
            Site::Adds,
            json!({ "no_default_labels": true }),
        ),
        failure("taken_on_github", Site::HasTheName, json!({})),
        Failure {
            there: Some(NAME),
            ..failure("name_taken", Site::Silent, json!({}))
        },
        Failure {
            there: Some(".example-runner.new"),
            ..failure("leftover", Site::Silent, json!({}))
        },
    ];
    for failure in failures {
        failure.check().await;
    }
}

/// GitHub has the registration then, and only the admin can remove it there.
#[tokio::test(flavor = "current_thread")]
async fn a_registration_that_only_github_has_is_named() {
    let tls = TlsMock::start().await;
    adding::pipelines(&tls).await;
    let nothing = adding::answer(adding::body(adding::NO_AGENT));
    adding::mount(&tls, "GET", adding::SEARCH, nothing).await;
    let machine = Machine::new(&tls, "");
    let other = machine.registration(NAME);
    let appears = other.clone();
    Mock::given(method("POST"))
        .and(path(adding::POOL_AGENTS))
        .respond_with(move |_: &wiremock::Request| {
            fs::create_dir_all(&appears).unwrap();
            fs::write(appears.join("keep"), "other").unwrap();
            adding::answer(adding::body(adding::ADD))
        })
        .mount(tls.server())
        .await;
    let started = machine.operations.add(addition(&json!({})));
    let ended = machine.carried_out(started).await;
    assert_eq!(
        json!(ended),
        json!({
            "id": 1,
            "kind": "add",
            "name": NAME,
            "state": "failed",
            "code": "not_saved",
            "on_github": { "name": NAME, "id": 1 },
        })
    );
    assert_eq!(machine.registrations(), [NAME]);
    assert_eq!(fs::read_to_string(other.join("keep")).unwrap(), "other");
    assert_eq!(machine.logged().len(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn one_operation_runs_at_a_time_and_the_next_has_its_own_id() {
    let tls = TlsMock::start().await;
    adding::pipelines_adding(&tls, adding::body(adding::ADD)).await;
    let machine = Machine::new(&tls, "");
    removing::registration(&machine.data(), "repo-a", &removing::settings(false));
    let local = || removal(json!({ "registration": "repo-a", "local": true }));
    let first = machine.operations.add(addition(&json!({}))).unwrap();
    let second = machine
        .operations
        .add(addition(&json!({ "name": "other" })));
    assert!(matches!(second, Err(OperationError::Busy)));
    let third = machine.operations.remove(local());
    assert!(matches!(third, Err(OperationError::Busy)));
    assert_eq!(machine.operations.current(), Some(first));
    machine
        .while_serving(async {
            assert_eq!(machine.end().await, done(1, Kind::Add, NAME));
            assert_eq!(machine.registrations(), [NAME, "repo-a"]);
            machine.operations.remove(local()).unwrap();
            assert_eq!(machine.end().await, done(2, Kind::Remove, "repo-a"));
        })
        .await;
    assert_eq!(machine.registrations(), [NAME]);
}

/// The command would leave these out without a word.
#[tokio::test(flavor = "current_thread")]
async fn an_argument_that_is_wrong_starts_nothing() {
    let tls = TlsMock::start().await;
    let machine = Machine::new(&tls, "");
    removing::registration(&machine.data(), "repo-a", &removing::settings(false));
    for hidden in [".x.new", "../a"] {
        fs::create_dir_all(machine.registration(hidden)).unwrap();
    }
    let before = machine.registrations();
    for tokens in [
        json!({ "token": null }),
        json!({ "token": " " }),
        json!({ "pat": PAT }),
    ] {
        let refused = machine.operations.add(addition(&tokens));
        assert!(matches!(refused, Err(OperationError::Token)), "{tokens}");
    }
    let labels = format!("a,{}", "x".repeat(257));
    let refused = machine
        .operations
        .add(addition(&json!({ "labels": labels })));
    assert!(matches!(refused, Err(OperationError::Label)));
    for name in ["absent", ".x.new", "../a", "", "repo-a/", "registrations"] {
        let body = json!({ "registration": name, "local": true });
        let refused = machine.operations.remove(removal(body));
        assert!(matches!(refused, Err(OperationError::Unknown)), "{name}");
    }
    let refused = machine
        .operations
        .remove(removal(json!({ "registration": "repo-a" })));
    assert!(matches!(refused, Err(OperationError::Token)));

    assert_eq!(machine.operations.current(), None);
    machine
        .while_serving(tokio::time::sleep(Duration::from_millis(20)))
        .await;
    assert_eq!(adding::calls(&tls).await, Vec::<String>::new());
    assert_eq!(machine.registrations(), before);
    assert!(machine.registration("../a").exists());
}

const WITH_VALUES: &str = "fork_pull_requests_disabled = [\"other\", \"repo-a\"]\n\n[registrations.repo-a]\ncpus = 2\n\n[registrations.other]\ncpus = 1\n";
const WITHOUT_VALUES: &str =
    "fork_pull_requests_disabled = [\"other\"]\n\n[registrations.other]\ncpus = 1\n";

/// A GitHub that removes the registration, and a process that has it.
async fn removable(config: &str) -> (TlsMock, Machine) {
    let tls = TlsMock::start().await;
    removing::tenant(&tls).await;
    removing::search(&tls, adding::body(adding::EXISTING)).await;
    removing::delete(&tls).await;
    let machine = Machine::new(&tls, config);
    removing::registration(&machine.data(), "repo-a", &removing::settings(false));
    (tls, machine)
}

/// The page shows the admin the operation that the admin started. What the
/// service does for itself runs alone as well, and leaves that one shown.
#[tokio::test(flavor = "current_thread")]
async fn an_operation_of_the_service_runs_alone_and_is_not_the_one_shown() {
    let tls = TlsMock::start().await;
    adding::pipelines(&tls).await;
    // GitHub still lists a registration of this name from an earlier time.
    let found = adding::answer(adding::body(adding::EXISTING));
    adding::mount(&tls, "GET", adding::SEARCH, found).await;
    let at = format!("{}/36", adding::POOL_AGENTS);
    let replaced = adding::answer(adding::body(adding::REPLACE));
    adding::mount(&tls, "PUT", &at, replaced).await;
    let machine = Machine::new(&tls, "");
    removing::registration(&machine.data(), "repo-a", &removing::settings(false));
    let local = || removal(json!({ "registration": "repo-a", "local": true }));
    let token = || Secret::new(REGISTRATION_TOKEN.to_owned());
    machine
        .while_serving(async {
            machine.operations.remove(local()).unwrap();
            let shown = machine.end().await;
            assert_eq!(shown, done(1, Kind::Remove, "repo-a"));

            // The one that GitHub lists has the number 36.
            let quiet = machine.operations.add_quietly(URL, NAME, token(), Some(36));
            let quiet = quiet.unwrap();
            let other = machine
                .operations
                .add(addition(&json!({ "name": "other" })));
            assert!(matches!(other, Err(OperationError::Busy)));
            let second = machine.operations.close_quietly(NAME);
            assert!(matches!(second, Err(OperationError::Busy)));
            let added = Outcome {
                state: State::Done,
                code: None,
                failure: None,
            };
            assert_eq!(quiet.await.unwrap(), added);
            assert_eq!(machine.registrations(), [NAME]);
            assert_eq!(machine.operations.current(), Some(shown.clone()));

            let closed = machine.operations.close_quietly(NAME).unwrap();
            assert_eq!(closed.await.unwrap().state, State::Done);
            assert_eq!(machine.registrations(), Vec::<String>::new());
            assert_eq!(machine.operations.current(), Some(shown));
            // The next operation of the admin has the next number.
            let next = machine.operations.add(addition(&json!({}))).unwrap();
            assert_eq!(next.id, 2);
        })
        .await;
    let calls = adding::calls(&tls).await;
    assert_eq!(calls.last(), Some(&format!("PUT {at}")));
    assert_eq!(machine.logged(), Vec::<String>::new());
}

/// The one that started it writes about the failure, once.
#[tokio::test(flavor = "current_thread")]
async fn a_failed_operation_of_the_service_tells_why_without_the_token() {
    let tls = TlsMock::start().await;
    let text = format!("wrong: {REGISTRATION_TOKEN}");
    let refused = ResponseTemplate::new(404).set_body_string(text);
    adding::mount(&tls, "POST", TENANT_CALL, refused).await;
    let machine = Machine::new(&tls, "");
    let token = Secret::new(REGISTRATION_TOKEN.to_owned());
    let quiet = machine.operations.add_quietly(URL, NAME, token, None);
    let quiet = quiet.unwrap();
    let ended = async {
        let outcome = quiet.await.unwrap();
        assert_eq!(machine.operations.current(), None);
        // The admin can start an operation again.
        machine.operations.add(addition(&json!({}))).unwrap();
        outcome
    };
    let outcome = machine.while_serving(ended).await;
    assert_eq!(
        (outcome.state, outcome.code),
        (State::Failed, Some("token_refused"))
    );
    let failure = outcome.failure.unwrap();
    assert!(!failure.contains(REGISTRATION_TOKEN), "{failure}");
    assert!(!failure.contains('\n'), "{failure}");
    assert_eq!(machine.registrations(), Vec::<String>::new());
    assert_eq!(machine.logged(), Vec::<String>::new());
}

/// A registration of this name that GitHub lists may be the one of another
/// machine, which would serve no more after a replacement.
#[tokio::test(flavor = "current_thread")]
async fn an_operation_of_the_service_replaces_only_the_one_with_the_given_number() {
    // GitHub lists the name with the number 36. Without a number nothing is
    // replaced, and with another number the one listed is not the one that
    // was meant.
    for replace in [None, Some(35)] {
        let tls = TlsMock::start().await;
        adding::pipelines(&tls).await;
        let found = adding::answer(adding::body(adding::EXISTING));
        adding::mount(&tls, "GET", adding::SEARCH, found).await;
        let machine = Machine::new(&tls, "");
        let token = Secret::new(REGISTRATION_TOKEN.to_owned());
        let quiet = machine.operations.add_quietly(URL, NAME, token, replace);
        let quiet = quiet.unwrap();
        let outcome = machine.while_serving(async { quiet.await.unwrap() }).await;
        assert_eq!(
            (outcome.state, outcome.code),
            (State::Failed, Some("taken_on_github")),
            "{replace:?}"
        );
        let calls = adding::calls(&tls).await;
        let changes = calls.iter().filter(|call| !call.starts_with("GET "));
        // The token exchange is the one request that is no read.
        assert_eq!(changes.count(), 1, "{replace:?} {calls:?}");
        assert_eq!(machine.registrations(), Vec::<String>::new());
    }
}

fn with_token() -> Removal {
    removal(json!({ "registration": "repo-a", "token": REMOVE_TOKEN }))
}

/// Its values go only after it takes no job any more, since one of them may
/// refuse jobs.
#[tokio::test(flavor = "current_thread")]
async fn a_removed_registration_goes_with_its_files_and_values() {
    let (tls, machine) = removable(WITH_VALUES).await;
    let started = machine.operations.remove(with_token());
    let ended = machine.carried_out(started).await;
    assert_eq!(ended, done(1, Kind::Remove, "repo-a"));
    assert_eq!(
        adding::calls(&tls).await.last().map(String::as_str),
        Some("DELETE /example-tenant/_apis/distributedtask/pools/0/agents/7")
    );
    assert_eq!(machine.registrations(), Vec::<String>::new());
    assert_eq!(machine.config(), WITHOUT_VALUES);
    let found = [WITH_VALUES, WITHOUT_VALUES].map(|text| (Vec::new(), text.to_owned()));
    assert_eq!(*machine.reloads.borrow(), found);
    assert_eq!(machine.logged(), Vec::<String>::new());
}

/// A repository that is chosen again gets its registration back under the
/// same name, so the values that the admin gave it must still be there.
#[tokio::test(flavor = "current_thread")]
async fn a_registration_that_the_service_closed_keeps_its_values() {
    let tls = TlsMock::start().await;
    let machine = Machine::new(&tls, WITH_VALUES);
    removing::registration(&machine.data(), "repo-a", &removing::settings(false));
    let closed = machine.operations.close_quietly("repo-a").unwrap();
    let outcome = machine.while_serving(async { closed.await.unwrap() }).await;
    assert_eq!(outcome.state, State::Done);
    assert_eq!(machine.registrations(), Vec::<String>::new());
    assert_eq!(machine.config(), WITH_VALUES);
    assert_eq!(adding::calls(&tls).await, Vec::<String>::new());
}

#[tokio::test(flavor = "current_thread")]
async fn a_local_removal_asks_github_nothing() {
    let (tls, machine) = removable("label = \"team\" # kept\n").await;
    let body = json!({ "registration": "repo-a", "local": true });
    let started = machine.operations.remove(removal(body));
    let ended = machine.carried_out(started).await;
    assert_eq!(ended, done(1, Kind::Remove, "repo-a"));
    assert_eq!(adding::calls(&tls).await, Vec::<String>::new());
    assert_eq!(machine.registrations(), Vec::<String>::new());
    assert_eq!(machine.config(), "label = \"team\" # kept\n");
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_removal_keeps_the_registration_and_its_values() {
    let tls = TlsMock::start().await;
    let text = format!("wrong: {REMOVE_TOKEN}");
    let refused = ResponseTemplate::new(404).set_body_string(text);
    adding::mount(&tls, "POST", TENANT_CALL, refused).await;
    for (code, runner) in [("token_refused", None), ("broken_registration", Some("{"))] {
        let machine = Machine::new(&tls, WITH_VALUES);
        let dir = removing::registration(&machine.data(), "repo-a", &removing::settings(false));
        if let Some(runner) = runner {
            fs::write(dir.join(".runner"), runner).unwrap();
        }
        let started = machine.operations.remove(with_token());
        let ended = machine.carried_out(started).await;
        assert_eq!((ended.state, ended.code), (State::Failed, Some(code)));
        assert_eq!(removing::files(&dir), removing::ALL_FILES, "{code}");
        assert_eq!(machine.config(), WITH_VALUES, "{code}");
        assert_eq!(*machine.reloads.borrow(), [], "{code}");
        let log = machine.logged();
        assert_eq!(log.len(), 1, "{log:?}");
        assert!(!log[0].contains(REMOVE_TOKEN), "{log:?}");
    }
}

/// The registration is gone, so the removal is no failure.
#[tokio::test(flavor = "current_thread")]
async fn values_that_cannot_be_removed_are_reported() {
    let (_tls, machine) = removable(WITH_VALUES).await;
    let etc = machine.root.path().join("etc");
    fs::set_permissions(&etc, fs::Permissions::from_mode(0o500)).unwrap();
    let started = machine.operations.remove(with_token());
    let ended = machine.carried_out(started).await;
    fs::set_permissions(&etc, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        (ended.state, ended.code),
        (State::Done, Some("settings_kept"))
    );
    assert_eq!(machine.registrations(), Vec::<String>::new());
    assert_eq!(machine.config(), WITH_VALUES);
    let log = machine.logged();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("repo-a"), "{log:?}");
}

/// A process that loads its new versions from `url`, knows of [`NEW`] and
/// was started through the link to the returned binary.
fn updatable(tls: &TlsMock, url: &str) -> (Machine, PathBuf) {
    let machine = Machine::new(tls, &format!("update_url = \"{url}\"\n"));
    let old = machine.data().join("versions/0.0.1/openrunner");
    fs::create_dir_all(old.parent().unwrap()).unwrap();
    fs::write(&old, "old").unwrap();
    symlink(&old, machine.data().join("link")).unwrap();
    find(&machine.updates, NEW);
    (machine, old)
}

#[tokio::test(flavor = "current_thread")]
async fn an_update_installs_the_version_that_was_found() {
    let tls = TlsMock::start().await;
    let binary = mount_here(&tls, "v999.0.0", &sample_signer()).await;
    let (machine, _) = updatable(&tls, &tls.url("/releases"));
    let started = machine.operations.update();
    let ended = machine.carried_out(started).await;
    assert_eq!(ended, done(1, Kind::Update, NEW));
    let installed = machine.data().join("versions/999.0.0/openrunner");
    assert_eq!(
        fs::read_link(machine.data().join("link")).unwrap(),
        installed
    );
    assert_eq!(fs::read(&installed).unwrap(), binary);
    assert_eq!(machine.updates.new_version(), None);
    assert_eq!(machine.logged(), Vec::<String>::new());
}

/// The service goes on with the version it has, and the admin can try again.
#[tokio::test(flavor = "current_thread")]
async fn a_failed_update_tells_why_and_keeps_the_version() {
    let other = || TestSigner::new([0x99; 32], [0x33; 8]);
    for (code, signer) in [
        ("not_trusted", Some(other())),
        ("not_installed", Some(sample_signer())),
        ("bad_release", None),
        ("release_unreachable", None),
    ] {
        let tls = TlsMock::start().await;
        if let Some(signer) = signer {
            mount_here(&tls, "v999.0.0", &signer).await;
        }
        let url = match code {
            "release_unreachable" => NOWHERE.to_owned(),
            _ => tls.url("/releases"),
        };
        let (machine, old) = updatable(&tls, &url);
        if code == "not_installed" {
            fs::write(machine.data().join("versions/999.0.0"), "a file").unwrap();
        }
        let started = machine.operations.update();
        let ended = machine.carried_out(started).await;
        assert_eq!((ended.state, ended.code), (State::Failed, Some(code)));
        assert_eq!(fs::read_link(machine.data().join("link")).unwrap(), old);
        assert_eq!(machine.updates.new_version().as_deref(), Some(NEW));
        let log = machine.logged();
        assert_eq!(log.len(), 1, "{log:?}");
        assert!(log[0].contains("version 999.0.0 failed"), "{log:?}");
    }
}

/// A code as GitHub gives one for a registered App.
const CODE: &str = "0123456789abcdef0123456789abcdef01234567";

fn conversions() -> String {
    format!("/app-manifests/{CODE}/conversions")
}

fn app_file(machine: &Machine) -> PathBuf {
    machine.data().join("github-app.json")
}

/// A process with a data directory, as a serving one has.
fn connecting(tls: &TlsMock, base: String) -> Machine {
    let machine = Machine::with_base(tls, base, "");
    fs::create_dir_all(machine.data()).unwrap();
    machine
}

/// GitHub answers the code with the App and its key (201), and the server
/// keeps both.
#[tokio::test(flavor = "current_thread")]
async fn a_registered_app_is_kept_when_the_operation_is_done() {
    let tls = TlsMock::start().await;
    let created = ResponseTemplate::new(201).set_body_json(registered(&new_pem()));
    adding::mount(&tls, "POST", &conversions(), created).await;
    let machine = connecting(&tls, tls.url("/"));

    let started = machine.operations.connect(CODE.to_owned());
    let ended = machine.carried_out(started).await;

    assert_eq!(ended, done(1, Kind::Connect, "github-app"));
    let apps = AppStore::new(&machine.data());
    assert_eq!(apps.app().unwrap(), Some(example_app()));
    assert_eq!(machine.logged(), Vec::<String>::new());
    assert_eq!(
        adding::calls(&tls).await,
        [format!("POST {}", conversions())]
    );
    assert!(!json!(ended).to_string().contains(CODE));
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_connection_tells_why_and_keeps_no_app() {
    let refused = |status| ResponseTemplate::new(status).set_body_string(format!("no: {CODE}"));
    let answered = |body: Value| ResponseTemplate::new(201).set_body_json(body);
    let mut other_name = registered(&new_pem());
    other_name["slug"] = json!("../example");
    let cases = [
        ("code_refused", Some(refused(404))),
        ("code_refused", Some(refused(422))),
        ("github_failed", Some(refused(500))),
        ("github_failed", Some(answered(registered("no key")))),
        ("github_failed", Some(answered(other_name))),
        ("github_failed", Some(answered(json!({ "id": 7 })))),
        ("github_unreachable", None),
    ];
    for (code, answer) in cases {
        let tls = TlsMock::start().await;
        let base = match answer {
            Some(answer) => {
                adding::mount(&tls, "POST", &conversions(), answer).await;
                tls.url("/")
            }
            None => NOWHERE.to_owned(),
        };
        let machine = connecting(&tls, base);

        let started = machine.operations.connect(CODE.to_owned());
        let ended = machine.carried_out(started).await;

        assert_eq!((ended.state, ended.code), (State::Failed, Some(code)));
        assert!(!app_file(&machine).exists(), "{code}");
        let log = machine.logged();
        assert_eq!(log.len(), 1, "{code}: {log:?}");
        assert!(log[0].contains("was not connected"), "{code}: {log:?}");
        let shown = format!("{log:?} {}", json!(ended));
        assert!(!shown.contains(CODE), "{code}: {shown}");
    }
}

/// An answer may come without a code. The log line must tell that in plain
/// words.
#[tokio::test(flavor = "current_thread")]
async fn a_connection_without_a_code_is_told_in_a_line_that_can_be_read() {
    let tls = TlsMock::start().await;
    let machine = connecting(&tls, tls.url("/"));

    let started = machine.operations.connect(String::new());
    let ended = machine.carried_out(started).await;

    assert_eq!(
        (ended.state, ended.code),
        (State::Failed, Some("github_failed"))
    );
    let log = machine.logged();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("the code is not one of GitHub"), "{log:?}");
    assert!(!log[0].contains("***"), "{log:?}");
    assert!(!app_file(&machine).exists());
    assert_eq!(adding::calls(&tls).await, Vec::<String>::new());
}

/// The code is good for one exchange, and a second App would take the place
/// of the key that the registrations of the first one need.
#[tokio::test(flavor = "current_thread")]
async fn a_server_with_an_app_takes_no_second_one_and_spends_no_code() {
    let tls = TlsMock::start().await;
    let machine = connecting(&tls, tls.url("/"));
    // The file appears while the operation waits for its turn.
    let started = machine.operations.connect(CODE.to_owned());
    fs::write(app_file(&machine), "{}").unwrap();

    let ended = machine.carried_out(started).await;

    assert_eq!(
        (ended.state, ended.code),
        (State::Failed, Some("app_connected"))
    );
    let again = machine.operations.connect(CODE.to_owned());
    assert!(matches!(again, Err(OperationError::Connected)), "{again:?}");
    assert_eq!(machine.operations.current(), Some(ended));
    assert_eq!(fs::read_to_string(app_file(&machine)).unwrap(), "{}");
    assert_eq!(adding::calls(&tls).await, Vec::<String>::new());
}
