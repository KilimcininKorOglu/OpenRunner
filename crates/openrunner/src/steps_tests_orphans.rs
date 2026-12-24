//! What becomes of the processes that a job on the host leaves running. They
//! are this test program itself, because the environment of a program of the
//! system cannot be read on macOS.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use openrunner_testkit::TlsMock;
use openrunner_worker::orphans::VARIABLE;
use openrunner_worker::process::Waits;
use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process, test_kill_process};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::self_repository_tests::{WORKSPACE, step as action_step};
use super::{completion, job_log, run_stopped, script_step};
use crate::config::ExecutionPolicy;
use crate::job::Stop;
use crate::listener::tests::hosting;
use crate::setup::JobSettings;
use crate::setup::tests::{blobs, job_body, run_job, serving, settings};
use crate::steps::HOOK_JOB_STARTED;

use std::collections::BTreeMap;

const CLEANING: &str = "Cleaning up orphan processes";
const INHERITED: &str = "id-of-the-service";

/// Keeps a process of the tests below running; it is no test of its own.
#[test]
#[ignore = "the jobs of the other tests start it as a process"]
fn keeper() {
    std::thread::sleep(Duration::from_secs(60));
}

/// The directory of a job and of the files with the ids of its processes.
struct Place(TempDir);

impl Place {
    fn new() -> Self {
        Self(TempDir::new().unwrap())
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.path().join(format!("{name}.pid"))
    }

    /// A shell command that leaves a process running and writes its id.
    fn leave(&self, name: &str) -> String {
        format!(
            "'{}' --ignored --exact steps::tests::orphan_tests::keeper > /dev/null 2>&1 & echo $! > '{}'",
            std::env::current_exe().unwrap().display(),
            self.file(name).display(),
        )
    }

    fn pid(&self, name: &str) -> Pid {
        let text = fs::read_to_string(self.file(name)).unwrap();
        Pid::from_raw(text.trim().parse().unwrap()).unwrap()
    }

    fn runs(&self, name: &str) -> bool {
        test_kill_process(self.pid(name)).is_ok()
    }

    /// Whether the process ends within ten seconds.
    async fn ends(&self, name: &str) -> bool {
        for _ in 0..1000 {
            if !self.runs(name) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        false
    }

    /// The line about the end of the process.
    fn line(&self, name: &str) -> String {
        let program = std::env::current_exe().unwrap();
        let program = program.file_name().unwrap().to_str().unwrap();
        // macOS keeps 15 bytes of a name.
        let program = if cfg!(target_os = "macos") {
            &program[..15]
        } else {
            program
        };
        let pid = self.pid(name).as_raw_nonzero();
        format!("Terminate orphan process: pid ({pid}) ({program})")
    }

    fn settings(&self) -> JobSettings {
        let root = self.0.path();
        let mut settings = settings(root);
        settings.execution_mode = ExecutionPolicy::Auto;
        settings.cwd = root.display().to_string();
        settings.env = vec![
            ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
            (VARIABLE.to_owned(), INHERITED.to_owned()),
        ];
        settings.docker_waits = Waits {
            interrupt: Duration::from_millis(200),
            terminate: Duration::from_millis(200),
            streams: Duration::from_millis(200),
        };
        settings
    }
}

impl Drop for Place {
    /// Ends what a job left, so a failed test leaves no process.
    fn drop(&mut self) {
        for file in fs::read_dir(self.0.path()).unwrap() {
            let file = file.unwrap().path();
            if let Some(name) = file.file_stem().filter(|_| is_pid(&file)) {
                let ended = kill_process(self.pid(name.to_str().unwrap()), Signal::KILL);
                // The process of most files ended already.
                assert!(matches!(ended, Ok(()) | Err(Errno::SRCH)), "{ended:?}");
            }
        }
    }
}

fn is_pid(file: &Path) -> bool {
    file.extension().is_some_and(|extension| extension == "pid")
}

async fn serve(tls: &TlsMock, steps: &[Value], variables: &[(&str, &str)]) {
    let mut body = job_body(tls);
    for (name, value) in variables {
        body["variables"][name] = json!({ "value": value });
    }
    body["steps"] = json!(steps);
    serving(tls, &body).await;
    blobs(tls, 201).await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_value_of_the_workflow_wins_over_the_one_of_the_registration() {
    let tls = TlsMock::start().await;
    let place = Place::new();
    let mut step = script_step("01", "show", "success()", "echo \"got $SHARED $OWN\"");
    step["environment"] = json!({
        "type": 2,
        "map": [{ "Key": { "type": 0, "lit": "SHARED" }, "Value": { "type": 0, "lit": "workflow" } }]
    });
    serve(&tls, &[step], &[]).await;
    let mut settings = place.settings();
    let own = [("SHARED", "registration"), ("OWN", "own")];
    let own = own.map(|(name, value)| (name.to_owned(), value.to_owned()));
    settings.registration_extra_env = BTreeMap::from([("runner".to_owned(), BTreeMap::from(own))]);
    run_job(&tls, hosting(settings)).await;
    let log = job_log(&tls).await;
    assert!(
        log.iter().any(|line| line.contains("got workflow own")),
        "{log:#?}"
    );
}

/// A registration cannot turn the clean-up off with its own variables.
#[tokio::test(flavor = "current_thread")]
async fn the_variables_of_a_registration_do_not_release_the_processes() {
    for value in ["", "chosen"] {
        let tls = TlsMock::start().await;
        let place = Place::new();
        let script = format!("{}\necho \"id $RUNNER_TRACKING_ID\"", place.leave("step"));
        let steps = [script_step("01", "leave", "success()", &script)];
        serve(&tls, &steps, &[]).await;
        let mut settings = place.settings();
        let own = BTreeMap::from([(VARIABLE.to_owned(), value.to_owned())]);
        settings.registration_extra_env = BTreeMap::from([("runner".to_owned(), own)]);
        run_job(&tls, hosting(settings)).await;
        let log = job_log(&tls).await;
        assert!(place.ends("step").await, "{log:#?}");
        assert!(
            log.iter().any(|line| line.contains("id github_")),
            "{log:#?}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_processes_a_job_left_end_with_it_and_the_released_one_stays() {
    let tls = TlsMock::start().await;
    let place = Place::new();
    let root = place.0.path();
    let script = format!(
        "{}\n{VARIABLE}= {}\necho \"id $RUNNER_TRACKING_ID\"",
        place.leave("step"),
        place.leave("released"),
    );
    let steps = [
        script_step("01", "leave", "success()", &script),
        action_step(2, "self", "./local"),
    ];
    serve(&tls, &steps, &[("ACTIONS_STEP_DEBUG", "true")]).await;
    let local = root.join(WORKSPACE).join("local");
    fs::create_dir_all(&local).unwrap();
    let child = place.leave("child");
    let manifest = format!(
        "name: Probe\nruns:\n  using: composite\n  steps:\n    - shell: sh\n      run: |\n        {child}\n"
    );
    fs::write(local.join("action.yml"), manifest).unwrap();
    let hook = root.join("hook.sh");
    fs::write(&hook, place.leave("hook")).unwrap();
    let mut settings = place.settings();
    let hook = hook.display().to_string();
    settings.env.push((HOOK_JOB_STARTED.to_owned(), hook));
    run_job(&tls, hosting(settings)).await;

    let log = job_log(&tls).await;
    assert_eq!(completion(&tls).await.0, "succeeded", "{log:#?}");
    for name in ["hook", "step", "child"] {
        assert!(place.ends(name).await, "{name} runs: {log:#?}");
        assert!(log.contains(&place.line(name)), "{name}: {log:#?}");
    }
    assert!(place.runs("released"), "{log:#?}");
    assert!(!log.contains(&place.line("released")), "{log:#?}");
    let at = |text: &str| log.iter().position(|line| line == text).unwrap();
    assert!(at("##[debug]Starting: Complete job") < at(CLEANING));
    assert!(at(CLEANING) < at(&place.line("step")));
    at("##[debug]Collect running processes for tracking orphan processes.");

    // The id is of this job only, and no other line shows it.
    let id = log
        .iter()
        .find_map(|line| line.strip_prefix("id "))
        .unwrap();
    let guid = id.strip_prefix("github_").unwrap();
    assert_eq!(guid.len(), 36, "{id}");
    assert_eq!(log.iter().filter(|line| line.contains(guid)).count(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn a_cancelled_job_leaves_no_process() {
    let tls = TlsMock::start().await;
    let place = Place::new();
    let script = format!("{}\nsleep 30", place.leave("step"));
    serve(
        &tls,
        &[script_step("01", "leave", "success()", &script)],
        &[],
    )
    .await;
    let left = place.file("step");
    let ready = async || fs::read_to_string(&left).is_ok_and(|pid| pid.ends_with('\n'));
    run_stopped(&tls, hosting(place.settings()), Stop::Cancel, ready).await;

    let log = job_log(&tls).await;
    assert_eq!(completion(&tls).await.0, "canceled", "{log:#?}");
    assert!(place.ends("step").await, "{log:#?}");
    assert!(log.contains(&place.line("step")), "{log:#?}");
}

#[tokio::test(flavor = "current_thread")]
async fn a_job_that_lost_its_log_leaves_no_process() {
    let tls = TlsMock::start().await;
    let place = Place::new();
    let settings = place.settings();
    let script = format!(
        "{}\nrm -r '{}'",
        place.leave("step"),
        settings.pages.display(),
    );
    let steps = [
        script_step("01", "leave", "success()", &script),
        script_step("02", "next", "success()", "true"),
    ];
    serve(&tls, &steps, &[]).await;
    let lines = run_job(&tls, hosting(settings)).await;

    assert!(lines.has("the log could not be written"));
    assert!(place.ends("step").await);
}

#[tokio::test(flavor = "current_thread")]
async fn only_a_false_job_variable_turns_the_clean_up_off() {
    for (value, cleans) in [(" False ", false), ("0", true)] {
        let tls = TlsMock::start().await;
        let place = Place::new();
        let script = format!("{}\necho \"id $RUNNER_TRACKING_ID\"", place.leave("step"));
        serve(
            &tls,
            &[script_step("01", "leave", "success()", &script)],
            &[("process.clean", value)],
        )
        .await;
        run_job(&tls, hosting(place.settings())).await;

        let log = job_log(&tls).await;
        assert_eq!(log.contains(&CLEANING.to_owned()), cleans, "{log:#?}");
        assert_eq!(log.contains(&place.line("step")), cleans, "{log:#?}");
        assert_eq!(log.contains(&format!("id {INHERITED}")), !cleans);
        if cleans {
            assert!(place.ends("step").await, "{log:#?}");
        } else {
            assert!(place.runs("step"), "{log:#?}");
        }
    }
}
