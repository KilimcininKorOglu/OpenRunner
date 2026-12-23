//! Evaluates the expressions of a template and turns their results into
//! template values, charging each value it builds.

use std::rc::Rc;

use openrunner_expr::{
    Data, DataKind, Function, Item, Owned, StepStatus, Value, eq_ignore_case, parse,
};
use openrunner_protocol::job_message::Position;

use crate::context::Context;
use crate::data::{ContextValue, Contexts};
use crate::error::Failure;
use crate::memory::MIN_OBJECT_SIZE;
use crate::node::{Made, MadeValue, Node};
use crate::reader::Expand;

/// The text of an expression that holds nothing.
const EMPTY_EXPRESSION: &str = "The expression is empty";

/// Contexts every expression may name; a missing one reads as null.
const CONTEXT_NAMES: &[&str] = &[
    "github", "strategy", "matrix", "needs", "secrets", "steps", "inputs", "job", "runner", "env",
    "vars",
];

/// The status functions a step registers.
const STEP_FUNCTIONS: &[Function] = &[
    Function::Always,
    Function::Cancelled,
    Function::Failure,
    Function::Success,
    Function::HashFiles,
];

/// The same names with nothing registered: each gives null.
const JOB_FUNCTIONS: &[Function] = &[
    Function::Ignored("always"),
    Function::Ignored("cancelled"),
    Function::Ignored("failure"),
    Function::Ignored("hashFiles"),
    Function::Ignored("success"),
];

/// The functions an evaluation registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Functions {
    /// The status functions and `hashFiles` of a step.
    Step,
    /// None: `always`, `cancelled`, `failure`, `hashFiles` and `success`
    /// accept any arguments, read none of them and give null.
    Job,
}

/// What a caller expects of an expression result.
#[derive(Clone, Copy)]
enum Want {
    Any,
    String,
    Mapping,
}

pub(crate) struct Expressions<'c> {
    contexts: Vec<(&'c str, ContextValue<'c>)>,
    names: Vec<&'c str>,
    functions: &'static [Function],
    status: Option<StepStatus>,
}

impl<'c> Expressions<'c> {
    pub(crate) fn new(
        contexts: &'c Contexts<'_>,
        functions: Functions,
        status: Option<StepStatus>,
    ) -> Self {
        let contexts = contexts.data();
        let mut names: Vec<&'c str> = contexts.iter().map(|&(name, _)| name).collect();
        for &name in CONTEXT_NAMES {
            if !names.iter().any(|known| eq_ignore_case(known, name)) {
                names.push(name);
            }
        }
        let functions = match functions {
            Functions::Step => STEP_FUNCTIONS,
            Functions::Job => JOB_FUNCTIONS,
        };
        Self {
            contexts,
            names,
            functions,
            status,
        }
    }

    fn run<'a>(
        &self,
        ctx: &mut Context<'_>,
        expression: &str,
        position: Position,
        want: Want,
    ) -> Result<Node<'a>, Failure> {
        let tree = parse(expression, &self.names, self.functions)
            .map_err(|error| Failure::Expression(error.to_string()))?
            .ok_or_else(|| Failure::Expression(EMPTY_EXPRESSION.to_owned()))?;
        let max = usize::try_from(ctx.memory.max_bytes()).unwrap_or(usize::MAX);
        let value = tree
            .evaluate_traced(&self.contexts, self.status, max, ctx.trace)
            .map_err(|error| Failure::Expression(error.to_string()))?;
        let made = match want {
            Want::Any => convert(ctx, &value, position)?,
            Want::String => string_of(ctx, &value, expression, position)?,
            Want::Mapping => mapping_of(ctx, &value, position)?,
        };
        Ok(Node::Made(made))
    }
}

impl<'a> Expand<'a> for Expressions<'_> {
    fn template(
        &mut self,
        ctx: &mut Context<'_>,
        expression: &str,
        position: Position,
    ) -> Result<Node<'a>, Failure> {
        self.run(ctx, expression, position, Want::Any)
    }

    fn string(
        &mut self,
        ctx: &mut Context<'_>,
        expression: &str,
        position: Position,
    ) -> Result<Node<'a>, Failure> {
        self.run(ctx, expression, position, Want::String)
    }

    fn mapping(
        &mut self,
        ctx: &mut Context<'_>,
        expression: &str,
        position: Position,
    ) -> Result<Node<'a>, Failure> {
        self.run(ctx, expression, position, Want::Mapping)
    }
}

/// A built scalar, charged.
fn literal(
    ctx: &mut Context<'_>,
    value: MadeValue,
    position: Position,
) -> Result<Rc<Made>, Failure> {
    let made = Rc::new(Made { value, position });
    ctx.memory.add_bytes(Node::Made(Rc::clone(&made)).bytes())?;
    Ok(made)
}

/// A result as a template value: scalars stay scalars, arrays become
/// sequences and objects become mappings, all at `position`.
fn convert<'d, D: Data<'d>>(
    ctx: &mut Context<'_>,
    value: &Value<'_, D>,
    position: Position,
) -> Result<Rc<Made>, Failure> {
    match value {
        Value::Null => literal(ctx, MadeValue::Null, position),
        Value::Boolean(value) => literal(ctx, MadeValue::Boolean(*value), position),
        Value::Number(value) => literal(ctx, MadeValue::Number(*value), position),
        Value::String(text) => literal(ctx, MadeValue::String(text.to_string()), position),
        Value::Array(data) | Value::Object(data) => convert_data(ctx, *data, position),
        Value::OwnedArray(items) => owned_sequence(ctx, items, position),
        Value::OwnedObject(pairs) => owned_mapping(ctx, pairs, position),
        Value::Filtered(items) => filtered_sequence(ctx, items, position),
    }
}

fn convert_data<'d, D: Data<'d>>(
    ctx: &mut Context<'_>,
    data: D,
    position: Position,
) -> Result<Rc<Made>, Failure> {
    match data.kind() {
        DataKind::Null => literal(ctx, MadeValue::Null, position),
        DataKind::Boolean(value) => literal(ctx, MadeValue::Boolean(value), position),
        DataKind::Number(value) => literal(ctx, MadeValue::Number(value), position),
        DataKind::String(text) => literal(ctx, MadeValue::String(text.to_owned()), position),
        DataKind::Array => sequence(ctx, data.values().into_iter(), position),
        DataKind::Object => mapping(ctx, data.pairs(), position),
    }
}

fn convert_owned(
    ctx: &mut Context<'_>,
    owned: &Owned,
    position: Position,
) -> Result<Rc<Made>, Failure> {
    match owned {
        Owned::Null => literal(ctx, MadeValue::Null, position),
        Owned::Boolean(value) => literal(ctx, MadeValue::Boolean(*value), position),
        Owned::Number(value) => literal(ctx, MadeValue::Number(*value), position),
        Owned::String(text) => literal(ctx, MadeValue::String(text.clone()), position),
        Owned::Array(items) => owned_sequence(ctx, items, position),
        Owned::Object(pairs) => owned_mapping(ctx, pairs, position),
    }
}

fn convert_item<'d, D: Data<'d>>(
    ctx: &mut Context<'_>,
    item: &Item<D>,
    position: Position,
) -> Result<Rc<Made>, Failure> {
    match item {
        Item::Borrowed(data) => convert_data(ctx, *data, position),
        Item::Owned(owned) => convert_owned(ctx, owned, position),
    }
}

/// A sequence, charged before its items.
fn sequence<'d, D: Data<'d>>(
    ctx: &mut Context<'_>,
    items: impl Iterator<Item = D>,
    position: Position,
) -> Result<Rc<Made>, Failure> {
    ctx.memory.add_bytes(MIN_OBJECT_SIZE)?;
    let mut built = Vec::new();
    for item in items {
        built.push(convert_data(ctx, item, position)?);
    }
    Ok(Rc::new(Made {
        value: MadeValue::Sequence(built),
        position,
    }))
}

fn owned_sequence(
    ctx: &mut Context<'_>,
    items: &[Owned],
    position: Position,
) -> Result<Rc<Made>, Failure> {
    ctx.memory.add_bytes(MIN_OBJECT_SIZE)?;
    let mut built = Vec::with_capacity(items.len());
    for item in items {
        built.push(convert_owned(ctx, item, position)?);
    }
    Ok(Rc::new(Made {
        value: MadeValue::Sequence(built),
        position,
    }))
}

fn filtered_sequence<'d, D: Data<'d>>(
    ctx: &mut Context<'_>,
    items: &[Item<D>],
    position: Position,
) -> Result<Rc<Made>, Failure> {
    ctx.memory.add_bytes(MIN_OBJECT_SIZE)?;
    let mut built = Vec::with_capacity(items.len());
    for item in items {
        built.push(convert_item(ctx, item, position)?);
    }
    Ok(Rc::new(Made {
        value: MadeValue::Sequence(built),
        position,
    }))
}

/// A mapping, charged before its pairs; each key is charged before its value.
fn mapping<'d, D: Data<'d>>(
    ctx: &mut Context<'_>,
    pairs: Vec<(&'d str, D)>,
    position: Position,
) -> Result<Rc<Made>, Failure> {
    ctx.memory.add_bytes(MIN_OBJECT_SIZE)?;
    let mut built = Vec::new();
    for (key, value) in pairs {
        let key = literal(ctx, MadeValue::String(key.to_owned()), position)?;
        built.push((key, convert_data(ctx, value, position)?));
    }
    Ok(Rc::new(Made {
        value: MadeValue::Mapping(built),
        position,
    }))
}

fn owned_mapping(
    ctx: &mut Context<'_>,
    pairs: &[(String, Owned)],
    position: Position,
) -> Result<Rc<Made>, Failure> {
    ctx.memory.add_bytes(MIN_OBJECT_SIZE)?;
    let mut built = Vec::with_capacity(pairs.len());
    for (key, value) in pairs {
        let key = literal(ctx, MadeValue::String(key.clone()), position)?;
        built.push((key, convert_owned(ctx, value, position)?));
    }
    Ok(Rc::new(Made {
        value: MadeValue::Mapping(built),
        position,
    }))
}

/// A result as text. An array or object is recorded as an error and gives
/// the expression text.
fn string_of<D>(
    ctx: &mut Context<'_>,
    value: &Value<'_, D>,
    expression: &str,
    position: Position,
) -> Result<Rc<Made>, Failure>
where
    D: Copy,
{
    let text = match value {
        Value::Array(_)
        | Value::Object(_)
        | Value::OwnedArray(_)
        | Value::OwnedObject(_)
        | Value::Filtered(_) => {
            ctx.error(&position, "Expected a string")?;
            expression.to_owned()
        }
        scalar => scalar.to_text().into_owned(),
    };
    literal(ctx, MadeValue::String(text), position)
}

/// A result as a mapping. Anything else is recorded as an error and gives an
/// empty mapping; what the conversion charged stays charged.
fn mapping_of<'d, D: Data<'d>>(
    ctx: &mut Context<'_>,
    value: &Value<'_, D>,
    position: Position,
) -> Result<Rc<Made>, Failure> {
    let made = convert(ctx, value, position)?;
    if matches!(made.value, MadeValue::Mapping(_)) {
        return Ok(made);
    }
    ctx.error(&position, "Expected a mapping")?;
    ctx.memory.add_bytes(MIN_OBJECT_SIZE)?;
    Ok(Rc::new(Made {
        value: MadeValue::Mapping(Vec::new()),
        position,
    }))
}
