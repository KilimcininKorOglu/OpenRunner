//! Writes how the expressions of a template came to their results to the log
//! of a step, as debug lines.

use std::cell::RefCell;

use openrunner_template::Trace;
use openrunner_worker::log::LogError;
use openrunner_worker::queue::Sender;
use openrunner_worker::timeline::{StepRun, Timeline};

use crate::script::Sink;
use crate::steps::ScriptSink;

/// The log of a step while its templates are evaluated.
pub(crate) struct ExpressionLog<'l> {
    wanted: bool,
    log: RefCell<&'l mut dyn Sink>,
}

impl<'l> ExpressionLog<'l> {
    pub(crate) fn new(log: &'l mut dyn Sink) -> Self {
        Self {
            wanted: log.writes_debug(),
            log: RefCell::new(log),
        }
    }

    /// The trace of the templates; none when the log drops debug lines.
    pub(crate) fn trace(&self) -> Option<&dyn Trace> {
        if self.wanted { Some(self) } else { None }
    }
}

impl Trace for ExpressionLog<'_> {
    fn mask(&self, text: &str) -> String {
        self.log.borrow().mask(text)
    }

    fn line(&self, text: &str) {
        self.log.borrow_mut().debug(text);
    }
}

/// The result of `evaluate`, whose templates write to the log of `step`.
///
/// # Errors
///
/// The first line that cannot be written.
pub(crate) fn traced<S: Sender, T>(
    timeline: &mut Timeline<'_, S>,
    step: &mut StepRun,
    evaluate: impl FnOnce(&ExpressionLog<'_>) -> T,
) -> Result<T, LogError> {
    let mut sink = ScriptSink::new(timeline, step);
    let value = evaluate(&ExpressionLog::new(&mut sink));
    sink.finish().map(|()| value)
}
