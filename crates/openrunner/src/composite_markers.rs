//! The lines that the log gets before and after each child of a composite
//! action. They hold the name of the child, how it ended and its time.

use std::time::Instant;

use openrunner_protocol::guid::{RandomError, new_guid};
use openrunner_protocol::job_message::{JobBody, Step, StepReference, Token, TokenValue};
use openrunner_template::{
    CompositeStep, CompositeStepKind, Functions, Templates, Trace, trim_display,
};

use crate::action_exec::{Nesting, Stage};
use crate::actions::{ActionStore, LoadedAction};
use crate::contexts::{self, JobContexts, StepResult};
use crate::display_name::{DisplayError, StepDisplayName};
use crate::expression_log::ExpressionLog;
use crate::script::Sink;
use crate::setup::{JobSettings, to_boolean};

/// The job variable that asks for the lines.
const VARIABLE: &str = "actions_runner_emit_composite_markers";
/// The process variable that asks for them in every job.
const PROCESS_VARIABLE: &str = "ACTIONS_RUNNER_EMIT_COMPOSITE_MARKERS";
/// The UTF-16 units of a name that a line shows.
const NAME_UNITS: usize = 1000;

/// Whether the job gets the lines.
pub(crate) fn wanted(body: &JobBody, settings: &JobSettings) -> bool {
    contexts::variable(body, VARIABLE).is_some_and(contexts::is_true)
        || to_boolean(settings.variable(PROCESS_VARIABLE).as_deref())
}

/// The start of the ids of the children of the composite action that `step`
/// runs: the ids of the steps around them. Only the main stage of a workflow
/// step has an id; another stage of it gets a new one.
///
/// # Errors
///
/// Fails when the random generator fails.
pub(crate) fn scope(
    nesting: Nesting<'_>,
    step: &Step,
    stage: Stage,
) -> Result<String, RandomError> {
    let id = step.context_name.as_deref().unwrap_or_default();
    Ok(match nesting.scope {
        Some(around) => format!("{around}.{id}"),
        None if stage == Stage::Main && !id.is_empty() => id.to_owned(),
        None => format!("__{}", new_guid()?),
    })
}

/// The name of a child as its contexts give it now.
pub(crate) fn child_name(
    body: &JobBody,
    contexts: &JobContexts,
    actions: &ActionStore,
    parent: &LoadedAction,
    child: &CompositeStep,
    log: &mut dyn Sink,
) -> String {
    let (reference, inputs) = match &child.kind {
        CompositeStepKind::Run { run, .. } => {
            let script = Token::new(TokenValue::String("script".to_owned()));
            let inputs = Token::new(TokenValue::Mapping(vec![(script, run.clone())]));
            (StepReference::Script, Some(inputs))
        }
        CompositeStepKind::Uses { uses, .. } => match actions.resolve_use(uses, parent) {
            Ok(reference) => (reference, None),
            // The child writes the error when it runs.
            Err(_) => return uses.clone(),
        },
    };
    let step = Step {
        id: String::new(),
        name: None,
        context_name: None,
        display_name: None,
        display_name_token: child.name.clone(),
        condition: String::new(),
        continue_on_error: None,
        timeout_in_minutes: None,
        reference,
        environment: None,
        inputs,
        background: false,
    };
    let values = contexts.contexts();
    let mut name = StepDisplayName::new(&step);
    let evaluated = {
        let log = ExpressionLog::new(log);
        let templates =
            Templates::new(&body.file_table, &values, Functions::Step).with_trace(log.trace());
        name.evaluate_with(&step, &templates, |text| log.mask(text))
    };
    if let Err(error @ DisplayError::Template { .. }) = evaluated {
        log.warning(&error.to_string());
    }
    if let Some(line) = name.take_debug() {
        log.debug(&line);
    }
    name.name().to_owned()
}

/// A child whose first line is in the log.
pub(crate) struct Started {
    id: String,
    at: Instant,
}

impl Started {
    /// Writes the line before the child `id` of the action at `scope`.
    pub(crate) fn write(scope: &str, id: &str, name: &str, log: &mut dyn Sink) -> Self {
        let id = escape(&format!("{scope}.{id}"));
        let name = escape(&shortened(name));
        log.output(&format!("##[start-action display={name};id={id}]"));
        Self {
            id,
            at: Instant::now(),
        }
    }

    /// Writes the line after the child, which ended with `outcome` and, after
    /// its `continue-on-error`, with `conclusion`.
    pub(crate) fn end(self, outcome: StepResult, conclusion: StepResult, log: &mut dyn Sink) {
        let time = match outcome {
            StepResult::Skipped => 0,
            _ => self.at.elapsed().as_millis(),
        };
        log.output(&format!(
            "##[end-action id={};outcome={};conclusion={};duration_ms={time}]",
            self.id,
            outcome.text(),
            conclusion.text()
        ));
    }
}

/// The first line of `name`, up to the longest length.
fn shortened(name: &str) -> String {
    let line = trim_display(name);
    let units: Vec<u16> = line.encode_utf16().take(NAME_UNITS).collect();
    String::from_utf16_lossy(&units)
}

/// `value` without the signs that end a value or a line.
fn escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for sign in value.chars() {
        match sign {
            '%' => escaped.push_str("%25"),
            ';' => escaped.push_str("%3B"),
            ']' => escaped.push_str("%5D"),
            '\r' => escaped.push_str("%0D"),
            '\n' => escaped.push_str("%0A"),
            _ => escaped.push(sign),
        }
    }
    escaped
}
