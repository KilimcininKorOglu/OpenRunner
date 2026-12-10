use std::ops::Range;
use std::path::{Path, PathBuf};

use openrunner_protocol::proxy::Proxies;
use openrunner_testkit::UnixScript;
use serde_json::Value;

use super::super::tests::{
    ANSWERS, answer, args, cases, content, ping, raw_answer, recorded, recorded_content,
    request_line,
};
use super::*;
use crate::api::tests::text;
use crate::container::{Directories, Names, Spec};

/// The value of a variable in the probe CLI's environment
/// (`command-answers.jsonl`, first line).
fn cli_lookup(name: &str) -> Option<String> {
    let first: Value =
        serde_json::from_str(ANSWERS.lines().next().expect("a line")).expect("a JSON line");
    first["cli_env"][name].as_str().map(str::to_owned)
}

/// The options of a recorded `docker create` command line. A repeated
/// single-value option keeps its last value, as the CLI's flags do.
fn spec(args: &[&str]) -> Create {
    let mut spec = Create {
        name: String::new(),
        label: String::new(),
        workdir: String::new(),
        network: String::new(),
        env: Vec::new(),
        binds: Vec::new(),
        entrypoint: String::new(),
        image: String::new(),
        args: Vec::new(),
    };
    let mut index = 1;
    while args[index].starts_with('-') {
        let value = args[index + 1].to_owned();
        match args[index] {
            "-e" => spec.env.push(value),
            "-v" => spec.binds.push(value),
            flag => *single(&mut spec, flag) = value,
        }
        index += 2;
    }
    spec.image = args[index].to_owned();
    spec.args = args[index + 1..]
        .iter()
        .map(|arg| (*arg).to_owned())
        .collect();
    spec
}

fn single<'a>(spec: &'a mut Create, flag: &str) -> &'a mut String {
    match flag {
        "--name" => &mut spec.name,
        "--label" => &mut spec.label,
        "--workdir" => &mut spec.workdir,
        "--network" => &mut spec.network,
        "--entrypoint" => &mut spec.entrypoint,
        other => panic!("no create option {other}"),
    }
}

/// The recorded requests `OpenRunner` sends: the CLI pinged the engine a
/// second time, `OpenRunner` pings once per client (deviation, not runner
/// behaviour).
fn sent(case: &Value) -> Vec<&Value> {
    let requests = case["requests"].as_array().expect("requests");
    assert_eq!(requests[1]["path"], "/_ping", "{}", case["case"]);
    requests
        .iter()
        .enumerate()
        .filter_map(|(index, request)| (index != 1).then_some(request))
        .collect()
}

/// Runs `spec` against an engine that answers `answers`; the output holds
/// what went to the stderr callback.
async fn run(spec: &Create, answers: Vec<Vec<u8>>) -> (Output, UnixScript) {
    let script = UnixScript::start(answers);
    let daemon = Daemon::connect(script.path()).await.expect("a client");
    let mut stderr = Vec::new();
    let mut output = create(&daemon, spec, &cli_lookup, &mut |part| {
        stderr.extend_from_slice(part);
    })
    .await;
    assert_eq!(output.stderr, b"", "only the callback gets stderr");
    output.stderr = stderr;
    (output, script)
}

async fn replay(case: &Value) -> (Output, UnixScript) {
    let api_version = text(&case["api_version"]);
    let answers = sent(case)
        .iter()
        .enumerate()
        .map(|(index, request)| raw_answer(&request["answer"], (index == 0).then_some(api_version)))
        .collect();
    run(&spec(&args(case)), answers).await
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Where the value after `start` ends at `end`.
fn span(body: &[u8], start: &[u8], end: &[u8]) -> Option<Range<usize>> {
    let from = find(body, start)? + start.len();
    let to = from + find(&body[from..], end)?;
    Some(from..to)
}

/// The raw JSON strings of a JSON array of strings, or `None` for `null`.
fn elements(array: &[u8]) -> Option<Vec<Vec<u8>>> {
    let inner = array.strip_prefix(b"[")?.strip_suffix(b"]")?;
    let mut items = Vec::new();
    let mut current = Vec::new();
    let mut escaped = false;
    for &byte in inner {
        if current.is_empty() && byte != b'"' {
            continue;
        }
        current.push(byte);
        let closes = byte == b'"' && !escaped && current.len() > 1;
        escaped = byte == b'\\' && !escaped;
        if closes {
            items.push(std::mem::take(&mut current));
        }
    }
    Some(items)
}

/// A request's content with `Env` and `Binds` cut out of the body and kept
/// sorted beside it: the CLI sends both in Go map order, which changes from
/// run to run. A JSON string holds no raw `"`, so the markers cannot come
/// from a value.
type Unordered = (Option<String>, Vec<u8>, Vec<Option<Vec<Vec<u8>>>>);

fn unordered((content_type, mut body): (Option<String>, Vec<u8>)) -> Unordered {
    let mut lists = Vec::new();
    let markers: [(&[u8], &[u8]); 2] = [
        (b"\"Env\":", b",\"Cmd\":"),
        (b"\"Binds\":", b",\"ContainerIDFile\":"),
    ];
    for (start, end) in markers {
        if let Some(range) = span(&body, start, end) {
            let mut items = elements(&body[range.clone()]);
            if let Some(items) = &mut items {
                items.sort();
            }
            lists.push(items);
            body.drain(range);
        }
    }
    (content_type, body, lists)
}

#[tokio::test]
async fn create_prints_and_sends_what_the_cli_did() {
    let cases = cases("create");
    assert_eq!(cases.len(), 41);
    for case in &cases {
        let (output, script) = replay(case).await;
        let sent = sent(case);
        let lines: Vec<String> = sent.iter().map(|request| request_line(request)).collect();
        assert_eq!(script.request_lines(), lines, "{}", case["case"]);
        let contents: Vec<_> = script
            .requests()
            .iter()
            .map(|raw| unordered(content(raw)))
            .collect();
        let recorded_contents: Vec<_> = sent
            .iter()
            .map(|request| unordered(recorded_content(request)))
            .collect();
        assert_eq!(contents, recorded_contents, "{}", case["case"]);
        assert_eq!(output, recorded(case), "{}", case["case"]);
    }
}

fn plain_spec(env: &[&str]) -> Create {
    let mut spec = spec(&["create", "--name", "x", "busybox:1"]);
    spec.env = env.iter().map(|value| (*value).to_owned()).collect();
    spec
}

#[tokio::test]
async fn an_env_value_with_an_empty_name_stops_before_any_request() {
    // Measured: `docker create -e =x busybox:1` printed this on stderr,
    // nothing on stdout, and exited with 125.
    let (output, script) = run(&plain_spec(&["A=1", "=x", "=y"]), vec![ping()]).await;
    let stderr = "invalid argument \"=x\" for \"-e, --env\" flag: invalid environment variable: =x\n\nUsage:  docker create [OPTIONS] IMAGE [COMMAND] [ARG...]\n\nRun 'docker create --help' for more information\n";
    assert_eq!(
        output,
        Output {
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
            code: 125,
        }
    );
    assert_eq!(script.request_lines(), ["HEAD /_ping"]);
}

#[tokio::test]
async fn an_empty_name_is_quoted_as_go_quotes_it() {
    // `strconv.Quote`: `"` and `\` get a backslash, a newline its short
    // form, an unprintable character `\x`, `\u` or `\U`; the text after
    // `variable:` stays raw. `-e ""` has an empty name too.
    let cases = [
        (
            "=a\"b\\c\nd\u{7f}\u{200b}\u{e0001}é",
            r#""=a\"b\\c\nd\x7f\u200b\U000e0001é""#,
        ),
        ("", r#""""#),
    ];
    for (value, quoted) in cases {
        let (output, _) = run(&plain_spec(&[value]), vec![ping()]).await;
        let stderr = String::from_utf8(output.stderr).expect("text");
        let expected = format!(
            "invalid argument {quoted} for \"-e, --env\" flag: invalid environment variable: {value}\n\n"
        );
        assert!(stderr.starts_with(&expected), "{stderr:?}");
        assert_eq!(output.code, 125);
    }
}

/// The body `OpenRunner` sends for `spec` to an engine that creates it.
async fn sent_body(spec: &Create) -> Vec<u8> {
    let (_, script) = run(spec, vec![ping(), answer("201 Created", br#"{"Id":"x"}"#)]).await;
    content(&script.requests()[1]).1
}

#[tokio::test]
async fn env_and_binds_keep_the_runner_order_without_repeats() {
    // The CLI's maps keep one entry per name and per bind, the last value
    // of a name winning (`command-answers.jsonl` "create environment
    // shapes"); `OpenRunner` keeps each at its first place.
    let mut spec = plain_spec(&["B=1", "A=1", "B=2", "OPENRUNNER_PROBE_SET", "UNSET", "E="]);
    spec.binds = ["/b:/b", "/a:/a", "/b:/b"].map(str::to_owned).to_vec();
    let body = String::from_utf8(sent_body(&spec).await).expect("text");
    assert!(
        body.contains(r#""Env":["B=2","A=1","OPENRUNNER_PROBE_SET=from-cli","UNSET","E="],"#),
        "{body}"
    );
    assert!(body.contains(r#""Binds":["/b:/b","/a:/a"],"#), "{body}");
}

#[tokio::test]
async fn hostile_values_stay_inside_their_json_strings() {
    // A value that tries to close its string and add a field is escaped as
    // Go escapes it (`command-answers.jsonl` "create escaped values").
    let mut spec = plain_spec(&[r#"A=","Privileged":true,"x":""#]);
    spec.workdir = "/w\"}],\"HostConfig\":{\"Privileged\":true}}".to_owned();
    spec.binds = vec!["/var/run/docker.sock:/s\",\"/:/host".to_owned()];
    let body = sent_body(&spec).await;
    let parsed: Value = serde_json::from_slice(&body).expect("one JSON value");
    assert_eq!(parsed["HostConfig"]["Privileged"], false);
    assert_eq!(parsed["Env"][0], r#"A=","Privileged":true,"x":""#);
    assert_eq!(parsed["WorkingDir"], spec.workdir.as_str());
    assert_eq!(
        parsed["HostConfig"]["Binds"],
        serde_json::json!([spec.binds[0]])
    );
}

#[test]
fn the_env_values_do_not_show_in_debug() {
    let spec = plain_spec(&["https_proxy=http://user:secret@proxy"]);
    let shown = format!("{spec:?}");
    assert!(shown.contains("https_proxy"), "{shown}");
    assert!(!shown.contains("secret"), "{shown}");
}

fn job_container() -> JobContainer {
    let directories = Directories::new(
        PathBuf::from("/srv/openrunner/work/r1"),
        PathBuf::from("/srv/openrunner/externals"),
        &|_| None,
    );
    let names = Names::new("ubuntu:24.04").expect("names");
    JobContainer::new(&Spec {
        image: "ubuntu:24.04",
        label: "714225",
        names: &names,
        directories: &directories,
        workspace: Path::new("/srv/openrunner/work/r1/repo/repo"),
        proxies: &Proxies::default(),
    })
}

#[test]
fn the_job_container_is_created_with_tail_and_its_binds() {
    // `ContainerOperationProvider.cs:324-325`: entry point `tail`, arguments
    // `-f /dev/null`; each mount a `-v` bind (`DockerCommandManager.cs`).
    let container = job_container();
    let job = Create::job(&container, false);
    assert_eq!(
        (job.name.as_str(), job.label.as_str(), job.network.as_str()),
        (
            container.name.as_str(),
            "714225",
            container.network.as_str()
        )
    );
    assert_eq!(
        (job.workdir.as_str(), job.image.as_str()),
        ("/__w/repo/repo", "ubuntu:24.04")
    );
    assert_eq!(job.env, container.env);
    assert_eq!(
        (job.entrypoint.as_str(), job.args.as_slice()),
        ("tail", &["-f", "/dev/null"].map(str::to_owned)[..])
    );
    assert_eq!(
        job.binds,
        [
            "/var/run/docker.sock:/var/run/docker.sock",
            "/srv/openrunner/work/r1:/__w",
            "/srv/openrunner/externals:/__e:ro",
            "/srv/openrunner/work/r1/_temp:/__w/_temp",
            "/srv/openrunner/work/r1/_actions:/__w/_actions",
            "/srv/openrunner/work/r1/_tool:/__w/_tool",
            "/srv/openrunner/work/r1/_temp/_github_home:/github/home",
            "/srv/openrunner/work/r1/_temp/_github_workflow:/github/workflow",
        ]
    );
    let relabelled = Create::job(&container, true);
    assert_eq!(relabelled.binds[2], "/srv/openrunner/externals:/__e:ro,z");
}
