use serde_json::{Value, json};

use super::*;

/// The recorded job messages of the capture workflows.
const RECORDED: [(&str, &str); 8] = [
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

/// A `run:` step as `ActionStep` carries it.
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
    // The server writes the `if` of each step and the context name
    // (official/post-acquirejob-200-basic.json, from basic.yml).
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
    let Some(Token::Mapping(pairs)) = &body.steps[2].inputs else {
        panic!("expected a mapping, found {:?}", body.steps[2].inputs);
    };
    let keys: Vec<&Token> = pairs.iter().map(|(key, _)| key).collect();
    let expected = [
        Token::String("script".to_owned()),
        Token::String("workingDirectory".to_owned()),
    ];
    assert_eq!(keys, expected.iter().collect::<Vec<_>>());
    // `continue-on-error: true` arrives as a boolean token (type 5).
    assert_eq!(body.steps[6].continue_on_error, Some(Token::Boolean(true)));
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
    // Variables is an OrdinalIgnoreCase dictionary (AgentJobRequestMessage.cs:62).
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
    // TemplateTokenJsonConverter.ReadJson: string, boolean, number and null
    // tokens are read as literals.
    let cases = [
        (json!("text"), Token::String("text".to_owned())),
        (json!(true), Token::Boolean(true)),
        (json!(3), Token::Number(3.0)),
        (json!(2.5), Token::Number(2.5)),
    ];
    for (value, expected) in cases {
        assert_eq!(inputs_of(&with_inputs(&value)).unwrap(), Some(expected));
    }
    // A null member is no token at all.
    assert_eq!(inputs_of(&with_inputs(&Value::Null)).unwrap(), None);
}

#[test]
fn every_token_type_is_read() {
    // TokenType: String 0, Sequence 1, Mapping 2, BasicExpression 3,
    // InsertExpression 4, Boolean 5, Number 6, Null 7; members `lit`, `seq`,
    // `map`, `expr`, `bool`, `num`; no `type` is a string.
    let cases = [
        (json!({ "lit": "a" }), Token::String("a".to_owned())),
        (
            json!({ "type": 0, "lit": "a" }),
            Token::String("a".to_owned()),
        ),
        (
            json!({ "type": 1, "seq": ["a", { "type": 5, "bool": false }] }),
            Token::Sequence(vec![Token::String("a".to_owned()), Token::Boolean(false)]),
        ),
        (json!({ "type": 2 }), Token::Mapping(Vec::new())),
        (
            json!({ "type": 3, "expr": "github.sha" }),
            Token::Expression("github.sha".to_owned()),
        ),
        (json!({ "type": 4 }), Token::Insert),
        (json!({ "type": 5, "bool": true }), Token::Boolean(true)),
        (json!({ "TYPE": 6, "Num": 1.5 }), Token::Number(1.5)),
        (
            json!({ "type": 7, "file": 1, "line": 2, "col": 3 }),
            Token::Null,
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
    // `lit`, `expr`, `bool`, `num`, `s`, `b` and `n` carry
    // `EmitDefaultValue = false`: an empty text, false and 0 are not written.
    // ReadJson builds the value with its default before Populate.
    let tokens = [
        (json!({ "type": 0 }), Token::String(String::new())),
        (json!({ "type": 3 }), Token::Expression(String::new())),
        (
            json!({ "type": 5, "file": 1, "line": 9, "col": 4 }),
            Token::Boolean(false),
        ),
        (json!({ "type": 6 }), Token::Number(0.0)),
        // A null string is kept by Json.NET; its text is empty (measured
        // with the runner's JsonUtility and LiteralToken.ToString).
        (
            json!({ "type": 0, "lit": null }),
            Token::String(String::new()),
        ),
        (
            json!({ "type": 3, "expr": null }),
            Token::Expression(String::new()),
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
    // Measured with the runner's JsonUtility: Json.NET throws
    // "Error converting value {null} to type 'System.Boolean'" (or
    // 'System.Double') for each of these members.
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
    // Json.NET reads only an integer `type`; anything else leaves the value
    // unread, which this reader refuses.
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
    // MappingToken holds KeyValuePair<ScalarToken, TemplateToken>.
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
fn every_context_data_type_is_read() {
    // PipelineContextDataJsonConverter: bare values are literals; `t` is
    // String 0, Array 1, Dictionary 2, Boolean 3, Number 4,
    // CaseSensitiveDictionary 5, with the members `s`, `a`, `d` (`k`, `v`),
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
        // Json.NET fills the pair list as sent; DictionaryContextData builds
        // its case-blind lookup only at the first lookup (:71-83).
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
    // StepConverter: Action 4 and BackgroundStepControl 5, as an integer or a
    // name in any case; a null step is no step.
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
    // ActionStepDefinitionReferenceConverter: Repository 1,
    // ContainerRegistry 2, Script 3, as an integer or a name in any case.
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
    ];
    for message in cases {
        let error = refusal(&message);
        assert!(!error.to_string().contains(PLANTED), "{error}");
        assert!(!format!("{error:?}").contains(PLANTED), "{error:?}");
    }
}
