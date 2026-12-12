use serde_json::{Value, json};

use super::*;

/// The recorded job messages of the capture workflows.
const RECORDED: [(&str, &str); 9] = [
    (
        "action",
        include_str!("../../../tests/fixtures/protocol/official/post-acquirejob-200-action.json"),
    ),
    (
        "basic",
        include_str!("../../../tests/fixtures/protocol/official/post-acquirejob-200-basic.json"),
    ),
    (
        "consumer",
        include_str!("../../../tests/fixtures/protocol/official/post-acquirejob-200-consumer.json"),
    ),
    (
        "container",
        include_str!(
            "../../../tests/fixtures/protocol/official/post-acquirejob-200-container.json"
        ),
    ),
    (
        "long",
        include_str!("../../../tests/fixtures/protocol/official/post-acquirejob-200-long.json"),
    ),
    (
        "producer",
        include_str!("../../../tests/fixtures/protocol/official/post-acquirejob-200-producer.json"),
    ),
    (
        "pull-request",
        include_str!(
            "../../../tests/fixtures/protocol/official/post-acquirejob-200-pull-request.json"
        ),
    ),
    (
        "secrets",
        include_str!("../../../tests/fixtures/protocol/official/post-acquirejob-200-secrets.json"),
    ),
    (
        "services",
        include_str!("../../../tests/fixtures/protocol/official/post-acquirejob-200-services.json"),
    ),
];

/// A value planted in a job message; no error or `Debug` text may hold it.
const PLANTED: &str = "planted-secret-value";

const STEP_ID: &str = "8f4e3a52-1c7d-4b6e-9a01-2b3c4d5e6f70";

fn recorded(name: &str) -> Value {
    let (_, text) = RECORDED.iter().find(|(known, _)| *known == name).unwrap();
    let exchange: Value = serde_json::from_str(text).unwrap();
    exchange["response"]["body"].clone()
}

fn read(message: &Value) -> Result<JobBody, JobMessageError> {
    parse(&message.to_string())
}

/// A `run:` step as the job message carries it.
fn script_step() -> Value {
    json!({
        "type": "action",
        "id": STEP_ID,
        "condition": "success()",
        "reference": { "type": "script" },
    })
}

/// A message with one step whose `inputs` is `inputs`.
fn with_inputs(inputs: &Value) -> Value {
    let mut step = script_step();
    step["inputs"] = inputs.clone();
    json!({ "steps": [step] })
}

fn inputs_of(message: &Value) -> Result<Option<Token>, JobMessageError> {
    read(message).map(|body| body.steps[0].inputs.clone())
}

/// A token without a position.
fn bare(value: TokenValue) -> Token {
    Token::new(value)
}

fn text_token(text: &str) -> Token {
    bare(TokenValue::String(text.to_owned()))
}

/// A token at `file`, `line` and `col`.
fn placed(value: TokenValue, file: i32, line: i32, col: i32) -> Token {
    Token {
        value,
        position: Position {
            file: Some(file),
            line: Some(line),
            col: Some(col),
        },
    }
}

/// A message whose `contextData` has the single member `value`.
fn context_of(value: &Value) -> Result<Option<ContextData>, JobMessageError> {
    let message = json!({ "steps": [script_step()], "contextData": { "value": value } });
    read(&message).map(|body| body.context_data[0].1.clone())
}

fn refusal(message: &Value) -> JobMessageError {
    read(message).expect_err("the message must be refused")
}

#[test]
fn every_recorded_job_message_is_read() {
    for (name, _) in RECORDED {
        let message = recorded(name);
        let body = read(&message).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(body.steps.len(), message["steps"].as_array().unwrap().len());
    }
}

#[test]
fn the_basic_steps_carry_the_recorded_conditions_and_context_names() {
    // The server writes the `if` of each step and the context name, as in
    // the recorded basic job.
    let body = read(&recorded("basic")).unwrap();
    let conditions: Vec<&str> = body
        .steps
        .iter()
        .map(|step| step.condition.as_str())
        .collect();
    let mut expected = vec!["success()"; 7];
    expected.push("success() && (false)");
    assert_eq!(conditions, expected);
    let names: Vec<&str> = body
        .steps
        .iter()
        .filter_map(|s| s.context_name.as_deref())
        .collect();
    let expected = [
        "__run", "__run_2", "__run_3", "files", "__run_4", "__run_5", "__run_6", "__run_7",
    ];
    assert_eq!(names, expected);
    assert!(
        body.steps
            .iter()
            .all(|step| step.reference == StepReference::Script)
    );
}

#[test]
fn the_inputs_of_a_run_step_are_a_mapping_of_literal_keys() {
    // The third basic step has `working-directory`; the recorded inputs map
    // `{Key, Value}` pairs with the keys `script` and `workingDirectory`.
    let body = read(&recorded("basic")).unwrap();
    let Some(TokenValue::Mapping(pairs)) = body.steps[2].inputs.as_ref().map(|t| &t.value) else {
        panic!("expected a mapping, found {:?}", body.steps[2].inputs);
    };
    let keys: Vec<&TokenValue> = pairs.iter().map(|(key, _)| &key.value).collect();
    let expected = [
        TokenValue::String("script".to_owned()),
        TokenValue::String("workingDirectory".to_owned()),
    ];
    assert_eq!(keys, expected.iter().collect::<Vec<_>>());
    // `continue-on-error: true` arrives as a boolean token (type 5).
    let continue_on_error = body.steps[6].continue_on_error.as_ref().map(|t| &t.value);
    assert_eq!(continue_on_error, Some(&TokenValue::Boolean(true)));
}

#[test]
fn every_recorded_secret_variable_and_mask_hint_is_a_secret() {
    let message = recorded("secrets");
    let body = read(&message).unwrap();
    let secret_names: Vec<&String> = message["variables"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, value)| value["isSecret"] == json!(true))
        .map(|(name, _)| name)
        .collect();
    assert_ne!(secret_names, Vec::<&String>::new());
    for name in secret_names {
        assert!(
            matches!(body.variable(name), Some(VariableValue::Secret(_))),
            "{name}"
        );
    }
    // The recorded mask hints are written as `"type": "regex"`.
    assert_eq!(body.mask.len(), message["mask"].as_array().unwrap().len());
    assert!(
        body.mask
            .iter()
            .all(|hint| matches!(hint, MaskHint::Regex(_)))
    );
}

#[test]
fn a_variable_is_found_without_case_and_a_secret_is_never_printed() {
    let message = json!({
        "steps": [script_step()],
        "variables": {
            "Planted": { "value": PLANTED, "isSecret": true },
            "plain": { "value": "visible" },
        },
        "mask": [{ "type": "regex", "value": PLANTED }],
        "resources": { "endpoints": [{
            "name": "Other",
            "authorization": { "scheme": "OAuth", "parameters": { "AccessToken": PLANTED } },
            "data": { "ResultsServiceUrl": "https://results.example.com/", "Missing": null },
        }] },
    });
    let body = read(&message).unwrap();
    // Variable names compare without case.
    let Some(VariableValue::Secret(secret)) = body.variable("PLANTED") else {
        panic!("the planted variable is not a secret");
    };
    assert_eq!(secret.expose(), PLANTED);
    assert_eq!(
        body.variable("PLAIN"),
        Some(&VariableValue::Plain("visible".to_owned()))
    );
    assert_eq!(body.endpoints[0].parameters[0].1.expose(), PLANTED);
    let data = &body.endpoints[0].data;
    assert_eq!(
        data,
        &[(
            "ResultsServiceUrl".to_owned(),
            "https://results.example.com/".to_owned()
        )]
    );
    assert!(!format!("{body:?}").contains(PLANTED));
}

#[test]
fn a_token_written_as_a_bare_json_value_is_a_literal() {
    // String, boolean, number and null tokens are read as literals.
    let cases = [
        (json!("text"), text_token("text")),
        (json!(true), bare(TokenValue::Boolean(true))),
        (json!(3), bare(TokenValue::Number(3.0))),
        (json!(2.5), bare(TokenValue::Number(2.5))),
    ];
    for (value, expected) in cases {
        assert_eq!(inputs_of(&with_inputs(&value)).unwrap(), Some(expected));
    }
    // A null member is no token at all.
    assert_eq!(inputs_of(&with_inputs(&Value::Null)).unwrap(), None);
}

// A typed number member of -0.0 (`num`, `n`) reads as zero; a bare -0.0
// token or context value keeps its sign.
#[test]
fn a_negative_zero_number_member_is_read_as_zero() {
    let message = with_inputs(&json!({ "type": 6, "num": -0.0 }));
    let Some(Token {
        value: TokenValue::Number(number),
        ..
    }) = inputs_of(&message).unwrap()
    else {
        panic!("not a number token");
    };
    assert_eq!(number.to_bits(), 0.0_f64.to_bits());
    let Some(ContextData::Number(number)) = context_of(&json!({ "t": 4, "n": -0.0 })).unwrap()
    else {
        panic!("not a context number");
    };
    assert_eq!(number.to_bits(), 0.0_f64.to_bits());
}

#[test]
fn a_bare_negative_zero_keeps_its_sign() {
    let Some(Token {
        value: TokenValue::Number(number),
        ..
    }) = inputs_of(&with_inputs(&json!(-0.0))).unwrap()
    else {
        panic!("not a number token");
    };
    assert_eq!(number.to_bits(), (-0.0_f64).to_bits());
    let Some(ContextData::Number(number)) = context_of(&json!(-0.0)).unwrap() else {
        panic!("not a context number");
    };
    assert_eq!(number.to_bits(), (-0.0_f64).to_bits());
}

#[test]
fn every_token_type_is_read() {
    // Token types: string 0, sequence 1, mapping 2, basic expression 3,
    // insert expression 4, boolean 5, number 6, null 7; members `lit`, `seq`,
    // `map`, `expr`, `bool`, `num`; no `type` is a string.
    let cases = [
        (json!({ "lit": "a" }), text_token("a")),
        (json!({ "type": 0, "lit": "a" }), text_token("a")),
        (
            json!({ "type": 1, "seq": ["a", { "type": 5, "bool": false }] }),
            bare(TokenValue::Sequence(vec![
                text_token("a"),
                bare(TokenValue::Boolean(false)),
            ])),
        ),
        (json!({ "type": 2 }), bare(TokenValue::Mapping(Vec::new()))),
        (
            json!({ "type": 3, "expr": "github.sha" }),
            bare(TokenValue::Expression("github.sha".to_owned())),
        ),
        (json!({ "type": 4 }), bare(TokenValue::Insert)),
        (
            json!({ "type": 5, "bool": true }),
            bare(TokenValue::Boolean(true)),
        ),
        (
            json!({ "TYPE": 6, "Num": 1.5 }),
            bare(TokenValue::Number(1.5)),
        ),
        (
            json!({ "type": 7, "file": 1, "line": 2, "col": 3 }),
            placed(TokenValue::Null, 1, 2, 3),
        ),
    ];
    for (value, expected) in cases {
        assert_eq!(
            inputs_of(&with_inputs(&value)).unwrap(),
            Some(expected),
            "{value}"
        );
    }
}

#[test]
fn a_value_member_left_out_is_its_default() {
    // `lit`, `expr`, `bool`, `num`, `s`, `b` and `n` are left out when they
    // hold their default: an empty text, false or 0. A value starts from its
    // default before its members are read.
    let tokens = [
        (json!({ "type": 0 }), text_token("")),
        (
            json!({ "type": 3 }),
            bare(TokenValue::Expression(String::new())),
        ),
        (
            json!({ "type": 5, "file": 1, "line": 9, "col": 4 }),
            placed(TokenValue::Boolean(false), 1, 9, 4),
        ),
        (json!({ "type": 6 }), bare(TokenValue::Number(0.0))),
        // A null string is kept; its text is empty.
        (json!({ "type": 0, "lit": null }), text_token("")),
        (
            json!({ "type": 3, "expr": null }),
            bare(TokenValue::Expression(String::new())),
        ),
    ];
    for (value, expected) in tokens {
        assert_eq!(
            inputs_of(&with_inputs(&value)).unwrap(),
            Some(expected),
            "{value}"
        );
    }
    let values = [
        (json!({ "t": 0 }), ContextData::String(String::new())),
        (json!({ "t": 3 }), ContextData::Boolean(false)),
        (json!({ "t": 4 }), ContextData::Number(0.0)),
    ];
    for (value, expected) in values {
        assert_eq!(context_of(&value).unwrap(), Some(expected), "{value}");
    }
}

#[test]
fn a_null_boolean_or_number_value_is_refused() {
    // A null value of each of these boolean and number members is refused.
    let tokens = [
        (json!({ "type": 5, "bool": null }), ".bool"),
        (json!({ "type": 6, "num": null }), ".num"),
    ];
    for (value, member) in tokens {
        let error = inputs_of(&with_inputs(&value)).unwrap_err();
        assert!(error.path.ends_with(member), "{value}: {error}");
    }
    for value in [json!({ "t": 3, "b": null }), json!({ "t": 4, "n": null })] {
        assert!(context_of(&value).is_err(), "{value}");
    }
}

#[test]
fn a_token_of_an_unknown_or_unreadable_type_is_refused() {
    // Only an integer `type` is read; anything else is refused.
    let cases = [
        json!({ "type": 8 }),
        json!({ "type": -1 }),
        json!({ "type": "2" }),
        json!({ "type": 2.5 }),
        json!({ "type": 3, "expr": 1 }),
        json!({ "type": 5, "bool": "false" }),
        json!([1, 2]),
    ];
    for value in cases {
        let error = refusal(&with_inputs(&value));
        assert!(
            error.path.starts_with("steps[0].inputs"),
            "{value}: {error}"
        );
    }
}

#[test]
fn a_mapping_key_must_be_a_scalar() {
    // A mapping key is a scalar token.
    let key = json!({ "type": 1, "seq": [] });
    let value = json!({ "type": 2, "map": [{ "Key": key, "Value": "v" }] });
    let error = refusal(&with_inputs(&value));
    assert_eq!(error.path, "steps[0].inputs.map[0].key");
    let value = json!({ "type": 2, "map": [{ "Key": "k" }] });
    assert_eq!(
        refusal(&with_inputs(&value)).path,
        "steps[0].inputs.map[0].value"
    );
}

#[test]
fn a_null_mapping_value_is_a_null_token() {
    // A bare JSON null is a null token wherever a token is read, a mapping
    // value included; only a missing value is refused.
    let value = json!({ "type": 2, "map": [{ "Key": "k", "Value": null }] });
    let body = read(&with_inputs(&value)).unwrap();
    let Some(TokenValue::Mapping(pairs)) = body.steps[0].inputs.as_ref().map(|t| &t.value) else {
        panic!("expected a mapping, found {:?}", body.steps[0].inputs);
    };
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].1.value, TokenValue::Null);
}

#[test]
fn a_null_mapping_key_is_a_null_token() {
    let value = json!({ "type": 2, "map": [{ "Key": null, "Value": "v" }] });
    let body = read(&with_inputs(&value)).unwrap();
    let Some(TokenValue::Mapping(pairs)) = body.steps[0].inputs.as_ref().map(|t| &t.value) else {
        panic!("expected a mapping, found {:?}", body.steps[0].inputs);
    };
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].0.value, TokenValue::Null);
    assert_eq!(pairs[0].1.value, TokenValue::String("v".to_owned()));
}

#[test]
fn a_missing_mapping_key_is_refused() {
    let value = json!({ "type": 2, "map": [{ "Value": "v" }] });
    let error = read(&with_inputs(&value)).unwrap_err();
    assert!(error.path.ends_with("map[0].key"), "{error}");
    assert!(error.reason.contains("missing"), "{error}");
}

#[test]
fn every_context_data_type_is_read() {
    // Bare values are literals; `t` is string 0, array 1, dictionary 2,
    // boolean 3, number 4, case-sensitive dictionary 5, with the members `s`, `a`, `d` (`k`, `v`),
    // `b` and `n`; no `t` is a string.
    let text = |s: &str| Some(ContextData::String(s.to_owned()));
    let cases = [
        (json!("a"), text("a")),
        (json!(false), Some(ContextData::Boolean(false))),
        (json!(7), Some(ContextData::Number(7.0))),
        (json!(null), None),
        (json!({ "s": "a" }), text("a")),
        (
            json!({ "t": 1, "a": ["x", null] }),
            Some(ContextData::Array(vec![text("x"), None])),
        ),
        (json!({ "t": 1 }), Some(ContextData::Array(Vec::new()))),
        (
            json!({ "t": 2, "d": [{ "k": "a", "v": "x" }, { "k": "b" }] }),
            Some(ContextData::Dictionary(vec![
                ("a".to_owned(), text("x")),
                ("b".to_owned(), None),
            ])),
        ),
        // The pair list is kept as sent; the lookup without case is built
        // only at the first lookup.
        (
            json!({ "t": 2, "d": [{ "k": "a", "v": 1 }, { "k": "A", "v": 2 }] }),
            Some(ContextData::Dictionary(vec![
                ("a".to_owned(), Some(ContextData::Number(1.0))),
                ("A".to_owned(), Some(ContextData::Number(2.0))),
            ])),
        ),
        (
            json!({ "t": 3, "b": true }),
            Some(ContextData::Boolean(true)),
        ),
        (json!({ "T": 4, "N": 0.5 }), Some(ContextData::Number(0.5))),
        (
            json!({ "t": 5, "d": [{ "k": "a", "v": 1 }, { "k": "A", "v": 2 }] }),
            Some(ContextData::CaseSensitiveDictionary(vec![
                ("a".to_owned(), Some(ContextData::Number(1.0))),
                ("A".to_owned(), Some(ContextData::Number(2.0))),
            ])),
        ),
    ];
    for (value, expected) in cases {
        assert_eq!(context_of(&value).unwrap(), expected, "{value}");
    }
}

#[test]
fn a_context_value_that_cannot_be_read_is_refused() {
    // An unknown `t` leaves the value unread; a pair needs its key.
    let cases = [
        json!({ "t": 6 }),
        json!({ "t": "2" }),
        json!({ "t": 4, "n": "1" }),
        json!({ "t": 2, "d": [{ "v": 1 }] }),
        json!(["bare"]),
    ];
    for value in cases {
        let error = context_of(&value).expect_err("the context value must be refused");
        assert!(
            error.path.starts_with("contextData.value"),
            "{value}: {error}"
        );
    }
}

#[test]
fn a_message_without_steps_is_refused() {
    for message in [json!({}), json!({ "steps": null }), json!({ "steps": [] })] {
        assert_eq!(refusal(&message).path, "steps", "{message}");
    }
    assert_eq!(refusal(&json!({ "steps": {} })).path, "steps");
}

#[test]
fn a_step_that_is_not_an_action_step_is_refused() {
    // Step types: action 4 and background step control 5, as an integer or
    // a name in any case; a null step is no step.
    let mut background = script_step();
    background["type"] = json!("BackgroundStepControl");
    let mut unknown = script_step();
    unknown["type"] = json!(6);
    let mut missing = script_step();
    missing.as_object_mut().unwrap().remove("type");
    for step in [background, unknown, missing] {
        assert_eq!(refusal(&json!({ "steps": [step] })).path, "steps[0].type");
    }
    assert_eq!(refusal(&json!({ "steps": [null] })).path, "steps[0]");
    let mut numbered = script_step();
    numbered["type"] = json!(4);
    assert!(read(&json!({ "steps": [numbered] })).is_ok());
}

#[test]
fn a_step_without_its_id_condition_or_reference_is_refused() {
    for member in ["id", "condition", "reference"] {
        let mut step = script_step();
        step.as_object_mut().unwrap().remove(member);
        assert_eq!(
            refusal(&json!({ "steps": [step] })).path,
            format!("steps[0].{member}")
        );
    }
    for id in [
        json!("00000000-0000-0000-0000-000000000000"),
        json!("not-a-guid"),
        json!(1),
    ] {
        let mut step = script_step();
        step["id"] = id;
        assert_eq!(refusal(&json!({ "steps": [step] })).path, "steps[0].id");
    }
}

#[test]
fn every_reference_type_is_read_and_an_unknown_one_is_refused() {
    // Reference types: repository 1, container registry 2, script 3, as an
    // integer or a name in any case.
    let cases = [
        (json!({ "type": 3 }), StepReference::Script),
        (json!({ "Type": "SCRIPT" }), StepReference::Script),
        (
            json!({ "type": "containerRegistry", "image": "docker://alpine" }),
            StepReference::ContainerRegistry {
                image: Some("docker://alpine".to_owned()),
            },
        ),
        (
            json!({ "type": 1, "name": "actions/checkout", "ref": "v4", "repositoryType": "GitHub" }),
            StepReference::Repository {
                name: Some("actions/checkout".to_owned()),
                git_ref: Some("v4".to_owned()),
                repository_type: Some("GitHub".to_owned()),
                path: None,
            },
        ),
    ];
    for (reference, expected) in cases {
        let mut step = script_step();
        step["reference"] = reference;
        assert_eq!(
            read(&json!({ "steps": [step] })).unwrap().steps[0].reference,
            expected
        );
    }
    for reference in [
        json!({ "type": 4 }),
        json!({ "type": "script2" }),
        json!({}),
    ] {
        let mut step = script_step();
        step["reference"] = reference;
        assert_eq!(
            refusal(&json!({ "steps": [step] })).path,
            "steps[0].reference.type"
        );
    }
}

#[test]
fn a_name_written_twice_is_refused() {
    let steps = json!([script_step()]);
    let text = format!(r#"{{"steps": {steps}, "Steps": {steps}}}"#);
    assert_eq!(parse(&text).unwrap_err().path, "$");
    let text = format!(
        r#"{{"steps": {steps}, "variables": {{"a": {{"value": "1"}}, "A": {{"value": "2"}}}}}}"#
    );
    assert_eq!(parse(&text).unwrap_err().path, "variables");
}

#[test]
fn input_nested_too_deep_is_refused() {
    // serde_json stops at 128 levels; the reader refuses the message
    // instead of running out of stack.
    let deep = format!("{}{}", "[".repeat(10_000), "]".repeat(10_000));
    let text = format!(r#"{{"steps": [], "jobOutputs": {deep}}}"#);
    let error = parse(&text).unwrap_err();
    assert_eq!(error.path, "$");
    assert!(error.reason.starts_with("not JSON"), "{error}");
}

#[test]
fn text_that_is_not_a_json_object_is_refused() {
    for text in ["", "[]", "null", "{\"steps\": [", "{\"steps\": 1e400}"] {
        assert_eq!(parse(text).unwrap_err().path, "$", "{text}");
    }
}

#[test]
fn an_error_never_quotes_a_value() {
    let mut step = script_step();
    step["condition"] = json!({ "x": PLANTED });
    let cases = [
        json!({ "steps": [script_step()], "mask": [{ "type": "other", "value": PLANTED }] }),
        json!({ "steps": [script_step()], "variables": { "a": { "value": PLANTED, "isSecret": "yes" } } }),
        json!({ "steps": [step] }),
        with_inputs(&json!({ "type": 9, "lit": PLANTED })),
        with_inputs(&json!({ "type": 0, "lit": "a", "col": PLANTED })),
    ];
    for message in cases {
        let error = refusal(&message);
        assert!(!error.to_string().contains(PLANTED), "{error}");
        assert!(!format!("{error:?}").contains(PLANTED), "{error:?}");
    }
}

/// The token cases and their recorded results, line for line
/// (`tools/expr-probe`, `tokens` mode).
const TOKEN_CASES: &str = include_str!("../../../tests/fixtures/expressions/tokens.tsv");
const TOKEN_RESULTS: &str =
    include_str!("../../../tests/fixtures/expressions/tokens-results.jsonl");

/// Rows that write one member name twice: this reader refuses the name.
const NAME_TWICE: [&str; 2] = [
    r#"{"type":0,"lit":"a","line":1,"line":2}"#,
    r#"{"type":0,"lit":"a","LINE":1,"line":2}"#,
];

fn has_position_member(json: &str) -> bool {
    let lower = json.to_ascii_lowercase();
    ["\"file\":", "\"line\":", "\"col\":"]
        .iter()
        .any(|member| lower.contains(member))
}

/// The inputs of a one-step message whose `inputs` is the raw text `json`,
/// so the text reaches the reader as written (no `Value` round trip).
fn inputs_text(json: &str) -> Result<Option<Token>, JobMessageError> {
    let message = format!(
        r#"{{"steps":[{{"type":"action","id":"{STEP_ID}","condition":"success()","reference":{{"type":"script"}},"inputs":{json}}}]}}"#
    );
    parse(&message).map(|body| body.steps[0].inputs.clone())
}

fn recorded_int(result: &Value, name: &str) -> Option<i32> {
    result[name]
        .as_i64()
        .map(|number| i32::try_from(number).unwrap())
}

fn check_position_row(json: &str, result: &Value) {
    let read = inputs_text(json);
    if NAME_TWICE.contains(&json) {
        let error = read.expect_err(json);
        assert!(error.reason.contains("appears twice"), "{json}: {error}");
        return;
    }
    if result.get("error").is_some() {
        let error = read.expect_err(json);
        assert!(error.path.starts_with("steps[0].inputs"), "{json}: {error}");
        return;
    }
    let token = read
        .unwrap_or_else(|error| panic!("{json}: {error}"))
        .unwrap();
    let expected = Position {
        file: recorded_int(result, "file"),
        line: recorded_int(result, "line"),
        col: recorded_int(result, "col"),
    };
    assert_eq!(token.position, expected, "{json}");
}

#[test]
fn a_token_position_is_read_as_recorded() {
    assert_eq!(TOKEN_CASES.lines().count(), TOKEN_RESULTS.lines().count());
    let mut checked = 0;
    for (case, result) in TOKEN_CASES.lines().zip(TOKEN_RESULTS.lines()) {
        let (kind, json) = case.split_once('\t').unwrap();
        let result: Value = serde_json::from_str(result).unwrap();
        assert_eq!(result["json"], json, "the results follow the cases");
        if kind == "template" && has_position_member(json) {
            check_position_row(json, &result);
            checked += 1;
        }
    }
    assert_eq!(checked, 85);
}

#[test]
fn nul_characters_may_follow_only_the_trailing_white_space() {
    // After the digits come white space, then only NUL characters to the
    // end; a NUL alone has no digit.
    let accepted = inputs_text(r#"{"type":0,"lit":"a","line":"7 \u0000"}"#)
        .unwrap()
        .unwrap();
    assert_eq!(accepted.position.line, Some(7));
    let error = inputs_text(r#"{"type":0,"lit":"a","line":"\u0000"}"#).unwrap_err();
    assert_eq!(error.path, "steps[0].inputs.line");
}

#[test]
fn a_position_string_longer_than_any_integer_is_refused() {
    // A value out of the 32-bit range is refused; the recorded "2147483648"
    // row stops at the range, these stop the digit count.
    for digits in ["99999999999999999999999", "-18446744073709551616"] {
        let json = format!(r#"{{"type":0,"lit":"a","line":"{digits}"}}"#);
        let error = inputs_text(&json).expect_err(&json);
        assert_eq!(error.path, "steps[0].inputs.line", "{json}");
    }
}

#[test]
fn actions_dependencies_are_read_and_non_strings_refused() {
    let valid = json!({
        "steps": [script_step()],
        "actionsDependencies": ["actions/checkout@v4", "actions/setup-node@v4"],
    });
    let Ok(body) = read(&valid) else {
        panic!("expected valid actionsDependencies");
    };
    assert_eq!(
        body.actions_dependencies,
        vec![
            "actions/checkout@v4".to_owned(),
            "actions/setup-node@v4".to_owned()
        ]
    );

    let invalid = json!({
        "steps": [script_step()],
        "actionsDependencies": [123],
    });
    let err = refusal(&invalid);
    assert_eq!(err.path, "actionsDependencies[0]");
}

#[test]
fn recorded_services_acquire_carries_job_and_service_containers() {
    let Ok(parsed) = read(&recorded("services")) else {
        panic!("expected valid recorded services acquirejob message");
    };
    assert!(parsed.job_container.is_some());
    assert!(parsed.service_containers.is_some());
}
