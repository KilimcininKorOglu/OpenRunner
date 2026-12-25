//! Jobs whose steps and composite actions name an action with `$/`: the one
//! at that path of the repository that holds the file with the reference.

use std::fs;
use std::path::Path;

use openrunner_testkit::TlsMock;
use serde_json::{Value, json};
use tempfile::TempDir;
use wiremock::ResponseTemplate;

use super::{SUCCESS, job_log};
use crate::actions::tests::build_action_archive;
use crate::config::ExecutionPolicy;
use crate::listener::tests::{hosting, json_answer, mount, requests};
use crate::setup::tests::{blobs, job_body, records, run_job, serving, settings};

const FLOW_SHA: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
pub(super) const WORKSPACE: &str = "work/runner/example-4de3a61bce0b/example-4de3a61bce0b";
const UNRESOLVED: &str = "Unable to resolve self-reference '$/'. This can occur when the server does not support this syntax, the feature flag is disabled, or the workflow context (repository/SHA) is unavailable.";

/// A composite action with `children` as its steps.
fn composite(children: &[String]) -> String {
    let children = children.concat();
    format!("name: Probe\nruns:\n  using: composite\n  steps:\n{children}")
}

fn uses(reference: &str) -> String {
    format!("    - uses: {reference}\n")
}

/// A child that writes the line `ran <name>` to the log.
fn writes(name: &str) -> String {
    format!("    - shell: sh\n      run: echo ran {name}\n")
}

/// The names that the children of [`writes`] wrote, in their order.
fn ran(log: &[String]) -> Vec<&str> {
    log.iter()
        .filter_map(|line| line.strip_prefix("ran "))
        .collect()
}

pub(super) fn step(id: u8, repository_type: &str, path: &str) -> Value {
    json!({
        "id": format!("00000000-0000-0000-0000-0000000000{id:02}"),
        "type": "action",
        "contextName": format!("__step_{id}"),
        "condition": "success()",
        "reference": {
            "type": "repository",
            "repositoryType": repository_type,
            "path": path,
        },
    })
}

/// A job with `steps` of the workflow file in `octo/flow`.
fn body(tls: &TlsMock, steps: &[Value]) -> Value {
    let mut body = job_body(tls);
    let variables = &mut body["variables"];
    variables["system.github.launch_endpoint"] = json!({ "value": tls.url("/launch/") });
    variables["actions_self_repository"] = json!({ "value": "true" });
    variables["ACTIONS_STEP_DEBUG"] = json!({ "value": "true" });
    body["contextData"]["job"] = json!({ "t": 2, "d": [
        { "k": "workflow_repository", "v": "octo/flow" },
        { "k": "workflow_sha", "v": FLOW_SHA },
    ]});
    body["steps"] = json!(steps);
    body
}

/// Serves `body`, `octo/flow` at the commit of the workflow and
/// `other/pack@v1`, each with its files; only the second has a token.
async fn serve(tls: &TlsMock, root: &Path, body: &Value, flow: &[(&str, &str)]) {
    serving(tls, body).await;
    blobs(tls, 201).await;
    let pack = composite(&[uses("$/lib/leaf")]);
    let leaf = composite(&[writes("pack-leaf")]);
    let pack = [
        ("action.yml", pack.as_str()),
        ("lib/leaf/action.yml", &leaf),
    ];
    let mut actions = json!({});
    for (name, git_ref, sha, files, token) in [
        ("octo/flow", FLOW_SHA, FLOW_SHA, flow, None),
        (
            "other/pack",
            "v1",
            "ffffffffffffffffffffffffffffffffffffffff",
            &pack,
            Some("pack-token"),
        ),
    ] {
        let tarball = build_action_archive(root, files);
        let at = format!("/tar/{name}.tgz");
        actions[format!("{name}@{git_ref}")] = json!({
            "name": name,
            "resolved_name": name,
            "resolved_sha": sha,
            "version": git_ref,
            "tar_url": tls.url(&at),
            "zip_url": tls.url(&at),
            "authentication": token.map(|token| json!({ "token": token })),
        });
        let answer = ResponseTemplate::new(200).set_body_bytes(tarball);
        mount(tls, "GET", &at, answer, 10).await;
    }
    let plan = body["plan"]["planId"].as_str().unwrap();
    let job = body["jobId"].as_str().unwrap();
    let at = format!("/launch/actions/build/{plan}/jobs/{job}/runnerresolve/actions");
    let answer = json_answer(200, &json!({ "actions": actions }));
    mount(tls, "POST", &at, answer, 10).await;
}

/// Runs the job on the host.
pub(super) async fn run(tls: &TlsMock, root: &Path) {
    let mut settings = settings(root);
    settings.execution_mode = ExecutionPolicy::Auto;
    settings.cwd = root.display().to_string();
    settings.env = vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned())];
    run_job(tls, hosting(settings)).await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_self_reference_names_the_repository_of_the_file_it_is_in() {
    let tls = TlsMock::start().await;
    let root = TempDir::new().unwrap();
    let steps = [
        step(1, "selfRepository", "actions/outer"),
        step(2, "self", "./local"),
        step(3, "selfRepository", ""),
    ];
    let outer = composite(&[uses("$/actions/inner"), uses("other/pack@v1")]);
    let inner = composite(&[uses("$//lib/leaf")]);
    let leaf = composite(&[writes("flow-leaf")]);
    let top = composite(&[writes("flow-root")]);
    let flow = [
        ("actions/outer/action.yml", outer.as_str()),
        ("actions/inner/action.yml", &inner),
        ("lib/leaf/action.yml", &leaf),
        ("action.yml", &top),
    ];
    serve(&tls, root.path(), &body(&tls, &steps), &flow).await;
    // An action of the workspace has no repository of its own.
    let local = root.path().join(WORKSPACE).join("local");
    fs::create_dir_all(&local).unwrap();
    let text = composite(&[uses("$/lib/leaf"), uses("$/")]);
    fs::write(local.join("action.yml"), text).unwrap();
    run(&tls, root.path()).await;

    let log = job_log(&tls).await;
    let expected = [
        "flow-leaf",
        "pack-leaf",
        "flow-leaf",
        "flow-root",
        "flow-root",
    ];
    assert_eq!(ran(&log), expected, "{log:#?}");
    let names: Vec<_> = records(&tls).await;
    for name in [
        format!("Run octo/flow/actions/outer@{FLOW_SHA}"),
        "Run ./local".to_owned(),
        format!("Run octo/flow@{FLOW_SHA}"),
    ] {
        assert!(names.contains(&(name, json!(SUCCESS))), "{names:?}");
    }
    let at = |text: &str| log.iter().position(|line| line == text).unwrap();
    assert_eq!(
        log[at("Prepare all required actions") + 1],
        format!("##[debug]Resolving $/actions/outer → octo/flow/actions/outer@{FLOW_SHA}")
    );
    at("##[debug]Resolving $/lib/leaf → other/pack/lib/leaf@v1");
}

/// The `Authorization` headers of the downloads of `name`, none as empty.
async fn sent_for(tls: &TlsMock, name: &str) -> Vec<String> {
    let downloads = requests(tls, "GET", &format!("/tar/{name}.tgz")).await;
    let header = |request: &wiremock::Request| {
        let value = request.headers.get("authorization");
        value.map_or_default(|value| value.to_str().unwrap().to_owned())
    };
    downloads.iter().map(header).collect()
}

#[tokio::test(flavor = "current_thread")]
async fn an_action_without_a_token_of_its_own_is_downloaded_with_the_one_of_the_job() {
    // `x-access-token:job-github-token` and `x-access-token:pack-token`.
    let of_job = "Basic eC1hY2Nlc3MtdG9rZW46am9iLWdpdGh1Yi10b2tlbg==";
    let of_pack = "Basic eC1hY2Nlc3MtdG9rZW46cGFjay10b2tlbg==";
    let set_up = step(1, "selfRepository", "outer");
    let after_checkout = step(1, "self", "./local");
    let cases = [
        (&set_up, "job-github-token", of_job),
        (&after_checkout, "job-github-token", of_job),
        (&set_up, "", ""),
    ];
    for (step, token, expected) in cases {
        let tls = TlsMock::start().await;
        let root = TempDir::new().unwrap();
        let mut body = body(&tls, std::slice::from_ref(step));
        body["variables"]["system.github.token"] = json!({ "value": token, "isSecret": true });
        let outer = composite(&[uses("other/pack@v1")]);
        serve(&tls, root.path(), &body, &[("outer/action.yml", &outer)]).await;
        let local = root.path().join(WORKSPACE).join("local");
        fs::create_dir_all(&local).unwrap();
        fs::write(local.join("action.yml"), composite(&[uses("$/outer")])).unwrap();
        run(&tls, root.path()).await;

        let log = job_log(&tls).await;
        assert_eq!(ran(&log), ["pack-leaf"], "{log:#?}");
        assert_eq!(sent_for(&tls, "octo/flow").await, [expected], "{step}");
        assert_eq!(sent_for(&tls, "other/pack").await, [of_pack], "{step}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_token_of_an_action_does_not_reach_the_log() {
    // `x-access-token:pack-token`, as the download sends it.
    let sent = "eC1hY2Nlc3MtdG9rZW46cGFjay10b2tlbg==";
    let outer = composite(&[
        uses("other/pack@v1"),
        writes(&format!("[pack-token] [{sent}]")),
    ]);
    let set_up = step(1, "selfRepository", "outer");
    let after_checkout = step(1, "self", "./local");
    for step in [set_up, after_checkout] {
        let tls = TlsMock::start().await;
        let root = TempDir::new().unwrap();
        let body = body(&tls, std::slice::from_ref(&step));
        serve(&tls, root.path(), &body, &[("outer/action.yml", &outer)]).await;
        let local = root.path().join(WORKSPACE).join("local");
        fs::create_dir_all(&local).unwrap();
        fs::write(local.join("action.yml"), composite(&[uses("$/outer")])).unwrap();
        run(&tls, root.path()).await;

        let log = job_log(&tls).await;
        assert_eq!(ran(&log), ["pack-leaf", "[***] [***]"], "{log:#?}");
        let shown = |line: &&String| line.contains("pack-token") || line.contains(sent);
        assert_eq!(log.iter().find(shown), None, "{step}");
    }
}

/// The job fails in "Set up job" with `expected`, and no step of it runs.
async fn refused(change: impl FnOnce(&mut Value), path: &str, action: &str, expected: &str) {
    let tls = TlsMock::start().await;
    let root = TempDir::new().unwrap();
    let mut body = body(&tls, &[step(1, "selfRepository", path)]);
    change(&mut body);
    serve(&tls, root.path(), &body, &[("a/action.yml", action)]).await;
    fs::write(root.path().join("action.yml"), action).unwrap();
    run(&tls, root.path()).await;

    let log = job_log(&tls).await;
    assert!(
        log.iter()
            .any(|line| line.starts_with("##[error]") && line.contains(expected)),
        "{expected}: {log:#?}"
    );
    let completes = requests(&tls, "POST", "/job/completejob").await;
    let sent: Value = serde_json::from_slice(&completes[0].body).unwrap();
    assert_eq!(sent["conclusion"], "failed");
    assert_eq!(ran(&log), [""; 0]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_self_reference_that_cannot_be_resolved_fails_the_job() {
    let good = composite(&[writes("it")]);
    let off = |body: &mut Value| {
        body["variables"]["actions_self_repository"] = json!({ "value": "false" });
    };
    refused(off, "a", &good, UNRESOLVED).await;
    let no_flag = |body: &mut Value| {
        let variables = body["variables"].as_object_mut().unwrap();
        variables.remove("actions_self_repository").unwrap();
    };
    refused(no_flag, "a", &good, UNRESOLVED).await;
    // An action of another repository does not allow it either.
    let nested = |body: &mut Value| {
        body["variables"]["actions_self_repository"] = json!({ "value": "false" });
        body["steps"][0]["reference"] = json!({
            "type": "repository",
            "repositoryType": "GitHub",
            "name": "other/pack",
            "ref": "v1",
        });
    };
    refused(nested, "", &good, UNRESOLVED).await;
    for missing in [0, 1] {
        let empty = |body: &mut Value| body["contextData"]["job"]["d"][missing]["v"] = json!("");
        refused(empty, "a", &good, UNRESOLVED).await;
    }
    let at_ref = composite(&[uses("$/lib/leaf@v1"), writes("it")]);
    let expected =
        "Self-repository references do not support an '@ref' suffix. Actual '$/lib/leaf@v1'";
    refused(|_| {}, "a", &at_ref, expected).await;
    // A path cannot leave the repository.
    let outside = "Invalid action path component";
    refused(|_| {}, "../../../..", &good, outside).await;
    let climbs = composite(&[uses("$/../../../.."), writes("it")]);
    refused(|_| {}, "a", &climbs, outside).await;
}
