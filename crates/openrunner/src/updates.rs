//! The new versions of a serving process: how it finds one and how it installs
//! it. The process sees the installed one by itself and restarts on it.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use openrunner_protocol::http::HttpError;
use reqwest::Client;
use rustix::fs::{Access, access};

use crate::command::Silent;
use crate::settings::SettingsStore;
use crate::update::{self, Options, RELEASE_PUBLIC_KEY, UpdateError};

/// When the process looks for a new version.
#[derive(Clone, Copy)]
pub struct Looks {
    /// The wait before the first look. A process that ends and starts again
    /// and again does not get to it.
    pub first: Duration,
    /// The wait between two looks.
    pub interval: Duration,
}

impl Looks {
    pub const DAILY: Self = Self {
        first: Duration::from_secs(60),
        interval: Duration::from_hours(24),
    };
}

/// Makes the client of one look or one install, so that an idle process
/// keeps none.
pub type Download = Box<dyn Fn() -> Result<Client, HttpError>>;

/// What a serving process knows about new versions and how it installs one.
pub struct Updates {
    /// The link the process was started through; none when the process does
    /// not restart on what is installed there.
    link: Option<PathBuf>,
    data_dir: PathBuf,
    settings: Rc<SettingsStore>,
    download: Download,
    /// The key each version must be signed with.
    public_key: String,
    /// The new version that the last look found.
    found: RefCell<Option<String>>,
}

impl Updates {
    /// The new versions for the process that was started through `link` and
    /// serves `data_dir`. `settings` tells where they are, and `download`
    /// makes the client that gets them.
    #[must_use]
    pub fn new(
        link: Option<&Path>,
        data_dir: &Path,
        settings: Rc<SettingsStore>,
        download: Download,
    ) -> Self {
        Self {
            link: link.map(Path::to_path_buf),
            data_dir: data_dir.to_path_buf(),
            settings,
            download,
            public_key: RELEASE_PUBLIC_KEY.to_owned(),
            found: RefCell::default(),
        }
    }

    /// The version that is newer than this program, if one is known.
    #[must_use]
    pub fn new_version(&self) -> Option<String> {
        self.found.borrow().clone()
    }

    /// Whether the process can install a version and restart on it.
    #[must_use]
    pub fn can_install(&self) -> bool {
        let Some(link) = &self.link else {
            return false;
        };
        let link = update::replaced_link(link, &self.data_dir);
        let versions = self.data_dir.join(update::VERSIONS);
        is_writable(&versions) && link.parent().is_some_and(is_writable)
    }

    /// Whether the link leads to `version` already.
    #[must_use]
    pub fn is_installed(&self, version: &str) -> bool {
        let link = self.link.as_deref();
        link.is_some_and(|link| update::leads_to(link, &self.data_dir, version))
    }

    /// Looks for a version that is newer than this program.
    ///
    /// # Errors
    ///
    /// Fails when the config file or the latest release cannot be read; what
    /// an earlier look found stays then.
    pub async fn look(&self) -> Result<(), UpdateError> {
        let options = self.options(None)?;
        let found = update::newer_version(&(self.download)()?, &options).await?;
        self.found.replace(found);
        Ok(())
    }

    /// Installs `version` and points the link to it.
    ///
    /// # Errors
    ///
    /// Fails when the version cannot be loaded, is not signed with the key
    /// or cannot be written; the link is unchanged then.
    pub async fn install(&self, version: &str) -> Result<(), UpdateError> {
        let options = self.options(Some(version.to_owned()))?;
        let client = (self.download)()?;
        update::run_with_key(&client, &options, &self.public_key, &mut Silent).await?;
        self.found.replace(None);
        Ok(())
    }

    /// What the process runs and what the config file holds now. The link
    /// and the data directory are the ones of the start, since the process
    /// restarts only on what is installed there.
    fn options(&self, target_version: Option<String>) -> Result<Options, UpdateError> {
        let config = self
            .settings
            .current()
            .map_err(|error| UpdateError::Config(error.to_string()))?;
        Ok(Options {
            current_version: env!("CARGO_PKG_VERSION").to_owned(),
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            update_url: config.update_url,
            data_dir: self.data_dir.clone(),
            bin_link: self.link.clone().unwrap_or(config.bin_link),
            check_only: false,
            target_version,
            force: false,
        })
    }
}

/// Whether files can be made in the directory `path`.
fn is_writable(path: &Path) -> bool {
    access(path, Access::WRITE_OK | Access::EXEC_OK).is_ok()
}

#[cfg(test)]
#[path = "updates_tests.rs"]
pub(crate) mod tests;
