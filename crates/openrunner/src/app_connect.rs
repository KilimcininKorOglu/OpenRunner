//! The start of the connection with a GitHub App. The browser of the admin
//! sends a form to GitHub, which registers the App and sends the browser
//! back with a code. The form carries a secret of one use, and only the
//! answer that brings it back is taken, so that nobody else can give the
//! server an App.

use std::cell::RefCell;
use std::io;
use std::time::Duration;

use aws_lc_rs::constant_time::verify_slices_are_equal;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use openrunner_protocol::github::{Api, RequestError};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::json;
use thiserror::Error;
use tokio::time::Instant;

use crate::command::Terminal;
use crate::github_app::{AppStore, AppStoreError, ConnectedApp};
use crate::password::PasswordError;
use crate::serve::one_line;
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

/// The page that sends the form for a server whose own page the browser of
/// the admin does not reach, and shows what GitHub sent back.
pub const PAGE: &str = "https://openrunner.keremgok.tr/connect/";

/// The form that registers the App.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Form {
    /// Where the form goes.
    pub action: String,
    /// The value of its field `manifest`.
    pub manifest: String,
    /// The secret of the form, which `action` holds too.
    #[serde(skip)]
    pub state: String,
}

impl Form {
    /// The address of [`PAGE`] with the manifest and the secret of this
    /// form. They are behind the `#`, which a browser sends to no server.
    /// The page knows the address of GitHub itself and takes none.
    #[must_use]
    pub fn link(&self) -> String {
        let form = json!({ "manifest": self.manifest, "state": self.state });
        format!("{PAGE}#{}", URL_SAFE_NO_PAD.encode(form.to_string()))
    }
}

/// What GitHub sent the browser back with.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Created {
    pub code: String,
    pub state: String,
}

impl Created {
    /// What [`PAGE`] shows the admin: the code, a `.` and the state, which
    /// has no `.` itself. Another text has no state, which belongs to no
    /// form.
    #[must_use]
    pub fn parse(shown: &str) -> Self {
        let shown = shown.trim();
        let (code, state) = shown.rsplit_once('.').unwrap_or((shown, ""));
        Self {
            code: code.to_owned(),
            state: state.to_owned(),
        }
    }
}

/// The secret of the form that is out, and when it went out.
#[derive(Default)]
pub struct Pending(RefCell<Option<(String, Instant)>>);

impl Pending {
    /// The form for the server `machine`; GitHub sends the browser back to
    /// `redirect`. It takes the place of the form before it.
    ///
    /// # Errors
    ///
    /// Fails when the system gives no random bytes.
    pub fn open(&self, machine: &str, redirect: &str) -> Result<Form, PasswordError> {
        let state = token::random()?;
        let manifest = json!({
            "name": name(machine, &token::random()?),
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
            state: state.clone(),
        };
        self.0.replace(Some((state, Instant::now())));
        Ok(form)
    }

    /// Whether `state` is the secret of the form that is out. Another
    /// answer and one that comes too late end that form.
    #[must_use]
    pub fn holds(&self, state: &str) -> bool {
        let mut out = self.0.borrow_mut();
        let fits = out.as_ref().is_some_and(|(secret, since)| {
            since.elapsed() < STATE_LIFE
                && verify_slices_are_equal(secret.as_bytes(), state.as_bytes()).is_ok()
        });
        if !fits {
            *out = None;
        }
        fits
    }

    /// Ends the form that is out, when its answer is used.
    pub fn end(&self) {
        self.0.take();
    }

    /// Whether `state` is the secret of the form that is out. Every call
    /// ends that form.
    #[must_use]
    pub fn close(&self, state: &str) -> bool {
        let fits = self.holds(state);
        self.end();
        fits
    }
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

const TAKEN: &str = "This server has a GitHub App already.";
const WRONG_ANSWER: &str = "This is not the text that the page shows for this address. \
                            Nothing was changed.";
const APP_LEFT: &str = "If your GitHub account shows the new App under Settings > Developer \
                        settings > GitHub Apps, delete it there before you start again.";

/// The command `app connect` for the server `machine`: writes the address
/// that registers the App, reads the text that the page of that address
/// shows, and keeps the App. Returns whether the server has the App now.
///
/// # Errors
///
/// Fails when the terminal cannot be used or the system gives no random
/// bytes.
pub async fn connect<T: Terminal>(
    api: &Api,
    client: &Client,
    apps: &AppStore,
    machine: &str,
    terminal: &mut T,
) -> Result<bool, PasswordError> {
    if apps.is_taken() {
        terminal.write_error(TAKEN)?;
        return Ok(false);
    }
    let Some(code) = ask(machine, terminal)? else {
        terminal.write_error(WRONG_ANSWER)?;
        return Ok(false);
    };
    let exchanged = exchange(api, client, apps, &code).await;
    // The answer of a server may repeat the code and hold any character.
    let exchanged = exchanged.map_err(|error| one_line(&error.to_string().replace(&code, "***")));
    Ok(tell(exchanged, terminal)?)
}

/// Writes the address and reads the text of its page. Gives the code of
/// the text when the text belongs to that address.
fn ask<T: Terminal>(machine: &str, terminal: &mut T) -> Result<Option<String>, PasswordError> {
    let pending = Pending::default();
    let link = pending.open(machine, PAGE)?.link();
    terminal.write(&format!(
        "Open this address in a browser, on any computer:\n\n{link}\n\n\
         GitHub registers an App for this server in your account. The page shows a text then.\n\
         Enter that text: "
    ))?;
    let created = Created::parse(&terminal.read_line()?.unwrap_or_default());
    let code = pending.close(&created.state).then_some(created.code);
    Ok(code.filter(|code| !code.is_empty()))
}

/// Writes how the exchange ended; whether the server has the App.
fn tell<T: Terminal>(
    exchanged: Result<ConnectedApp, String>,
    terminal: &mut T,
) -> io::Result<bool> {
    match exchanged {
        Ok(app) => {
            terminal.write(&format!(
                "The GitHub App {} of {} is connected.\nChoose its repositories: {}\n",
                app.slug,
                app.owner,
                app.install()
            ))?;
            Ok(true)
        }
        Err(error) => {
            terminal.write_error(&format!("The GitHub App was not connected: {error}."))?;
            terminal.write_error(APP_LEFT)?;
            Ok(false)
        }
    }
}

#[cfg(test)]
#[path = "app_connect_tests.rs"]
mod tests;
