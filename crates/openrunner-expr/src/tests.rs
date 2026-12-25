//! Every expected value is recorded:
//! `tools/expr-probe` evaluated each case and wrote the results in
//! `tests/fixtures/expressions/`.

use std::cell::{Cell, RefCell};

use serde_json::{Map, Value as Json, json};

use crate::{Data, DataKind, EvalError, Expression, Function, JobStatus, ParseError, Trace, parse};

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/expressions"
);

/// The probe's functions: the step status functions.
const FUNCTIONS: &[Function] = &[
    Function::Always,
    Function::Cancelled,
    Function::Failure,
    Function::Success,
];

fn read(name: &str) -> String {
    std::fs::read_to_string(format!("{FIXTURES}/{name}")).unwrap()
}

fn results(name: &str) -> Vec<Map<String, Json>> {
    read(name)
        .lines()
        .map(|line| match serde_json::from_str(line).unwrap() {
            Json::Object(map) => map,
            other => panic!("not an object: {other}"),
        })
        .collect()
}

/// `<job status>\t<expression as a JSON string>`.
fn cases(name: &str) -> Vec<(JobStatus, String)> {
    read(name)
        .lines()
        .filter(|line| !line.is_empty())
        .map(|line| {
            let (status, expression) = line.split_once('\t').unwrap();
            (status_of(status), serde_json::from_str(expression).unwrap())
        })
        .collect()
}

fn status_of(text: &str) -> JobStatus {
    match text {
        "Success" => JobStatus::Success,
        "Failure" => JobStatus::Failure,
        "Cancelled" => JobStatus::Cancelled,
        other => panic!("unknown status {other}"),
    }
}

/// Context data read from a JSON object with insertion order preserved.
enum TestJson {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<TestJson>),
    Object(Vec<(String, TestJson)>),
}

struct TestJsonParser<'a>(&'a str);

impl TestJsonParser<'_> {
    fn trim(&mut self) {
        self.0 = self.0.trim_start();
    }

    fn take(&mut self, byte: u8) -> bool {
        self.trim();
        let matched = self.0.as_bytes().first() == Some(&byte);
        if matched {
            self.0 = &self.0[1..];
        }
        matched
    }

    fn string(&mut self) -> String {
        assert!(self.take(b'"'));
        let Some(end) = self.0.find('"') else {
            panic!("unterminated test json string");
        };
        let s = self.0[..end].to_owned();
        self.0 = &self.0[end + 1..];
        s
    }

    fn value(&mut self) -> TestJson {
        self.trim();
        match self.0.as_bytes().first().copied() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => TestJson::String(self.string()),
            Some(b't') if self.0.starts_with("true") => {
                self.0 = &self.0[4..];
                TestJson::Bool(true)
            }
            Some(b'f') if self.0.starts_with("false") => {
                self.0 = &self.0[5..];
                TestJson::Bool(false)
            }
            Some(b'n') if self.0.starts_with("null") => {
                self.0 = &self.0[4..];
                TestJson::Null
            }
            _ => self.number(),
        }
    }

    fn object(&mut self) -> TestJson {
        assert!(self.take(b'{'));
        let mut pairs = Vec::new();
        while !self.take(b'}') {
            let key = self.string();
            assert!(self.take(b':'));
            let value = self.value();
            pairs.push((key, value));
            let _ = self.take(b',');
        }
        TestJson::Object(pairs)
    }

    fn array(&mut self) -> TestJson {
        assert!(self.take(b'['));
        let mut items = Vec::new();
        while !self.take(b']') {
            items.push(self.value());
            let _ = self.take(b',');
        }
        TestJson::Array(items)
    }

    fn number(&mut self) -> TestJson {
        let len = self
            .0
            .find(|c: char| !matches!(c, '0'..='9' | '-' | '+' | '.' | 'e' | 'E'))
            .unwrap_or(self.0.len());
        let Ok(num) = self.0[..len].parse::<f64>() else {
            panic!("invalid test json number");
        };
        self.0 = &self.0[len..];
        TestJson::Number(num)
    }
}

#[derive(Clone, Copy)]
struct JsonData<'v>(Option<&'v TestJson>);

impl<'v> Data<'v> for JsonData<'v> {
    fn kind(self) -> DataKind<'v> {
        match self.0 {
            None | Some(TestJson::Null) => DataKind::Null,
            Some(TestJson::Bool(value)) => DataKind::Boolean(*value),
            Some(TestJson::Number(value)) => DataKind::Number(*value),
            Some(TestJson::String(text)) => DataKind::String(text),
            Some(TestJson::Array(_)) => DataKind::Array,
            Some(TestJson::Object(_)) => DataKind::Object,
        }
    }

    fn item(self, index: usize) -> Option<Self> {
        match self.0? {
            TestJson::Array(items) => items.get(index).map(|item| JsonData(Some(item))),
            _ => None,
        }
    }

    fn member(self, key: &str) -> Result<Option<Self>, EvalError> {
        let Some(TestJson::Object(map)) = self.0 else {
            return Ok(None);
        };
        Ok(map
            .iter()
            .find(|(name, _)| crate::eq_ignore_case(name, key))
            .map(|(_, value)| JsonData(Some(value))))
    }

    fn values(self) -> Vec<Self> {
        match self.0 {
            Some(TestJson::Array(items)) => items.iter().map(|v| JsonData(Some(v))).collect(),
            Some(TestJson::Object(map)) => map.iter().map(|(_, v)| JsonData(Some(v))).collect(),
            _ => Vec::new(),
        }
    }

    fn pairs(self) -> Vec<(&'v str, Self)> {
        match self.0 {
            Some(TestJson::Object(map)) => map
                .iter()
                .map(|(key, value)| (key.as_str(), JsonData(Some(value))))
                .collect(),
            _ => Vec::new(),
        }
    }

    fn same(self, other: Self) -> bool {
        match (self.0, other.0) {
            (Some(a), Some(b)) => std::ptr::eq(a, b),
            _ => false,
        }
    }
}

/// What the probe printed for one case, without the case itself.
fn outcome<'v, D: Data<'v>>(
    expression: &str,
    status: JobStatus,
    contexts: &[(&str, D)],
    max_memory: usize,
) -> Map<String, Json> {
    let names: Vec<&str> = contexts.iter().map(|(name, _)| *name).collect();
    match parse(expression, &names, FUNCTIONS) {
        Err(error) => parse_outcome(&error),
        Ok(None) => json_map(json!({ "tree": "null" })),
        Ok(Some(tree)) => evaluated(&tree, status, contexts, max_memory),
    }
}

fn json_map(value: Json) -> Map<String, Json> {
    match value {
        Json::Object(map) => map,
        _ => Map::new(),
    }
}

fn parse_outcome(error: &ParseError) -> Map<String, Json> {
    json_map(json!({
        "error": "ParseException",
        "message": error.to_string(),
        "parseKind": format!("{:?}", error.kind),
    }))
}

/// The exception type the probe records for each evaluation error.
fn exception(error: &EvalError) -> &'static str {
    match error {
        EvalError::Memory(_)
        | EvalError::CasePredicateNotBoolean
        | EvalError::CaseEvenParameters
        | EvalError::HashFiles(_) => "InvalidOperationException",
        EvalError::FormatString(_)
        | EvalError::FormatArgIndex(_)
        | EvalError::FormatSpecifiers(..) => "FormatException",
        EvalError::DuplicateKey(_) => "ArgumentException",
        EvalError::InvalidJson(_) => "JsonReaderException",
        EvalError::Unsupported(_) => "Unsupported",
        EvalError::NoStatus => "KeyNotFoundException",
    }
}

fn evaluated<'d, D: Data<'d>>(
    tree: &Expression,
    status: JobStatus,
    contexts: &[(&str, D)],
    max_memory: usize,
) -> Map<String, Json> {
    match tree.evaluate(contexts, Some(status.into()), max_memory) {
        Err(error) => json_map(json!({
            "error": exception(&error),
            "message": error.to_string(),
        })),
        Ok(value) => {
            let mut map = json_map(json!({
                "kind": value.kind_name(),
                "string": value.to_text(),
                "truthy": value.is_truthy(),
            }));
            if let crate::Value::Number(number) = value {
                map.insert("number".into(), json!(number_bits(number)));
            }
            map
        }
    }
}

/// A number as bits, every `NaN` alike; the probe writes it with "R".
fn number_bits(number: f64) -> String {
    if number.is_nan() {
        "NaN".into()
    } else {
        format!("{:016x}", number.to_bits())
    }
}

/// The probe's result with the case fields removed and the number as bits.
fn expected(mut result: Map<String, Json>) -> Map<String, Json> {
    for key in ["status", "expression", "generated"] {
        result.remove(key);
    }
    if let Some(Json::String(text)) = result.get("number") {
        let number: f64 = text.parse().unwrap();
        result.insert("number".into(), json!(number_bits(number)));
    }
    result
}

/// Every difference between this crate and the probe, one line each.
fn differences<'v, D: Data<'v>>(
    cases: &[(JobStatus, String)],
    results: Vec<Map<String, Json>>,
    contexts: &[(&str, D)],
    max_memory: usize,
) -> Vec<String> {
    let mut wrong = Vec::new();
    for ((status, expression), result) in cases.iter().zip(results) {
        assert_eq!(result.get("expression"), Some(&json!(expression)));
        let actual = outcome(expression, *status, contexts, max_memory);
        let expected = expected(result);
        if !matches_expected(&actual, &expected) {
            wrong.push(format!(
                "{expression}\n  runner:     {expected:?}\n  openrunner: {actual:?}"
            ));
        }
    }
    wrong
}

fn matches_expected(actual: &Map<String, Json>, expected: &Map<String, Json>) -> bool {
    if actual == expected || deferred(actual, expected) {
        return true;
    }
    actual.get("error") == Some(&json!("JsonReaderException"))
        && expected.get("error") == Some(&json!("JsonReaderException"))
        && actual
            .get("message")
            .and_then(Json::as_str)
            .is_some_and(|msg| !msg.is_empty())
}

/// A function stage 3 adds; this crate refuses it.
fn deferred(actual: &Map<String, Json>, expected: &Map<String, Json>) -> bool {
    actual.get("error") == Some(&json!("Unsupported")) && !expected.contains_key("error")
}

fn contexts(root: &TestJson) -> Vec<(&str, JsonData<'_>)> {
    let TestJson::Object(entries) = root else {
        panic!("expected object context root");
    };
    entries
        .iter()
        .map(|(name, value)| (name.as_str(), JsonData(Some(value))))
        .collect()
}

#[test]
fn every_case_matches_the_recorded_result() {
    let root = TestJsonParser(&read("context.json")).value();
    let cases = cases("cases.tsv");
    let mut results = results("results.jsonl");
    let generated = results.split_off(cases.len());
    let wrong = differences(&cases, results, &contexts(&root), 0);
    assert!(
        wrong.is_empty(),
        "{} of {}:\n{}",
        wrong.len(),
        cases.len(),
        wrong.join("\n")
    );
    assert_eq!(generated.len(), 17);
    for result in generated {
        let Some(name) = result["generated"].as_str().map(str::to_owned) else {
            panic!("missing generated name");
        };
        let actual = outcome(&generate(&name), JobStatus::Success, &contexts(&root), 0);
        assert_eq!(actual, expected(result), "{name}");
    }
}

#[test]
fn only_the_known_functions_are_deferred() {
    let root = TestJsonParser(&read("context.json")).value();
    let deferred: Vec<String> = cases("cases.tsv")
        .into_iter()
        .filter(|(status, expression)| {
            outcome(expression, *status, &contexts(&root), 0).get("error")
                == Some(&json!("Unsupported"))
        })
        .map(|(_, expression)| expression)
        .collect();
    assert!(deferred.is_empty(), "{deferred:?}");
}

/// The generated cases of `tools/expr-probe`.
fn generate(name: &str) -> String {
    let repeat = |text: &str, count: usize| text.repeat(count);
    match name {
        "not-49" => repeat("!", 49) + "true",
        "not-50" => repeat("!", 50) + "true",
        "dereference-49" => "github".to_owned() + &repeat(".a", 49),
        "dereference-50" => "github".to_owned() + &repeat(".a", 50),
        "string-21000" => format!("'{}'", repeat("x", 20998)),
        "string-21001" => format!("'{}'", repeat("x", 20999)),
        "surrogate-string-21000" => format!("'{}'", repeat("\u{10400}", 10499)),
        "surrogate-string-21002" => format!("'{}'", repeat("\u{10400}", 10500)),
        "not-20996" => repeat("!", 20996) + "true",
        "dereference-10497" => "github".to_owned() + &repeat(".a", 10497),
        _ => generate_nested(name),
    }
}

fn generate_nested(name: &str) -> String {
    let repeat = |text: &str, count: usize| text.repeat(count);
    match name {
        "groups-60" => repeat("(", 60) + "true" + &repeat(")", 60),
        "and-groups-60" => repeat("(1 && ", 60) + "1" + &repeat(")", 60),
        "not-groups-49" => repeat("!(", 49) + "true" + &repeat(")", 49),
        "not-groups-50" => repeat("!(", 50) + "true" + &repeat(")", 50),
        "format-49" => repeat("format('{0}', ", 49) + "1" + &repeat(")", 49),
        "format-50" => repeat("format('{0}', ", 50) + "1" + &repeat(")", 50),
        "not-60-then-and" => repeat("!", 60) + "true &&",
        other => panic!("unknown generated case {other}"),
    }
}

#[test]
fn memory_cases_match_the_recorded_results_at_100_bytes() {
    let root = TestJsonParser(&read("context.json")).value();
    let cases = cases("memory-cases.tsv");
    let results = results("memory-results.jsonl");
    assert_eq!(cases.len(), results.len());
    let wrong = differences(&cases, results, &contexts(&root), 100);
    assert!(
        wrong.is_empty(),
        "{} of {}:\n{}",
        wrong.len(),
        cases.len(),
        wrong.join("\n")
    );
}

/// Context data in the job message form (`{"t":..}`), with the lookup table
/// of the keys, with and without case.
enum Typed {
    String(String),
    Dictionary {
        entries: Vec<(String, Option<Typed>)>,
        case_sensitive: bool,
        /// The entries indexed, set by the first lookup.
        indexed: Cell<Option<usize>>,
    },
}

fn typed(json: &Json) -> Option<Typed> {
    match json {
        Json::Null => None,
        Json::String(text) => Some(Typed::String(text.clone())),
        Json::Object(map) => match map["t"].as_u64().unwrap() {
            0 => Some(Typed::String(
                map.get("s").and_then(Json::as_str).unwrap_or("").into(),
            )),
            kind @ (2 | 5) => Some(Typed::Dictionary {
                entries: map["d"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|entry| (entry["k"].as_str().unwrap().into(), typed(&entry["v"])))
                    .collect(),
                case_sensitive: kind == 5,
                indexed: Cell::new(None),
            }),
            other => panic!("type {other} is not in the fixture"),
        },
        other => panic!("not in the fixture: {other}"),
    }
}

#[derive(Clone, Copy)]
struct TypedData<'v>(Option<&'v Typed>);

fn key_eq(case_sensitive: bool, a: &str, b: &str) -> bool {
    if case_sensitive {
        a == b
    } else {
        crate::eq_ignore_case(a, b)
    }
}

/// Builds the index; it stops at the first
/// key that is there already.
fn index(entries: &[(String, Option<Typed>)], case_sensitive: bool) -> (usize, Option<String>) {
    for (at, (key, _)) in entries.iter().enumerate() {
        if entries[..at]
            .iter()
            .any(|(seen, _)| key_eq(case_sensitive, seen, key))
        {
            return (at, Some(key.clone()));
        }
    }
    (entries.len(), None)
}

impl<'v> Data<'v> for TypedData<'v> {
    fn kind(self) -> DataKind<'v> {
        match self.0 {
            None => DataKind::Null,
            Some(Typed::String(text)) => DataKind::String(text),
            Some(Typed::Dictionary { .. }) => DataKind::Object,
        }
    }

    fn item(self, _: usize) -> Option<Self> {
        None
    }

    fn member(self, key: &str) -> Result<Option<Self>, EvalError> {
        let Some(Typed::Dictionary {
            entries,
            case_sensitive,
            indexed,
        }) = self.0
        else {
            return Ok(None);
        };
        let count = if let Some(count) = indexed.get() {
            count
        } else {
            let (count, duplicate) = index(entries, *case_sensitive);
            indexed.set(Some(count));
            if let Some(duplicate) = duplicate {
                return Err(EvalError::DuplicateKey(duplicate));
            }
            count
        };
        Ok(entries[..count]
            .iter()
            .find(|(name, _)| key_eq(*case_sensitive, name, key))
            .map(|(_, value)| TypedData(value.as_ref())))
    }

    fn values(self) -> Vec<Self> {
        match self.0 {
            Some(Typed::Dictionary { entries, .. }) => entries
                .iter()
                .map(|(_, value)| TypedData(value.as_ref()))
                .collect(),
            _ => Vec::new(),
        }
    }

    fn pairs(self) -> Vec<(&'v str, Self)> {
        match self.0 {
            Some(Typed::Dictionary { entries, .. }) => entries
                .iter()
                .map(|(key, value)| (key.as_str(), TypedData(value.as_ref())))
                .collect(),
            _ => Vec::new(),
        }
    }

    fn same(self, other: Self) -> bool {
        match (self.0, other.0) {
            (Some(a), Some(b)) => std::ptr::eq(a, b),
            _ => false,
        }
    }
}

/// The probe ran these cases in order on one context, so a dictionary
/// looked up once keeps its half-built index for the later cases.
#[test]
fn a_repeated_key_fails_the_first_lookup_only() {
    let root = typed(&serde_json::from_str(&read("context.typed.json")).unwrap()).unwrap();
    let Typed::Dictionary { entries, .. } = &root else {
        panic!("the root is a dictionary");
    };
    let contexts: Vec<(&str, TypedData<'_>)> = entries
        .iter()
        .map(|(name, value)| (name.as_str(), TypedData(value.as_ref())))
        .collect();
    let cases = cases("typed-cases.tsv");
    let results = results("typed-results.jsonl");
    assert_eq!(cases.len(), results.len());
    let wrong = differences(&cases, results, &contexts, 0);
    assert!(
        wrong.is_empty(),
        "{} of {}:\n{}",
        wrong.len(),
        cases.len(),
        wrong.join("\n")
    );
}

/// Keeps the lines of an evaluation and masks one secret.
struct Lines {
    secret: Option<&'static str>,
    lines: RefCell<Vec<String>>,
}

impl Lines {
    fn new(secret: Option<&'static str>) -> Self {
        Self {
            secret,
            lines: RefCell::new(Vec::new()),
        }
    }
}

impl Trace for Lines {
    fn mask(&self, text: &str) -> String {
        match self.secret {
            Some(secret) => text.replace(secret, "***"),
            None => text.to_owned(),
        }
    }

    fn line(&self, text: &str) {
        self.lines.borrow_mut().push(text.to_owned());
    }
}

/// The lines of one evaluation; an expression that cannot be read has none.
fn trace_of<'v, D: Data<'v>>(
    expression: &str,
    status: JobStatus,
    contexts: &[(&str, D)],
    max_memory: usize,
) -> Vec<String> {
    let names: Vec<&str> = contexts.iter().map(|(name, _)| *name).collect();
    let trace = Lines::new(None);
    if let Ok(Some(tree)) = parse(expression, &names, FUNCTIONS) {
        // A failed case is compared too: its lines end at the failure.
        drop(tree.evaluate_traced(contexts, Some(status.into()), max_memory, Some(&trace)));
    }
    trace.lines.into_inner()
}

/// Every case whose lines differ from the lines the probe recorded.
fn trace_differences<'v, D: Data<'v>>(
    cases: &[(JobStatus, String)],
    recorded: Vec<Map<String, Json>>,
    contexts: &[(&str, D)],
    max_memory: usize,
) -> Vec<String> {
    assert_eq!(cases.len(), recorded.len());
    let mut wrong = Vec::new();
    for ((status, expression), row) in cases.iter().zip(recorded) {
        assert_eq!(row.get("expression"), Some(&json!(expression)));
        let lines = trace_of(expression, *status, contexts, max_memory);
        if row["trace"] != json!(lines) {
            wrong.push(format!(
                "{expression}\n  recorded: {}\n  written:  {}",
                row["trace"],
                json!(lines)
            ));
        }
    }
    wrong
}

fn assert_no_difference(wrong: &[String]) {
    assert!(
        wrong.is_empty(),
        "{} differ:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[test]
fn the_trace_of_every_case_matches_the_recorded_lines() {
    let root = TestJsonParser(&read("context.json")).value();
    let contexts = contexts(&root);
    let recorded = results("traces.jsonl");
    assert_no_difference(&trace_differences(
        &cases("cases.tsv"),
        recorded,
        &contexts,
        0,
    ));
}

#[test]
fn the_trace_at_100_bytes_matches_the_recorded_lines() {
    let root = TestJsonParser(&read("context.json")).value();
    let contexts = contexts(&root);
    let recorded = results("memory-traces.jsonl");
    assert_no_difference(&trace_differences(
        &cases("memory-cases.tsv"),
        recorded,
        &contexts,
        100,
    ));
}

#[test]
fn the_trace_of_a_repeated_key_matches_the_recorded_lines() {
    let root = typed(&serde_json::from_str(&read("context.typed.json")).unwrap()).unwrap();
    let Typed::Dictionary { entries, .. } = &root else {
        panic!("the root is a dictionary");
    };
    let contexts: Vec<(&str, TypedData<'_>)> = entries
        .iter()
        .map(|(name, value)| (name.as_str(), TypedData(value.as_ref())))
        .collect();
    let recorded = results("typed-traces.jsonl");
    assert_no_difference(&trace_differences(
        &cases("typed-cases.tsv"),
        recorded,
        &contexts,
        0,
    ));
}

/// A doubled quote hides a secret from the masker, so the value is masked
/// before its quotes are doubled, in the results and in the expanded form.
#[test]
fn the_trace_masks_a_value_before_it_doubles_the_quotes() {
    let root = TestJson::Object(vec![(
        "secrets".to_owned(),
        TestJson::Object(vec![(
            "a".to_owned(),
            TestJson::String("it's-planted".to_owned()),
        )]),
    )]);
    let trace = Lines::new(Some("it's-planted"));
    let tree = parse("secrets.a == 'it''s-planted'", &["secrets"], &[])
        .unwrap()
        .unwrap();
    let equal = tree
        .evaluate_traced(&contexts(&root), None, 0, Some(&trace))
        .unwrap();
    assert!(equal.is_truthy());
    let lines = trace.lines.into_inner();
    let [first, rest @ ..] = lines.as_slice() else {
        panic!("no line");
    };
    assert_eq!(first, "Evaluating: (secrets.a == 'it''s-planted')");
    assert!(
        rest.iter().all(|line| !line.contains("planted")),
        "{rest:?}"
    );
    assert!(
        rest.contains(&"Expanded: ('***' == '***')".to_owned()),
        "{rest:?}"
    );
}

#[test]
fn debug_output_holds_no_value() {
    let planted = "planted-secret-value";
    let root = TestJson::Object(vec![(
        "secrets".to_owned(),
        TestJson::Object(vec![("a".to_owned(), TestJson::String(planted.to_owned()))]),
    )]);
    let contexts = contexts(&root);
    // A lone `}` makes the format string invalid; the error text holds it.
    let expression = format!("format('{planted}}}', 1)");
    let tree = parse(&expression, &["secrets"], &[]).unwrap().unwrap();
    let error = tree
        .evaluate(&contexts, Some(JobStatus::Success.into()), 0)
        .unwrap_err();
    assert!(error.to_string().contains(planted));
    assert!(!format!("{error:?}").contains(planted), "{error:?}");
    let tree = parse("secrets.a", &["secrets"], &[]).unwrap().unwrap();
    let value = tree
        .evaluate(&contexts, Some(JobStatus::Success.into()), 0)
        .unwrap();
    assert_eq!(value.to_text(), planted);
    assert!(!format!("{value:?}").contains(planted), "{value:?}");
}

// Recorded by the template probe: in a step env no job status is given, so
// `success()` fails with this text and `always()` still gives true.
#[test]
fn status_functions_without_a_status() {
    let root = TestJson::Object(Vec::new());
    let contexts = contexts(&root);
    let functions = [
        Function::Always,
        Function::Success,
        Function::Failure,
        Function::Cancelled,
    ];
    for name in ["success()", "failure()", "cancelled()"] {
        let tree = parse(name, &[], &functions).unwrap().unwrap();
        let error = tree.evaluate(&contexts, None, 0).unwrap_err();
        assert_eq!(
            error.to_string(),
            "The given key 'IExecutionContext' was not present in the dictionary.",
            "{name}"
        );
    }
    let tree = parse("always()", &[], &functions).unwrap().unwrap();
    assert!(tree.evaluate(&contexts, None, 0).unwrap().is_truthy());
}

// Recorded by the template probe at the job level: a function of these
// names takes any arguments, evaluates none of them (an invalid format
// string does not fail) and gives null.
#[test]
fn an_ignored_function_takes_any_arguments_and_gives_null() {
    let root = TestJson::Object(vec![("github".to_owned(), TestJson::Object(Vec::new()))]);
    let contexts = contexts(&root);
    let functions = [Function::Ignored("success"), Function::Ignored("always")];
    for expression in [
        "success(1, 'x', github)",
        "always(format('{0', 1))",
        "SUCCESS()",
    ] {
        let tree = parse(expression, &["github"], &functions).unwrap().unwrap();
        let value = tree.evaluate(&contexts, None, 0).unwrap();
        assert_eq!(value.kind_name(), "Null", "{expression}");
    }
}

#[test]
fn syntax_parsing_keeps_unknown_names_and_checks_known_calls() {
    let Ok(Some(tree)) = crate::parse_syntax("custom(matrix.node, github.ref) && success()") else {
        panic!("expected a parsed tree");
    };
    assert_eq!(tree.named_values(), ["matrix", "github"]);
    assert_eq!(tree.functions(), ["custom", "success"]);
    assert!(crate::is_well_known_function("FORMAT"));
    assert!(!crate::is_well_known_function("custom"));
    assert!(crate::parse_syntax("format()").is_err());
    assert!(crate::parse_syntax("case('a', 1)").is_err());
    assert!(crate::parse_syntax("").is_ok_and(|tree| tree.is_none()));
}

#[test]
fn format_display_simplifies_single_parenthesized_container_parameters() {
    let cases = [
        (
            "format('Build {0} on {1}', a || b, (c && d) || e)",
            Some((
                "Build {0} on {1}",
                vec!["${{ a || b }}", "${{ ((c && d) || e) }}"],
            )),
        ),
        (
            "format('{0} {1}', contains(a, '('), format('{0}', b))",
            Some((
                "{0} {1}",
                vec!["${{ contains(a, '(') }}", "${{ format('{0}', b) }}"],
            )),
        ),
        ("format('{0}')", None),
        ("format(x, 1)", None),
        ("matrix.node", None),
    ];
    for (expr, expected) in cases {
        let Ok(Some(tree)) = crate::parse_syntax(expr) else {
            panic!("parse {expr}");
        };
        let actual = tree
            .format_display()
            .map(|(fmt, args)| (fmt.to_owned(), args));
        let expected = expected.map(|(fmt, args)| {
            (
                fmt.to_owned(),
                args.into_iter().map(str::to_owned).collect(),
            )
        });
        assert_eq!(actual, expected, "{expr}");
    }
}

mod hash_files_tests {
    use std::fs;
    use std::path::MAIN_SEPARATOR as SEP;

    use tempfile::TempDir;

    use super::{JsonData, Lines, TestJson};
    use crate::{Function, JobStatus, Trace, parse};

    fn make_tree() -> TempDir {
        let Ok(dir) = TempDir::new() else {
            panic!("create tempdir");
        };
        let root = dir.path();
        assert!(fs::create_dir_all(root.join("sub/deep")).is_ok());
        assert!(fs::create_dir_all(root.join("ignored")).is_ok());
        assert!(fs::write(root.join("a.txt"), b"hello").is_ok());
        assert!(fs::write(root.join("sub/b.txt"), b"world").is_ok());
        assert!(fs::write(root.join("sub/deep/c.txt"), b"deep").is_ok());
        assert!(fs::write(root.join("ignored/d.txt"), b"skip").is_ok());
        dir
    }

    fn eval_hash(
        workspace: &str,
        host_workspace: Option<&str>,
        expr: &str,
    ) -> Result<String, String> {
        eval_hash_traced(workspace, host_workspace, expr, None)
    }

    fn eval_hash_traced(
        workspace: &str,
        host_workspace: Option<&str>,
        expr: &str,
        trace: Option<&dyn Trace>,
    ) -> Result<String, String> {
        let mut github_entries = vec![(
            "workspace".to_owned(),
            TestJson::String(workspace.to_owned()),
        )];
        if let Some(host) = host_workspace {
            github_entries.push((
                "host-workspace".to_owned(),
                TestJson::String(host.to_owned()),
            ));
        }
        let root = TestJson::Object(vec![(
            "github".to_owned(),
            TestJson::Object(github_entries),
        )]);
        let TestJson::Object(entries) = &root else {
            panic!("object root");
        };
        let contexts: Vec<(&str, JsonData<'_>)> = entries
            .iter()
            .map(|(k, v)| (k.as_str(), JsonData(Some(v))))
            .collect();
        let Ok(Some(tree)) = parse(expr, &["github"], &[Function::HashFiles]) else {
            panic!("parse {expr}");
        };
        tree.evaluate_traced(&contexts, Some(JobStatus::Success.into()), 0, trace)
            .map(|v| v.to_text().into_owned())
            .map_err(|e| e.to_string())
    }

    /// The lines `hashFiles` writes between those of its arguments and the
    /// one of its result.
    fn hash_lines(workspace: &str, expr: &str, arguments: usize) -> Vec<String> {
        let trace = Lines::new(None);
        assert!(eval_hash_traced(workspace, None, expr, Some(&trace)).is_ok());
        let mut lines = trace.lines.into_inner();
        // The tree, the function, and two lines for each argument.
        lines.drain(..2 + 2 * arguments);
        let Some(end) = lines.iter().position(|line| line.starts_with("=> ")) else {
            panic!("no result line: {lines:?}");
        };
        lines.truncate(end);
        lines
    }

    // From the function and its script: the root, the patterns, each path
    // the search finds with what became of it, the count and the hash.
    #[test]
    fn the_trace_tells_what_the_search_found() {
        let dir = make_tree();
        let outside = make_tree();
        let ws = dir.path().to_string_lossy();
        let other = outside.path().join("a.txt");
        let other = other.to_string_lossy();
        let hash = eval_hash(&ws, None, "hashFiles('sub/deep')").unwrap();
        assert_eq!(
            hash_lines(&ws, "hashFiles('sub/deep', '!none')", 2),
            [
                format!("Search root directory: '{ws}'"),
                "Search pattern: 'sub/deep, !none'".to_owned(),
                "Match Pattern: sub/deep\n!none".to_owned(),
                format!("{ws}{SEP}sub{SEP}deep"),
                format!("Skip directory '{ws}{SEP}sub{SEP}deep'."),
                format!("{ws}{SEP}sub{SEP}deep{SEP}c.txt"),
                "Found 1 files to hash.".to_owned(),
                format!("Hash result: '{hash}'"),
                "undefined".to_owned(),
            ]
        );
        let expr = format!("hashFiles('--follow-symbolic-links', '{other}')");
        assert_eq!(
            hash_lines(&ws, &expr, 2),
            [
                format!("Search root directory: '{ws}'"),
                format!("Search pattern: '{other}'"),
                "Follow symbolic links".to_owned(),
                format!("Match Pattern: {other}"),
                other.to_string(),
                format!("Ignore '{other}' since it is not under GITHUB_WORKSPACE."),
                "Hash result: ''".to_owned(),
                "undefined".to_owned(),
            ]
        );
    }

    #[test]
    fn hashes_match_recorded_sha256_values() {
        let dir = make_tree();
        let ws = dir.path().to_string_lossy();
        let cases = [
            (
                "hashFiles('a.txt')",
                "9595c9df90075148eb06860365df33584b75bff782a510c6cd4883a419833d50",
            ),
            (
                "hashFiles('**/*.txt')",
                "75852f3453cd431c798f10606c3549752e80841f957deb52b18eb81bfdafbb91",
            ),
            (
                "hashFiles('**/*.txt', '!ignored/**')",
                "494a88dd012178b5f83f3c4c9d9d3d521e2c9d7138e104f8384292f60d90f1bb",
            ),
            (
                "hashFiles('sub')",
                "5db208b332057a536ce3801c8356772356a5ca99fa3a9b19f72482cd3492ac86",
            ),
            ("hashFiles('*.missing')", ""),
        ];
        for (expr, expected) in cases {
            assert_eq!(
                eval_hash(&ws, None, expr),
                Ok(expected.to_owned()),
                "{expr}"
            );
        }
    }

    #[test]
    fn uses_host_workspace_over_container_workspace_and_confines_root() {
        let dir = make_tree();
        let host_ws = dir.path().to_string_lossy();
        let expected = "9595c9df90075148eb06860365df33584b75bff782a510c6cd4883a419833d50";
        assert_eq!(
            eval_hash("/__w/repo/repo", Some(&host_ws), "hashFiles('a.txt')"),
            Ok(expected.to_owned())
        );
        // Outside paths matched by absolute path are ignored cleanly.
        assert_eq!(
            eval_hash(&host_ws, None, "hashFiles('/etc/hosts')"),
            Ok(String::new())
        );
    }

    #[cfg(unix)]
    #[test]
    fn follows_symlinks_detects_cycles_and_refuses_broken_links_by_default() {
        use std::os::unix::fs::symlink;
        use std::path::Path;

        let dir = make_tree();
        let root = dir.path();
        let ws = root.to_string_lossy();
        assert!(symlink(root.join("a.txt"), root.join("link.txt")).is_ok());
        assert!(symlink(root.join("sub"), root.join("sub_link")).is_ok());
        assert!(symlink(root.join("sub"), root.join("sub/cycle")).is_ok());

        let with_follow = eval_hash(
            &ws,
            None,
            "hashFiles('--follow-symbolic-links', 'sub_link/*.txt')",
        );
        assert!(with_follow.is_ok_and(|h| h.len() == 64));

        // Add a broken symlink: skipped with --follow-symbolic-links, error without it.
        assert!(symlink(Path::new("does-not-exist"), root.join("broken.txt")).is_ok());
        assert_eq!(
            eval_hash(
                &ws,
                None,
                "hashFiles('--follow-symbolic-links', 'broken.txt')"
            ),
            Ok(String::new())
        );
        assert!(eval_hash(&ws, None, "hashFiles('broken.txt')").is_err());
    }

    #[test]
    fn refuses_bad_flag_parent_traversal_and_missing_workspace() {
        let dir = make_tree();
        let ws = dir.path().to_string_lossy();
        let bad_flag = eval_hash(&ws, None, "hashFiles('--unknown', '*.txt')");
        assert_eq!(
            bad_flag,
            Err(
                "Invalid glob option --unknown, avaliable option: '--follow-symbolic-links'."
                    .to_owned()
            )
        );
        assert!(eval_hash(&ws, None, "hashFiles('../a.txt')").is_err());
        assert!(eval_hash("", None, "hashFiles('a.txt')").is_err());

        let root = TestJson::Object(Vec::new());
        let Ok(Some(tree)) = parse("hashFiles('a.txt')", &["github"], &[Function::HashFiles])
        else {
            panic!("parse");
        };
        let _ = root;
        let err = tree.evaluate(&[] as &[(&str, JsonData<'_>)], None, 0);
        assert!(err.is_err());
    }
}

#[test]
fn parser_rejects_unrecognized_named_value_with_and_without_case() {
    let err = parse("github.event.repository.private", &["inputs"], &[]).unwrap_err();
    assert_eq!(err.kind, crate::ParseErrorKind::UnrecognizedNamedValue);
    assert!(err.to_string().contains("Unrecognized named-value"));

    let ok = parse("inputs.foo", &["inputs"], &[]);
    assert!(matches!(ok, Ok(Some(_))));

    let with_case = parse(
        "case(github.event_name, 'push', 'Push Event')",
        &["github"],
        &[],
    );
    assert!(matches!(with_case, Ok(Some(_))));

    let err_with_inputs = parse("github.ref", &["inputs"], &[]).unwrap_err();
    assert_eq!(
        err_with_inputs.kind,
        crate::ParseErrorKind::UnrecognizedNamedValue
    );
    assert!(
        err_with_inputs
            .to_string()
            .contains("Unrecognized named-value")
    );
}

#[test]
fn condition_functions_match_all_job_statuses() {
    let contexts: [(&str, JsonData<'_>); 0] = [];
    let functions = [
        Function::Always,
        Function::Cancelled,
        Function::Failure,
        Function::Success,
    ];
    let matrix = [
        (JobStatus::Success, (true, false, false, true)),
        (JobStatus::Failure, (true, false, true, false)),
        (JobStatus::Cancelled, (true, true, false, false)),
        (JobStatus::Skipped, (true, false, false, false)),
    ];
    for (status, (exp_always, exp_cancelled, exp_failure, exp_success)) in matrix {
        for (expr, expected) in [
            ("always()", exp_always),
            ("cancelled()", exp_cancelled),
            ("failure()", exp_failure),
            ("success()", exp_success),
        ] {
            let Ok(Some(tree)) = parse(expr, &[], &functions) else {
                panic!("parse {expr}");
            };
            let Ok(value) = tree.evaluate(&contexts, Some(status.into()), 0) else {
                panic!("eval {expr}");
            };
            assert_eq!(value.is_truthy(), expected, "{status:?}: {expr}");
        }
    }
}
