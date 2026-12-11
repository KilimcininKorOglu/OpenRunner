//! Context values as expressions read them.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ptr;

use openrunner_expr::{Data, DataKind, EvalError, eq_ignore_case};
use openrunner_protocol::job_message::ContextData;

use crate::context::fold;

/// For each dictionary looked up so far, by address: how many of its pairs
/// its key index holds.
type Indexed = RefCell<HashMap<usize, usize>>;

/// The named contexts expressions read. A dictionary builds its key index
/// on its first lookup and keeps it for every later evaluation; a key held
/// twice fails that first lookup and ends the index before it.
pub struct Contexts<'d> {
    values: Vec<(&'d str, Option<&'d ContextData>)>,
    indexed: Indexed,
}

impl<'d> Contexts<'d> {
    /// Contexts by name, compared without case: a later value of a name
    /// replaces the earlier one and keeps its first spelling.
    pub fn new<I>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (&'d str, Option<&'d ContextData>)>,
    {
        let mut values: Vec<(&'d str, Option<&'d ContextData>)> = Vec::new();
        for (name, value) in pairs {
            match values
                .iter_mut()
                .find(|(seen, _)| eq_ignore_case(seen, name))
            {
                Some(entry) => entry.1 = value,
                None => values.push((name, value)),
            }
        }
        Self {
            values,
            indexed: RefCell::new(HashMap::new()),
        }
    }

    /// The contexts as expression data.
    pub(crate) fn data(&self) -> Vec<(&'d str, ContextValue<'_>)> {
        self.values
            .iter()
            .map(|&(name, value)| {
                let data = ContextValue {
                    data: value,
                    indexed: &self.indexed,
                };
                (name, data)
            })
            .collect()
    }

    /// Whether `name` is present among these contexts, compared without case.
    pub(crate) fn has_name(&self, name: &str) -> bool {
        self.values
            .iter()
            .any(|(seen, _)| eq_ignore_case(seen, name))
    }
}

/// One context value, or null.
#[derive(Clone, Copy)]
pub(crate) struct ContextValue<'c> {
    data: Option<&'c ContextData>,
    indexed: &'c Indexed,
}

impl<'c> ContextValue<'c> {
    fn with(self, data: Option<&'c ContextData>) -> Self {
        Self {
            data,
            indexed: self.indexed,
        }
    }

    /// How many leading pairs the key index of `dictionary` holds, built on
    /// the first call.
    fn index_count(
        self,
        dictionary: &'c ContextData,
        pairs: &'c [(String, Option<ContextData>)],
        case_sensitive: bool,
    ) -> Result<usize, EvalError> {
        let address = ptr::from_ref(dictionary).addr();
        if let Some(&count) = self.indexed.borrow().get(&address) {
            return Ok(count);
        }
        let (count, repeated) = build_index(pairs, case_sensitive);
        self.indexed.borrow_mut().insert(address, count);
        match repeated {
            Some(key) => Err(EvalError::DuplicateKey(key.to_owned())),
            None => Ok(count),
        }
    }
}

fn same_key(case_sensitive: bool, a: &str, b: &str) -> bool {
    if case_sensitive {
        a == b
    } else {
        eq_ignore_case(a, b)
    }
}

/// The pairs before the first key that repeats an earlier one, and that key.
fn build_index(
    pairs: &[(String, Option<ContextData>)],
    case_sensitive: bool,
) -> (usize, Option<&str>) {
    let mut seen = HashSet::new();
    for (at, (key, _)) in pairs.iter().enumerate() {
        let entry = if case_sensitive {
            key.clone()
        } else {
            fold(key)
        };
        if !seen.insert(entry) {
            return (at, Some(key));
        }
    }
    (pairs.len(), None)
}

impl<'c> Data<'c> for ContextValue<'c> {
    fn kind(self) -> DataKind<'c> {
        match self.data {
            None => DataKind::Null,
            Some(ContextData::String(text)) => DataKind::String(text),
            Some(ContextData::Boolean(value)) => DataKind::Boolean(*value),
            Some(ContextData::Number(value)) => DataKind::Number(*value),
            Some(ContextData::Array(_)) => DataKind::Array,
            Some(ContextData::Dictionary(_) | ContextData::CaseSensitiveDictionary(_)) => {
                DataKind::Object
            }
        }
    }

    fn item(self, index: usize) -> Option<Self> {
        match self.data {
            Some(ContextData::Array(items)) => {
                items.get(index).map(|item| self.with(item.as_ref()))
            }
            _ => None,
        }
    }

    fn member(self, key: &str) -> Result<Option<Self>, EvalError> {
        let (dictionary, pairs, case_sensitive) = match self.data {
            Some(data @ ContextData::Dictionary(pairs)) => (data, pairs, false),
            Some(data @ ContextData::CaseSensitiveDictionary(pairs)) => (data, pairs, true),
            _ => return Ok(None),
        };
        if pairs.is_empty() {
            return Ok(None);
        }
        let count = self.index_count(dictionary, pairs, case_sensitive)?;
        Ok(pairs[..count]
            .iter()
            .find(|(name, _)| same_key(case_sensitive, name, key))
            .map(|(_, value)| self.with(value.as_ref())))
    }

    fn values(self) -> Vec<Self> {
        match self.data {
            Some(ContextData::Array(items)) => {
                items.iter().map(|item| self.with(item.as_ref())).collect()
            }
            Some(ContextData::Dictionary(pairs) | ContextData::CaseSensitiveDictionary(pairs)) => {
                pairs
                    .iter()
                    .map(|(_, value)| self.with(value.as_ref()))
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    fn pairs(self) -> Vec<(&'c str, Self)> {
        match self.data {
            Some(ContextData::Dictionary(pairs) | ContextData::CaseSensitiveDictionary(pairs)) => {
                pairs
                    .iter()
                    .map(|(key, value)| (key.as_str(), self.with(value.as_ref())))
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    fn same(self, other: Self) -> bool {
        match (self.data, other.data) {
            (Some(a), Some(b)) => ptr::eq(a, b),
            _ => false,
        }
    }
}
