//! The lines about expressions in the log of a job with debug output.

use std::fs;

use openrunner_testkit::TlsMock;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::job_log;
use super::self_repository_tests::{WORKSPACE, run, step};
use crate::setup::tests::{blobs, job_body, serving};

fn expression(text: &str) -> Value {
    json!({ "type": 3, "expr": text })
}

/// A mapping of the workflow file.
fn mapping(pairs: &[(&str, Value)]) -> Value {
    let pairs: Vec<_> = pairs
        .iter()
        .map(|(key, value)| json!({ "Key": { "type": 0, "lit": key }, "Value": value }))
        .collect();
    json!({ "type": 2, "map": pairs })
}

/// The log of the job `body`, whose workspace holds the action `./local`
/// with `manifest`.
async fn log_of(tls: &TlsMock, mut body: Value, manifest: &str) -> Vec<String> {
    body["variables"]["ACTIONS_STEP_DEBUG"] = json!({ "value": "true" });
    serving(tls, &body).await;
    blobs(tls, 201).await;
    let root = TempDir::new().unwrap();
    let local = root.path().join(WORKSPACE).join("local");
    fs::create_dir_all(&local).unwrap();
    fs::write(local.join("action.yml"), manifest).unwrap();
    run(tls, root.path()).await;
    job_log(tls).await
}

const MANIFEST: &str = "name: Probe
inputs:
  who:
    default: ''
  other:
    default: ${{ format('{0}', 'default') }}
outputs:
  out:
    value: ${{ format('{0}', 'output') }}
runs:
  using: composite
  steps:
    - id: child
      name: ${{ format('{0}', 'child name') }}
      if: always()
      env:
        CHILD: ${{ format('{0}', 'child env') }}
      continue-on-error: ${{ fromJSON('true') }}
      shell: ${{ format('{0}', 'sh') }}
      working-directory: ${{ format('{0}', '.') }}
      run: ${{ format('{0} 4', 'exit') }}
";

/// A job with an expression in every place that takes one.
fn full_job(tls: &TlsMock) -> Value {
    let mut body = job_body(tls);
    body["variables"]["actions_runner_emit_composite_markers"] = json!({ "value": "true" });
    let empty = expression("format('{0}', '')");
    body["environmentVariables"] =
        json!([mapping(&[("JOB", expression("format('{0}', 'job env')"))])]);
    body["jobContainer"] = empty.clone();
    body["jobServiceContainers"] = mapping(&[("redis", empty)]);
    let shell = mapping(&[("shell", expression("format('{0}', 'bash')"))]);
    body["defaults"] = json!([mapping(&[("run", shell)])]);
    let first = json!({
        "id": "00000000-0000-0000-0000-000000000001",
        "type": "action",
        "contextName": "first",
        "condition": "success()",
        "reference": { "type": "script" },
        "displayNameToken": expression("format('{0} step', env.KIND)"),
        "environment": mapping(&[("KIND", expression("format('{0}', 'first')"))]),
        "timeoutInMinutes": expression("fromJSON('5')"),
        "inputs": mapping(&[("script", expression("format('{0} 3', 'exit')"))]),
        "continueOnError": expression("fromJSON('true')"),
    });
    let mut second = step(2, "self", "./local");
    second["inputs"] = mapping(&[("who", expression("format('{0}', 'given')"))]);
    body["steps"] = json!([first, second]);
    body["jobOutputs"] = mapping(&[("done", expression("format('{0}', 'job output')"))]);
    body
}

/// The expressions of `log` and the lines that say what is evaluated; the
/// ones about a condition without the name of the step.
fn evaluated(log: &[String]) -> Vec<&str> {
    const CONDITION: &str = "Evaluating condition for step";
    let lines = log.iter().filter_map(|line| line.strip_prefix("##[debug]"));
    let lines = lines.map(|line| {
        line.get(..CONDITION.len()).map_or(
            line,
            |start| {
                if start == CONDITION { start } else { line }
            },
        )
    });
    let starts = ["Evaluating: ", "Evaluating job", CONDITION, "Loading "];
    lines
        .filter(|line| starts.iter().any(|start| line.starts_with(start)))
        .collect()
}

#[tokio::test(flavor = "current_thread")]
async fn a_debug_job_shows_every_expression_where_it_is_evaluated() {
    let tls = TlsMock::start().await;
    let log = log_of(&tls, full_job(&tls), MANIFEST).await;
    let expected = [
        "Evaluating job-level environment variables",
        "Evaluating: format('{0}', 'job env')",
        "Evaluating job container",
        "Evaluating: format('{0}', '')",
        "Evaluating job service containers",
        "Evaluating: format('{0}', '')",
        "Evaluating job defaults",
        "Evaluating: format('{0}', 'bash')",
        // The script step.
        "Evaluating: format('{0}', 'first')",
        "Evaluating condition for step",
        "Evaluating: format('{0} step', env.KIND)",
        "Evaluating: success()",
        "Evaluating: fromJSON('5')",
        "Loading inputs",
        "Evaluating: format('{0} 3', 'exit')",
        "Loading env",
        "Evaluating: fromJSON('true')",
        // The step with the composite action.
        "Evaluating condition for step",
        "Evaluating: success()",
        "Loading inputs",
        "Evaluating: format('{0}', 'given')",
        "Evaluating: format('{0}', 'default')",
        "Loading env",
        // Its child.
        "Evaluating: format('{0}', 'child env')",
        "Evaluating: format('{0}', 'child name')",
        "Evaluating condition for step",
        "Evaluating: always()",
        "Loading inputs",
        "Evaluating: format('{0} 4', 'exit')",
        "Evaluating: format('{0}', '.')",
        "Evaluating: format('{0}', 'sh')",
        "Loading env",
        "Evaluating: fromJSON('true')",
        // The end of the action and of the job.
        "Evaluating: format('{0}', 'output')",
        "Evaluating: format('{0}', 'job output')",
    ];
    assert_eq!(evaluated(&log), expected, "{log:#?}");
    let whole = [
        "##[debug]Evaluating: format('{0}', 'job env')",
        "##[debug]Evaluating format:",
        "##[debug]..Evaluating String:",
        "##[debug]..=> '{0}'",
        "##[debug]..Evaluating String:",
        "##[debug]..=> 'job env'",
        "##[debug]=> 'job env'",
        "##[debug]Result: 'job env'",
    ];
    assert!(
        log.windows(whole.len()).any(|part| part == whole),
        "{log:#?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn no_form_of_a_secret_is_in_the_lines_about_an_expression() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    // Each is written in another form than its own: with doubled quotes, as
    // JSON text, and over two lines.
    for (name, value) in [
        ("QUOTE", "it's hidden"),
        ("BOTH", "say \"that's hidden\""),
        ("LINES", "hidden top\nhidden end"),
    ] {
        body["variables"][name] = json!({ "value": value, "isSecret": true });
    }
    let expressions = [
        "secrets.QUOTE",
        "toJSON(secrets.BOTH)",
        "format('{0}', secrets.LINES)",
        "secrets.LINES == 'other'",
    ];
    let names = ["A", "B", "C", "D"];
    let pairs: Vec<_> = names.into_iter().zip(expressions.map(expression)).collect();
    let mut only = step(1, "self", "./local");
    only["environment"] = mapping(&pairs);
    body["steps"] = json!([only]);
    let manifest = "name: Probe
runs:
  using: composite
  steps:
    - shell: sh
      run: exit 0
";
    let log = log_of(&tls, body, manifest).await;
    for text in [
        "secrets.QUOTE",
        "toJSON(secrets.BOTH)",
        "format('{0}', secrets.LINES)",
    ] {
        let line = format!("##[debug]Evaluating: {text}");
        assert!(log.contains(&line), "{line}: {log:#?}");
    }
    let shown = log.iter().find(|line| line.contains("hidden"));
    assert_eq!(shown, None, "{log:#?}");
}
