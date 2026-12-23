//! Evaluates and formats a step's display name from its explicit name,
//! `displayName` token, or action reference.

use std::borrow::Cow;
use std::fmt;

use openrunner_expr::format_number;
use openrunner_protocol::job_message::{Step, StepReference, Token, TokenValue};
use openrunner_template::{
    Contexts, Functions, Templates, Trace, scalar_display_string_with, trim_display,
};
use openrunner_worker::format::composite;
use openrunner_worker::log::LogError;
use openrunner_worker::mask::SecretMasker;
use openrunner_worker::queue::Sender;
use openrunner_worker::timeline::{StepRun, Timeline};

use crate::expression_log::traced;

/// Prefix added when the display name comes from a script, repository or
/// container step reference.
const RUN_PREFIX: &str = "Run ";
/// The display name of a step that was not evaluated, or gave an empty string.
pub(crate) const FALLBACK: &str = "run";

/// Why evaluating a step display name did not finish cleanly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DisplayError {
    /// An expression in the display name token has invalid syntax.
    Syntax(String),
    /// A template evaluation failed.
    Template { token: String, message: String },
    /// A script input token is not a scalar.
    NonScalarScript,
}

impl fmt::Display for DisplayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Syntax(message) => f.write_str(message),
            Self::Template { token, message } => {
                write!(
                    f,
                    "Encountered an error when evaluating display name {token}. {message}"
                )
            }
            Self::NonScalarScript => f.write_str("Expected a scalar token for script input."),
        }
    }
}

impl std::error::Error for DisplayError {}

/// Display name state for one step across pre-job and run-time evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepDisplayName {
    explicit: Option<String>,
    evaluated: bool,
    value: String,
    debug: Option<String>,
}

impl StepDisplayName {
    /// Initial display name state before context evaluation.
    #[must_use]
    pub fn new(step: &Step) -> Self {
        let explicit = step
            .display_name
            .as_ref()
            .filter(|name| !name.is_empty())
            .cloned();
        Self {
            explicit,
            evaluated: false,
            value: String::new(),
            debug: None,
        }
    }

    /// Takes the debug line produced by the last [`Self::evaluate`] call, if any.
    pub fn take_debug(&mut self) -> Option<String> {
        self.debug.take()
    }

    /// Current display name of the step.
    #[must_use]
    pub fn name(&self) -> &str {
        if let Some(explicit) = &self.explicit {
            return explicit;
        }
        if self.value.is_empty() {
            FALLBACK
        } else {
            &self.value
        }
    }

    /// Evaluates the step's display name against `templates` and masks any
    /// secrets in an evaluated result. Returns `true` when the display name
    /// changed because of full evaluation.
    ///
    /// # Errors
    ///
    /// [`DisplayError`] when the token has invalid expression syntax, fails
    /// template evaluation, or a script step's `script` input is not a scalar.
    pub fn evaluate(
        &mut self,
        step: &Step,
        templates: &Templates<'_>,
        masker: &SecretMasker,
    ) -> Result<bool, DisplayError> {
        self.evaluate_with(step, templates, |name| masker.mask(name).into_owned())
    }

    /// Does the work of [`Self::evaluate`] with `mask` as the masker.
    ///
    /// # Errors
    ///
    /// Fails as [`Self::evaluate`].
    pub(crate) fn evaluate_with(
        &mut self,
        step: &Step,
        templates: &Templates<'_>,
        mask: impl FnOnce(&str) -> String,
    ) -> Result<bool, DisplayError> {
        self.debug = None;
        if self.evaluated || self.explicit.is_some() {
            return Ok(false);
        }
        let Some((prefix, token)) = token_to_parse(step)? else {
            self.value.clear();
            self.debug = Some(step_debug_line(step, &self.value));
            return Ok(false);
        };
        let ready = templates
            .has_required_context(&token)
            .map_err(|error| DisplayError::Syntax(error.to_string()))?;
        if ready {
            let text = match templates.step_display_name(Some(&token)) {
                Ok(text) => text,
                Err(error) => {
                    self.value.clear();
                    self.debug = Some(step_debug_line(step, &self.value));
                    return Err(DisplayError::Template {
                        token: scalar_text(&token),
                        message: error.to_string(),
                    });
                }
            };
            let formatted = text.map_or_default(|value| format_step_name(prefix, &value));
            self.value = mask(&formatted);
            self.evaluated = true;
            self.debug = Some(step_debug_line(step, &self.value));
            return Ok(true);
        }
        let raw = scalar_display_string_with(&token, &|format, args| composite(format, args).ok());
        self.value = format_step_name(prefix, &raw);
        self.debug = Some(step_debug_line(step, &self.value));
        Ok(false)
    }

    /// Best-effort display name evaluation before a step condition is read;
    /// renames the timeline record when evaluation succeeds with an update,
    /// writes any debug line to `timeline`, and returns whether the step has a
    /// non-empty display name. A template position names one of `files`.
    ///
    /// # Errors
    ///
    /// [`LogError`] when a debug line cannot be written.
    pub fn try_update<S: Sender>(
        &mut self,
        step: &Step,
        files: &[String],
        contexts: &Contexts<'_>,
        timeline: &mut Timeline<'_, S>,
        run: &mut StepRun,
    ) -> Result<bool, LogError> {
        let updated = traced(timeline, run, |log| {
            let templates =
                Templates::new(files, contexts, Functions::Step).with_trace(log.trace());
            self.evaluate_with(step, &templates, |name| log.mask(name))
        })?;
        if let Some(line) = self.take_debug() {
            timeline.debug(run, &line)?;
        }
        if let Ok(true) = updated {
            timeline.rename(run, self.name());
        }
        Ok(!self.name().is_empty())
    }
}

fn step_debug_line(step: &Step, display_name: &str) -> String {
    let name = step.name.as_deref().unwrap_or_default();
    format!("Set step '{name}' display name to: '{display_name}'")
}

fn token_to_parse(step: &Step) -> Result<Option<(&'static str, Cow<'_, Token>)>, DisplayError> {
    if let Some(token) = &step.display_name_token {
        return Ok(is_scalar(token).then_some(("", Cow::Borrowed(token))));
    }
    match &step.reference {
        StepReference::Repository {
            name,
            git_ref,
            path,
            ..
        } => Ok(Some((
            RUN_PREFIX,
            Cow::Owned(repository_token(
                name.as_deref(),
                path.as_deref(),
                git_ref.as_deref(),
            )),
        ))),
        StepReference::ContainerRegistry { image } => Ok(Some((
            RUN_PREFIX,
            Cow::Owned(Token::new(TokenValue::String(
                image.clone().unwrap_or_default(),
            ))),
        ))),
        StepReference::Script => script_token(step),
    }
}

fn repository_token(name: Option<&str>, path: Option<&str>, git_ref: Option<&str>) -> Token {
    let name = name.unwrap_or_default();
    let path_part = match path {
        Some(path) if !path.is_empty() => {
            if name.is_empty() {
                path.to_owned()
            } else {
                format!("/{path}")
            }
        }
        _ => String::new(),
    };
    let value = match git_ref {
        Some(git_ref) if !git_ref.is_empty() => format!("{name}{path_part}@{git_ref}"),
        _ => format!("{name}{path_part}"),
    };
    Token::new(TokenValue::String(value))
}

fn script_token(step: &Step) -> Result<Option<(&'static str, Cow<'_, Token>)>, DisplayError> {
    let Some(Token {
        value: TokenValue::Mapping(pairs),
        ..
    }) = &step.inputs
    else {
        return Ok(None);
    };
    for (key, value) in pairs {
        if let TokenValue::String(name) = &key.value
            && name.eq_ignore_ascii_case("script")
        {
            if is_scalar(value) {
                return Ok(Some((RUN_PREFIX, Cow::Borrowed(value))));
            }
            return Err(DisplayError::NonScalarScript);
        }
    }
    Ok(None)
}

fn is_scalar(token: &Token) -> bool {
    !matches!(
        token.value,
        TokenValue::Sequence(_) | TokenValue::Mapping(_)
    )
}

fn scalar_text(token: &Token) -> String {
    match &token.value {
        TokenValue::Null | TokenValue::Sequence(_) | TokenValue::Mapping(_) => String::new(),
        TokenValue::Boolean(value) => if *value { "true" } else { "false" }.to_owned(),
        TokenValue::Number(value) => format_number(*value),
        TokenValue::String(text) => text.clone(),
        TokenValue::Insert => "${{ insert }}".to_owned(),
        TokenValue::Expression(expr) => format!("${{{{ {expr} }}}}"),
    }
}

fn format_step_name(prefix: &str, step_name: &str) -> String {
    if step_name.is_empty() {
        return String::new();
    }
    format!("{prefix}{}", trim_display(step_name))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use openrunner_protocol::job_message::{
        ContextData, Position, Step, StepReference, Token, TokenValue,
    };
    use openrunner_protocol::results::Step as ResultStep;
    use openrunner_template::{Contexts, Functions, Templates};
    use openrunner_worker::mask::SecretMasker;
    use openrunner_worker::queue::{QueueError, Queues, Sender, TaskResult, Upload};
    use openrunner_worker::timeline::Timeline;

    use super::*;

    const JOB: &str = "0f6a2c1e-3b4d-4e5f-8a9b-0c1d2e3f4a5b";
    const STEP_ID: &str = "1b2c3d4e-5f6a-4b7c-8d9e-0f1a2b3c4d5e";

    fn clock() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_700_000_000)
    }

    fn base_step() -> Step {
        Step {
            id: STEP_ID.to_owned(),
            name: Some("action".to_owned()),
            display_name: None,
            display_name_token: None,
            condition: "success()".to_owned(),
            continue_on_error: None,
            timeout_in_minutes: None,
            reference: StepReference::Script,
            context_name: None,
            environment: None,
            inputs: None,
            background: false,
        }
    }

    fn expr(text: &str) -> Token {
        Token::new(TokenValue::Expression(text.to_owned()))
    }

    fn lit(text: &str) -> Token {
        Token::new(TokenValue::String(text.to_owned()))
    }

    fn script_step(script: Token) -> Step {
        let mut step = base_step();
        step.inputs = Some(Token::new(TokenValue::Mapping(vec![(
            lit("script"),
            script,
        )])));
        step
    }

    #[derive(Default)]
    struct FakeSender {
        updates: RefCell<Vec<String>>,
        uploads: RefCell<Vec<String>>,
    }

    impl Sender for FakeSender {
        fn upload(
            &self,
            upload: &Upload,
        ) -> impl std::future::Future<Output = Result<(), QueueError>> {
            if let Ok(text) = std::fs::read_to_string(&upload.block.path) {
                self.uploads.borrow_mut().push(text);
            }
            std::future::ready(Ok(()))
        }

        fn update(
            &self,
            _: &str,
            steps: &[ResultStep<'_>],
        ) -> impl std::future::Future<Output = Result<(), QueueError>> {
            for step in steps {
                self.updates.borrow_mut().push(step.name.to_owned());
            }
            std::future::ready(Ok(()))
        }

        fn start_feed(&self) -> impl std::future::Future<Output = Vec<QueueError>> {
            std::future::ready(Vec::new())
        }

        fn feed(
            &self,
            _: &str,
            _: &[&str],
            _: i64,
        ) -> impl std::future::Future<Output = Vec<QueueError>> {
            std::future::ready(Vec::new())
        }

        fn close_feed(&self) -> Option<QueueError> {
            None
        }

        fn failed(&self, _: &QueueError) {}
    }

    #[test]
    fn explicit_display_name_ignores_token_and_reports_no_update() {
        let mut step = base_step();
        step.display_name = Some("Explicit Name".to_owned());
        step.display_name_token = Some(expr("matrix.node"));
        let matrix = ContextData::Dictionary(vec![(
            "node".to_owned(),
            Some(ContextData::String("20".to_owned())),
        )]);
        let contexts = Contexts::new([("matrix", Some(&matrix))]);
        let templates = Templates::new(&[], &contexts, Functions::Step);
        let mut state = StepDisplayName::new(&step);

        assert_eq!(
            state.evaluate(&step, &templates, &SecretMasker::new()),
            Ok(false)
        );
        assert_eq!(state.name(), "Explicit Name");
        assert_eq!(state.take_debug(), None);
    }

    #[test]
    fn display_name_token_evaluates_and_masks_secrets() {
        let mut step = base_step();
        step.display_name_token = Some(expr("format('Deploy {0}', secrets.token)"));
        let secrets = ContextData::Dictionary(vec![(
            "token".to_owned(),
            Some(ContextData::String("secret-xyz".to_owned())),
        )]);
        let contexts = Contexts::new([("secrets", Some(&secrets))]);
        let templates = Templates::new(&[], &contexts, Functions::Step);
        let mut masker = SecretMasker::new();
        assert!(masker.add_value("secret-xyz").is_ok());
        let mut state = StepDisplayName::new(&step);

        assert_eq!(state.evaluate(&step, &templates, &masker), Ok(true));
        assert_eq!(state.name(), "Deploy ***");
        assert_eq!(
            state.take_debug().as_deref(),
            Some("Set step 'action' display name to: 'Deploy ***'")
        );
        assert_eq!(state.evaluate(&step, &templates, &masker), Ok(false));
        assert_eq!(state.take_debug(), None);
    }

    #[test]
    fn missing_context_keeps_pretty_display_name_until_available() {
        let mut step = base_step();
        step.display_name_token = Some(expr("format('Build {0}', a || b)"));
        let empty = Contexts::new([]);
        let empty_templates = Templates::new(&[], &empty, Functions::Step);
        let mut state = StepDisplayName::new(&step);

        assert_eq!(
            state.evaluate(&step, &empty_templates, &SecretMasker::new()),
            Ok(false)
        );
        assert_eq!(state.name(), "Build ${{ a || b }}");

        let mut simple = base_step();
        simple.display_name_token = Some(expr("matrix.node"));
        let mut simple_state = StepDisplayName::new(&simple);
        assert_eq!(
            simple_state.evaluate(&simple, &empty_templates, &SecretMasker::new()),
            Ok(false)
        );
        assert_eq!(simple_state.name(), "${{ matrix.node }}");

        let mut aligned = base_step();
        aligned.display_name_token = Some(expr("format('Build {0,20:x}', matrix.node)"));
        let mut aligned_state = StepDisplayName::new(&aligned);
        assert_eq!(
            aligned_state.evaluate(&aligned, &empty_templates, &SecretMasker::new()),
            Ok(false)
        );
        assert_eq!(aligned_state.name(), "Build   ${{ matrix.node }}");
    }

    #[test]
    fn script_and_action_references_use_run_prefix_and_first_line() {
        let contexts = Contexts::new([]);
        let templates = Templates::new(&[], &contexts, Functions::Step);
        let masker = SecretMasker::new();

        let step = script_step(lit("  \n\techo one\necho two"));
        let mut state = StepDisplayName::new(&step);
        assert_eq!(state.evaluate(&step, &templates, &masker), Ok(true));
        assert_eq!(state.name(), "Run echo one");

        let empty_script = script_step(lit(""));
        let mut empty_state = StepDisplayName::new(&empty_script);
        assert_eq!(
            empty_state.evaluate(&empty_script, &templates, &masker),
            Ok(true)
        );
        assert_eq!(empty_state.name(), "run");

        let mut container = base_step();
        container.reference = StepReference::ContainerRegistry {
            image: Some("ubuntu:24.04".to_owned()),
        };
        let mut container_state = StepDisplayName::new(&container);
        assert_eq!(
            container_state.evaluate(&container, &templates, &masker),
            Ok(true)
        );
        assert_eq!(container_state.name(), "Run ubuntu:24.04");

        let mut local_action = base_step();
        local_action.reference = StepReference::Repository {
            name: None,
            git_ref: None,
            repository_type: Some("self".to_owned()),
            path: Some("./.github/actions/my-action".to_owned()),
        };
        let mut local_state = StepDisplayName::new(&local_action);
        assert_eq!(
            local_state.evaluate(&local_action, &templates, &masker),
            Ok(true)
        );
        assert_eq!(local_state.name(), "Run ./.github/actions/my-action");

        let mut remote_action = base_step();
        remote_action.reference = StepReference::Repository {
            name: Some("owner/repo".to_owned()),
            git_ref: Some("v1".to_owned()),
            repository_type: None,
            path: Some("subdir".to_owned()),
        };
        let mut remote_state = StepDisplayName::new(&remote_action);
        assert_eq!(
            remote_state.evaluate(&remote_action, &templates, &masker),
            Ok(true)
        );
        assert_eq!(remote_state.name(), "Run owner/repo/subdir@v1");
    }

    #[test]
    fn hostile_tokens_return_errors_or_fallback_without_panicking() {
        let contexts = Contexts::new([]);
        let templates = Templates::new(&[], &contexts, Functions::Step);
        let masker = SecretMasker::new();

        let mut mapping_name = base_step();
        mapping_name.display_name_token = Some(Token::new(TokenValue::Mapping(vec![])));
        let mut state = StepDisplayName::new(&mapping_name);
        assert_eq!(
            state.evaluate(&mapping_name, &templates, &masker),
            Ok(false)
        );
        assert_eq!(state.name(), "run");

        let mut bad_syntax = base_step();
        bad_syntax.display_name_token = Some(expr("matrix..node"));
        let mut bad_state = StepDisplayName::new(&bad_syntax);
        assert!(matches!(
            bad_state.evaluate(&bad_syntax, &templates, &masker),
            Err(DisplayError::Syntax(_))
        ));

        let mut bad_template = base_step();
        bad_template.display_name_token = Some(Token {
            value: TokenValue::Expression("format('{0', 'x')".to_owned()),
            position: Position::default(),
        });
        let mut tpl_state = StepDisplayName::new(&bad_template);
        let Err(DisplayError::Template { token, .. }) =
            tpl_state.evaluate(&bad_template, &templates, &masker)
        else {
            panic!("expected template validation error");
        };
        assert_eq!(token, "${{ format('{0', 'x') }}");
    }

    #[tokio::test(start_paused = true)]
    async fn try_update_renames_timeline_record_and_survives_errors() {
        let Ok(dir) = tempfile::tempdir() else {
            panic!("create temp dir");
        };
        let queues = Queues::new(FakeSender::default());
        let matrix = ContextData::Dictionary(vec![(
            "node".to_owned(),
            Some(ContextData::String("20".to_owned())),
        )]);
        let contexts = Contexts::new([("matrix", Some(&matrix))]);
        let templates = Templates::new(&[], &contexts, Functions::Step);

        let mut step = base_step();
        step.display_name_token = Some(expr("format('Node {0}', matrix.node)"));
        let mut state = StepDisplayName::new(&step);

        let mut broken = base_step();
        broken.display_name_token = Some(expr("matrix..node"));
        let mut broken_state = StepDisplayName::new(&broken);

        let result = queues
            .serve(async {
                let mut timeline =
                    Timeline::new(&queues, SecretMasker::new(), dir.path(), JOB, clock)?;
                timeline.set_debug(true);
                let mut run = timeline.step(STEP_ID, "Node ${{ matrix.node }}")?;
                timeline.start(&mut run);
                assert!(state.try_update(&step, &[], &contexts, &mut timeline, &mut run)?);
                assert!(
                    broken_state
                        .evaluate(&broken, &templates, timeline.masker())
                        .is_err()
                );
                assert!(broken_state.try_update(
                    &broken,
                    &[],
                    &contexts,
                    &mut timeline,
                    &mut run
                )?);
                let record = timeline.complete(run, TaskResult::Succeeded)?;
                assert_eq!(record.name, "Node 20");
                timeline.end()
            })
            .await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(
            queues.sender().updates.borrow().last().map(String::as_str),
            Some("Node 20")
        );
        assert!(
            queues
                .sender()
                .uploads
                .borrow()
                .iter()
                .any(|text| text.contains("##[debug]Set step 'action' display name to: 'Node 20'")),
            "{:?}",
            queues.sender().uploads.borrow()
        );
    }
}
