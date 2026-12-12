use std::fs;
use std::path::PathBuf;

use openrunner_testkit::TlsMock;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{
    COMPLETE_JOB, FAILURE, INITIALIZE, SKIPPED, STOP, SUCCESS, complete_body, job_log, logged, step,
};
use crate::config::ResourceLimits;
use crate::listener::tests::{hosting, requests};
use crate::setup::JobSettings;
use crate::setup::tests::{blobs, job_body, records, run_job, serving, with_docker};

const CONTAINER_FAKE_DOCKER: &str = r#"#!/bin/sh
dir='DIR'
temp='TEMP'
printf '%s\n' "$*" >> "$dir/calls"
if [ "$1" = "--config" ]; then
  cfg="$2"
  shift 2
  if [ "$1" = "login" ]; then
    pw=$(/bin/cat)
    printf '%s\n' "$pw" > "$dir/login_stdin"
    printf 'pw=%s\n' "$pw"
    exit 0
  fi
fi
case "$1" in
  version)
    printf "'1.45'\n"
    exit 0
    ;;
  ps)
    case "$*" in
      *"status=running"*)
        if [ -f "$dir/svc_started" ]; then printf 'svc-ctr-id Up 1s\n'; else printf 'job-ctr-id Up 1s\n'; fi
        ;;
    esac
    exit 0
    ;;
  network|pull|start|rm|logs)
    exit 0
    ;;
  create)
    case "$*" in
      *"--network-alias"*)
        : > "$dir/svc_started"
        printf 'svc-ctr-id\n'
        ;;
      *)
        printf 'job-ctr-id\n'
        ;;
    esac
    exit 0
    ;;
  port)
    printf '6379/tcp -> 0.0.0.0:32768\n'
    printf '6379/tcp -> [::]:32768\n'
    exit 0
    ;;
  inspect)
    case "$*" in
      *"Config.Healthcheck"*)
        if [ -f "$dir/unhealthy" ]; then printf 'unhealthy\n'; else printf 'healthy\n'; fi
        ;;
      *)
        printf 'PATH=/usr/local/bin:/usr/bin:/bin\n'
        ;;
    esac
    exit 0
    ;;
  exec)
    case "$*" in
      *"command -v bash"*) printf '/usr/bin/bash\n' ;;
      *"/lib/ld-musl-"*) printf 'glibc\n' ;;
      *)
        printf '%s\n' "$*" >> "$dir/exec_calls"
        for f in "$temp"/*.sh; do
          if [ -f "$f" ]; then /bin/cat "$f" >> "$dir/script_bodies"; fi
        done
        ;;
    esac
    exit 0
    ;;
esac
exit 0
"#;

fn install_container_fake(root: &TempDir) -> (JobSettings, PathBuf) {
    let settings = with_docker(root.path());
    let dir = root.path().join("cfake");
    let temp = settings.work.join("runner/_temp");
    assert!(fs::create_dir_all(&dir).is_ok());
    assert!(fs::write(dir.join("calls"), "").is_ok());
    let script = CONTAINER_FAKE_DOCKER
        .replace("DIR", &dir.display().to_string())
        .replace("TEMP", &temp.display().to_string());
    assert!(fs::write(root.path().join("bin/docker"), script).is_ok());
    (settings, dir)
}

fn echo_step(value: &Value) -> Value {
    json!({
        "id": "00000000-0000-0000-0000-000000000010",
        "type": "action",
        "contextName": "check",
        "name": "check",
        "displayNameToken": { "type": 0, "lit": "check" },
        "condition": "success()",
        "reference": { "type": "script" },
        "inputs": {
            "type": 2,
            "map": [{ "Key": { "type": 0, "lit": "script" }, "Value": value }]
        }
    })
}

fn job_container_token() -> Value {
    json!({
        "type": 2,
        "map": [
            { "Key": { "type": 0, "lit": "image" }, "Value": { "type": 0, "lit": "node:22-alpine" } },
            { "Key": { "type": 0, "lit": "options" }, "Value": { "type": 0, "lit": "--cpus 1" } },
            { "Key": { "type": 0, "lit": "env" }, "Value": { "type": 2, "map": [
                { "Key": { "type": 0, "lit": "CI" }, "Value": { "type": 0, "lit": "false" } },
                { "Key": { "type": 0, "lit": "APP" }, "Value": { "type": 0, "lit": "demo" } }
            ] } },
            { "Key": { "type": 0, "lit": "ports" }, "Value": { "type": 1, "seq": [{ "type": 0, "lit": "8080:80" }] } },
            { "Key": { "type": 0, "lit": "volumes" }, "Value": { "type": 1, "seq": [{ "type": 0, "lit": "/tmp/cache:/cache:ro" }] } }
        ]
    })
}

fn service_containers_token() -> Value {
    json!({
        "type": 2,
        "map": [
            {
                "Key": { "type": 0, "lit": "redis" },
                "Value": {
                    "type": 2,
                    "map": [
                        { "Key": { "type": 0, "lit": "image" }, "Value": { "type": 0, "lit": "docker://redis:7-alpine" } },
                        { "Key": { "type": 0, "lit": "ports" }, "Value": { "type": 1, "seq": [{ "type": 0, "lit": "6379/tcp" }] } },
                        { "Key": { "type": 0, "lit": "options" }, "Value": { "type": 0, "lit": "--health-cmd redis-cli" } }
                    ]
                }
            },
            {
                "Key": { "type": 0, "lit": "blank" },
                "Value": {
                    "type": 2,
                    "map": [{ "Key": { "type": 0, "lit": "image" }, "Value": { "type": 0, "lit": "" } }]
                }
            }
        ]
    })
}

#[tokio::test(flavor = "current_thread")]
async fn container_options_services_limits_and_job_context_end_to_end() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["jobContainer"] = job_container_token();
    body["jobServiceContainers"] = service_containers_token();
    body["steps"] = json!([echo_step(&json!({
        "type": 3,
        "expr": "format('echo \"{0}|{1}\"', job.container.id, job.services.redis.ports['6379'])"
    }))]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;

    let Ok(root) = TempDir::new() else {
        panic!("temp dir");
    };
    let (mut settings, dir) = install_container_fake(&root);
    settings.registration_limits.insert(
        "runner".to_owned(),
        ResourceLimits {
            cpus: Some("2".to_owned()),
            memory: Some("2g".to_owned()),
        },
    );
    run_job(&tls, hosting(settings)).await;

    let calls = logged(&dir, "calls");
    let job_create = calls
        .iter()
        .find(|c| c.starts_with("create ") && c.contains("node:22-alpine"));
    let Some(job_create) = job_create else {
        panic!("missing job create: {calls:?}");
    };
    assert!(
        job_create.contains("-p 8080:80 --cpus 1 --cpus 2 --memory 2g"),
        "{job_create}"
    );
    assert!(
        job_create.contains("-v /tmp/cache:/cache:ro"),
        "{job_create}"
    );
    assert!(!job_create.contains("-e CI=true"), "{job_create}");

    let svc_create = calls
        .iter()
        .find(|c| c.starts_with("create ") && c.contains("redis:7-alpine"));
    let Some(svc_create) = svc_create else {
        panic!("missing redis create: {calls:?}");
    };
    assert!(
        svc_create.contains(
            "--network-alias redis -p 6379/tcp --health-cmd redis-cli --cpus 2 --memory 2g"
        ),
        "{svc_create}"
    );
    assert!(calls.iter().any(|c| c == "port svc-ctr-id"), "{calls:?}");
    assert!(
        calls.iter().any(|c| c == "logs --details svc-ctr-id"),
        "{calls:?}"
    );

    let log = job_log(&tls).await;
    assert!(
        log.contains(&"The service 'blank' will not be started because the container definition has an empty image.".to_owned()),
        "{log:?}"
    );
    assert!(
        log.contains(&"redis service is healthy.".to_owned()),
        "{log:?}"
    );
    let bodies = logged(&dir, "script_bodies");
    assert!(
        bodies.iter().any(|line| line.contains("job-ctr-id|32768")),
        "{bodies:?}"
    );
    assert_eq!(
        records(&tls).await,
        [
            step("Set up job", SUCCESS),
            step(INITIALIZE, SUCCESS),
            step("check", SUCCESS),
            step(STOP, SUCCESS),
            step(COMPLETE_JOB, SUCCESS),
        ]
    );
}

#[tokio::test(flavor = "current_thread")]
async fn registry_credentials_login_masks_password_and_cleans_config_dir() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["jobContainer"] = json!({
        "type": 2,
        "map": [
            { "Key": { "type": 0, "lit": "image" }, "Value": { "type": 0, "lit": "ghcr.io/org/priv:1" } },
            {
                "Key": { "type": 0, "lit": "credentials" },
                "Value": {
                    "type": 2,
                    "map": [
                        { "Key": { "type": 0, "lit": "username" }, "Value": { "type": 0, "lit": "octo" } },
                        { "Key": { "type": 0, "lit": "password" }, "Value": { "type": 0, "lit": "demo-reg-secret-99" } }
                    ]
                }
            }
        ]
    });
    body["steps"] = json!([echo_step(&json!({ "type": 0, "lit": "true" }))]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;

    let Ok(root) = TempDir::new() else {
        panic!("temp dir");
    };
    let (settings, dir) = install_container_fake(&root);
    let temp_dir = settings.work.join("runner/_temp");
    run_job(&tls, hosting(settings)).await;

    let calls = logged(&dir, "calls");
    assert!(
        calls
            .iter()
            .any(|c| c.contains(" login ghcr.io -u octo --password-stdin")),
        "{calls:?}"
    );
    assert_eq!(
        logged(&dir, "login_stdin"),
        vec!["demo-reg-secret-99".to_owned()]
    );
    let leftover = fs::read_dir(&temp_dir).map_or(0, |entries| {
        entries
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".docker_"))
            .count()
    });
    assert_eq!(leftover, 0);

    let log = job_log(&tls).await;
    assert!(log.iter().any(|line| line.contains("pw=***")), "{log:?}");
    assert!(
        !log.iter().any(|line| line.contains("demo-reg-secret-99")),
        "{log:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn unhealthy_service_fails_initialize_stops_containers_and_fails_job() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["jobServiceContainers"] = service_containers_token();
    body["steps"] = json!([echo_step(&json!({ "type": 0, "lit": "true" }))]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;

    let Ok(root) = TempDir::new() else {
        panic!("temp dir");
    };
    let (settings, dir) = install_container_fake(&root);
    assert!(fs::write(dir.join("unhealthy"), "1").is_ok());
    run_job(&tls, hosting(settings)).await;

    let calls = logged(&dir, "calls");
    assert_eq!(
        calls
            .iter()
            .filter(|c| *c == "logs --details svc-ctr-id")
            .count(),
        1,
        "logs printed once on failure, not duplicated on stop: {calls:?}"
    );
    assert!(
        calls.iter().any(|c| c == "rm --force svc-ctr-id"),
        "{calls:?}"
    );

    let log = job_log(&tls).await;
    assert!(
        log.contains(&"##[error]Failed to initialize container redis:7-alpine".to_owned()),
        "{log:?}"
    );
    assert_eq!(
        records(&tls).await,
        [
            step("Set up job", SUCCESS),
            step(INITIALIZE, FAILURE),
            step("check", SKIPPED),
            step(STOP, SUCCESS),
            step(COMPLETE_JOB, SUCCESS),
        ]
    );
    let completes = requests(&tls, "POST", "/job/completejob").await;
    assert_eq!(complete_body(&completes[0].body)["conclusion"], "failed");
}
