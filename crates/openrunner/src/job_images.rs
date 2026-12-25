//! Removes the old version of a job image once its name leads to a newer one.
//!
//! After each job, the ID behind every image that the job pulled goes to a
//! file in the data directory. When a name leads to another ID than before,
//! the image it led to is an old version. It is removed when it has no tag
//! left; the engine refuses while a container uses it, and then the next job
//! tries again. No other image is touched.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use openrunner_worker::process::{self, Cancel, Command, Ended, Stream, Waits};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::files::{self, Access};

/// The file of the record in the data directory.
pub const FILE: &str = "job-images.json";

/// The tag that the engine lists for an image without one.
const NO_TAG: &str = "<none>";

/// The images of the jobs of the process; a clone is the same.
#[derive(Clone)]
pub struct JobImages {
    file: PathBuf,
    /// Held while the record is read, used and written.
    turn: Rc<Mutex<()>>,
}

/// What the file holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Record {
    /// The image name and the ID that it led to after its last job.
    current: BTreeMap<String, String>,
    /// The IDs that a name led to before.
    old: BTreeSet<String>,
}

/// How the docker commands run.
pub struct Engine<'a> {
    pub docker: &'a str,
    pub cwd: &'a Path,
    pub env: &'a [(String, String)],
    pub waits: Waits,
    pub cancel: Cancel<'a>,
}

impl JobImages {
    /// The images whose record is in `file`.
    #[must_use]
    pub fn new(file: PathBuf) -> Self {
        Self {
            file,
            turn: Rc::default(),
        }
    }

    /// Records the IDs of `used`, the images that a job pulled, and removes
    /// the old versions; returns the IDs of the removed ones.
    ///
    /// # Errors
    ///
    /// Why the record could not be read or written, or why a docker command
    /// did not run. The next job tries again.
    pub async fn settle(
        &self,
        engine: &mut Engine<'_>,
        used: &BTreeSet<String>,
    ) -> Result<Vec<String>, String> {
        let _turn = self.turn.lock().await;
        let before = self.load().await?;
        let mut record = before.clone();
        for name in used.iter().filter(|name| is_name(name)) {
            if let Some(id) = engine.id_of(name).await? {
                record.note(name, &id);
            }
        }
        let mut removed = Vec::new();
        if record != before || !record.old.is_empty() {
            removed = record.remove_old(engine).await?;
        }
        if record != before {
            self.save(record).await?;
        }
        Ok(removed)
    }

    async fn load(&self) -> Result<Record, String> {
        let file = self.file.clone();
        off_thread(move || {
            let Some(text) = files::read_text_if_present(&file, Access::Private)
                .map_err(|error| error.to_string())?
            else {
                return Ok(Record::default());
            };
            let mut record: Record = serde_json::from_str(&text)
                .map_err(|error| format!("{}: {error}", file.display()))?;
            record.old.retain(|id| is_id(id));
            record.current.retain(|_, id| is_id(id));
            Ok(record)
        })
        .await
    }

    async fn save(&self, record: Record) -> Result<(), String> {
        let file = self.file.clone();
        off_thread(move || {
            let text = serde_json::to_vec(&record).map_err(|error| error.to_string())?;
            files::write_private(&file, &text).map_err(|error| error.to_string())
        })
        .await
    }
}

impl Record {
    /// Keeps that `name` leads to `id` now.
    fn note(&mut self, name: &str, id: &str) {
        if let Some(before) = self.current.insert(name.to_owned(), id.to_owned())
            && before != id
        {
            self.old.insert(before);
        }
    }

    /// Removes the old versions that nothing needs; returns their IDs.
    async fn remove_old(&mut self, engine: &mut Engine<'_>) -> Result<Vec<String>, String> {
        let tagged = engine.list().await?;
        let mut removed = Vec::new();
        for id in self.settle(&tagged) {
            if engine.remove(&id).await? {
                self.old.remove(&id);
                removed.push(id);
            }
        }
        Ok(removed)
    }

    /// Forgets the images that are not in `tagged`, which tells of each image
    /// whether it has a tag. Returns the old versions to remove: those
    /// without a tag that no name of a job leads to.
    fn settle(&mut self, tagged: &BTreeMap<String, bool>) -> Vec<String> {
        self.current.retain(|_, id| tagged.contains_key(id));
        let current: BTreeSet<&String> = self.current.values().collect();
        self.old
            .retain(|id| tagged.contains_key(id) && !current.contains(id));
        let untagged = self.old.iter().filter(|id| tagged.get(*id) == Some(&false));
        untagged.cloned().collect()
    }
}

impl Engine<'_> {
    /// The ID of the image `name`, or `None` when there is no such image.
    async fn id_of(&mut self, name: &str) -> Result<Option<String>, String> {
        let arguments = format!("image inspect --format \"{{{{.Id}}}}\" {name}");
        let (code, lines) = self.run(&arguments).await?;
        let id = lines.into_iter().next().filter(|id| is_id(id));
        Ok(id.filter(|_| code == 0))
    }

    /// Whether each image of the engine has a tag, by its ID.
    async fn list(&mut self) -> Result<BTreeMap<String, bool>, String> {
        let arguments = "images --all --no-trunc --format \"{{.ID}} {{.Tag}}\"";
        let (code, lines) = self.run(arguments).await?;
        if code != 0 {
            return Err(format!("docker images exited with code {code}"));
        }
        let mut tagged = BTreeMap::new();
        for line in &lines {
            if let Some((id, tag)) = line.split_once(' ') {
                *tagged.entry(id.to_owned()).or_default() |= tag != NO_TAG;
            }
        }
        Ok(tagged)
    }

    /// Removes the image `id`; false when the engine refuses, as it does
    /// while a container uses the image.
    async fn remove(&mut self, id: &str) -> Result<bool, String> {
        let (code, _) = self.run(&format!("image rm {id}")).await?;
        Ok(code == 0)
    }

    /// The exit code and the standard output of a docker command.
    async fn run(&mut self, arguments: &str) -> Result<(i32, Vec<String>), String> {
        let command = Command {
            program: self.docker,
            arguments,
            directory: self.cwd,
            env: self.env,
        };
        let mut lines = Vec::new();
        let mut keep = |stream, line| {
            if stream == Stream::Stdout {
                lines.push(line);
            }
        };
        let ended = process::run(&command, self.waits, Some(&mut self.cancel), &mut keep).await;
        match ended.map_err(|error| error.to_string())? {
            Ended::Exited(code) => Ok((code, lines)),
            Ended::Canceled => Err("a docker command was stopped".to_owned()),
        }
    }
}

/// Whether `text` is an image ID, the only thing that is ever removed.
fn is_id(text: &str) -> bool {
    let digest = text.strip_prefix("sha256:");
    digest.is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// Whether `text` is one argument that is no option.
fn is_name(text: &str) -> bool {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"._-/:@".contains(&byte);
    text.starts_with(|first: char| first.is_ascii_alphanumeric()) && text.bytes().all(plain)
}

/// Runs `work` off the runtime thread, which also renews the job locks.
async fn off_thread<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let done = tokio::task::spawn_blocking(work).await;
    done.map_err(|error| error.to_string())?
}

// The docker of these tests is a script.
#[cfg(test)]
#[cfg(unix)]
#[path = "job_images_tests.rs"]
mod tests;
