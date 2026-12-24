//! The start of the connection with a GitHub App. The browser of the admin
//! sends a form to GitHub, which registers the App and sends the browser
//! back with a code. The form carries a secret of one use, and only the
//! answer that brings it back is taken, so that nobody else can give the
//! server an App.

use std::cell::RefCell;
use std::time::Duration;

use aws_lc_rs::constant_time::verify_slices_are_equal;
use openrunner_protocol::github::{Api, RequestError};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::json;
use thiserror::Error;
use tokio::time::Instant;

use crate::github_app::{AppStore, AppStoreError, ConnectedApp};
use crate::password::PasswordError;
use crate::token;

/// How long GitHub takes the code of a registered App.
pub const STATE_LIFE: Duration = Duration::from_hours(1);

/// The longest name GitHub gives an App.
const NAME_LIMIT: usize = 34;
const NAME_START: &str = "openrunner-";
/// The random letters at the end of the name, which is one name for all
/// accounts of GitHub.
const NAME_END: usize = 6;

const REGISTER: &str = "https://github.com/settings/apps/new";
const HOME: &str = "https://github.com/KilimcininKorOglu/OpenRunner";

/// The path of the page of the server that sends the form, for an admin
/// who has no open page of the server. The secret of the page follows it.
pub const START: &str = "/github-app/start/";
/// The path that GitHub sends the browser back to after that page.
pub const CREATED: &str = "/github-app/created";

/// The longest code or secret that an answer may bring.
const LONGEST: usize = 128;

/// The form that registers the App.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Form {
    /// Where the form goes.
    pub action: String,
    /// The value of its field `manifest`.
    pub manifest: String,
    /// The name that the manifest gives the App.
    #[serde(skip)]
    pub name: String,
}

/// What GitHub sent the browser back with.
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Created {
    pub code: String,
    pub state: String,
}

impl Created {
    /// What the `query` of the address brings that GitHub sent the browser
    /// to: `code` and `state`, each once and of letters, digits, `-` and
    /// `_` only. Another query is no answer of GitHub.
    #[must_use]
    pub fn of_query(query: &str) -> Option<Self> {
        let value = |name: &str| {
            let mut found = query
                .split('&')
                .filter_map(|pair| pair.strip_prefix(name)?.strip_prefix('='));
            match (found.next(), found.next()) {
                (Some(value), None) if is_plain(value) => Some(value.to_owned()),
                _ => None,
            }
        };
        Some(Self {
            code: value("code")?,
            state: value("state")?,
        })
    }
}

fn is_plain(value: &str) -> bool {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_';
    !value.is_empty() && value.len() <= LONGEST && value.bytes().all(plain)
}

/// The form that is out.
struct Out {
    /// The secret that the answer of GitHub brings back.
    state: String,
    since: Instant,
    /// The secret of the page of the server that sends the form, and the
    /// form. None when a page of the admin sends it.
    page: Option<(String, Form)>,
}

/// The form that is out, with its secrets.
#[derive(Default)]
pub struct Pending(RefCell<Option<Out>>);

impl Pending {
    /// The form for the server `machine`; GitHub sends the browser back to
    /// `redirect`. It takes the place of the form before it.
    ///
    /// # Errors
    ///
    /// Fails when the system gives no random bytes.
    pub fn open(&self, machine: &str, redirect: &str) -> Result<Form, PasswordError> {
        let (state, form) = form(machine, redirect)?;
        self.0.replace(Some(Out {
            state,
            since: Instant::now(),
            page: None,
        }));
        Ok(form)
    }

    /// The address of the page that sends the form for the server
    /// `machine`, which browsers reach at `origin`. GitHub sends the
    /// browser back to [`CREATED`] there. The address holds a secret,
    /// because the page shows the secret of the form. It takes the place
    /// of the form before it.
    ///
    /// # Errors
    ///
    /// Fails when the system gives no random bytes.
    pub fn open_page(&self, machine: &str, origin: &str) -> Result<String, PasswordError> {
        let (state, form) = form(machine, &format!("{origin}{CREATED}"))?;
        let secret = token::random()?;
        let address = format!("{origin}{START}{secret}");
        self.0.replace(Some(Out {
            state,
            since: Instant::now(),
            page: Some((secret, form)),
        }));
        Ok(address)
    }

    /// The form of the page with the secret `secret`.
    #[must_use]
    pub fn page(&self, secret: &str) -> Option<Form> {
        let out = self.0.borrow();
        let out = out
            .as_ref()
            .filter(|out| out.since.elapsed() < STATE_LIFE)?;
        let (known, form) = out.page.as_ref()?;
        is_same(known, secret).then(|| form.clone())
    }

    /// Whether `state` is the secret of the form that is out. An answer
    /// that comes too late ends that form. Another answer does not, so
    /// that nobody ends the form of the admin with a wrong one.
    #[must_use]
    pub fn holds(&self, state: &str) -> bool {
        let mut out = self.0.borrow_mut();
        let late = |out: &Out| out.since.elapsed() >= STATE_LIFE;
        if out.as_ref().is_some_and(late) {
            *out = None;
        }
        out.as_ref().is_some_and(|out| is_same(&out.state, state))
    }

    /// Ends the form that is out, when its answer is used.
    pub fn end(&self) {
        self.0.take();
    }
}

/// Whether two secrets are the same; the time tells nothing about them.
fn is_same(known: &str, given: &str) -> bool {
    verify_slices_are_equal(known.as_bytes(), given.as_bytes()).is_ok()
}

/// A new secret and the form with it for the server `machine`.
fn form(machine: &str, redirect: &str) -> Result<(String, Form), PasswordError> {
    let state = token::random()?;
    let name = name(machine, &token::random()?);
    let manifest = json!({
        "name": name,
        "url": HOME,
        // No event is sent, but a manifest must name where one would go.
        "hook_attributes": { "url": HOME, "active": false },
        "redirect_url": redirect,
        "public": false,
        "default_permissions": { "administration": "write", "metadata": "read" },
    });
    let form = Form {
        action: format!("{REGISTER}?state={state}"),
        manifest: manifest.to_string(),
        name,
    };
    Ok((state, form))
}

/// A name for the App of `machine` that no other App has: letters, digits
/// and `-` only, with letters and digits of `random` at its end.
fn name(machine: &str, random: &str) -> String {
    let plain = |text: &str| -> String {
        let kept = text.chars().filter(char::is_ascii_alphanumeric);
        kept.map(|letter| letter.to_ascii_lowercase()).collect()
    };
    let end: String = plain(random).chars().take(NAME_END).collect();
    let room = NAME_LIMIT - NAME_START.len() - NAME_END - 1;
    let machine: String = plain(machine).chars().take(room).collect();
    if machine.is_empty() {
        return format!("{NAME_START}{end}");
    }
    format!("{NAME_START}{machine}-{end}")
}

/// Why the code of a registered App gave the server no App.
#[derive(Debug, Error)]
pub enum ExchangeError {
    #[error(transparent)]
    Store(#[from] AppStoreError),
    #[error(transparent)]
    Request(#[from] RequestError),
}

/// Changes `code` at GitHub for the App and its key, and keeps them in
/// `apps`. The code is good for one exchange, so it is not spent while the
/// server has an App.
///
/// # Errors
///
/// Fails when the server has an App, GitHub does not give one for the code
/// or the App cannot be kept.
pub async fn exchange(
    api: &Api,
    client: &Client,
    apps: &AppStore,
    code: &str,
) -> Result<ConnectedApp, ExchangeError> {
    if apps.is_taken() {
        return Err(AppStoreError::Connected.into());
    }
    let app = api.convert_manifest(client, code).await?;
    Ok(apps.save(&app)?)
}

#[cfg(test)]
#[path = "app_connect_tests.rs"]
mod tests;
