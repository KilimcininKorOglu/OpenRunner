//! The lines around each child of a composite action in the log.

use openrunner_worker::log::is_guid;

use super::scope_tests::{Bench, mapping, outer, text};
use super::stage_tests::{put_post_action, put_pre_action};
use super::tests::CaptureSink;
use crate::action_exec::Stage;

const ON: (&str, &str) = ("actions_runner_emit_composite_markers", "true");

/// The lines around the children; the time of a child that ran is `N`.
fn markers(sink: &CaptureSink) -> Vec<String> {
    let lines = sink.outputs.iter();
    lines
        .filter(|line| line.starts_with("##[start-action") || line.starts_with("##[end-action"))
        .map(|line| match line.split_once("duration_ms=") {
            Some((start, time)) if !line.contains("skipped") => {
                let time = time.strip_suffix(']').unwrap();
                assert!(time.parse::<u32>().is_ok(), "{line}");
                format!("{start}duration_ms=N]")
            }
            _ => line.clone(),
        })
        .collect()
}

/// Runs the main stage of a composite action with `children` for the input
/// `who`.
async fn run(bench: &mut Bench, children: &str, who: &str) -> CaptureSink {
    let manifest = format!(
        "name: Probe\ninputs:\n  who:\n    default: ''\nruns:\n  using: composite\n  steps:\n{children}"
    );
    bench.put_action("owner/probe", "v1", &[("action.yml", &manifest)]);
    let inputs = mapping(vec![("who", text(who))]);
    let step = outer("owner/probe", "v1", Some(inputs), None);
    bench.run(&step, Stage::Main).await.1
}

#[tokio::test(flavor = "current_thread")]
async fn each_child_has_a_line_before_and_after_it() {
    let mut bench = Bench::new(&[ON]);
    let inner = "name: Inner\nruns:\n  using: composite\n  steps:\n    - id: leaf\n      shell: sh\n      run: exit 0\n";
    bench.put_action("owner/inner", "v1", &[("action.yml", inner)]);
    let children = "    - id: hello
      name: Say ${{ inputs.who }};[x]
      shell: sh
      run: exit 0
    - id: skip
      if: false
      shell: sh
      run: exit 0
    - id: soft
      continue-on-error: true
      shell: sh
      run: exit 1
    - id: inner
      uses: owner/inner@v1
    - shell: sh
      run: |
        : first
        : second
    - id: hard
      shell: sh
      run: exit 1
    - id: broken
      if: always() && fromJSON('x')
      shell: sh
      run: exit 0
    - id: never
      if: always()
      shell: sh
      run: exit 0
";
    let sink = run(&mut bench, children, "100%").await;
    assert_eq!(
        markers(&sink),
        [
            "##[start-action display=Say 100%25%3B[x%5D;id=outer.hello]",
            "##[end-action id=outer.hello;outcome=success;conclusion=success;duration_ms=N]",
            "##[start-action display=Run exit 0;id=outer.skip]",
            "##[end-action id=outer.skip;outcome=skipped;conclusion=skipped;duration_ms=0]",
            "##[start-action display=Run exit 1;id=outer.soft]",
            "##[end-action id=outer.soft;outcome=failure;conclusion=success;duration_ms=N]",
            "##[start-action display=Run owner/inner@v1;id=outer.inner]",
            "##[start-action display=Run exit 0;id=outer.inner.leaf]",
            "##[end-action id=outer.inner.leaf;outcome=success;conclusion=success;duration_ms=N]",
            "##[end-action id=outer.inner;outcome=success;conclusion=success;duration_ms=N]",
            "##[start-action display=Run : first;id=outer.__run]",
            "##[end-action id=outer.__run;outcome=success;conclusion=success;duration_ms=N]",
            "##[start-action display=Run exit 1;id=outer.hard]",
            "##[end-action id=outer.hard;outcome=failure;conclusion=failure;duration_ms=N]",
            "##[start-action display=Run exit 0;id=outer.broken]",
            "##[end-action id=outer.broken;outcome=failure;conclusion=failure;duration_ms=N]",
        ]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn the_lines_need_the_job_or_the_host_to_ask_for_them() {
    let child = "    - id: a\n      shell: sh\n      run: exit 0\n";
    let name = ON.0;
    for (variables, host, expected) in [
        (&[][..], None, 0),
        (&[(name, "false")], None, 0),
        (&[(name, "yes")], Some("0"), 0),
        (&[(name, "TRUE")], None, 2),
        (&[], Some("1"), 2),
        (&[(name, "false")], Some("true"), 2),
    ] {
        let mut bench = Bench::new(variables);
        if let Some(value) = host {
            bench.set_host_variable("ACTIONS_RUNNER_EMIT_COMPOSITE_MARKERS", value);
        }
        let sink = run(&mut bench, child, "").await;
        assert_eq!(markers(&sink).len(), expected, "{variables:?} {host:?}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_long_name_ends_after_1000_units() {
    let mut bench = Bench::new(&[ON]);
    let child = "    - id: a\n      name: ${{ inputs.who }}\n      shell: sh\n      run: exit 0\n";
    let start = "a".repeat(999);
    // The sign takes two units, so its half is left.
    let sink = run(&mut bench, child, &format!("{start}\u{1f600}rest")).await;
    let expected = format!("##[start-action display={start}\u{fffd};id=outer.a]");
    assert_eq!(markers(&sink)[0], expected);
}

#[tokio::test(flavor = "current_thread")]
async fn a_name_that_cannot_be_read_is_run() {
    let mut bench = Bench::new(&[ON]);
    let child = "    - id: a\n      name: ${{ fromJSON(inputs.who) }}\n      shell: sh\n      run: exit 0\n";
    let sink = run(&mut bench, child, "x").await;
    assert_eq!(
        markers(&sink),
        [
            "##[start-action display=run;id=outer.a]",
            "##[end-action id=outer.a;outcome=success;conclusion=success;duration_ms=N]",
        ]
    );
    let [warning] = sink.warnings.as_slice() else {
        panic!("{:?}", sink.warnings);
    };
    let expected =
        "Encountered an error when evaluating display name ${{ fromJSON(inputs.who) }}. ";
    assert!(warning.starts_with(expected), "{warning}");
}

/// The ids of the lines, which start with a new GUID.
fn guid_ids(sink: &CaptureSink) -> Vec<String> {
    let lines = markers(sink);
    lines
        .iter()
        .map(|line| {
            let (_, id) = line.split_once("id=").unwrap();
            let id = id.split([';', ']']).next().unwrap();
            let (guid, child) = id.split_once('.').unwrap();
            assert!(is_guid(guid.strip_prefix("__").unwrap()), "{line}");
            child.to_owned()
        })
        .collect()
}

#[tokio::test(flavor = "current_thread")]
async fn the_ids_of_the_pre_and_the_post_stage_do_not_name_the_workflow_step() {
    let mut bench = Bench::new(&[ON]);
    put_pre_action(&bench, "early", "always()", "exit 0\n");
    put_post_action(&bench, "late", "always()", "exit 0\n");
    let manifest = "name: Probe\nruns:\n  using: composite\n  steps:\n    - id: early\n      uses: owner/early@v1\n    - id: late\n      uses: owner/late@v1\n";
    bench.put_action("owner/probe", "v1", &[("action.yml", manifest)]);
    let step = outer("owner/probe", "v1", None, None);
    let (_, pre) = bench.run(&step, Stage::Pre).await;
    assert_eq!(guid_ids(&pre), ["early", "early"]);
    let main = bench.run_main(&step).await;
    let post = main.register_post.unwrap();
    let (_, post) = bench.run(&post.step, Stage::Post).await;
    assert_eq!(guid_ids(&post), ["late", "late", "early", "early"]);
}
