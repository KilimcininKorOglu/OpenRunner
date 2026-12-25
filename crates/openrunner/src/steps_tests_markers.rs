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
    assert!(
        !log.iter().any(|line| line.starts_with("##[debug]")),
        "{log:#?}"
    );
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

#[tokio::test(flavor = "current_thread")]
async fn the_run_defaults_of_the_job_do_not_reach_a_composite_action() {
    let tls = TlsMock::start().await;
    let root = TempDir::new().unwrap();
    let mut body = job_body(&tls);
    body["variables"]["ACTIONS_STEP_DEBUG"] = json!({ "value": "true" });
    let text = |text: &str| json!({ "type": 0, "lit": text });
    let run_defaults = json!({ "type": 2, "map": [
        { "Key": text("shell"), "Value": text("sh") },
        { "Key": text("working-directory"), "Value": text("sub") },
    ]});
    body["defaults"] = json!([{ "type": 2, "map": [
        { "Key": text("run"), "Value": run_defaults },
    ]}]);
    body["steps"] = json!([step(1, "self", "./local")]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let workspace = root.path().join(WORKSPACE);
    fs::create_dir_all(workspace.join("sub")).unwrap();
    fs::create_dir_all(workspace.join("local")).unwrap();
    // Without the defaults of the job the child runs in the default shell of
    // the machine. The script for PowerShell calls no command, because the
    // search for one reads every module of the machine and can take longer
    // than the test may run.
    let script = if cfg!(windows) {
        "\"in $([IO.Path]::GetFileName($PWD))\""
    } else {
        "echo \"in $(basename \"$PWD\")\""
    };
    let manifest = format!(
        "name: Probe
runs:
  using: composite
  steps:
    - shell: ${{{{ format('') }}}}
      run: |
        {script}
"
    );
    fs::write(workspace.join("local/action.yml"), manifest).unwrap();
    run(&tls, root.path()).await;

    let log = job_log(&tls).await;
    let place = log.iter().find(|line| line.starts_with("in "));
    assert_eq!(
        place.map(String::as_str),
        Some("in example-4de3a61bce0b"),
        "{log:#?}"
    );
    let taken = log.iter().find(|line| line.contains("job defaults."));
    assert_eq!(taken, None, "{log:#?}");
}

/// The debug lines about the children of a composite action, with the errors
/// and the lines around each child, in a job that asks for debug output.
async fn child_lines(markers: &str) -> Vec<String> {
    let tls = TlsMock::start().await;
    let root = TempDir::new().unwrap();
    let mut body = job_body(&tls);
    body["variables"]["ACTIONS_STEP_DEBUG"] = json!({ "value": "true" });
    body["variables"]["actions_runner_emit_composite_markers"] = json!({ "value": markers });
    let mut comp = step(1, "self", "./local");
    comp["contextName"] = json!("comp");
    body["steps"] = json!([comp]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let local = root.path().join(WORKSPACE).join("local");
    fs::create_dir_all(&local).unwrap();
    let manifest = "name: Probe
runs:
  using: composite
  steps:
    - id: soft
      name: Soft
      continue-on-error: true
      shell: sh
      run: exit 4
    - id: skip
      name: Skip
      if: false
      shell: sh
      run: exit 0
    - id: broken
      name: Broken
      if: fromJSON('x')
      shell: sh
      run: exit 0
";
    fs::write(local.join("action.yml"), manifest).unwrap();
    run(&tls, root.path()).await;

    let mut log = job_log(&tls).await;
    let first = "##[debug]Starting: Run ./local";
    let last = "##[debug]Finishing: Run ./local";
    let from = log.iter().position(|line| line == first).unwrap();
    let to = log.iter().position(|line| line == last).unwrap();
    log.truncate(to);
    log.drain(..=from);
    log.retain(|line| {
        [
            "##[start-action ",
            "##[end-action ",
            "##[debug]Evaluating condition",
            "##[debug]Starting: ",
            "##[debug]Finished: ",
            "##[error]Process completed",
        ]
        .iter()
        .any(|start| line.starts_with(start))
    });
    for line in &mut log {
        if let Some(end) = line.find(";duration_ms=") {
            line.truncate(end);
        }
    }
    log
}

#[tokio::test(flavor = "current_thread")]
async fn a_debug_job_says_how_far_each_child_came() {
    assert_eq!(
        child_lines("true").await,
        [
            "##[start-action display=Soft;id=comp.soft]",
            "##[debug]Evaluating condition for step: 'Soft'",
            "##[debug]Starting: Soft",
            "##[error]Process completed with exit code 4.",
            "##[debug]Finished: Soft",
            "##[end-action id=comp.soft;outcome=failure;conclusion=success",
            "##[start-action display=Skip;id=comp.skip]",
            "##[debug]Evaluating condition for step: 'Skip'",
            "##[end-action id=comp.skip;outcome=skipped;conclusion=skipped",
            "##[start-action display=Broken;id=comp.broken]",
            "##[debug]Evaluating condition for step: 'Broken'",
            "##[end-action id=comp.broken;outcome=failure;conclusion=failure",
        ]
    );
    // The name is evaluated only for the lines around the child.
    assert_eq!(
        child_lines("false").await,
        [
            "##[debug]Evaluating condition for step: 'run'",
            "##[debug]Starting: run",
            "##[error]Process completed with exit code 4.",
            "##[debug]Finished: run",
            "##[debug]Evaluating condition for step: 'run'",
            "##[debug]Evaluating condition for step: 'run'",
        ]
    );
}
