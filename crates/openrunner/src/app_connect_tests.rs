//! The form follows the GitHub documentation of the App manifest flow: the
//! address of the form with its `state`, the fields of the manifest, the
//! name of at most 34 characters, the one hour that a code is taken, and
//! the `code` and `state` in the query of the address that GitHub sends the
//! browser back to.

use serde_json::Value;

use super::*;

const ORIGIN: &str = "https://runner.example.com/";
/// Where a browser reaches the pages of a server.
const LOCAL: &str = "http://127.0.0.1:8123";

fn state_of(form: &Form) -> &str {
    let state = form
        .action
        .strip_prefix("https://github.com/settings/apps/new?state=");
    state.unwrap()
}

fn manifest_of(form: &Form) -> Value {
    serde_json::from_str(&form.manifest).unwrap()
}

/// The secret at the end of the address of a page.
fn secret_of(address: &str) -> &str {
    let start = format!("{LOCAL}/github-app/start/");
    address.strip_prefix(start.as_str()).unwrap()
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
    assert_eq!(form.name, name);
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

/// The answer of GitHub comes on a path that needs no session, so a wrong
/// one must not end the form of the admin.
#[tokio::test(start_paused = true)]
async fn only_the_secret_of_the_form_that_is_out_is_taken_until_the_form_ends() {
    let pending = Pending::default();
    assert!(!pending.holds(""));

    let form = pending.open("example-host", ORIGIN).unwrap();
    let state = state_of(&form).to_owned();
    for wrong in ["", "x", &state[..42], &format!("{state}x")] {
        assert!(!pending.holds(wrong), "{wrong}");
    }
    assert!(pending.holds(&state));
    assert!(pending.holds(&state));
    pending.end();
    assert!(!pending.holds(&state));

    // The form before the last one is out no more.
    let old = pending.open("example-host", ORIGIN).unwrap();
    let new = pending.open("example-host", ORIGIN).unwrap();
    assert!(!pending.holds(state_of(&old)));
    assert!(pending.holds(state_of(&new)));
}

#[tokio::test(start_paused = true)]
async fn the_secret_is_taken_for_one_hour() {
    let pending = Pending::default();
    let form = pending.open("example-host", ORIGIN).unwrap();
    tokio::time::advance(Duration::from_secs(3599)).await;
    assert!(pending.holds(state_of(&form)));

    tokio::time::advance(Duration::from_secs(2)).await;
    assert!(!pending.holds(state_of(&form)));
}

/// The page shows the secret of the form, so only the one who got its
/// address from the server may read it.
#[tokio::test(start_paused = true)]
async fn the_page_of_a_form_opens_only_with_the_secret_of_its_address() {
    let pending = Pending::default();
    assert_eq!(pending.page(""), None);

    let address = pending.open_page("example-host", LOCAL).unwrap();
    let secret = secret_of(&address).to_owned();
    // 32 random bytes in base64 without padding.
    assert_eq!(secret.len(), 43);
    let form = pending.page(&secret).unwrap();
    let back = "http://127.0.0.1:8123/github-app/created";
    assert_eq!(manifest_of(&form)["redirect_url"], back);
    assert_ne!(state_of(&form), secret);
    assert!(pending.holds(state_of(&form)));
    let wrong = [
        "",
        "x",
        &secret[..42],
        &format!("{secret}x"),
        state_of(&form),
    ];
    for wrong in wrong {
        assert_eq!(pending.page(wrong), None, "{wrong}");
    }
    assert_eq!(pending.page(&secret), Some(form));

    tokio::time::advance(Duration::from_secs(3601)).await;
    assert_eq!(pending.page(&secret), None);

    let address = pending.open_page("example-host", LOCAL).unwrap();
    assert_ne!(secret_of(&address), secret);
    pending.end();
    assert_eq!(pending.page(secret_of(&address)), None);
}

#[test]
fn a_form_for_a_page_of_the_admin_has_no_page_of_its_own() {
    let pending = Pending::default();
    let form = pending.open("example-host", ORIGIN).unwrap();
    assert_eq!(pending.page(""), None);
    assert_eq!(pending.page(state_of(&form)), None);
}

#[test]
fn the_answer_of_github_is_the_code_and_the_state_of_the_query() {
    let created = |code: &str, state: &str| {
        Some(Created {
            code: code.to_owned(),
            state: state.to_owned(),
        })
    };
    assert_eq!(
        Created::of_query("code=0123abcd&state=s-t_A9"),
        created("0123abcd", "s-t_A9")
    );
    assert_eq!(
        Created::of_query("state=s-t_A9&other=1&code=0123abcd"),
        created("0123abcd", "s-t_A9")
    );
    let long = "a".repeat(129);
    let refused = [
        String::new(),
        "code=0123abcd".to_owned(),
        "state=s-t_A9".to_owned(),
        "code=&state=s-t_A9".to_owned(),
        "code=0123abcd&state=".to_owned(),
        "code=0123abcd&code=0123abcd&state=s-t_A9".to_owned(),
        "code=0123abcd&state=s-t_A9&state=x".to_owned(),
        "code=0123%61bcd&state=s-t_A9".to_owned(),
        "code=0123abcd&state=s.t".to_owned(),
        "code=0123 abcd&state=s-t_A9".to_owned(),
        "code=0123abcd&state=\"><script>".to_owned(),
        "codex=0123abcd&state=s-t_A9".to_owned(),
        "Code=0123abcd&State=s-t_A9".to_owned(),
        format!("code={long}&state=s-t_A9"),
        format!("code=0123abcd&state={long}"),
    ];
    for query in refused {
        assert_eq!(Created::of_query(&query), None, "{query}");
    }
    let longest = "a".repeat(128);
    assert!(Created::of_query(&format!("code={longest}&state=s")).is_some());
}
