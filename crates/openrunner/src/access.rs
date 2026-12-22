//! Who may use the process from outside: the one admin of the config file
//! with each session a login opened, and an MCP client with the token of the
//! config file. Neither opens what the other does. A session is only in
//! memory, because a job that runs on the host can read the files of the
//! process.

use std::cell::RefCell;
use std::sync::Arc;
use std::time::Duration;

use aws_lc_rs::constant_time::verify_slices_are_equal;
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::config::Config;
use crate::password::{PasswordError, PasswordHash};
use crate::token::{self, TokenHash, id};

/// A session ends this long after its last use.
pub const SESSION_LIFE: Duration = Duration::from_hours(7 * 24);

/// One more session ends the one that was not used for the longest time.
const MAX_OPEN: usize = 16;

/// The answer to a wrong login waits this long.
const REFUSAL_WAIT: Duration = Duration::from_secs(1);

/// The login of the admin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Credentials {
    pub user: String,
    pub password: PasswordHash,
}

struct Session {
    /// The digest of its token; the token itself is not kept.
    id: Vec<u8>,
    used: Instant,
}

/// The access settings in use and each open session.
pub struct Access {
    url: RefCell<Option<String>>,
    credentials: RefCell<Option<Credentials>>,
    mcp_token: RefCell<Option<TokenHash>>,
    open: RefCell<Vec<Session>>,
    /// Lets one password be checked at a time, so that logins take one
    /// processor at most.
    checking: Arc<Mutex<()>>,
}

impl Access {
    #[must_use]
    pub fn new(config: &Config) -> Self {
        Self {
            url: RefCell::new(config.web_url.clone()),
            credentials: RefCell::new(config.credentials()),
            mcp_token: RefCell::new(config.mcp_token_hash.clone()),
            open: RefCell::default(),
            checking: Arc::default(),
        }
    }

    /// Puts the settings of `config` in use. Another login ends every
    /// session.
    pub fn update(&self, config: &Config) {
        self.url.replace(config.web_url.clone());
        self.mcp_token.replace(config.mcp_token_hash.clone());
        let credentials = config.credentials();
        if *self.credentials.borrow() != credentials {
            self.open.borrow_mut().clear();
            self.credentials.replace(credentials);
        }
    }

    /// Whether there is a login, without which the web interface is off.
    #[must_use]
    pub fn has_login(&self) -> bool {
        self.credentials.borrow().is_some()
    }

    /// Whether there is a token for MCP, which is off without one.
    #[must_use]
    pub fn has_mcp_token(&self) -> bool {
        self.mcp_token.borrow().is_some()
    }

    #[must_use]
    pub fn is_mcp_token(&self, token: &str) -> bool {
        let known = self.mcp_token.borrow();
        known.as_ref().is_some_and(|known| known.verifies(token))
    }

    /// The address the web interface has outside of this host.
    #[must_use]
    pub fn url(&self) -> Option<String> {
        self.url.borrow().clone()
    }

    /// The token of a new session; none for a wrong login, after a wait
    /// that holds no other login back.
    ///
    /// # Errors
    ///
    /// Fails when the password cannot be checked or the system gives no
    /// random bytes.
    pub async fn login(
        &self,
        user: &str,
        password: String,
    ) -> Result<Option<String>, PasswordError> {
        let known = self.credentials.borrow().clone();
        let valid = match &known {
            Some(known) => self.matches(known, user, password).await?,
            None => false,
        };
        // Another login may have been set while the password was checked.
        if !valid || *self.credentials.borrow() != known {
            tokio::time::sleep(REFUSAL_WAIT).await;
            return Ok(None);
        }
        self.open_session().map(Some)
    }

    /// The password is checked for a wrong user too, so that the time of the
    /// answer does not tell which of them was wrong.
    async fn matches(
        &self,
        known: &Credentials,
        user: &str,
        password: String,
    ) -> Result<bool, PasswordError> {
        let turn = Arc::clone(&self.checking).lock_owned().await;
        let hash = known.password.clone();
        let check = tokio::task::spawn_blocking(move || {
            // The check goes on when its request is gone, and so does its
            // turn.
            let _turn = turn;
            hash.verifies(&password)
        });
        let password_matches = check.await?;
        let user_matches = verify_slices_are_equal(user.as_bytes(), known.user.as_bytes()).is_ok();
        Ok(password_matches && user_matches)
    }

    fn open_session(&self) -> Result<String, PasswordError> {
        let token = token::random()?;
        let mut open = self.open.borrow_mut();
        end_unused(&mut open);
        if open.len() >= MAX_OPEN {
            open.sort_by_key(|session| session.used);
            open.remove(0);
        }
        open.push(Session {
            id: id(&token),
            used: Instant::now(),
        });
        Ok(token)
    }

    /// The user of the open session of `token`, which this use keeps open.
    #[must_use]
    pub fn user(&self, token: &str) -> Option<String> {
        let mut open = self.open.borrow_mut();
        end_unused(&mut open);
        let id = id(token);
        let session = open.iter_mut().find(|session| session.id == id)?;
        session.used = Instant::now();
        let credentials = self.credentials.borrow();
        credentials.as_ref().map(|known| known.user.clone())
    }

    /// Ends the session of `token`.
    pub fn logout(&self, token: &str) {
        let id = id(token);
        self.open.borrow_mut().retain(|session| session.id != id);
    }
}

fn end_unused(open: &mut Vec<Session>) {
    open.retain(|session| session.used.elapsed() < SESSION_LIFE);
}

#[cfg(test)]
#[path = "access_tests.rs"]
pub(crate) mod tests;
