//! The definitions a step or job token is read against.

use openrunner_protocol::job_message::TokenValue;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Def {
    Any,
    Null,
    Boolean,
    Number,
    String,
    NonEmptyString,
    Sequence,
    Mapping,
    /// Non-empty string keys and string values: step env and step inputs.
    StringMapping,
    /// Any value: the result of a step condition.
    StepIfResult,
    /// The `shell` and `working-directory` of job defaults.
    JobDefaultsRun,
    /// Sequence of strings for Docker container action `args`.
    ContainerArgs,
    /// One composite output entry (`description` and `value`).
    CompositeOutput,
    /// Mapping of composite output names to output entries.
    CompositeOutputs,
}

/// A definition that is not a choice between others.
#[derive(Clone, Copy)]
pub(crate) enum Body {
    Null,
    Boolean,
    Number,
    String { non_empty: bool },
    Sequence { item: Def },
    Mapping(MappingBody),
}

#[derive(Clone, Copy)]
pub(crate) struct MappingBody {
    /// Known keys, compared exactly, with the definitions of their values.
    pub properties: &'static [(&'static str, Def)],
    /// The definitions of any other key and its value.
    pub loose: Option<(Def, Def)>,
}

const ANY_OF: &[Def] = &[
    Def::Null,
    Def::Boolean,
    Def::Number,
    Def::String,
    Def::Sequence,
    Def::Mapping,
];

enum Shape {
    One(Body),
    OneOf(&'static [Def]),
}

fn shape(def: Def) -> Shape {
    match def {
        Def::Any | Def::StepIfResult => Shape::OneOf(ANY_OF),
        Def::Null => Shape::One(Body::Null),
        Def::Boolean => Shape::One(Body::Boolean),
        Def::Number => Shape::One(Body::Number),
        Def::String => Shape::One(Body::String { non_empty: false }),
        Def::NonEmptyString => Shape::One(Body::String { non_empty: true }),
        Def::Sequence => Shape::One(Body::Sequence { item: Def::Any }),
        Def::Mapping => Shape::One(Body::Mapping(MappingBody {
            properties: &[],
            loose: Some((Def::String, Def::Any)),
        })),
        Def::StringMapping => Shape::One(Body::Mapping(MappingBody {
            properties: &[],
            loose: Some((Def::NonEmptyString, Def::String)),
        })),
        Def::JobDefaultsRun => Shape::One(Body::Mapping(MappingBody {
            properties: &[
                ("shell", Def::NonEmptyString),
                ("working-directory", Def::NonEmptyString),
            ],
            loose: None,
        })),
        Def::ContainerArgs => Shape::One(Body::Sequence { item: Def::String }),
        Def::CompositeOutput => Shape::One(Body::Mapping(MappingBody {
            properties: &[("description", Def::String), ("value", Def::String)],
            loose: None,
        })),
        Def::CompositeOutputs => Shape::One(Body::Mapping(MappingBody {
            properties: &[],
            loose: Some((Def::NonEmptyString, Def::CompositeOutput)),
        })),
    }
}

/// The bodies `def` allows: its own, or those of the definitions it
/// chooses between.
pub(crate) fn bodies(def: Def) -> Vec<Body> {
    match shape(def) {
        Shape::One(body) => vec![body],
        Shape::OneOf(defs) => defs
            .iter()
            .filter_map(|&def| match shape(def) {
                Shape::One(body) => Some(body),
                Shape::OneOf(_) => None,
            })
            .collect(),
    }
}

/// Whether a scalar body accepts the literal `value`.
pub(crate) fn scalar_matches(body: Body, value: &TokenValue) -> bool {
    match (body, value) {
        (Body::Null, TokenValue::Null)
        | (Body::Boolean, TokenValue::Boolean(_))
        | (Body::Number, TokenValue::Number(_)) => true,
        (Body::String { non_empty }, TokenValue::String(text)) => !non_empty || !text.is_empty(),
        _ => false,
    }
}

impl MappingBody {
    /// The definition of the value of known key `key`.
    pub(crate) fn property(&self, key: &str) -> Option<Def> {
        self.properties
            .iter()
            .find(|(name, _)| *name == key)
            .map(|&(_, def)| def)
    }
}
