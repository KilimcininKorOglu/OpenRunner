//! The GitHub App of this server: which App it is and its private key, in
//! one file of the data directory that only the service may read.

use std::path::{Path, PathBuf};

use openrunner_protocol::github_app::AppRegistration;
use openrunner_protocol::key::{KeyError, RunnerKey};
use serde::{Deserialize, Serialize};

use crate::files::{self, Access, FileError};

const FILE: &str = "github-app.json";

/// The longest name of an App, of its owner and of its client.
const NAME_LIMIT: usize = 100;

#[derive(Debug, thiserror::Error)]
pub enum AppStoreError {
    #[error(transparent)]
    File(#[from] FileError),
    #[error("{0}: not the file of a GitHub App")]
    Broken(PathBuf),
    #[error("what GitHub answered names no GitHub App")]
    Answer,
    #[error("the key of the GitHub App is refused: {0}")]
    Key(#[from] KeyError),
    #[error("a GitHub App is connected already")]
    Connected,
}

/// The App that the server is connected with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ConnectedApp {
    pub id: u64,
    pub client_id: String,
    /// The name in the addresses of the App.
    pub slug: String,
    /// The account that owns the App.
    pub owner: String,
}

impl ConnectedApp {
    /// The address where the owner chooses the repositories of the App.
    #[must_use]
    pub fn install(&self) -> String {
        format!("https://github.com/apps/{}/installations/new", self.slug)
    }
}

/// The file. It has no `Debug`, so that the key reaches no log.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    id: u64,
    client_id: String,
    slug: String,
    owner: String,
    pem: String,
}

impl Stored {
    /// The App and its key, or none when a name is not one.
    fn checked(self) -> Option<Result<(ConnectedApp, RunnerKey), KeyError>> {
        let names = [&self.client_id, &self.slug, &self.owner];
        if !names.into_iter().all(|name| is_name(name)) {
            return None;
        }
        let app = ConnectedApp {
            id: self.id,
            client_id: self.client_id,
            slug: self.slug,
            owner: self.owner,
        };
        Some(RunnerKey::from_rsa_pem(&self.pem).map(|key| (app, key)))
    }
}

/// Whether `name` can stand in an address and in a header as it is.
fn is_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= NAME_LIMIT
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        && name != "."
        && name != ".."
}

/// Where the App of the server is kept. Each call reads the file, so that
/// an App that another process connected is found without a signal.
#[derive(Clone, Debug)]
pub struct AppStore {
    path: PathBuf,
}

impl AppStore {
    #[must_use]
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(FILE),
        }
    }

    /// Whether the server has a file of an App, whatever it holds.
    #[must_use]
    pub fn is_taken(&self) -> bool {
        self.path.symlink_metadata().is_ok()
    }

    /// Whether the server can keep a new App.
    ///
    /// # Errors
    ///
    /// Fails when the server has a file of an App, and when no file can be
    /// made in its data directory.
    pub fn check_room(&self) -> Result<(), AppStoreError> {
        if self.is_taken() {
            return Err(AppStoreError::Connected);
        }
        let dir = self.path.parent().unwrap_or(&self.path);
        files::can_make_files(dir).map_err(|source| {
            let path = dir.to_path_buf();
            FileError::Io { path, source }.into()
        })
    }

    /// The connected App; none when the server has no App.
    ///
    /// # Errors
    ///
    /// Fails as [`Self::key`] does.
    pub fn app(&self) -> Result<Option<ConnectedApp>, AppStoreError> {
        Ok(self.key()?.map(|(app, _)| app))
    }

    /// The connected App with its key; none when the server has no App.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read, another account can read it, or
    /// it does not hold an App with a key that signs.
    pub fn key(&self) -> Result<Option<(ConnectedApp, RunnerKey)>, AppStoreError> {
        let Some(text) = files::read_text_if_present(&self.path, Access::Private)? else {
            return Ok(None);
        };
        let broken = || AppStoreError::Broken(self.path.clone());
        let stored: Stored = serde_json::from_str(&text).map_err(|_| broken())?;
        Ok(Some(stored.checked().ok_or_else(broken)??))
    }

    /// Keeps `app` as the App of the server.
    ///
    /// # Errors
    ///
    /// Fails when the server has a file of an App already, whatever it
    /// holds, when `app` has a name that is not one or a key that does not
    /// sign, and when the file cannot be written. Nothing is written then.
    pub fn save(&self, app: &AppRegistration) -> Result<ConnectedApp, AppStoreError> {
        if self.is_taken() {
            return Err(AppStoreError::Connected);
        }
        let stored = Stored {
            id: app.id,
            client_id: app.client_id.clone(),
            slug: app.slug.clone(),
            owner: app.owner.clone(),
            pem: app.pem.expose().to_owned(),
        };
        let text = serde_json::to_string(&stored).map_err(|_| AppStoreError::Answer)?;
        let (connected, _) = stored.checked().ok_or(AppStoreError::Answer)??;
        files::write_private_for_owner(&self.path, text.as_bytes())?;
        Ok(connected)
    }
}

#[cfg(test)]
#[path = "github_app_tests.rs"]
pub(crate) mod tests;
