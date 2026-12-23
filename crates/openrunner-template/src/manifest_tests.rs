use openrunner_expr::JobStatus;
use openrunner_protocol::job_message::{Token, TokenValue};

use super::*;
use crate::{Contexts, Functions, Templates};

fn parse_ok(yaml: &str) -> ActionManifest {
    match parse_action_manifest(yaml, Some(1)) {
        Ok(manifest) => manifest,
        Err(err) => panic!("expected valid manifest, got: {err}"),
    }
}

fn parse_err(yaml: &str) -> String {
    match parse_action_manifest(yaml, Some(1)) {
        Ok(m) => panic!("expected manifest error, got: {m:?}"),
        Err(err) => err.to_string(),
    }
}

#[test]
fn parses_javascript_action_with_pre_post_and_input_defaults() {
    let yaml = r"
name: Checkout
description: Check out repository
author: someone
inputs:
  repository:
    description: Repo name
    required: false
    default: ${{ github.repository }}
  fetch-depth:
    default: 1
    deprecationMessage: use shallow instead
runs:
  using: node20
  pre: dist/pre.js
  pre-if: runner.os == 'Linux'
  main: dist/index.js
  post: dist/post.js
branding:
  icon: check
";
    let manifest = parse_ok(yaml);
    assert_eq!(manifest.name, "Checkout");
    assert_eq!(manifest.inputs.len(), 2);
    assert_eq!(manifest.inputs[0].0, "repository");
    assert_eq!(
        manifest.inputs[0].1.default.as_ref().map(|t| &t.value),
        Some(&TokenValue::Expression("github.repository".to_owned()))
    );
    assert_eq!(
        manifest.inputs[1].1.default.as_ref().map(|t| &t.value),
        Some(&TokenValue::String("1".to_owned()))
    );
    assert_eq!(
        manifest.inputs[1].1.deprecation_message.as_deref(),
        Some("use shallow instead")
    );
    assert_eq!(
        manifest.runs,
        ActionRuns::Node(NodeRuns {
            using: "node20".to_owned(),
            main: "dist/index.js".to_owned(),
            pre: Some("dist/pre.js".to_owned()),
            pre_if: "runner.os == 'Linux'".to_owned(),
            post: Some("dist/post.js".to_owned()),
            post_if: "always()".to_owned(),
        })
    );
}

#[test]
fn parses_composite_action_and_docker_action_with_expressions() {
    let composite = r#"
name: Composite
inputs:
  who:
    default: world
outputs:
  greeting:
    description: Result
    value: ${{ steps.say.outputs.msg }}
runs:
  using: composite
  steps:
    - id: say
      if: inputs.who != ''
      shell: bash
      env:
        GREET: "hi ${{ inputs.who }}"
      run: |
        echo "msg=$GREET"
    - name: Nested
      uses: actions/setup-node@v4
      with:
        node-version: '20'
"#;
    let m = parse_ok(composite);
    let ActionRuns::Composite(comp) = m.runs else {
        panic!("expected composite runs");
    };
    assert_eq!(comp.steps.len(), 2);
    assert_eq!(comp.steps[0].id, "say");
    assert_eq!(
        comp.steps[0].if_condition.value,
        TokenValue::Expression("inputs.who != ''".to_owned())
    );
    assert!(comp.steps[1].id.starts_with("__actions_setup-node"));
    assert!(m.outputs.is_some());

    let docker = r#"
name: Container
runs:
  using: docker
  image: docker://alpine:3.21
  pre-entrypoint: /pre.sh
  entrypoint: /entry.sh
  post-entrypoint: /post.sh
  args:
    - "--flag=${{ inputs.arg1 }}"
  env:
    ITEM: ${{ inputs.env1 }}
"#;
    let d = parse_ok(docker);
    let ActionRuns::Docker(docker_runs) = d.runs else {
        panic!("expected docker runs");
    };
    assert_eq!(docker_runs.image, "docker://alpine:3.21");
    assert_eq!(docker_runs.pre_entrypoint.as_deref(), Some("/pre.sh"));
    assert_eq!(docker_runs.entrypoint.as_deref(), Some("/entry.sh"));
    assert_eq!(docker_runs.post_entrypoint.as_deref(), Some("/post.sh"));
    assert_eq!(docker_runs.pre_if, "always()");
    assert_eq!(docker_runs.post_if, "always()");
}

#[test]
fn handles_escaped_expressions_and_multiline_interpolation() {
    let yaml = r#"
name: "${{ '{{ literal }}' }}"
inputs:
  msg:
    default: "a-${{ github.ref }}-b-${{ '{{x}}' }}"
runs:
  using: node24
  main: index.js
"#;
    let manifest = parse_ok(yaml);
    assert_eq!(manifest.name, "{{ literal }}");
    let Some(Token {
        value: TokenValue::Expression(expr),
        ..
    }) = manifest.inputs[0].1.default.as_ref()
    else {
        panic!("expected interpolated format expression");
    };
    assert!(expr.starts_with("format("), "{expr}");
}

#[test]
fn a_reference_to_the_own_repository_has_its_own_default_id_and_no_ref() {
    let manifest = |uses: &str| {
        format!("runs:\n  using: composite\n  steps:\n    - uses: {uses}\n    - uses: {uses}\n")
    };
    for uses in ["$/lib/leaf", "$/"] {
        let ActionRuns::Composite(comp) = parse_ok(&manifest(uses)).runs else {
            panic!("expected composite runs");
        };
        let ids: Vec<_> = comp.steps.iter().map(|step| step.id.as_str()).collect();
        assert_eq!(ids, ["__selfRepository", "__selfRepository_2"]);
    }
    for uses in ["$/lib/leaf@v1", "$/@v1"] {
        let expected =
            format!("Self-repository references do not support an '@ref' suffix. Actual '{uses}'");
        let error = parse_err(&manifest(uses));
        assert!(error.contains(&expected), "{error}");
    }
}

#[test]
fn rejects_hostile_and_invalid_manifests() {
    let missing_runs = parse_err("name: NoRuns\n");
    assert!(missing_runs.contains("runs"), "{missing_runs}");

    let bad_using = parse_err("runs:\n  using: python3\n  main: a.py\n");
    assert!(bad_using.contains("python3"), "{bad_using}");

    let no_shell = parse_err("runs:\n  using: composite\n  steps:\n    - run: echo hi\n");
    assert!(no_shell.contains("shell"), "{no_shell}");

    let both_run_and_uses = parse_err(
        "runs:\n  using: composite\n  steps:\n    - run: echo\n      shell: sh\n      uses: a/b@v1\n",
    );
    assert_ne!(both_run_and_uses, "");

    let dup_keys = parse_err("name: one\nName: two\nruns:\n  using: node20\n  main: a.js\n");
    assert_ne!(dup_keys, "");

    let bad_expr = parse_err(
        "inputs:\n  a:\n    default: ${{ secrets.TOKEN }}\nruns:\n  using: node20\n  main: a.js\n",
    );
    assert!(
        bad_expr.contains("secrets") || bad_expr.contains("not"),
        "{bad_expr}"
    );

    let unclosed = parse_err("name: ${{ github.ref\nruns:\n  using: node20\n  main: a.js\n");
    assert_ne!(unclosed, "");

    let anchor = parse_err("x: &a foo\nruns:\n  using: node20\n  main: *a\n");
    assert_ne!(anchor, "");
}

#[test]
fn evaluates_manifest_tokens_with_templates() {
    let yaml = r#"
inputs:
  who:
    default: ${{ github.actor }}
outputs:
  out:
    value: "hello ${{ inputs.who }} from ${{ steps.s1.outputs.v }}"
runs:
  using: docker
  image: alpine:3.21
  args:
    - "--who=${{ inputs.who }}"
  env:
    WHO: ${{ inputs.who }}
"#;
    let m = parse_ok(yaml);
    let github = openrunner_protocol::job_message::ContextData::Dictionary(vec![(
        "actor".to_owned(),
        Some(openrunner_protocol::job_message::ContextData::String(
            "octo".to_owned(),
        )),
    )]);
    let inputs = openrunner_protocol::job_message::ContextData::Dictionary(vec![(
        "who".to_owned(),
        Some(openrunner_protocol::job_message::ContextData::String(
            "octo".to_owned(),
        )),
    )]);
    let steps = openrunner_protocol::job_message::ContextData::Dictionary(vec![(
        "s1".to_owned(),
        Some(openrunner_protocol::job_message::ContextData::Dictionary(
            vec![(
                "outputs".to_owned(),
                Some(openrunner_protocol::job_message::ContextData::Dictionary(
                    vec![(
                        "v".to_owned(),
                        Some(openrunner_protocol::job_message::ContextData::String(
                            "step-val".to_owned(),
                        )),
                    )],
                )),
            )],
        )),
    )]);
    let ctx = Contexts::new([
        ("github", Some(&github)),
        ("inputs", Some(&inputs)),
        ("steps", Some(&steps)),
    ]);
    let files = vec!["action.yml".to_owned()];
    let templates = Templates::new(&files, &ctx, Functions::Step);

    let Ok(def) = templates.default_input(m.inputs[0].1.default.as_ref()) else {
        panic!("default_input");
    };
    assert_eq!(def, "octo");

    let ActionRuns::Docker(docker) = m.runs else {
        panic!("docker");
    };
    let Ok(args) = templates.container_args(docker.args.as_ref()) else {
        panic!("container_args");
    };
    assert_eq!(args, vec!["--who=octo"]);

    let Ok(env) = templates.container_env(docker.env.as_ref()) else {
        panic!("container_env");
    };
    assert_eq!(env, vec![("WHO".to_owned(), "octo".to_owned())]);

    let Ok(outs) = templates.composite_outputs(m.outputs.as_ref()) else {
        panic!("composite_outputs");
    };
    assert_eq!(
        outs,
        vec![("out".to_owned(), "hello octo from step-val".to_owned())]
    );

    let Ok(cond) = templates.step_if(
        Some(&Token::new(TokenValue::Expression("success()".to_owned()))),
        JobStatus::Success,
    ) else {
        panic!("step_if");
    };
    assert!(cond);
}
