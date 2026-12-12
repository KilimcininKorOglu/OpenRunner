//! Expression values, their conversions and their comparisons.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::fmt::{self, Debug, Formatter};
use std::mem::discriminant;
use std::num::FpCategory;
use std::rc::Rc;

use crate::casing::{compare_ignore_case, eq_ignore_case};
use crate::error::EvalError;
use crate::number::{format_number, parse_number};

/// What a context value is, as the evaluator sees it.
#[derive(Clone, Copy)]
pub enum DataKind<'v> {
    Null,
    Boolean(bool),
    Number(f64),
    String(&'v str),
    Array,
    Object,
}

/// Context data the evaluator reads.
pub trait Data<'v>: Copy {
    fn kind(self) -> DataKind<'v>;

    /// The array item at `index`; `None` past the end or on a non-array.
    fn item(self, index: usize) -> Option<Self>;

    /// The member named `key`: `Ok(None)` when the key is absent; a member
    /// whose value is null is `Some` of a null node. A dictionary that holds
    /// a key twice fails on its first lookup.
    ///
    /// # Errors
    ///
    /// `EvalError::DuplicateKey` from such a dictionary.
    fn member(self, key: &str) -> Result<Option<Self>, EvalError>;

    /// The items of an array or the values of an object, in their order.
    fn values(self) -> Vec<Self>;

    /// The stored pairs of an object in their order, a key held twice
    /// included; empty for anything else. No lookup index is built.
    fn pairs(self) -> Vec<(&'v str, Self)>;

    /// Whether both are the same node, not equal copies.
    fn same(self, other: Self) -> bool;
}

/// An owned value produced by parsing JSON during evaluation.
#[derive(Clone, Debug)]
pub enum Owned {
    Null,
    Boolean(bool),
    Number(f64),
    String(String),
    Array(Rc<Vec<Owned>>),
    Object(Rc<Vec<(String, Owned)>>),
}

/// An element of a filtered array, either borrowed from context data or owned.
#[derive(Clone)]
pub enum Item<D> {
    Borrowed(D),
    Owned(Owned),
}

/// The result of an expression or of one of its nodes.
pub enum Value<'v, D> {
    Null,
    Boolean(bool),
    Number(f64),
    String(Cow<'v, str>),
    Array(D),
    Object(D),
    OwnedArray(Rc<Vec<Owned>>),
    OwnedObject(Rc<Vec<(String, Owned)>>),
    /// The array a `*` builds; it equals nothing.
    Filtered(Vec<Item<D>>),
}

impl<D> Debug for Value<'_, D> {
    /// Names only the kind: a value can hold a secret.
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "Value::{}", self.kind_name())
    }
}

#[derive(Clone, Copy)]
enum CollectionRef<'s, D> {
    Borrowed(D),
    OwnedArray(&'s Rc<Vec<Owned>>),
    OwnedObject(&'s Rc<Vec<(String, Owned)>>),
    Filtered,
}

impl<D: Copy> CollectionRef<'_, D> {
    fn same<'d>(self, other: Self) -> bool
    where
        D: Data<'d>,
    {
        match (self, other) {
            (CollectionRef::Borrowed(a), CollectionRef::Borrowed(b)) => a.same(b),
            (CollectionRef::OwnedArray(a), CollectionRef::OwnedArray(b)) => Rc::ptr_eq(a, b),
            (CollectionRef::OwnedObject(a), CollectionRef::OwnedObject(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }
}

/// A value reduced for the comparison rules.
#[derive(Clone, Copy)]
enum Operand<'s, D> {
    Null,
    Boolean(bool),
    Number(f64),
    String(&'s str),
    Object(CollectionRef<'s, D>),
    Array(CollectionRef<'s, D>),
}

/// The canonical value of context data and whether it is raw, that is a
/// primitive read from the context. The value may
/// live shorter than the data, for an expression that does.
pub(crate) fn from_data<'a, 'd: 'a, D: Data<'d>>(data: D) -> (Value<'a, D>, bool) {
    match data.kind() {
        DataKind::Null => (Value::Null, false),
        DataKind::Boolean(value) => (Value::Boolean(value), true),
        DataKind::Number(value) => (Value::Number(value), true),
        DataKind::String(text) => (Value::String(Cow::Borrowed(text)), true),
        DataKind::Array => (Value::Array(data), false),
        DataKind::Object => (Value::Object(data), false),
    }
}

/// The canonical value of an owned JSON node and whether it wraps a primitive.
pub(crate) fn from_owned<'a, D>(owned: &Owned) -> (Value<'a, D>, bool) {
    match owned {
        Owned::Null => (Value::Null, false),
        Owned::Boolean(value) => (Value::Boolean(*value), true),
        Owned::Number(value) => (Value::Number(*value), true),
        Owned::String(text) => (Value::String(Cow::Owned(text.clone())), true),
        Owned::Array(items) => (Value::OwnedArray(Rc::clone(items)), false),
        Owned::Object(pairs) => (Value::OwnedObject(Rc::clone(pairs)), false),
    }
}

/// The canonical value of a filtered array item and whether it wraps a
/// primitive.
pub(crate) fn from_item<'a, 'd: 'a, D: Data<'d>>(item: &Item<D>) -> (Value<'a, D>, bool) {
    match item {
        Item::Borrowed(data) => from_data(*data),
        Item::Owned(owned) => from_owned(owned),
    }
}

impl<D: Copy> Value<'_, D> {
    fn operand(&self) -> Operand<'_, D> {
        match self {
            Value::Null => Operand::Null,
            Value::Boolean(value) => Operand::Boolean(*value),
            Value::Number(value) => Operand::Number(*value),
            Value::String(text) => Operand::String(text),
            Value::Object(data) => Operand::Object(CollectionRef::Borrowed(*data)),
            Value::OwnedObject(pairs) => Operand::Object(CollectionRef::OwnedObject(pairs)),
            Value::Array(data) => Operand::Array(CollectionRef::Borrowed(*data)),
            Value::OwnedArray(items) => Operand::Array(CollectionRef::OwnedArray(items)),
            Value::Filtered(_) => Operand::Array(CollectionRef::Filtered),
        }
    }

    /// Null, a boolean, a number or a string.
    pub(crate) fn is_primitive(&self) -> bool {
        matches!(
            self,
            Value::Null | Value::Boolean(_) | Value::Number(_) | Value::String(_)
        )
    }

    /// Truthiness: everything but null, false, 0, `NaN` and
    /// the empty string.
    #[must_use]
    pub fn is_truthy(&self) -> bool {
        match self {
            Value::Null => false,
            Value::Boolean(value) => *value,
            Value::Number(value) => !matches!(value.classify(), FpCategory::Zero | FpCategory::Nan),
            Value::String(text) => !text.is_empty(),
            Value::Array(_)
            | Value::Object(_)
            | Value::OwnedArray(_)
            | Value::OwnedObject(_)
            | Value::Filtered(_) => true,
        }
    }

    /// The value as text; an object or array gives its kind name.
    #[must_use]
    pub fn to_text(&self) -> Cow<'_, str> {
        match self {
            Value::Null => Cow::Borrowed(""),
            Value::Boolean(true) => Cow::Borrowed("true"),
            Value::Boolean(false) => Cow::Borrowed("false"),
            Value::Number(value) => Cow::Owned(format_number(*value)),
            Value::String(text) => Cow::Borrowed(text),
            Value::Array(_)
            | Value::Object(_)
            | Value::OwnedArray(_)
            | Value::OwnedObject(_)
            | Value::Filtered(_) => Cow::Borrowed(self.kind_name()),
        }
    }

    /// The value as a number.
    pub(crate) fn to_number(&self) -> f64 {
        number_of(self.operand())
    }

    /// Loose equality after the type coercion.
    pub(crate) fn equals<'d>(&self, other: &Self) -> bool
    where
        D: Data<'d>,
    {
        match coerce(self.operand(), other.operand()) {
            (Operand::Null, Operand::Null) => true,
            (Operand::Number(a), Operand::Number(b)) => a.partial_cmp(&b) == Some(Ordering::Equal),
            (Operand::String(a), Operand::String(b)) => eq_ignore_case(a, b),
            (Operand::Boolean(a), Operand::Boolean(b)) => a == b,
            (Operand::Object(a), Operand::Object(b)) | (Operand::Array(a), Operand::Array(b)) => {
                a.same(b)
            }
            _ => false,
        }
    }

    /// The order the `<` and `>` operators test; `None`
    /// when neither holds.
    pub(crate) fn order(&self, other: &Self) -> Option<Ordering> {
        // Objects and arrays have no order, so `Data` is not needed here.
        match coerce(self.operand(), other.operand()) {
            (Operand::Number(a), Operand::Number(b)) => a.partial_cmp(&b),
            (Operand::String(a), Operand::String(b)) => Some(compare_ignore_case(a, b)),
            (Operand::Boolean(a), Operand::Boolean(b)) => Some(a.cmp(&b)),
            _ => None,
        }
    }
}

impl<D> Value<'_, D> {
    /// The kind name printed for the value.
    #[must_use]
    pub fn kind_name(&self) -> &'static str {
        match self {
            Value::Null => "Null",
            Value::Boolean(_) => "Boolean",
            Value::Number(_) => "Number",
            Value::String(_) => "String",
            Value::Array(_) | Value::OwnedArray(_) | Value::Filtered(_) => "Array",
            Value::Object(_) | Value::OwnedObject(_) => "Object",
        }
    }
}

/// A canonical value as a number: the ECMA-262 `ToNumber` rules for
/// primitives, `NaN` otherwise.
fn number_of<D: Copy>(operand: Operand<'_, D>) -> f64 {
    match operand {
        Operand::Null | Operand::Boolean(false) => 0.0,
        Operand::Boolean(true) => 1.0,
        Operand::Number(value) => value,
        Operand::String(text) => parse_number(text),
        Operand::Object(_) | Operand::Array(_) => f64::NAN,
    }
}

/// Type coercion: a string meets a number as a number; a boolean or null
/// becomes a number and the rule runs again; objects are not converted.
fn coerce<'s, D: Copy>(
    mut left: Operand<'s, D>,
    mut right: Operand<'s, D>,
) -> (Operand<'s, D>, Operand<'s, D>) {
    loop {
        if discriminant(&left) == discriminant(&right) {
            return (left, right);
        }
        match (left, right) {
            (Operand::Number(_), Operand::String(text)) => {
                return (left, Operand::Number(parse_number(text)));
            }
            (Operand::String(text), Operand::Number(_)) => {
                return (Operand::Number(parse_number(text)), right);
            }
            (Operand::Boolean(_) | Operand::Null, _) => left = Operand::Number(number_of(left)),
            (_, Operand::Boolean(_) | Operand::Null) => right = Operand::Number(number_of(right)),
            _ => return (left, right),
        }
    }
}
