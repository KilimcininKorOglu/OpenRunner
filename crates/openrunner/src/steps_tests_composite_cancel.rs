//! What a stop of the job and a timeout of the step do to the children of a
//! composite action.

use std::fs;
use std::path::Path;
use std::time::Duration;

use openrunner_testkit::TlsMock;
use openrunner_worker::process::Waits;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::self_repository_tests::{WORKSPACE, step as action_step};
use super::{CANCELED, CANCELLED, FAILURE, SUCCESS, completion, job_log, run_stopped};
use crate::config::ExecutionPolicy;
use crate::job::Stop;
use crate::listener::tests::hosting;
use crate::setup::JobSettings;
use crate::setup::tests::{blobs, job_body, records, run_job, serving, settings};

const TIMED_OUT: &str = "The action has timed out.";

/// What ends the children early.
#[derive(Clone, Copy)]
enum End {
    /// The job is told to stop once a child made the file `started`.
    Stop(Stop),
    /// The timeout of the step.
    Timeout(Duration),
}

/// How the job of one composite action ended.
struct Ended {
    log: Vec<String>,
    step: Value,
    job: Value,
}

impl Ended {
    /// What the children wrote after `ran `, in their order.
    fn ran(&self) -> Vec<&str> {
        let lines = self.log.iter();
        lines.filter_map(|line| line.strip_prefix("ran ")).collect()
    }

    /// How often the log has the error `text`.
    fn errors(&self, text: &str) -> usize {
        let line = format!("##[error]{text}");
        self.log.iter().filter(|found| **found == line).count()
    }

    fn at(&self, start: &str) -> usize {
        let place = self.log.iter().position(|line| line.starts_with(start));
        place.unwrap_or_else(|| panic!("{start}: {:#?}", self.log))
    }

    /// The outcome of each child in `ids`.
    fn outcomes<'a>(&'a self, ids: &[&str]) -> Vec<&'a str> {
        let outcome = |id: &&str| {
            let start = format!("##[end-action id=comp.{id};outcome=");
            let rest = &self.log[self.at(&start)][start.len()..];
            rest.split(';').next().unwrap()
        };
        ids.iter().map(outcome).collect()
    }
}

fn put_action(root: &Path, name: &str, children: &str) {
    let dir = root.join(WORKSPACE).join(name);
    fs::create_dir_all(&dir).unwrap();
    let manifest = format!("name: Probe\nruns:\n  using: composite\n  steps:\n{children}");
    fs::write(dir.join("action.yml"), manifest).unwrap();
}

fn on_the_host(root: &Path) -> JobSettings {
    let mut settings = settings(root);
    settings.execution_mode = ExecutionPolicy::Auto;
    settings.cwd = root.display().to_string();
    settings.env = vec![("PATH".to_owned(), crate::test_files::shell_path())];
    settings.docker_waits = Waits {
        interrupt: Duration::from_millis(200),
        terminate: Duration::from_millis(200),
        streams: Duration::from_millis(200),
    };
    settings
}

/// Runs a job whose one step is a composite action with `children`; they can
/// use `./nested`, which has the children `nested`.
async fn run(children: &str, nested: &str, end: End) -> Ended {
    let tls = TlsMock::start().await;
    let root = TempDir::new().unwrap();
    let mut body = job_body(&tls);
    for name in [
        "actions_runner_emit_composite_markers",
        "ACTIONS_STEP_DEBUG",
    ] {
        body["variables"][name] = json!({ "value": "true" });
    }
    let mut step = action_step(1, "self", "./local");
    step["contextName"] = json!("comp");
    let mut settings = on_the_host(root.path());
    if let End::Timeout(after) = end {
        step["timeoutInMinutes"] = json!(1);
        settings.step_timeout_unit = after;
    }
    body["steps"] = json!([step]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    put_action(root.path(), "local", children);
    put_action(root.path(), "nested", nested);
    let started = root.path().join(WORKSPACE).join("started");
    match end {
        End::Stop(how) => {
            let ready = async || started.exists();
            run_stopped(&tls, hosting(settings), how, ready).await;
        }
        End::Timeout(_) => {
            run_job(&tls, hosting(settings)).await;
        }
    }
    let records = records(&tls).await;
    let step = records.iter().find(|(name, _)| name == "Run ./local");
    Ended {
        log: job_log(&tls).await,
        step: step.unwrap().1.clone(),
        job: completion(&tls).await.0,
    }
}

const NONE: &str = "    - shell: sh\n      run: exit 0\n";

#[tokio::test(flavor = "current_thread")]
async fn a_cancelled_job_stops_the_running_child_and_runs_the_ones_that_clean_up() {
    let children = r#"    - id: first
      shell: sh
      run: touch "$GITHUB_WORKSPACE/started"; sleep 30
    - id: always
      if: always()
      shell: sh
      run: |
        sleep 0.3
        echo "ran always|${{ job.status }}|${{ github.action_status }}"
    - id: cancelled
      if: cancelled()
      shell: sh
      run: echo ran cancelled
    - id: plain
      shell: sh
      run: echo ran plain
    - id: failed
      if: failure()
      shell: sh
      run: echo ran failed
    - id: nested
      if: cancelled()
      uses: ./nested
"#;
    let nested = "    - if: cancelled()
      shell: sh
      run: echo ran nested
    - shell: sh
      run: echo ran nested plain
";
    let ended = run(children, nested, End::Stop(Stop::Cancel)).await;
    assert_eq!(
        ended.ran(),
        [
            "always|cancelled|cancelled",
            "cancelled",
            "nested",
            // No child of the nested action failed or was stopped.
            "nested plain"
        ],
        "{:#?}",
        ended.log
    );
    assert_eq!(
        ended.outcomes(&["first", "always", "cancelled", "plain", "failed", "nested"]),
        [
            "cancelled",
            "success",
            "success",
            "skipped",
            "skipped",
            "success"
        ]
    );
    // The child that was stopped writes the line, and nothing repeats it.
    assert_eq!(ended.errors(CANCELED), 1, "{:#?}", ended.log);
    let note = "##[debug]Re-evaluate condition on job cancellation for step: ";
    let places = [
        ended.at(&format!("{note}'Run touch ")),
        ended.at(&format!("##[error]{CANCELED}")),
        ended.at("##[end-action id=comp.first;"),
        ended.at("ran always"),
        ended.at(&format!("{note}'Run ./local'.")),
    ];
    assert!(places.is_sorted(), "{places:?}: {:#?}", ended.log);
    assert_eq!(ended.step, json!(CANCELLED));
    assert_eq!(ended.job, "canceled");
}

#[tokio::test(flavor = "current_thread")]
async fn a_cancelled_job_does_not_stop_a_running_child_that_always_runs() {
    let children = r#"    - id: first
      if: always()
      shell: sh
      run: |
        touch "$GITHUB_WORKSPACE/started"
        sleep 0.5
        echo ran first
    - id: plain
      shell: sh
      run: echo ran plain
    - id: cancelled
      if: cancelled()
      shell: sh
      run: echo ran cancelled
"#;
    let ended = run(children, NONE, End::Stop(Stop::Cancel)).await;
    assert_eq!(
        ended.ran(),
        ["first", "plain", "cancelled"],
        "{:#?}",
        ended.log
    );
    assert_eq!(ended.errors(CANCELED), 0);
    assert_eq!(ended.step, json!(SUCCESS));
    assert_eq!(ended.job, "canceled");
}

#[tokio::test(flavor = "current_thread")]
async fn a_shutdown_stops_every_child() {
    let children = r#"    - id: first
      if: always()
      shell: sh
      run: touch "$GITHUB_WORKSPACE/started"; sleep 30
    - id: after
      if: always()
      shell: sh
      run: echo ran after
"#;
    for stop in [Stop::Shutdown, Stop::CancelTimeout] {
        let ended = run(children, NONE, End::Stop(stop)).await;
        assert_eq!(ended.ran(), [""; 0], "{stop:?}");
        assert_eq!(
            ended.outcomes(&["first", "after"]),
            ["cancelled", "skipped"],
            "{stop:?}"
        );
        assert_eq!(ended.errors(CANCELED), 1, "{stop:?}: {:#?}", ended.log);
        assert_eq!(ended.step, json!(CANCELLED), "{stop:?}");
        assert_eq!(ended.job, "canceled", "{stop:?}");
        let start = ended.at("##[start-action display=Run echo ran after;");
        let between = &ended.log[start + 1..ended.at("##[end-action id=comp.after;")];
        let mut expected = vec!["##[debug]Evaluating condition for step: 'Run echo ran after'"];
        if stop == Stop::Shutdown {
            expected.push("##[debug]Skip evaluate condition on runner shutdown.");
        }
        assert_eq!(between, expected, "{stop:?}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_shutdown_cancels_the_job_only_when_a_child_is_left() {
    let sleeps = "    - shell: sh
      run: touch \"$GITHUB_WORKSPACE/started\"; sleep 30
";
    let nested = "    - uses: ./nested\n";
    let both = |first: &str| format!("{first}{NONE}");
    for (children, inside, expected) in [
        (sleeps.to_owned(), NONE.to_owned(), "failed"),
        (both(sleeps), NONE.to_owned(), "canceled"),
        (nested.to_owned(), sleeps.to_owned(), "failed"),
        (both(nested), sleeps.to_owned(), "canceled"),
        (nested.to_owned(), both(sleeps), "canceled"),
    ] {
        let ended = run(&children, &inside, End::Stop(Stop::Shutdown)).await;
        assert_eq!(ended.step, json!(CANCELLED), "{children}{inside}");
        assert_eq!(ended.job, expected, "{children}{inside}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_timeout_of_the_step_fails_its_children_and_cancels_nothing() {
    let children = "    - id: first
      shell: sh
      run: sleep 30
    - id: always
      if: always()
      shell: sh
      run: sleep 1; echo ran always
    - id: nested
      if: always()
      uses: ./nested
    - id: cancelled
      if: cancelled()
      shell: sh
      run: echo ran cancelled
    - id: plain
      shell: sh
      run: echo ran plain
";
    let nested = "    - shell: sh\n      run: sleep 1; echo ran nested\n";
    let ended = run(children, nested, End::Timeout(Duration::from_secs(2))).await;
    // The children share the time of the step: none is left for a later one.
    assert_eq!(ended.ran(), [""; 0], "{:#?}", ended.log);
    assert_eq!(
        ended.outcomes(&["first", "always", "nested", "cancelled", "plain"]),
        ["failure", "failure", "failure", "skipped", "skipped"]
    );
    let mut errors = ended.log.clone();
    errors.retain(|line| line.starts_with("##[error]"));
    assert_eq!(errors, vec![format!("##[error]{TIMED_OUT}"); 3]);
    assert_eq!(ended.step, json!(FAILURE));
    assert_eq!(ended.job, "failed");
}
