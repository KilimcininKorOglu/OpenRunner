//! The ids and the stages of the children of a composite action.

// The test of the container names is left out on Windows, so its helpers have
// no user there.
#![cfg_attr(windows, allow(unused_imports))]

use std::collections::HashSet;

use openrunner_protocol::job_message::{Step, Token};
use openrunner_worker::log::is_guid;

use super::scope_tests::{Bench, expression, local_outer, mapping, outer, text};
use super::tests::CaptureSink;
use crate::action_exec::{Stage, without_outputs};
use crate::script::Outcome;

/// Runs the main stage of `owner/probe` and then its post stage.
async fn run_with_post(
    bench: &mut Bench,
    probe: &str,
    own: Option<&str>,
) -> (Outcome, CaptureSink) {
    bench.put_action("owner/probe", "probe-sha", &[("action.yml", probe)]);
    let inputs = own.map(|own| mapping(vec![("own", text(own))]));
    let env = mapping(vec![("AROUND", expression("github.job"))]);
    let main = bench
        .run_main(&outer("owner/probe", "probe-sha", inputs, Some(env)))
        .await;
    let post = main.register_post.unwrap();
    assert_eq!(post.display_name, "Post outer");
    assert_eq!(post.condition, "always()");
    let (ran, sink) = bench.run(&post.step, Stage::Post).await;
    (ran.ran.outcome, sink)
}

/// Puts the action `owner/<name>`, whose post stage runs `script` when
/// `condition` holds.
pub(super) fn put_post_action(bench: &Bench, name: &str, condition: &str, script: &str) {
    let manifest = format!(
        "name: {name}\ninputs:\n  value:\n    default: ''\nruns:\n  using: node24\n  main: main.js\n  post: post.js\n  post-if: {condition}\n"
    );
    let files = [
        ("action.yml", manifest.as_str()),
        ("main.js", "exit 0\n"),
        ("post.js", script),
    ];
    bench.put_action(&format!("owner/{name}"), "v1", &files);
}

#[tokio::test(flavor = "current_thread")]
async fn a_child_sees_the_same_contexts_in_its_post_stage() {
    let mut bench = Bench::new(&[]);
    let script = "echo \"$INPUT_VALUE|$CHILD|$GITHUB_ACTION_REPOSITORY@$GITHUB_ACTION_REF|$GITHUB_ACTION_PATH\" >> \"$GITHUB_WORKSPACE/seen\"\n";
    put_post_action(&bench, "js", "always()", script);
    let probe = r#"name: Probe
inputs:
  own:
    default: ''
runs:
  using: composite
  steps:
    - id: made
      shell: sh
      run: echo "value=output" >> "$GITHUB_OUTPUT"
    - uses: owner/js@v1
      with:
        value: ${{ inputs.own }}|${{ steps.made.outputs.value }}|${{ steps.made.outcome }}|${{ github.action_repository }}|${{ github.action_status }}
      env:
        CHILD: ${{ steps.made.outputs.value }}@${{ github.action_repository }}
"#;
    let (outcome, sink) = run_with_post(&mut bench, probe, Some("own")).await;
    assert_eq!(outcome, Outcome::Succeeded, "{:?}", sink.errors);
    let dir = bench.action_dir("owner/probe", "probe-sha");
    assert_eq!(
        bench.seen(),
        [format!(
            "own|output|success|owner/js|success|output@owner/probe|owner/js@v1|{}",
            dir.display()
        )]
    );
    // One line for the composite action and one for its child.
    let clean_ups = sink
        .outputs
        .iter()
        .filter(|line| *line == "Post job cleanup.");
    assert_eq!(clean_ups.count(), 2, "{:?}", sink.outputs);
}

#[tokio::test(flavor = "current_thread")]
async fn a_nested_composite_keeps_its_own_steps_for_its_post_stage() {
    let mut bench = Bench::new(&[]);
    let script = "echo \"$INPUT_VALUE\" >> \"$GITHUB_WORKSPACE/seen\"\n";
    put_post_action(&bench, "js", "always()", script);
    let composite = |name: &str, uses: &str| {
        format!(
            r#"name: Composite
runs:
  using: composite
  steps:
    - id: made
      shell: sh
      run: echo "value={name}" >> "$GITHUB_OUTPUT"
    - uses: {uses}
    - uses: owner/js@v1
      with:
        value: ${{{{ steps.made.outputs.value }}}}
"#
        )
    };
    let nested = composite("nested", "owner/js@v1");
    bench.put_action("owner/nested", "v1", &[("action.yml", &nested)]);
    let probe = composite("probe", "owner/nested@v1");
    let (outcome, sink) = run_with_post(&mut bench, &probe, None).await;
    assert_eq!(outcome, Outcome::Succeeded, "{:?}", sink.errors);
    assert_eq!(bench.seen(), ["probe", "nested", ""]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_post_condition_that_cannot_be_read_ends_the_post_stage() {
    let mut bench = Bench::new(&[]);
    for (name, condition) in [
        ("first", "always()"),
        ("second", "always() && fromJSON('{')"),
        ("third", "success()"),
        ("fourth", "always()"),
    ] {
        let end = if name == "fourth" { "exit 3" } else { "exit 0" };
        let script = format!("echo {name} >> \"$GITHUB_WORKSPACE/seen\"\n{end}\n");
        put_post_action(&bench, name, condition, &script);
    }
    let probe = "name: Probe
runs:
  using: composite
  steps:
    - uses: owner/first@v1
    - uses: owner/second@v1
    - uses: owner/third@v1
    - uses: owner/fourth@v1
";
    let (outcome, sink) = run_with_post(&mut bench, probe, None).await;
    assert_eq!(outcome, Outcome::Reported);
    // `success()` asks for the state of the job here, not of the action.
    assert_eq!(bench.seen(), ["fourth", "third"]);
    assert_eq!(sink.errors.len(), 2, "{:?}", sink.errors);
    assert_eq!(sink.errors[0], "Process completed with exit code 3.");
}

#[tokio::test(flavor = "current_thread")]
async fn a_child_that_may_fail_may_fail_in_its_post_stage() {
    let mut bench = Bench::new(&[]);
    put_post_action(&bench, "js", "always()", "exit 3\n");
    let probe = "name: Probe
runs:
  using: composite
  steps:
    - uses: owner/js@v1
      continue-on-error: true
";
    let (outcome, sink) = run_with_post(&mut bench, probe, None).await;
    assert_eq!(outcome, Outcome::Succeeded, "{:?}", sink.errors);
}

#[tokio::test(flavor = "current_thread")]
async fn the_outputs_of_a_composite_are_read_after_its_post_stage_too() {
    let mut bench = Bench::new(&[]);
    put_post_action(&bench, "js", "always()", "exit 0\n");
    let probe = r#"name: Probe
outputs:
  value:
    value: ${{ fromJSON(steps.made.outputs.value) }}
runs:
  using: composite
  steps:
    - id: made
      shell: sh
      run: echo "value=1" >> "$GITHUB_OUTPUT"
    - uses: owner/js@v1
"#;
    // The outputs of the main stage are not there any more.
    let (outcome, sink) = run_with_post(&mut bench, probe, None).await;
    assert_eq!(outcome, Outcome::Reported);
    assert_eq!(sink.errors.len(), 1, "{:?}", sink.errors);
}

/// Runs the main stage of `owner/probe`, which must fail, and then its post
/// stage.
async fn fail_with_post(bench: &mut Bench, probe: &str, own: Token) -> (Outcome, CaptureSink) {
    put_post_action(
        bench,
        "js",
        "always()",
        "echo js >> \"$GITHUB_WORKSPACE/seen\"\n",
    );
    bench.put_action("owner/probe", "probe-sha", &[("action.yml", probe)]);
    let step = outer(
        "owner/probe",
        "probe-sha",
        Some(mapping(vec![("own", own)])),
        None,
    );
    let (main, sink) = bench.run(&step, Stage::Main).await;
    assert_ne!(main.ran.outcome, Outcome::Succeeded, "{:?}", sink.outputs);
    let line = "Register post job cleanup for action: owner/probe@probe-sha";
    assert_eq!(sink.debugs.first().map(String::as_str), Some(line));
    let post = main.register_post.unwrap();
    let (ran, sink) = bench.run(&post.step, Stage::Post).await;
    (ran.ran.outcome, sink)
}

#[tokio::test(flavor = "current_thread")]
async fn a_composite_that_fails_early_keeps_its_post_stage() {
    let probe = "name: Probe
inputs:
  own:
    default: ''
runs:
  using: composite
  steps:
    - shell: sh
      run: exit 1
    - uses: owner/js@v1
";
    let mut bench = Bench::new(&[]);
    let (outcome, sink) = fail_with_post(&mut bench, probe, text("own")).await;
    assert_eq!(outcome, Outcome::Succeeded, "{:?}", sink.errors);
    // The child did not run, so its post script does not run either.
    assert_eq!(sink.outputs, ["Post job cleanup."]);

    // The post stage reads the inputs again, so it fails on the same input.
    let mut bench = Bench::new(&[]);
    let bad = expression("fromJSON('{')");
    let (outcome, _) = fail_with_post(&mut bench, probe, bad).await;
    assert!(matches!(outcome, Outcome::Error(_)), "{outcome:?}");
}

/// Puts the action `owner/<name>`, whose pre stage runs `script` when
/// `condition` holds. Its main and post stages write their names.
pub(super) fn put_pre_action(bench: &Bench, name: &str, condition: &str, script: &str) {
    let manifest = format!(
        "name: {name}\ninputs:\n  value:\n    default: ''\nruns:\n  using: node24\n  pre: pre.js\n  pre-if: {condition}\n  main: main.js\n  post: post.js\n"
    );
    let write = |stage: &str| format!("echo {name}-{stage} >> \"$GITHUB_WORKSPACE/seen\"\n");
    let files = [
        ("action.yml", manifest.as_str()),
        ("pre.js", script),
        ("main.js", &write("main")),
        ("post.js", &write("post")),
    ];
    bench.put_action(&format!("owner/{name}"), "v1", &files);
}

#[tokio::test(flavor = "current_thread")]
async fn the_children_with_a_pre_stage_run_it_before_the_main_stage() {
    let mut bench = Bench::new(&[]);
    let write = "echo \"$INPUT_VALUE\" >> \"$GITHUB_WORKSPACE/seen\"\n";
    put_pre_action(&bench, "fails", "always()", &format!("{write}exit 3\n"));
    // Both conditions ask for the state of the job, which did not fail.
    put_pre_action(&bench, "runs", "success()", write);
    put_pre_action(&bench, "skipped", "failure()", write);
    put_post_action(&bench, "none", "always()", "exit 0\n");
    let nested = "name: Nested
runs:
  using: composite
  steps:
    - uses: owner/runs@v1
      with:
        value: nested
";
    bench.put_action("owner/nested", "v1", &[("action.yml", nested)]);
    let probe = "name: Probe
inputs:
  own:
    default: ''
runs:
  using: composite
  steps:
    - uses: owner/none@v1
    - uses: owner/fails@v1
      with:
        value: ${{ inputs.own }}
    - uses: owner/skipped@v1
    - uses: owner/nested@v1
    - uses: owner/runs@v1
      with:
        value: last
";
    bench.put_action("owner/probe", "probe-sha", &[("action.yml", probe)]);
    let inputs = mapping(vec![("own", text("own"))]);
    let step = without_outputs(&outer("owner/probe", "probe-sha", Some(inputs), None));
    let (pre, sink) = bench.run(&step, Stage::Pre).await;
    assert_eq!(pre.ran.outcome, Outcome::Reported, "{:?}", sink.errors);
    assert_eq!(bench.seen(), ["own", "nested", "last"]);
    assert_eq!(sink.errors, ["Process completed with exit code 3."]);

    // Only the children that started have a post stage.
    let post = pre.register_post.unwrap();
    let (ran, sink) = bench.run(&post.step, Stage::Post).await;
    assert_eq!(ran.ran.outcome, Outcome::Succeeded, "{:?}", sink.errors);
    assert_eq!(bench.seen()[3..], ["runs-post", "runs-post", "fails-post"]);
}

#[tokio::test(flavor = "current_thread")]
async fn the_outputs_of_the_pre_stage_stay_in_the_pre_stage() {
    let mut bench = Bench::new(&[]);
    let write = "echo \"pre:$INPUT_VALUE\" >> \"$GITHUB_WORKSPACE/seen\"\necho \"value=made\" >> \"$GITHUB_OUTPUT\"\n";
    put_pre_action(&bench, "js", "always()", write);
    let probe = r#"name: Probe
runs:
  using: composite
  steps:
    - shell: sh
      run: echo "main:${{ steps.first.outputs.value }}" >> "$GITHUB_WORKSPACE/seen"
    - id: first
      uses: owner/js@v1
    - uses: owner/js@v1
      with:
        value: ${{ steps.first.outputs.value }}
"#;
    bench.put_action("owner/probe", "probe-sha", &[("action.yml", probe)]);
    let step = outer("owner/probe", "probe-sha", None, None);
    let (pre, sink) = bench.run(&without_outputs(&step), Stage::Pre).await;
    assert_eq!(pre.ran.outcome, Outcome::Succeeded, "{:?}", sink.errors);
    bench.run_main(&step).await;
    assert_eq!(
        bench.seen(),
        ["pre:", "pre:made", "main:", "js-main", "js-main"]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_local_child_gives_its_composite_a_post_stage() {
    let mut bench = Bench::new(&[]);
    let probe =
        |child: &str| format!("name: Probe\nruns:\n  using: composite\n  steps:\n    - {child}\n");
    bench.put_action(
        "owner/local",
        "v1",
        &[("action.yml", &probe("uses: ./local"))],
    );
    bench.put_action(
        "owner/script",
        "v1",
        &[("action.yml", &probe("run: exit 0\n      shell: sh"))],
    );
    bench.put_local_action(
        "local",
        &[
            (
                "action.yml",
                "name: Local\nruns:\n  using: node24\n  main: main.js\n",
            ),
            ("main.js", "exit 0\n"),
        ],
    );
    let ran = bench
        .run_main(&outer("owner/local", "v1", None, None))
        .await;
    assert!(ran.register_post.is_some());
    let ran = bench
        .run_main(&outer("owner/script", "v1", None, None))
        .await;
    assert!(ran.register_post.is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn a_child_has_one_summary_for_all_its_stages() {
    let mut bench = Bench::new(&[]);
    let write = "echo text >> \"$GITHUB_STEP_SUMMARY\"\n";
    bench.put_action(
        "owner/js",
        "v1",
        &[
            (
                "action.yml",
                "name: JS\nruns:\n  using: node24\n  main: write.js\n  post: write.js\n",
            ),
            ("write.js", write),
        ],
    );
    let probe = "name: Probe\nruns:\n  using: composite\n  steps:\n    - uses: owner/js@v1\n";
    bench.put_action("owner/probe", "probe-sha", &[("action.yml", probe)]);
    let step = outer("owner/probe", "probe-sha", None, None);
    let (main, main_sink) = bench.run(&step, Stage::Main).await;
    let post = main.register_post.unwrap();
    let (_, post_sink) = bench.run(&post.step, Stage::Post).await;
    assert_eq!(main_sink.summaries.len(), 1);
    assert_eq!(main_sink.summaries, post_sink.summaries);
}

#[tokio::test(flavor = "current_thread")]
async fn the_summary_of_each_child_has_a_guid_of_its_own() {
    let mut bench = Bench::new(&[]);
    let summary = "echo text >> \"$GITHUB_STEP_SUMMARY\"";
    bench.put_action(
        "owner/js",
        "js-sha",
        &[
            (
                "action.yml",
                "name: JS\nruns:\n  using: node24\n  main: main.js\n",
            ),
            ("main.js", summary),
        ],
    );
    let nested = format!(
        "name: Nested\nruns:\n  using: composite\n  steps:\n    - id: same\n      shell: sh\n      run: {summary}\n"
    );
    bench.put_action("owner/nested", "nested-sha", &[("action.yml", &nested)]);
    let probe = format!(
        "name: Probe
runs:
  using: composite
  steps:
    - id: same
      shell: sh
      run: {summary}
    - shell: sh
      run: {summary}
    - uses: owner/js@js-sha
    - uses: owner/nested@nested-sha
"
    );
    bench.put_action("owner/probe", "probe-sha", &[("action.yml", &probe)]);
    let step = outer("owner/probe", "probe-sha", None, None);
    let (ran, sink) = bench.run(&step, Stage::Main).await;
    assert_eq!(ran.ran.outcome, Outcome::Succeeded, "{:?}", sink.errors);

    assert_eq!(sink.summaries.len(), 4);
    assert!(
        sink.summaries.iter().all(|id| is_guid(id)),
        "{:?}",
        sink.summaries
    );
    let different: HashSet<&String> = sink.summaries.iter().collect();
    assert_eq!(different.len(), 4, "{:?}", sink.summaries);
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn every_container_of_a_composite_has_the_name_of_the_workflow_step() {
    let mut bench = Bench::new(&[]);
    bench.log_container_names();
    let docker = "name: Docker\nruns:\n  using: docker\n  image: docker://alpine\n";
    bench.put_action("owner/docker", "v1", &[("action.yml", docker)]);
    let nested = "name: Nested\nruns:\n  using: composite\n  steps:\n    - uses: owner/docker@v1\n";
    bench.put_action("owner/nested", "v1", &[("action.yml", nested)]);
    let probe = "name: Probe
runs:
  using: composite
  steps:
    - uses: owner/docker@v1
    - uses: owner/docker@v1
    - uses: owner/nested@v1
";
    bench.put_action("owner/probe", "v1", &[("action.yml", probe)]);
    let id = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    let step = Step {
        id: id.to_owned(),
        ..outer("owner/probe", "v1", None, None)
    };
    bench.run_main(&step).await;
    let name = id.replace('-', "");
    assert_eq!(bench.seen(), [name.as_str(); 3]);
}

#[tokio::test(flavor = "current_thread")]
async fn each_local_composite_says_that_it_prepares_its_actions() {
    let mut bench = Bench::new(&[]);
    let composite =
        |child: &str| format!("name: Probe\nruns:\n  using: composite\n  steps:\n    - {child}\n");
    let script = composite("run: exit 0\n      shell: sh");
    bench.put_local_action("inner", &[("action.yml", &script)]);
    bench.put_local_action("local", &[("action.yml", &composite("uses: ./inner"))]);
    bench.put_action("owner/remote", "v1", &[("action.yml", &script)]);
    let line = "Prepare all required actions";
    let written = |sink: &CaptureSink| sink.outputs.iter().filter(|text| *text == line).count();

    let (_, sink) = bench.run(&local_outer("./local"), Stage::Main).await;
    assert_eq!(sink.outputs[0], line);
    assert_eq!(written(&sink), 2);
    let remote = outer("owner/remote", "v1", None, None);
    let (_, sink) = bench.run(&remote, Stage::Main).await;
    assert_eq!(written(&sink), 0);
}

#[tokio::test(flavor = "current_thread")]
async fn a_child_does_not_see_the_state_of_a_child_with_the_same_id_elsewhere() {
    let mut bench = Bench::new(&[]);
    let nested = r#"name: Nested
runs:
  using: composite
  steps:
    - id: same
      shell: sh
      run: echo "nested|$STATE_mark" >> "$GITHUB_WORKSPACE/seen"
"#;
    let probe = r#"name: Probe
runs:
  using: composite
  steps:
    - id: same
      shell: sh
      run: echo "mark=probe" >> "$GITHUB_STATE"
    - uses: owner/nested@nested-sha
"#;
    bench.put_action("owner/nested", "nested-sha", &[("action.yml", nested)]);
    bench.put_action("owner/probe", "probe-sha", &[("action.yml", probe)]);
    bench
        .run_main(&outer("owner/probe", "probe-sha", None, None))
        .await;
    assert_eq!(bench.seen(), ["nested|"]);
}
