//! The files a config refresh reads and writes for one registration
//! (`src/Runner.Listener/RunnerConfigUpdater.cs` and
//! `src/Runner.Common/ConfigurationStore.cs:252-395` at actions/runner d1eb12d4).
//!
//! A registration directory holds `.runner_migrated` and
//! `.credentials_migrated` next to the originals, as the official runner does.
//! A JIT registration lives in memory, so its files and the migrated ones
//! stay in memory too.
//!
//! The official runner writes a migrated file by serializing what it parsed
//! (`IOUtil.SaveObject`). `OpenRunner` writes the text it gets, after the
//! checks that read the file back: the size limit, UTF-8, repeated keys,
//! required fields and https URLs. A text that fails them writes nothing.

use std::path::{Path, PathBuf};

use openrunner_protocol::config_refresh::ConfigType;

use crate::files::{self, Access};
use crate::jit;
use crate::registration::{
    self, CREDENTIALS_FILE, CREDENTIALS_MIGRATED_FILE, OAuthCredentials, RUNNER_FILE,
    RUNNER_MIGRATED_FILE, RegistrationError, RunnerSettings,
};

/// Where the files of one registration live.
#[derive(Clone, Debug)]
pub enum ConfigStore {
    /// A registration directory.
    Dir(PathBuf),
    /// A JIT registration.
    Memory(MemoryFiles),
}

/// The text of `.runner` and `.credentials` of a JIT registration, and the
/// migrated texts once a config refresh keeps them.
#[derive(Clone, Debug)]
pub struct MemoryFiles {
    runner: String,
    credentials: String,
    runner_migrated: Option<String>,
    credentials_migrated: Option<String>,
}

impl MemoryFiles {
    fn original(&self, kind: ConfigType) -> &str {
        match kind {
            ConfigType::Runner => &self.runner,
            ConfigType::Credentials => &self.credentials,
        }
    }

    fn migrated(&self, kind: ConfigType) -> Option<&str> {
        match kind {
            ConfigType::Runner => self.runner_migrated.as_deref(),
            ConfigType::Credentials => self.credentials_migrated.as_deref(),
        }
    }

    fn migrated_mut(&mut self, kind: ConfigType) -> &mut Option<String> {
        match kind {
            ConfigType::Runner => &mut self.runner_migrated,
            ConfigType::Credentials => &mut self.credentials_migrated,
        }
    }
}

/// The original and the migrated file name of `kind`.
const fn names(kind: ConfigType) -> (&'static str, &'static str) {
    match kind {
        ConfigType::Runner => (RUNNER_FILE, RUNNER_MIGRATED_FILE),
        ConfigType::Credentials => (CREDENTIALS_FILE, CREDENTIALS_MIGRATED_FILE),
    }
}

impl ConfigStore {
    /// A JIT registration with the text of its `.runner` and `.credentials`.
    #[must_use]
    pub fn memory(runner: String, credentials: String) -> Self {
        Self::Memory(MemoryFiles {
            runner,
            credentials,
            runner_migrated: None,
            credentials_migrated: None,
        })
    }

    /// The registration directory; a JIT registration has none.
    #[must_use]
    pub fn dir(&self) -> Option<&Path> {
        match self {
            Self::Dir(dir) => Some(dir),
            Self::Memory(_) => None,
        }
    }

    /// The text of `.runner` or `.credentials`, which a config refresh sends
    /// (`RunnerConfigUpdater.cs:81-83, 136-138`); a byte order mark is dropped,
    /// as `File.ReadAllText` drops it.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read or fails the checks of
    /// [`files::read_text`].
    pub fn original_text(&self, kind: ConfigType) -> Result<String, RegistrationError> {
        match self {
            Self::Dir(dir) => Ok(files::read_text(&dir.join(names(kind).0), Access::Private)?),
            Self::Memory(memory) => Ok(memory.original(kind).to_owned()),
        }
    }

    /// `.runner_migrated`, or `None` when there is none (`GetMigratedSettings`).
    ///
    /// # Errors
    ///
    /// Fails when the file is there but cannot be read or fails the checks
    /// `.runner` passes.
    pub fn migrated_settings(&self) -> Result<Option<RunnerSettings>, RegistrationError> {
        let (path, text) = self.migrated_text(ConfigType::Runner)?;
        text.map(|text| registration::settings_from_text(&path, &text))
            .transpose()
    }

    /// `.credentials_migrated` when its scheme is `OAuth`, else `None`
    /// (`CredentialManager.cs:53-58`).
    ///
    /// # Errors
    ///
    /// Fails when the file is there but cannot be read, is not JSON of the
    /// expected shape, or has the `OAuth` scheme and fails the checks
    /// `.credentials` passes.
    pub fn migrated_credentials(&self) -> Result<Option<OAuthCredentials>, RegistrationError> {
        let (path, text) = self.migrated_text(ConfigType::Credentials)?;
        match text {
            Some(text) => registration::migrated_credentials_from_text(&path, &text),
            None => Ok(None),
        }
    }

    /// Keeps `text` as the migrated file of `kind` once it passes the checks
    /// the file is read with; a directory gets it written atomically with
    /// mode 0600 (`SaveMigratedSettings`, `SaveMigratedCredential`).
    ///
    /// # Errors
    ///
    /// Fails when `text` is larger than [`files::MAX_FILE_BYTES`], is not a
    /// file of `kind` that the readers accept (credentials must have the
    /// `OAuth` scheme), or cannot be written. Nothing is kept then.
    pub fn save_migrated(&mut self, kind: ConfigType, text: &str) -> Result<(), RegistrationError> {
        let path = self.migrated_path(kind);
        let text = files::text_from_bytes(&path, text.as_bytes().to_vec())?;
        check_migrated(&path, kind, &text)?;
        match self {
            Self::Dir(_) => Ok(files::write_private(&path, text.as_bytes())?),
            Self::Memory(memory) => {
                *memory.migrated_mut(kind) = Some(text);
                Ok(())
            }
        }
    }

    /// The path that names the migrated file of `kind`, on disk or in errors.
    fn migrated_path(&self, kind: ConfigType) -> PathBuf {
        let name = names(kind).1;
        match self {
            Self::Dir(dir) => dir.join(name),
            Self::Memory(_) => Path::new(jit::LABEL).join(name),
        }
    }

    fn migrated_text(
        &self,
        kind: ConfigType,
    ) -> Result<(PathBuf, Option<String>), RegistrationError> {
        let path = self.migrated_path(kind);
        let text = match self {
            Self::Dir(_) => files::read_text_if_present(&path, Access::Private)?,
            Self::Memory(memory) => memory.migrated(kind).map(str::to_owned),
        };
        Ok((path, text))
    }
}

/// The checks the reader of `kind` makes; credentials must be taken.
fn check_migrated(path: &Path, kind: ConfigType, text: &str) -> Result<(), RegistrationError> {
    match kind {
        ConfigType::Runner => registration::settings_from_text(path, text).map(drop),
        ConfigType::Credentials => {
            match registration::migrated_credentials_from_text(path, text)? {
                Some(_) => Ok(()),
                None => Err(registration::invalid(path, "scheme is not OAuth")),
            }
        }
    }
}

#[cfg(test)]
#[path = "config_store_tests.rs"]
mod tests;
