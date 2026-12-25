//! What the children of a composite action see of its contexts. The actions
//! run on the host, and each child writes a line of what it sees to the file
//! `seen` of the workspace.

// The test of the container names is left out on Windows, so its helpers have
// no user there.
#![cfg_attr(windows, allow(dead_code))]

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::time::Duration;

use openrunner_expr::JobStatus;
use openrunner_protocol::job_message::{
    ContextData, JobBody, Step, StepReference, Token, TokenValue,
};
use openrunner_worker::process::Cancel;
use serde_json::json;
use tempfile::TempDir;

use super::tests::{
    CaptureSink, CompFixture, body_with_variables, make_host, new_script_job, setup_comp_fixture,
};
use crate::action_exec::{ActionRan, Stage, StepIds, run_action};
use crate::actions::{ActionStore, load_action};
use crate::contexts::JobContexts;
use crate::job::{Stop, tell};
use crate::script::Outcome;
use crate::steps::prepare_step_context;
use crate::test_files::install_node;

/// A job on the host with the actions it uses on disk.
pub(super) struct Bench {
    root: TempDir,
    fix: CompFixture,
    store: ActionStore,
    body: JobBody,
    contexts: JobContexts,
    env: Vec<(String, String)>,
    states: HashMap<String, Vec<(String, String)>>,
    /// Whether the job is cancelled once a child wrote to `seen`.
    pub(super) cancelled: bool,
    /// Whether the job runs on a system without containers.
    without_containers: bool,
}

impl Bench {
    pub(super) fn new(variables: &[(&str, &str)]) -> Self {
        let root = TempDir::new().unwrap();
        let (mut fix, store) = setup_comp_fixture(root.path(), "");
        fix.settings.cwd = root.path().display().to_string();
        fix.settings.env = vec![("PATH".to_owned(), crate::test_files::shell_path())];
        let mut vars = json!({});
        for (name, value) in variables {
            vars[*name] = json!({ "value": value });
        }
        let body = body_with_variables(&vars);
        let mut contexts = JobContexts::from_message(&body).unwrap();
        let workspace = fix.ws.display().to_string();
        contexts.set_github("workspace", Some(ContextData::String(workspace)));
        install_node(&fix.dirs.externals);
        Self {
            root,
            fix,
            store,
            body,
            contexts,
            env: Vec::new(),
            states: HashMap::new(),
            cancelled: false,
            without_containers: false,
        }
    }

    /// Sets a variable of the process that serves the job.
    pub(super) fn set_host_variable(&mut self, name: &str, value: &str) {
        let env = &mut self.fix.settings.env;
        env.push((name.to_owned(), value.to_owned()));
    }

    /// A `docker` that writes the name of each container it runs to `seen`.
    pub(super) fn log_container_names(&self) {
        let seen = self.fix.ws.join("seen");
        let script = format!(
            "#!/bin/sh\nif [ \"$1 $2\" = 'run --name' ]; then echo \"$3\" >> '{}'; fi\n",
            seen.display()
        );
        fs::write(self.root.path().join("bin/docker"), script).unwrap();
    }

    /// The directory of the action `name` at `git_ref`.
    pub(super) fn action_dir(&self, name: &str, git_ref: &str) -> PathBuf {
        let mut dir = self.store.actions_dir.clone();
        dir.extend(name.split('/'));
        dir.join(git_ref)
    }

    pub(super) fn put_action(&self, name: &str, git_ref: &str, files: &[(&str, &str)]) {
        put_files(&self.action_dir(name, git_ref), files);
    }

    /// Puts an action into the directory `path` of the workspace.
    pub(super) fn put_local_action(&self, path: &str, files: &[(&str, &str)]) {
        put_files(&self.fix.ws.join(path), files);
    }

    /// Runs `stage` of `step` as a step of the workflow.
    pub(super) async fn run(&mut self, step: &Step, stage: Stage) -> (ActionRan, CaptureSink) {
        prepare_step_context(step, &self.body, &self.env, &mut self.contexts, None).unwrap();
        let loaded = load_action(&mut self.store, &step.reference, &self.fix.ws).unwrap();
        let client = reqwest::Client::new();
        let mut host = make_host(&self.fix, &client);
        host.container = None;
        host.container_id = None;
        if self.without_containers {
            host.allow_docker_actions = false;
            host.is_linux = false;
        }
        let mut job = new_script_job(&self.body);
        job.env = std::mem::take(&mut self.env);
        job.step_states = std::mem::take(&mut self.states);
        let signal = pin!(std::future::pending::<()>());
        let mut cancel = Cancel::new(signal);
        let mut sink = CaptureSink::default();
        let mut libc = None;
        let seen = self.fix.ws.join("seen");
        let cancelling = async {
            while self.cancelled && !seen.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            if self.cancelled {
                tell(&self.fix.stop, Stop::Cancel);
            }
            std::future::pending().await
        };
        let running = run_action(
            &host,
            &mut job,
            &mut self.store,
            &mut self.contexts,
            step,
            stage,
            StepIds {
                record_id: &step.id,
                state_id: &step.id,
                base_display_name: "outer",
            },
            &loaded,
            &mut libc,
            &mut cancel,
            &mut sink,
        );
        let ran = tokio::select! {
            ran = running => ran,
            ran = cancelling => ran,
        };
        self.env = job.env;
        self.states = job.step_states;
        (ran, sink)
    }

    /// Runs the main stage of `step`, which must succeed.
    pub(super) async fn run_main(&mut self, step: &Step) -> ActionRan {
        let (ran, sink) = self.run(step, Stage::Main).await;
        assert_eq!(ran.ran.outcome, Outcome::Succeeded, "{:?}", sink.errors);
        ran
    }

    /// The lines the children wrote.
    pub(super) fn seen(&self) -> Vec<String> {
        let text = fs::read_to_string(self.fix.ws.join("seen")).unwrap();
        text.lines().map(str::to_owned).collect()
    }

    /// `steps.outer.outputs.<name>`.
    fn output(&self, name: &str) -> String {
        let mut value = self.contexts.get("steps");
        for key in ["outer", "outputs", name] {
            let Some(ContextData::Dictionary(pairs)) = value else {
                panic!("no {key} in {value:?}");
            };
            value = pairs
                .iter()
                .find(|(name, _)| name == key)
                .and_then(|(_, value)| value.as_ref());
        }
        let Some(ContextData::String(text)) = value else {
            panic!("{name} is {value:?}");
        };
        text.clone()
    }
}

fn put_files(dir: &Path, files: &[(&str, &str)]) {
    fs::create_dir_all(dir).unwrap();
    for (file, text) in files {
        fs::write(dir.join(file), text).unwrap();
    }
}

pub(super) fn text(value: &str) -> Token {
    Token::new(TokenValue::String(value.to_owned()))
}

pub(super) fn expression(value: &str) -> Token {
    Token::new(TokenValue::Expression(value.to_owned()))
}

pub(super) fn mapping(pairs: Vec<(&str, Token)>) -> Token {
    let pairs = pairs
        .into_iter()
        .map(|(name, value)| (text(name), value))
        .collect();
    Token::new(TokenValue::Mapping(pairs))
}

/// The workflow step `outer` that uses the action `name` at `git_ref`.
pub(super) fn outer(
    name: &str,
    git_ref: &str,
    inputs: Option<Token>,
    environment: Option<Token>,
) -> Step {
    Step {
        id: "outer-id".to_owned(),
        name: Some("outer".to_owned()),
        context_name: Some("outer".to_owned()),
        display_name: None,
        display_name_token: None,
        condition: "success()".to_owned(),
        continue_on_error: None,
        timeout_in_minutes: None,
        reference: StepReference::Repository {
            name: Some(name.to_owned()),
            git_ref: Some(git_ref.to_owned()),
            repository_type: Some("GitHub".to_owned()),
            path: None,
        },
        environment,
        inputs,
        background: false,
    }
}

/// The workflow step `outer` that uses the action in the directory `path` of
/// the workspace.
pub(super) fn local_outer(path: &str) -> Step {
    Step {
        reference: StepReference::Repository {
            name: None,
            git_ref: None,
            repository_type: Some("self".to_owned()),
            path: Some(path.to_owned()),
        },
        ..outer("", "", None, None)
    }
}

/// A Node.js action whose scripts write their name, their input, and the
/// variables that name the action.
const JS_ACTION: [(&str, &str); 2] = [
    (
        "action.yml",
        "name: JS\ninputs:\n  value:\n    default: ''\nruns:\n  using: node24\n  main: main.js\n",
    ),
    (
        "main.js",
        "echo \"js|$INPUT_VALUE|$GITHUB_ACTION_REPOSITORY@$GITHUB_ACTION_REF|$GITHUB_ACTION|$GITHUB_ACTION_PATH\" >> \"$GITHUB_WORKSPACE/seen\"\n",
    ),
];

/// A `run` child that writes `name`, what its `env` sees, what its script
/// sees, and the variables that name the action.
fn run_child(name: &str) -> String {
    format!(
        "    - shell: sh
      env:
        SEEN: ${{{{ github.action_repository }}}}@${{{{ github.action_ref }}}}
      run: echo \"{name}|$SEEN|[${{{{ github.action_repository }}}}]|$GITHUB_ACTION_REPOSITORY@$GITHUB_ACTION_REF|$GITHUB_ACTION|$GITHUB_ACTION_PATH\" >> \"$GITHUB_WORKSPACE/seen\"
"
    )
}

#[tokio::test(flavor = "current_thread")]
async fn the_children_of_a_composite_see_which_action_they_belong_to() {
    let mut bench = Bench::new(&[]);
    let yaml = format!(
        "name: Probe
inputs:
  own:
    default: ''
outputs:
  own:
    value: ${{{{ github.action_repository }}}}@${{{{ github.action_ref }}}}|${{{{ github.action_path }}}}|${{{{ github.action_status }}}}
  input:
    value: ${{{{ inputs.own }}}}
runs:
  using: composite
  steps:
{}    - uses: owner/js@js-sha
      with:
        value: ${{{{ github.action_repository }}}}
{}",
        run_child("first"),
        run_child("last"),
    );
    bench.put_action("owner/probe", "probe-sha", &[("action.yml", &yaml)]);
    bench.put_action("owner/js", "js-sha", &JS_ACTION);
    // What the step before it left.
    for name in ["action_repository", "action_ref"] {
        let stale = ContextData::String("stale".to_owned());
        bench.contexts.set_github(name, Some(stale));
    }
    let own = mapping(vec![("own", expression("github.action_repository"))]);
    bench
        .run_main(&outer("owner/probe", "probe-sha", Some(own), None))
        .await;

    let dir = bench.action_dir("owner/probe", "probe-sha");
    let dir = dir.display();
    assert_eq!(
        bench.seen(),
        [
            format!("first|owner/probe@probe-sha|[]|@|outer|{dir}"),
            format!("js|owner/js|owner/js@js-sha|outer|{dir}"),
            format!("last|owner/probe@probe-sha|[]|@|outer|{dir}"),
        ]
    );
    assert_eq!(bench.output("own"), "owner/probe@probe-sha||");
    assert_eq!(bench.output("input"), "owner/probe");
}

/// Only `cancelled()` asks for the job. The other functions ask for the
/// composite action, which no child failed.
#[tokio::test(flavor = "current_thread")]
async fn a_local_composite_tells_that_the_image_of_a_child_is_not_prepared() {
    let mut bench = Bench::new(&[]);
    bench.without_containers = true;
    let manifest =
        "name: Local\nruns:\n  using: composite\n  steps:\n    - uses: docker://alpine:3.20\n";
    bench.put_local_action("local", &[("action.yml", manifest)]);
    let (ran, sink) = bench.run(&local_outer("local"), Stage::Main).await;
    assert_ne!(ran.ran.outcome, Outcome::Succeeded);
    let line = "Container action is only supported on Linux, skip pull and build docker images.";
    let told: Vec<_> = sink.outputs.iter().filter(|text| *text == line).collect();
    assert_eq!(told.len(), 1, "{:?}", sink.outputs);
    let error = "Container action is only supported on Linux";
    assert!(
        sink.errors.iter().any(|text| text == error),
        "{:?}",
        sink.errors
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_child_of_a_cancelled_job_sees_that_it_is_cancelled() {
    let children = ["cancelled()", "success()", "failure()"].map(|condition| {
        format!("    - if: {condition}\n      shell: sh\n      run: echo \"$DEPTH {condition}\" >> \"$GITHUB_WORKSPACE/seen\"\n")
    });
    let children = children.concat();
    let nested = format!("name: Nested\nruns:\n  using: composite\n  steps:\n{children}")
        .replace("$DEPTH", "in");
    let probe = format!(
        "name: Probe\nruns:\n  using: composite\n  steps:\n{children}    - if: cancelled()\n      uses: owner/nested@v1\n"
    )
    .replace("$DEPTH", "out");
    let cases = [
        (
            JobStatus::Cancelled,
            &[
                "out cancelled()",
                "out success()",
                "in cancelled()",
                "in success()",
            ][..],
        ),
        (JobStatus::Failure, &["out success()"]),
        (JobStatus::Success, &["out success()"]),
    ];
    for (status, expected) in cases {
        let mut bench = Bench::new(&[]);
        bench.put_action("owner/nested", "v1", &[("action.yml", &nested)]);
        bench.put_action("owner/probe", "v1", &[("action.yml", &probe)]);
        bench.contexts.set_job_status(status);
        bench
            .run_main(&outer("owner/probe", "v1", None, None))
            .await;
        assert_eq!(bench.seen(), expected, "{status:?}");
    }
}

/// An action that names an old version still runs, and no variable of the
/// workflow brings that version back.
#[tokio::test(flavor = "current_thread")]
async fn every_javascript_action_runs_on_node24() {
    let mut bench = Bench::new(&[]);
    bench.env = [
        "ACTIONS_ALLOW_USE_UNSECURE_NODE_VERSION",
        "FORCE_JAVASCRIPT_ACTIONS_TO_NODE24",
    ]
    .map(|name| (name.to_owned(), "true".to_owned()))
    .to_vec();
    let [(manifest, yaml), script] = JS_ACTION;
    let versions = ["node12", "node16", "node20", "node24"];
    for version in versions {
        let yaml = yaml.replace("node24", version);
        bench.put_action("owner/js", version, &[(manifest, &yaml), script]);
        let step = outer("owner/js", version, None, None);
        let (ran, sink) = bench.run(&step, Stage::Main).await;
        assert_eq!(ran.ran.outcome, Outcome::Succeeded, "{version}");
        assert_eq!(sink.warnings, [] as [String; 0], "{version}");
        let runtime = ran.telemetry_type.unwrap();
        assert!(runtime.starts_with("node24"), "{version}: {runtime}");
    }
    assert_eq!(bench.seen().len(), versions.len());
}

/// Runs `owner/probe`, which uses the composite `owner/nested`.
async fn run_nested(variables: &[(&str, &str)]) -> Bench {
    let mut bench = Bench::new(variables);
    let nested = format!(
        "name: Nested
inputs:
  value:
    default: ''
outputs:
  own:
    value: ${{{{ inputs.value }}}}|${{{{ github.action_repository }}}}@${{{{ github.action_ref }}}}|${{{{ github.action_path }}}}
runs:
  using: composite
  steps:
{}",
        run_child("inner"),
    );
    let probe = format!(
        "name: Probe
outputs:
  nested:
    value: ${{{{ steps.nested.outputs.own }}}}
runs:
  using: composite
  steps:
    - uses: owner/nested@nested-sha
      id: nested
      with:
        value: ${{{{ github.action_repository }}}}
{}",
        run_child("after"),
    );
    bench.put_action("owner/nested", "nested-sha", &[("action.yml", &nested)]);
    bench.put_action("owner/probe", "probe-sha", &[("action.yml", &probe)]);
    bench
        .run_main(&outer("owner/probe", "probe-sha", None, None))
        .await;
    bench
}

#[tokio::test(flavor = "current_thread")]
async fn the_children_of_a_nested_composite_see_the_action_of_the_workflow_step() {
    for variables in [&[][..], &[("actions_fix_embedded_github_context", "false")]] {
        let bench = run_nested(variables).await;
        assert_nested(&bench, "owner/probe@probe-sha");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn the_children_of_a_nested_composite_see_that_action_when_the_job_asks_for_it() {
    let bench = run_nested(&[("actions_fix_embedded_github_context", "true")]).await;
    assert_nested(&bench, "owner/nested@nested-sha");
}

/// Checks what [`run_nested`] left, where the child of the nested composite
/// starts with the action `inner`.
fn assert_nested(bench: &Bench, inner: &str) {
    let probe = bench.action_dir("owner/probe", "probe-sha");
    let nested = bench.action_dir("owner/nested", "nested-sha");
    let (probe, nested) = (probe.display(), nested.display());
    assert_eq!(
        bench.seen(),
        [
            format!("inner|{inner}|[]|@|outer|{nested}"),
            format!("after|owner/probe@probe-sha|[]|@|outer|{probe}"),
        ]
    );
    // The nested composite itself knows its own name.
    assert_eq!(
        bench.output("nested"),
        format!("owner/nested|owner/nested@nested-sha|{probe}")
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_child_sees_the_variables_that_the_children_before_it_set() {
    let mut bench = Bench::new(&[]);
    bench.env = vec![("GLOBAL".to_owned(), "old".to_owned())];
    bench.put_action(
        "owner/nested",
        "nested-sha",
        &[(
            "action.yml",
            r#"name: Nested
runs:
  using: composite
  steps:
    - shell: sh
      run: echo "nested|$GLOBAL|$OWN|$NESTED|$CHILD" >> "$GITHUB_WORKSPACE/seen"
"#,
        )],
    );
    bench.put_action(
        "owner/probe",
        "probe-sha",
        &[(
            "action.yml",
            r#"name: Probe
outputs:
  global:
    value: ${{ env.GLOBAL }}
  own:
    value: ${{ env.OWN }}
runs:
  using: composite
  steps:
    - shell: sh
      env:
        CHILD: child
      run: |
        echo "GLOBAL=new" >> "$GITHUB_ENV"
        echo "OWN=other" >> "$GITHUB_ENV"
    - shell: sh
      run: echo "run|$GLOBAL|${{ env.GLOBAL }}|$OWN|$CHILD" >> "$GITHUB_WORKSPACE/seen"
    - uses: owner/nested@nested-sha
      env:
        NESTED: nested
"#,
        )],
    );
    let own = mapping(vec![("OWN", text("own"))]);
    bench
        .run_main(&outer("owner/probe", "probe-sha", None, Some(own)))
        .await;

    // The `env` of the workflow step wins over what a child writes.
    assert_eq!(bench.seen(), ["run|new|new|own|", "nested|new|own|nested|"]);
    // The composite itself keeps the environment it started with.
    assert_eq!(bench.output("global"), "old");
    assert_eq!(bench.output("own"), "own");
}
