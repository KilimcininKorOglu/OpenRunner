//! Every evaluation method against the recorded template results.

use std::cell::RefCell;
use std::collections::BTreeSet;

use openrunner_expr::JobStatus;
use openrunner_protocol::job_message::{JobBody, JobMessageError, Token, TokenValue, parse};
use serde_json::{Value, json};

use crate::memory::Limits;
use crate::reader_tests::{WORKFLOW_FILE, dismantle, nested, null_items, rows, string_pairs};
use crate::{Contexts, Functions, TemplateError, Templates, Trace};

const CASES: &str = "template-cases.jsonl";
const RESULTS: &str = "template-results.jsonl";
const TRACES: &str = "template-traces.jsonl";
const STEP_ID: &str = "8f4e3a52-1c7d-4b6e-9a01-2b3c4d5e6f70";

/// Texts written instead of the recorded internal failure of these cases.
const OWNER_TEXTS: &[(&str, &str)] = &[
    (
        "env-position-file-0",
        "The file id 0 is not in the file table",
    ),
    (
        "env-position-file-negative",
        "The file id -1 is not in the file table",
    ),
    ("if-empty-expression", "The expression is empty"),
    (
        "if-insert",
        "The expression directive 'insert' is not supported in this context",
    ),
];

/// The last trace line of the cases whose error text holds a brace.
const BRACE_LINES: &[(&str, &str)] = &[
    (
        "continue-brace-name",
        ".github/workflows/test.yml (Line: 6, Col: 24): Unexpected value '{x}'",
    ),
    (
        "continue-brace-index",
        ".github/workflows/test.yml (Line: 6, Col: 24): Unexpected value '{0}'",
    ),
    (
        "continue-double-brace",
        ".github/workflows/test.yml (Line: 6, Col: 24): Unexpected value '{{x}}'",
    ),
    (
        "env-brace-file",
        ".github/workflows/{x}.yml (Line: 4, Col: 10):",
    ),
    (
        "if-brace-file-name",
        ".github/workflows/{x}.yml (Line: 9, Col: 11):",
    ),
    (
        "if-brace-file-index",
        ".github/workflows/{0}.yml (Line: 9, Col: 11):",
    ),
];

/// The most bytes the search rows were measured with.
const SEARCH_BYTES: i64 = 2_147_483_647;

const NEGATIVE_ZERO_JSON: &str =
    r#"{"type":2,"map":[{"key":{"type":0,"lit":"A"},"value":{"type":6,"num":-0.0}}]}"#;
const NEGATIVE_ZERO_BARE_JSON: &str = r#"{"type":2,"map":[{"key":"A","value":-0.0}]}"#;
const NEGATIVE_ZERO_CONTEXT_JSON: &str = r#"{"t":2,"d":[{"k":"github","v":{"t":2,"d":[{"k":"nz","v":-0.0},{"k":"nt","v":{"t":4,"n":-0.0}}]}}]}"#;
const NEGATIVE_ZERO_TOKEN_JSON: &str = r#"{"type":2,"map":[{"key":"A","value":{"type":3,"expr":"github.nz"}},{"key":"B","value":{"type":3,"expr":"github.nt"}}]}"#;

#[derive(Debug, PartialEq)]
enum Outcome {
    Value(Value),
    Invalid(Vec<String>),
    Failed(String),
    Refused,
}

/// One evaluation: its method, job status, file table, functions and size.
struct Run<'r> {
    method: &'r str,
    status: JobStatus,
    files: Vec<String>,
    functions: Functions,
    limits: Limits,
}

impl Run<'_> {
    fn plain(method: &str) -> Run<'_> {
        Run {
            method,
            status: JobStatus::Success,
            files: vec![WORKFLOW_FILE.to_owned()],
            functions: Functions::Step,
            limits: Limits::DEFAULT,
        }
    }

    fn of(case: &Value) -> Run<'_> {
        let mut run = Run::plain(case["method"].as_str().unwrap());
        if let Some(status) = case["status"].as_str() {
            run.status = status_of(status);
        }
        if let Some(files) = case["files"].as_array() {
            run.files = files
                .iter()
                .map(|f| f.as_str().unwrap().to_owned())
                .collect();
        }
        if case["functions"] == "none" {
            run.functions = Functions::Job;
        }
        if let Some(max) = case["max"].as_i64() {
            run.limits.bytes = max;
        }
        run
    }

    fn with_bytes(mut self, bytes: i64) -> Self {
        self.limits.bytes = bytes;
        self
    }

    fn outcome(&self, contexts: &Contexts<'_>, token: Option<&Token>) -> Outcome {
        self.traced_outcome(contexts, token, None)
    }

    fn traced_outcome(
        &self,
        contexts: &Contexts<'_>,
        token: Option<&Token>,
        trace: Option<&dyn Trace>,
    ) -> Outcome {
        let templates = Templates::new(&self.files, contexts, self.functions)
            .with_limits(self.limits)
            .with_trace(trace);
        match self.evaluate(&templates, token) {
            Ok(value) => Outcome::Value(value),
            Err(TemplateError::Invalid(errors)) => Outcome::Invalid(errors),
            Err(TemplateError::Failed(text)) => Outcome::Failed(text),
        }
    }

    fn evaluate(&self, t: &Templates<'_>, token: Option<&Token>) -> Result<Value, TemplateError> {
        match self.method {
            "env" => t.step_env(token).map(|p| pairs_json(&p)),
            "with" => t.step_inputs(token).map(|p| pairs_json(&p)),
            "defaults" => t
                .job_defaults_run(token)
                .map(|p| p.map_or(Value::Null, |p| pairs_json(&p))),
            "outputs" => t.job_outputs(token).map(|p| pairs_json(&p)),
            "if" => t.step_if(token, self.status).map(Value::Bool),
            "name" => t
                .step_display_name(token)
                .map(|n| n.map_or(Value::Null, Value::String)),
            "continue" => t.step_continue_on_error(token).map(Value::Bool),
            other => panic!("unknown method {other}"),
        }
    }
}

fn status_of(text: &str) -> JobStatus {
    match text {
        "Success" => JobStatus::Success,
        "Failure" => JobStatus::Failure,
        "Cancelled" => JobStatus::Cancelled,
        other => panic!("unknown status {other}"),
    }
}

fn pairs_json(pairs: &[(String, String)]) -> Value {
    Value::Array(pairs.iter().map(|(k, v)| json!([k, v])).collect())
}

/// A token read from its JSON text through the job message reader.
fn read_token(text: &str) -> Result<Option<Token>, JobMessageError> {
    let message = format!(
        r#"{{"steps":[{{"type":"action","id":"{STEP_ID}","condition":"success()","reference":{{"type":"script"}},"environment":{text}}}]}}"#
    );
    let mut body = parse(&message)?;
    Ok(body.steps.remove(0).environment)
}

/// A job message holding the pairs of a typed dictionary as its contexts,
/// in their order.
fn context_body(dictionary: &str) -> JobBody {
    let dictionary: Value = serde_json::from_str(dictionary).unwrap();
    let members: Vec<String> = dictionary["d"]
        .as_array()
        .unwrap()
        .iter()
        .map(|pair| format!("{}:{}", pair["k"], pair["v"]))
        .collect();
    let message = format!(
        r#"{{"contextData":{{{}}},"steps":[{{"type":"action","id":"{STEP_ID}","condition":"success()","reference":{{"type":"script"}}}}]}}"#,
        members.join(",")
    );
    parse(&message).unwrap()
}

fn contexts_of(body: &JobBody) -> Contexts<'_> {
    Contexts::new(
        body.context_data
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_ref())),
    )
}

fn recorded_context() -> JobBody {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/expressions/template-context.json"
    );
    context_body(&std::fs::read_to_string(path).unwrap())
}

/// The recorded error text without the exception type and stack trace.
fn without_trace(error: &str) -> String {
    let text = match error.split_once(": ") {
        Some((head, rest))
            if head.ends_with("Exception")
                && head.chars().all(|c| c.is_alphanumeric() || c == '.') =>
        {
            rest
        }
        _ => error,
    };
    text.split('\n').next().unwrap().to_owned()
}

fn owner_text(name: &str) -> Option<&'static str> {
    OWNER_TEXTS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, t)| *t)
}

/// What a result row recorded.
fn expected(row: &Value) -> Outcome {
    if let Some(result) = row.get("result") {
        return Outcome::Value(result.clone());
    }
    match row["error"].as_str().unwrap() {
        "TemplateValidationException" => Outcome::Invalid(
            row["errors"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| without_trace(e.as_str().unwrap()))
                .collect(),
        ),
        "InvalidOperationException" => Outcome::Failed(row["message"].as_str().unwrap().to_owned()),
        "JsonReaderException" => Outcome::Refused,
        other => panic!("unknown error {other}"),
    }
}

/// The row as compared: an owner text replaces the recorded failure.
fn compared(name: &str, row: &Value) -> Outcome {
    match owner_text(name) {
        Some(text) => Outcome::Invalid(vec![text.to_owned()]),
        None => expected(row),
    }
}

fn case_outcome(contexts: &Contexts<'_>, case: &Value) -> Outcome {
    match read_token(&case["token"].to_string()) {
        Ok(token) => Run::of(case).outcome(contexts, token.as_ref()),
        Err(_) => Outcome::Refused,
    }
}

fn named_rows() -> Vec<Value> {
    rows(RESULTS)
        .into_iter()
        .filter(|row| row.get("name").is_some())
        .collect()
}

fn result_row<'r>(results: &'r [Value], name: &str) -> &'r Value {
    results
        .iter()
        .find(|row| row["name"] == name)
        .unwrap_or_else(|| panic!("no result row for {name}"))
}

/// Cases measured for their least size are checked apart.
fn is_size_search(case: &Value) -> bool {
    case["search"] == "max"
}

#[test]
fn every_recorded_case_gives_the_recorded_result() {
    let body = recorded_context();
    let contexts = contexts_of(&body);
    let results = named_rows();
    let mut differences = Vec::new();
    for case in rows(CASES).iter().filter(|case| !is_size_search(case)) {
        let Some(name) = case["name"].as_str() else {
            panic!("case missing name");
        };
        let want = compared(name, result_row(&results, name));
        let got = case_outcome(&contexts, case);
        if got != want {
            differences.push(format!("{name}: got {got:?}, recorded {want:?}"));
        }
    }
    assert!(differences.is_empty(), "{}", differences.join("\n"));
}

/// Keeps the lines of an evaluation.
struct Lines(RefCell<Vec<String>>);

impl Trace for Lines {
    fn mask(&self, text: &str) -> String {
        text.to_owned()
    }

    fn line(&self, text: &str) {
        self.0.borrow_mut().push(text.to_owned());
    }
}

/// The recorded lines as compared: an error line that holds a brace gives
/// its text unchanged, where the recorded one read the brace as a format.
fn compared_lines(name: &str, row: &Value) -> Vec<String> {
    let mut lines: Vec<String> = row["trace"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line.as_str().unwrap().to_owned())
        .collect();
    if let Some((_, text)) = BRACE_LINES.iter().find(|(known, _)| *known == name) {
        let recorded = lines.pop();
        assert_ne!(recorded.as_deref(), Some(*text), "{name}");
        lines.push((*text).to_owned());
    }
    lines
}

#[test]
fn every_recorded_case_writes_the_recorded_trace() {
    let body = recorded_context();
    let contexts = contexts_of(&body);
    let traces = rows(TRACES);
    let mut differences = Vec::new();
    let mut compared = 0;
    for case in rows(CASES).iter().filter(|case| !is_size_search(case)) {
        let Ok(token) = read_token(&case["token"].to_string()) else {
            continue;
        };
        let name = case["name"].as_str().unwrap();
        let want = compared_lines(name, result_row(&traces, name));
        let trace = Lines(RefCell::new(Vec::new()));
        let run = Run::of(case);
        let outcome = run.traced_outcome(&contexts, token.as_ref(), Some(&trace));
        // The trace changes no result.
        assert_eq!(outcome, run.outcome(&contexts, token.as_ref()), "{name}");
        let got = trace.0.into_inner();
        if got != want {
            differences.push(format!("{name}: got {got:?}, recorded {want:?}"));
        }
        compared += 1;
    }
    assert!(differences.is_empty(), "{}", differences.join("\n"));
    let refused = traces.len() - compared;
    let unread = rows(RESULTS)
        .iter()
        .filter(|row| row["error"] == "JsonReaderException")
        .count();
    assert!(refused <= unread, "{refused} rows were not compared");
}

#[test]
fn each_owner_text_replaces_a_recorded_text_that_differs() {
    let results = named_rows();
    for (name, text) in OWNER_TEXTS {
        let recorded = expected(result_row(&results, name));
        assert_ne!(
            recorded,
            Outcome::Invalid(vec![(*text).to_owned()]),
            "{name}"
        );
        assert!(
            matches!(recorded, Outcome::Invalid(ref e) if e.len() == 1),
            "{name}"
        );
    }
}

#[test]
fn every_case_has_one_result_row_and_every_row_one_case() {
    let cases: BTreeSet<String> = rows(CASES)
        .iter()
        .map(|case| case["name"].as_str().unwrap().to_owned())
        .collect();
    let named: Vec<String> = named_rows()
        .iter()
        .map(|row| row["name"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(named.len(), cases.len());
    assert_eq!(named.into_iter().collect::<BTreeSet<_>>(), cases);
}

#[test]
fn size_search_cases_pass_at_their_least_size_and_fail_one_byte_below() {
    let body = recorded_context();
    let contexts = contexts_of(&body);
    let results = named_rows();
    for case in rows(CASES).iter().filter(|case| is_size_search(case)) {
        let name = case["name"].as_str().unwrap();
        let least = result_row(&results, name)["leastMax"].as_i64().unwrap();
        let token = read_token(&case["token"].to_string()).unwrap();
        let at = Run::of(case)
            .with_bytes(least)
            .outcome(&contexts, token.as_ref());
        assert!(matches!(at, Outcome::Value(_)), "{name} at {least}: {at:?}");
        let below = Run::of(case)
            .with_bytes(least - 1)
            .outcome(&contexts, token.as_ref());
        assert!(!matches!(below, Outcome::Value(_)), "{name} below {least}");
    }
}

fn generated_row(name: &str) -> Value {
    rows(RESULTS)
        .into_iter()
        .find(|row| row["generated"] == name)
        .unwrap_or_else(|| panic!("no generated row {name}"))
}

/// A recorded generated row as compared: the limit failures keep only their
/// message.
fn generated_expected(name: &str) -> Outcome {
    let row = generated_row(name);
    if let Some(result) = row.get("result") {
        return Outcome::Value(result.clone());
    }
    let message = row["message"].as_str().unwrap();
    let body = message.strip_prefix("The template is not valid. ").unwrap();
    Outcome::Invalid(vec![without_trace(body)])
}

fn check_generated(name: &str, contexts: &Contexts<'_>, token: &Token) {
    let method = generated_row(name)["method"].as_str().unwrap().to_owned();
    let got = Run::plain(&method).outcome(contexts, Some(token));
    assert_eq!(got, generated_expected(name), "{name}");
}

#[test]
fn generated_limit_rows_give_the_recorded_result() {
    let body = recorded_context();
    let contexts = contexts_of(&body);
    for depth in [49, 50, 51] {
        let token = nested(depth);
        check_generated(&format!("if-sequence-depth-{depth}"), &contexts, &token);
        dismantle(token);
    }
    check_generated("if-null-items-past-limit", &contexts, &null_items(333_332));
    check_generated("env-pairs-past-limit", &contexts, &string_pairs(249_998));
}

#[test]
fn generated_negative_zero_rows_give_the_recorded_text() {
    let body = recorded_context();
    let contexts = contexts_of(&body);
    let built = Token::new(TokenValue::Mapping(vec![(
        Token::new(TokenValue::String("A".to_owned())),
        Token::new(TokenValue::Number(-0.0)),
    )]));
    check_generated("env-negative-zero-token", &contexts, &built);
    let typed = read_token(NEGATIVE_ZERO_JSON).unwrap().unwrap();
    check_generated("env-negative-zero-json", &contexts, &typed);
    check_generated("env-negative-zero-job", &contexts, &typed);
    let bare = read_token(NEGATIVE_ZERO_BARE_JSON).unwrap().unwrap();
    check_generated("env-negative-zero-bare-job", &contexts, &bare);
    let zero_body = context_body(NEGATIVE_ZERO_CONTEXT_JSON);
    let zero_contexts = contexts_of(&zero_body);
    let token = read_token(NEGATIVE_ZERO_TOKEN_JSON).unwrap().unwrap();
    check_generated("env-negative-zero-context-job", &zero_contexts, &token);
    check_generated("env-negative-zero-context-json", &zero_contexts, &token);
}

#[test]
fn every_generated_and_search_row_is_checked() {
    let generated: BTreeSet<String> = rows(RESULTS)
        .iter()
        .filter_map(|row| row["generated"].as_str().map(str::to_owned))
        .collect();
    let checked: BTreeSet<String> = [
        "if-sequence-depth-49",
        "if-sequence-depth-50",
        "if-sequence-depth-51",
        "if-null-items-past-limit",
        "env-pairs-past-limit",
        "env-negative-zero-token",
        "env-negative-zero-json",
        "env-negative-zero-job",
        "env-negative-zero-bare-job",
        "env-negative-zero-context-job",
        "env-negative-zero-context-json",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(generated, checked);
    let recorded_searches: BTreeSet<String> = rows(RESULTS)
        .iter()
        .filter_map(|row| row["search"].as_str().map(str::to_owned))
        .collect();
    let checked_searches: BTreeSet<String> = [
        "if-null-items",
        "env-pairs",
        "env-expression-pairs",
        "env-duplicate-pairs",
        "if-expression-items",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(recorded_searches, checked_searches);
}

fn recorded_most(name: &str) -> u64 {
    rows(RESULTS)
        .into_iter()
        .find(|row| row["search"] == name)
        .unwrap()["most"]
        .as_u64()
        .unwrap()
}

/// Whether `token` evaluates without an error with the search's size.
fn passes(contexts: &Contexts<'_>, method: &str, token: &Token) -> bool {
    let run = Run::plain(method).with_bytes(SEARCH_BYTES);
    matches!(run.outcome(contexts, Some(token)), Outcome::Value(_))
}

fn expression_pairs(count: u64) -> Token {
    let pairs = (0..count)
        .map(|i| {
            let key = Token::new(TokenValue::String(format!("K{i}")));
            (key, Token::new(TokenValue::Expression("'v'".to_owned())))
        })
        .collect();
    Token::new(TokenValue::Mapping(pairs))
}

fn repeated_pairs(count: u64) -> Token {
    let pairs = (0..count)
        .map(|_| {
            let key = Token::new(TokenValue::String("K".to_owned()));
            (key, Token::new(TokenValue::String("v".to_owned())))
        })
        .collect();
    Token::new(TokenValue::Mapping(pairs))
}

fn expression_items(count: u64) -> Token {
    let items = (0..count)
        .map(|_| Token::new(TokenValue::Expression("null".to_owned())))
        .collect();
    Token::new(TokenValue::Sequence(items))
}

fn check_most(name: &str, method: &str, build: fn(u64) -> Token) {
    let body = recorded_context();
    let contexts = contexts_of(&body);
    let most = recorded_most(name);
    assert!(passes(&contexts, method, &build(most)), "{name} at {most}");
    assert!(
        !passes(&contexts, method, &build(most + 1)),
        "{name} past {most}"
    );
}

#[test]
fn expression_pairs_pass_up_to_the_recorded_most() {
    check_most("env-expression-pairs", "env", expression_pairs);
}

#[test]
fn repeated_keys_pass_only_once() {
    check_most("env-duplicate-pairs", "env", repeated_pairs);
}

#[test]
fn expression_items_pass_up_to_the_recorded_most() {
    check_most("if-expression-items", "if", expression_items);
}

#[test]
fn null_items_and_string_pairs_pass_up_to_the_recorded_most() {
    check_most("if-null-items", "if", null_items);
    check_most("env-pairs", "env", string_pairs);
}

/// The recorded literal case with its value replaced.
fn literal_case(value: &str) -> Token {
    let text = json!({
        "type": 2,
        "map": [{ "key": { "type": 0, "lit": "A" }, "value": { "type": 0, "lit": value } }]
    });
    read_token(&text.to_string()).unwrap().unwrap()
}

#[test]
fn a_text_outside_the_basic_plane_is_charged_by_its_utf16_length() {
    let body = recorded_context();
    let contexts = contexts_of(&body);
    let results = named_rows();
    let least = result_row(&results, "max-env-literal")["leastMax"]
        .as_i64()
        .unwrap();
    // Three UTF-16 units, as the recorded value "xyz", in two characters.
    let token = literal_case("\u{1F600}x");
    let at = Run::plain("env")
        .with_bytes(least)
        .outcome(&contexts, Some(&token));
    assert_eq!(at, Outcome::Value(json!([["A", "\u{1F600}x"]])));
    let below = Run::plain("env")
        .with_bytes(least - 1)
        .outcome(&contexts, Some(&token));
    assert!(!matches!(below, Outcome::Value(_)));
}

#[test]
fn a_context_key_held_twice_fails_its_first_lookup_and_not_the_next() {
    let body = context_body(
        r#"{"t":2,"d":[{"k":"github","v":{"t":2,"d":[{"k":"k","v":"first"},{"k":"K","v":"second"},{"k":"z","v":"last"}]}}]}"#,
    );
    let contexts = contexts_of(&body);
    let token = read_token(
        r#"{"type":2,"map":[{"key":"A","value":{"type":3,"expr":"github.k","file":1,"line":4,"col":10}}]}"#,
    )
    .unwrap()
    .unwrap();
    let first = Run::plain("env").outcome(&contexts, Some(&token));
    assert_eq!(
        first,
        Outcome::Invalid(vec![format!(
            "{WORKFLOW_FILE} (Line: 4, Col: 10): An item with the same key has already been added. Key: K"
        )])
    );
    let next = Run::plain("env").outcome(&contexts, Some(&token));
    assert_eq!(next, Outcome::Value(json!([["A", "first"]])));
    let past = read_token(r#"{"type":2,"map":[{"key":"A","value":{"type":3,"expr":"github.z"}}]}"#)
        .unwrap()
        .unwrap();
    let after = Run::plain("env").outcome(&contexts, Some(&past));
    assert_eq!(after, Outcome::Value(json!([["A", ""]])));
}

#[test]
fn a_context_name_given_twice_keeps_the_later_value() {
    let early =
        context_body(r#"{"t":2,"d":[{"k":"github","v":{"t":2,"d":[{"k":"a","v":"early"}]}}]}"#);
    let late =
        context_body(r#"{"t":2,"d":[{"k":"GITHUB","v":{"t":2,"d":[{"k":"a","v":"late"}]}}]}"#);
    let contexts = Contexts::new(
        early
            .context_data
            .iter()
            .chain(late.context_data.iter())
            .map(|(name, value)| (name.as_str(), value.as_ref())),
    );
    let token =
        read_token(r#"{"type":2,"map":[{"key":"A","value":{"type":3,"expr":"github.a"}}]}"#)
            .unwrap()
            .unwrap();
    let got = Run::plain("env").outcome(&contexts, Some(&token));
    assert_eq!(got, Outcome::Value(json!([["A", "late"]])));
}

#[test]
fn job_outputs_evaluates_steps_preserves_first_key_casing_and_refuses_bad_shapes() {
    let body = context_body(
        r#"{"t":2,"d":[{"k":"steps","v":{"t":2,"d":[{"k":"build","v":{"t":2,"d":[{"k":"outputs","v":{"t":2,"d":[{"k":"ver","v":"1.2.3"}]}}]}}]}}]}"#,
    );
    let contexts = contexts_of(&body);
    let empty_got = Run::plain("outputs").outcome(&contexts, None);
    assert_eq!(empty_got, Outcome::Value(json!([])));

    let Ok(Some(token)) = read_token(
        r#"{"type":2,"map":[{"key":"Version","value":{"type":3,"expr":"steps.build.outputs.ver"}},{"key":"StatusFn","value":{"type":3,"expr":"success()"}}]}"#,
    ) else {
        panic!("invalid token");
    };
    let mut run = Run::plain("outputs");
    run.functions = Functions::Job;
    let got = run.outcome(&contexts, Some(&token));
    assert_eq!(
        got,
        Outcome::Value(json!([["Version", "1.2.3"], ["StatusFn", ""]]))
    );

    let Ok(Some(bad_shape)) = read_token(r#""scalar-not-mapping""#) else {
        panic!("invalid bad_shape token");
    };
    let refused = run.outcome(&contexts, Some(&bad_shape));
    assert!(matches!(refused, Outcome::Invalid(_)), "{refused:?}");

    let Ok(Some(empty_key)) = read_token(r#"{"type":2,"map":[{"key":"","value":"x"}]}"#) else {
        panic!("invalid empty_key token");
    };
    let refused_empty = run.outcome(&contexts, Some(&empty_key));
    assert!(
        matches!(refused_empty, Outcome::Invalid(_)),
        "{refused_empty:?}"
    );
}

#[test]
fn from_json_expands_into_template_sequences_mappings_and_reports_parse_errors() {
    let body = recorded_context();
    let contexts = contexts_of(&body);

    let Ok(Some(mapping_token)) =
        read_token(r#"{"type":3,"expr":"fromJSON('{\"A\":\"1\",\"B\":\"2\"}')"}"#)
    else {
        panic!("invalid mapping token");
    };
    assert_eq!(
        Run::plain("env").outcome(&contexts, Some(&mapping_token)),
        Outcome::Value(json!([["A", "1"], ["B", "2"]]))
    );

    let Ok(Some(seq_token)) = read_token(r#"{"type":3,"expr":"fromJSON('[1, 2]')"}"#) else {
        panic!("invalid sequence token");
    };
    assert_eq!(
        Run::plain("if").outcome(&contexts, Some(&seq_token)),
        Outcome::Value(json!(true))
    );

    let Ok(Some(empty_token)) = read_token(r#"{"type":3,"expr":"fromJSON('')"}"#) else {
        panic!("invalid empty token");
    };
    assert!(matches!(
        Run::plain("name").outcome(&contexts, Some(&empty_token)),
        Outcome::Invalid(_)
    ));
}

#[test]
fn from_json_empty_string_fails_across_step_and_job_evaluations() {
    let body = recorded_context();
    let contexts = contexts_of(&body);
    let Ok(Some(token)) = read_token(r#"{"type":3,"expr":"fromJson('')"}"#) else {
        panic!("invalid token");
    };
    let Outcome::Invalid(errors) = Run::plain("name").outcome(&contexts, Some(&token)) else {
        panic!("expected Invalid error for fromJson('')");
    };
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("JsonReader"));

    let mut job_run = Run::plain("name");
    job_run.functions = Functions::Job;
    assert!(matches!(
        job_run.outcome(&contexts, Some(&token)),
        Outcome::Invalid(_)
    ));
}

#[test]
fn template_methods_evaluate_built_in_expressions_consistently() {
    let body = recorded_context();
    let contexts = contexts_of(&body);
    let cases = [
        (
            "continue",
            r#"{"type":3,"expr":"contains('ab', 'a')"}"#,
            json!(true),
        ),
        (
            "env",
            r#"{"type":2,"map":[{"key":"FOO","value":"bar"},{"key":"CASE","value":{"type":3,"expr":"case(github.event.pairs.Z, 'yes', 'no')"}}]}"#,
            json!([["FOO", "bar"], ["CASE", "yes"]]),
        ),
        (
            "if",
            r#"{"type":3,"expr":"fromJSON('{\"ok\": true}').ok && !cancelled()"}"#,
            json!(true),
        ),
        (
            "with",
            r#"{"type":2,"map":[{"key":"input1","value":{"type":3,"expr":"join(github.event.arr, '|')"}}]}"#,
            json!([["input1", "x|1"]]),
        ),
        (
            "name",
            r#"{"type":3,"expr":"format('Run {0}', github.event_name)"}"#,
            json!("Run push"),
        ),
        (
            "defaults",
            r#"{"type":2,"map":[{"key":"shell","value":{"type":3,"expr":"startsWith(runner.os, 'lin') && 'bash' || 'sh'"}}]}"#,
            json!([["shell", "bash"]]),
        ),
    ];
    for (method, raw, want) in cases {
        let Ok(Some(token)) = read_token(raw) else {
            panic!("invalid token for {method}");
        };
        assert_eq!(
            Run::plain(method).outcome(&contexts, Some(&token)),
            Outcome::Value(want),
            "{method}"
        );
    }
}

#[test]
fn all_eleven_contexts_work_together_in_templates_and_expressions() {
    let raw_ctx = json!({
        "t": 2,
        "d": [
            {"k": "github", "v": {"t": 2, "d": [
                {"k": "event_name", "v": "push"},
                {"k": "workspace", "v": env!("CARGO_MANIFEST_DIR")}
            ]}},
            {"k": "env", "v": {"t": 2, "d": [{"k": "MODE", "v": "fast"}]}},
            {"k": "vars", "v": {"t": 2, "d": [{"k": "REGION", "v": "eu-west"}]}},
            {"k": "secrets", "v": {"t": 2, "d": [{"k": "API_KEY", "v": "sec-123"}]}},
            {"k": "job", "v": {"t": 2, "d": [{"k": "status", "v": "success"}]}},
            {"k": "steps", "v": {"t": 2, "d": [{"k": "build", "v": {"t": 2, "d": [
                {"k": "outputs", "v": {"t": 2, "d": [{"k": "tag", "v": "v1.0"}]}}
            ]}}]}},
            {"k": "runner", "v": {"t": 2, "d": [{"k": "os", "v": "Linux"}]}},
            {"k": "matrix", "v": {"t": 2, "d": [{"k": "targets", "v": {"t": 1, "a": ["x64", "arm64"]}}]}},
            {"k": "strategy", "v": {"t": 2, "d": [{"k": "fail-fast", "v": true}]}},
            {"k": "needs", "v": {"t": 2, "d": [{"k": "prep", "v": {"t": 2, "d": [
                {"k": "outputs", "v": {"t": 2, "d": [{"k": "sha", "v": "deadbeef"}]}}
            ]}}]}},
            {"k": "inputs", "v": {"t": 2, "d": [{"k": "deploy", "v": "prod"}]}}
        ]
    });
    let body = context_body(&raw_ctx.to_string());
    let contexts = contexts_of(&body);
    let token_json = r#"{"type":2,"map":[{"key":"SUMMARY","value":{"type":3,"expr":"format('{0}/{1}/{2}/{3}/{4}/{5}/{6}/{7}/{8}/{9}/{10}', github.event_name, env.MODE, vars.REGION, secrets.API_KEY, job.status, steps.build.outputs.tag, runner.os, join(matrix.targets, ','), strategy['fail-fast'], needs.prep.outputs.sha, case(endsWith(inputs.deploy, 'od'), 'P', 'O'))"}},{"key":"HASH_PRESENT","value":{"type":3,"expr":"hashFiles('Cargo.toml') != '' && toJSON(fromJSON('{\"k\":1}')).contains == null"}}]}"#;
    let Ok(Some(token)) = read_token(token_json) else {
        panic!("invalid 11-context token");
    };
    let got = Run::plain("env").outcome(&contexts, Some(&token));
    assert_eq!(
        got,
        Outcome::Value(json!([
            [
                "SUMMARY",
                "push/fast/eu-west/sec-123/success/v1.0/Linux/x64,arm64/true/deadbeef/P"
            ],
            ["HASH_PRESENT", "true"]
        ]))
    );
}

fn parse_token(raw: &str) -> Option<Token> {
    let Ok(tok) = read_token(raw) else {
        panic!("invalid token JSON: {raw}");
    };
    tok
}

#[test]
fn step_timeout_evaluates_numbers_expressions_and_rejects_invalid_values() {
    let body = recorded_context();
    let contexts = contexts_of(&body);
    let templates = Templates::new(&[], &contexts, Functions::Step);
    assert_eq!(templates.step_timeout(None), Ok(0));
    assert_eq!(templates.step_timeout(parse_token("null").as_ref()), Ok(0));
    assert_eq!(templates.step_timeout(parse_token("5").as_ref()), Ok(5));
    assert_eq!(templates.step_timeout(parse_token("1.9").as_ref()), Ok(1));
    assert_eq!(templates.step_timeout(parse_token("-2").as_ref()), Ok(-2));
    assert_eq!(
        templates.step_timeout(parse_token(r#"{"type":3,"expr":"fromJSON('3')"}"#).as_ref()),
        Ok(3)
    );

    for bad in [
        r#""five""#,
        "true",
        r#"{"type":3,"expr":"'not-a-number'"}"#,
        r#"{"type":3,"expr":"NaN"}"#,
        r#"{"type":3,"expr":"1e20"}"#,
    ] {
        let tok = parse_token(bad);
        assert!(templates.step_timeout(tok.as_ref()).is_err(), "{bad}");
    }
}
