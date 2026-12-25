//! The contexts a job's expressions read, and the `GITHUB_` and `RUNNER_`
//! variables a step gets from them.
//!
//! The contexts keep one order: the contexts of the job message, then
//! `secrets`, `runner`, `job`, `github` and `env`, then `steps` from the
//! first step on. A name compares without case; a later value of a name
//! replaces the earlier one and keeps its place and first spelling.

use openrunner_expr::{JobStatus, eq_ignore_case, ordinal_upper};
use openrunner_protocol::job_message::{ContextData, JobBody, JobMessageError, VariableValue};
use openrunner_template::Contexts;
use openrunner_worker::env_names::EnvNames;

/// The variable whose `true` value turns step debug output on.
pub const STEP_DEBUG: &str = "ACTIONS_STEP_DEBUG";
/// The variable that turns runner diagnostics on.
pub const RUNNER_DEBUG: &str = "ACTIONS_RUNNER_DEBUG";
pub(crate) const USE_CONTAINER_PATH_FOR_TEMPLATE: &str =
    "DistributedTask.UseContainerPathForTemplate";

/// The variables that hold the job token; `secrets` leaves them out.
const TOKEN_VARIABLES: [&str; 2] = ["system.accessToken", "system.github.token"];
/// The variable with the token of the job.
pub(crate) const GITHUB_TOKEN: &str = "system.github.token";
const GITHUB_JOB: &str = "system.github.job";
const RUNNER_ENVIRONMENT: &str = "system.runnerEnvironment";
const HOST_WORKSPACE: &str = "host-workspace";

/// The `github` keys a step gets as `GITHUB_` variables.
const GITHUB_ENV_KEYS: [&str; 39] = [
    "action_path",
    "action_ref",
    "action_repository",
    "action",
    "actor",
    "actor_id",
    "api_url",
    "artifacts",
    "artifacts_list",
    "base_ref",
    "env",
    "event_name",
    "event_path",
    "graphql_url",
    "head_ref",
    "job",
    "output",
    "path",
    "ref_name",
    "ref_protected",
    "ref_type",
    "ref",
    "repository",
    "repository_id",
    "repository_owner",
    "repository_owner_id",
    "retention_days",
    "run_attempt",
    "run_id",
    "run_number",
    "server_url",
    "sha",
    "state",
    "step_summary",
    "triggering_actor",
    "workflow",
    "workflow_ref",
    "workflow_sha",
    "workspace",
];

type Pairs = Vec<(String, Option<ContextData>)>;

/// What the host gives the `runner` context.
pub struct RunnerFacts<'a> {
    pub name: &'a str,
    /// `Linux` or `macOS`.
    pub os: &'a str,
    /// `X64` or `ARM64`.
    pub arch: &'a str,
    pub tool_cache: &'a str,
    pub temp: &'a str,
    /// The pipeline directory of the job.
    pub workspace: &'a str,
}

/// How a step ended, as `steps.<id>.outcome` and `.conclusion` write it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepResult {
    Success,
    Failure,
    Cancelled,
    Skipped,
}

impl StepResult {
    pub(crate) fn text(self) -> &'static str {
        match self {
            StepResult::Success => "success",
            StepResult::Failure => "failure",
            StepResult::Cancelled => "cancelled",
            StepResult::Skipped => "skipped",
        }
    }
}

/// The contexts of one job.
#[derive(Clone)]
pub struct JobContexts {
    values: Pairs,
    /// How the names of `env` compare.
    names: EnvNames,
    /// The names of the `env` values that come from the step itself.
    step_env: Vec<String>,
}

/// The `env` of one step.
pub struct EnvScope {
    values: Option<ContextData>,
    step_env: Vec<String>,
}

impl JobContexts {
    /// The contexts the job message gives, before the host adds its facts.
    ///
    /// # Errors
    ///
    /// Refuses a message without a `github` dictionary, with a `job` that
    /// is not a dictionary, or whose `vars` dictionary repeats a key when
    /// the debug variables are looked up in it.
    pub fn from_message(body: &JobBody) -> Result<Self, JobMessageError> {
        Self::with_names(body, EnvNames::HOST)
    }

    /// The contexts of the job message whose `env` compares names by `names`.
    fn with_names(body: &JobBody, names: EnvNames) -> Result<Self, JobMessageError> {
        let mut values = Pairs::new();
        for (name, value) in &body.context_data {
            set_pair(&mut values, name, value.clone(), false);
        }
        let debug = step_debug(body, &values)?;
        let job = dictionary_pairs(lookup(&values, "job"), "job", true)?;
        let github = github_pairs(body, &values)?;
        set_pair(
            &mut values,
            "secrets",
            Some(dictionary(secrets(body))),
            false,
        );
        set_pair(&mut values, "runner", Some(dictionary(Pairs::new())), false);
        set_pair(&mut values, "job", Some(dictionary(job)), false);
        set_pair(&mut values, "github", Some(dictionary(github)), false);
        set_pair(&mut values, "env", Some(empty_env(names)), false);
        let mut contexts = Self {
            values,
            names,
            step_env: Vec::new(),
        };
        if debug {
            contexts.set_runner("debug", "1");
        }
        Ok(contexts)
    }

    /// Adds the host facts to `runner`, then `github.workspace` (and
    /// `github.host-workspace` when container path translation is enabled).
    pub fn add_host(&mut self, body: &JobBody, facts: &RunnerFacts<'_>, github_workspace: &str) {
        self.set_runner("os", facts.os);
        self.set_runner("arch", facts.arch);
        self.set_runner("name", facts.name);
        if let Some(environment) = variable(body, RUNNER_ENVIRONMENT) {
            self.set_runner("environment", environment);
        }
        self.set_runner("tool_cache", facts.tool_cache);
        self.set_runner("temp", facts.temp);
        self.set_runner("workspace", facts.workspace);
        let workspace = Some(ContextData::String(github_workspace.to_owned()));
        if variable(body, USE_CONTAINER_PATH_FOR_TEMPLATE).is_some_and(is_true) {
            self.set_github(HOST_WORKSPACE, workspace.clone());
        }
        self.set_github("workspace", workspace);
    }

    /// Sets `job.status` to the canonical workflow status name.
    pub fn set_job_status(&mut self, status: JobStatus) {
        let text = match status {
            JobStatus::Success => "success",
            JobStatus::Failure => "failure",
            JobStatus::Cancelled => "cancelled",
            JobStatus::Skipped => "skipped",
        };
        self.set_in("job", "status", Some(ContextData::String(text.to_owned())));
    }

    /// The status in `job.status`; success while there is none.
    #[must_use]
    pub fn job_status(&self) -> JobStatus {
        let Some(ContextData::Dictionary(job) | ContextData::CaseSensitiveDictionary(job)) =
            self.get("job")
        else {
            return JobStatus::Success;
        };
        match lookup(job, "status") {
            Some(ContextData::String(text)) if eq_ignore_case(text, "failure") => {
                JobStatus::Failure
            }
            Some(ContextData::String(text)) if eq_ignore_case(text, "cancelled") => {
                JobStatus::Cancelled
            }
            _ => JobStatus::Success,
        }
    }

    /// Records `job.container.network`.
    pub fn set_job_container_network(&mut self, network: &str) {
        with_pairs(slot(&mut self.values, "job"), |job, _| {
            with_pairs(slot(job, "container"), |container, case_sensitive| {
                set_pair(
                    container,
                    "network",
                    Some(ContextData::String(network.to_owned())),
                    case_sensitive,
                );
            });
        });
    }

    /// Records `job.container.id`.
    pub fn set_job_container_id(&mut self, id: &str) {
        with_pairs(slot(&mut self.values, "job"), |job, _| {
            with_pairs(slot(job, "container"), |container, case_sensitive| {
                set_pair(
                    container,
                    "id",
                    Some(ContextData::String(id.to_owned())),
                    case_sensitive,
                );
            });
        });
    }

    /// Records `job.services.<alias>.{id, ports, network}`.
    pub fn set_job_service(
        &mut self,
        alias: &str,
        id: &str,
        network: &str,
        ports: &[openrunner_worker::container::PortMapping],
    ) {
        let mut port_pairs = Pairs::new();
        for port in ports {
            set_pair(
                &mut port_pairs,
                &port.container_port,
                Some(ContextData::String(port.host_port.clone())),
                false,
            );
        }
        let entry = dictionary(vec![
            ("id".to_owned(), Some(ContextData::String(id.to_owned()))),
            ("ports".to_owned(), Some(dictionary(port_pairs))),
            (
                "network".to_owned(),
                Some(ContextData::String(network.to_owned())),
            ),
        ]);
        with_pairs(slot(&mut self.values, "job"), |job, _| {
            with_pairs(slot(job, "services"), |services, case_sensitive| {
                set_pair(services, alias, Some(entry), case_sensitive);
            });
        });
    }

    /// Sets `runner.<name>`.
    pub fn set_runner(&mut self, name: &str, value: &str) {
        self.set_in("runner", name, Some(ContextData::String(value.to_owned())));
    }

    /// Sets `github.<name>`.
    pub fn set_github(&mut self, name: &str, value: Option<ContextData>) {
        self.set_in("github", name, value);
    }

    /// Sets `env.<name>`; names compare as those of environment variables.
    pub fn set_env(&mut self, name: &str, value: &str) {
        self.set_in("env", name, Some(ContextData::String(value.to_owned())));
    }

    /// Sets `env.<name>` to a value that comes from the step itself.
    pub fn set_step_env(&mut self, name: &str, value: &str) {
        self.set_env(name, value);
        if !self.is_step_env(name) {
            self.step_env.push(name.to_owned());
        }
    }

    /// Whether `env.<name>` comes from the step itself; the case of the name
    /// always counts.
    #[must_use]
    pub fn is_step_env(&self, name: &str) -> bool {
        self.step_env.iter().any(|held| held == name)
    }

    /// Replaces `env` with an empty one, as each step starts.
    pub fn clear_env(&mut self) {
        set_pair(&mut self.values, "env", Some(empty_env(self.names)), false);
        self.step_env.clear();
    }

    /// Captures `env`.
    #[must_use]
    pub fn env_scope(&self) -> EnvScope {
        EnvScope {
            values: self.get("env").cloned(),
            step_env: self.step_env.clone(),
        }
    }

    /// Restores a captured `env`.
    pub fn restore_env(&mut self, saved: EnvScope) {
        self.swap_context("env", saved.values);
        self.step_env = saved.step_env;
    }

    /// Adds an empty `steps` context if there is none yet, as the first
    /// step starts.
    pub fn open_steps(&mut self) {
        with_pairs(slot(&mut self.values, "steps"), |_, _| ());
    }

    /// Records the outcome and conclusion of the step named `name`; a name
    /// that is empty or starts with `__` is not recorded.
    pub fn set_step_result(&mut self, name: &str, outcome: StepResult, conclusion: StepResult) {
        if name.is_empty() || name.starts_with("__") {
            return;
        }
        with_pairs(slot(&mut self.values, "steps"), |steps, _| {
            with_pairs(slot(steps, name), |step, _| {
                if step.is_empty() {
                    step.push(("outputs".to_owned(), Some(dictionary(Pairs::new()))));
                }
                set_pair(step, "outcome", Some(result_text(outcome)), false);
                set_pair(step, "conclusion", Some(result_text(conclusion)), false);
            });
        });
    }

    /// Records `key` = `value` under `steps.<step_name>.outputs` and returns its
    /// display reference; skips when `step_name` is empty or starts with `__`.
    pub fn set_step_output(&mut self, step_name: &str, key: &str, value: &str) -> Option<String> {
        if step_name.is_empty() || step_name.starts_with("__") {
            return None;
        }
        with_pairs(slot(&mut self.values, "steps"), |steps, _| {
            with_pairs(slot(steps, step_name), |step, _| {
                if !step.iter().any(|(name, _)| eq_ignore_case(name, "outputs")) {
                    step.push(("outputs".to_owned(), Some(dictionary(Pairs::new()))));
                }
                with_pairs(slot(step, "outputs"), |outputs, case_sensitive| {
                    set_pair(
                        outputs,
                        key,
                        Some(ContextData::String(value.to_owned())),
                        case_sensitive,
                    );
                });
            });
        });
        Some(output_reference(step_name, key))
    }

    /// The contexts as templates read them.
    #[must_use]
    pub fn contexts(&self) -> Contexts<'_> {
        Contexts::new(
            self.values
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_ref())),
        )
    }

    /// The value of the context `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&ContextData> {
        lookup(&self.values, name)
    }

    /// Whether step debug output (`runner.debug == "1"`) is enabled.
    #[must_use]
    pub fn step_debug(&self) -> bool {
        let Some(ContextData::Dictionary(pairs) | ContextData::CaseSensitiveDictionary(pairs)) =
            self.get("runner")
        else {
            return false;
        };
        matches!(lookup(pairs, "debug"), Some(ContextData::String(text)) if text == "1")
    }

    /// The `GITHUB_` and `RUNNER_` variables of a step, in their order; a
    /// later one of the same name replaces the earlier one.
    #[must_use]
    pub fn step_variables(&self) -> Vec<(String, String)> {
        let mut variables = Vec::new();
        for (name, value) in &self.values {
            let Some(ContextData::Dictionary(pairs)) = value else {
                continue;
            };
            if eq_ignore_case(name, "github") {
                variables.extend(pairs.iter().filter_map(github_variable));
            } else if eq_ignore_case(name, "runner") {
                variables.extend(pairs.iter().filter_map(runner_variable));
            }
        }
        variables
    }

    pub fn set_in(&mut self, context: &str, name: &str, value: Option<ContextData>) {
        with_pairs(slot(&mut self.values, context), |pairs, case_sensitive| {
            set_pair(pairs, name, value, case_sensitive);
        });
    }

    /// Replaces top-level context `name` with `next` (or removes it when `None`)
    /// and returns the previous entry for later restoration.
    pub fn swap_context(&mut self, name: &str, next: Option<ContextData>) -> Option<ContextData> {
        let pos = self
            .values
            .iter()
            .position(|(key, _)| eq_ignore_case(key, name));
        match (pos, next) {
            (Some(idx), Some(value)) => self.values[idx].1.replace(value),
            (Some(idx), None) => self.values.remove(idx).1,
            (None, Some(value)) => {
                self.values.push((name.to_owned(), Some(value)));
                None
            }
            (None, None) => None,
        }
    }

    /// Installs a fresh empty `steps` dictionary and returns the previous `steps` context.
    pub fn push_empty_steps(&mut self) -> Option<ContextData> {
        self.swap_context("steps", Some(dictionary(Pairs::new())))
    }

    /// Installs `inputs` string pairs for template evaluation and returns the previous `inputs`.
    pub fn set_inputs(&mut self, pairs: &[(String, String)]) -> Option<ContextData> {
        let items: Pairs = pairs
            .iter()
            .map(|(k, v)| (k.clone(), Some(ContextData::String(v.clone()))))
            .collect();
        self.swap_context("inputs", Some(dictionary(items)))
    }

    /// Captures the current values of the named `github` keys.
    #[must_use]
    pub fn snapshot_github(&self, keys: &[&str]) -> Vec<(String, Option<ContextData>)> {
        let existing = match self.get("github") {
            Some(ContextData::Dictionary(pairs) | ContextData::CaseSensitiveDictionary(pairs)) => {
                Some(pairs)
            }
            _ => None,
        };
        keys.iter()
            .map(|&key| {
                let val = existing.and_then(|pairs| lookup(pairs, key).cloned());
                (key.to_owned(), val)
            })
            .collect()
    }

    /// Restores previously captured `github` keys.
    pub fn restore_github(&mut self, saved: Vec<(String, Option<ContextData>)>) {
        for (key, value) in saved {
            self.set_github(&key, value);
        }
    }

    /// A copy whose `github` and `runner` dictionaries translate non-empty
    /// text values through `resolve`, leaving `host-workspace` untouched.
    #[must_use]
    pub fn resolved_for_container(&self, resolve: &dyn Fn(&str) -> String) -> Self {
        let mut copy = self.clone();
        for (name, value) in &mut copy.values {
            if (eq_ignore_case(name, "github") || eq_ignore_case(name, "runner"))
                && let Some(data) = value
            {
                resolve_dictionary(data, resolve);
            }
        }
        copy
    }
}

fn resolve_dictionary(data: &mut ContextData, resolve: &dyn Fn(&str) -> String) {
    let (ContextData::Dictionary(pairs) | ContextData::CaseSensitiveDictionary(pairs)) = data
    else {
        return;
    };
    for (key, value) in pairs {
        if key != HOST_WORKSPACE
            && let Some(inner) = value
        {
            resolve_value(inner, resolve);
        }
    }
}

fn resolve_value(data: &mut ContextData, resolve: &dyn Fn(&str) -> String) {
    match data {
        ContextData::String(text) if !text.is_empty() => *text = resolve(text),
        ContextData::Dictionary(_) | ContextData::CaseSensitiveDictionary(_) => {
            resolve_dictionary(data, resolve);
        }
        _ => {}
    }
}

fn empty_env(names: EnvNames) -> ContextData {
    match names {
        EnvNames::Exact => ContextData::CaseSensitiveDictionary(Pairs::new()),
        EnvNames::IgnoreCase => dictionary(Pairs::new()),
    }
}

fn dictionary(pairs: Pairs) -> ContextData {
    ContextData::Dictionary(pairs)
}

fn result_text(result: StepResult) -> ContextData {
    ContextData::String(result.text().to_owned())
}

fn is_property_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn output_reference(step_name: &str, key: &str) -> String {
    if is_property_identifier(key) {
        format!("steps.{step_name}.outputs.{key}")
    } else {
        format!("steps['{step_name}']['outputs']['{key}']")
    }
}

/// The value of `name` among `pairs`, compared without case.
fn lookup<'p>(pairs: &'p Pairs, name: &str) -> Option<&'p ContextData> {
    pairs
        .iter()
        .find(|(key, _)| eq_ignore_case(key, name))
        .and_then(|(_, value)| value.as_ref())
}

/// Sets `name` to `value`: a held name keeps its place and spelling.
fn set_pair(pairs: &mut Pairs, name: &str, value: Option<ContextData>, case_sensitive: bool) {
    let held = pairs.iter_mut().find(|(key, _)| {
        if case_sensitive {
            key == name
        } else {
            eq_ignore_case(key, name)
        }
    });
    match held {
        Some(pair) => pair.1 = value,
        None => pairs.push((name.to_owned(), value)),
    }
}

/// The value slot of `name` among `pairs`, added empty when missing.
fn slot<'p>(pairs: &'p mut Pairs, name: &str) -> &'p mut Option<ContextData> {
    let at = if let Some(at) = pairs.iter().position(|(key, _)| eq_ignore_case(key, name)) {
        at
    } else {
        pairs.push((name.to_owned(), None));
        pairs.len() - 1
    };
    &mut pairs[at].1
}

/// Runs `change` on the pairs of the dictionary in `slot` and whether its
/// keys compare exactly; a slot that holds no dictionary becomes an empty
/// one whose keys compare without case.
fn with_pairs<F: FnOnce(&mut Pairs, bool)>(slot: &mut Option<ContextData>, change: F) {
    let (mut pairs, case_sensitive) = match slot.take() {
        Some(ContextData::CaseSensitiveDictionary(pairs)) => (pairs, true),
        Some(ContextData::Dictionary(pairs)) => (pairs, false),
        _ => (Pairs::new(), false),
    };
    change(&mut pairs, case_sensitive);
    *slot = Some(if case_sensitive {
        ContextData::CaseSensitiveDictionary(pairs)
    } else {
        ContextData::Dictionary(pairs)
    });
}

/// The pairs of the message context `name`, which must be a dictionary
/// whose keys compare without case; with `allow_missing`, no value gives
/// no pairs.
fn dictionary_pairs(
    value: Option<&ContextData>,
    name: &str,
    allow_missing: bool,
) -> Result<Pairs, JobMessageError> {
    match value {
        Some(ContextData::Dictionary(pairs)) => {
            let mut kept = Pairs::new();
            for (key, value) in pairs {
                set_pair(&mut kept, key, value.clone(), false);
            }
            Ok(kept)
        }
        None if allow_missing => Ok(Pairs::new()),
        _ => Err(refused(name, "the context is not a dictionary")),
    }
}

/// `token`, then `job` when it is set, then the pairs of the message's
/// `github` context.
fn github_pairs(body: &JobBody, values: &Pairs) -> Result<Pairs, JobMessageError> {
    if !values.iter().any(|(key, _)| eq_ignore_case(key, "github")) {
        return Err(refused("github", "the context is missing"));
    }
    let message = dictionary_pairs(lookup(values, "github"), "github", false)?;
    let token = variable(body, GITHUB_TOKEN).unwrap_or_default();
    let mut github = vec![(
        "token".to_owned(),
        Some(ContextData::String(token.to_owned())),
    )];
    if let Some(job) = variable(body, GITHUB_JOB).filter(|job| !job.is_empty()) {
        github.push(("job".to_owned(), Some(ContextData::String(job.to_owned()))));
    }
    for (key, value) in message {
        set_pair(&mut github, &key, value, false);
    }
    Ok(github)
}

/// The secret variables, without the job token variables and without a
/// name that is only white space.
fn secrets(body: &JobBody) -> Pairs {
    let mut secrets = Pairs::new();
    for (name, value) in &body.variables {
        let VariableValue::Secret(secret) = value else {
            continue;
        };
        let token = TOKEN_VARIABLES
            .iter()
            .any(|token| eq_ignore_case(name, token));
        if token || name.chars().all(char::is_whitespace) {
            continue;
        }
        let value = Some(ContextData::String(secret.expose().to_owned()));
        set_pair(&mut secrets, name, value, false);
    }
    secrets
}

/// Whether step debug output is on: the `ACTIONS_STEP_DEBUG` variable, or
/// when it is missing, a string of that name in `vars`. `vars` is looked
/// up when either debug variable is missing.
fn step_debug(body: &JobBody, values: &Pairs) -> Result<bool, JobMessageError> {
    let step = variable(body, STEP_DEBUG);
    let looks_up = step.is_none() || variable(body, RUNNER_DEBUG).is_none();
    let from_vars = match lookup(values, "vars") {
        Some(ContextData::Dictionary(pairs)) if looks_up => vars_text(pairs)?,
        _ => None,
    };
    Ok(step.or(from_vars).is_some_and(is_true))
}

/// The string `ACTIONS_STEP_DEBUG` of `vars`.
///
/// # Errors
///
/// A key held twice fails the lookup.
fn vars_text(pairs: &Pairs) -> Result<Option<&str>, JobMessageError> {
    let mut seen: Vec<&str> = Vec::new();
    for (key, _) in pairs {
        if seen.iter().any(|held| eq_ignore_case(held, key)) {
            return Err(refused("vars", "a key appears twice"));
        }
        seen.push(key);
    }
    Ok(match lookup(pairs, STEP_DEBUG) {
        Some(ContextData::String(text)) => Some(text),
        _ => None,
    })
}

/// A boolean text that reads as `true`: white space and NUL around it are
/// ignored, the letters compare without case.
pub(crate) fn is_true(text: &str) -> bool {
    is_word(text, "true")
}

/// A boolean text that reads as `false`, by the rules of [`is_true`]. A text
/// can be neither.
pub(crate) fn is_false(text: &str) -> bool {
    is_word(text, "false")
}

fn is_word(text: &str, word: &str) -> bool {
    let trimmed = text.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    eq_ignore_case(trimmed, word)
}

/// The value of the job variable `name`, a secret one included.
pub(crate) fn variable<'b>(body: &'b JobBody, name: &str) -> Option<&'b str> {
    body.variable(name).map(|value| match value {
        VariableValue::Plain(text) => text.as_str(),
        VariableValue::Secret(secret) => secret.expose(),
    })
}

fn refused(context: &str, reason: &str) -> JobMessageError {
    JobMessageError {
        path: format!("contextData.{context}"),
        reason: reason.to_owned(),
    }
}

/// `GITHUB_<KEY>` for an allowed key with a string or boolean value.
fn github_variable((key, value): &(String, Option<ContextData>)) -> Option<(String, String)> {
    if !GITHUB_ENV_KEYS
        .iter()
        .any(|allowed| eq_ignore_case(allowed, key))
    {
        return None;
    }
    let text = match value {
        Some(ContextData::String(text)) => text.clone(),
        Some(ContextData::Boolean(flag)) => flag.to_string(),
        _ => return None,
    };
    Some((format!("GITHUB_{}", upper_invariant(key)), text))
}

/// `RUNNER_<KEY>` for a string value.
fn runner_variable((key, value): &(String, Option<ContextData>)) -> Option<(String, String)> {
    match value {
        Some(ContextData::String(text)) => {
            Some((format!("RUNNER_{}", upper_invariant(key)), text.clone()))
        }
        _ => None,
    }
}

/// Invariant upper-casing (`tests/fixtures/unicode/upper-invariant.txt`):
/// the case-insensitive comparison's mapping, with `ſ` (U+017F) to `S`.
pub(crate) fn upper_invariant(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c == '\u{17F}' {
                'S'
            } else {
                ordinal_upper(c)
            }
        })
        .collect()
}

#[cfg(test)]
#[path = "contexts_tests.rs"]
mod tests;
