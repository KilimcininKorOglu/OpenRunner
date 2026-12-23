//! What a composite action does with the errors of its children.

use super::scope_tests::{Bench, outer};
use crate::action_exec::Stage;
use crate::script::Outcome;

/// Runs `owner/probe` of `yaml`, which must fail, and gives the error lines
/// of its step.
async fn run_failing(bench: &mut Bench, yaml: &str) -> Vec<String> {
    bench.put_action("owner/probe", "probe-sha", &[("action.yml", yaml)]);
    let step = outer("owner/probe", "probe-sha", None, None);
    let (ran, sink) = bench.run(&step, Stage::Main).await;
    assert_ne!(ran.ran.outcome, Outcome::Succeeded);
    let mut lines = sink.errors;
    lines.extend(ran.ran.outcome.error());
    lines
}

#[tokio::test(flavor = "current_thread")]
async fn an_error_inside_a_composite_is_written_once() {
    let mut bench = Bench::new(&[]);
    bench.put_action(
        "owner/nested",
        "nested-sha",
        &[(
            "action.yml",
            "name: Nested\nruns:\n  using: composite\n  steps:\n    - run: exit 3\n      shell: sh\n",
        )],
    );
    let nested =
        "name: Probe\nruns:\n  using: composite\n  steps:\n    - uses: owner/nested@nested-sha\n";
    assert_eq!(
        run_failing(&mut bench, nested).await,
        ["Process completed with exit code 3."]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_bad_output_of_a_composite_is_written_once() {
    let mut bench = Bench::new(&[]);
    let outputs = "name: Probe
outputs:
  bad:
    value: ${{ fromJSON('{') }}
runs:
  using: composite
  steps:
    - run: exit 0
      shell: sh
";
    let lines = run_failing(&mut bench, outputs).await;
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(!lines[0].contains("exit code"), "{lines:?}");
}

#[tokio::test(flavor = "current_thread")]
async fn a_bad_output_makes_a_cancelled_composite_fail() {
    for (value, expected) in [
        ("text", Outcome::CanceledReported),
        ("${{ fromJSON('{') }}", Outcome::Reported),
    ] {
        let mut bench = Bench::new(&[]);
        bench.cancelled = true;
        let yaml = format!(
            "name: Probe\noutputs:\n  value:\n    value: {value}\nruns:\n  using: composite\n  steps:\n    - shell: sh\n      run: echo first >> \"$GITHUB_WORKSPACE/seen\"; sleep 30\n"
        );
        bench.put_action("owner/probe", "probe-sha", &[("action.yml", &yaml)]);
        let step = outer("owner/probe", "probe-sha", None, None);
        let (ran, sink) = bench.run(&step, Stage::Main).await;
        assert_eq!(ran.ran.outcome, expected, "{:?}", sink.errors);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_bad_continue_on_error_of_a_child_says_what_failed() {
    let mut bench = Bench::new(&[]);
    let yaml = "name: Probe
runs:
  using: composite
  steps:
    - run: exit 3
      shell: sh
      continue-on-error: ${{ fromJSON('{') }}
";
    let lines = run_failing(&mut bench, yaml).await;
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert_eq!(
        lines[..2],
        [
            "Process completed with exit code 3.",
            "The step failed and an error occurred when attempting to determine whether to continue on error.",
        ]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_command_counts_for_the_child_that_wrote_it() {
    let mut bench = Bench::new(&[]);
    let yaml = r#"name: Probe
runs:
  using: composite
  steps:
    - run: echo "no value" >> "$GITHUB_ENV"
      id: bad
      shell: sh
      continue-on-error: true
    - run: echo "next|${{ steps.bad.outcome }}|${{ steps.bad.conclusion }}" >> "$GITHUB_WORKSPACE/seen"
      shell: sh
"#;
    bench.put_action("owner/probe", "probe-sha", &[("action.yml", yaml)]);
    let ran = bench
        .run_main(&outer("owner/probe", "probe-sha", None, None))
        .await;
    assert!(!ran.ran.command_failed);
    assert_eq!(bench.seen(), ["next|failure|success"]);
}

#[tokio::test(flavor = "current_thread")]
async fn only_a_condition_that_cannot_be_read_ends_a_composite() {
    let mut bench = Bench::new(&[]);
    let yaml = r#"name: Probe
runs:
  using: composite
  steps:
    - uses: ./missing
      id: missing
    - run: echo "always|${{ steps.missing.outcome }}" >> "$GITHUB_WORKSPACE/seen"
      shell: sh
      if: always()
    - run: echo "success" >> "$GITHUB_WORKSPACE/seen"
      shell: sh
    - run: echo "bad env" >> "$GITHUB_WORKSPACE/seen"
      id: env
      shell: sh
      if: always()
      env:
        BAD: ${{ fromJSON('{') }}
    - run: echo "after|${{ steps.env.conclusion }}" >> "$GITHUB_WORKSPACE/seen"
      shell: sh
      if: always()
    - run: echo "bad condition" >> "$GITHUB_WORKSPACE/seen"
      shell: sh
      if: always() && fromJSON('{')
    - run: echo "too late" >> "$GITHUB_WORKSPACE/seen"
      shell: sh
      if: always()
"#;
    let lines = run_failing(&mut bench, yaml).await;
    assert_eq!(bench.seen(), ["always|failure", "bad env", "after|failure"]);
    assert_eq!(lines.len(), 3, "{lines:?}");
}
