//! Validates and converts `action.yml` / `action.yaml` manifests.

use std::collections::HashSet;

use openrunner_expr::{Function, parse as parse_expr};
use openrunner_protocol::job_message::{Token, TokenValue};

use crate::context::fold;
use crate::node::literal_text;
use crate::yaml::{ManifestError, parse_yaml};

const ALL_STEP_CONTEXTS: &[&str] = &[
    "github", "inputs", "strategy", "matrix", "steps", "job", "runner", "env",
];
const INPUT_DEFAULT_CONTEXTS: &[&str] = &["github", "strategy", "matrix", "job", "runner"];
const OUTPUT_VALUE_CONTEXTS: &[&str] = &[
    "github", "strategy", "matrix", "steps", "inputs", "job", "runner", "env",
];
const INPUTS_ONLY: &[&str] = &["inputs"];
const HASH_FILES_ONLY: &[Function] = &[Function::HashFiles];
const STEP_IF_FUNCS: &[Function] = &[
    Function::Always,
    Function::Failure,
    Function::Cancelled,
    Function::Success,
    Function::HashFiles,
];

#[derive(Clone, Copy)]
struct ExprRule {
    contexts: &'static [&'static str],
    functions: &'static [Function],
    allow_insert: bool,
}

const NO_EXPR: ExprRule = ExprRule {
    contexts: &[],
    functions: &[],
    allow_insert: false,
};
const INPUT_DEFAULT_EXPR: ExprRule = ExprRule {
    contexts: INPUT_DEFAULT_CONTEXTS,
    functions: HASH_FILES_ONLY,
    allow_insert: false,
};
const CONTAINER_EXPR: ExprRule = ExprRule {
    contexts: INPUTS_ONLY,
    functions: &[],
    allow_insert: false,
};
const OUTPUT_EXPR: ExprRule = ExprRule {
    contexts: OUTPUT_VALUE_CONTEXTS,
    functions: &[],
    allow_insert: false,
};
const STEPS_EXPR: ExprRule = ExprRule {
    contexts: ALL_STEP_CONTEXTS,
    functions: HASH_FILES_ONLY,
    allow_insert: false,
};
const STEPS_IF_EXPR: ExprRule = ExprRule {
    contexts: ALL_STEP_CONTEXTS,
    functions: STEP_IF_FUNCS,
    allow_insert: false,
};
const MAP_EXPR: ExprRule = ExprRule {
    contexts: ALL_STEP_CONTEXTS,
    functions: HASH_FILES_ONLY,
    allow_insert: true,
};
const CONTAINER_MAP_EXPR: ExprRule = ExprRule {
    contexts: INPUTS_ONLY,
    functions: &[],
    allow_insert: true,
};

/// Metadata and default expression for a single declared action input.
#[derive(Clone, Debug, PartialEq)]
pub struct ActionInputDef {
    pub default: Option<Token>,
    pub deprecation_message: Option<String>,
    pub required: bool,
}

/// JavaScript runtime execution configuration (`runs.using: node*`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeRuns {
    pub using: String,
    pub main: String,
    pub pre: Option<String>,
    pub pre_if: String,
    pub post: Option<String>,
    pub post_if: String,
}

/// One step inside a `using: composite` action.
#[derive(Clone, Debug, PartialEq)]
pub struct CompositeStep {
    pub id: String,
    pub name: Option<Token>,
    pub if_condition: Token,
    pub env: Option<Token>,
    pub continue_on_error: Option<Token>,
    pub working_directory: Option<Token>,
    pub kind: CompositeStepKind,
}

/// Either a shell script step or a nested action step inside a composite action.
#[derive(Clone, Debug, PartialEq)]
pub enum CompositeStepKind {
    Run { run: Token, shell: Token },
    Uses { uses: String, with: Option<Token> },
}

/// Composite execution configuration (`runs.using: composite`).
#[derive(Clone, Debug, PartialEq)]
pub struct CompositeRuns {
    pub steps: Vec<CompositeStep>,
}

/// Docker container execution configuration (`runs.using: docker`).
#[derive(Clone, Debug, PartialEq)]
pub struct DockerRuns {
    pub image: String,
    pub entrypoint: Option<String>,
    pub args: Option<Token>,
    pub env: Option<Token>,
    pub pre_entrypoint: Option<String>,
    pub pre_if: String,
    pub post_entrypoint: Option<String>,
    pub post_if: String,
}

/// Supported `runs:` variants in an action manifest.
#[derive(Clone, Debug, PartialEq)]
pub enum ActionRuns {
    Node(NodeRuns),
    Composite(CompositeRuns),
    Docker(DockerRuns),
    Plugin(String),
}

/// Parsed and schema-validated action manifest (`action.yml` / `action.yaml`).
#[derive(Clone, Debug, PartialEq)]
pub struct ActionManifest {
    pub name: String,
    pub description: String,
    pub inputs: Vec<(String, ActionInputDef)>,
    pub outputs: Option<Token>,
    pub runs: ActionRuns,
}

fn err(msg: impl Into<String>) -> ManifestError {
    ManifestError::Invalid(msg.into())
}

struct RootBuilder<'a> {
    name: String,
    description: String,
    inputs: Vec<(String, ActionInputDef)>,
    outputs: Option<Token>,
    runs: Option<&'a Token>,
}

fn apply_root_field<'a>(
    root: &mut RootBuilder<'a>,
    key: &str,
    value: &'a Token,
) -> Result<(), ManifestError> {
    match key {
        "name" => root.name = parse_string(value, NO_EXPR, false, "name")?,
        "description" => root.description = parse_string(value, NO_EXPR, false, "description")?,
        "inputs" => root.inputs = parse_inputs(value)?,
        "outputs" => root.outputs = Some(parse_outputs(value)?),
        "runs" => root.runs = Some(value),
        _ => check_any(value)?,
    }
    Ok(())
}

/// Parses and validates an `action.yml` or `action.yaml` manifest against the action schema.
///
/// # Errors
///
/// Fails when YAML parsing fails, required fields are missing, unknown properties appear, or
/// expressions use disallowed contexts or invalid syntax.
pub fn parse_action_manifest(
    yaml: &str,
    file_id: Option<i32>,
) -> Result<ActionManifest, ManifestError> {
    let raw = parse_yaml(yaml, file_id)?;
    let pairs = expect_mapping(&raw, "action manifest root")?;
    let mut root = RootBuilder {
        name: String::new(),
        description: String::new(),
        inputs: Vec::new(),
        outputs: None,
        runs: None,
    };

    for (key, value) in check_unique_keys(pairs, NO_EXPR, "action.yml key")? {
        apply_root_field(&mut root, &key, value)?;
    }

    let Some(runs_tok) = root.runs else {
        return Err(err("Top level 'runs:' section is required"));
    };
    Ok(ActionManifest {
        name: root.name,
        description: root.description,
        inputs: root.inputs,
        outputs: root.outputs,
        runs: parse_runs(runs_tok)?,
    })
}

fn expect_mapping<'a>(token: &'a Token, what: &str) -> Result<&'a [(Token, Token)], ManifestError> {
    match &token.value {
        TokenValue::Mapping(pairs) => Ok(pairs),
        _ => Err(err(format!("expected mapping for '{what}'"))),
    }
}

fn check_any(token: &Token) -> Result<(), ManifestError> {
    match &token.value {
        TokenValue::Sequence(items) => {
            for item in items {
                check_any(item)?;
            }
            Ok(())
        }
        TokenValue::Mapping(pairs) => {
            check_unique_keys(pairs, NO_EXPR, "property key")?;
            for (_, v) in pairs {
                check_any(v)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn check_unique_keys<'a>(
    pairs: &'a [(Token, Token)],
    rule: ExprRule,
    what: &str,
) -> Result<Vec<(String, &'a Token)>, ManifestError> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(pairs.len());
    for (k, v) in pairs {
        let parsed = parse_scalar(k, rule)?;
        let key_str = match parsed.value {
            TokenValue::Expression(_) | TokenValue::Insert => continue,
            other => literal_text(&other),
        };
        if key_str.is_empty() {
            return Err(err(format!("unexpected empty key for '{what}'")));
        }
        if !seen.insert(fold(&key_str)) {
            return Err(err(format!("'{key_str}' is already defined in '{what}'")));
        }
        out.push((key_str, v));
    }
    Ok(out)
}

fn parse_string(
    token: &Token,
    rule: ExprRule,
    non_empty: bool,
    what: &str,
) -> Result<String, ManifestError> {
    let parsed = parse_scalar(token, rule)?;
    if matches!(parsed.value, TokenValue::Expression(_) | TokenValue::Insert) {
        return Err(err(format!("expression is not allowed for '{what}'")));
    }
    let text = coerce_literal_to_string(&parsed.value, what)?;
    if non_empty && text.is_empty() {
        return Err(err(format!("'{what}' cannot be empty")));
    }
    Ok(text)
}

fn parse_string_token(
    token: &Token,
    rule: ExprRule,
    non_empty: bool,
    what: &str,
) -> Result<Token, ManifestError> {
    let mut parsed = parse_scalar(token, rule)?;
    if matches!(parsed.value, TokenValue::Expression(_)) {
        return Ok(parsed);
    }
    let text = coerce_literal_to_string(&parsed.value, what)?;
    if non_empty && text.is_empty() {
        return Err(err(format!("'{what}' cannot be empty")));
    }
    parsed.value = TokenValue::String(text);
    Ok(parsed)
}

fn parse_boolean_token(token: &Token, rule: ExprRule, what: &str) -> Result<Token, ManifestError> {
    let parsed = parse_scalar(token, rule)?;
    match &parsed.value {
        TokenValue::Boolean(_) | TokenValue::Expression(_) => Ok(parsed),
        _ => Err(err(format!("expected boolean or expression for '{what}'"))),
    }
}

fn coerce_literal_to_string(value: &TokenValue, what: &str) -> Result<String, ManifestError> {
    match value {
        TokenValue::Null => Ok(String::new()),
        TokenValue::Boolean(_) | TokenValue::Number(_) | TokenValue::String(_) => {
            Ok(literal_text(value))
        }
        _ => Err(err(format!("expected string value for '{what}'"))),
    }
}

fn parse_inputs(token: &Token) -> Result<Vec<(String, ActionInputDef)>, ManifestError> {
    let pairs = expect_mapping(token, "inputs")?;
    let mut inputs = Vec::with_capacity(pairs.len());
    for (name, val) in check_unique_keys(pairs, NO_EXPR, "inputs")? {
        let def = parse_single_input(&name, val)?;
        inputs.push((name, def));
    }
    Ok(inputs)
}

fn parse_single_input(name: &str, val: &Token) -> Result<ActionInputDef, ManifestError> {
    let meta = expect_mapping(val, &format!("inputs.{name}"))?;
    let mut def = ActionInputDef {
        default: None,
        deprecation_message: None,
        required: false,
    };
    for (k, v) in check_unique_keys(meta, NO_EXPR, "input metadata")? {
        match k.as_str() {
            "default" => {
                def.default = Some(parse_string_token(
                    v,
                    INPUT_DEFAULT_EXPR,
                    false,
                    &format!("inputs.{name}.default"),
                )?);
            }
            "deprecationMessage" => {
                def.deprecation_message = Some(parse_string(
                    v,
                    NO_EXPR,
                    false,
                    &format!("inputs.{name}.deprecationMessage"),
                )?);
            }
            "required" => {
                if let TokenValue::Boolean(req) = parse_scalar(v, NO_EXPR)?.value {
                    def.required = req;
                }
            }
            _ => check_any(v)?,
        }
    }
    Ok(def)
}

fn parse_outputs(token: &Token) -> Result<Token, ManifestError> {
    let pairs = expect_mapping(token, "outputs")?;
    let mut out_pairs = Vec::with_capacity(pairs.len());
    for (name, val) in check_unique_keys(pairs, NO_EXPR, "outputs")? {
        let fields = expect_mapping(val, &format!("outputs.{name}"))?;
        let mut out_fields = Vec::new();
        for (fk, fv) in check_unique_keys(fields, NO_EXPR, "output definition")? {
            let parsed = match fk.as_str() {
                "description" => parse_string_token(fv, NO_EXPR, false, "outputs.description")?,
                "value" => parse_string_token(fv, OUTPUT_EXPR, false, "outputs.value")?,
                other => return Err(err(format!("unexpected output property '{other}'"))),
            };
            out_fields.push((Token::new(TokenValue::String(fk)), parsed));
        }
        out_pairs.push((
            Token::new(TokenValue::String(name)),
            Token {
                value: TokenValue::Mapping(out_fields),
                position: val.position,
            },
        ));
    }
    Ok(Token {
        value: TokenValue::Mapping(out_pairs),
        position: token.position,
    })
}

fn parse_runs(token: &Token) -> Result<ActionRuns, ManifestError> {
    let pairs = expect_mapping(token, "runs")?;
    let entries = check_unique_keys(pairs, NO_EXPR, "runs")?;
    let using = entries
        .iter()
        .find(|(k, _)| k == "using")
        .map(|(_, v)| parse_string(v, NO_EXPR, true, "runs.using"))
        .transpose()?;
    if let Some(using) = using {
        if using.eq_ignore_ascii_case("docker") {
            return parse_docker_runs(&entries).map(ActionRuns::Docker);
        }
        if using.eq_ignore_ascii_case("composite") {
            return parse_composite_runs(&entries).map(ActionRuns::Composite);
        }
        if matches!(
            using.to_ascii_lowercase().as_str(),
            "node12" | "node16" | "node20" | "node24"
        ) {
            return parse_node_runs(using, &entries).map(ActionRuns::Node);
        }
        return Err(err(format!(
            "'using: {using}' is not supported, use 'composite', 'docker', 'node12', 'node16', 'node20' or 'node24' instead."
        )));
    }
    if let Some((_, plugin)) = entries.iter().find(|(k, _)| k == "plugin") {
        let name = parse_string(plugin, NO_EXPR, true, "runs.plugin")?;
        return Ok(ActionRuns::Plugin(name));
    }
    Err(err(
        "Missing 'using' value. 'using' requires 'composite', 'docker', 'node12', 'node16', 'node20' or 'node24'.",
    ))
}

fn parse_node_runs(using: String, entries: &[(String, &Token)]) -> Result<NodeRuns, ManifestError> {
    let mut main = None;
    let mut pre = None;
    let mut pre_if = None;
    let mut post = None;
    let mut post_if = None;
    for (k, v) in entries {
        match k.as_str() {
            "using" => {}
            "main" => main = Some(parse_string(v, NO_EXPR, true, "runs.main")?),
            "pre" => pre = Some(parse_string(v, NO_EXPR, true, "runs.pre")?),
            "pre-if" => pre_if = Some(parse_string(v, NO_EXPR, true, "runs.pre-if")?),
            "post" => post = Some(parse_string(v, NO_EXPR, true, "runs.post")?),
            "post-if" => post_if = Some(parse_string(v, NO_EXPR, true, "runs.post-if")?),
            other => return Err(err(format!("unexpected property '{other}' in node runs"))),
        }
    }
    let Some(main) = main else {
        return Err(err("Missing 'main' for JavaScript action"));
    };
    Ok(NodeRuns {
        using,
        main,
        pre,
        pre_if: pre_if.unwrap_or_else(|| "always()".to_owned()),
        post,
        post_if: post_if.unwrap_or_else(|| "always()".to_owned()),
    })
}

fn parse_docker_runs(entries: &[(String, &Token)]) -> Result<DockerRuns, ManifestError> {
    let mut out = DockerRuns {
        image: String::new(),
        entrypoint: None,
        args: None,
        env: None,
        pre_entrypoint: None,
        pre_if: "always()".to_owned(),
        post_entrypoint: None,
        post_if: "always()".to_owned(),
    };
    for (k, v) in entries {
        apply_docker_field(&mut out, k, v)?;
    }
    if out.image.is_empty() {
        return Err(err("Container action is missing required 'image'"));
    }
    Ok(out)
}

fn apply_docker_field(out: &mut DockerRuns, k: &str, v: &Token) -> Result<(), ManifestError> {
    match k {
        "using" => {}
        "image" => out.image = parse_string(v, NO_EXPR, true, "runs.image")?,
        "entrypoint" => out.entrypoint = Some(parse_string(v, NO_EXPR, true, "runs.entrypoint")?),
        "pre-entrypoint" => {
            out.pre_entrypoint = Some(parse_string(v, NO_EXPR, true, "runs.pre-entrypoint")?);
        }
        "pre-if" => out.pre_if = parse_string(v, NO_EXPR, true, "runs.pre-if")?,
        "post-entrypoint" => {
            out.post_entrypoint = Some(parse_string(v, NO_EXPR, true, "runs.post-entrypoint")?);
        }
        "post-if" => out.post_if = parse_string(v, NO_EXPR, true, "runs.post-if")?,
        "args" => out.args = Some(parse_string_list(v, CONTAINER_EXPR, "runs.args")?),
        "env" => out.env = Some(parse_string_mapping(v, CONTAINER_MAP_EXPR, "runs.env")?),
        other => return Err(err(format!("unexpected property '{other}' in docker runs"))),
    }
    Ok(())
}

fn parse_composite_runs(entries: &[(String, &Token)]) -> Result<CompositeRuns, ManifestError> {
    let mut steps_tok = None;
    for (k, v) in entries {
        match k.as_str() {
            "using" => {}
            "steps" => steps_tok = Some(*v),
            other => {
                return Err(err(format!(
                    "unexpected property '{other}' in composite runs"
                )));
            }
        }
    }
    let Some(steps_tok) = steps_tok else {
        return Err(err("Composite action is missing required 'steps'"));
    };
    let TokenValue::Sequence(items) = &steps_tok.value else {
        return Err(err("expected sequence for 'runs.steps'"));
    };
    let mut steps = Vec::with_capacity(items.len());
    let mut used_ids = HashSet::new();
    for item in items {
        steps.push(parse_composite_step(item, &mut used_ids)?);
    }
    assign_default_step_ids(&mut steps, &mut used_ids);
    Ok(CompositeRuns { steps })
}

struct StepBuilder {
    id: Option<String>,
    name: Option<Token>,
    if_tok: Option<Token>,
    env: Option<Token>,
    continue_on_error: Option<Token>,
    working_directory: Option<Token>,
    shell: Option<Token>,
    run: Option<Token>,
    uses: Option<String>,
    with: Option<Token>,
}

fn parse_composite_step(
    token: &Token,
    used_ids: &mut HashSet<String>,
) -> Result<CompositeStep, ManifestError> {
    let pairs = expect_mapping(token, "runs.steps item")?;
    let mut b = StepBuilder {
        id: None,
        name: None,
        if_tok: None,
        env: None,
        continue_on_error: None,
        working_directory: None,
        shell: None,
        run: None,
        uses: None,
        with: None,
    };
    for (k, v) in check_unique_keys(pairs, NO_EXPR, "composite step")? {
        apply_composite_step_field(&mut b, &k, v)?;
    }
    if let Some(ref id) = b.id
        && (id.starts_with("__") || !used_ids.insert(id.to_ascii_lowercase()))
    {
        return Err(err(format!(
            "invalid or duplicate composite step id '{id}'"
        )));
    }
    let kind = build_step_kind(&b)?;
    let if_condition = build_step_if(b.if_tok.as_ref(), token.position)?;
    Ok(CompositeStep {
        id: b.id.unwrap_or_default(),
        name: b.name,
        if_condition,
        env: b.env,
        continue_on_error: b.continue_on_error,
        working_directory: b.working_directory,
        kind,
    })
}

fn apply_composite_step_field(
    b: &mut StepBuilder,
    k: &str,
    v: &Token,
) -> Result<(), ManifestError> {
    match k {
        "name" | "working-directory" | "shell" | "run" => {
            return apply_step_string_token(b, k, v);
        }
        "id" => b.id = Some(parse_string(v, NO_EXPR, true, "step.id")?),
        "if" => b.if_tok = Some(parse_scalar(v, STEPS_IF_EXPR)?),
        "env" => b.env = Some(parse_string_mapping(v, MAP_EXPR, "step.env")?),
        "continue-on-error" => {
            b.continue_on_error = Some(parse_boolean_token(
                v,
                STEPS_EXPR,
                "step.continue-on-error",
            )?);
        }
        "uses" => b.uses = Some(parse_string(v, NO_EXPR, true, "step.uses")?),
        "with" => b.with = Some(parse_string_mapping(v, MAP_EXPR, "step.with")?),
        other => return Err(err(format!("unexpected composite step property '{other}'"))),
    }
    Ok(())
}

fn apply_step_string_token(b: &mut StepBuilder, k: &str, v: &Token) -> Result<(), ManifestError> {
    let parsed = parse_string_token(v, STEPS_EXPR, false, &format!("step.{k}"))?;
    match k {
        "name" => b.name = Some(parsed),
        "working-directory" => b.working_directory = Some(parsed),
        "shell" => b.shell = Some(parsed),
        "run" => b.run = Some(parsed),
        _ => {}
    }
    Ok(())
}

/// The start of a `uses` value that names an action in the repository of the
/// manifest itself.
const OWN_REPOSITORY: &str = "$/";

fn build_step_kind(b: &StepBuilder) -> Result<CompositeStepKind, ManifestError> {
    let has_run_fields = b.run.is_some() || b.shell.is_some() || b.working_directory.is_some();
    let has_uses_fields = b.uses.is_some() || b.with.is_some();
    if has_run_fields && has_uses_fields {
        return Err(err("composite step cannot combine 'run' and 'uses'"));
    }
    if let Some(uses) = &b.uses {
        if uses.starts_with(OWN_REPOSITORY) && uses.contains('@') {
            return Err(err(format!(
                "Self-repository references do not support an '@ref' suffix. Actual '{uses}'"
            )));
        }
        return Ok(CompositeStepKind::Uses {
            uses: uses.clone(),
            with: b.with.clone(),
        });
    }
    let Some(run) = &b.run else {
        return Err(err("composite step requires 'run' or 'uses'"));
    };
    let Some(shell) = &b.shell else {
        return Err(err("composite run step requires 'shell'"));
    };
    Ok(CompositeStepKind::Run {
        run: run.clone(),
        shell: shell.clone(),
    })
}

fn build_step_if(
    if_tok: Option<&Token>,
    fallback_pos: openrunner_protocol::job_message::Position,
) -> Result<Token, ManifestError> {
    let expr = match if_tok {
        None => "success()".to_owned(),
        Some(tok) => match &tok.value {
            TokenValue::Expression(expr) => expr.clone(),
            other => {
                let text = coerce_literal_to_string(other, "step.if")?;
                if text.trim().is_empty() {
                    "success()".to_owned()
                } else {
                    parse_expr(&text, ALL_STEP_CONTEXTS, STEP_IF_FUNCS)
                        .map_err(|e| err(format!("invalid 'if' expression: {e}")))?;
                    text
                }
            }
        },
    };
    Ok(Token {
        value: TokenValue::Expression(expr),
        position: if_tok.map_or(fallback_pos, |t| t.position),
    })
}

fn assign_default_step_ids(steps: &mut [CompositeStep], used_ids: &mut HashSet<String>) {
    for step in steps {
        if !step.id.is_empty() {
            continue;
        }
        let base = default_id_segment(&step.kind);
        let mut candidate = format!("__{base}");
        let mut suffix = 2_u32;
        while !used_ids.insert(candidate.to_ascii_lowercase()) {
            candidate = format!("__{base}_{suffix}");
            suffix += 1;
        }
        step.id = candidate;
    }
}

fn default_id_segment(kind: &CompositeStepKind) -> String {
    let CompositeStepKind::Uses { uses, .. } = kind else {
        return "run".to_owned();
    };
    if let Some(img) = uses.strip_prefix("docker://") {
        return sanitize_segment(img);
    }
    if uses.starts_with("./") || uses.starts_with(".\\") {
        return "self".to_owned();
    }
    if uses.starts_with(OWN_REPOSITORY) {
        return "selfRepository".to_owned();
    }
    let Some((repo, _git_ref)) = uses.split_once('@') else {
        return "run".to_owned();
    };
    let mut parts = repo.split(['/', '\\']).filter(|s| !s.is_empty());
    match (parts.next(), parts.next()) {
        (Some(owner), Some(name)) => sanitize_segment(&format!("{owner}/{name}")),
        _ => "run".to_owned(),
    }
}

fn sanitize_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "run".to_owned()
    } else {
        out
    }
}

fn parse_string_list(token: &Token, rule: ExprRule, what: &str) -> Result<Token, ManifestError> {
    let TokenValue::Sequence(items) = &token.value else {
        return Err(err(format!("expected sequence for '{what}'")));
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        out.push(parse_string_token(item, rule, false, what)?);
    }
    Ok(Token {
        value: TokenValue::Sequence(out),
        position: token.position,
    })
}

fn parse_string_mapping(token: &Token, rule: ExprRule, what: &str) -> Result<Token, ManifestError> {
    let pairs = expect_mapping(token, what)?;
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(pairs.len());
    for (k, v) in pairs {
        let key_tok = parse_scalar(k, rule)?;
        let (final_key, val_tok) = match key_tok.value {
            TokenValue::Insert => {
                check_any(v)?;
                (
                    Token {
                        value: TokenValue::Insert,
                        position: k.position,
                    },
                    v.clone(),
                )
            }
            TokenValue::Expression(expr) => (
                Token {
                    value: TokenValue::Expression(expr),
                    position: k.position,
                },
                parse_scalar(
                    v,
                    ExprRule {
                        allow_insert: false,
                        ..rule
                    },
                )?,
            ),
            other => {
                let s = coerce_literal_to_string(&other, what)?;
                if s.is_empty() || !seen.insert(fold(&s)) {
                    return Err(err(format!("invalid or duplicate key '{s}' in '{what}'")));
                }
                let val = parse_string_token(
                    v,
                    ExprRule {
                        allow_insert: false,
                        ..rule
                    },
                    false,
                    what,
                )?;
                (
                    Token {
                        value: TokenValue::String(s),
                        position: k.position,
                    },
                    val,
                )
            }
        };
        out.push((final_key, val_tok));
    }
    Ok(Token {
        value: TokenValue::Mapping(out),
        position: token.position,
    })
}

enum Segment {
    Literal(String),
    Expr(String),
    Insert,
}

fn parse_scalar(token: &Token, rule: ExprRule) -> Result<Token, ManifestError> {
    let TokenValue::String(raw) = &token.value else {
        return Ok(token.clone());
    };
    if !raw.contains("${{") {
        return Ok(token.clone());
    }
    let segments = split_expressions(raw)?;
    if segments.len() == 1 {
        return finish_single_segment(&segments[0], token.position, rule);
    }
    if rule.contexts.is_empty() {
        return Err(err("Expressions are not allowed in this context"));
    }
    let formatted = build_format_expression(&segments, rule)?;
    Ok(Token {
        value: TokenValue::Expression(formatted),
        position: token.position,
    })
}

fn split_expressions(raw: &str) -> Result<Vec<Segment>, ManifestError> {
    let mut segments = Vec::new();
    let mut rest = raw;
    while let Some(start) = rest.find("${{") {
        if start > 0 {
            segments.push(Segment::Literal(rest[..start].to_owned()));
        }
        let after_open = &rest[start + 3..];
        let end = find_expression_end(after_open)
            .ok_or_else(|| err("Unclosed '${{' expression in manifest"))?;
        let trimmed = after_open[..end].trim();
        if trimmed.is_empty() {
            return Err(err("Empty '${{ }}' expression in manifest"));
        }
        if trimmed == "insert" {
            segments.push(Segment::Insert);
        } else {
            segments.push(Segment::Expr(trimmed.to_owned()));
        }
        rest = &after_open[end + 2..];
    }
    if !rest.is_empty() {
        segments.push(Segment::Literal(rest.to_owned()));
    }
    Ok(segments)
}

fn find_expression_end(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut in_string = false;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\'' {
            in_string = !in_string;
        } else if !in_string && i + 1 < bytes.len() && bytes[i] == b'}' && bytes[i + 1] == b'}' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn finish_single_segment(
    seg: &Segment,
    position: openrunner_protocol::job_message::Position,
    rule: ExprRule,
) -> Result<Token, ManifestError> {
    match seg {
        Segment::Literal(s) => Ok(Token {
            value: TokenValue::String(s.clone()),
            position,
        }),
        Segment::Insert => {
            if !rule.allow_insert {
                return Err(err("'insert' directive is not allowed here"));
            }
            Ok(Token {
                value: TokenValue::Insert,
                position,
            })
        }
        Segment::Expr(expr) => {
            if let Some(literal) = unescape_string_literal(expr) {
                return Ok(Token {
                    value: TokenValue::String(literal),
                    position,
                });
            }
            if rule.contexts.is_empty() {
                return Err(err("Expressions are not allowed in this context"));
            }
            parse_expr(expr, rule.contexts, rule.functions)
                .map_err(|e| err(format!("invalid expression '{expr}': {e}")))?;
            Ok(Token {
                value: TokenValue::Expression(expr.clone()),
                position,
            })
        }
    }
}

fn build_format_expression(segments: &[Segment], rule: ExprRule) -> Result<String, ManifestError> {
    let mut fmt_str = String::new();
    let mut args = String::new();
    let mut arg_idx = 0usize;
    for seg in segments {
        match seg {
            Segment::Insert => return Err(err("'insert' directive cannot appear inline")),
            Segment::Literal(lit) => append_escaped_format_lit(&mut fmt_str, lit),
            Segment::Expr(expr) => {
                parse_expr(expr, rule.contexts, rule.functions)
                    .map_err(|e| err(format!("invalid expression '{expr}': {e}")))?;
                fmt_str.push('{');
                fmt_str.push_str(&arg_idx.to_string());
                fmt_str.push('}');
                arg_idx += 1;
                args.push_str(", ");
                args.push_str(expr);
            }
        }
    }
    let final_expr = format!("format('{fmt_str}'{args})");
    parse_expr(&final_expr, rule.contexts, rule.functions)
        .map_err(|e| err(format!("invalid formatted expression: {e}")))?;
    Ok(final_expr)
}

fn append_escaped_format_lit(buf: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '\'' => buf.push_str("''"),
            '{' => buf.push_str("{{"),
            '}' => buf.push_str("}}"),
            other => buf.push(other),
        }
    }
}

fn unescape_string_literal(trimmed: &str) -> Option<String> {
    if !trimmed.starts_with('\'') {
        return None;
    }
    let mut out = String::new();
    let mut in_string = false;
    for (idx, ch) in trimmed.char_indices() {
        if ch == '\'' {
            in_string = !in_string;
            if in_string && idx != 0 {
                out.push('\'');
            }
        } else if in_string {
            out.push(ch);
        } else {
            return None;
        }
    }
    (!in_string).then_some(out)
}

#[cfg(test)]
#[path = "manifest_tests.rs"]
mod tests;
