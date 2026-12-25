use std::fs::{self, File};
use std::path::Path;

use flate2::Compression;
use flate2::write::GzEncoder;
use openrunner_protocol::github::Secret;
use openrunner_protocol::http;
use openrunner_protocol::job_message::{self, JobBody, StepReference};
use openrunner_protocol::results::Step as ResultsStep;
use openrunner_protocol::run_service::{AcquiredJob, JobConnection, RunService};
use openrunner_protocol::vss;
use openrunner_testkit::TlsMock;
use openrunner_worker::container::Directories;
use openrunner_worker::mask::SecretMasker;
use openrunner_worker::queue::{QueueError, Queues, Sender, TaskResult, Upload};
use openrunner_worker::timeline::{SET_UP_JOB, Timeline};
use openrunner_worker::zip::{ZipEntry, build_stored_zip};
use serde_json::json;
use tar::{Builder, Header};
use tempfile::TempDir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

use super::*;
use crate::setup::tests::with_docker;

/// A `.zip` file with `files` in one directory at its top.
pub(crate) fn zip_of_action(files: &[(&str, &str)]) -> Vec<u8> {
    let names: Vec<String> = files
        .iter()
        .map(|(rel, _)| format!("repo-top/{rel}"))
        .collect();
    let entries: Vec<ZipEntry<'_>> = names
        .iter()
        .zip(files)
        .map(|(name, (_, body))| ZipEntry {
            name,
            data: body.as_bytes(),
            modified: std::time::UNIX_EPOCH,
        })
        .collect();
    build_stored_zip(&entries).unwrap()
}

/// The archive that this system downloads for an action with `files`.
pub(crate) fn build_action_archive(dir: &Path, files: &[(&str, &str)]) -> Vec<u8> {
    if cfg!(windows) {
        return zip_of_action(files);
    }
    let tar_path = dir.join("action.tar.gz");
    let Ok(file) = File::create(&tar_path) else {
        panic!("create action tar.gz");
    };
    let encoder = GzEncoder::new(file, Compression::default());
    let mut builder = Builder::new(encoder);
    for (rel, body) in files {
        let mut header = Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        if let Err(err) =
            builder.append_data(&mut header, format!("repo-top/{rel}"), body.as_bytes())
        {
            panic!("append tar entry {rel}: {err}");
        }
    }
    let Ok(encoder) = builder.into_inner() else {
        panic!("finish tar");
    };
    if let Err(err) = encoder.finish() {
        panic!("finish gz: {err}");
    }
    let Ok(bytes) = fs::read(&tar_path) else {
        panic!("read tar.gz");
    };
    bytes
}

struct NoopSender;

impl Sender for NoopSender {
    fn upload(
        &self,
        _upload: &Upload,
    ) -> impl std::future::Future<Output = Result<(), QueueError>> {
        std::future::ready(Ok(()))
    }

    fn update(
        &self,
        _change_id: &str,
        _steps: &[ResultsStep<'_>],
    ) -> impl std::future::Future<Output = Result<(), QueueError>> {
        std::future::ready(Ok(()))
    }

    fn start_feed(&self) -> impl std::future::Future<Output = Vec<QueueError>> {
        std::future::ready(Vec::new())
    }

    fn feed(
        &self,
        _step_id: &str,
        _lines: &[&str],
        _start_line: i64,
    ) -> impl std::future::Future<Output = Vec<QueueError>> {
        std::future::ready(Vec::new())
    }

    fn close_feed(&self) -> Option<QueueError> {
        None
    }

    fn failed(&self, _error: &QueueError) {}
}

fn sample_job(tls: &TlsMock, ref_name: &str, ref_ver: &str) -> (AcquiredJob, JobBody) {
    let raw = json!({
        "plan": {
            "scopeIdentifier": "11111111-1111-1111-1111-111111111111",
            "planType": "Build",
            "planId": "22222222-2222-2222-2222-222222222222"
        },
        "jobId": "33333333-3333-3333-3333-333333333333",
        "jobDisplayName": "basic",
        "jobName": "basic",
        "variables": {
            "system.github.launch_endpoint": { "value": tls.url("/launch/") }
        },
        "resources": {
            "endpoints": [{
                "name": "SystemVssConnection",
                "url": tls.url("/results"),
                "authorization": { "parameters": { "AccessToken": "tok-1" } },
                "data": {}
            }]
        },
        "mask": [],
        "environmentVariables": [],
        "defaults": [],
        "steps": [{
            "id": "44444444-4444-4444-4444-444444444444",
            "type": "action",
            "name": "step1",
            "contextName": "step1",
            "condition": "success()",
            "reference": {
                "type": "repository",
                "name": ref_name,
                "ref": ref_ver,
                "repositoryType": "GitHub"
            }
        }],
        "actionsDependencies": ["org/hello@v1"]
    });
    let Ok(body) = job_message::parse(&raw.to_string()) else {
        panic!("parse job body");
    };
    let Ok(service) = RunService::new(&tls.url("/results"), vss::CONNECTION) else {
        panic!("run service");
    };
    let job = AcquiredJob {
        plan_id: "22222222-2222-2222-2222-222222222222".to_owned(),
        job_id: "33333333-3333-3333-3333-333333333333".to_owned(),
        display_name: "basic".to_owned(),
        billing_owner_id: None,
        connection: JobConnection {
            service,
            token: Secret::new("tok-1".to_owned()),
        },
        body: Ok(body.clone()),
    };
    (job, body)
}

struct TestHarness {
    client: reqwest::Client,
    settings: JobSettings,
    job: AcquiredJob,
    body: JobBody,
    queues: Queues<NoopSender>,
    pages: std::path::PathBuf,
}

fn new_harness(root: &Path, tls: &TlsMock, ref_name: &str, ref_ver: &str) -> TestHarness {
    let Ok(client) = tls.trusting(http::client_builder()).build() else {
        panic!("client");
    };
    let settings = with_docker(root);
    let (job, body) = sample_job(tls, ref_name, ref_ver);
    let pages = root.join("pages");
    assert!(fs::create_dir_all(&pages).is_ok());
    let queues = Queues::new(NoopSender);
    TestHarness {
        client,
        settings,
        job,
        body,
        queues,
        pages,
    }
}

fn new_timeline(h: &TestHarness) -> Timeline<'_, NoopSender> {
    let Ok(masker) = SecretMasker::for_job(&h.body, &[]) else {
        panic!("masker");
    };
    let Ok(tl) = Timeline::new(&h.queues, masker, &h.pages, &h.job.job_id, h.settings.clock) else {
        panic!("timeline");
    };
    tl
}

fn work_dirs(h: &TestHarness, root: &Path, name: &str) -> Directories {
    Directories::with_tools(
        root.join("work").join(name),
        root.join("externals"),
        h.settings.cache.tools_dir(),
        &|_| None,
    )
}

async fn mount_hello_mocks(tls: &TlsMock, root: &Path) {
    let tarball = build_action_archive(
        root,
        &[
            (
                "action.yml",
                "name: Hello\nruns:\n  using: node20\n  pre: pre.js\n  main: main.js\n  post: post.js\n",
            ),
            ("pre.js", "console.log('pre');\n"),
            ("main.js", "console.log('main');\n"),
            ("post.js", "console.log('post');\n"),
        ],
    );
    Mock::given(method("POST"))
        .and(path(
            "/launch/actions/build/22222222-2222-2222-2222-222222222222/jobs/33333333-3333-3333-3333-333333333333/runnerresolve/actions",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "actions": {
                "org/hello@v1": {
                    "name": "org/hello",
                    "resolved_name": "org/hello",
                    "resolved_sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "version": "v1",
                    "tar_url": tls.url("/tar/hello.tgz"),
                    "zip_url": tls.url("/tar/hello.tgz")
                }
            }
        })))
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/tar/hello.tgz"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(tarball))
        .mount(tls.server())
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn prepare_actions_downloads_caches_and_extracts_pre_steps() {
    let Ok(root) = TempDir::new() else {
        panic!("tempdir");
    };
    let tls = TlsMock::start().await;
    mount_hello_mocks(&tls, root.path()).await;
    let h = new_harness(root.path(), &tls, "org/hello", "v1");
    let dirs1 = work_dirs(&h, root.path(), "runner1");
    let mut timeline = new_timeline(&h);
    let Ok(mut step_run) = timeline.step("55555555-5555-5555-5555-555555555555", SET_UP_JOB) else {
        panic!("step run");
    };
    let display_names = vec![crate::display_name::StepDisplayName::new(&h.body.steps[0])];
    let prepared = prepare_actions(
        &mut timeline,
        &mut step_run,
        &h.client,
        &h.settings,
        &h.job,
        &h.body,
        &dirs1,
        &h.body.steps,
        &display_names,
    )
    .await;
    let Ok(mut prepared) = prepared else {
        panic!("expected prepare_actions to succeed");
    };
    assert_eq!(prepared.pre_steps.len(), 1);
    assert!(prepared.pre_steps[0].display_name.starts_with("Pre "));
    let loaded = load_action(
        &mut prepared.store,
        &h.body.steps[0].reference,
        &root.path().join("work/runner1/ws/ws"),
    );
    assert!(loaded.is_ok(), "{loaded:?}");

    drop(prepared);
    let dirs2 = work_dirs(&h, root.path(), "runner2");
    let Ok(mut step_run2) = timeline.step("66666666-6666-6666-6666-666666666666", SET_UP_JOB)
    else {
        panic!("step run 2");
    };
    assert!(
        prepare_actions(
            &mut timeline,
            &mut step_run2,
            &h.client,
            &h.settings,
            &h.job,
            &h.body,
            &dirs2,
            &h.body.steps,
            &display_names,
        )
        .await
        .is_ok()
    );
    let Some(reqs) = tls.server().received_requests().await else {
        panic!("requests");
    };
    assert_eq!(
        reqs.iter()
            .filter(|r| r.url.path() == "/tar/hello.tgz")
            .count(),
        1
    );
    let _ = timeline.complete(step_run, TaskResult::Succeeded);
    let _ = StepReference::Script;
}

const HELLO: &str =
    "name: Hello\nruns:\n  using: node24\n  pre: pre.js\n  pre-if: success()\n  main: main.js\n";

/// Serves `org/comp@v1`, a composite action that uses `org/hello@v1`, whose
/// manifest is `hello`.
async fn mount_composite_mocks(tls: &TlsMock, root: &Path, hello: &str) {
    let composite = "name: Comp\nruns:\n  using: composite\n  steps:\n    - uses: org/hello@v1\n";
    let mut actions = serde_json::Map::new();
    for (name, manifest, sha) in [
        ("comp", composite, "c".repeat(40)),
        ("hello", hello, "d".repeat(40)),
    ] {
        let tarball = build_action_archive(root, &[("action.yml", manifest)]);
        let tar_path = format!("/tar/{name}.tgz");
        let info = json!({
            "name": format!("org/{name}"),
            "resolved_name": format!("org/{name}"),
            "resolved_sha": sha,
            "version": "v1",
            "tar_url": tls.url(&tar_path),
            "zip_url": tls.url(&tar_path)
        });
        actions.insert(format!("org/{name}@v1"), info);
        Mock::given(method("GET"))
            .and(path(tar_path))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(tarball))
            .mount(tls.server())
            .await;
    }
    Mock::given(method("POST"))
        .and(path(
            "/launch/actions/build/22222222-2222-2222-2222-222222222222/jobs/33333333-3333-3333-3333-333333333333/runnerresolve/actions",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "actions": actions })))
        .mount(tls.server())
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn an_image_of_an_action_inside_a_composite_is_noted_once() {
    let docker = "name: Hello\nruns:\n  using: docker\n  image: Dockerfile\n";
    for (hello, expected) in [(docker, true), (HELLO, false)] {
        let root = TempDir::new().unwrap();
        let tls = TlsMock::start().await;
        mount_composite_mocks(&tls, root.path(), hello).await;
        let h = new_harness(root.path(), &tls, "org/comp", "v1");
        let dirs = work_dirs(&h, root.path(), "work1");
        let mut timeline = new_timeline(&h);
        let mut step = timeline
            .step("55555555-5555-5555-5555-555555555555", SET_UP_JOB)
            .unwrap();
        let display_names = [crate::display_name::StepDisplayName::new(&h.body.steps[0])];
        let mut prepared = prepare_actions(
            &mut timeline,
            &mut step,
            &h.client,
            &h.settings,
            &h.job,
            &h.body,
            &dirs,
            &h.body.steps,
            &display_names,
        )
        .await
        .unwrap();
        assert_eq!(prepared.store.take_needs_image(), expected, "{hello}");
        assert!(!prepared.store.take_needs_image());
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_composite_has_a_pre_step_when_a_child_has_a_pre_stage() {
    let root = TempDir::new().unwrap();
    let tls = TlsMock::start().await;
    mount_composite_mocks(&tls, root.path(), HELLO).await;
    let h = new_harness(root.path(), &tls, "org/comp", "v1");
    let dirs = work_dirs(&h, root.path(), "work1");
    let mut timeline = new_timeline(&h);
    let mut step = timeline
        .step("55555555-5555-5555-5555-555555555555", SET_UP_JOB)
        .unwrap();
    let display_names = [crate::display_name::StepDisplayName::new(&h.body.steps[0])];
    let prepared = prepare_actions(
        &mut timeline,
        &mut step,
        &h.client,
        &h.settings,
        &h.job,
        &h.body,
        &dirs,
        &h.body.steps,
        &display_names,
    )
    .await
    .unwrap();
    // The child keeps its own condition; the composite action always runs.
    let found: Vec<_> = prepared
        .pre_steps
        .iter()
        .map(|pre| (pre.step.id.as_str(), pre.condition.as_str()))
        .collect();
    assert_eq!(
        found,
        [("44444444-4444-4444-4444-444444444444", "always()")]
    );
}

async fn mount_moving_tarballs(tls: &TlsMock, root: &Path) {
    let tar_v1 = build_action_archive(
        root,
        &[
            (
                "action.yml",
                "name: Moving\nruns:\n  using: node20\n  main: v1.js\n",
            ),
            ("v1.js", "// v1\n"),
        ],
    );
    let tar_v2 = build_action_archive(
        root,
        &[
            (
                "action.yml",
                "name: Moving\nruns:\n  using: node20\n  main: v2.js\n",
            ),
            ("v2.js", "// v2\n"),
        ],
    );
    Mock::given(method("GET"))
        .and(path("/tar/v1.tgz"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(tar_v1))
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/tar/v2.tgz"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(tar_v2))
        .mount(tls.server())
        .await;
}

async fn mount_moving_launch_response(
    tls: &TlsMock,
    sha: &str,
    tar_path: &str,
) -> wiremock::MockGuard {
    Mock::given(method("POST"))
        .and(path(
            "/launch/actions/build/22222222-2222-2222-2222-222222222222/jobs/33333333-3333-3333-3333-333333333333/runnerresolve/actions",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "actions": {
                "org/moving@v1": {
                    "name": "org/moving",
                    "resolved_name": "org/moving",
                    "resolved_sha": sha,
                    "version": "v1",
                    "tar_url": tls.url(tar_path),
                    "zip_url": tls.url(tar_path)
                }
            }
        })))
        .mount_as_scoped(tls.server())
        .await
}

#[tokio::test(flavor = "current_thread")]
async fn prepare_actions_reuses_same_sha_marker_and_refreshes_on_new_sha() {
    let Ok(root) = TempDir::new() else {
        panic!("tempdir");
    };
    let tls = TlsMock::start().await;
    mount_moving_tarballs(&tls, root.path()).await;
    let sha1 = "1111111111111111111111111111111111111111";
    let sha2 = "2222222222222222222222222222222222222222";
    let guard = mount_moving_launch_response(&tls, sha1, "/tar/v1.tgz").await;

    let h = new_harness(root.path(), &tls, "org/moving", "v1");
    let dirs = work_dirs(&h, root.path(), "runner1");
    let mut timeline = new_timeline(&h);
    let display_names = vec![crate::display_name::StepDisplayName::new(&h.body.steps[0])];

    for step_id in [
        "55555555-5555-5555-5555-555555555551",
        "55555555-5555-5555-5555-555555555552",
    ] {
        let Ok(mut step) = timeline.step(step_id, SET_UP_JOB) else {
            panic!("step");
        };
        assert!(
            prepare_actions(
                &mut timeline,
                &mut step,
                &h.client,
                &h.settings,
                &h.job,
                &h.body,
                &dirs,
                &h.body.steps,
                &display_names,
            )
            .await
            .is_ok()
        );
    }
    let dest = dirs.work.join(ACTIONS_DIR).join("org/moving/v1");
    assert!(!dest.join(".completed").exists());
    assert!(dest.join("v1.js").is_file());

    drop(guard);
    let _guard2 = mount_moving_launch_response(&tls, sha2, "/tar/v2.tgz").await;
    let Ok(mut step3) = timeline.step("55555555-5555-5555-5555-555555555553", SET_UP_JOB) else {
        panic!("step3");
    };
    let Ok(mut res3) = prepare_actions(
        &mut timeline,
        &mut step3,
        &h.client,
        &h.settings,
        &h.job,
        &h.body,
        &dirs,
        &h.body.steps,
        &display_names,
    )
    .await
    else {
        panic!("prepare_actions on updated sha");
    };
    let Ok(loaded) = load_action(
        &mut res3.store,
        &h.body.steps[0].reference,
        &root.path().join("work/runner1/ws/ws"),
    ) else {
        panic!("load updated action");
    };
    assert!(loaded.action_dir.join("v2.js").is_file());
    assert!(!loaded.action_dir.join("v1.js").exists());
    let Some(reqs) = tls.server().received_requests().await else {
        panic!("requests");
    };
    assert_eq!(
        reqs.iter()
            .filter(|r| r.url.path() == "/tar/v1.tgz")
            .count(),
        1
    );
    assert_eq!(
        reqs.iter()
            .filter(|r| r.url.path() == "/tar/v2.tgz")
            .count(),
        1
    );
}

#[test]
fn an_action_in_a_subdirectory_uses_the_files_of_its_repository() {
    use crate::action_exec::{resolve_action_file_path, resolve_node_script_path};

    let root = TempDir::new().unwrap();
    let action_dir = root.path().join("save");
    fs::create_dir_all(action_dir.join("dist")).unwrap();
    fs::create_dir_all(root.path().join("dist")).unwrap();
    for file in ["dist/shared.js", "save/dist/own.js", "Dockerfile"] {
        fs::write(root.path().join(file), file).unwrap();
    }
    let text = |path: Result<PathBuf, String>| fs::read_to_string(path.unwrap()).unwrap();
    let script = |path: &str| resolve_node_script_path(&action_dir, path);
    assert_eq!(text(script("../dist/shared.js")), "dist/shared.js");
    assert_eq!(text(script("dist/own.js")), "save/dist/own.js");
    let dockerfile = resolve_action_file_path(&action_dir, "../Dockerfile", "Dockerfile");
    assert_eq!(text(dockerfile), "Dockerfile");
    for bad in ["", "../dist/none.js", "../dist"] {
        assert!(script(bad).is_err(), "{bad}");
    }
}

#[test]
fn an_unexpected_input_is_named_beside_the_valid_ones() {
    assert_eq!(
        crate::action_exec::format_unexpected_inputs(&["foo".to_owned()], &[]),
        "Unexpected input(s) 'foo', valid inputs are []"
    );
    assert_eq!(
        crate::action_exec::format_unexpected_inputs(
            &["foo".to_owned()],
            &["bar".to_owned(), "baz".to_owned()],
        ),
        "Unexpected input(s) 'foo', valid inputs are ['bar', 'baz']"
    );
}

type Arrivals = std::sync::Arc<std::sync::Mutex<Vec<std::time::Instant>>>;

/// Serves the actions `org/{name}@v1`, each archive after `delay`; an archive
/// of `missing` is not there. Returns when each archive was asked for.
async fn mount_slow_mocks(
    tls: &TlsMock,
    root: &Path,
    names: &[&str],
    missing: &str,
    delay: std::time::Duration,
) -> Arrivals {
    let arrivals = Arrivals::default();
    let manifest = "name: Slow\nruns:\n  using: node24\n  main: main.js\n";
    let tarball = build_action_archive(root, &[("action.yml", manifest)]);
    let mut actions = serde_json::Map::new();
    for (index, name) in names.iter().enumerate() {
        let tar_path = format!("/tar/{name}.tgz");
        let info = json!({
            "name": format!("org/{name}"),
            "resolved_name": format!("org/{name}"),
            "resolved_sha": format!("{index:040}"),
            "version": "v1",
            "tar_url": tls.url(&tar_path),
            "zip_url": tls.url(&tar_path)
        });
        actions.insert(format!("org/{name}@v1"), info);
        let answer = if *name == missing {
            ResponseTemplate::new(404)
        } else {
            ResponseTemplate::new(200).set_body_bytes(tarball.clone())
        };
        Mock::given(method("GET"))
            .and(path(tar_path))
            .respond_with({
                let (answer, arrivals) = (answer.set_delay(delay), Arrivals::clone(&arrivals));
                move |_: &wiremock::Request| {
                    arrivals.lock().unwrap().push(std::time::Instant::now());
                    answer.clone()
                }
            })
            .mount(tls.server())
            .await;
    }
    Mock::given(method("POST"))
        .and(path(
            "/launch/actions/build/22222222-2222-2222-2222-222222222222/jobs/33333333-3333-3333-3333-333333333333/runnerresolve/actions",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "actions": actions })))
        .mount(tls.server())
        .await;
    arrivals
}

/// Prepares one step for each of `names`; returns the result and the names in
/// the download lines of the log.
async fn prepare_named(h: &mut TestHarness, root: &Path, names: &[&str]) -> (bool, Vec<String>) {
    let template = h.body.steps[0].clone();
    h.body.steps = names
        .iter()
        .map(|name| Step {
            reference: StepReference::Repository {
                name: Some(format!("org/{name}")),
                git_ref: Some("v1".to_owned()),
                repository_type: Some("GitHub".to_owned()),
                path: None,
            },
            ..template.clone()
        })
        .collect();
    let dirs = work_dirs(h, root, "runner1");
    let mut timeline = new_timeline(h);
    let mut step = timeline
        .step("55555555-5555-5555-5555-555555555555", SET_UP_JOB)
        .unwrap();
    let steps = h.body.steps.iter();
    let display_names: Vec<_> = steps.map(StepDisplayName::new).collect();
    let prepared = prepare_actions(
        &mut timeline,
        &mut step,
        &h.client,
        &h.settings,
        &h.job,
        &h.body,
        &dirs,
        &h.body.steps,
        &display_names,
    )
    .await;
    assert!(timeline.complete(step, TaskResult::Succeeded).is_ok());
    // After a failure, an archive that is being unpacked goes a little later.
    let tmp = dirs.work.join(ACTIONS_DIR).join(".tmp");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while fs::read_dir(&tmp).unwrap().count() > 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "a download left files"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let log: String = fs::read_dir(&h.pages)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|file| file.to_string_lossy().contains("55555555"))
        .map(|file| fs::read_to_string(file).unwrap())
        .collect();
    let logged = log.lines().filter_map(|line| {
        let (_, rest) = line.split_once("Download action repository 'org/")?;
        rest.split_once('@').map(|(name, _)| name.to_owned())
    });
    (prepared.is_ok(), logged.collect())
}

#[tokio::test(flavor = "current_thread")]
async fn actions_are_downloaded_at_the_same_time_and_logged_in_their_order() {
    let root = TempDir::new().unwrap();
    let tls = TlsMock::start().await;
    let names = ["one", "two", "three", "four"];
    let delay = std::time::Duration::from_secs(2);
    let arrivals = mount_slow_mocks(&tls, root.path(), &names, "", delay).await;
    let mut h = new_harness(root.path(), &tls, "org/one", "v1");

    let (is_ok, logged) = prepare_named(&mut h, root.path(), &names).await;

    assert!(is_ok);
    assert_eq!(logged, names);
    // The last one is asked for before the first one is answered.
    let arrivals = arrivals.lock().unwrap();
    assert_eq!(arrivals.len(), names.len());
    assert!(arrivals[names.len() - 1] - arrivals[0] < delay);
}

#[test]
fn the_file_of_an_action_is_read_in_the_encoding_of_its_byte_order_mark() {
    let text = "name: a\u{e7}\nruns:\n  using: node24\n  main: main.js\n";
    let mut utf16 = vec![0xFF, 0xFE];
    utf16.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
    let files = [
        (format!("\u{feff}{text}").into_bytes(), "a\u{e7}"),
        (utf16, "a\u{e7}"),
        (
            b"name: a\xE7\nruns:\n  using: node24\n  main: main.js\n".to_vec(),
            "a\u{FFFD}",
        ),
    ];
    for (contents, name) in files {
        let root = TempDir::new().unwrap();
        fs::write(root.path().join("action.yml"), contents).unwrap();
        let manifest = parse_manifest_from_dir(root.path());
        assert_eq!(manifest.map(|manifest| manifest.name).as_deref(), Ok(name));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_download_ends_the_log_at_its_action() {
    let root = TempDir::new().unwrap();
    let tls = TlsMock::start().await;
    let names = ["one", "two", "three"];
    mount_slow_mocks(&tls, root.path(), &names, "two", std::time::Duration::ZERO).await;
    let mut h = new_harness(root.path(), &tls, "org/one", "v1");

    let (is_ok, logged) = prepare_named(&mut h, root.path(), &names).await;

    assert!(!is_ok);
    assert_eq!(logged, ["one", "two"]);
}
