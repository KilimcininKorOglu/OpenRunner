use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use openrunner_protocol::http::upgrade_builder;
use openrunner_testkit::{TlsMock, WsAnswer, WsServer};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{
    COMPLETE_JOB, FAILURE, INITIALIZE, SKIPPED, STOP, SUCCESS, complete_body, job_log, sh_step,
    step,
};
use crate::config::ExecutionPolicy;
use crate::listener::tests::{hosting, requests};
use crate::setup::JobSettings;
use crate::setup::tests::{blobs, job_body, records, run_job, serving, settings, with_docker};

// The service log keeps the level error for what is given up; a message
// that is sent again is a warning.
#[tokio::test(flavor = "current_thread")]
async fn a_live_feed_that_the_server_closes_during_a_job_is_a_warning() {
    let tls = TlsMock::start().await;
    let server = WsServer::start(WsAnswer::Upgrade, Some(1)).await;
    let mut body = job_body(&tls);
    let endpoint = &mut body["resources"]["endpoints"][0];
    endpoint["data"] = json!({ "FeedStreamUrl": server.url("/ingest.sock") });
    let script = "echo before; sleep 1; echo after";
    body["steps"] = json!([sh_step("01", "talk", "success()", script)]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let root = TempDir::new().unwrap();
    let mut jobs = settings(root.path());
    jobs.execution_mode = ExecutionPolicy::Auto;
    jobs.cwd = root.path().display().to_string();
    jobs.env = vec![("PATH".to_owned(), crate::test_files::shell_path())];
    jobs.feed_client = server.trusting(upgrade_builder()).build().unwrap();
    let lines = run_job(&tls, hosting(jobs)).await;
    assert!(
        lines.has("warning: A job log queue call failed: the live feed server closed the socket")
    );
    assert_eq!(lines.count("error: "), 0);
    let sent: Vec<u8> = server
        .connections()
        .into_iter()
        .flatten()
        .flat_map(|frame| frame.payload)
        .collect();
    assert!(String::from_utf8_lossy(&sent).contains("\"after\""));
}

const TIMEOUT_FAKE_DOCKER: &str = r#"#!/bin/sh
dir='DIR'
temp='TEMP'
printf '%s\n' "$*" >> "$dir/calls"
case "$1" in
  version)
    printf "'1.45'\n"
    ;;
  ps)
    case "$*" in
      *"status=running"*) printf 'job-ctr-id Up 1s\n' ;;
    esac
    ;;
  create)
    printf 'job-ctr-id\n'
    ;;
  inspect)
    printf 'PATH=/usr/local/bin:/usr/bin:/bin\n'
    ;;
  exec)
    case "$*" in
      *"command -v bash"*) printf '/usr/bin/bash\n' ;;
      *"/lib/ld-musl-"*) printf 'glibc\n' ;;
      *)
        for arg in "$@"; do last="$arg"; done
        script_file="$temp/${last##*/}"
        if [ -f "$script_file" ] && /usr/bin/grep -q openrunner_hang "$script_file"; then
          /bin/sleep 2
        fi
        ;;
    esac
    ;;
esac
exit 0
"#;

fn install_timeout_fake(root: &TempDir) -> (JobSettings, PathBuf) {
    let mut settings = with_docker(root.path());
    settings.step_timeout_unit = Duration::from_millis(60);
    settings.docker_waits = openrunner_worker::process::Waits {
        interrupt: Duration::from_millis(30),
        terminate: Duration::from_millis(30),
        streams: Duration::from_millis(30),
    };
    let dir = root.path().join("tfake");
    let temp = settings.work.join("runner/_temp");
    assert!(fs::create_dir_all(&dir).is_ok());
    assert!(fs::write(dir.join("calls"), "").is_ok());
    let script = TIMEOUT_FAKE_DOCKER
        .replace("DIR", &dir.display().to_string())
        .replace("TEMP", &temp.display().to_string());
    assert!(fs::write(root.path().join("bin/docker"), script).is_ok());
    (settings, dir)
}

fn timeout_script_step(id_suffix: &str, name: &str, condition: &str, script: &str) -> Value {
    json!({
        "id": format!("00000000-0000-0000-0000-0000000000{id_suffix}"),
        "type": "action",
        "contextName": name,
        "name": name,
        "displayNameToken": { "type": 0, "lit": name },
        "condition": condition,
        "reference": { "type": "script" },
        "inputs": {
            "type": 2,
            "map": [{ "Key": { "type": 0, "lit": "script" }, "Value": { "type": 0, "lit": script } }]
        }
    })
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn step_timeout_minutes_fails_step_and_runs_failure_not_cancelled() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    let mut timed = timeout_script_step("10", "s1", "success()", "openrunner_hang");
    timed["timeoutInMinutes"] = json!(1);
    body["steps"] = json!([
        timed,
        timeout_script_step("11", "on_fail", "failure()", "true"),
        timeout_script_step("12", "on_cancel", "cancelled()", "true"),
        timeout_script_step("13", "on_always", "always()", "true"),
    ]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;

    let Ok(root) = TempDir::new() else {
        panic!("temp dir");
    };
    let (settings, _) = install_timeout_fake(&root);
    run_job(&tls, hosting(settings)).await;

    assert_eq!(
        records(&tls).await,
        [
            step("Set up job", SUCCESS),
            step(INITIALIZE, SUCCESS),
            step("s1", FAILURE),
            step("on_fail", SUCCESS),
            step("on_cancel", SKIPPED),
            step("on_always", SUCCESS),
            step(STOP, SUCCESS),
            step(COMPLETE_JOB, SUCCESS),
        ]
    );
    let log = job_log(&tls).await;
    assert!(
        log.contains(&"##[error]The action 's1' has timed out after 1 minutes.".to_owned()),
        "{log:?}"
    );
    let completes = requests(&tls, "POST", "/job/completejob").await;
    assert_eq!(complete_body(&completes[0].body)["conclusion"], "failed");
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn step_timeout_minutes_respects_continue_on_error_and_invalid_timeout_logs_error() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    let mut continued = timeout_script_step("20", "slow", "success()", "openrunner_hang");
    continued["timeoutInMinutes"] = json!({ "type": 3, "expr": "fromJSON('1')" });
    continued["continueOnError"] = json!(true);
    let mut bad_timeout = json!({
        "id": "00000000-0000-0000-0000-000000000021",
        "type": "action",
        "contextName": "check",
        "name": "check",
        "displayNameToken": { "type": 0, "lit": "check" },
        "condition": "success()",
        "reference": { "type": "script" },
        "inputs": {
            "type": 2,
            "map": [{
                "Key": { "type": 0, "lit": "script" },
                "Value": { "type": 3, "expr": "format('outcome={0}', steps.slow.outcome)" }
            }]
        }
    });
    bad_timeout["timeoutInMinutes"] = json!("not-a-number");
    body["steps"] = json!([continued, bad_timeout]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;

    let Ok(root) = TempDir::new() else {
        panic!("temp dir");
    };
    let (settings, _) = install_timeout_fake(&root);
    run_job(&tls, hosting(settings)).await;

    assert_eq!(
        records(&tls).await,
        [
            step("Set up job", SUCCESS),
            step(INITIALIZE, SUCCESS),
            step("slow", SUCCESS),
            step("check", SUCCESS),
            step(STOP, SUCCESS),
            step(COMPLETE_JOB, SUCCESS),
        ]
    );
    let log = job_log(&tls).await;
    assert!(
        log.contains(&"##[error]The action 'slow' has timed out after 1 minutes.".to_owned()),
        "{log:?}"
    );
    assert!(
        log.contains(
            &"##[error]An error occurred when attempting to determine the step timeout.".to_owned()
        ),
        "{log:?}"
    );
    assert!(
        log.iter().any(|line| line.contains("outcome=failure")),
        "{log:?}"
    );
    let completes = requests(&tls, "POST", "/job/completejob").await;
    assert_eq!(complete_body(&completes[0].body)["conclusion"], "succeeded");
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn action_step_timeout_minutes_fails_hanging_container_action() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["steps"] = json!([{
        "id": "00000000-0000-0000-0000-000000000030",
        "type": "action",
        "contextName": "act",
        "name": "act",
        "displayNameToken": { "type": 0, "lit": "act" },
        "condition": "success()",
        "timeoutInMinutes": 1,
        "reference": { "type": "containerRegistry", "image": "alpine:3.21" },
        "inputs": { "type": 2, "map": [] }
    }]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;

    let Ok(root) = TempDir::new() else {
        panic!("temp dir");
    };
    let mut script = TIMEOUT_FAKE_DOCKER.replace(
        "  exec)",
        "  run)\n    case \"$*\" in *\"--name\"*) /bin/sleep 2 ;; esac\n    ;;\n  exec)",
    );
    let (settings, dir) = install_timeout_fake(&root);
    let temp = settings.work.join("runner/_temp");
    script = script
        .replace("DIR", &dir.display().to_string())
        .replace("TEMP", &temp.display().to_string());
    assert!(fs::write(root.path().join("bin/docker"), script).is_ok());
    run_job(&tls, hosting(settings)).await;

    assert_eq!(
        records(&tls).await,
        [
            step("Set up job", SUCCESS),
            step(INITIALIZE, SUCCESS),
            step("act", FAILURE),
            step(STOP, SUCCESS),
            step(COMPLETE_JOB, SUCCESS),
        ]
    );
    let log = job_log(&tls).await;
    assert!(
        log.contains(&"##[error]The action 'act' has timed out after 1 minutes.".to_owned()),
        "{log:?}"
    );
    let completes = requests(&tls, "POST", "/job/completejob").await;
    assert_eq!(complete_body(&completes[0].body)["conclusion"], "failed");
}
