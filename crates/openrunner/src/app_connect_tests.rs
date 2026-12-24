//! The form follows the GitHub documentation of the App manifest flow: the
//! address of the form with its `state`, the fields of the manifest, the
//! name of at most 34 characters and the one hour that a code is taken.

use std::fs;
use std::io;

use openrunner_testkit::TlsMock;
use serde_json::Value;
use tempfile::TempDir;
use wiremock::ResponseTemplate;

use super::*;
use crate::configure::tests as adding;
use crate::github_app::tests::{connect_example, example_app, new_pem, registered};

const ORIGIN: &str = "https://runner.example.com/";

fn state_of(form: &Form) -> &str {
    let state = form
        .action
        .strip_prefix("https://github.com/settings/apps/new?state=");
    state.unwrap()
}

fn manifest_of(form: &Form) -> Value {
    serde_json::from_str(&form.manifest).unwrap()
}

#[test]
fn the_form_registers_a_private_app_that_may_manage_the_registrations() {
    let form = Pending::default().open("example-host", ORIGIN).unwrap();

    // 32 random bytes in base64 without padding.
    assert_eq!(state_of(&form).len(), 43);
    let manifest = manifest_of(&form);
    assert_eq!(manifest["redirect_url"], "https://runner.example.com/");
    assert_eq!(manifest["public"], false);
    assert_eq!(manifest["hook_attributes"]["active"], false);
    assert!(manifest["hook_attributes"]["url"].is_string());
    assert!(manifest["url"].is_string());
    assert_eq!(
        manifest["default_permissions"],
        serde_json::json!({ "administration": "write", "metadata": "read" })
    );
    let name = manifest["name"].as_str().unwrap();
    assert!(name.starts_with("openrunner-examplehost-"), "{name}");
}

#[test]
fn every_form_has_its_own_secret_and_its_own_name() {
    let pending = Pending::default();
    let first = pending.open("example-host", ORIGIN).unwrap();
    let second = pending.open("example-host", ORIGIN).unwrap();
    assert_ne!(state_of(&first), state_of(&second));
    assert_ne!(manifest_of(&first)["name"], manifest_of(&second)["name"]);
}

#[test]
fn the_name_of_any_machine_is_one_that_github_takes() {
    let long = "a".repeat(300);
    for machine in ["", "ö ş/../\"<x>\n", &long, "Example.Host_01"] {
        let form = Pending::default().open(machine, ORIGIN).unwrap();
        let manifest = manifest_of(&form);
        let name = manifest["name"].as_str().unwrap();
        assert!(name.len() <= 34, "{name}");
        assert!(name.starts_with("openrunner-"), "{name}");
        let plain = |letter: char| letter.is_ascii_lowercase() || letter.is_ascii_digit();
        assert!(name.chars().all(|letter| plain(letter) || letter == '-'));
        assert!(name.ends_with(plain) && !name.contains("--"), "{name}");
    }
    assert_eq!(
        name("Example.Host_01", "A-b_C1d2e3"),
        "openrunner-examplehost01-abc1d2"
    );
}

#[tokio::test(start_paused = true)]
async fn only_the_secret_of_the_form_that_is_out_is_taken_and_only_once() {
    let pending = Pending::default();
    assert!(!pending.close(""));

    let form = pending.open("example-host", ORIGIN).unwrap();
    let state = state_of(&form).to_owned();
    assert!(pending.close(&state));
    assert!(!pending.close(&state));

    // A wrong answer ends the form too.
    for wrong in ["", "x", state.as_str()] {
        let form = pending.open("example-host", ORIGIN).unwrap();
        assert!(!pending.close(wrong), "{wrong}");
        assert!(!pending.close(state_of(&form)));
    }
    let form = pending.open("example-host", ORIGIN).unwrap();
    let short = &state_of(&form)[..42];
    assert!(!pending.close(short));

    // The form before the last one is out no more.
    let old = pending.open("example-host", ORIGIN).unwrap();
    let new = pending.open("example-host", ORIGIN).unwrap();
    assert!(!pending.close(state_of(&old)));
    assert!(!pending.close(state_of(&new)));
}

#[test]
fn the_link_carries_the_form_behind_the_hash() {
    let form = Pending::default().open("example-host", PAGE).unwrap();
    assert_eq!(manifest_of(&form)["redirect_url"], PAGE);

    let link = form.link();
    let carried = link.strip_prefix(PAGE).unwrap().strip_prefix('#').unwrap();
    let carried = URL_SAFE_NO_PAD.decode(carried).unwrap();
    let carried: Value = serde_json::from_slice(&carried).unwrap();
    assert_eq!(
        carried,
        serde_json::json!({ "manifest": form.manifest, "state": state_of(&form) })
    );
}

/// The test of the page reads the same address, so the two sides agree on
/// it: the manifest and the secret as JSON, in base64 without padding.
#[test]
fn the_link_is_the_one_that_the_page_reads() {
    let form = Form {
        action: String::new(),
        manifest: concat!(
            r#"{"name":"openrunner-example-abc123","#,
            r#""redirect_url":"https://openrunner.keremgok.tr/connect/"}"#
        )
        .to_owned(),
        state: "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8".to_owned(),
    };
    assert_eq!(
        form.link(),
        concat!(
            "https://openrunner.keremgok.tr/connect/#",
            "eyJtYW5pZmVzdCI6IntcIm5hbWVcIjpcIm9wZW5ydW5uZXItZXhhbXBsZS1hYmMxMjNcIixcInJlZGlyZWN0X3Vy",
            "bFwiOlwiaHR0cHM6Ly9vcGVucnVubmVyLmtlcmVtZ29rLnRyL2Nvbm5lY3QvXCJ9Iiwic3RhdGUiOiJBQUVDQXdR",
            "RkJnY0lDUW9MREEwT0R4QVJFaE1VRlJZWEdCa2FHeHdkSGg4In0"
        )
    );
}

#[test]
fn the_text_of_the_page_is_the_code_and_the_state() {
    let pair = |shown: &str| {
        let created = Created::parse(shown);
        (created.code, created.state)
    };
    let of = |code: &str, state: &str| (code.to_owned(), state.to_owned());
    assert_eq!(pair("  abc123.state-_x\n"), of("abc123", "state-_x"));
    // A state has no `.`, so the last one ends the code.
    assert_eq!(pair("abc.123.state"), of("abc.123", "state"));
    // A text without a state belongs to no form.
    assert_eq!(pair("abc123"), of("abc123", ""));
    assert_eq!(pair("   "), of("", ""));
    assert!(!Pending::default().close(&pair("abc123").1));
}

#[tokio::test(start_paused = true)]
async fn the_secret_is_taken_for_one_hour() {
    let pending = Pending::default();
    let form = pending.open("example-host", ORIGIN).unwrap();
    tokio::time::advance(Duration::from_secs(3599)).await;
    assert!(pending.close(state_of(&form)));

    let form = pending.open("example-host", ORIGIN).unwrap();
    tokio::time::advance(Duration::from_secs(3601)).await;
    assert!(!pending.close(state_of(&form)));
}

/// A code as GitHub gives one for a registered App.
const CODE: &str = "0123456789abcdef0123456789abcdef01234567";

/// What the admin enters at the question of the command.
enum Reply {
    /// The text of the page for the address that the command wrote, with
    /// this code.
    Answer(&'static str),
    Text(&'static str),
    /// The input ends.
    Nothing,
}

struct Admin {
    reply: Reply,
    output: String,
    errors: Vec<String>,
}

impl Admin {
    fn with(reply: Reply) -> Self {
        Self {
            reply,
            output: String::new(),
            errors: Vec::new(),
        }
    }

    /// What the address that the command wrote carries.
    fn carried(&self) -> Value {
        let link = self.output.lines().find(|line| line.starts_with(PAGE));
        let carried = link.unwrap().strip_prefix(PAGE).unwrap();
        let carried = URL_SAFE_NO_PAD.decode(carried.strip_prefix('#').unwrap());
        serde_json::from_slice(&carried.unwrap()).unwrap()
    }
}

impl Terminal for Admin {
    fn write(&mut self, text: &str) -> io::Result<()> {
        self.output.push_str(text);
        Ok(())
    }

    fn write_error(&mut self, line: &str) -> io::Result<()> {
        self.errors.push(line.to_owned());
        Ok(())
    }

    fn read_line(&mut self) -> io::Result<Option<String>> {
        Ok(match self.reply {
            Reply::Answer(code) => {
                let state = self.carried()["state"].as_str().unwrap().to_owned();
                Some(format!("{code}.{state}\n"))
            }
            Reply::Text(text) => Some(text.to_owned()),
            Reply::Nothing => None,
        })
    }

    fn read_secret(&mut self) -> io::Result<Option<String>> {
        Ok(None)
    }
}

/// A server with an empty data directory and GitHub at `tls`, which gives
/// `answer` for [`CODE`].
async fn server(tls: &TlsMock, answer: ResponseTemplate) -> (TempDir, Api, Client) {
    let conversions = format!("/app-manifests/{CODE}/conversions");
    adding::mount(tls, "POST", &conversions, answer).await;
    let api = Api::with_base(tls.url("/"), adding::no_wait);
    let client = tls.trusting(openrunner_protocol::http::client_builder());
    (TempDir::new().unwrap(), api, client.build().unwrap())
}

fn registered_app() -> ResponseTemplate {
    ResponseTemplate::new(201).set_body_json(registered(&new_pem()))
}

/// The admin opens the address, GitHub registers the App and the page shows
/// the text for the command. GitHub answers the code with the App and its
/// key (201).
#[tokio::test(flavor = "current_thread")]
async fn the_command_keeps_the_app_that_github_registered() {
    let tls = TlsMock::start().await;
    let (data, api, client) = server(&tls, registered_app()).await;
    let apps = AppStore::new(data.path());
    let mut admin = Admin::with(Reply::Answer(CODE));

    let connected = connect(&api, &client, &apps, "Example-Host", &mut admin).await;

    assert!(connected.unwrap());
    assert_eq!(apps.app().unwrap(), Some(example_app()));
    assert_eq!(admin.errors, Vec::<String>::new());
    let manifest = admin.carried()["manifest"].as_str().unwrap().to_owned();
    let manifest: Value = serde_json::from_str(&manifest).unwrap();
    assert_eq!(manifest["redirect_url"], PAGE);
    let name = manifest["name"].as_str().unwrap();
    assert!(name.starts_with("openrunner-examplehost-"), "{name}");
    let install = "https://github.com/apps/example-app/installations/new";
    assert!(admin.output.contains(install), "{}", admin.output);
    assert!(!admin.output.contains(CODE));
    assert_eq!(
        adding::calls(&tls).await,
        [format!("POST /app-manifests/{CODE}/conversions")]
    );
}

/// Only the text of the page for the address of this run may spend a code:
/// another text could give the server the App of somebody else.
#[tokio::test(flavor = "current_thread")]
async fn a_text_that_is_not_the_answer_spends_no_code_and_keeps_no_app() {
    let other = "0123456789abcdef.AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";
    let replies = [
        Reply::Text(""),
        Reply::Text(CODE),
        Reply::Text(other),
        Reply::Answer(""),
        Reply::Nothing,
    ];
    for reply in replies {
        let tls = TlsMock::start().await;
        let (data, api, client) = server(&tls, registered_app()).await;
        let apps = AppStore::new(data.path());
        let mut admin = Admin::with(reply);

        let connected = connect(&api, &client, &apps, "example-host", &mut admin).await;

        assert!(!connected.unwrap());
        assert_eq!(admin.errors, [WRONG_ANSWER]);
        assert_eq!(adding::calls(&tls).await, Vec::<String>::new());
        assert_eq!(fs::read_dir(data.path()).unwrap().count(), 0);
    }
}

/// A second App would take the place of the key that the registrations of
/// the first one need.
#[tokio::test(flavor = "current_thread")]
async fn a_server_with_an_app_gets_no_address() {
    let tls = TlsMock::start().await;
    let (data, api, client) = server(&tls, registered_app()).await;
    connect_example(data.path());
    let file = data.path().join("github-app.json");
    let before = fs::read(&file).unwrap();
    let apps = AppStore::new(data.path());
    let mut admin = Admin::with(Reply::Answer(CODE));

    let connected = connect(&api, &client, &apps, "example-host", &mut admin).await;

    assert!(!connected.unwrap());
    assert_eq!(
        (admin.output.as_str(), admin.errors),
        ("", vec![TAKEN.to_owned()])
    );
    assert_eq!(fs::read(&file).unwrap(), before);
    assert_eq!(adding::calls(&tls).await, Vec::<String>::new());
}

/// GitHub has the App in the account before it gives the code, so a failed
/// exchange leaves an App there that only its owner can delete.
#[tokio::test(flavor = "current_thread")]
async fn a_refused_code_keeps_no_app_and_names_the_one_at_github() {
    // An answer that repeats the code and tries to write on the terminal.
    let body = format!("no: {CODE}\n\u{1b}[2J");
    let refused = |status| ResponseTemplate::new(status).set_body_string(body.clone());
    let no_key = ResponseTemplate::new(201).set_body_json(registered("no key"));
    for answer in [refused(404), refused(500), no_key] {
        let tls = TlsMock::start().await;
        let (data, api, client) = server(&tls, answer).await;
        let apps = AppStore::new(data.path());
        let mut admin = Admin::with(Reply::Answer(CODE));

        let connected = connect(&api, &client, &apps, "example-host", &mut admin).await;

        assert!(!connected.unwrap());
        assert_eq!(admin.errors.len(), 2, "{:?}", admin.errors);
        assert!(admin.errors[0].starts_with("The GitHub App was not connected: "));
        assert_eq!(admin.errors[1], APP_LEFT);
        assert!(!admin.errors[0].contains(char::is_control));
        assert!(!format!("{:?} {}", admin.errors, admin.output).contains(CODE));
        assert_eq!(fs::read_dir(data.path()).unwrap().count(), 0);
    }
}
