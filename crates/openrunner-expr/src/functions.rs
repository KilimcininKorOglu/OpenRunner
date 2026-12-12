//! Built-in string, collection and branching expression functions.

use std::borrow::Cow;

use crate::casing::{contains_ignore_case, ends_with_ignore_case, starts_with_ignore_case};
use crate::error::EvalError;
use crate::eval::{Evaluator, string_size};
use crate::node::Node;
use crate::value::{self, Data, Value};

#[derive(Clone, Copy)]
pub(crate) enum TextMatch {
    StartsWith,
    EndsWith,
}

impl<'v, 'd: 'v, D: Data<'d>> Evaluator<'v, '_, D> {
    /// Evaluates `contains(search, item)` for primitive strings and array items.
    pub(crate) fn contains(
        &mut self,
        arguments: &'v [Node],
        level: usize,
    ) -> Result<Value<'v, D>, EvalError> {
        let left = self.evaluate(&arguments[0], level)?.value;
        if left.is_primitive() {
            let right = self.evaluate(&arguments[1], level)?.value;
            let matched =
                right.is_primitive() && contains_ignore_case(&left.to_text(), &right.to_text());
            return Ok(Value::Boolean(matched));
        }
        let Some(items) = array_items(&left) else {
            return Ok(Value::Boolean(false));
        };
        if items.is_empty() {
            return Ok(Value::Boolean(false));
        }
        let right = self.evaluate(&arguments[1], level)?.value;
        let matched = items.iter().any(|item| right.equals(item));
        Ok(Value::Boolean(matched))
    }

    /// Evaluates `startsWith(searchString, value)` or `endsWith(searchString, value)`.
    pub(crate) fn text_match(
        &mut self,
        kind: TextMatch,
        arguments: &'v [Node],
        level: usize,
    ) -> Result<Value<'v, D>, EvalError> {
        let left = self.evaluate(&arguments[0], level)?.value;
        if !left.is_primitive() {
            return Ok(Value::Boolean(false));
        }
        let right = self.evaluate(&arguments[1], level)?.value;
        if !right.is_primitive() {
            return Ok(Value::Boolean(false));
        }
        let left = left.to_text();
        let right = right.to_text();
        let matched = match kind {
            TextMatch::StartsWith => starts_with_ignore_case(&left, &right),
            TextMatch::EndsWith => ends_with_ignore_case(&left, &right),
        };
        Ok(Value::Boolean(matched))
    }

    /// Evaluates `join(array, [optionalSeparator])`.
    pub(crate) fn join(
        &mut self,
        node: &'v Node,
        arguments: &'v [Node],
        level: usize,
    ) -> Result<Value<'v, D>, EvalError> {
        let first = self.evaluate(&arguments[0], level)?.value;
        if let Some(items) = array_items(&first) {
            return self.join_array(node, &items, arguments.get(1), level);
        }
        if first.is_primitive() {
            return Ok(Value::String(Cow::Owned(first.to_text().into_owned())));
        }
        Ok(Value::String(Cow::Borrowed("")))
    }

    fn join_array(
        &mut self,
        node: &'v Node,
        items: &[Value<'v, D>],
        separator_arg: Option<&'v Node>,
        level: usize,
    ) -> Result<Value<'v, D>, EvalError> {
        let Some((head, tail)) = items.split_first() else {
            return Ok(Value::String(Cow::Borrowed("")));
        };
        let mut counter = self.counter(node);
        let head_text = head.to_text();
        counter.add(string_size(&head_text))?;
        let mut out = head_text.into_owned();
        if tail.is_empty() {
            return Ok(Value::String(Cow::Owned(out)));
        }
        let sep = self.join_separator(separator_arg, level)?;
        for item in tail {
            let item_text = item.to_text();
            counter.add(string_size(&sep))?;
            counter.add(string_size(&item_text))?;
            out.push_str(&sep);
            out.push_str(&item_text);
        }
        Ok(Value::String(Cow::Owned(out)))
    }

    fn join_separator(
        &mut self,
        argument: Option<&'v Node>,
        level: usize,
    ) -> Result<String, EvalError> {
        let Some(arg) = argument else {
            return Ok(",".to_owned());
        };
        let value = self.evaluate(arg, level)?.value;
        Ok(if value.is_primitive() {
            value.to_text().into_owned()
        } else {
            ",".to_owned()
        })
    }

    /// Evaluates `case(predicate1, result1, ..., defaultResult)`.
    pub(crate) fn case(
        &mut self,
        arguments: &'v [Node],
        level: usize,
    ) -> Result<Value<'v, D>, EvalError> {
        if arguments.len().is_multiple_of(2) {
            return Err(EvalError::CaseEvenParameters);
        }
        for pair in arguments[..arguments.len() - 1].as_chunks::<2>().0 {
            let Value::Boolean(matched) = self.evaluate(&pair[0], level)?.value else {
                return Err(EvalError::CasePredicateNotBoolean);
            };
            if matched {
                return Ok(self.evaluate(&pair[1], level)?.value);
            }
        }
        Ok(self.evaluate(&arguments[arguments.len() - 1], level)?.value)
    }
}

fn array_items<'v, 'd: 'v, D: Data<'d>>(value: &Value<'v, D>) -> Option<Vec<Value<'v, D>>> {
    match value {
        Value::Array(data) => Some(
            data.values()
                .into_iter()
                .map(|item| value::from_data(item).0)
                .collect(),
        ),
        Value::OwnedArray(items) => {
            Some(items.iter().map(|item| value::from_owned(item).0).collect())
        }
        Value::Filtered(items) => Some(items.iter().map(|item| value::from_item(item).0).collect()),
        _ => None,
    }
}
