use openrunner_protocol::job_message::{ContextData, JobMessageError, Token, parse};
use serde_json::{Value, json};

use crate::{Contexts, Functions, TemplateError, Templates};

fn fixture_body(raw: &str) -> openrunner_protocol::job_message::JobBody {
    let Ok(val): Result<Value, _> = serde_json::from_str(raw) else {
        panic!("invalid fixture json");
    };
    let text = val["response"]["body"].to_string();
    let Ok(body): Result<_, JobMessageError> = parse(&text) else {
        panic!("parse recorded job message");
    };
    body
}

fn container_token(val: &Value) -> Token {
    let msg = json!({
        "steps": [{
            "type": "action",
            "id": "8f4e3a52-1c7d-4b6e-9a01-2b3c4d5e6f70",
            "condition": "success()",
            "reference": { "type": "script" }
        }],
        "jobContainer": val
    });
    let Ok(body) = parse(&msg.to_string()) else {
        panic!("parse container token");
    };
    let Some(tok) = body.job_container else {
        panic!("missing job_container");
    };
    tok
}

fn services_token(val: &Value) -> Token {
    let msg = json!({
        "steps": [{
            "type": "action",
            "id": "8f4e3a52-1c7d-4b6e-9a01-2b3c4d5e6f70",
            "condition": "success()",
            "reference": { "type": "script" }
        }],
        "jobServiceContainers": val
    });
    let Ok(body) = parse(&msg.to_string()) else {
        panic!("parse services token");
    };
    let Some(tok) = body.service_containers else {
        panic!("missing service_containers");
    };
    tok
}

#[test]
fn job_container_evaluates_string_mapping_docker_prefix_and_empty_image() {
    let files = vec!["wf.yml".to_owned()];
    let raw_ctx = [(
        "github",
        Some(ContextData::Dictionary(vec![(
            "ref_name".to_owned(),
            Some(ContextData::String("main".to_owned())),
        )])),
    )];
    let contexts = Contexts::new(raw_ctx.iter().map(|(k, v)| (*k, v.as_ref())));
    let t = Templates::new(&files, &contexts, Functions::Job);

    let bare_tok = container_token(&json!("docker://node:20-bookworm"));
    let Ok(Some(spec)) = t.job_container(Some(&bare_tok)) else {
        panic!("expected docker:// container string to evaluate");
    };
    assert_eq!(spec.image, "node:20-bookworm");

    let empty_tok = container_token(&json!(""));
    let Ok(None) = t.job_container(Some(&empty_tok)) else {
        panic!("empty string container should return None");
    };

    let map_tok = container_token(&json!({
        "type": 2,
        "map": [
            { "Key": { "type": 0, "lit": "image" }, "Value": { "type": 0, "lit": "docker://ubuntu:24.04" } },
            { "Key": { "type": 0, "lit": "options" }, "Value": { "type": 0, "lit": "--cpus 1" } },
            { "Key": { "type": 0, "lit": "ports" }, "Value": { "type": 1, "seq": [{ "type": 0, "lit": "8080:80" }] } },
            { "Key": { "type": 0, "lit": "volumes" }, "Value": { "type": 1, "seq": [{ "type": 0, "lit": "/tmp/a:/tmp/b:ro" }] } },
            { "Key": { "type": 0, "lit": "env" }, "Value": { "type": 2, "map": [{ "Key": { "type": 0, "lit": "BRANCH" }, "Value": { "type": 3, "expr": "github.ref_name" } }] } },
            { "Key": { "type": 0, "lit": "credentials" }, "Value": { "type": 2, "map": [
                { "Key": { "type": 0, "lit": "username" }, "Value": { "type": 0, "lit": "octo" } },
                { "Key": { "type": 0, "lit": "password" }, "Value": { "type": 0, "lit": "s3cr3t" } }
            ] } }
        ]
    }));
    let Ok(Some(full)) = t.job_container(Some(&map_tok)) else {
        panic!("expected mapping container to evaluate");
    };
    assert_eq!(full.image, "ubuntu:24.04");
    assert_eq!(full.options, "--cpus 1");
    assert_eq!(full.ports, vec!["8080:80"]);
    assert_eq!(full.volumes, vec!["/tmp/a:/tmp/b:ro"]);
    assert_eq!(full.env, vec![("BRANCH".to_owned(), "main".to_owned())]);
    let dbg = format!("{:?}", full.credentials);
    assert!(!dbg.contains("s3cr3t"), "password leaked in Debug: {dbg}");
}

#[test]
fn job_container_refuses_entrypoint_and_service_gates_command() {
    let files = vec!["wf.yml".to_owned()];
    let empty_ctx: [(&str, Option<&ContextData>); 0] = [];
    let contexts = Contexts::new(empty_ctx);
    let t = Templates::new(&files, &contexts, Functions::Job);

    let bad_job = container_token(&json!({
        "type": 2,
        "map": [
            { "Key": { "type": 0, "lit": "image" }, "Value": { "type": 0, "lit": "ubuntu:24.04" } },
            { "Key": { "type": 0, "lit": "entrypoint" }, "Value": { "type": 0, "lit": "/bin/sh" } }
        ]
    }));
    assert!(matches!(
        t.job_container(Some(&bad_job)),
        Err(TemplateError::Invalid(_))
    ));

    let empty_cred = container_token(&json!({
        "type": 2,
        "map": [
            { "Key": { "type": 0, "lit": "image" }, "Value": { "type": 0, "lit": "ubuntu:24.04" } },
            { "Key": { "type": 0, "lit": "credentials" }, "Value": { "type": 2, "map": [
                { "Key": { "type": 0, "lit": "username" }, "Value": { "type": 0, "lit": "" } },
                { "Key": { "type": 0, "lit": "password" }, "Value": { "type": 0, "lit": "pw" } }
            ] } }
        ]
    }));
    assert!(matches!(
        t.job_container(Some(&empty_cred)),
        Err(TemplateError::Invalid(_))
    ));

    let svc_with_cmd = services_token(&json!({
        "type": 2,
        "map": [{
            "Key": { "type": 0, "lit": "redis" },
            "Value": {
                "type": 2,
                "map": [
                    { "Key": { "type": 0, "lit": "image" }, "Value": { "type": 0, "lit": "redis:7-alpine" } },
                    { "Key": { "type": 0, "lit": "entrypoint" }, "Value": { "type": 0, "lit": "docker-entrypoint.sh" } },
                    { "Key": { "type": 0, "lit": "command" }, "Value": { "type": 0, "lit": "--save 60 1" } }
                ]
            }
        }, {
            "Key": { "type": 0, "lit": "empty" },
            "Value": { "type": 0, "lit": "" }
        }]
    }));
    assert!(matches!(
        t.job_service_containers(Some(&svc_with_cmd), false),
        Err(TemplateError::Invalid(_))
    ));
    let Ok(svcs) = t.job_service_containers(Some(&svc_with_cmd), true) else {
        panic!("expected service container command when enabled");
    };
    assert_eq!(svcs.len(), 2);
    assert_eq!(svcs[0].0, "redis");
    let Some(ref redis) = svcs[0].1 else {
        panic!("expected redis spec");
    };
    assert_eq!(redis.entrypoint.as_deref(), Some("docker-entrypoint.sh"));
    assert_eq!(redis.command.as_deref(), Some("--save 60 1"));
    assert_eq!(svcs[1], ("empty".to_owned(), None));
}

#[test]
fn recorded_container_and_services_fixtures_evaluate() {
    let files = vec!["wf.yml".to_owned()];
    let empty_ctx: [(&str, Option<&ContextData>); 0] = [];
    let contexts = Contexts::new(empty_ctx);
    let t = Templates::new(&files, &contexts, Functions::Job);

    let container_body = fixture_body(include_str!(
        "../../../tests/fixtures/protocol/official/post-acquirejob-200-container.json"
    ));
    let Ok(Some(jc)) = t.job_container(container_body.job_container.as_ref()) else {
        panic!("recorded container job_container");
    };
    assert_eq!(jc.image, "ubuntu:24.04");
    assert_eq!(jc.options, "--cpus 1");
    assert_eq!(
        jc.env,
        vec![("CONTAINER_ENV".to_owned(), "container-value".to_owned())]
    );

    let services_body = fixture_body(include_str!(
        "../../../tests/fixtures/protocol/official/post-acquirejob-200-services.json"
    ));
    let Ok(svcs) = t.job_service_containers(services_body.service_containers.as_ref(), false)
    else {
        panic!("recorded services jobServiceContainers");
    };
    assert_eq!(svcs.len(), 1);
    assert_eq!(svcs[0].0, "redis");
    let Some(ref redis) = svcs[0].1 else {
        panic!("expected redis spec");
    };
    assert_eq!(redis.image, "redis:7-alpine");
    assert_eq!(redis.ports, vec!["6379/tcp"]);
    assert!(redis.options.contains("redis-cli ping"));
}
