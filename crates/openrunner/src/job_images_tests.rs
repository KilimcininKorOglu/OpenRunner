// The required behavior is the decision of the owner: when a newer version of
// an image that a job pulled arrives, the old version goes if it has no tag
// left and no container uses it, and no other image is touched. The fake
// engine answers as docker does on both of its image stores: it refuses to
// remove an image that a running or a stopped container uses.

use std::fs;
use std::pin::pin;

use tempfile::TempDir;

use super::*;
use crate::test_files::PermissionsExt;

const NAME: &str = "registry.example/job:full";

/// `names` holds `<name> <id>` lines, `images` holds `<id> <tag>` lines and
/// `busy` the IDs that a container uses.
const FAKE: &str = r#"#!/bin/sh
dir="${0%/*}"
for last in "$@"; do :; done
case "$1 $2" in
  "image inspect")
    while read -r name id; do
      if [ "$name" = "$last" ]; then echo "$id"; exit 0; fi
    done < "$dir/names"
    exit 1 ;;
  "images --all") while read -r line; do echo "$line"; done < "$dir/images" ;;
  "image rm")
    while read -r id; do
      if [ "$id" = "$last" ]; then exit 1; fi
    done < "$dir/busy"
    echo "$*" >> "$dir/removed" ;;
  *) exit 99 ;;
esac
"#;

struct Fake(TempDir);

impl Fake {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let docker = dir.path().join("docker");
        fs::write(&docker, FAKE).unwrap();
        fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).unwrap();
        let fake = Self(dir);
        for file in ["names", "images", "busy", "removed"] {
            fake.set(file, &[]);
        }
        fake
    }

    fn set(&self, file: &str, lines: &[String]) {
        // The shell reads only lines that end.
        let text = [lines, &[String::new()]].concat().join("\n");
        fs::write(self.0.path().join(file), text).unwrap();
    }

    fn removed(&self) -> Vec<String> {
        let text = fs::read_to_string(self.0.path().join("removed")).unwrap();
        text.lines().map(str::to_owned).collect()
    }

    fn record(&self) -> PathBuf {
        self.0.path().join(FILE)
    }

    /// The end of a job that pulled `names`, in a process of its own.
    async fn job(&self, names: &[&str]) -> Result<Vec<String>, String> {
        let docker = self.0.path().join("docker");
        let never = pin!(std::future::pending());
        let mut engine = Engine {
            docker: docker.to_str().unwrap(),
            cwd: self.0.path(),
            env: &[],
            waits: Waits::default(),
            cancel: Cancel::new(never),
        };
        let used = names.iter().map(|name| (*name).to_owned()).collect();
        JobImages::new(self.record())
            .settle(&mut engine, &used)
            .await
    }

    /// One job with the old version of [`NAME`], then its tag moves.
    async fn moved(&self) {
        self.set("names", &[format!("{NAME} {}", id('a'))]);
        self.set("images", &[format!("{} full", id('a'))]);
        assert_eq!(self.job(&[NAME]).await, Ok(Vec::new()));
        self.set("names", &[format!("{NAME} {}", id('b'))]);
        self.set(
            "images",
            &[
                format!("{} full", id('b')),
                format!("{} <none>", id('a')),
                format!("{} <none>", id('c')),
            ],
        );
    }
}

fn id(digit: char) -> String {
    format!("sha256:{}", digit.to_string().repeat(64))
}

#[tokio::test]
async fn the_old_version_goes_and_no_other_untagged_image() {
    let fake = Fake::new();
    fake.moved().await;
    assert_eq!(fake.job(&[NAME]).await, Ok(vec![id('a')]));
    assert_eq!(fake.removed(), [format!("image rm {}", id('a'))]);
    assert_eq!(fake.job(&[NAME]).await, Ok(Vec::new()));
}

#[tokio::test]
async fn an_old_version_in_use_goes_after_a_later_job() {
    let fake = Fake::new();
    fake.moved().await;
    fake.set("busy", &[id('a')]);
    assert_eq!(fake.job(&[NAME]).await, Ok(Vec::new()));
    assert_eq!(fake.removed(), Vec::<String>::new());
    fake.set("busy", &[]);
    assert_eq!(fake.job(&[NAME]).await, Ok(vec![id('a')]));
}

#[tokio::test]
async fn an_old_version_with_another_tag_stays() {
    let fake = Fake::new();
    fake.moved().await;
    fake.set(
        "images",
        &[
            format!("{} full", id('b')),
            format!("{} <none>", id('a')),
            format!("{} mine", id('a')),
        ],
    );
    assert_eq!(fake.job(&[NAME]).await, Ok(Vec::new()));
    assert_eq!(fake.removed(), Vec::<String>::new());
}

#[tokio::test]
async fn an_old_version_that_another_job_names_by_digest_stays() {
    let fake = Fake::new();
    fake.moved().await;
    let pinned = format!("registry.example/job@{}", id('a'));
    fake.set(
        "names",
        &[
            format!("{NAME} {}", id('b')),
            format!("{pinned} {}", id('a')),
        ],
    );
    assert_eq!(fake.job(&[NAME, &pinned]).await, Ok(Vec::new()));
    assert_eq!(fake.removed(), Vec::<String>::new());
}

#[tokio::test]
async fn a_record_that_names_no_image_id_removes_nothing() {
    let fake = Fake::new();
    let hostile = ["--force x", "mine:latest", "sha256:abc", "sha256:$(id)"];
    fake.set("images", &hostile.map(|id| format!("{id} <none>")));
    let record = serde_json::json!({ "current": {}, "old": hostile });
    files::write_private(&fake.record(), record.to_string().as_bytes()).unwrap();
    assert_eq!(fake.job(&[NAME]).await, Ok(Vec::new()));
    assert_eq!(fake.removed(), Vec::<String>::new());
}

#[tokio::test]
async fn a_record_that_cannot_be_read_is_an_error_and_stays() {
    let fake = Fake::new();
    fake.moved().await;
    files::write_private(&fake.record(), b"{").unwrap();
    assert!(fake.job(&[NAME]).await.is_err());
    assert_eq!(fs::read(fake.record()).unwrap(), b"{");
    assert_eq!(fake.removed(), Vec::<String>::new());
}

#[test]
fn an_option_or_a_second_argument_is_no_image_name() {
    for name in ["-f", "--format=x", "a b", "a\"b", "a\nb", "a\\b", ""] {
        assert!(!is_name(name), "{name:?}");
    }
    assert!(is_name(NAME));
}
