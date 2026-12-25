// The tests of steps in a container are left out on Windows, so their helpers
// have no user there.
#![cfg_attr(windows, allow(dead_code, unused_imports))]

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::pin::pin;

use openrunner_protocol::job_message::{ContextData, JobBody, Step, StepReference};
use openrunner_protocol::proxy::Proxies;
use openrunner_template::parse_action_manifest;
use openrunner_testkit::TlsMock;
use openrunner_worker::container::{Directories, JobContainer, Names, Spec};
use openrunner_worker::mask;
use openrunner_worker::matcher::MatcherSet;
use openrunner_worker::node::{ContainerLibc, NodeArch, bundle_spec};
use openrunner_worker::process::Cancel;
use openrunner_worker::timeline::Issue;
use openrunner_worker::workflow_commands::CommandState;
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::watch;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

use crate::action_exec::{ActionHost, Nesting, Stage, StepIds, run_nested_action};
use crate::actions::{ACTIONS_DIR, ActionStore, LoadedAction, MAX_COMPOSITE_DEPTH};
use crate::contexts::{JobContexts, StepResult};
use crate::job::Stop;
use crate::script::{Job as ScriptJob, Outcome, Sink as ScriptSink};
use crate::setup::JobSettings;
use crate::setup::tests::with_docker;
use crate::test_files::PermissionsExt;

#[derive(Default)]
pub(super) struct CaptureSink {
    pub(super) outputs: Vec<String>,
    pub(super) errors: Vec<String>,
    pub(super) warnings: Vec<String>,
    pub(super) debugs: Vec<String>,
    commands: Vec<String>,
    /// The id of each summary.
    pub(super) summaries: Vec<String>,
}

impl ScriptSink for CaptureSink {
    fn command(&mut self, text: &str) {
        self.commands.push(text.to_owned());
    }

    fn output(&mut self, line: &str) {
        self.outputs.push(line.to_owned());
    }

    fn error(&mut self, text: &str) {
        self.errors.push(text.to_owned());
    }

    fn warning(&mut self, text: &str) {
        self.warnings.push(text.to_owned());
    }

    fn debug(&mut self, text: &str) {
        self.debugs.push(text.to_owned());
    }

    fn writes_debug(&self) -> bool {
        true
    }

    fn issue(&mut self, _issue: Issue) {}

    fn mask(&self, text: &str) -> String {
        text.to_owned()
    }

    fn add_mask(&mut self, _value: &str) -> Result<bool, mask::Error> {
        Ok(false)
    }

    fn queue_summary(&mut self, step_id: &str, _path: PathBuf) {
        self.summaries.push(step_id.to_owned());
    }
}

fn composite_fake_docker(root: &Path, fake_dir: &Path, log_script: &str) -> PathBuf {
    let bin = root.join("bin/docker");
    assert!(fs::create_dir_all(fake_dir).is_ok());
    assert!(fs::write(fake_dir.join("count"), "0\n").is_ok());
    let script = format!(
        "#!/bin/sh\n\
dir='{}'\n\
if [ \"$1\" = \"exec\" ]; then\n\
  case \"$*\" in\n\
    *\"command -v bash\"*) printf '/usr/bin/bash\\n'; exit 0 ;;\n\
    *\"/lib/ld-musl-\"*) printf 'glibc\\n'; exit 0 ;;\n\
  esac\n\
  n=$(cat \"$dir/count\")\n\
  n=$((n + 1))\n\
  printf '%s\\n' \"$n\" > \"$dir/count\"\n\
  printf '%s\\n' \"$*\" >> \"$dir/exec_calls\"\n\
  {log_script}\n\
  exit 0\n\
fi\n\
exit 0\n",
        fake_dir.display()
    );
    assert!(fs::write(&bin, script).is_ok());
    assert!(fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).is_ok());
    bin
}

fn composite_body(launch_url: Option<&str>) -> JobBody {
    let mut vars = json!({
        "ACTIONS_ALLOW_UNSECURE_COMMANDS": { "value": "true" }
    });
    if let Some(url) = launch_url {
        vars["system.github.launch_endpoint"] = json!({ "value": url });
    }
    body_with_variables(&vars)
}

/// The message of a job with these `variables`.
pub(super) fn body_with_variables(vars: &serde_json::Value) -> JobBody {
    let raw = serde_json::to_string(&json!({
        "plan": {
            "scopeIdentifier": "11111111-1111-1111-1111-111111111111",
            "planType": "Build",
            "planId": "22222222-2222-2222-2222-222222222222"
        },
        "jobId": "33333333-3333-3333-3333-333333333333",
        "jobDisplayName": "basic",
        "jobName": "basic",
        "variables": vars,
        "resources": {
            "endpoints": [{
                "name": "SystemVssConnection",
                "url": "https://results.example/",
                "authorization": { "parameters": { "AccessToken": "tok-1" } },
                "data": {}
            }]
        },
        "contextData": {
            "github": {
                "t": 2,
                "d": [{ "k": "repository", "v": "octo/repo" }]
            },
            "job": { "t": 2, "d": [] }
        },
        "mask": [],
        "environmentVariables": [],
        "defaults": [],
        "steps": [{
            "id": "44444444-4444-4444-4444-444444444444",
            "type": "action",
            "name": "s",
            "contextName": "s",
            "condition": "success()",
            "reference": { "type": "script" }
        }],
        "actionsDependencies": []
    }))
    .unwrap_or_default();
    match openrunner_protocol::job_message::parse(&raw) {
        Ok(body) => body,
        Err(err) => panic!("parse composite job body: {err}"),
    }
}

pub(super) struct CompFixture {
    pub(super) settings: JobSettings,
    pub(super) dirs: Directories,
    container: JobContainer,
    pub(super) ws: PathBuf,
    docker_bin: PathBuf,
    fake_dir: PathBuf,
    /// Tells the job to stop.
    pub(super) stop: watch::Sender<Stop>,
    stopped: watch::Receiver<Stop>,
}

pub(super) fn setup_comp_fixture(root: &Path, log_script: &str) -> (CompFixture, ActionStore) {
    let fake_dir = root.join("fake");
    let mut settings = with_docker(root);
    let docker_bin = composite_fake_docker(root, &fake_dir, log_script);
    settings.env = vec![(
        "PATH".to_owned(),
        format!("{}:/usr/bin:/bin", root.join("bin").display()),
    )];
    let dirs = Directories::with_tools(
        root.join("work/runner1"),
        root.join("externals"),
        settings.cache.tools_dir(),
        &|_| None,
    );
    let ws = dirs.work.join("repo/repo");
    assert!(fs::create_dir_all(&ws).is_ok());
    assert!(fs::create_dir_all(dirs.github_workflow()).is_ok());
    assert!(fs::create_dir_all(dirs.temp().join("_runner_file_commands")).is_ok());
    let names = Names {
        container: "c-name".to_owned(),
        network: "net-1".to_owned(),
    };
    let proxies = Proxies::default();
    let spec = Spec {
        image: "ubuntu:24.04",
        label: "c-lbl",
        names: &names,
        directories: &dirs,
        workspace: &ws,
        proxies: &proxies,
    };
    let container = JobContainer::new(&spec);
    let store = ActionStore::new(settings.cache.begin_job(), dirs.work.join(ACTIONS_DIR));
    let (stop, stopped) = watch::channel(Stop::Run);
    (
        CompFixture {
            settings,
            dirs,
            container,
            ws,
            docker_bin,
            fake_dir,
            stop,
            stopped,
        },
        store,
    )
}

fn make_local_comp_step(id: &str, name: &str, rel_path: &str) -> Step {
    Step {
        id: id.to_owned(),
        name: Some(name.to_owned()),
        context_name: Some(name.to_owned()),
        display_name: None,
        display_name_token: None,
        condition: "success()".to_owned(),
        continue_on_error: None,
        timeout_in_minutes: None,
        reference: StepReference::Repository {
            name: None,
            git_ref: None,
            repository_type: Some("self".to_owned()),
            path: Some(rel_path.to_owned()),
        },
        environment: None,
        inputs: None,
        background: false,
    }
}

pub(super) fn make_host<'a>(fix: &'a CompFixture, client: &'a reqwest::Client) -> ActionHost<'a> {
    ActionHost {
        docker: fix.docker_bin.to_str().unwrap_or("docker"),
        label: &fix.container.label,
        directories: &fix.dirs,
        container: Some(&fix.container),
        container_id: Some("cid-1"),
        runtime_path: Some("/usr/bin:/bin"),
        host_env: &fix.settings.env,
        waits: fix.settings.docker_waits,
        node_locks: &fix.settings.node_locks,
        http_client: client,
        pause: fix.settings.pause,
        settings: &fix.settings,
        plan_id: "22222222-2222-2222-2222-222222222222",
        job_id: "33333333-3333-3333-3333-333333333333",
        selinux: false,
        allow_docker_actions: true,
        is_linux: true,
        stop: &fix.stopped,
        deadline: None,
    }
}

pub(super) fn new_script_job(body: &JobBody) -> ScriptJob<'_> {
    ScriptJob {
        body,
        defaults: None,
        default_shell: None,
        env: Vec::new(),
        prepend_path: Vec::new(),
        step_states: HashMap::new(),
        command_state: CommandState::default(),
        matchers: MatcherSet::default(),
        telemetry: Vec::new(),
    }
}

fn find_step_entry<'a>(
    steps_map: &'a [(String, Option<ContextData>)],
    name: &str,
) -> Option<&'a ContextData> {
    steps_map
        .iter()
        .find(|(k, _)| k == name)
        .and_then(|(_, v)| v.as_ref())
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn composite_action_isolates_steps_sets_action_path_and_propagates_outputs() {
    let Ok(root) = TempDir::new() else {
        panic!("tempdir");
    };
    let log_script = "echo \"::set-output name=greeting::hello-${INPUT_WHO:-none}\"\n\
printf '%s|%s|%s\\n' \"$n\" \"${GITHUB_ACTION_PATH:-}\" \"${GREET:-}\" >> \"$dir/seen\"\n";
    let (fix, mut store) = setup_comp_fixture(root.path(), log_script);
    let comp_dir = fix.ws.join("local-comp");
    assert!(fs::create_dir_all(&comp_dir).is_ok());
    let yaml = "name: Local Comp\ninputs:\n  who:\n    default: world\noutputs:\n  final_out:\n    value: ${{ steps.s1.outputs.greeting }}-done\nruns:\n  using: composite\n  steps:\n    - id: s1\n      shell: sh\n      env:\n        INPUT_WHO: ${{ inputs.who }}\n      run: echo hi\n    - id: s2\n      if: ${{ steps.s1.outputs.greeting != '' }}\n      shell: sh\n      env:\n        GREET: ${{ steps.s1.outputs.greeting }}\n      run: echo ${{ github.action_status }}\n";
    let Ok(manifest) = parse_action_manifest(yaml, None) else {
        panic!("parse composite manifest");
    };
    let body = composite_body(None);
    let Ok(mut contexts) = JobContexts::from_message(&body) else {
        panic!("contexts");
    };
    contexts.set_github(
        "workspace",
        Some(ContextData::String(fix.ws.display().to_string())),
    );
    contexts.set_step_result("outer", StepResult::Success, StepResult::Success);
    contexts.set_step_output("outer", "msg", "outer-val");

    let loaded = LoadedAction {
        action_dir: comp_dir,
        manifest,
        repo_name: None,
        git_ref: None,
        is_local: true,
    };
    let step = make_local_comp_step("comp-step-1", "parent_comp", "./local-comp");
    let client = reqwest::Client::new();
    let host = make_host(&fix, &client);
    let mut script_job = new_script_job(&body);
    let mut libc = None;
    let pend = pin!(std::future::pending::<()>());
    let mut cancel = Cancel::new(pend);
    let mut sink = CaptureSink::default();
    let ran = run_nested_action(
        &host,
        &mut script_job,
        &mut store,
        &mut contexts,
        &step,
        Stage::Main,
        StepIds {
            record_id: "comp-step-1",
            state_id: "comp-step-1",
            base_display_name: "Run ./local-comp",
        },
        &loaded,
        &mut libc,
        &mut cancel,
        &mut sink,
        Nesting::WORKFLOW,
    )
    .await;
    assert_eq!(ran.ran.outcome, Outcome::Succeeded, "{:?}", sink.errors);

    let Some(ContextData::Dictionary(steps_map)) = contexts.get("steps") else {
        panic!("outer steps context missing");
    };
    assert!(
        find_step_entry(steps_map, "s1").is_none(),
        "inner step s1 leaked: {steps_map:?}"
    );
    let Some(ContextData::Dictionary(parent_fields)) = find_step_entry(steps_map, "parent_comp")
    else {
        panic!("parent_comp step entry missing");
    };
    let Some(ContextData::Dictionary(outs)) = parent_fields
        .iter()
        .find(|(k, _)| k == "outputs")
        .and_then(|(_, v)| v.as_ref())
    else {
        panic!("parent_comp outputs missing");
    };
    assert_eq!(
        outs.iter()
            .find(|(k, _)| k == "final_out")
            .and_then(|(_, v)| v.as_ref()),
        Some(&ContextData::String("hello-world-done".to_owned()))
    );
    assert!(contexts.get("inputs").is_none());
    let seen = fs::read_to_string(fix.fake_dir.join("seen")).unwrap_or_default();
    assert!(seen.contains("1|/__w/repo/repo/local-comp|"), "{seen}");
    assert!(
        seen.contains("2|/__w/repo/repo/local-comp|hello-world"),
        "{seen}"
    );
}

async fn mount_inner_js_mock(tls: &TlsMock, root: &Path) {
    let tar_js = crate::actions::tests::build_action_archive(
        root,
        &[
            (
                "action.yml",
                "name: Inner JS\nruns:\n  using: node20\n  pre: pre.js\n  main: main.js\n  post: post.js\n",
            ),
            ("pre.js", "console.log('pre');\n"),
            ("main.js", "console.log('main');\n"),
            ("post.js", "console.log('post');\n"),
        ],
    );
    Mock::given(method("POST"))
        .and(path("/launch/actions/build/22222222-2222-2222-2222-222222222222/jobs/33333333-3333-3333-3333-333333333333/runnerresolve/actions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "actions": {
                "org/inner-js@v1": {
                    "name": "org/inner-js",
                    "resolved_name": "org/inner-js",
                    "resolved_sha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "version": "v1",
                    "tar_url": tls.url("/tar/inner.tgz"),
                    "zip_url": tls.url("/tar/inner.tgz")
                }
            }
        })))
        .mount(tls.server())
        .await;
    Mock::given(method("GET"))
        .and(path("/tar/inner.tgz"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(tar_js))
        .mount(tls.server())
        .await;
}

async fn prepare_jit_node_env(root: &Path) -> TlsMock {
    let tls = TlsMock::start().await;
    mount_inner_js_mock(&tls, root).await;
    let node_bin = root.join("externals/node24/bin/node");
    assert!(fs::create_dir_all(node_bin.parent().unwrap_or(root)).is_ok());
    assert!(fs::write(&node_bin, "#!/bin/sh\nexit 0\n").is_ok());
    let marker = bundle_spec(NodeArch::host().unwrap(), ContainerLibc::Glibc).marker();
    fs::write(root.join("externals/node24/.completed"), marker).unwrap();
    tls
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn composite_action_local_jit_collects_lifo_posts_and_refuses_deep_recursion() {
    let Ok(root) = TempDir::new() else {
        panic!("tempdir");
    };
    let tls = prepare_jit_node_env(root.path()).await;
    let body = composite_body(Some(&tls.url("/launch/")));
    let (fix, mut store) = setup_comp_fixture(root.path(), "");

    assert!(fs::create_dir_all(fix.ws.join("outer-comp")).is_ok());
    let yaml = "name: Outer\nruns:\n  using: composite\n  steps:\n    - uses: org/inner-js@v1\n    - uses: org/inner-js@v1\n";
    let Ok(manifest) = parse_action_manifest(yaml, None) else {
        panic!("parse outer manifest");
    };
    let Ok(mut contexts) = JobContexts::from_message(&body) else {
        panic!("contexts");
    };
    contexts.set_github(
        "workspace",
        Some(ContextData::String(fix.ws.display().to_string())),
    );

    let loaded = LoadedAction {
        action_dir: fix.ws.join("outer-comp"),
        manifest,
        repo_name: None,
        git_ref: None,
        is_local: true,
    };
    let step = make_local_comp_step("outer-comp-id", "outer_comp", "./outer-comp");
    let Ok(client) = tls
        .trusting(openrunner_protocol::http::client_builder())
        .build()
    else {
        panic!("tls client");
    };
    let host = make_host(&fix, &client);
    let mut script_job = new_script_job(&body);
    let mut libc = None;
    let pend = pin!(std::future::pending::<()>());
    let mut cancel = Cancel::new(pend);
    let mut sink = CaptureSink::default();

    let too_deep = run_nested_action(
        &host,
        &mut script_job,
        &mut store,
        &mut contexts,
        &step,
        Stage::Main,
        StepIds {
            record_id: "deep-id",
            state_id: "deep-id",
            base_display_name: "Run ./outer-comp",
        },
        &loaded,
        &mut libc,
        &mut cancel,
        &mut sink,
        Nesting {
            depth: MAX_COMPOSITE_DEPTH + 1,
            root: None,
            scope: None,
        },
    )
    .await;
    assert!(matches!(too_deep.ran.outcome, Outcome::Error(_)));

    let ran = run_nested_action(
        &host,
        &mut script_job,
        &mut store,
        &mut contexts,
        &step,
        Stage::Main,
        StepIds {
            record_id: "outer-comp-id",
            state_id: "outer-comp-id",
            base_display_name: "Run ./outer-comp",
        },
        &loaded,
        &mut libc,
        &mut cancel,
        &mut sink,
        Nesting::WORKFLOW,
    )
    .await;
    assert_eq!(ran.ran.outcome, Outcome::Succeeded, "{:?}", sink.errors);
    run_and_verify_composite_post(
        &host,
        &mut script_job,
        &mut store,
        &mut contexts,
        ran.register_post,
        &loaded,
        &mut libc,
        &mut cancel,
        &mut sink,
        &fix.fake_dir,
    )
    .await;
}

#[expect(clippy::too_many_arguments, reason = "test helper for composite post")]
async fn run_and_verify_composite_post(
    host: &ActionHost<'_>,
    script_job: &mut ScriptJob<'_>,
    store: &mut ActionStore,
    contexts: &mut JobContexts,
    register_post: Option<crate::action_exec::PostStepPlan>,
    loaded: &LoadedAction,
    libc: &mut Option<openrunner_worker::node::ContainerLibc>,
    cancel: &mut Cancel<'_>,
    sink: &mut CaptureSink,
    fake_dir: &Path,
) {
    let Some(post) = register_post else {
        panic!("expected single top-level Post hook for composite");
    };
    let post_ran = run_nested_action(
        host,
        script_job,
        store,
        contexts,
        &post.step,
        Stage::Post,
        StepIds {
            record_id: &post.record_id,
            state_id: &post.parent_step_id,
            base_display_name: &post.display_name,
        },
        loaded,
        libc,
        cancel,
        sink,
        Nesting::WORKFLOW,
    )
    .await;
    assert_eq!(post_ran.ran.outcome, Outcome::Succeeded);
    let calls = fs::read_to_string(fake_dir.join("exec_calls")).unwrap_or_default();
    let lines: Vec<&str> = calls.lines().collect();
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert!(lines[0].contains("main.js") && lines[1].contains("main.js"));
    assert!(lines[2].contains("post.js") && lines[3].contains("post.js"));
    // The children have a `pre` that cannot run; both stages say so.
    let warning = "`pre` execution is not supported for local action from './outer-comp'";
    assert_eq!(sink.warnings, [warning, warning]);
}

#[tokio::test(flavor = "current_thread")]
async fn host_mode_runs_composite_script_and_refuses_docker_action() {
    let Ok(root) = TempDir::new() else {
        panic!("tempdir");
    };
    let body = composite_body(None);
    let (mut fix, mut store) = setup_comp_fixture(root.path(), "");
    fix.settings.cwd = root.path().display().to_string();
    fix.settings.env = vec![("PATH".to_owned(), crate::test_files::shell_path())];
    assert!(fs::create_dir_all(fix.ws.join("host-comp")).is_ok());
    let comp_yaml = "name: HostComp\nruns:\n  using: composite\n  steps:\n    - run: echo host-comp-ok\n      shell: sh\n";
    let Ok(comp_manifest) = parse_action_manifest(comp_yaml, None) else {
        panic!("parse host composite manifest");
    };
    let docker_yaml = "name: DockerAct\nruns:\n  using: docker\n  image: alpine:3.20\n";
    let Ok(docker_manifest) = parse_action_manifest(docker_yaml, None) else {
        panic!("parse docker manifest");
    };
    let Ok(mut contexts) = JobContexts::from_message(&body) else {
        panic!("contexts");
    };
    contexts.set_github(
        "workspace",
        Some(ContextData::String(fix.ws.display().to_string())),
    );
    let client = reqwest::Client::new();
    let mut host = make_host(&fix, &client);
    host.container = None;
    host.container_id = None;
    host.allow_docker_actions = false;
    let mut script_job = new_script_job(&body);
    let mut libc = None;
    let pend = pin!(std::future::pending::<()>());
    let mut cancel = Cancel::new(pend);
    let mut sink = CaptureSink::default();

    let comp_loaded = LoadedAction {
        action_dir: fix.ws.join("host-comp"),
        manifest: comp_manifest,
        repo_name: None,
        git_ref: None,
        is_local: true,
    };
    let comp_step = make_local_comp_step("host-comp-id", "host_comp", "./host-comp");
    let ran_comp = run_nested_action(
        &host,
        &mut script_job,
        &mut store,
        &mut contexts,
        &comp_step,
        Stage::Main,
        StepIds {
            record_id: "host-comp-id",
            state_id: "host-comp-id",
            base_display_name: "Run ./host-comp",
        },
        &comp_loaded,
        &mut libc,
        &mut cancel,
        &mut sink,
        Nesting::WORKFLOW,
    )
    .await;
    assert_eq!(
        ran_comp.ran.outcome,
        Outcome::Succeeded,
        "{:?}",
        sink.errors
    );

    let docker_loaded = LoadedAction {
        action_dir: fix.ws.join("docker-act"),
        manifest: docker_manifest,
        repo_name: None,
        git_ref: None,
        is_local: true,
    };
    let docker_step = make_local_comp_step("docker-act-id", "docker_act", "./docker-act");
    assert_docker_refusal(
        &mut host,
        /* is_linux */ false,
        &mut script_job,
        &mut store,
        &mut contexts,
        &docker_step,
        &docker_loaded,
        "Container action is only supported on Linux",
    )
    .await;
    assert_docker_refusal(
        &mut host,
        /* is_linux */ true,
        &mut script_job,
        &mut store,
        &mut contexts,
        &docker_step,
        &docker_loaded,
        "Container action is disabled in host execution mode",
    )
    .await;
}

#[expect(clippy::too_many_arguments, reason = "test helper for docker refusal")]
async fn assert_docker_refusal(
    host: &mut ActionHost<'_>,
    is_linux: bool,
    script_job: &mut ScriptJob<'_>,
    store: &mut ActionStore,
    contexts: &mut JobContexts,
    step: &Step,
    loaded: &LoadedAction,
    expected: &str,
) {
    host.is_linux = is_linux;
    let mut libc = None;
    let pend = pin!(std::future::pending::<()>());
    let mut cancel = Cancel::new(pend);
    let mut sink = CaptureSink::default();
    let ran = run_nested_action(
        host,
        script_job,
        store,
        contexts,
        step,
        Stage::Main,
        StepIds {
            record_id: "docker-act-refusal",
            state_id: "docker-act-refusal",
            base_display_name: "Run ./docker-act",
        },
        loaded,
        &mut libc,
        &mut cancel,
        &mut sink,
        Nesting::WORKFLOW,
    )
    .await;
    assert_eq!(ran.ran.outcome, Outcome::Error(expected.to_owned()));
}

fn setup_fake_docker_cli(root: &Path, calls_file: &Path) -> PathBuf {
    let bin_dir = root.join("host-docker-bin");
    assert!(fs::create_dir_all(&bin_dir).is_ok());
    let bin = bin_dir.join("docker");
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nif [ \"$1\" = \"run\" ]; then printf 'docker-host-ok\\n'; fi\nexit 0\n",
        calls_file.display()
    );
    assert!(fs::write(&bin, script).is_ok());
    assert!(fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).is_ok());
    bin_dir
}

#[tokio::test(flavor = "current_thread")]
#[cfg(unix)]
async fn host_auto_runs_docker_and_dockerfile_actions_and_errors_without_docker() {
    let Ok(root) = TempDir::new() else {
        panic!("tempdir");
    };
    let (mut fix, mut store) = setup_comp_fixture(root.path(), "");
    let calls_file = root.path().join("docker_cli.calls");
    let bin_dir = setup_fake_docker_cli(root.path(), &calls_file);
    fix.settings.env = vec![("PATH".to_owned(), bin_dir.display().to_string())];
    assert!(fs::create_dir_all(fix.ws.join("df-act")).is_ok());
    assert!(fs::write(fix.ws.join("df-act/Dockerfile"), "FROM alpine:3.20\n").is_ok());
    let Ok(df_manifest) = parse_action_manifest(
        "name: DfAct\nruns:\n  using: docker\n  image: Dockerfile\n",
        None,
    ) else {
        panic!("parse dockerfile manifest");
    };
    let body = composite_body(None);
    let Ok(mut contexts) = JobContexts::from_message(&body) else {
        panic!("contexts");
    };
    contexts.set_github(
        "workspace",
        Some(ContextData::String(fix.ws.display().to_string())),
    );
    let client = reqwest::Client::new();
    let mut host = make_host(&fix, &client);
    host.docker = "";
    host.container = None;
    host.container_id = None;
    let mut script_job = new_script_job(&body);
    let mut libc = None;
    let pend = pin!(std::future::pending::<()>());
    let mut cancel = Cancel::new(pend);
    let mut sink = CaptureSink::default();
    let df_loaded = LoadedAction {
        action_dir: fix.ws.join("df-act"),
        manifest: df_manifest,
        repo_name: None,
        git_ref: None,
        is_local: true,
    };
    let df_step = make_local_comp_step("df-id", "df_act", "./df-act");
    let ran = run_nested_action(
        &host,
        &mut script_job,
        &mut store,
        &mut contexts,
        &df_step,
        Stage::Main,
        StepIds {
            record_id: "df-id",
            state_id: "df-id",
            base_display_name: "Run ./df-act",
        },
        &df_loaded,
        &mut libc,
        &mut cancel,
        &mut sink,
        Nesting::WORKFLOW,
    )
    .await;
    assert_eq!(ran.ran.outcome, Outcome::Succeeded, "{:?}", sink.errors);
    assert_eq!(store.built_docker_images.len(), 1);
    let logged_calls = fs::read_to_string(&calls_file).unwrap_or_default();
    assert!(
        logged_calls.contains(&format!("build -t {}:", fix.container.label)),
        "{logged_calls}"
    );
    assert!(logged_calls.contains("run --name "), "{logged_calls}");

    fix.settings.env = vec![("PATH".to_owned(), "/nonexistent-docker-bin".to_owned())];
    host = make_host(&fix, &client);
    host.docker = "";
    host.container = None;
    host.container_id = None;
    let ran_missing = run_nested_action(
        &host,
        &mut script_job,
        &mut store,
        &mut contexts,
        &df_step,
        Stage::Main,
        StepIds {
            record_id: "df-missing",
            state_id: "df-missing",
            base_display_name: "Run ./df-act",
        },
        &df_loaded,
        &mut libc,
        &mut cancel,
        &mut sink,
        Nesting::WORKFLOW,
    )
    .await;
    assert!(matches!(
        ran_missing.ran.outcome,
        Outcome::Error(ref msg) if msg.contains("docker: command not found")
    ));
}
