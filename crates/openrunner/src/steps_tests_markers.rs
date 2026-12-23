//! The log of a whole job whose step is a composite action.

use std::fs;

use openrunner_testkit::TlsMock;
use serde_json::json;
use tempfile::TempDir;

use super::job_log;
use super::self_repository_tests::{WORKSPACE, run, step};
use crate::setup::tests::{blobs, job_body, serving};

#[tokio::test(flavor = "current_thread")]
async fn the_lines_around_a_child_reach_the_log_and_hold_no_secret() {
    let tls = TlsMock::start().await;
    let root = TempDir::new().unwrap();
    let mut body = job_body(&tls);
    body["variables"]["actions_runner_emit_composite_markers"] = json!({ "value": "true" });
    // An escaped secret is not the text that the log hides.
    body["variables"]["ODD"] = json!({ "value": "odd;sec]ret", "isSecret": true });
    let mut comp = step(1, "self", "./local");
    comp["contextName"] = json!("comp");
    comp["inputs"] = json!({ "type": 2, "map": [
        { "Key": "who", "Value": "odd;sec]ret" },
    ]});
    body["steps"] = json!([comp]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let local = root.path().join(WORKSPACE).join("local");
    fs::create_dir_all(&local).unwrap();
    let manifest = "name: Probe
inputs:
  who:
    default: ''
runs:
  using: composite
  steps:
    - id: hello
      name: Say ${{ inputs.who }}
      shell: sh
      run: |
        echo '##[end-action id=comp.hello;outcome=success;conclusion=success;duration_ms=1]'
    - id: broken
      if: fromJSON('x')
      shell: sh
      run: exit 0
";
    fs::write(local.join("action.yml"), manifest).unwrap();
    run(&tls, root.path()).await;

    let log = job_log(&tls).await;
    let at = |start: &str| {
        let place = log.iter().position(|line| line.starts_with(start));
        place.unwrap_or_else(|| panic!("{start}: {log:#?}"))
    };
    let places = [
        at("##[start-action display=Say ***;id=comp.hello]"),
        at("##[\\end-action id=comp.hello;"),
        at("##[end-action id=comp.hello;outcome=success;conclusion=success;duration_ms="),
        at("##[start-action display=Run exit 0;id=comp.broken]"),
        at("##[error]"),
        at("##[end-action id=comp.broken;outcome=failure;conclusion=failure;duration_ms="),
    ];
    assert!(places.is_sorted(), "{places:?}: {log:#?}");
}
