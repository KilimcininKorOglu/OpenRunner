//! The body of an acquired job message: steps, variables, context data, mask
//! hints, endpoints, job env, defaults and containers. Section 5 of
//! `docs/protocol.md`.
//!
//! Member names match without case, and a token or context value written as
//! a bare JSON value is a literal. A broken part (a `null` step, a token of
//! an unknown type, a dictionary whose lookup fails on a repeated key) makes
//! this reader refuse the message, so a job never runs from a part it could
//! not read. Errors name the member path
//! and never quote a value: the message carries secrets.

use serde_json::Number;

use crate::github::Secret;
use crate::guid::Guid;
use crate::json_tree::{self, Fields, Node};

/// A part of the job message that cannot be read.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("the job message member {path} is refused: {reason}")]
pub struct JobMessageError {
    pub path: String,
    pub reason: String,
}

/// A template token: its value and the position it was written at.
#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub value: TokenValue,
    pub position: Position,
}

impl Token {
    /// A token without a position, as a bare JSON value is read.
    #[must_use]
    pub fn new(value: TokenValue) -> Self {
        Self {
            value,
            position: Position::default(),
        }
    }
}

/// The value of a template token. Its `type` is string 0, sequence 1,
/// mapping 2, basic expression 3, insert expression 4, boolean 5, number 6
/// or null 7.
#[derive(Clone, Debug, PartialEq)]
pub enum TokenValue {
    Null,
    Boolean(bool),
    Number(f64),
    String(String),
    /// The text of a `${{ }}` expression, without the braces.
    Expression(String),
    /// `${{ insert }}`; it carries no member.
    Insert,
    Sequence(Vec<Token>),
    Mapping(Vec<(Token, Token)>),
}

/// The `file`, `line` and `col` members of a token, each a 32-bit integer.
/// Each one is `None` when it is left out, `null` or an empty string. The
/// file id is not checked against a file table here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Position {
    pub file: Option<i32>,
    pub line: Option<i32>,
    pub col: Option<i32>,
}

/// A context value. Its `t` is string 0, array 1, dictionary 2, boolean 3,
/// number 4 or case-sensitive dictionary 5.
/// A JSON `null` member or item is `None`.
#[derive(Clone, Debug, PartialEq)]
pub enum ContextData {
    String(String),
    Boolean(bool),
    Number(f64),
    Array(Vec<Option<ContextData>>),
    /// Keys compare without case. The
    /// pairs are kept as sent, a repeated key included.
    Dictionary(Vec<(String, Option<ContextData>)>),
    /// Keys compare exactly. The pairs are kept as sent.
    CaseSensitiveDictionary(Vec<(String, Option<ContextData>)>),
}

/// What a step runs: repository 1, container registry 2 or script 3.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepReference {
    Repository {
        name: Option<String>,
        git_ref: Option<String>,
        repository_type: Option<String>,
        path: Option<String>,
    },
    ContainerRegistry {
        image: Option<String>,
    },
    /// A `run:` step; its script is the `script` input.
    Script,
}

/// A step of the job.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    /// `Id`, in the lower-case `D` form.
    pub id: String,
    pub name: Option<String>,
    pub display_name: Option<String>,
    pub display_name_token: Option<Token>,
    /// The `if` as the server writes it, for example `success()`.
    pub condition: String,
    pub continue_on_error: Option<Token>,
    pub timeout_in_minutes: Option<Token>,
    pub reference: StepReference,
    pub context_name: Option<String>,
    pub environment: Option<Token>,
    pub inputs: Option<Token>,
    pub background: bool,
}

/// The value of a job variable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VariableValue {
    Plain(String),
    Secret(Secret),
}

/// A mask hint. Its type is variable 1 or regex 2.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MaskHint {
    /// The name of a variable whose value is masked.
    Variable(String),
    /// A pattern whose matches are masked.
    Regex(Secret),
}

/// A service endpoint of the job resources. Every authorization parameter is
/// a secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub name: Option<String>,
    pub url: Option<String>,
    pub scheme: Option<String>,
    pub parameters: Vec<(String, Secret)>,
    pub data: Vec<(String, String)>,
}

/// The parts of the job message a job run reads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct JobBody {
    pub steps: Vec<Step>,
    pub variables: Vec<(String, VariableValue)>,
    pub mask: Vec<MaskHint>,
    pub endpoints: Vec<Endpoint>,
    pub context_data: Vec<(String, Option<ContextData>)>,
    /// The job env mappings, applied in order; the last one wins.
    pub environment_variables: Vec<Token>,
    pub defaults: Vec<Token>,
    pub job_container: Option<Token>,
    pub service_containers: Option<Token>,
    pub job_outputs: Option<Token>,
    pub file_table: Vec<String>,
    pub actions_dependencies: Vec<String>,
}

impl JobBody {
    /// The variable called `name`, compared without case.
    #[must_use]
    pub fn variable(&self, name: &str) -> Option<&VariableValue> {
        self.variables
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    }
}

/// Reads the body of a job message.
///
/// # Errors
///
/// Refuses text that is not JSON, a member of the wrong kind, a name that
/// appears twice, a token or context value of an unknown type, a step that
/// is not an action step, and a message without steps.
pub fn parse(text: &str) -> Result<JobBody, JobMessageError> {
    let root: Node = serde_json::from_str(text).map_err(|error| JobMessageError {
        path: "$".to_owned(),
        reason: format!(
            "not JSON (line {}, column {})",
            error.line(),
            error.column()
        ),
    })?;
    let mut fields = object(root, "$")?;
    let mut body = JobBody::default();
    read_run_parts(&mut fields, &mut body)?;
    read_data_parts(&mut fields, &mut body)?;
    Ok(body)
}

fn read_run_parts(fields: &mut Fields, body: &mut JobBody) -> Result<(), JobMessageError> {
    let steps = fields
        .take("steps")
        .filter(|node| *node != Node::Null)
        .ok_or_else(|| refused("steps", "the job has no steps"))?;
    body.steps = steps_from(steps)?;
    body.environment_variables = list(fields, "environmentVariables", token)?;
    body.defaults = list(fields, "defaults", token)?;
    body.job_container = optional(fields, "jobContainer", token)?;
    body.service_containers = optional(fields, "jobServiceContainers", token)?;
    body.job_outputs = optional(fields, "jobOutputs", token)?;
    body.actions_dependencies = list(fields, "actionsDependencies", string)?;
    Ok(())
}

fn read_data_parts(fields: &mut Fields, body: &mut JobBody) -> Result<(), JobMessageError> {
    body.variables = optional(fields, "variables", variables)?.unwrap_or_default();
    body.mask = list(fields, "mask", mask_hint)?;
    body.endpoints = optional(fields, "resources", endpoints)?.unwrap_or_default();
    body.context_data = optional(fields, "contextData", context_members)?.unwrap_or_default();
    body.file_table = list(fields, "fileTable", string)?;
    Ok(())
}

fn refused(path: &str, reason: impl Into<String>) -> JobMessageError {
    JobMessageError {
        path: path.to_owned(),
        reason: reason.into(),
    }
}

fn child(path: &str, name: &str) -> String {
    if path == "$" {
        name.to_owned()
    } else {
        format!("{path}.{name}")
    }
}

fn item(path: &str, index: usize) -> String {
    format!("{path}[{index}]")
}

fn expected(path: &str, what: &str, node: &Node) -> JobMessageError {
    refused(path, format!("expected {what}, found {}", node.kind()))
}

/// An object whose member names are unique without regard to case. A name
/// written twice, in any case, is refused.
fn object(node: Node, path: &str) -> Result<Fields, JobMessageError> {
    match node {
        Node::Object(members) => Fields::new(members)
            .map_err(|name| refused(path, format!("the member {name} appears twice"))),
        other => Err(expected(path, "an object", &other)),
    }
}

fn members(node: Node, path: &str) -> Result<Vec<(String, Node)>, JobMessageError> {
    match node {
        Node::Object(members) => json_tree::unique(members, str::to_ascii_lowercase)
            .map_err(|name| refused(path, format!("the name {name} appears twice"))),
        other => Err(expected(path, "an object", &other)),
    }
}

fn array(node: Node, path: &str) -> Result<Vec<Node>, JobMessageError> {
    match node {
        Node::Array(items) => Ok(items),
        other => Err(expected(path, "an array", &other)),
    }
}

fn string(node: Node, path: &str) -> Result<String, JobMessageError> {
    match node {
        Node::String(text) => Ok(text),
        other => Err(expected(path, "a string", &other)),
    }
}

fn boolean(node: Node, path: &str) -> Result<bool, JobMessageError> {
    match node {
        Node::Bool(value) => Ok(value),
        other => Err(expected(path, "a boolean", &other)),
    }
}

fn number(node: Node, path: &str) -> Result<f64, JobMessageError> {
    match node {
        Node::Number(value) => finite(&value, path),
        other => Err(expected(path, "a number", &other)),
    }
}

fn finite(value: &Number, path: &str) -> Result<f64, JobMessageError> {
    value
        .as_f64()
        .ok_or_else(|| refused(path, "the number is out of range"))
}

/// The member `name` of the message root; missing or `null` is `None`.
fn optional<T>(
    fields: &mut Fields,
    name: &str,
    read: fn(Node, &str) -> Result<T, JobMessageError>,
) -> Result<Option<T>, JobMessageError> {
    optional_at(fields, "$", name, read)
}

/// The member `name` of an object at `path`; missing or `null` is `None`.
fn optional_at<T>(
    fields: &mut Fields,
    path: &str,
    name: &str,
    read: fn(Node, &str) -> Result<T, JobMessageError>,
) -> Result<Option<T>, JobMessageError> {
    match fields.take(name) {
        None | Some(Node::Null) => Ok(None),
        Some(node) => read(node, &child(path, name)).map(Some),
    }
}

/// The value member `name` of a token or context value at `path`. These
/// members are left out when they hold their default, so a missing member is
/// the default value. `null` goes to `read`, which refuses it for a boolean
/// or a number. A member of the wrong kind is refused.
fn defaulted<T: Default>(
    fields: &mut Fields,
    path: &str,
    name: &str,
    read: fn(Node, &str) -> Result<T, JobMessageError>,
) -> Result<T, JobMessageError> {
    match fields.take(name) {
        None => Ok(T::default()),
        Some(node) => read(node, &child(path, name)),
    }
}

/// A string value member that may be `null`: a string or basic expression
/// token keeps a null string, whose text is empty.
fn nullable_string(node: Node, path: &str) -> Result<String, JobMessageError> {
    match node {
        Node::Null => Ok(String::new()),
        other => string(other, path),
    }
}

/// The member `name` of an object at `path`; missing or `null` is refused.
fn required<T>(
    fields: &mut Fields,
    path: &str,
    name: &str,
    read: fn(Node, &str) -> Result<T, JobMessageError>,
) -> Result<T, JobMessageError> {
    let at = child(path, name);
    match fields.take(name) {
        None | Some(Node::Null) => Err(refused(&at, "the member is missing")),
        Some(node) => read(node, &at),
    }
}

/// The member `name` of an object at `path`, with `read` applied to each
/// item; a missing or `null` member is an empty list.
fn items_of<T>(
    fields: &mut Fields,
    path: &str,
    name: &str,
    read: fn(Node, &str) -> Result<T, JobMessageError>,
) -> Result<Vec<T>, JobMessageError> {
    let at = child(path, name);
    match fields.take(name) {
        None | Some(Node::Null) => Ok(Vec::new()),
        Some(node) => each(array(node, &at)?, &at, read),
    }
}

fn list<T>(
    fields: &mut Fields,
    name: &str,
    read: fn(Node, &str) -> Result<T, JobMessageError>,
) -> Result<Vec<T>, JobMessageError> {
    items_of(fields, "$", name, read)
}

fn each<T>(
    nodes: Vec<Node>,
    path: &str,
    read: fn(Node, &str) -> Result<T, JobMessageError>,
) -> Result<Vec<T>, JobMessageError> {
    nodes
        .into_iter()
        .enumerate()
        .map(|(index, node)| read(node, &item(path, index)))
        .collect()
}

/// A `type`/`t` member: missing is 0 (string). Only an integer is read;
/// anything else is refused.
fn kind_number(node: Option<Node>, path: &str) -> Result<i64, JobMessageError> {
    match node {
        None => Ok(0),
        Some(Node::Number(value)) => value
            .as_i64()
            .ok_or_else(|| refused(path, "the type is not an integer")),
        Some(other) => Err(expected(path, "an integer type", &other)),
    }
}

/// Reads a template token. A bare JSON value has no position.
fn token(node: Node, path: &str) -> Result<Token, JobMessageError> {
    match node {
        Node::Null => Ok(Token::new(TokenValue::Null)),
        Node::Bool(value) => Ok(Token::new(TokenValue::Boolean(value))),
        Node::Number(value) => finite(&value, path).map(|n| Token::new(TokenValue::Number(n))),
        Node::String(text) => Ok(Token::new(TokenValue::String(text))),
        Node::Object(members) => token_object(members, path),
        Node::Array(_) => Err(refused(path, "a template token cannot be an array")),
    }
}

fn token_object(members: Vec<(String, Node)>, path: &str) -> Result<Token, JobMessageError> {
    let mut fields = object(Node::Object(members), path)?;
    let value = token_value(&mut fields, path)?;
    let position = position(&mut fields, path)?;
    Ok(Token { value, position })
}

fn token_value(fields: &mut Fields, path: &str) -> Result<TokenValue, JobMessageError> {
    match kind_number(fields.take("type"), &child(path, "type"))? {
        0 => defaulted(fields, path, "lit", nullable_string).map(TokenValue::String),
        1 => items_of(fields, path, "seq", token).map(TokenValue::Sequence),
        2 => items_of(fields, path, "map", mapping_pair).map(TokenValue::Mapping),
        3 => defaulted(fields, path, "expr", nullable_string).map(TokenValue::Expression),
        4 => Ok(TokenValue::Insert),
        5 => defaulted(fields, path, "bool", boolean).map(TokenValue::Boolean),
        6 => defaulted(fields, path, "num", number).map(|n| TokenValue::Number(unsigned_zero(n))),
        7 => Ok(TokenValue::Null),
        _ => Err(refused(&child(path, "type"), "the token type is unknown")),
    }
}

/// A typed number member (`num` of a token, `n` of a context value) of
/// negative zero is read as zero; a bare JSON number keeps its sign.
fn unsigned_zero(value: f64) -> f64 {
    if value == 0.0 { 0.0 } else { value }
}

/// The `file`, `line` and `col` members. A member that cannot be read
/// refuses the whole message.
fn position(fields: &mut Fields, path: &str) -> Result<Position, JobMessageError> {
    Ok(Position {
        file: optional_at(fields, path, "file", int32)?.flatten(),
        line: optional_at(fields, path, "line", int32)?.flatten(),
        col: optional_at(fields, path, "col", int32)?.flatten(),
    })
}

/// An optional 32-bit integer member. An integer must be in range; a float is
/// rounded half to even and then range checked; an empty string is `None`
/// and another string is read by `int32_text`; any other value is refused.
fn int32(node: Node, path: &str) -> Result<Option<i32>, JobMessageError> {
    match node {
        Node::Number(value) => int32_number(&value, path).map(Some),
        Node::String(text) if text.is_empty() => Ok(None),
        Node::String(text) => int32_text(&text)
            .map(Some)
            .ok_or_else(|| refused(path, "the string is not a 32-bit integer")),
        other => Err(expected(path, "an integer", &other)),
    }
}

fn int32_number(value: &Number, path: &str) -> Result<i32, JobMessageError> {
    let out_of_range = || refused(path, "the number is not a 32-bit integer");
    if let Some(integer) = value.as_i64() {
        return i32::try_from(integer).map_err(|_| out_of_range());
    }
    whole_int32(finite(value, path)?.round_ties_even()).ok_or_else(out_of_range)
}

/// `2^52`: adding it to a whole number below it leaves the number in the low
/// bits of the mantissa.
const TWO_POW_52: f64 = 4_503_599_627_370_496.0;

/// A finite whole `f64` as an `i32`, or `None` when it is out of range. A
/// magnitude of `2^52` or more moves the exponent, so the bit difference is at
/// least `2^52` and the last conversion refuses it.
fn whole_int32(whole: f64) -> Option<i32> {
    let bits = (whole.abs() + TWO_POW_52).to_bits() - TWO_POW_52.to_bits();
    let magnitude = i64::try_from(bits).ok()?;
    let signed = if whole < 0.0 { -magnitude } else { magnitude };
    i32::try_from(signed).ok()
}

/// A 32-bit integer written as text: white space U+0009 to U+000D and U+0020
/// before, one `+` or `-`, ASCII digits, then white space, then only NUL
/// characters to the end.
fn int32_text(text: &str) -> Option<i32> {
    let text = text
        .trim_end_matches('\0')
        .trim_matches(|c| matches!(c, '\t'..='\r' | ' '));
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let mut magnitude: i64 = 0;
    for byte in digits.bytes() {
        magnitude = magnitude * 10 + i64::from(byte - b'0');
        if magnitude > 1 << 31 {
            return None;
        }
    }
    i32::try_from(if negative { -magnitude } else { magnitude }).ok()
}

/// A pair of a mapping: a scalar key and a token value. A `null` key or
/// value is a null token; a missing key or value is refused.
fn mapping_pair(node: Node, path: &str) -> Result<(Token, Token), JobMessageError> {
    let mut fields = object(node, path)?;
    let key = present_token(&mut fields, path, "key")?;
    if matches!(key.value, TokenValue::Sequence(_) | TokenValue::Mapping(_)) {
        return Err(refused(
            &child(path, "key"),
            "a mapping key must be a scalar",
        ));
    }
    let value = present_token(&mut fields, path, "value")?;
    Ok((key, value))
}

/// A token member that must be present; `null` is a null token.
fn present_token(fields: &mut Fields, path: &str, name: &str) -> Result<Token, JobMessageError> {
    let at = child(path, name);
    match fields.take(name) {
        Some(node) => token(node, &at),
        None => Err(refused(&at, "the member is missing")),
    }
}

/// Reads a context value; `null` is `None`.
fn context(node: Node, path: &str) -> Result<Option<ContextData>, JobMessageError> {
    match node {
        Node::Null => Ok(None),
        Node::Bool(value) => Ok(Some(ContextData::Boolean(value))),
        Node::Number(value) => finite(&value, path).map(|n| Some(ContextData::Number(n))),
        Node::String(text) => Ok(Some(ContextData::String(text))),
        Node::Object(members) => context_object(members, path).map(Some),
        Node::Array(_) => Err(refused(path, "a context value cannot be a bare array")),
    }
}

fn context_object(
    members: Vec<(String, Node)>,
    path: &str,
) -> Result<ContextData, JobMessageError> {
    let mut fields = object(Node::Object(members), path)?;
    match kind_number(fields.take("t"), &child(path, "t"))? {
        0 => defaulted(&mut fields, path, "s", nullable_string).map(ContextData::String),
        1 => items_of(&mut fields, path, "a", context).map(ContextData::Array),
        2 => dictionary(&mut fields, path).map(ContextData::Dictionary),
        3 => defaulted(&mut fields, path, "b", boolean).map(ContextData::Boolean),
        4 => {
            defaulted(&mut fields, path, "n", number).map(|n| ContextData::Number(unsigned_zero(n)))
        }
        5 => dictionary(&mut fields, path).map(ContextData::CaseSensitiveDictionary),
        _ => Err(refused(&child(path, "t"), "the context type is unknown")),
    }
}

/// The `d` pairs `{k, v}` of a dictionary, in order. A repeated key is kept;
/// a lookup in such a dictionary fails.
fn dictionary(
    fields: &mut Fields,
    path: &str,
) -> Result<Vec<(String, Option<ContextData>)>, JobMessageError> {
    items_of(fields, path, "d", dictionary_pair)
}

fn dictionary_pair(
    node: Node,
    path: &str,
) -> Result<(String, Option<ContextData>), JobMessageError> {
    let mut fields = object(node, path)?;
    let key = required(&mut fields, path, "k", string)?;
    let value = match fields.take("v") {
        None => None,
        Some(node) => context(node, &child(path, "v"))?,
    };
    Ok((key, value))
}

/// The context data: names compare without case.
fn context_members(
    node: Node,
    path: &str,
) -> Result<Vec<(String, Option<ContextData>)>, JobMessageError> {
    members(node, path)?
        .into_iter()
        .map(|(name, value)| {
            let at = child(path, &name);
            context(value, &at).map(|value| (name, value))
        })
        .collect()
}

fn steps_from(node: Node) -> Result<Vec<Step>, JobMessageError> {
    let steps = each(array(node, "steps")?, "steps", step)?;
    if steps.is_empty() {
        return Err(refused("steps", "the job has no steps"));
    }
    Ok(steps)
}

/// A step: `type` is an integer or a name in any case; action is 4.
fn step(node: Node, path: &str) -> Result<Step, JobMessageError> {
    let mut fields = object(node, path)?;
    let at = child(path, "type");
    match fields.take("type") {
        Some(Node::Number(value)) if value.as_i64() == Some(4) => action_step(&mut fields, path),
        Some(Node::String(name)) if name.eq_ignore_ascii_case("action") => {
            action_step(&mut fields, path)
        }
        Some(Node::Number(value)) if value.as_i64() == Some(5) => {
            Err(refused(&at, "background step controls are not supported"))
        }
        Some(Node::String(name)) if name.eq_ignore_ascii_case("backgroundStepControl") => {
            Err(refused(&at, "background step controls are not supported"))
        }
        _ => Err(refused(&at, "the step type is missing or unknown")),
    }
}

fn action_step(fields: &mut Fields, path: &str) -> Result<Step, JobMessageError> {
    let id = required(fields, path, "id", guid)?;
    let condition = required(fields, path, "condition", string)?;
    let reference = required(fields, path, "reference", reference)?;
    let mut step = Step {
        id,
        name: None,
        display_name: None,
        display_name_token: None,
        condition,
        continue_on_error: None,
        timeout_in_minutes: None,
        reference,
        context_name: None,
        environment: None,
        inputs: None,
        background: false,
    };
    read_step_names(fields, path, &mut step)?;
    read_step_options(fields, path, &mut step)?;
    Ok(step)
}

fn read_step_names(
    fields: &mut Fields,
    path: &str,
    step: &mut Step,
) -> Result<(), JobMessageError> {
    step.name = optional_at(fields, path, "name", string)?;
    step.display_name = optional_at(fields, path, "displayName", string)?;
    step.display_name_token = optional_at(fields, path, "displayNameToken", token)?;
    step.context_name = optional_at(fields, path, "contextName", string)?;
    Ok(())
}

fn read_step_options(
    fields: &mut Fields,
    path: &str,
    step: &mut Step,
) -> Result<(), JobMessageError> {
    step.continue_on_error = optional_at(fields, path, "continueOnError", token)?;
    step.timeout_in_minutes = optional_at(fields, path, "timeoutInMinutes", token)?;
    step.environment = optional_at(fields, path, "environment", token)?;
    step.inputs = optional_at(fields, path, "inputs", token)?;
    step.background = optional_at(fields, path, "background", boolean)?.unwrap_or(false);
    Ok(())
}

fn guid(node: Node, path: &str) -> Result<String, JobMessageError> {
    let text = string(node, path)?;
    Guid::parse(&text)
        .filter(|guid| !guid.is_empty())
        .map(|guid| guid.to_string())
        .ok_or_else(|| refused(path, "not a non-empty GUID"))
}

/// A step reference: `type` is an integer or a name in any case.
fn reference(node: Node, path: &str) -> Result<StepReference, JobMessageError> {
    let mut fields = object(node, path)?;
    let at = child(path, "type");
    let kind = match fields.take("type") {
        Some(Node::Number(value)) => value.as_i64(),
        Some(Node::String(name)) => source_type(&name),
        _ => None,
    };
    match kind {
        Some(1) => repository(&mut fields, path),
        Some(2) => Ok(StepReference::ContainerRegistry {
            image: optional_at(&mut fields, path, "image", string)?,
        }),
        Some(3) => Ok(StepReference::Script),
        _ => Err(refused(&at, "the reference type is missing or unknown")),
    }
}

fn source_type(name: &str) -> Option<i64> {
    [("repository", 1), ("containerRegistry", 2), ("script", 3)]
        .into_iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(name))
        .map(|(_, value)| value)
}

fn repository(fields: &mut Fields, at: &str) -> Result<StepReference, JobMessageError> {
    Ok(StepReference::Repository {
        name: optional_at(fields, at, "name", string)?,
        git_ref: optional_at(fields, at, "ref", string)?,
        repository_type: optional_at(fields, at, "repositoryType", string)?,
        path: optional_at(fields, at, "path", string)?,
    })
}

/// `Variables`: names compare without case; `isSecret` marks a secret.
fn variables(node: Node, path: &str) -> Result<Vec<(String, VariableValue)>, JobMessageError> {
    members(node, path)?
        .into_iter()
        .enumerate()
        .map(|(index, (name, value))| {
            variable(value, &item(path, index)).map(|value| (name, value))
        })
        .collect()
}

fn variable(node: Node, path: &str) -> Result<VariableValue, JobMessageError> {
    let mut fields = object(node, path)?;
    let text = optional_at(&mut fields, path, "value", string)?.unwrap_or_default();
    if optional_at(&mut fields, path, "isSecret", boolean)?.unwrap_or(false) {
        return Ok(VariableValue::Secret(Secret::new(text)));
    }
    Ok(VariableValue::Plain(text))
}

/// The mask type is written as a name (`regex`) or an integer.
fn mask_hint(node: Node, path: &str) -> Result<MaskHint, JobMessageError> {
    let mut fields = object(node, path)?;
    let at = child(path, "type");
    let kind = match fields.take("type") {
        Some(Node::Number(value)) => value.as_i64(),
        Some(Node::String(name)) if name.eq_ignore_ascii_case("variable") => Some(1),
        Some(Node::String(name)) if name.eq_ignore_ascii_case("regex") => Some(2),
        _ => None,
    };
    let value = required(&mut fields, path, "value", string)?;
    match kind {
        Some(1) => Ok(MaskHint::Variable(value)),
        Some(2) => Ok(MaskHint::Regex(Secret::new(value))),
        _ => Err(refused(&at, "the mask type is missing or unknown")),
    }
}

/// The endpoints of the job resources.
fn endpoints(node: Node, path: &str) -> Result<Vec<Endpoint>, JobMessageError> {
    let mut fields = object(node, path)?;
    items_of(&mut fields, path, "endpoints", endpoint)
}

fn endpoint(node: Node, path: &str) -> Result<Endpoint, JobMessageError> {
    let mut fields = object(node, path)?;
    let mut endpoint = Endpoint {
        name: optional_at(&mut fields, path, "name", string)?,
        url: optional_at(&mut fields, path, "url", string)?,
        scheme: None,
        parameters: Vec::new(),
        data: Vec::new(),
    };
    if let Some(node) = fields
        .take("authorization")
        .filter(|node| *node != Node::Null)
    {
        let at = child(path, "authorization");
        let mut authorization = object(node, &at)?;
        endpoint.scheme = optional_at(&mut authorization, &at, "scheme", string)?;
        endpoint.parameters =
            optional_at(&mut authorization, &at, "parameters", secret_strings)?.unwrap_or_default();
    }
    endpoint.data = optional_at(&mut fields, path, "data", strings)?.unwrap_or_default();
    Ok(endpoint)
}

/// A string map; `null` values are left out.
fn strings(node: Node, path: &str) -> Result<Vec<(String, String)>, JobMessageError> {
    let mut pairs = Vec::new();
    for (index, (name, value)) in members(node, path)?.into_iter().enumerate() {
        if value != Node::Null {
            pairs.push((name, string(value, &item(path, index))?));
        }
    }
    Ok(pairs)
}

fn secret_strings(node: Node, path: &str) -> Result<Vec<(String, Secret)>, JobMessageError> {
    Ok(strings(node, path)?
        .into_iter()
        .map(|(name, value)| (name, Secret::new(value)))
        .collect())
}

#[cfg(test)]
#[path = "job_message_tests.rs"]
mod tests;
