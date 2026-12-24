//! The form follows the GitHub documentation of the App manifest flow: the
//! address of the form with its `state`, the fields of the manifest, the
//! name of at most 34 characters and the one hour that a code is taken.

use serde_json::Value;

use super::*;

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
        serde_json::json!({ "action": form.action, "manifest": form.manifest })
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
