//! Reader and evaluator limits against the recorded template results.

use openrunner_protocol::job_message::{Position, Token, TokenValue, parse};
use serde_json::{Value, json};

use crate::context::Context;
use crate::error::Failure;
use crate::evaluate::run;
use crate::memory::Limits;
use crate::node::Node;
use crate::reader::Expand;
use crate::schema::Def;

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/expressions/"
);

/// The file table the recorded cases ran with unless they name one.
pub(super) const WORKFLOW_FILE: &str = ".github/workflows/test.yml";

const STEP_ID: &str = "8f4e3a52-1c7d-4b6e-9a01-2b3c4d5e6f70";

/// A hook for templates without expressions.
struct NoExpressions;

impl<'a> Expand<'a> for NoExpressions {
    fn template(&mut self, _: &mut Context<'_>, _: &str, _: Position) -> Result<Node<'a>, Failure> {
        Err(Failure::Expression("no expression is expected".to_owned()))
    }

    fn string(&mut self, _: &mut Context<'_>, _: &str, _: Position) -> Result<Node<'a>, Failure> {
        Err(Failure::Expression("no expression is expected".to_owned()))
    }

    fn mapping(&mut self, _: &mut Context<'_>, _: &str, _: Position) -> Result<Node<'a>, Failure> {
        Err(Failure::Expression("no expression is expected".to_owned()))
    }
}

pub(super) fn rows(file: &str) -> Vec<Value> {
    let text = std::fs::read_to_string(format!("{FIXTURES}{file}")).unwrap();
    text.lines()
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The first row of `file` whose `member` is `name`.
fn row(file: &str, member: &str, name: &str) -> Value {
    rows(file)
        .into_iter()
        .find(|row| row[member] == name)
        .unwrap_or_else(|| panic!("no row {member} = {name} in {file}"))
}

/// A token read from its recorded JSON through the job message reader.
fn token_of(json: &Value) -> Token {
    let message = json!({
        "steps": [{
            "type": "action",
            "id": STEP_ID,
            "condition": "success()",
            "reference": { "type": "script" },
            "environment": json,
        }]
    });
    let mut body = parse(&message.to_string()).unwrap();
    body.steps.remove(0).environment.unwrap()
}

/// The text of a recorded limit error without its header, exception type
/// and stack.
fn recorded_limit_text(name: &str) -> String {
    let message = row("template-results.jsonl", "generated", name)["message"]
        .as_str()
        .unwrap()
        .to_owned();
    let body = message.strip_prefix("The template is not valid. ").unwrap();
    let (_, text) = body.split_once(": ").unwrap();
    text.split('\n').next().unwrap().to_owned()
}

fn recorded_number(file: &str, member: &str, name: &str, field: &str) -> u64 {
    row(file, member, name)[field].as_u64().unwrap()
}

fn files() -> Vec<String> {
    vec![WORKFLOW_FILE.to_owned()]
}

fn errors_of(token: &Token, def: Def, files: &[String], limits: Limits) -> Vec<String> {
    let (_, errors) = run(token, def, files, limits, NoExpressions).unwrap();
    errors
}

pub(super) fn null_items(count: u64) -> Token {
    let items = (0..count).map(|_| Token::new(TokenValue::Null)).collect();
    Token::new(TokenValue::Sequence(items))
}

pub(super) fn string_pairs(count: u64) -> Token {
    let pairs = (0..count)
        .map(|i| {
            let key = Token::new(TokenValue::String(format!("K{i}")));
            (key, Token::new(TokenValue::String("v".to_owned())))
        })
        .collect();
    Token::new(TokenValue::Mapping(pairs))
}

/// `depth` sequences nested around a null.
pub(super) fn nested(depth: usize) -> Token {
    let mut token = Token::new(TokenValue::Null);
    for _ in 0..depth {
        token = Token::new(TokenValue::Sequence(vec![token]));
    }
    token
}

/// Takes a nested sequence apart one level at a time, so dropping it does
/// not recurse.
pub(super) fn dismantle(mut token: Token) {
    while let TokenValue::Sequence(mut items) = token.value {
        match items.pop() {
            Some(inner) => token = inner,
            None => break,
        }
    }
}

#[test]
fn null_items_pass_up_to_the_recorded_most_and_one_more_exceeds_the_events() {
    let most = recorded_number("template-results.jsonl", "search", "if-null-items", "most");
    let limits = Limits {
        bytes: i64::from(i32::MAX),
        ..Limits::DEFAULT
    };
    let passing = null_items(most);
    assert_eq!(
        errors_of(&passing, Def::StepIfResult, &files(), limits),
        Vec::<String>::new()
    );
    let failing = null_items(most + 1);
    assert_eq!(
        errors_of(&failing, Def::StepIfResult, &files(), Limits::DEFAULT),
        vec![recorded_limit_text("if-null-items-past-limit")]
    );
}

#[test]
fn string_pairs_pass_up_to_the_recorded_most_without_a_size_limit() {
    let most = recorded_number("template-results.jsonl", "search", "env-pairs", "most");
    let limits = Limits {
        bytes: i64::from(i32::MAX),
        ..Limits::DEFAULT
    };
    let passing = string_pairs(most);
    assert_eq!(
        errors_of(&passing, Def::StringMapping, &files(), limits),
        Vec::<String>::new()
    );
    let failing = string_pairs(most + 1);
    assert_eq!(
        errors_of(&failing, Def::StringMapping, &files(), limits),
        vec![recorded_limit_text("if-null-items-past-limit")]
    );
}

#[test]
fn string_pairs_one_past_the_most_exceed_the_default_size_first() {
    let most = recorded_number("template-results.jsonl", "search", "env-pairs", "most");
    let token = string_pairs(most + 1);
    assert_eq!(
        errors_of(&token, Def::StringMapping, &files(), Limits::DEFAULT),
        vec![recorded_limit_text("env-pairs-past-limit")]
    );
}

#[test]
fn nesting_passes_at_49_sequences_and_exceeds_the_depth_at_50_and_51() {
    let passing = nested(49);
    assert_eq!(
        errors_of(&passing, Def::StepIfResult, &files(), Limits::DEFAULT),
        Vec::<String>::new()
    );
    for (depth, name) in [(50, "if-sequence-depth-50"), (51, "if-sequence-depth-51")] {
        let token = nested(depth);
        assert_eq!(
            errors_of(&token, Def::StepIfResult, &files(), Limits::DEFAULT),
            vec![recorded_limit_text(name)],
            "{depth} sequences"
        );
    }
}

fn least_max_case(name: &str, def: Def) {
    let case = row("template-cases.jsonl", "name", name);
    let least = recorded_number("template-results.jsonl", "name", name, "leastMax");
    let token = token_of(&case["token"]);
    let files: Vec<String> = match case.get("files") {
        Some(names) => serde_json::from_value(names.clone()).unwrap(),
        None => files(),
    };
    let at = Limits {
        bytes: i64::try_from(least).unwrap(),
        ..Limits::DEFAULT
    };
    assert_eq!(
        errors_of(&token, def, &files, at),
        Vec::<String>::new(),
        "{name} at {least}"
    );
    let below = Limits {
        bytes: at.bytes - 1,
        ..Limits::DEFAULT
    };
    assert_eq!(
        errors_of(&token, def, &files, below),
        vec![Failure::Size.to_string()],
        "{name} below {least}"
    );
}

#[test]
fn literal_cases_pass_at_their_recorded_least_size_and_not_one_byte_below() {
    least_max_case("max-env-literal", Def::StringMapping);
    least_max_case("max-env-file-table", Def::StringMapping);
    least_max_case("max-if-mapping", Def::StepIfResult);
}

#[test]
fn a_token_nested_far_past_the_depth_limit_stops_at_the_limit() {
    let token = nested(100_000);
    let errors = errors_of(&token, Def::StepIfResult, &files(), Limits::DEFAULT);
    dismantle(token);
    assert_eq!(errors, vec![Failure::Depth.to_string()]);
}

#[test]
fn a_deep_sequence_where_a_string_is_expected_is_skipped_without_reading_it() {
    let deep = nested(100_000);
    let key = Token {
        value: TokenValue::String("A".to_owned()),
        position: Position::default(),
    };
    let value = Token {
        value: deep.value,
        position: Position {
            file: Some(1),
            line: Some(4),
            col: Some(10),
        },
    };
    let token = Token::new(TokenValue::Mapping(vec![(key, value)]));
    let errors = errors_of(&token, Def::StringMapping, &files(), Limits::DEFAULT);
    if let TokenValue::Mapping(mut pairs) = token.value {
        let (_, value) = pairs.remove(0);
        dismantle(value);
    }
    assert_eq!(
        errors,
        vec![format!(
            "{WORKFLOW_FILE} (Line: 4, Col: 10): A sequence was not expected"
        )]
    );
}

#[test]
fn a_file_name_repeated_in_another_case_is_charged_once_and_takes_no_id() {
    let files = vec![
        "dir/a.yml".to_owned(),
        "DIR/A.YML".to_owned(),
        "b.yml".to_owned(),
    ];
    let ctx = Context::new(&files, Limits::DEFAULT).unwrap();
    // Each kept name costs 26 bytes and two per UTF-16 unit.
    assert_eq!(ctx.memory.bytes(), (26 + 2 * 9) + (26 + 2 * 5));
    let at = |file| Position {
        file: Some(file),
        line: Some(1),
        col: Some(2),
    };
    let mut ctx = ctx;
    ctx.error(&at(2), "m").unwrap();
    ctx.error(&at(3), "m").unwrap();
    assert_eq!(
        ctx.into_errors(),
        vec!["b.yml (Line: 1, Col: 2): m", "(Line: 1, Col: 2): m"]
    );
}

#[test]
fn a_file_id_below_one_fails_the_error_it_was_meant_for() {
    let files = files();
    for id in [0, -1, i32::MIN] {
        let mut ctx = Context::new(&files, Limits::DEFAULT).unwrap();
        let position = Position {
            file: Some(id),
            line: Some(1),
            col: Some(1),
        };
        assert_eq!(ctx.error(&position, "m"), Err(Failure::FileId(id)));
    }
}

#[test]
fn the_file_table_alone_can_exceed_the_size_before_any_evaluation() {
    let files = vec!["0123456789".to_owned()];
    let token = Token::new(TokenValue::Null);
    let limits = Limits {
        bytes: 26 + 2 * 10 - 1,
        ..Limits::DEFAULT
    };
    let result = run(&token, Def::StepIfResult, &files, limits, NoExpressions);
    assert!(matches!(result, Err(Failure::Size)));
}

#[test]
fn only_the_first_ten_errors_are_kept() {
    let pairs = (0..12)
        .map(|_| {
            let key = Token::new(TokenValue::String("K".to_owned()));
            (key, Token::new(TokenValue::String("v".to_owned())))
        })
        .collect();
    let token = Token::new(TokenValue::Mapping(pairs));
    let errors = errors_of(&token, Def::StringMapping, &files(), Limits::DEFAULT);
    assert_eq!(errors, vec!["'K' is already defined".to_owned(); 10]);
}

#[test]
fn an_insert_directive_alone_is_refused_before_reading() {
    let token = Token::new(TokenValue::Insert);
    let errors = errors_of(&token, Def::StepIfResult, &files(), Limits::DEFAULT);
    assert_eq!(errors, vec![Failure::RootInsert.to_string()]);
}
