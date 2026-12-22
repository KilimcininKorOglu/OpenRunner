//! The ids and the stages of the children of a composite action.

use std::collections::HashSet;

use openrunner_worker::log::is_guid;

use super::scope_tests::{Bench, outer};
use crate::action_exec::Stage;
use crate::script::Outcome;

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
