//! Evaluates the template tokens of a job message: step env, if, inputs,
//! display name, continue-on-error and job defaults.

mod container;
mod context;
mod convert;
mod data;
mod display;
mod error;
mod evaluate;
mod expand;
pub mod manifest;
mod memory;
mod node;
mod reader;
mod schema;
mod yaml;

use std::fmt::{self, Display, Formatter};

use openrunner_expr::StepStatus;
use openrunner_protocol::job_message::{Token, TokenValue};

pub use openrunner_expr::Trace;

pub use container::{ContainerCredentials, JobContainerSpec};
pub use data::Contexts;
pub use display::{scalar_display_string, scalar_display_string_with, trim_display};
pub use expand::Functions;
pub use manifest::{
    ActionInputDef, ActionManifest, ActionRuns, CompositeRuns, CompositeStep, CompositeStepKind,
    DockerRuns, NodeRuns, parse_action_manifest,
};
pub use yaml::ManifestError;

use context::Context;
use convert::{DEFAULTS_RUN, ENVIRONMENT, INPUTS, JOB_OUTPUTS, Names};
use expand::Expressions;
use memory::Limits;
use schema::Def;

/// Why a template gave no value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplateError {
    /// The errors recorded while the template was read, in their order.
    Invalid(Vec<String>),
    /// A failure outside the reading of the template.
    Failed(String),
}

impl Display for TemplateError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            TemplateError::Invalid(errors) => {
                write!(f, "The template is not valid. {}", errors.join(","))
            }
            TemplateError::Failed(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for TemplateError {}

/// Evaluates templates against shared contexts, which keep the key index
/// each dictionary builds on its first lookup.
pub struct Templates<'t> {
    files: &'t [String],
    contexts: &'t Contexts<'t>,
    functions: Functions,
    limits: Limits,
    trace: Option<&'t dyn Trace>,
}

impl<'t> Templates<'t> {
    /// Templates whose positions name `files`, counted from 1.
    #[must_use]
    pub fn new(files: &'t [String], contexts: &'t Contexts<'t>, functions: Functions) -> Self {
        Self {
            files,
            contexts,
            functions,
            limits: Limits::DEFAULT,
            trace: None,
        }
    }

    /// The same templates, which write to `trace` how each expression came
    /// to its result and which errors were recorded.
    #[must_use]
    pub fn with_trace(self, trace: Option<&'t dyn Trace>) -> Self {
        Self { trace, ..self }
    }

    #[cfg(test)]
    pub(crate) fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// The value of `token` read against `def`; errors recorded while it
    /// is read, or by `convert`, fail it.
    fn evaluate<T>(
        &self,
        token: &Token,
        def: Def,
        status: Option<StepStatus>,
        convert: impl FnOnce(&Token) -> Result<T, String>,
    ) -> Result<T, TemplateError> {
        let ctx = Context::new(self.files, self.limits)
            .map_err(|failure| TemplateError::Failed(failure.to_string()))?
            .traced(self.trace);
        let hook = Expressions::new(self.contexts, self.functions, status);
        let (value, errors) = evaluate::run(token, def, ctx, hook);
        match value {
            Some(value) if errors.is_empty() => {
                convert(&value).map_err(|error| TemplateError::Invalid(vec![error]))
            }
            _ => Err(TemplateError::Invalid(errors)),
        }
    }

    /// The step environment, in its order; a key compares exactly.
    ///
    /// # Errors
    ///
    /// The errors of the template or of its value.
    pub fn step_env(&self, token: Option<&Token>) -> Result<Vec<(String, String)>, TemplateError> {
        self.string_pairs(token, Def::StringMapping, &ENVIRONMENT, false)
            .map(Option::unwrap_or_default)
    }

    /// The step inputs, in their order; a key compares without case.
    ///
    /// # Errors
    ///
    /// The errors of the template or of its value.
    pub fn step_inputs(
        &self,
        token: Option<&Token>,
    ) -> Result<Vec<(String, String)>, TemplateError> {
        self.string_pairs(token, Def::StringMapping, &INPUTS, true)
            .map(Option::unwrap_or_default)
    }

    /// The `run` defaults of the job; none without a token.
    ///
    /// # Errors
    ///
    /// The errors of the template or of its value.
    pub fn job_defaults_run(
        &self,
        token: Option<&Token>,
    ) -> Result<Option<Vec<(String, String)>>, TemplateError> {
        self.string_pairs(token, Def::JobDefaultsRun, &DEFAULTS_RUN, true)
    }

    /// The `outputs` mapping of a job, evaluated after steps run.
    ///
    /// # Errors
    ///
    /// The errors of the template or of its value.
    pub fn job_outputs(
        &self,
        token: Option<&Token>,
    ) -> Result<Vec<(String, String)>, TemplateError> {
        self.string_pairs(token, Def::StringMapping, &JOB_OUTPUTS, true)
            .map(Option::unwrap_or_default)
    }

    fn string_pairs(
        &self,
        token: Option<&Token>,
        def: Def,
        names: &Names,
        ignore_case: bool,
    ) -> Result<Option<Vec<(String, String)>>, TemplateError> {
        let Some(token) = given(token) else {
            return Ok(None);
        };
        self.evaluate(token, def, None, |value| {
            convert::string_pairs(value, names, ignore_case)
        })
        .map(Some)
    }

    /// Whether the step runs, with `status` for its status functions.
    ///
    /// # Errors
    ///
    /// A missing or null token, or the errors of the template or of its
    /// value.
    pub fn step_if(
        &self,
        token: Option<&Token>,
        status: impl Into<StepStatus>,
    ) -> Result<bool, TemplateError> {
        let Some(token) = given(token) else {
            return Err(TemplateError::Failed("Step if cannot be null".to_owned()));
        };
        self.evaluate(
            token,
            Def::StepIfResult,
            Some(status.into()),
            convert::condition,
        )
    }

    /// The step display name; none without a token.
    ///
    /// # Errors
    ///
    /// The errors of the template or of its value.
    pub fn step_display_name(
        &self,
        token: Option<&Token>,
    ) -> Result<Option<String>, TemplateError> {
        let Some(token) = given(token) else {
            return Ok(None);
        };
        self.evaluate(token, Def::String, None, |value| {
            convert::string(value, "step name")
        })
        .map(Some)
    }

    /// Whether the step continues on error; false without a token.
    ///
    /// # Errors
    ///
    /// The errors of the template or of its value.
    pub fn step_continue_on_error(&self, token: Option<&Token>) -> Result<bool, TemplateError> {
        let Some(token) = given(token) else {
            return Ok(false);
        };
        self.evaluate(token, Def::Boolean, None, |value| {
            convert::boolean(value, "step continue-on-error")
        })
    }

    /// The default value of an action input; empty string without a token.
    ///
    /// # Errors
    ///
    /// The errors of the template or of its value.
    pub fn default_input(&self, token: Option<&Token>) -> Result<String, TemplateError> {
        let Some(token) = given(token) else {
            return Ok(String::new());
        };
        self.evaluate(token, Def::String, None, |value| {
            convert::string(value, "default input")
        })
    }

    /// Evaluated container action arguments.
    ///
    /// # Errors
    ///
    /// The errors of the template or of its value.
    pub fn container_args(&self, token: Option<&Token>) -> Result<Vec<String>, TemplateError> {
        let Some(token) = given(token) else {
            return Ok(Vec::new());
        };
        self.evaluate(token, Def::ContainerArgs, None, |value| {
            convert::string_sequence(value, "container args")
        })
    }

    /// Evaluated container action environment variables.
    ///
    /// # Errors
    ///
    /// The errors of the template or of its value.
    pub fn container_env(
        &self,
        token: Option<&Token>,
    ) -> Result<Vec<(String, String)>, TemplateError> {
        self.string_pairs(token, Def::StringMapping, &ENVIRONMENT, true)
            .map(Option::unwrap_or_default)
    }

    /// Evaluated composite action outputs `(name, value)`.
    ///
    /// # Errors
    ///
    /// The errors of the template or of its value.
    pub fn composite_outputs(
        &self,
        token: Option<&Token>,
    ) -> Result<Vec<(String, String)>, TemplateError> {
        let Some(token) = given(token) else {
            return Ok(Vec::new());
        };
        self.evaluate(
            token,
            Def::CompositeOutputs,
            None,
            convert::composite_outputs,
        )
    }

    /// Evaluated scalar field such as composite `run`, `shell`, or `working-directory`.
    ///
    /// # Errors
    ///
    /// The errors of the template or of its value.
    pub fn step_scalar(
        &self,
        token: Option<&Token>,
        reading: &str,
    ) -> Result<Option<String>, TemplateError> {
        let Some(token) = given(token) else {
            return Ok(None);
        };
        self.evaluate(token, Def::String, None, |value| {
            convert::string(value, reading)
        })
        .map(Some)
    }

    /// Evaluates `step.timeoutInMinutes`; missing or null defaults to `0`.
    ///
    /// # Errors
    ///
    /// The errors of the template or when the evaluated value is not a valid finite integer.
    pub fn step_timeout(&self, token: Option<&Token>) -> Result<i32, TemplateError> {
        let Some(token) = given(token) else {
            return Ok(0);
        };
        self.evaluate(token, Def::Number, None, convert::step_timeout)
    }

    /// Evaluates `jobContainer` into an optional [`JobContainerSpec`].
    ///
    /// # Errors
    ///
    /// The errors of the template or of its value.
    pub fn job_container(
        &self,
        token: Option<&Token>,
    ) -> Result<Option<JobContainerSpec>, TemplateError> {
        let Some(token) = given(token) else {
            return Ok(None);
        };
        self.evaluate(token, Def::Container, None, container::job_container)
    }

    /// Evaluates `jobServiceContainers` into `(alias, spec)` pairs in order.
    ///
    /// # Errors
    ///
    /// The errors of the template or of its value.
    pub fn job_service_containers(
        &self,
        token: Option<&Token>,
        allow_command: bool,
    ) -> Result<Vec<(String, Option<JobContainerSpec>)>, TemplateError> {
        let Some(token) = given(token) else {
            return Ok(Vec::new());
        };
        let def = if allow_command {
            Def::ServicesWithCommand
        } else {
            Def::Services
        };
        self.evaluate(token, def, None, container::job_services)
    }
}

/// The token, unless it is missing or null.
fn given(token: Option<&Token>) -> Option<&Token> {
    token.filter(|token| !matches!(token.value, TokenValue::Null))
}

#[cfg(test)]
mod reader_tests;

#[cfg(test)]
mod template_tests;
