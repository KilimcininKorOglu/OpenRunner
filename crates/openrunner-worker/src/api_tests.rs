use base64::Engine as _;

use super::*;

/// `docker pull busybox:1` against a stand-in engine that refused the pull
/// with a crafted answer, pinged with a crafted `Api-Version`, or was not
/// reachable (`tools/capture/docker_errprobe.py`); the first line names
/// the client and the socket path.
const ANSWERS: &str = include_str!("../../../tests/fixtures/docker/engine-answers.jsonl");

pub(crate) fn lines() -> Vec<serde_json::Value> {
    ANSWERS
        .lines()
        .map(|line| serde_json::from_str(line).expect("a JSON line"))
        .collect()
}

pub(crate) fn text(value: &serde_json::Value) -> &str {
    value.as_str().expect("a string")
}

pub(crate) fn decode(value: &serde_json::Value) -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(text(value))
        .expect("base64")
}

/// The stderr the CLI printed, without its line break.
pub(crate) fn stderr(case: &serde_json::Value) -> Vec<u8> {
    let mut error = decode(&case["stderr"]);
    assert_eq!(error.pop(), Some(b'\n'), "line break of {}", case["case"]);
    error
}

/// The status line the probe's Python server wrote: the code and the
/// `http.HTTPStatus` phrase, empty for a code Python does not know.
pub(crate) fn probe_status(code: u16) -> Vec<u8> {
    let phrase = match code {
        200 => "OK",
        404 => "Not Found",
        409 => "Conflict",
        418 => "I'm a Teapot",
        500 => "Internal Server Error",
        _ => "",
    };
    format!("{code} {phrase}").into_bytes()
}

/// The pull request the CLI sent, as `exchanges.jsonl` records it; the
/// query is given out of order.
fn pull_target() -> Vec<u8> {
    request_target(
        "/v1.57/images/create",
        &[("tag", "1"), ("fromImage", "docker.io/library/busybox")],
    )
}

pub(crate) fn socket() -> Vec<u8> {
    text(&lines()[0]["socket"]).as_bytes().to_vec()
}

#[test]
fn refusals_read_as_the_cli_printed_them() {
    let url = request_url(&socket(), &pull_target());
    let cases: Vec<_> = lines()
        .into_iter()
        .filter(|line| line.get("content_type").is_some())
        .collect();
    assert_eq!(cases.len(), 57);
    for case in cases {
        let code = u16::try_from(case["status"].as_u64().expect("a status")).expect("a code");
        let unit = decode(&case["body"]);
        let body = unit
            .repeat(usize::try_from(case["repeat"].as_u64().expect("a count")).expect("a count"));
        let content_type = text(&case["content_type"]);
        let status = probe_status(code);
        let refusal = Refusal {
            status: &status,
            code,
            content_type: (!content_type.is_empty()).then_some(content_type.as_bytes()),
            body: &body[..body.len().min(BODY_LIMIT)],
        };
        assert_eq!(
            String::from_utf8_lossy(&refusal_text(&refusal, &url)),
            String::from_utf8_lossy(&stderr(&case)),
            "{}",
            case["case"]
        );
        assert_eq!(
            refusal_text(&refusal, &url),
            stderr(&case),
            "{}",
            case["case"]
        );
    }
}

#[test]
fn a_body_one_byte_short_of_the_limit_is_the_message() {
    // `LimitedReader` leaves N at 1, so `checkResponseErr` reads the body
    // as the message.
    let body = vec![b'x'; BODY_LIMIT - 1];
    let refusal = Refusal {
        status: b"500 Internal Server Error",
        code: 500,
        content_type: Some(b"text/plain"),
        body: &body,
    };
    let mut expected = b"Error response from daemon: ".to_vec();
    expected.extend_from_slice(&body);
    assert_eq!(refusal_text(&refusal, b"http://x/"), expected);
}

#[test]
fn a_deep_json_body_stops_at_the_depth_limit() {
    // The recorded CLI stops at the 10001st open array ("past depth
    // limit"), so a deeper body that closes again stops there too.
    let mut body = vec![b'['; 100_000];
    body.extend(vec![b']'; 100_000]);
    let refusal = Refusal {
        status: b"500 Internal Server Error",
        code: 500,
        content_type: Some(b"application/json"),
        body: &body,
    };
    assert_eq!(
        refusal_text(&refusal, b"http://x/"),
        b"error reading JSON: exceeded max depth"
    );
}

#[test]
fn the_version_follows_the_ping_as_the_cli_chose_it() {
    let cases: Vec<_> = lines()
        .into_iter()
        .filter(|line| line["ping_status"] == 200)
        .collect();
    assert_eq!(cases.len(), 12);
    for case in cases {
        let request = case["requests"]
            .as_array()
            .expect("requests")
            .iter()
            .map(text)
            .find_map(|request| request.strip_prefix("POST /v"))
            .and_then(|rest| rest.strip_suffix("/images/create"))
            .expect("the pull request");
        let header = case["ping_version"].as_str().map(str::as_bytes);
        assert_eq!(
            ApiVersion::negotiate(header).to_string(),
            request,
            "{}",
            case["case"]
        );
    }
}

#[test]
fn hostile_versions_leave_the_clients_own() {
    // `strconv.Atoi` refuses a number beyond 64 bits, an empty part and
    // anything but an optional sign and decimal digits.
    for header in [
        "1.99999999999999999999",
        "1.",
        ".57",
        "1. 41",
        "1.4_1",
        "-1.41",
        "\u{ff11}.41",
        "1.41\u{a0}",
    ] {
        assert_eq!(
            ApiVersion::negotiate(Some(header.as_bytes())),
            ApiVersion::MAX,
            "{header:?}"
        );
    }
    assert_eq!(ApiVersion::negotiate(Some(b"1.\xff")), ApiVersion::MAX);
    // `strconv.Atoi` takes a plus sign.
    assert_eq!(ApiVersion::negotiate(Some(b"+1.+41")).to_string(), "1.41");
}

#[test]
fn unreachable_sockets_read_as_the_cli_printed_them() {
    let cases: Vec<_> = lines()
        .into_iter()
        .filter(|line| line.get("uid").is_some())
        .collect();
    assert_eq!(cases.len(), 5);
    for case in cases {
        let why = match text(&case["case"]) {
            "missing" => Unreachable::Missing,
            "permission" => Unreachable::Permission,
            _ => Unreachable::Other,
        };
        assert_eq!(
            unreachable_text(why, text(&case["socket"]).as_bytes()),
            stderr(&case),
            "{}",
            case["case"]
        );
    }
}

#[test]
fn urls_escape_as_go_escapes_them() {
    // `shouldEscape`: a host keeps the sub-delimiters, `:`, `[`, `]`, `<`,
    // `>` and `"`, and escapes `/`, `?`, `@`, spaces and bytes from 0x80.
    assert_eq!(
        request_url(b"/run/a b@c[d]!<\"x\">?\xc3", b"/"),
        b"http://%2Frun%2Fa%20b%40c[d]!<\"x\">%3F%C3/"
    );
    // A path keeps every reserved character but `?`.
    assert_eq!(
        request_target("/v1.57/a$&+,/:;=@?b #%", &[]),
        b"/v1.57/a$&+,/:;=@%3Fb%20%23%25"
    );
    // A query component escapes everything reserved; a space is `+`.
    assert_eq!(
        request_target("/x", &[("b", "a b/c+d~"), ("a", "1"), ("b", "2")]),
        b"/x?a=1&b=a+b%2Fc%2Bd~&b=2"
    );
}

#[test]
fn status_texts_are_sorted_for_the_search() {
    assert!(STATUS_TEXTS.windows(2).all(|pair| pair[0].0 < pair[1].0));
    assert_eq!(status_text(413), "Request Entity Too Large");
    assert_eq!(status_text(306), "");
}
