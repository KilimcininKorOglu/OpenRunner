//! The downloads of the actions of a job: several at the same time, each into
//! the shared action cache.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use futures_util::stream::{self, LocalBoxStream, StreamExt as _};
use openrunner_protocol::github::Secret;
use openrunner_protocol::guid::new_guid;
use openrunner_protocol::launch::{ActionDownloadInfo, DownloadAuth, download_tarball};
use openrunner_worker::archive::{DEFAULT_MAX_EXTRACT_BYTES, extract_tar_gz};
use openrunner_worker::blocking::off_thread;
use openrunner_worker::cache::ActionCacheKey;
use reqwest::Client;

use crate::setup::JobSettings;

const MAX_ACTION_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;

/// The archives of one job that are downloaded at the same time.
const PARALLEL_DOWNLOADS: usize = 4;

/// The directory of an action in the cache, or why it is not there.
type Fetched = Result<PathBuf, String>;

/// How the archives of the actions of a job are downloaded.
pub(crate) struct ArchiveAccess {
    /// The token of the job, for an action that comes without one.
    pub token: Option<Secret>,
    pub use_bearer: bool,
}

/// Where the actions of a job come from and go to.
#[derive(Clone, Copy)]
pub(crate) struct ActionSource<'a> {
    pub client: &'a Client,
    pub settings: &'a JobSettings,
    pub access: &'a ArchiveAccess,
}

/// Downloads that run while the caller waits for one of them.
pub(crate) struct Downloads<'a> {
    running: LocalBoxStream<'a, (ActionCacheKey, Fetched)>,
    /// The downloads that nobody took yet.
    expected: HashSet<ActionCacheKey>,
    /// Those of them that ended before their turn.
    done: HashMap<ActionCacheKey, Fetched>,
}

impl<'a> Downloads<'a> {
    /// Downloads `wanted`, each key once, for a job whose actions are in
    /// `actions_dir`. The caller pins the keys.
    pub(crate) fn new(
        source: ActionSource<'a>,
        actions_dir: &Path,
        wanted: Vec<(ActionCacheKey, &'a ActionDownloadInfo)>,
    ) -> Self {
        let expected = wanted.iter().map(|(key, _)| key.clone()).collect();
        let actions_dir = actions_dir.to_path_buf();
        let fetches = wanted.into_iter().map(move |(key, info)| {
            let actions_dir = actions_dir.clone();
            async move {
                let fetched = source.fetch(info, &key, &actions_dir).await;
                (key, fetched)
            }
        });
        Self {
            running: stream::iter(fetches)
                .buffer_unordered(PARALLEL_DOWNLOADS)
                .boxed_local(),
            expected,
            done: HashMap::new(),
        }
    }

    /// Waits for the download of `key`; none when there is none or it was
    /// taken before.
    pub(crate) async fn take(&mut self, key: &ActionCacheKey) -> Option<Fetched> {
        if !self.expected.remove(key) {
            return None;
        }
        while !self.done.contains_key(key) {
            let (ended, fetched) = self.running.next().await?;
            self.done.insert(ended, fetched);
        }
        self.done.remove(key)
    }
}

impl ActionSource<'_> {
    /// Downloads the action of `info` into the cache.
    pub(crate) async fn fetch(
        &self,
        info: &ActionDownloadInfo,
        key: &ActionCacheKey,
        actions_dir: &Path,
    ) -> Fetched {
        let staging = Staging::new(&actions_dir.join(".tmp"))?;
        let auth = DownloadAuth {
            token: info.token.as_ref().or(self.access.token.as_ref()),
            use_bearer_for_codeload: self.access.use_bearer,
        };
        download_tarball(
            self.client,
            &info.tar_url,
            auth,
            &staging.archive,
            MAX_ACTION_ARCHIVE_BYTES,
            self.settings.pause,
        )
        .await
        .map_err(|error| error.to_string())?;
        // The files go with the work, so they are removed after it also when
        // nobody waits for it any more.
        let staging = off_thread(move || {
            let (archive, unpacked) = (&staging.archive, &staging.unpacked);
            extract_tar_gz(archive, unpacked, true, DEFAULT_MAX_EXTRACT_BYTES).map(|()| staging)
        })
        .await
        .map_err(|error| error.to_string())?;
        let stored = self.settings.cache.store_extracted(key, &staging.unpacked);
        stored.map_err(|error| error.to_string())
    }
}

/// The files of one download, removed when it ends.
struct Staging {
    archive: PathBuf,
    unpacked: PathBuf,
}

impl Staging {
    fn new(root: &Path) -> Result<Self, String> {
        fs::create_dir_all(root).map_err(|error| error.to_string())?;
        let id = new_guid().map_err(|error| error.to_string())?;
        Ok(Self {
            archive: root.join(format!("{id}.tar.gz")),
            unpacked: root.join(format!("{id}-unpack")),
        })
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.archive);
        let _ = fs::remove_dir_all(&self.unpacked);
    }
}
