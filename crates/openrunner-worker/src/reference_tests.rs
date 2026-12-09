use super::*;

/// `docker pull` for each case against a stand-in daemon
/// (`tools/capture/docker_refprobe.py`); the first line names the client.
const REFERENCES: &str = include_str!("../../../tests/fixtures/docker/references.jsonl");
/// The runner's commands and the engine API exchanges behind them, with
/// real pulls from Docker Hub (`tools/capture/docker_sequence.sh`).
const COMMANDS: &str = include_str!("../../../tests/fixtures/docker/commands.jsonl");
const EXCHANGES: &str = include_str!("../../../tests/fixtures/docker/exchanges.jsonl");

fn json_lines(text: &str) -> Vec<serde_json::Value> {
    text.lines()
        .map(|line| serde_json::from_str(line).expect("a JSON line"))
        .collect()
}

fn text(value: &serde_json::Value) -> &str {
    value.as_str().expect("a string")
}

/// The `fromImage` and `tag` query pairs of the `POST .../images/create`
/// requests in `requests`.
fn pull_queries<'a>(
    requests: impl Iterator<Item = &'a serde_json::Value>,
) -> Vec<serde_json::Value> {
    requests
        .filter(|request| {
            request["method"] == "POST" && text(&request["path"]).ends_with("/images/create")
        })
        .map(|request| request["query"].clone())
        .collect()
}

fn query(pull: &Pull) -> serde_json::Value {
    serde_json::json!([["fromImage", pull.from_image], ["tag", pull.tag]])
}

/// The stdout of a pull the engine answered with an empty stream.
fn quiet_stdout(pull: &Pull) -> String {
    let first = if pull.default_tag {
        format!("{DEFAULT_TAG_LINE}\n")
    } else {
        String::new()
    };
    format!("{first}{}\n", pull.reference)
}

fn check_accepted(case: &serde_json::Value, image: &str) {
    let pull = pull(image).unwrap_or_else(|error| panic!("{image:?} refused: {error}"));
    assert_eq!(
        quiet_stdout(&pull),
        text(&case["stdout"]),
        "stdout of {image:?}"
    );
    let requests = case["requests"].as_array().expect("requests");
    assert_eq!(
        pull_queries(requests.iter()),
        vec![query(&pull)],
        "query of {image:?}"
    );
}

fn check_refused(case: &serde_json::Value, image: &str) {
    let error = pull(image).expect_err(image);
    assert_eq!(
        format!("{error}\n"),
        text(&case["stderr"]),
        "stderr of {image:?}"
    );
    assert_eq!(
        case["requests"],
        serde_json::json!([]),
        "{image:?} reached the engine"
    );
}

/// Every reference the CLI read: the lines it printed, the query it sent,
/// or the error it printed without asking the engine. A reference that
/// starts with `-` is a flag to the CLI (exit 125) and is not read.
#[test]
fn every_reference_reads_as_the_docker_cli_reads_it() {
    let cases = json_lines(REFERENCES);
    assert_eq!(cases[0]["client"]["GoVersion"], "go1.27.4");
    let mut read = 0;
    for case in &cases[1..] {
        let image = text(&case["ref"]);
        match case["code"].as_i64() {
            Some(0) => check_accepted(case, image),
            Some(1) => check_refused(case, image),
            code => {
                assert!(
                    image.starts_with('-') && code == Some(125),
                    "{image:?}: {code:?}"
                );
                continue;
            }
        }
        read += 1;
    }
    assert_eq!(read, 203);
}

/// The pulls of the runner's sequence went to Docker Hub: the query each
/// sent, and for a found image the first and last lines the CLI printed.
#[test]
fn the_recorded_hub_pulls_send_the_recorded_queries() {
    let commands = json_lines(COMMANDS);
    let pulls: Vec<_> = commands
        .iter()
        .filter(|command| command["args"][1] == "pull")
        .collect();
    let exchanges = json_lines(EXCHANGES);
    let queries = pull_queries(exchanges.iter().map(|exchange| &exchange["request"]));
    assert_eq!(pulls.len(), 7);
    assert_eq!(queries.len(), pulls.len());
    for (command, recorded) in pulls.iter().zip(&queries) {
        let image = text(&command["args"][2]);
        let pull = pull(image).unwrap_or_else(|error| panic!("{image:?} refused: {error}"));
        assert_eq!(&query(&pull), recorded, "query of {image:?}");
        if command["code"] == 0 {
            let stdout = text(&command["stdout"]);
            assert_eq!(
                stdout.starts_with(DEFAULT_TAG_LINE),
                pull.default_tag,
                "{image:?}"
            );
            assert_eq!(
                stdout.lines().last(),
                Some(pull.reference.as_str()),
                "{image:?}"
            );
        }
    }
}

/// A job message can carry bytes no command line can: the patterns hold no
/// control character, so the reference is refused (`regexp.go`).
#[test]
fn a_control_character_is_an_invalid_format() {
    for image in ["busy\0box", "busybox:1\0", "\0", "busybox\r"] {
        assert_eq!(pull(image), Err(ReferenceError::InvalidFormat), "{image:?}");
    }
}

/// U+A7DD has a lower case only from Unicode 18; the CLI's Go (Unicode 17)
/// leaves the name as it is, so the name is not uppercase but invalid
/// (`ParseNormalizedNamed`, then `Parse`).
#[test]
fn a_character_newer_than_go_tables_is_an_invalid_format() {
    assert_eq!(pull("a\u{a7dd}"), Err(ReferenceError::InvalidFormat));
}
