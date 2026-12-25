use openrunner_worker::node::{NodeArch, bundle_spec};

use super::*;

fn js_action_tarball(dir: &Path, tag: &str) -> Vec<u8> {
    let sub = dir.join(format!("src-{tag}"));
    assert!(fs::create_dir_all(&sub).is_ok());
    let manifest = "name: Sample JS\ninputs:\n  greeting:\n    required: true\n  def:\n    default: default-val\nruns:\n  using: node20\n  pre: pre.js\n  main: main.js\n  post: post.js\n";
    crate::actions::tests::build_action_archive(
        &sub,
        &[
            ("action.yml", manifest),
            ("pre.js", "console.log('pre');\n"),
            ("main.js", "console.log('main');\n"),
            ("post.js", "console.log('post');\n"),
        ],
    )
}

fn action_step_json(id: &str, name: &str, repo: &str, greeting: &str) -> Value {
    json!({
        "id": id,
        "type": "action",
        "name": name,
        "contextName": name,
        "displayNameToken": { "type": 0, "lit": name },
        "condition": "success()",
        "reference": {
            "type": "repository",
            "name": repo,
            "ref": "v1",
            "repositoryType": "GitHub"
        },
        "inputs": {
            "type": 2,
            "map": [{
                "Key": { "type": 0, "lit": "greeting" },
                "Value": { "type": 0, "lit": greeting }
            }]
        }
    })
}

async fn mount_js_action_mocks(tls: &TlsMock, root: &Path, plan_id: &str, job_id: &str) {
    let tar_a = js_action_tarball(root, "a");
    let tar_b = js_action_tarball(root, "b");
    let resolve_path =
        format!("/launch/actions/build/{plan_id}/jobs/{job_id}/runnerresolve/actions");
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path(resolve_path))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
            "actions": {
                "org/a@v1": {
                    "name": "org/a",
                    "resolved_name": "org/a",
                    "resolved_sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "version": "v1",
                    "tar_url": tls.url("/tar/a.tgz"),
                    "zip_url": tls.url("/tar/a.tgz")
                },
                "org/b@v1": {
                    "name": "org/b",
                    "resolved_name": "org/b",
                    "resolved_sha": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                    "version": "v1",
                    "tar_url": tls.url("/tar/b.tgz"),
                    "zip_url": tls.url("/tar/b.tgz")
                }
            }
        })))
        .mount(tls.server())
        .await;
    for (p, bytes) in [("/tar/a.tgz", tar_a), ("/tar/b.tgz", tar_b)] {
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(p))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(bytes))
            .mount(tls.server())
            .await;
    }
}

fn prepare_js_fake_env(root: &Path, fake_dir: &Path) {
    let node_bin = root.join("externals/node24/bin/node");
    assert!(fs::create_dir_all(node_bin.parent().unwrap_or(root)).is_ok());
    assert!(fs::write(&node_bin, "#!/bin/sh\nexit 0\n").is_ok());
    let marker = bundle_spec(NodeArch::host().unwrap(), ContainerLibc::Glibc).marker();
    fs::write(root.join("externals/node24/.completed"), marker).unwrap();
    for idx in 1..=6 {
        let capture =
            "printf '%s|%s|%s|%s|%s|%s\\n' \"$k\" \"${INPUT_GREETING:-}\" \"${INPUT_DEF:-}\" \"${STATE_mykey:-}\" \"${ACTIONS_RUNTIME_URL:-}\" \"${ACTIONS_RESULTS_URL:-}\" >> \"$dir/action_env\"\n"
                .to_owned();
        assert!(fs::write(fake_dir.join(format!("exec_{idx}.sh")), capture).is_ok());
    }
}

fn js_actions_job_body(tls: &TlsMock) -> (Value, String, String) {
    let mut body = job_body(tls);
    let plan_id = body["plan"]["planId"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let job_id = body["jobId"].as_str().unwrap_or_default().to_owned();
    body["variables"]["system.github.launch_endpoint"] = json!({ "value": tls.url("/launch/") });
    body["resources"]["endpoints"][0]["data"] = json!({
        "PipelinesServiceUrl": tls.url("/pipelines/"),
        "ResultsServiceUrl": tls.url("/results/")
    });
    body["actionsDependencies"] = json!(["org/a@v1", "org/b@v1"]);
    body["steps"] = json!([
        action_step_json(
            "00000000-0000-0000-0000-000000000011",
            "Action A",
            "org/a",
            "hi-a"
        ),
        action_step_json(
            "00000000-0000-0000-0000-000000000012",
            "Action B",
            "org/b",
            "hi-b"
        )
    ]);
    (body, plan_id, job_id)
}

#[tokio::test(flavor = "current_thread")]
async fn js_actions_run_pre_main_and_lifo_post_in_order() {
    let tls = TlsMock::start().await;
    let (body, plan_id, job_id) = js_actions_job_body(&tls);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;

    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    mount_js_action_mocks(&tls, root.path(), &plan_id, &job_id).await;
    let execs = [
        ExecSpec {
            out: "::save-state name=mykey::val_a\n",
            code: 0,
            hold: false,
            late: false,
        },
        ExecSpec {
            out: "::save-state name=mykey::val_b\n",
            code: 0,
            hold: false,
            late: false,
        },
        ok_exec(),
        ok_exec(),
        ok_exec(),
        ok_exec(),
    ];
    let (settings, fake_dir) = on_workflow_fake(&root, &execs);
    prepare_js_fake_env(root.path(), &fake_dir);

    run_job(&tls, hosting(settings)).await;
    let finished = records(&tls).await;
    assert_eq!(finished.len(), 10, "{finished:?}");
    for (name, conclusion) in &finished {
        assert_eq!(conclusion, &json!(SUCCESS), "step {name}");
    }
    let mut ordered = step_orders(&tls).await;
    ordered.sort_by_key(|(_, order)| *order);
    let ordered_names: Vec<&str> = ordered.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        ordered_names,
        [
            "Set up job",
            INITIALIZE,
            "Pre Action A",
            "Pre Action B",
            "Action A",
            "Action B",
            "Post Action B",
            "Post Action A",
            STOP,
            COMPLETE_JOB,
        ]
    );
    assert_js_action_exec_calls_and_env(&tls, &fake_dir);
}

#[tokio::test(flavor = "current_thread")]
async fn only_the_main_stage_of_an_action_gives_outputs_to_the_steps_after_it() {
    let tls = TlsMock::start().await;
    let (mut body, plan_id, job_id) = js_actions_job_body(&tls);
    // B runs after "Pre Action A" and A, and "Post Action A" after the post of B.
    for (reader, writer) in [(1, "Action A"), (0, "Action B")] {
        let expr = format!(
            "format('[{{0}}{{1}}{{2}}]', steps['{writer}'].outputs.pre, steps['{writer}'].outputs.main, steps['{writer}'].outputs.post)"
        );
        body["steps"][reader]["inputs"]["map"][0]["Value"] = json!({ "type": 3, "expr": expr });
    }
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let root = TempDir::new().unwrap();
    mount_js_action_mocks(&tls, root.path(), &plan_id, &job_id).await;
    let execs = [
        "::set-output name=pre::pre\n",
        "::set-output name=pre::pre\n",
        "::set-output name=main::main\n",
        "::set-output name=main::main\n",
        "::set-output name=post::post\n",
        "",
    ]
    .map(|out| ExecSpec {
        out,
        code: 0,
        hold: false,
        late: false,
    });
    let (settings, fake_dir) = on_workflow_fake(&root, &execs);
    prepare_js_fake_env(root.path(), &fake_dir);
    run_job(&tls, hosting(settings)).await;

    let seen: Vec<String> = logged(&fake_dir, "action_env")
        .iter()
        .map(|line| line.split('|').take(2).collect::<Vec<_>>().join("|"))
        .collect();
    assert_eq!(
        seen,
        ["1|[]", "2|[]", "3|[]", "4|[main]", "5|[main]", "6|[main]"]
    );
}

fn assert_js_action_exec_calls_and_env(tls: &TlsMock, fake_dir: &Path) {
    let exec_calls = logged(fake_dir, "exec_calls");
    assert_eq!(exec_calls.len(), 6, "{exec_calls:?}");
    let expected_scripts = [
        "/_actions/org/a/v1/pre.js",
        "/_actions/org/b/v1/pre.js",
        "/_actions/org/a/v1/main.js",
        "/_actions/org/b/v1/main.js",
        "/_actions/org/b/v1/post.js",
        "/_actions/org/a/v1/post.js",
    ];
    for (call, suffix) in exec_calls.iter().zip(expected_scripts) {
        assert!(call.contains("/__e/node24/bin/node"), "{call}");
        assert!(call.contains(suffix), "expected {suffix} in {call}");
    }
    let seen_env = logged(fake_dir, "action_env");
    let expected_env = [
        format!(
            "1|hi-a|default-val||{}|{}",
            tls.url("/pipelines/"),
            tls.url("/results/")
        ),
        format!(
            "2|hi-b|default-val||{}|{}",
            tls.url("/pipelines/"),
            tls.url("/results/")
        ),
        format!(
            "3|hi-a|default-val|val_a|{}|{}",
            tls.url("/pipelines/"),
            tls.url("/results/")
        ),
        format!(
            "4|hi-b|default-val|val_b|{}|{}",
            tls.url("/pipelines/"),
            tls.url("/results/")
        ),
        format!(
            "5|hi-b|default-val|val_b|{}|{}",
            tls.url("/pipelines/"),
            tls.url("/results/")
        ),
        format!(
            "6|hi-a|default-val|val_a|{}|{}",
            tls.url("/pipelines/"),
            tls.url("/results/")
        ),
    ];
    assert_eq!(seen_env, expected_env);
}

fn prepare_local_dockerfile_action(
    root: &Path,
    dockerfile_name: &str,
    escape_ref: bool,
) -> PathBuf {
    let ws = root.join("work/runner/example-4de3a61bce0b/example-4de3a61bce0b");
    let act_dir = ws.join("local-docker");
    assert!(fs::create_dir_all(&act_dir).is_ok());
    let yaml = if escape_ref {
        "name: Bad Docker\nruns:\n  using: docker\n  image: ../../outside.Dockerfile\n".to_owned()
    } else {
        format!(
            "name: Local Docker\ninputs:\n  who:\n    default: world\nruns:\n  using: docker\n  image: {dockerfile_name}\n  pre-entrypoint: /pre.sh\n  entrypoint: /main.sh\n  post-entrypoint: /post.sh\n  args:\n    - --who\n    - ${{{{ inputs.who }}}}\n  env:\n    CUSTOM_VAR: val-${{{{ inputs.who }}}}\n"
        )
    };
    assert!(fs::write(act_dir.join("action.yml"), yaml).is_ok());
    if !escape_ref {
        assert!(fs::write(act_dir.join(dockerfile_name), "FROM alpine:3.20\n").is_ok());
    }
    act_dir
}

fn local_repo_step(id: &str, name: &str, rel_path: &str) -> Value {
    json!({
        "id": id,
        "type": "action",
        "name": name,
        "contextName": name,
        "displayNameToken": { "type": 0, "lit": name },
        "condition": "success()",
        "reference": {
            "type": "repository",
            "repositoryType": "self",
            "path": rel_path
        }
    })
}

fn docker_registry_step(id: &str, name: &str, image: &str) -> Value {
    json!({
        "id": id,
        "type": "action",
        "name": name,
        "contextName": name,
        "displayNameToken": { "type": 0, "lit": name },
        "condition": "success()",
        "reference": {
            "type": "containerRegistry",
            "image": image
        },
        "inputs": {
            "type": 2,
            "map": [{
                "Key": { "type": 0, "lit": "args" },
                "Value": { "type": 0, "lit": "echo hi" }
            }]
        }
    })
}

#[tokio::test(flavor = "current_thread")]
async fn docker_container_action_pulls_builds_runs_post_and_cleans_built_image() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["steps"] = json!([
        docker_registry_step(
            "00000000-0000-0000-0000-000000000021",
            "Reg Step",
            "alpine:3.20"
        ),
        local_repo_step(
            "00000000-0000-0000-0000-000000000022",
            "Dock Step",
            "./local-docker"
        )
    ]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    prepare_local_dockerfile_action(root.path(), "Dockerfile", false);
    let (settings, fake_dir) = on_workflow_fake(&root, &[]);
    run_job(&tls, hosting(settings)).await;

    let finished = records(&tls).await;
    assert_eq!(finished.len(), 7, "{finished:?}");
    for (name, conclusion) in &finished {
        assert_eq!(conclusion, &json!(SUCCESS), "step {name} in {finished:?}");
    }
    let calls = logged(&fake_dir, "docker_action_calls");
    assert!(calls.iter().any(|c| c == "pull alpine:3.20"), "{calls:?}");
    assert!(
        calls.iter().any(|c| c.starts_with("build -t ")),
        "{calls:?}"
    );
    assert!(
        calls
            .iter()
            .any(|c| c.contains("run --name ") && c.contains("alpine:3.20 echo hi")),
        "{calls:?}"
    );
    assert!(
        calls
            .iter()
            .any(|c| c.contains("--entrypoint /main.sh") && c.contains("--who world")),
        "{calls:?}"
    );
    assert!(
        calls.iter().any(|c| c.contains("--entrypoint /post.sh")),
        "{calls:?}"
    );
    assert!(
        calls.iter().any(|c| c.starts_with("rmi --force ")),
        "{calls:?}"
    );

    let envs = logged(&fake_dir, "docker_action_env");
    assert!(
        envs.iter()
            .any(|e| e == "run|HOME=/github/home|WS=/github/workspace|IN=world|EXTRA=val-world"),
        "{envs:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn docker_container_action_refuses_escaping_dockerfile_path() {
    let tls = TlsMock::start().await;
    let mut body = job_body(&tls);
    body["steps"] = json!([local_repo_step(
        "00000000-0000-0000-0000-000000000023",
        "Bad Dock",
        "./local-docker"
    )]);
    serving(&tls, &body).await;
    blobs(&tls, 201).await;
    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    assert!(fs::write(root.path().join("outside.Dockerfile"), "FROM alpine:3.20\n").is_ok());
    prepare_local_dockerfile_action(root.path(), "../../outside.Dockerfile", true);
    let (settings, fake_dir) = on_workflow_fake(&root, &[]);
    run_job(&tls, hosting(settings)).await;
    let finished = records(&tls).await;
    assert!(
        finished
            .iter()
            .any(|(n, c)| n == "Bad Dock" && c == &json!(FAILURE)),
        "{finished:?}"
    );
    let calls = logged(&fake_dir, "docker_action_calls");
    assert!(
        calls.is_empty(),
        "must not build escaping dockerfile: {calls:?}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn docker_container_action_refuses_flag_injected_image_ref() {
    for bad_ref in ["alpine:3.20 --privileged", "-bad"] {
        let tls = TlsMock::start().await;
        let mut body = job_body(&tls);
        body["steps"] = json!([docker_registry_step(
            "00000000-0000-0000-0000-000000000024",
            "Bad Ref",
            bad_ref
        )]);
        serving(&tls, &body).await;
        blobs(&tls, 201).await;
        let Ok(root) = TempDir::new() else {
            panic!("create temp dir");
        };
        let (settings, fake_dir) = on_workflow_fake(&root, &[]);
        run_job(&tls, hosting(settings)).await;
        let finished = records(&tls).await;
        assert!(
            finished
                .iter()
                .any(|(n, c)| n == "Bad Ref" && c == &json!(FAILURE)),
            "expected failure for {bad_ref:?}: {finished:?}"
        );
        let calls = logged(&fake_dir, "docker_action_calls");
        assert!(
            calls.is_empty(),
            "must not pull or run invalid ref {bad_ref:?}: {calls:?}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn node_runner_sets_fallback_ld_library_path_when_extra_lib_exists() {
    let tls = TlsMock::start().await;
    let (mut body, plan_id, job_id) = js_actions_job_body(&tls);
    body["steps"][1]["environment"] = json!({
        "type": 2,
        "map": [{
            "Key": { "type": 0, "lit": "LD_LIBRARY_PATH" },
            "Value": { "type": 0, "lit": "/custom/lib" }
        }]
    });
    serving(&tls, &body).await;
    blobs(&tls, 201).await;

    let Ok(root) = TempDir::new() else {
        panic!("create temp dir");
    };
    mount_js_action_mocks(&tls, root.path(), &plan_id, &job_id).await;
    let execs: [ExecSpec; 6] = std::array::from_fn(|_| ExecSpec {
        out: "",
        code: 0,
        hold: false,
        late: false,
    });
    let (settings, fake_dir) = on_workflow_fake(&root, &execs);
    prepare_js_fake_env(root.path(), &fake_dir);
    let extra_lib = root.path().join("externals/node24/lib/libgcc_s.so.1");
    assert!(fs::create_dir_all(extra_lib.parent().unwrap_or(root.path())).is_ok());
    assert!(fs::write(&extra_lib, b"fake-so").is_ok());
    for idx in 1..=6 {
        let capture = "printf '%s\\n' \"${LD_LIBRARY_PATH:-}\" >> \"$dir/ld_paths\"\n";
        assert!(fs::write(fake_dir.join(format!("exec_{idx}.sh")), capture).is_ok());
    }
    run_job(&tls, hosting(settings)).await;

    let seen = logged(&fake_dir, "ld_paths");
    assert_eq!(
        seen,
        vec![
            "/usr/lib:/lib:/__e/node24/lib",
            "/custom/lib:/usr/lib:/lib:/__e/node24/lib",
            "/usr/lib:/lib:/__e/node24/lib",
            "/custom/lib:/usr/lib:/lib:/__e/node24/lib",
            "/custom/lib:/usr/lib:/lib:/__e/node24/lib",
            "/usr/lib:/lib:/__e/node24/lib",
        ]
    );
}
