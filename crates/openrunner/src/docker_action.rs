//! Executes `using: docker` and `docker://` container action stages via the Docker CLI.

use std::fs;
use std::path::Path;

use openrunner_protocol::job_message::{Step, StepReference};
use openrunner_template::{DockerRuns, Functions, Templates};
use openrunner_worker::container::JobContainer;
use openrunner_worker::containers::{
    ActionRunArgs, action_build_arguments, action_run_arguments, is_dockerfile,
};
use openrunner_worker::process::{self, Cancel, Command, Ended};
use openrunner_worker::which;

use crate::action_exec::{ActionHost, Stage, StepIds, resolve_action_file_path};
use crate::actions::{ActionStore, LoadedAction};
use crate::contexts::JobContexts;
use crate::expression_log::ExpressionLog;
use crate::script::{
    DockerProcessSpec, Host as ScriptHost, Job as ScriptJob, Outcome, Sink as ScriptSink, error,
    github_text, run_docker_output_process, set,
};

/// Executes a `Pre`, `Main`, or `Post` stage of a Docker container action.
#[expect(clippy::too_many_arguments, reason = "docker container action runner")]
pub(crate) async fn run_docker_stage(
    host: &ActionHost<'_>,
    job: &mut ScriptJob<'_>,
    actions: &mut ActionStore,
    contexts: &mut JobContexts,
    step: &Step,
    stage: Stage,
    ids: &StepIds<'_>,
    loaded: &LoadedAction,
    docker_runs: &DockerRuns,
    inputs: &[(String, String)],
    action_env: &mut Vec<(String, String)>,
    cancel: &mut Cancel<'_>,
    log: &mut dyn ScriptSink,
    telemetry_type: &mut Option<String>,
    command_failed: &mut bool,
) -> Outcome {
    if !host.allow_docker_actions {
        return Outcome::Error(crate::action_exec::docker_action_refusal(host.is_macos).to_owned());
    }
    let docker_bin = match resolve_docker_binary(host) {
        Ok(path) => path,
        Err(outcome) => return outcome,
    };
    let resolved = ActionHost {
        docker: &docker_bin,
        ..*host
    };
    *telemetry_type = Some(match step.reference {
        StepReference::ContainerRegistry { .. } => "DockerHub".to_owned(),
        _ => "Dockerfile".to_owned(),
    });
    let image = match ensure_docker_image(
        &resolved,
        actions,
        ids.state_id,
        loaded,
        docker_runs,
        cancel,
        log,
    )
    .await
    {
        Ok(image) => image,
        Err(outcome) => return outcome,
    };

    let (args_text, env_eval_outcome) =
        evaluate_docker_args_and_env(job, contexts, docker_runs, inputs, action_env, log);
    if let Err(outcome) = env_eval_outcome {
        return outcome;
    }

    let entrypoint = select_entrypoint(docker_runs, stage, inputs);
    execute_docker_container(
        &resolved,
        job,
        contexts,
        step,
        ids,
        (&image, entrypoint, args_text.as_deref()),
        action_env,
        cancel,
        log,
        command_failed,
    )
    .await
}

fn resolve_docker_binary(host: &ActionHost<'_>) -> Result<String, Outcome> {
    if !host.docker.is_empty() {
        return Ok(host.docker.to_owned());
    }
    which::find_docker(
        host.settings.variable("PATH").as_deref(),
        &host.settings.cwd,
        &|name| host.settings.variable(name),
    )
    .map_err(|err| Outcome::Error(err.to_string()))
}

async fn ensure_docker_image(
    host: &ActionHost<'_>,
    actions: &mut ActionStore,
    state_id: &str,
    loaded: &LoadedAction,
    docker_runs: &DockerRuns,
    cancel: &mut Cancel<'_>,
    log: &mut dyn ScriptSink,
) -> Result<String, Outcome> {
    if let Some(cached) = actions.docker_images.get(state_id) {
        return Ok(cached.clone());
    }
    let raw = &docker_runs.image;
    let image = if raw.len() >= 9 && raw[..9].eq_ignore_ascii_case("docker://") {
        let valid = validate_image_ref(&raw[9..])?;
        pull_image(host, valid, cancel, log).await?;
        valid.to_owned()
    } else if is_dockerfile(raw) {
        let tag = build_dockerfile_image(host, state_id, loaded, raw, cancel, log).await?;
        actions.built_docker_images.push(tag.clone());
        tag
    } else {
        let valid = validate_image_ref(raw)?;
        pull_image(host, valid, cancel, log).await?;
        valid.to_owned()
    };
    actions
        .docker_images
        .insert(state_id.to_owned(), image.clone());
    Ok(image)
}

fn validate_image_ref(raw: &str) -> Result<&str, Outcome> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(Outcome::Error(format!(
            "Invalid container image reference '{trimmed}'"
        )));
    }
    Ok(trimmed)
}

async fn pull_image(
    host: &ActionHost<'_>,
    image: &str,
    cancel: &mut Cancel<'_>,
    log: &mut dyn ScriptSink,
) -> Result<(), Outcome> {
    let args = format!("pull {image}");
    match run_docker_cli(host, &args, cancel, log).await? {
        0 => Ok(()),
        code => Err(Outcome::Error(format!(
            "Docker pull failed with exit code {code}"
        ))),
    }
}

async fn build_dockerfile_image(
    host: &ActionHost<'_>,
    state_id: &str,
    loaded: &LoadedAction,
    rel_dockerfile: &str,
    cancel: &mut Cancel<'_>,
    log: &mut dyn ScriptSink,
) -> Result<String, Outcome> {
    let dockerfile = resolve_action_file_path(&loaded.action_dir, rel_dockerfile, "Dockerfile")
        .map_err(Outcome::Error)?;
    let context_dir = dockerfile.parent().unwrap_or(&loaded.action_dir);
    let clean_id = state_id.replace('-', "");
    let label = host.label;
    let tag = format!("{label}:{clean_id}");
    let build_args = action_build_arguments(&tag, &dockerfile, context_dir);
    log.output("##[group]Building docker image");
    log.output(&format!(
        "Dockerfile for action: '{}'.",
        dockerfile.display()
    ));
    let ended = run_docker_cli(host, &build_args, cancel, log).await;
    log.output("##[endgroup]");
    match ended? {
        0 => Ok(tag),
        code => Err(Outcome::Error(format!(
            "Docker build failed with exit code {code}"
        ))),
    }
}

async fn run_docker_cli(
    host: &ActionHost<'_>,
    arguments: &str,
    cancel: &mut Cancel<'_>,
    log: &mut dyn ScriptSink,
) -> Result<i32, Outcome> {
    log.command(&format!("{} {arguments}", host.docker));
    let command = Command {
        program: host.docker,
        arguments,
        directory: &host.directories.work,
        env: host.host_env,
    };
    let mut write = |_, line: String| log.output(&line);
    let ended = process::run(&command, host.waits, Some(cancel), &mut write)
        .await
        .map_err(|e| error(&e))?;
    match ended {
        Ended::Exited(code) => Ok(code),
        Ended::Canceled => Err(Outcome::Canceled),
    }
}

fn evaluate_docker_args_and_env(
    job: &ScriptJob<'_>,
    contexts: &mut JobContexts,
    docker_runs: &DockerRuns,
    inputs: &[(String, String)],
    action_env: &mut Vec<(String, String)>,
    log: &mut dyn ScriptSink,
) -> (Option<String>, Result<(), Outcome>) {
    let saved_inputs = contexts.set_inputs(inputs);
    let res = evaluate_docker_templates(job, contexts, docker_runs, inputs, action_env, log);
    contexts.swap_context("inputs", saved_inputs);
    match res {
        Ok(args) => (args, Ok(())),
        Err(outcome) => (None, Err(outcome)),
    }
}

fn evaluate_docker_templates(
    job: &ScriptJob<'_>,
    contexts: &JobContexts,
    docker_runs: &DockerRuns,
    inputs: &[(String, String)],
    action_env: &mut Vec<(String, String)>,
    log: &mut dyn ScriptSink,
) -> Result<Option<String>, Outcome> {
    let values = contexts.contexts();
    let log = ExpressionLog::new(log);
    let templates =
        Templates::new(&job.body.file_table, &values, Functions::Step).with_trace(log.trace());
    let args = if let Some(token) = &docker_runs.args {
        let items = templates
            .container_args(Some(token))
            .map_err(|e| error(&e))?;
        let formatted: Vec<String> = items
            .into_iter()
            .map(|a| format!("\"{}\"", a.replace('"', "\\\"")))
            .collect();
        (!formatted.is_empty()).then(|| formatted.join(" "))
    } else {
        input_ci(inputs, "args")
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    if let Some(env_token) = &docker_runs.env {
        let pairs = templates
            .container_env(Some(env_token))
            .map_err(|e| error(&e))?;
        for (k, v) in pairs {
            if !action_env.iter().any(|(existing, _)| existing == &k) {
                action_env.push((k, v));
            }
        }
    }
    Ok(args)
}

fn select_entrypoint<'a>(
    docker_runs: &'a DockerRuns,
    stage: Stage,
    inputs: &'a [(String, String)],
) -> Option<&'a str> {
    match stage {
        Stage::Pre => docker_runs.pre_entrypoint.as_deref(),
        Stage::Main => docker_runs
            .entrypoint
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| input_ci(inputs, "entryPoint")),
        Stage::Post => docker_runs.post_entrypoint.as_deref(),
    }
}

fn input_ci<'a>(inputs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    inputs
        .iter()
        .rfind(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

#[expect(clippy::too_many_arguments, reason = "docker container run executor")]
async fn execute_docker_container(
    host: &ActionHost<'_>,
    job: &mut ScriptJob<'_>,
    contexts: &mut JobContexts,
    step: &Step,
    ids: &StepIds<'_>,
    (image, entrypoint, args_text): (&str, Option<&str>, Option<&str>),
    action_env: &mut Vec<(String, String)>,
    cancel: &mut Cancel<'_>,
    log: &mut dyn ScriptSink,
    command_failed: &mut bool,
) -> Outcome {
    let temp_dir = host.directories.temp();
    let home_dir = host.directories.github_home();
    let workflow_dir = host.directories.github_workflow();
    let file_commands_dir = temp_dir.join("_runner_file_commands");
    for dir in [&home_dir, &workflow_dir, &file_commands_dir] {
        if let Err(err) = fs::create_dir_all(dir) {
            return error(&err);
        }
    }
    let workspace = github_text(contexts, "workspace")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| host.directories.work.to_string_lossy().into_owned());
    set(
        action_env,
        "HOME".to_owned(),
        home_dir.display().to_string(),
    );

    let action_container = build_action_container(
        host.container,
        &home_dir,
        &workflow_dir,
        &file_commands_dir,
        &temp_dir,
        Path::new(&workspace),
    );
    let mut process_env = host.host_env.to_vec();
    for (k, v) in action_env.iter() {
        set(&mut process_env, k.clone(), action_container.translate(v));
    }
    let env_keys: Vec<&str> = action_env.iter().map(|(k, _)| k.as_str()).collect();
    let container_name = ids.record_id.replace('-', "");
    let network = host
        .container
        .and_then(|c| (!c.network.is_empty()).then_some(c.network.as_str()));
    let run_args = action_run_arguments(
        &ActionRunArgs {
            name: &container_name,
            label: host.label,
            image,
            entrypoint,
            network,
            env_keys: &env_keys,
            args: args_text,
            temp_dir: &temp_dir,
            home_dir: &home_dir,
            workflow_dir: &workflow_dir,
            file_commands_dir: &file_commands_dir,
            workspace_dir: Path::new(&workspace),
        },
        host.selinux,
    );

    let script_host = ScriptHost {
        docker: host.docker,
        directories: host.directories,
        container: host.container,
        id: host.container_id,
        runtime_path: host.runtime_path,
        cwd: &host.settings.cwd,
        env: host.host_env,
        waits: host.waits,
    };
    let step_name = step.context_name.as_deref().unwrap_or_default();
    let spec = DockerProcessSpec {
        program: host.docker,
        arguments: &run_args,
        env: &process_env,
        state_id: ids.state_id,
        step_name,
        emit_command: true,
    };
    match run_docker_output_process(
        &script_host,
        job,
        contexts,
        &action_container,
        cancel,
        log,
        &spec,
        command_failed,
    )
    .await
    {
        Ok(outcome) | Err(outcome) => outcome,
    }
}

fn build_action_container(
    base: Option<&JobContainer>,
    home: &Path,
    workflow: &Path,
    file_commands: &Path,
    temp: &Path,
    workspace: &Path,
) -> JobContainer {
    let pairs = [
        (home, "/github/home"),
        (workflow, "/github/workflow"),
        (file_commands, "/github/file_commands"),
        (temp, "/github/runner_temp"),
        (workspace, "/github/workspace"),
    ]
    .into_iter()
    .map(|(h, c)| (h.display().to_string(), c.to_owned()))
    .collect();
    match base {
        Some(container) => container.with_translations(pairs),
        None => JobContainer::for_translations(pairs),
    }
}

/// Removes ephemeral images built from local Dockerfiles during the job.
pub(crate) async fn remove_built_images(
    docker: &str,
    work_dir: &Path,
    env: &[(String, String)],
    waits: openrunner_worker::process::Waits,
    tags: &[String],
) {
    if tags.is_empty() {
        return;
    }
    let arguments = format!("rmi --force {}", tags.join(" "));
    let command = Command {
        program: docker,
        arguments: &arguments,
        directory: work_dir,
        env,
    };
    let _ = process::run(&command, waits, None, &mut |_, _| {}).await;
}
