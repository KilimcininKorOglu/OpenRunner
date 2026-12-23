//! The evaluator: each node's evaluation with its memory accounting.

use std::borrow::Cow;
use std::cmp::Ordering;

use crate::casing::eq_ignore_case;
use crate::error::EvalError;
use crate::functions::TextMatch;
use crate::lexer::Op;
use crate::node::{Call, Literal, Node};
use crate::parser::Expression;
use crate::trace::{Trace, Tracer};
use crate::value::{self, Data, DataKind, Item, Owned, Value};

/// The status of a job or of a composite action; it is Success when there is
/// none yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobStatus {
    Success,
    Failure,
    Cancelled,
    Skipped,
}

/// The statuses the status functions of a step read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepStatus {
    /// Of the job or the composite action the step belongs to, for
    /// `success()` and `failure()`.
    pub around: JobStatus,
    /// Of the job, for `cancelled()`.
    pub job: JobStatus,
}

impl From<JobStatus> for StepStatus {
    /// The statuses of a step that belongs to a job with this status.
    fn from(job: JobStatus) -> Self {
        Self { around: job, job }
    }
}

/// The memory limit when the caller passes 0: 1 MiB.
const DEFAULT_MAX_MEMORY: usize = 1_048_576;
/// The size counted for any value but a string.
const MIN_OBJECT_SIZE: usize = 24;
/// The size counted for an empty string.
const STRING_BASE_SIZE: usize = 26;
/// The size counted for a pointer on a 64-bit target.
const POINTER_SIZE: usize = 8;

/// The size counted for a string: two bytes per UTF-16 code unit.
pub(crate) fn string_size(text: &str) -> usize {
    STRING_BASE_SIZE + 2 * text.encode_utf16().count()
}

pub(crate) fn value_size<D>(value: &Value<'_, D>) -> usize {
    match value {
        Value::String(text) => string_size(text),
        _ => MIN_OBJECT_SIZE,
    }
}

impl Expression {
    /// Evaluates the expression.
    /// `contexts` are the named values (looked up without case); `status`
    /// is `None` outside the condition of a step, and then `success()`,
    /// `failure()` and `cancelled()` fail; `max_memory` 0 is 1 MiB. The
    /// result can borrow from the expression and from the data.
    ///
    /// # Errors
    ///
    /// An `EvalError` when the expression cannot be evaluated.
    pub fn evaluate<'v, 'd: 'v, D: Data<'d>>(
        &'v self,
        contexts: &[(&str, D)],
        status: Option<StepStatus>,
        max_memory: usize,
    ) -> Result<Value<'v, D>, EvalError> {
        self.evaluate_traced(contexts, status, max_memory, None)
    }

    /// Evaluates the expression as `evaluate` does and writes to `trace` how
    /// each part of it came to its result. A failed evaluation leaves the
    /// lines up to the failure.
    ///
    /// # Errors
    ///
    /// An `EvalError` when the expression cannot be evaluated.
    pub fn evaluate_traced<'v, 'd: 'v, D: Data<'d>>(
        &'v self,
        contexts: &[(&str, D)],
        status: Option<StepStatus>,
        max_memory: usize,
        trace: Option<&dyn Trace>,
    ) -> Result<Value<'v, D>, EvalError> {
        let max = if max_memory == 0 {
            DEFAULT_MAX_MEMORY
        } else {
            max_memory
        };
        let mut evaluator = Evaluator {
            root: &self.root,
            contexts,
            status,
            max,
            levels: Vec::new(),
            total: 0,
            tracer: trace.map(|out| Tracer::new(out, max)),
        };
        if let Some(tracer) = &evaluator.tracer {
            tracer.start(&self.root);
        }
        let value = evaluator.evaluate(&self.root, 0)?.value;
        if let Some(tracer) = &evaluator.tracer {
            tracer.finish(&self.root, &value);
        }
        Ok(value)
    }
}

pub(crate) struct Evaluated<'v, D> {
    pub(crate) value: Value<'v, D>,
    /// A primitive read from the context.
    raw: bool,
    /// The size the node reports for its result, when it counts one itself.
    bytes: Option<usize>,
}

impl<'v, D> Evaluated<'v, D> {
    pub(crate) fn plain(value: Value<'v, D>) -> Self {
        Evaluated {
            value,
            raw: false,
            bytes: None,
        }
    }
}

/// The memory one node builds up while it runs.
pub(crate) struct Counter<'v> {
    node: &'v Node,
    bytes: usize,
    max: usize,
}

impl Counter<'_> {
    pub(crate) fn add(&mut self, amount: usize) -> Result<(), EvalError> {
        let bytes = self.bytes + amount;
        if bytes > self.max {
            return Err(EvalError::Memory(self.node.to_string()));
        }
        self.bytes = bytes;
        Ok(())
    }
}

pub(crate) struct Evaluator<'v, 'c, D> {
    root: &'v Node,
    pub(crate) contexts: &'c [(&'c str, D)],
    status: Option<StepStatus>,
    max: usize,
    /// The memory of each depth level, up to the deepest active one.
    levels: Vec<usize>,
    total: usize,
    pub(crate) tracer: Option<Tracer<'c>>,
}

impl<'v, 'd: 'v, D: Data<'d>> Evaluator<'v, '_, D> {
    /// Counts `bytes` at `level`: a trimming result frees the levels
    /// below it; the total may not pass the limit.
    fn add_memory(&mut self, level: usize, bytes: usize, trim: bool) -> Result<(), EvalError> {
        if trim {
            while self.levels.len() > level + 1 {
                if let Some(amount) = self.levels.pop() {
                    self.total -= amount;
                }
            }
        }
        if self.levels.len() <= level {
            self.levels.resize(level + 1, 0);
        }
        self.levels[level] += bytes;
        self.total += bytes;
        if self.total > self.max {
            return Err(EvalError::Memory(self.root.to_string()));
        }
        Ok(())
    }

    pub(crate) fn counter(&self, node: &'v Node) -> Counter<'v> {
        Counter {
            node,
            bytes: 0,
            max: self.max,
        }
    }

    /// Evaluates a node and counts its result.
    pub(crate) fn evaluate(
        &mut self,
        node: &'v Node,
        level: usize,
    ) -> Result<Evaluated<'v, D>, EvalError> {
        if let Some(tracer) = &self.tracer {
            tracer.enter(node, level);
        }
        let core = self.core(node, level)?;
        let trim = !core.raw && core.value.is_primitive();
        let core_bytes = core.bytes.unwrap_or(if core.raw {
            MIN_OBJECT_SIZE
        } else {
            value_size(&core.value)
        });
        self.add_memory(level, core_bytes, trim)?;
        if core.raw {
            self.add_memory(level, value_size(&core.value), false)?;
        }
        if let Some(tracer) = &mut self.tracer {
            tracer.leave(node, level, &core.value);
        }
        Ok(core)
    }

    fn core(&mut self, node: &'v Node, level: usize) -> Result<Evaluated<'v, D>, EvalError> {
        let child = level + 1;
        let value = match node {
            Node::Literal(literal) => literal_value(literal),
            Node::NamedValue(name) => return Ok(self.named(name)),
            Node::Wildcard => Value::String(Cow::Borrowed("*")),
            Node::Index(pair) => return self.index(node, &pair.0, &pair.1, child),
            Node::Not(operand) => Value::Boolean(!self.evaluate(operand, child)?.value.is_truthy()),
            Node::Compare(op, pair) => Value::Boolean(self.compare(*op, &pair.0, &pair.1, child)?),
            Node::And(operands) => self.and_or(operands, false, child)?,
            Node::Or(operands) => self.and_or(operands, true, child)?,
            Node::Function {
                name,
                call,
                arguments,
            } => return self.call(node, name, *call, arguments, child),
            // The parser refuses a tree that holds this node.
            Node::TooDeep => Value::Null,
        };
        Ok(Evaluated::plain(value))
    }

    /// A named value: the context of that name, compared without case.
    fn named(&self, name: &str) -> Evaluated<'v, D> {
        let found = self
            .contexts
            .iter()
            .find(|(key, _)| eq_ignore_case(key, name))
            .map(|&(_, data)| data);
        match found {
            Some(data) => from_data(data),
            None => Evaluated::plain(Value::Null),
        }
    }

    fn compare(
        &mut self,
        op: Op,
        left: &'v Node,
        right: &'v Node,
        level: usize,
    ) -> Result<bool, EvalError> {
        let left = self.evaluate(left, level)?.value;
        let right = self.evaluate(right, level)?.value;
        let order = || left.order(&right);
        Ok(match op {
            Op::Equal => left.equals(&right),
            Op::NotEqual => !left.equals(&right),
            Op::Greater => order() == Some(Ordering::Greater),
            Op::Less => order() == Some(Ordering::Less),
            Op::GreaterOrEqual => left.equals(&right) || order() == Some(Ordering::Greater),
            Op::LessOrEqual => left.equals(&right) || order() == Some(Ordering::Less),
            Op::Not | Op::And | Op::Or => false,
        })
    }

    /// `And` returns the first falsy operand, `Or` the first truthy one,
    /// else the last; the result is the canonical value, not raw.
    fn and_or(
        &mut self,
        operands: &'v [Node],
        stop_when: bool,
        level: usize,
    ) -> Result<Value<'v, D>, EvalError> {
        let mut last = Value::Null;
        for operand in operands {
            last = self.evaluate(operand, level)?.value;
            if last.is_truthy() == stop_when {
                break;
            }
        }
        Ok(last)
    }

    fn call(
        &mut self,
        node: &'v Node,
        name: &str,
        call: Call,
        arguments: &'v [Node],
        level: usize,
    ) -> Result<Evaluated<'v, D>, EvalError> {
        match call {
            Call::FromJson => self.eval_from_json(arguments, level),
            Call::Case
            | Call::Contains
            | Call::StartsWith
            | Call::EndsWith
            | Call::Join
            | Call::ToJson
            | Call::HashFiles
            | Call::Format => self
                .call_function(node, call, arguments, level)
                .map(Evaluated::plain),
            _ => self
                .call_status(name, call, arguments, level)
                .map(Evaluated::plain),
        }
    }

    fn call_function(
        &mut self,
        node: &'v Node,
        call: Call,
        arguments: &'v [Node],
        level: usize,
    ) -> Result<Value<'v, D>, EvalError> {
        match call {
            Call::Case => self.case(arguments, level),
            Call::Contains => self.contains(arguments, level),
            Call::StartsWith => self.text_match(TextMatch::StartsWith, arguments, level),
            Call::EndsWith => self.text_match(TextMatch::EndsWith, arguments, level),
            Call::Join => self.join(node, arguments, level),
            Call::ToJson => self.eval_to_json(node, arguments, level),
            Call::HashFiles => self.eval_hash_files(arguments, level),
            Call::Format => self.format(node, arguments, level),
            _ => Ok(Value::Null),
        }
    }

    fn call_status(
        &mut self,
        name: &str,
        call: Call,
        arguments: &'v [Node],
        level: usize,
    ) -> Result<Value<'v, D>, EvalError> {
        let flag = match call {
            Call::Ignored => return Ok(Value::Null),
            Call::Always => true,
            Call::Success => self.status()?.around == JobStatus::Success,
            Call::Failure => self.status()?.around == JobStatus::Failure,
            Call::Cancelled => self.status()?.job == JobStatus::Cancelled,
            _ => {
                for argument in arguments {
                    self.evaluate(argument, level)?;
                }
                return Err(EvalError::Unsupported(name.to_owned()));
            }
        };
        Ok(Value::Boolean(flag))
    }

    fn status(&self) -> Result<StepStatus, EvalError> {
        self.status.ok_or(EvalError::NoStatus)
    }

    /// An index or dot access: the index is evaluated only when the left side
    /// is a collection.
    fn index(
        &mut self,
        node: &'v Node,
        left: &'v Node,
        right: &'v Node,
        level: usize,
    ) -> Result<Evaluated<'v, D>, EvalError> {
        let wildcard = matches!(right, Node::Wildcard);
        let collection = self.evaluate(left, level)?.value;
        if !matches!(
            collection,
            Value::Array(_)
                | Value::Object(_)
                | Value::OwnedArray(_)
                | Value::OwnedObject(_)
                | Value::Filtered(_)
        ) {
            let empty = if wildcard {
                Value::Filtered(Vec::new())
            } else {
                Value::Null
            };
            return Ok(Evaluated::plain(empty));
        }
        let key = Key::new(&self.evaluate(right, level)?.value, wildcard);
        let mut counter = self.counter(node);
        index_collection(collection, &key, &mut counter)
    }

    /// The `format` function: the format string is read to the end first;
    /// the arguments are evaluated when the result is built, each once.
    fn format(
        &mut self,
        node: &'v Node,
        arguments: &'v [Node],
        level: usize,
    ) -> Result<Value<'v, D>, EvalError> {
        // The parser gives `format` at least one argument.
        let Some((first, rest)) = arguments.split_first() else {
            return Ok(Value::Null);
        };
        let format = self.evaluate(first, level)?.value.to_text().into_owned();
        let mut reader = FormatReader {
            format: &format,
            arguments: rest.len(),
            counter: self.counter(node),
            segments: Vec::new(),
        };
        let mut index = 0;
        while index < format.len() {
            index = reader.step(index)?;
        }
        let FormatReader {
            mut counter,
            segments,
            ..
        } = reader;
        let mut cache: Vec<Option<(String, &'static str)>> = vec![None; rest.len()];
        let mut result = String::new();
        for segment in segments {
            match segment {
                Segment::Text(text) => result.push_str(text),
                Segment::Argument(index, specifiers) => {
                    let (text, kind) = self.argument(rest, index, &mut cache, level)?;
                    if !specifiers.is_empty() {
                        return Err(EvalError::FormatSpecifiers(specifiers, kind));
                    }
                    if !text.is_empty() {
                        counter.add(string_size(&text))?;
                    }
                    result.push_str(&text);
                }
            }
        }
        Ok(Value::String(Cow::Owned(result)))
    }

    /// The text and kind of a `format` argument, evaluated on first use.
    fn argument(
        &mut self,
        arguments: &'v [Node],
        index: usize,
        cache: &mut [Option<(String, &'static str)>],
        level: usize,
    ) -> Result<(String, &'static str), EvalError> {
        if let Some(Some(cached)) = cache.get(index) {
            return Ok(cached.clone());
        }
        let Some(argument) = arguments.get(index) else {
            return Ok((String::new(), "Null"));
        };
        let value = self.evaluate(argument, level)?.value;
        let pair = (value.to_text().into_owned(), value.kind_name());
        if let Some(slot) = cache.get_mut(index) {
            *slot = Some(pair.clone());
        }
        Ok(pair)
    }
}

fn literal_value<D>(literal: &Literal) -> Value<'_, D> {
    match literal {
        Literal::Null => Value::Null,
        Literal::Boolean(value) => Value::Boolean(*value),
        Literal::Number(value) => Value::Number(*value),
        Literal::String(text) => Value::String(Cow::Borrowed(text)),
    }
}

pub(crate) fn from_data<'v, 'd: 'v, D: Data<'d>>(data: D) -> Evaluated<'v, D> {
    let (value, raw) = value::from_data(data);
    Evaluated {
        value,
        raw,
        bytes: None,
    }
}

pub(crate) fn from_owned_evaluated<'v, D>(owned: &Owned) -> Evaluated<'v, D> {
    let (value, raw) = value::from_owned(owned);
    Evaluated {
        value,
        raw,
        bytes: None,
    }
}

fn found<'v, 'd: 'v, D: Data<'d>>(data: Option<D>) -> Evaluated<'v, D> {
    data.map_or_else(|| Evaluated::plain(Value::Null), from_data)
}

fn found_owned<'v, D>(owned: Option<&Owned>) -> Evaluated<'v, D> {
    owned.map_or_else(|| Evaluated::plain(Value::Null), from_owned_evaluated)
}

fn index_collection<'v, 'd: 'v, D: Data<'d>>(
    collection: Value<'v, D>,
    key: &Key,
    counter: &mut Counter<'v>,
) -> Result<Evaluated<'v, D>, EvalError> {
    match collection {
        Value::Filtered(items) => filter(&items, key, counter),
        Value::Object(data) | Value::Array(data) if key.wildcard => {
            all_items(data.values().into_iter().map(Item::Borrowed), counter)
        }
        Value::OwnedObject(pairs) if key.wildcard => {
            all_items(pairs.iter().map(|(_, v)| Item::Owned(v.clone())), counter)
        }
        Value::OwnedArray(items) if key.wildcard => {
            all_items(items.iter().cloned().map(Item::Owned), counter)
        }
        Value::Object(data) => Ok(found(member(data, key)?)),
        Value::Array(data) => Ok(found(key.number.and_then(|i| data.item(i)))),
        Value::OwnedObject(pairs) => Ok(found_owned(owned_member(&pairs, key))),
        Value::OwnedArray(items) => Ok(found_owned(key.number.and_then(|i| items.get(i)))),
        _ => Ok(Evaluated::plain(Value::Null)),
    }
}

fn owned_member<'p>(pairs: &'p [(String, Owned)], key: &Key) -> Option<&'p Owned> {
    let text = key.text.as_deref()?;
    pairs
        .iter()
        .find(|(name, _)| eq_ignore_case(name, text))
        .map(|(_, value)| value)
}

/// An index value in the forms an object and an array read.
struct Key {
    wildcard: bool,
    /// The text of a primitive index, for an object.
    text: Option<String>,
    /// The floor of the number, when it is 0 to `i32::MAX`, for an array.
    number: Option<usize>,
}

impl Key {
    fn new<D: Copy>(value: &Value<'_, D>, wildcard: bool) -> Self {
        let text = value.is_primitive().then(|| value.to_text().into_owned());
        Key {
            wildcard,
            text,
            number: array_index(value.to_number()),
        }
    }
}

/// `2^52`: adding it to a whole number below it leaves the number in the low
/// bits of the mantissa.
const TWO_POW_52: f64 = 4_503_599_627_370_496.0;

fn array_index(number: f64) -> Option<usize> {
    if number.is_nan() || number < 0.0 {
        return None;
    }
    let floor = number.floor();
    if floor > f64::from(i32::MAX) {
        return None;
    }
    let bits = (floor + TWO_POW_52).to_bits() - TWO_POW_52.to_bits();
    usize::try_from(bits).ok()
}

fn member<'d, D: Data<'d>>(data: D, key: &Key) -> Result<Option<D>, EvalError> {
    match &key.text {
        Some(text) => data.member(text),
        None => Ok(None),
    }
}

/// `*` on an object or array: its items, counted from the minimum object
/// size.
fn all_items<'v, D>(
    items: impl Iterator<Item = Item<D>>,
    counter: &mut Counter<'v>,
) -> Result<Evaluated<'v, D>, EvalError> {
    counter.add(MIN_OBJECT_SIZE)?;
    let mut collected = Vec::new();
    for item in items {
        counter.add(POINTER_SIZE)?;
        collected.push(item);
    }
    Ok(filtered(collected, counter))
}

fn filtered<'v, D>(items: Vec<Item<D>>, counter: &Counter<'v>) -> Evaluated<'v, D> {
    Evaluated {
        value: Value::Filtered(items),
        raw: false,
        bytes: Some(counter.bytes),
    }
}

/// An index on a `*` result: the index is applied to each collection item.
fn filter<'v, 'd: 'v, D: Data<'d>>(
    items: &[Item<D>],
    key: &Key,
    counter: &mut Counter<'v>,
) -> Result<Evaluated<'v, D>, EvalError> {
    let mut result = Vec::new();
    for item in items {
        for value in pick_item(item, key)? {
            result.push(value);
            counter.add(POINTER_SIZE)?;
        }
    }
    Ok(filtered(result, counter))
}

fn pick_item<'d, D: Data<'d>>(item: &Item<D>, key: &Key) -> Result<Vec<Item<D>>, EvalError> {
    match item {
        Item::Borrowed(data) => pick_borrowed(*data, key),
        Item::Owned(owned) => Ok(pick_owned(owned, key)),
    }
}

fn pick_borrowed<'d, D: Data<'d>>(data: D, key: &Key) -> Result<Vec<Item<D>>, EvalError> {
    let picked = match data.kind() {
        DataKind::Object | DataKind::Array if key.wildcard => {
            data.values().into_iter().map(Item::Borrowed).collect()
        }
        DataKind::Object => member(data, key)?.into_iter().map(Item::Borrowed).collect(),
        DataKind::Array => key
            .number
            .and_then(|i| data.item(i))
            .into_iter()
            .map(Item::Borrowed)
            .collect(),
        _ => Vec::new(),
    };
    Ok(picked)
}

fn pick_owned<D>(owned: &Owned, key: &Key) -> Vec<Item<D>> {
    match owned {
        Owned::Object(pairs) if key.wildcard => {
            pairs.iter().map(|(_, v)| Item::Owned(v.clone())).collect()
        }
        Owned::Array(items) if key.wildcard => items.iter().cloned().map(Item::Owned).collect(),
        Owned::Object(pairs) => owned_member(pairs, key)
            .cloned()
            .map(Item::Owned)
            .into_iter()
            .collect(),
        Owned::Array(items) => key
            .number
            .and_then(|i| items.get(i))
            .cloned()
            .map(Item::Owned)
            .into_iter()
            .collect(),
        _ => Vec::new(),
    }
}

enum Segment<'f> {
    Text(&'f str),
    /// Argument index and format specifiers.
    Argument(usize, String),
}

/// Reads a `format` string; each literal part
/// is counted as it is read. Positions are byte offsets: every character
/// the reader looks for is ASCII.
struct FormatReader<'f, 'v> {
    format: &'f str,
    arguments: usize,
    counter: Counter<'v>,
    segments: Vec<Segment<'f>>,
}

impl FormatReader<'_, '_> {
    fn byte(&self, index: usize) -> Option<u8> {
        self.format.as_bytes().get(index).copied()
    }

    fn find(&self, wanted: u8, from: usize) -> Option<usize> {
        let bytes = self.format.as_bytes().get(from..)?;
        bytes.iter().position(|&b| b == wanted).map(|at| from + at)
    }

    fn invalid(&self) -> EvalError {
        EvalError::FormatString(self.format.to_owned())
    }

    fn text(&mut self, start: usize, end: usize) -> Result<(), EvalError> {
        let text = self.format.get(start..end).unwrap_or_default();
        if !text.is_empty() {
            self.counter.add(string_size(text))?;
            self.segments.push(Segment::Text(text));
        }
        Ok(())
    }

    /// Reads from `index` up to and including the next brace; returns where
    /// the next step starts.
    fn step(&mut self, index: usize) -> Result<usize, EvalError> {
        let right = self.find(b'}', index);
        let left = self
            .find(b'{', index)
            .filter(|&left| right.is_none_or(|right| right > left));
        if let Some(left) = left {
            return self.left_brace(index, left, right);
        }
        match right {
            Some(right) if self.byte(right + 1) == Some(b'}') => {
                self.text(index, right + 1)?;
                Ok(right + 2)
            }
            Some(_) => Err(self.invalid()),
            None => {
                self.text(index, self.format.len())?;
                Ok(self.format.len())
            }
        }
    }

    /// `{{`, or `{N}` and `{N:specifiers}` when a `}` follows the digits.
    fn left_brace(
        &mut self,
        index: usize,
        left: usize,
        right: Option<usize>,
    ) -> Result<usize, EvalError> {
        if self.byte(left + 1) == Some(b'{') {
            self.text(index, left + 1)?;
            return Ok(left + 2);
        }
        let argument = right
            .filter(|&right| right > left + 1)
            .and_then(|_| read_argument(self.format, left + 1));
        let Some((argument, specifiers, end)) = argument else {
            return Err(self.invalid());
        };
        if usize::from(argument) >= self.arguments {
            return Err(EvalError::FormatArgIndex(self.format.to_owned()));
        }
        self.text(index, left)?;
        self.segments
            .push(Segment::Argument(usize::from(argument), specifiers));
        Ok(end + 1)
    }
}

/// The argument index (a byte, 0 to 255), the specifiers and the position of
/// the closing `}`. Only ASCII digits parse as the index, so a run of other
/// digits fails either way.
fn read_argument(format: &str, start: usize) -> Option<(u8, String, usize)> {
    let digits = format
        .as_bytes()
        .get(start..)?
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if digits == 0 {
        return None;
    }
    let argument = format.get(start..start + digits)?.parse().ok()?;
    let (specifiers, end) = read_specifiers(format, start + digits)?;
    Some((argument, specifiers, end))
}

fn read_specifiers(format: &str, start: usize) -> Option<(String, usize)> {
    match format.as_bytes().get(start) {
        Some(b'}') => return Some((String::new(), start)),
        Some(b':') => {}
        _ => return None,
    }
    let mut specifiers = String::new();
    let mut index = start + 1;
    loop {
        let rest = format.get(index..)?;
        let c = rest.chars().next()?;
        if c != '}' {
            specifiers.push(c);
            index += c.len_utf8();
        } else if rest[1..].starts_with('}') {
            specifiers.push('}');
            index += 2;
        } else {
            return Some((specifiers, index));
        }
    }
}
