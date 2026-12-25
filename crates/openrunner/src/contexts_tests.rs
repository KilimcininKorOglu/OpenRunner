use openrunner_protocol::github::Secret;
use openrunner_protocol::job_message::{ContextData, JobBody, VariableValue};
use openrunner_worker::env_names::EnvNames;

use super::{JobContexts, RunnerFacts, StepResult, upper_invariant};

const UPPER_INVARIANT: &str = include_str!("../../../tests/fixtures/unicode/upper-invariant.txt");

type Pairs = Vec<(String, Option<ContextData>)>;
type Entry<'a> = (&'a str, Option<ContextData>);

fn text(value: &str) -> ContextData {
    ContextData::String(value.to_owned())
}

fn dict(pairs: &[Entry<'_>]) -> ContextData {
    ContextData::Dictionary(owned(pairs))
}

fn owned(pairs: &[Entry<'_>]) -> Pairs {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect()
}

fn plain(name: &str, value: &str) -> (String, VariableValue) {
    (name.to_owned(), VariableValue::Plain(value.to_owned()))
}

fn secret(name: &str, value: &str) -> (String, VariableValue) {
    let value = VariableValue::Secret(Secret::new(value.to_owned()));
    (name.to_owned(), value)
}

fn body(contexts: &[Entry<'_>], variables: Vec<(String, VariableValue)>) -> JobBody {
    JobBody {
        context_data: owned(contexts),
        variables,
        ..JobBody::default()
    }
}

fn github_only() -> JobBody {
    body(&[("github", Some(dict(&[])))], Vec::new())
}

fn names(contexts: &JobContexts) -> Vec<String> {
    contexts
        .values
        .iter()
        .map(|(name, _)| name.clone())
        .collect()
}

fn pairs_of(contexts: &JobContexts, name: &str) -> Pairs {
    match contexts.get(name) {
        Some(ContextData::Dictionary(pairs) | ContextData::CaseSensitiveDictionary(pairs)) => {
            pairs.clone()
        }
        other => panic!("{name} is not a dictionary: {other:?}"),
    }
}

fn keys(pairs: &Pairs) -> Vec<&str> {
    pairs.iter().map(|(key, _)| key.as_str()).collect()
}

const FACTS: RunnerFacts<'static> = RunnerFacts {
    name: "runner-1",
    os: "Linux",
    arch: "ARM64",
    tool_cache: "/srv/runner/_work/_tool",
    temp: "/srv/runner/_work/_temp",
    workspace: "/srv/runner/_work/repo",
};

#[test]
fn contexts_keep_the_message_order_then_secrets_runner_job_github_and_env() {
    let message = body(
        &[
            ("vars", Some(dict(&[]))),
            ("GitHub", Some(dict(&[]))),
            ("needs", Some(dict(&[]))),
        ],
        Vec::new(),
    );
    let contexts = JobContexts::from_message(&message).unwrap();
    let expected = ["vars", "GitHub", "needs", "secrets", "runner", "job", "env"];
    assert_eq!(names(&contexts), expected);
}

#[test]
fn a_repeated_message_context_keeps_its_first_place_and_the_last_value() {
    let message = body(
        &[
            ("matrix", Some(text("first"))),
            ("github", Some(dict(&[]))),
            ("MATRIX", Some(text("last"))),
        ],
        Vec::new(),
    );
    let contexts = JobContexts::from_message(&message).unwrap();
    assert_eq!(names(&contexts)[..2], ["matrix", "github"]);
    assert_eq!(contexts.get("matrix"), Some(&text("last")));
}

#[test]
fn secrets_hold_the_secret_variables_without_the_job_tokens() {
    let message = body(
        &[("github", Some(dict(&[])))],
        vec![
            plain("PLAIN", "seen"),
            secret("MY_SECRET", "hidden"),
            secret("System.GitHub.Token", "token"),
            secret("SYSTEM.ACCESSTOKEN", "access"),
            secret("  ", "blank"),
        ],
    );
    let contexts = JobContexts::from_message(&message).unwrap();
    assert_eq!(
        pairs_of(&contexts, "secrets"),
        owned(&[("MY_SECRET", Some(text("hidden")))])
    );
}

#[test]
fn github_starts_with_the_token_and_job_and_the_message_pairs_win() {
    let message = body(
        &[(
            "github",
            Some(dict(&[
                ("repository", Some(text("octo/demo"))),
                ("Job", Some(text("from-message"))),
            ])),
        )],
        vec![
            secret("system.github.token", "job-token"),
            plain("system.github.job", "build"),
        ],
    );
    let contexts = JobContexts::from_message(&message).unwrap();
    let expected = owned(&[
        ("token", Some(text("job-token"))),
        ("job", Some(text("from-message"))),
        ("repository", Some(text("octo/demo"))),
    ]);
    assert_eq!(pairs_of(&contexts, "github"), expected);
}

#[test]
fn github_has_an_empty_token_and_no_job_without_those_variables() {
    let message = body(
        &[("github", Some(dict(&[])))],
        vec![plain("system.github.job", "")],
    );
    let contexts = JobContexts::from_message(&message).unwrap();
    let expected = owned(&[("token", Some(text("")))]);
    assert_eq!(pairs_of(&contexts, "github"), expected);
}

#[test]
fn job_copies_the_message_job_and_a_null_job_gives_an_empty_one() {
    let job = dict(&[("check_run_id", Some(text("7")))]);
    let message = body(
        &[("github", Some(dict(&[]))), ("job", Some(job))],
        Vec::new(),
    );
    let contexts = JobContexts::from_message(&message).unwrap();
    let expected = owned(&[("check_run_id", Some(text("7")))]);
    assert_eq!(pairs_of(&contexts, "job"), expected);
    let message = body(&[("github", Some(dict(&[]))), ("job", None)], Vec::new());
    let contexts = JobContexts::from_message(&message).unwrap();
    assert_eq!(pairs_of(&contexts, "job"), Pairs::new());
}

#[test]
fn a_message_without_a_github_dictionary_is_refused() {
    let case_sensitive = ContextData::CaseSensitiveDictionary(Vec::new());
    let cases: [(&[Entry<'_>], &str); 5] = [
        (&[], "contextData.github"),
        (&[("github", None)], "contextData.github"),
        (&[("github", Some(text("x")))], "contextData.github"),
        (&[("github", Some(case_sensitive))], "contextData.github"),
        (
            &[("github", Some(dict(&[]))), ("job", Some(text("x")))],
            "contextData.job",
        ),
    ];
    for (contexts, path) in cases {
        let error = JobContexts::from_message(&body(contexts, Vec::new()))
            .err()
            .unwrap_or_else(|| panic!("{contexts:?} was accepted"));
        assert_eq!(error.path, path, "{contexts:?}");
    }
}

fn debug_of(variables: Vec<(String, VariableValue)>, vars: Option<ContextData>) -> Option<bool> {
    let message = body(&[("github", Some(dict(&[]))), ("vars", vars)], variables);
    let debug = ("debug".to_owned(), Some(text("1")));
    JobContexts::from_message(&message)
        .ok()
        .map(|contexts| pairs_of(&contexts, "runner").contains(&debug))
}

#[test]
fn step_debug_reads_the_variable_as_a_boolean() {
    let cases = [
        ("true", true),
        ("True", true),
        (" \tTRUE\0 ", true),
        ("1", false),
        ("yes", false),
        ("false", false),
        ("tru e", false),
    ];
    for (value, debug) in cases {
        let variables = vec![plain("actions_step_debug", value)];
        assert_eq!(debug_of(variables, None), Some(debug), "{value:?}");
    }
}

#[test]
fn step_debug_falls_back_to_a_vars_string_only_without_the_variable() {
    let on = dict(&[("ACTIONS_STEP_DEBUG", Some(text("true")))]);
    assert_eq!(debug_of(Vec::new(), Some(on.clone())), Some(true));
    let variables = vec![plain("ACTIONS_STEP_DEBUG", "false")];
    assert_eq!(debug_of(variables, Some(on)), Some(false));
    let boolean = dict(&[("ACTIONS_STEP_DEBUG", Some(ContextData::Boolean(true)))]);
    assert_eq!(debug_of(Vec::new(), Some(boolean)), Some(false));
}

#[test]
fn a_vars_key_held_twice_is_refused_only_when_vars_is_looked_up() {
    let twice = dict(&[("name", Some(text("a"))), ("NAME", Some(text("b")))]);
    assert_eq!(debug_of(Vec::new(), Some(twice.clone())), None);
    let only_step = vec![plain("ACTIONS_STEP_DEBUG", "true")];
    assert_eq!(debug_of(only_step, Some(twice.clone())), None);
    let both = vec![
        plain("ACTIONS_STEP_DEBUG", "true"),
        plain("ACTIONS_RUNNER_DEBUG", "true"),
    ];
    assert_eq!(debug_of(both, Some(twice)), Some(true));
}

#[test]
fn runner_gets_the_host_facts_in_order() {
    let message = body(
        &[("github", Some(dict(&[])))],
        vec![
            plain("ACTIONS_STEP_DEBUG", "true"),
            plain("system.runnerEnvironment", ""),
        ],
    );
    let mut contexts = JobContexts::from_message(&message).unwrap();
    contexts.add_host(&message, &FACTS, "/srv/runner/_work/repo/repo");
    let runner = pairs_of(&contexts, "runner");
    let expected = [
        "debug",
        "os",
        "arch",
        "name",
        "environment",
        "tool_cache",
        "temp",
        "workspace",
    ];
    assert_eq!(keys(&runner), expected);
    assert_eq!(runner[1].1, Some(text("Linux")));
    assert_eq!(runner[4].1, Some(text("")));
    let github = pairs_of(&contexts, "github");
    let workspace = (
        "workspace".to_owned(),
        Some(text("/srv/runner/_work/repo/repo")),
    );
    assert_eq!(github.last(), Some(&workspace));
}

#[test]
fn runner_has_no_environment_without_the_variable() {
    let message = github_only();
    let mut contexts = JobContexts::from_message(&message).unwrap();
    contexts.add_host(&message, &FACTS, "/w");
    let runner = pairs_of(&contexts, "runner");
    assert_eq!(
        keys(&runner),
        ["os", "arch", "name", "tool_cache", "temp", "workspace"]
    );
}

#[test]
fn step_variables_export_allowed_github_strings_and_booleans_then_runner() {
    let github = dict(&[
        ("Ref", Some(text("refs/heads/example"))),
        ("event", Some(dict(&[]))),
        ("run_id", Some(ContextData::Number(5.0))),
        ("ref_protected", Some(ContextData::Boolean(false))),
        ("secret_source", Some(text("Actions"))),
        ("\u{17F}ha", Some(text("not allowed"))),
    ]);
    let message = body(
        &[("github", Some(github))],
        vec![secret("system.github.token", "job-token")],
    );
    let mut contexts = JobContexts::from_message(&message).unwrap();
    contexts.set_runner("os", "Linux");
    let expected = vec![
        ("GITHUB_REF".to_owned(), "refs/heads/example".to_owned()),
        ("GITHUB_REF_PROTECTED".to_owned(), "false".to_owned()),
        ("RUNNER_OS".to_owned(), "Linux".to_owned()),
    ];
    assert_eq!(contexts.step_variables(), expected);
}

#[test]
fn step_variables_follow_the_context_order() {
    let message = body(
        &[
            ("runner", Some(dict(&[]))),
            ("github", Some(dict(&[("sha", Some(text("abc")))]))),
        ],
        Vec::new(),
    );
    let mut contexts = JobContexts::from_message(&message).unwrap();
    contexts.set_runner("temp", "/t");
    let expected = vec![
        ("RUNNER_TEMP".to_owned(), "/t".to_owned()),
        ("GITHUB_SHA".to_owned(), "abc".to_owned()),
    ];
    assert_eq!(contexts.step_variables(), expected);
}

#[test]
fn upper_invariant_matches_the_recorded_table_for_every_scalar_value() {
    let mut changed = std::collections::HashMap::new();
    for line in UPPER_INVARIANT
        .lines()
        .filter(|line| !line.starts_with('#'))
    {
        let (from, to) = line.split_once(';').unwrap();
        let from = char::from_u32(u32::from_str_radix(from, 16).unwrap()).unwrap();
        let to: String = to
            .split(' ')
            .map(|hex| char::from_u32(u32::from_str_radix(hex, 16).unwrap()).unwrap())
            .collect();
        changed.insert(from, to);
    }
    for c in (0..=0x10_FFFF).filter_map(char::from_u32) {
        let expected = changed.get(&c).cloned().unwrap_or_else(|| c.to_string());
        assert_eq!(
            upper_invariant(&c.to_string()),
            expected,
            "U+{:04X}",
            u32::from(c)
        );
    }
}

#[test]
fn env_keys_compare_exactly_and_each_step_starts_with_an_empty_env() {
    let mut contexts = JobContexts::with_names(&github_only(), EnvNames::Exact).unwrap();
    contexts.set_env("NAME", "upper");
    contexts.set_env("name", "lower");
    contexts.set_env("NAME", "again");
    let expected = owned(&[("NAME", Some(text("again"))), ("name", Some(text("lower")))]);
    assert_eq!(pairs_of(&contexts, "env"), expected);
    assert!(matches!(
        contexts.get("env"),
        Some(ContextData::CaseSensitiveDictionary(_))
    ));
    contexts.clear_env();
    assert_eq!(pairs_of(&contexts, "env"), Pairs::new());
}

#[test]
fn env_keys_without_case_keep_the_first_spelling_and_the_last_value() {
    let mut contexts = JobContexts::with_names(&github_only(), EnvNames::IgnoreCase).unwrap();
    contexts.set_env("Name", "job");
    contexts.set_step_env("NAME", "step");
    let expected = owned(&[("Name", Some(text("step")))]);
    assert_eq!(pairs_of(&contexts, "env"), expected);
    assert!(contexts.is_step_env("NAME"));
    assert!(!contexts.is_step_env("Name"));
    contexts.clear_env();
    contexts.set_env("name", "next");
    contexts.set_env("NAME", "last");
    let expected = owned(&[("name", Some(text("last")))]);
    assert_eq!(pairs_of(&contexts, "env"), expected);
}

fn step_record(outcome: &str, conclusion: &str) -> ContextData {
    dict(&[
        ("outputs", Some(dict(&[]))),
        ("outcome", Some(text(outcome))),
        ("conclusion", Some(text(conclusion))),
    ])
}

#[test]
fn steps_record_outputs_outcome_and_conclusion_after_env() {
    let mut contexts = JobContexts::from_message(&github_only()).unwrap();
    contexts.open_steps();
    contexts.set_step_result("build", StepResult::Failure, StepResult::Success);
    contexts.set_step_result("BUILD", StepResult::Success, StepResult::Success);
    contexts.set_step_result("", StepResult::Success, StepResult::Success);
    contexts.set_step_result("__run", StepResult::Success, StepResult::Success);
    assert_eq!(names(&contexts).last().map(String::as_str), Some("steps"));
    let expected = owned(&[("build", Some(step_record("success", "success")))]);
    assert_eq!(pairs_of(&contexts, "steps"), expected);
}

#[test]
fn step_results_are_written_in_lower_case() {
    let mut contexts = JobContexts::from_message(&github_only()).unwrap();
    contexts.set_step_result("a", StepResult::Cancelled, StepResult::Skipped);
    let expected = owned(&[("a", Some(step_record("cancelled", "skipped")))]);
    assert_eq!(pairs_of(&contexts, "steps"), expected);
}

#[test]
fn resolved_for_container_translates_github_and_runner_strings_recursively() {
    let event = ContextData::Dictionary(
        vec![
            ("path", Some(text("/host/work/file"))),
            ("empty", Some(text(""))),
            ("count", Some(ContextData::Number(2.0))),
            (
                "items",
                Some(ContextData::Array(vec![Some(text("/host/work/in-array"))])),
            ),
            (
                "exact",
                Some(ContextData::CaseSensitiveDictionary(vec![
                    ("a".to_owned(), Some(text("/host/work/a"))),
                    ("A".to_owned(), Some(text("/host/work/A"))),
                ])),
            ),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect(),
    );
    let github = dict(&[
        ("workspace", Some(text("/host/work/repo"))),
        ("host-workspace", Some(text("/host/work/repo"))),
        ("event", Some(event)),
    ]);
    let message = body(
        &[
            ("github", Some(github)),
            (
                "vars",
                Some(dict(&[("dir", Some(text("/host/work/vars")))])),
            ),
        ],
        Vec::new(),
    );
    let Ok(mut contexts) = JobContexts::from_message(&message) else {
        panic!("valid contexts");
    };
    contexts.set_runner("temp", "/host/work/_temp");
    contexts.set_env("DIR", "/host/work/env");

    let resolved = contexts.resolved_for_container(&|value| value.replace("/host/work", "/__w"));

    let github_resolved = pairs_of(&resolved, "github");
    assert_eq!(github_resolved[1].1, Some(text("/__w/repo")));
    assert_eq!(github_resolved[2].1, Some(text("/host/work/repo")));
    let Some(ContextData::Dictionary(event_pairs)) = &github_resolved[3].1 else {
        panic!("expected event dictionary");
    };
    assert_eq!(event_pairs[0].1, Some(text("/__w/file")));
    assert_eq!(event_pairs[1].1, Some(text("")));
    assert_eq!(
        event_pairs[3].1,
        Some(ContextData::Array(vec![Some(text("/host/work/in-array"))]))
    );
    assert!(matches!(
        event_pairs[4].1,
        Some(ContextData::CaseSensitiveDictionary(ref inner))
            if inner[0].1 == Some(text("/__w/a")) && inner[1].1 == Some(text("/__w/A"))
    ));
    assert_eq!(pairs_of(&resolved, "runner")[0].1, Some(text("/__w/_temp")));
    assert_eq!(
        pairs_of(&resolved, "vars")[0].1,
        Some(text("/host/work/vars"))
    );
    assert_eq!(
        pairs_of(&resolved, "env")[0].1,
        Some(text("/host/work/env"))
    );
    assert_eq!(
        pairs_of(&contexts, "github")[1].1,
        Some(text("/host/work/repo"))
    );

    let upper_message = body(
        &[(
            "github",
            Some(dict(&[("HOST-WORKSPACE", Some(text("/host/work/repo")))])),
        )],
        Vec::new(),
    );
    let Ok(upper_contexts) = JobContexts::from_message(&upper_message) else {
        panic!("valid upper contexts");
    };
    let upper_resolved =
        upper_contexts.resolved_for_container(&|value| value.replace("/host/work", "/__w"));
    assert_eq!(
        pairs_of(&upper_resolved, "github")[1].1,
        Some(text("/__w/repo"))
    );
}

#[test]
fn step_debug_helper_reflects_runner_debug_context() {
    let off = JobContexts::from_message(&github_only());
    let Ok(off) = off else {
        panic!("valid contexts");
    };
    assert!(!off.step_debug());

    let message = body(
        &[("github", Some(dict(&[])))],
        vec![plain("ACTIONS_STEP_DEBUG", "true")],
    );
    let Ok(on) = JobContexts::from_message(&message) else {
        panic!("valid debug contexts");
    };
    assert!(on.step_debug());
}

#[test]
fn set_job_status_writes_lowercase_job_status_strings() {
    let Ok(mut contexts) = JobContexts::from_message(&github_only()) else {
        panic!("valid contexts");
    };
    let cases = [
        (openrunner_expr::JobStatus::Success, "success"),
        (openrunner_expr::JobStatus::Failure, "failure"),
        (openrunner_expr::JobStatus::Cancelled, "cancelled"),
        (openrunner_expr::JobStatus::Skipped, "skipped"),
    ];
    for (status, expected) in cases {
        contexts.set_job_status(status);
        let job = pairs_of(&contexts, "job");
        let Some((_, Some(value))) = job.iter().find(|(key, _)| key == "status") else {
            panic!("missing job.status");
        };
        assert_eq!(value, &text(expected));
    }
}

#[test]
fn add_host_sets_host_workspace_only_when_container_path_flag_is_enabled() {
    let facts = RunnerFacts {
        name: "runner",
        os: "Linux",
        arch: "ARM64",
        tool_cache: "/tools",
        temp: "/work/_temp",
        workspace: "/work/repo",
    };

    let without_flag = github_only();
    let Ok(mut ctx_without) = JobContexts::from_message(&without_flag) else {
        panic!("valid contexts");
    };
    ctx_without.add_host(&without_flag, &facts, "/work/repo/repo");
    assert!(
        !pairs_of(&ctx_without, "github")
            .iter()
            .any(|(key, _)| key == "host-workspace")
    );

    let with_flag = body(
        &[("github", Some(dict(&[])))],
        vec![plain(
            crate::contexts::USE_CONTAINER_PATH_FOR_TEMPLATE,
            "true",
        )],
    );
    let Ok(mut ctx_with) = JobContexts::from_message(&with_flag) else {
        panic!("valid contexts");
    };
    ctx_with.add_host(&with_flag, &facts, "/work/repo/repo");
    let github = pairs_of(&ctx_with, "github");
    assert!(
        github
            .iter()
            .any(|(k, v)| k == "host-workspace" && *v == Some(text("/work/repo/repo"))),
        "{github:?}"
    );
    assert!(
        github
            .iter()
            .any(|(k, v)| k == "workspace" && *v == Some(text("/work/repo/repo"))),
        "{github:?}"
    );
}

#[test]
fn set_step_output_writes_outputs_preserves_across_result_and_formats_reference() {
    let Ok(mut contexts) = JobContexts::from_message(&github_only()) else {
        panic!("valid contexts");
    };
    contexts.open_steps();
    assert_eq!(contexts.set_step_output("", "a", "1"), None);
    assert_eq!(contexts.set_step_output("__pre", "a", "1"), None);
    assert_eq!(
        contexts.set_step_output("build", "ver_1", "1.0.0"),
        Some("steps.build.outputs.ver_1".to_owned())
    );
    assert_eq!(
        contexts.set_step_output("build", "my-key", "val"),
        Some("steps['build']['outputs']['my-key']".to_owned())
    );
    contexts.set_step_result("build", StepResult::Success, StepResult::Success);
    let steps = pairs_of(&contexts, "steps");
    let Some((_, Some(ContextData::Dictionary(build)))) = steps.iter().find(|(k, _)| k == "build")
    else {
        panic!("missing build step");
    };
    let Some((_, Some(ContextData::Dictionary(outputs)))) =
        build.iter().find(|(k, _)| k == "outputs")
    else {
        panic!("missing build outputs");
    };
    assert!(
        outputs
            .iter()
            .any(|(k, v)| k == "ver_1" && *v == Some(text("1.0.0")))
    );
    assert!(
        outputs
            .iter()
            .any(|(k, v)| k == "my-key" && *v == Some(text("val")))
    );
}

#[test]
fn all_eleven_contexts_and_host_workspace_hash_files_evaluate_together() {
    let Ok(dir) = tempfile::TempDir::new() else {
        panic!("create tempdir");
    };
    assert!(std::fs::write(dir.path().join("Cargo.lock"), b"lockdata").is_ok());
    let host_ws = dir.path().to_string_lossy().into_owned();

    let message = body(
        &[
            (
                "github",
                Some(dict(&[("event_name", Some(text("workflow_dispatch")))])),
            ),
            ("vars", Some(dict(&[("ENV_NAME", Some(text("staging")))]))),
            ("job", Some(dict(&[]))),
            (
                "strategy",
                Some(dict(&[("job-index", Some(ContextData::Number(1.0)))])),
            ),
            ("matrix", Some(dict(&[("os", Some(text("ubuntu")))]))),
            (
                "needs",
                Some(dict(&[(
                    "lint",
                    Some(dict(&[("result", Some(text("success")))])),
                )])),
            ),
            ("inputs", Some(dict(&[("tag", Some(text("v2")))]))),
        ],
        vec![
            secret("DEPLOY_SECRET", "top-secret"),
            plain(crate::contexts::USE_CONTAINER_PATH_FOR_TEMPLATE, "true"),
        ],
    );
    let Ok(mut contexts) = JobContexts::from_message(&message) else {
        panic!("valid message contexts");
    };
    let facts = RunnerFacts {
        name: "r1",
        os: "Linux",
        arch: "ARM64",
        tool_cache: "/tools",
        temp: "/work/_temp",
        workspace: "/work/repo",
    };
    contexts.add_host(&message, &facts, &host_ws);
    contexts.set_job_status(openrunner_expr::JobStatus::Success);
    contexts.set_env("APP", "openrunner");
    contexts.open_steps();
    contexts.set_step_output("prep", "ready", "yes");

    let resolved = contexts.resolved_for_container(&|p| p.replace(&host_ws, "/__w/repo/repo"));
    let template_ctx = resolved.contexts();
    let templates = openrunner_template::Templates::new(
        &[],
        &template_ctx,
        openrunner_template::Functions::Step,
    );
    let token = openrunner_protocol::job_message::Token::new(
        openrunner_protocol::job_message::TokenValue::Expression(
            "format('{0}|{1}|{2}|{3}|{4}|{5}|{6}|{7}|{8}|{9}|{10}|{11}', github.event_name, github.workspace, env.APP, vars.ENV_NAME, secrets.DEPLOY_SECRET, job.status, steps.prep.outputs.ready, runner.arch, matrix.os, strategy['job-index'], needs.lint.result, concat_or_hash)"
                .replace("concat_or_hash", "format('{0}:{1}', inputs.tag, hashFiles('Cargo.lock'))"),
        ),
    );
    let Ok(Some(rendered)) = templates.step_display_name(Some(&token)) else {
        panic!("render 11-context template");
    };
    assert_eq!(
        rendered,
        "workflow_dispatch|/__w/repo/repo|openrunner|staging|top-secret|success|yes|ARM64|ubuntu|1|success|v2:16c4bd80b05bc247a85e70258a972f0e05e9c50f9867f970e2d2dfe921621695"
    );
}

#[test]
fn job_container_and_services_populate_job_context_dictionaries() {
    let Ok(mut contexts) = JobContexts::from_message(&github_only()) else {
        panic!("valid contexts");
    };
    contexts.set_job_container_network("github_network_123");
    contexts.set_job_container_id("ctr_456");
    let ports = [
        openrunner_worker::container::PortMapping {
            host_port: "32768".to_owned(),
            container_port: "6379".to_owned(),
            protocol: "tcp".to_owned(),
        },
        openrunner_worker::container::PortMapping {
            host_port: "32768".to_owned(),
            container_port: "6379".to_owned(),
            protocol: "tcp".to_owned(),
        },
    ];
    contexts.set_job_service("redis", "svc_789", "github_network_123", &ports);

    let job = pairs_of(&contexts, "job");
    let Some((_, Some(ContextData::Dictionary(container)))) =
        job.iter().find(|(k, _)| k == "container")
    else {
        panic!("missing job.container dictionary: {job:?}");
    };
    assert_eq!(
        container.as_slice(),
        &[
            ("network".to_owned(), Some(text("github_network_123"))),
            ("id".to_owned(), Some(text("ctr_456"))),
        ]
    );
    let Some((_, Some(ContextData::Dictionary(services)))) =
        job.iter().find(|(k, _)| k == "services")
    else {
        panic!("missing job.services dictionary: {job:?}");
    };
    let Some((_, Some(ContextData::Dictionary(redis)))) =
        services.iter().find(|(k, _)| k == "redis")
    else {
        panic!("missing job.services.redis dictionary");
    };
    assert_eq!(redis[0], ("id".to_owned(), Some(text("svc_789"))));
    assert_eq!(
        redis[1],
        (
            "ports".to_owned(),
            Some(dict(&[("6379", Some(text("32768")))])),
        )
    );
    assert_eq!(
        redis[2],
        ("network".to_owned(), Some(text("github_network_123")))
    );
}

#[test]
fn add_host_sets_macos_runner_os_and_exports_runner_os_env() {
    let message = github_only();
    let Ok(mut contexts) = JobContexts::from_message(&message) else {
        panic!("valid contexts");
    };
    let facts = RunnerFacts {
        name: "mac-mini",
        os: "macOS",
        arch: "ARM64",
        tool_cache: "/Users/runner/_work/_tool",
        temp: "/Users/runner/_work/_temp",
        workspace: "/Users/runner/_work/repo",
    };
    contexts.add_host(&message, &facts, "/Users/runner/_work/repo/repo");
    let runner = pairs_of(&contexts, "runner");
    assert_eq!(runner[0], ("os".to_owned(), Some(text("macOS"))));
    assert_eq!(runner[1], ("arch".to_owned(), Some(text("ARM64"))));
    let vars = contexts.step_variables();
    assert!(vars.contains(&("RUNNER_OS".to_owned(), "macOS".to_owned())));
    assert!(vars.contains(&("RUNNER_ARCH".to_owned(), "ARM64".to_owned())));
}
