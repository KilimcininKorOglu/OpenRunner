use std::fs;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::Client;
use tempfile::TempDir;
use tokio::task::LocalSet;

use super::*;

const MAIN: &str = "refs/heads/example";
const PULL: &str = "refs/pull/example/merge";
const TEST_LIMIT: Duration = Duration::from_secs(20);

/// The token of a job of `repository` with the cache permissions `scopes`.
fn token(repository: &str, scopes: &[(&str, u32)]) -> String {
    let scopes: Vec<Value> = scopes
        .iter()
        .map(|(scope, permission)| json!({ "Scope": scope, "Permission": permission }))
        .collect();
    claims(&json!({
        "repository_id": repository,
        "ac": Value::from(scopes).to_string(),
    }))
}

fn claims(claims: &Value) -> String {
    format!("e30.{}.e30", URL_SAFE_NO_PAD.encode(claims.to_string()))
}

/// The token of a job of the default branch.
pub(crate) fn of_main(repository: &str) -> String {
    token(repository, &[(MAIN, 3)])
}

/// How many jobs can use `server` now.
pub(crate) fn users(server: &CacheServer) -> usize {
    server.0.leases.borrow().len()
}

/// The limit that `server` keeps to now.
pub(crate) fn limit(server: &CacheServer) -> u64 {
    server.0.max_bytes.get()
}

/// The answer to a request.
struct Got {
    status: u16,
    range: Option<String>,
    body: Vec<u8>,
}

impl Got {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

/// A server in a directory of its own and a client.
struct Fixture {
    root: TempDir,
    server: CacheServer,
    client: Client,
}

impl Fixture {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        let server = CacheServer::new(root.path().join("caches"), 1000);
        // The end of a job closes its connections, so none is used again.
        let client = Client::builder().no_proxy().pool_max_idle_per_host(0);
        Self {
            root,
            server,
            client: client.build().unwrap(),
        }
    }

    async fn job(&self, token: &str, mode: Option<&str>) -> Lease {
        // No docker on this path, so the server listens on loopback.
        let env = [("PATH".to_owned(), self.root.path().display().to_string())];
        match self.server.open(token, mode, &env).await {
            Ok(lease) => lease,
            Err(error) => panic!("{error}"),
        }
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> Got {
        let answer = request.timeout(TEST_LIMIT).send().await.unwrap();
        let range = answer.headers().get(header::CONTENT_RANGE);
        Got {
            status: answer.status().as_u16(),
            range: range.map(|range| range.to_str().unwrap().to_owned()),
            body: answer.bytes().await.unwrap().to_vec(),
        }
    }

    async fn get(&self, url: &str) -> Got {
        self.send(self.client.get(url)).await
    }

    async fn look(&self, lease: &Lease, key: &str) -> Got {
        let query = format!("cache?keys={key}&version=v");
        self.get(&api(lease, &query)).await
    }

    async fn reserve(&self, lease: &Lease, key: &str) -> Got {
        let body = json!({ "key": key, "version": "v" }).to_string();
        self.send(self.client.post(api(lease, "caches")).body(body))
            .await
    }

    async fn part(&self, lease: &Lease, id: u64, range: &str, bytes: &'static [u8]) -> u16 {
        let request = self.client.patch(api(lease, &format!("caches/{id}")));
        let request = request.header(header::CONTENT_RANGE, range).body(bytes);
        self.send(request).await.status
    }

    async fn commit(&self, lease: &Lease, id: u64, size: u64) -> u16 {
        let request = self.client.post(api(lease, &format!("caches/{id}")));
        let request = request.body(json!({ "size": size }).to_string());
        self.send(request).await.status
    }

    async fn save(&self, lease: &Lease, key: &str, bytes: &'static [u8]) {
        let id = id_of(&self.reserve(lease, key).await);
        let range = format!("bytes 0-{}/*", bytes.len() - 1);
        assert_eq!(self.part(lease, id, &range, bytes).await, 204);
        assert_eq!(self.commit(lease, id, bytes.len() as u64).await, 204);
    }

    /// How many entries `dir` of the server has; none without the directory.
    fn count(&self, dir: &str) -> usize {
        match fs::read_dir(self.server.dir().join(dir)) {
            Ok(entries) => entries.map(Result::unwrap).count(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
            Err(error) => panic!("{error}"),
        }
    }

    /// Waits until `dir` of the server has `count` entries.
    async fn until_count(&self, dir: &str, count: usize) {
        let waiting = async {
            while self.count(dir) != count {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let waited = tokio::time::timeout(TEST_LIMIT, waiting).await;
        assert!(waited.is_ok(), "{dir}: {}", self.count(dir));
    }
}

fn api(lease: &Lease, resource: &str) -> String {
    format!("{}{API}{resource}", lease.url("127.0.0.1"))
}

fn id_of(got: &Got) -> u64 {
    assert_eq!(got.status, 201);
    got.json()["cacheId"].as_u64().unwrap()
}

/// The clients send parts in any order and at the same time, and one asks for
/// a range of the archive without its token.
#[tokio::test(flavor = "current_thread")]
async fn what_a_job_saves_in_parts_the_next_job_gets_whole_and_in_ranges() {
    let run = async {
        let test = Fixture::new();
        let first = test.job(&of_main("1"), None).await;
        assert_eq!(test.look(&first, "key").await.status, 204);
        let id = id_of(&test.reserve(&first, "key-1").await);
        let parts = tokio::join!(
            test.part(&first, id, "bytes 8-9/*", b"ij"),
            test.part(&first, id, "bytes 0-3/*", b"abcd"),
            test.part(&first, id, "bytes 4-7/*", b"efgh"),
        );
        assert_eq!(parts, (204, 204, 204));
        assert_eq!(test.look(&first, "key").await.status, 204);
        assert_eq!(test.commit(&first, id, 10).await, 204);
        drop(first);

        let next = test.job(&of_main("1"), None).await;
        let found = test.look(&next, "none,key").await;
        assert_eq!(found.status, 200);
        let found = found.json();
        assert_eq!(found["cacheKey"], "key-1");
        assert_eq!(found["scope"], MAIN);
        let archive = found["archiveLocation"].as_str().unwrap();
        assert!(archive.starts_with(&next.url("127.0.0.1")), "{archive}");
        let whole = test.get(archive).await;
        assert_eq!((whole.status, whole.body), (200, b"abcdefghij".to_vec()));
        for (asked, status, range, bytes) in [
            ("bytes=4-", 206, "bytes 4-9/10", &b"efghij"[..]),
            ("bytes=2-3", 206, "bytes 2-3/10", b"cd"),
            ("bytes=8-99", 206, "bytes 8-9/10", b"ij"),
            ("bytes=10-", 416, "bytes */10", b""),
        ] {
            let request = test.client.get(archive).header(header::RANGE, asked);
            let got = test.send(request).await;
            assert_eq!(
                (got.status, got.body.as_slice()),
                (status, bytes),
                "{asked}"
            );
            assert_eq!(got.range.as_deref(), Some(range), "{asked}");
        }
        let listed = test.get(&api(&next, "caches?key=key")).await.json();
        assert_eq!(listed["totalCount"], 1);
        assert_eq!(listed["artifactCaches"][0]["cacheKey"], "key-1");
    };
    LocalSet::new().run_until(run).await;
}

/// A client reads `AlreadyExists` in the kind of the error as saved.
#[tokio::test(flavor = "current_thread")]
async fn a_key_that_is_there_answers_that_it_exists() {
    let run = async {
        let test = Fixture::new();
        let job = test.job(&of_main("1"), None).await;
        test.save(&job, "key", b"old").await;
        let again = test.reserve(&job, "key").await;
        assert_eq!(again.status, 409);
        let kind = again.json()["typeKey"].as_str().unwrap().to_owned();
        assert!(kind.contains("AlreadyExists"), "{kind}");
        assert_eq!((test.count("1"), test.count("uploads")), (1, 0));
    };
    LocalSet::new().run_until(run).await;
}

/// Each process of the machine reaches the port.
#[tokio::test(flavor = "current_thread")]
async fn without_the_secret_of_a_running_job_nothing_answers() {
    let run = async {
        let test = Fixture::new();
        let job = test.job(&of_main("1"), None).await;
        test.save(&job, "key", b"old").await;
        let other = test.job(&of_main("1"), None).await;
        assert_ne!(job.secret(), other.secret());
        let ended = job.url("127.0.0.1");
        drop(job);
        let live = other.url("127.0.0.1");
        let root = live.strip_suffix(&format!("{}/", other.secret())).unwrap();
        let cut = &live[..live.len() - 2];
        for base in [
            ended.clone(),
            root.to_owned(),
            format!("{root}x/"),
            format!("{cut}/"),
        ] {
            let look = format!("{base}{API}cache?keys=key&version=v");
            assert_eq!(test.get(&look).await.status, 404, "{base}");
            let body = json!({ "key": "new", "version": "v" }).to_string();
            let save = test.client.post(format!("{base}{API}caches")).body(body);
            assert_eq!(test.send(save).await.status, 404, "{base}");
        }
        assert_eq!(test.look(&other, "key").await.status, 200);
        assert_eq!((test.count("1"), test.count("uploads")), (1, 0));
    };
    LocalSet::new().run_until(run).await;
}

/// A pull request reads the caches of the default branch and writes only its
/// own. The token that comes with a request is one the job can make up.
#[tokio::test(flavor = "current_thread")]
async fn a_pull_request_with_a_forged_token_does_not_write_for_the_default_branch() {
    let run = async {
        let test = Fixture::new();
        let main = test.job(&of_main("1"), None).await;
        test.save(&main, "shared", b"good").await;
        let pull = test.job(&token("1", &[(PULL, 3), (MAIN, 1)]), None).await;
        assert_eq!(test.look(&pull, "shared").await.status, 200);
        let body = json!({ "key": "evil", "version": "v", "scope": MAIN }).to_string();
        let forged = test
            .client
            .post(api(&pull, "caches"))
            .bearer_auth(token("2", &[(MAIN, 3)]))
            .body(body);
        let id = id_of(&test.send(forged).await);
        assert_eq!(test.part(&pull, id, "bytes 0-3/*", b"evil").await, 204);
        assert_eq!(test.commit(&pull, id, 4).await, 204);
        assert_eq!(test.look(&pull, "evil").await.json()["scope"], PULL);
        assert_eq!(test.look(&main, "evil").await.status, 204);
        assert_eq!(test.count("2"), 0);

        let reader = test.job(&token("1", &[(MAIN, 1)]), None).await;
        assert_eq!(test.reserve(&reader, "new").await.status, 403);
        assert_eq!(test.count("uploads"), 0);
    };
    LocalSet::new().run_until(run).await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_reaches_nothing_of_another_repository_or_job() {
    let run = async {
        let test = Fixture::new();
        let owner = test.job(&of_main("1"), None).await;
        test.save(&owner, "key", b"private").await;
        let found = test.look(&owner, "key").await.json();
        let archive = found["archiveLocation"].as_str().unwrap();
        let archive = archive.rsplit('/').next().unwrap();
        let open = id_of(&test.reserve(&owner, "open").await);

        let other = test.job(&of_main("2"), None).await;
        assert_eq!(test.look(&other, "key").await.status, 204);
        let listed = test.get(&api(&other, "caches?key=")).await.json();
        assert_eq!(listed["totalCount"], 0);
        let direct = api(&other, &format!("artifacts/{archive}"));
        assert_eq!(test.get(&direct).await.status, 404);
        assert_eq!(test.part(&other, open, "bytes 0-3/*", b"evil").await, 404);
        assert_eq!(test.commit(&other, open, 0).await, 404);

        assert_eq!(test.part(&owner, open, "bytes 0-3/*", b"good").await, 204);
        assert_eq!(test.commit(&owner, open, 4).await, 204);
        assert_eq!((test.count("1"), test.count("2")), (2, 0));
    };
    LocalSet::new().run_until(run).await;
}

/// The clients know the modes none, read, write and write-only.
#[tokio::test(flavor = "current_thread")]
async fn the_cache_mode_of_the_job_holds_on_the_server_too() {
    let run = async {
        let test = Fixture::new();
        let writer = test.job(&of_main("1"), None).await;
        test.save(&writer, "key", b"old").await;
        for (mode, look, save) in [
            ("none", 403, 403),
            ("read", 200, 403),
            ("write-only", 403, 201),
            ("write", 200, 201),
        ] {
            let job = test.job(&of_main("1"), Some(mode)).await;
            assert_eq!(test.look(&job, "key").await.status, look, "{mode}");
            assert_eq!(test.reserve(&job, mode).await.status, save, "{mode}");
        }
        assert_eq!(test.count("1"), 1);
    };
    LocalSet::new().run_until(run).await;
}

#[tokio::test(flavor = "current_thread")]
async fn an_upload_with_wrong_sizes_never_becomes_an_entry() {
    let run = async {
        let test = Fixture::new();
        let job = test.job(&of_main("1"), None).await;
        let id = id_of(&test.reserve(&job, "key").await);
        for range in [
            "",
            "bytes",
            "bytes 3-0/*",
            "bytes 0-4/*",
            "bytes 0-2/*",
            "bytes -1-2/*",
            "bytes 0-18446744073709551615/*",
            "bytes 0-1000/*",
        ] {
            assert_eq!(test.part(&job, id, range, b"abcd").await, 400, "{range}");
        }
        assert_eq!(test.commit(&job, id, 4).await, 400);
        for body in ["{".to_owned(), " ".repeat(MAX_JSON + 1)] {
            let request = test.client.post(api(&job, "caches")).body(body);
            assert_eq!(test.send(request).await.status, 400);
        }
        for resource in ["", "caches/x", "artifacts/1/2", "other"] {
            let got = test.get(&api(&job, resource)).await;
            assert_eq!(got.status, 404, "{resource}");
        }
        assert_eq!(test.look(&job, "key").await.status, 204);
        assert_eq!(test.count("1"), 0);
    };
    LocalSet::new().run_until(run).await;
}

#[tokio::test(flavor = "current_thread")]
async fn the_end_of_a_job_removes_what_it_did_not_complete() {
    let run = async {
        let test = Fixture::new();
        let job = test.job(&of_main("1"), None).await;
        test.save(&job, "whole", b"good").await;
        let id = id_of(&test.reserve(&job, "half").await);
        assert_eq!(test.part(&job, id, "bytes 0-3/*", b"half").await, 204);
        assert_eq!(test.count("uploads"), 1);
        drop(job);
        test.until_count("uploads", 0).await;
        let next = test.job(&of_main("1"), None).await;
        assert_eq!(test.look(&next, "half").await.status, 204);
        assert_eq!(test.look(&next, "whole").await.status, 200);
        // The key is free again.
        id_of(&test.reserve(&next, "half").await);
    };
    LocalSet::new().run_until(run).await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_smaller_limit_holds_for_a_running_server() {
    let run = async {
        let test = Fixture::new();
        let job = test.job(&of_main("1"), None).await;
        test.save(&job, "old", b"aaaa").await;
        test.save(&job, "new", b"bbbb").await;
        test.server.set_max_bytes(4);
        test.until_count("1", 1).await;
        assert_eq!(test.look(&job, "old").await.status, 204);
        assert_eq!(test.look(&job, "new").await.status, 200);
    };
    LocalSet::new().run_until(run).await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_token_without_a_usable_permission_opens_nothing() {
    let run = async {
        let test = Fixture::new();
        let scopes = json!([{ "Scope": MAIN, "Permission": 3 }]).to_string();
        for bad in [
            String::new(),
            "not-a-token".to_owned(),
            claims(&json!({ "repository_id": "1" })),
            claims(&json!({ "ac": scopes })),
            claims(&json!({ "repository_id": "1", "ac": "{" })),
            claims(&json!({ "repository_id": "../1", "ac": scopes })),
            claims(&json!({ "repository_id": "", "ac": scopes })),
            claims(&json!({ "repository_id": "uploads", "ac": scopes })),
        ] {
            assert!(test.server.open(&bad, None, &[]).await.is_err(), "{bad}");
        }
        assert_eq!(users(&test.server), 0);
        assert!(!test.server.dir().exists());
    };
    LocalSet::new().run_until(run).await;
}

/// The answer has the gateway, or only the subnet, or both of two networks.
#[test]
fn the_bridge_address_is_the_gateway_or_the_first_address_of_the_subnet() {
    let ip = |lines: &[&str]| {
        let lines: Vec<String> = lines.iter().map(|&line| line.to_owned()).collect();
        bridge_ip(&lines).map(|ip| ip.to_string())
    };
    let gateway = ip(&["192.0.2.1 192.0.2.0/24"]);
    assert_eq!(gateway.as_deref(), Some("192.0.2.1"));
    assert_eq!(ip(&[" 192.0.2.0/24"]).as_deref(), Some("192.0.2.1"));
    let both = ["2001:db8::1 2001:db8::/64", "192.0.2.9 192.0.2.0/24"];
    assert_eq!(ip(&both).as_deref(), Some("192.0.2.9"));
    assert_eq!(ip(&["2001:db8::1 2001:db8::/64", ""]), None);
}

#[test]
fn the_value_of_a_registration_wins_over_the_one_of_the_server() {
    for is_on in [true, false] {
        let serving = CacheServing {
            server: Some(CacheServer::new(PathBuf::from("/none"), 1)),
            is_on,
            registrations: BTreeMap::from([("on".to_owned(), true), ("off".to_owned(), false)]),
            lease: None,
        };
        assert!(serving.server_for("on").is_some());
        assert!(serving.server_for("off").is_none());
        assert_eq!(serving.server_for("other").is_some(), is_on);
    }
}
