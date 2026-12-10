use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use openrunner_testkit::{UnixScript, new_dir};
use reqwest::Method;

use super::*;
use crate::api::request_target;
use crate::api::tests::{decode, lines, probe_status, socket, stderr, text};

/// The pull the probe made the CLI send (`exchanges.jsonl`).
const PULL_PATH: &str = "/images/create";
const PULL_QUERY: [(&str, &str); 2] = [("tag", "1"), ("fromImage", "docker.io/library/busybox")];

/// An answer as the probe's Python server writes it: the status line,
/// the headers, `Content-Length` and the body.
fn answer(status: &[u8], headers: &[(&str, &[u8])], body: &[u8]) -> Vec<u8> {
    let mut out = b"HTTP/1.1 ".to_vec();
    out.extend_from_slice(status);
    out.extend_from_slice(b"\r\n");
    for (name, value) in headers {
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(value);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
    out.extend_from_slice(body);
    out
}

fn ping_ok() -> Vec<u8> {
    answer(b"200 OK", &[("Api-Version", b"1.57")], b"")
}

fn replace(haystack: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = haystack;
    while let Some(at) = rest.windows(from.len()).position(|window| window == from) {
        out.extend_from_slice(&rest[..at]);
        out.extend_from_slice(to);
        rest = &rest[at + from.len()..];
    }
    out.extend_from_slice(rest);
    out
}

/// A socket path as the request URL names it.
fn escaped(socket: &[u8]) -> Vec<u8> {
    api::request_url(socket, b"")[b"http://".len()..].to_vec()
}

fn path_bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_bytes()
}

async fn pull(socket: &Path) -> Result<Response, DaemonError> {
    let daemon = Daemon::connect(socket).await.expect("a client");
    daemon
        .send(Method::POST, PULL_PATH, &PULL_QUERY, None)
        .await
}

/// The status code and CLI text of a refusal.
fn refused(result: Result<Response, DaemonError>) -> (u16, Vec<u8>) {
    match result {
        Err(DaemonError::Refused { code, text }) => (code, text),
        other => panic!("not a refusal: {other:?}"),
    }
}

fn cli_text(result: Result<Response, DaemonError>) -> Vec<u8> {
    refused(result).1
}

fn unreachable(result: Result<Response, DaemonError>) -> Vec<u8> {
    match result {
        Err(DaemonError::Unreachable(text)) => text,
        other => panic!("not an unreachable socket: {other:?}"),
    }
}

fn assert_text(printed: &[u8], expected: &[u8], case: &serde_json::Value) {
    assert_eq!(
        String::from_utf8_lossy(printed),
        String::from_utf8_lossy(expected),
        "{case}"
    );
    assert_eq!(printed, expected, "{case}");
}

fn pull_target(version: &str) -> Vec<u8> {
    request_target(&format!("/v{version}{PULL_PATH}"), &PULL_QUERY)
}

fn pull_line(version: &str) -> String {
    format!("POST {}", String::from_utf8_lossy(&pull_target(version)))
}

#[tokio::test]
async fn refusals_come_back_as_the_cli_printed_them() {
    let cases: Vec<_> = lines()
        .into_iter()
        .filter(|line| line.get("content_type").is_some())
        .collect();
    assert_eq!(cases.len(), 57);
    for case in cases {
        let code = u16::try_from(case["status"].as_u64().expect("a status")).expect("a code");
        let count = usize::try_from(case["repeat"].as_u64().expect("a count")).expect("a count");
        let body = decode(&case["body"]).repeat(count);
        let content_type = text(&case["content_type"]).as_bytes();
        let headers = [
            ("Api-Version", b"1.57".as_slice()),
            ("Content-Type", content_type),
        ];
        let script = UnixScript::start(vec![
            ping_ok(),
            answer(&probe_status(code), &headers, &body),
        ]);
        let (refused_code, printed) = refused(pull(script.path()).await);
        assert_eq!(refused_code, code, "{}", case["case"]);
        // The URL in the text names the socket escaped as a Go host.
        let expected = replace(
            &stderr(&case),
            &escaped(&socket()),
            &escaped(path_bytes(script.path())),
        );
        assert_text(&printed, &expected, &case["case"]);
        assert_eq!(
            script.request_lines(),
            ["HEAD /_ping".to_owned(), pull_line("1.57")],
            "{}",
            case["case"]
        );
    }
}

/// The ping answers of a version case: the HEAD, the GET when the HEAD
/// did not answer 200, then the pull's.
fn ping_answers(case: &serde_json::Value) -> Vec<Vec<u8>> {
    let code = u16::try_from(case["ping_status"].as_u64().expect("a status")).expect("a code");
    let mut headers = Vec::new();
    if let Some(version) = case["ping_version"].as_str() {
        headers.push(("Api-Version", version.as_bytes()));
    }
    let ping = answer(&probe_status(code), &headers, b"");
    let mut answers = vec![ping.clone()];
    if code != 200 {
        answers.push(ping);
    }
    answers.push(answer(b"200 OK", &[], b"{}"));
    answers
}

/// The requests the CLI sent, without the second ping round it makes after
/// a failed negotiation: `OpenRunner` pings once (plan.md decision).
fn one_ping_round(case: &serde_json::Value) -> Vec<String> {
    let requests: Vec<&str> = case["requests"]
        .as_array()
        .expect("requests")
        .iter()
        .map(text)
        .collect();
    let (last, pings) = requests.split_last().expect("a request");
    let first_round = pings
        .iter()
        .skip(1)
        .position(|request| *request == "HEAD /_ping")
        .map_or(pings.len(), |at| at + 1);
    let mut kept: Vec<String> = pings[..first_round]
        .iter()
        .map(|r| (*r).to_owned())
        .collect();
    kept.push((*last).to_owned());
    kept
}

#[tokio::test]
async fn versions_follow_the_ping_as_the_cli_chose_them() {
    let cases: Vec<_> = lines()
        .into_iter()
        .filter(|line| line.get("ping_status").is_some())
        .collect();
    assert_eq!(cases.len(), 13);
    for case in cases {
        let script = UnixScript::start(ping_answers(&case));
        pull(script.path()).await.expect("the pull");
        let sent: Vec<String> = script
            .request_lines()
            .iter()
            .map(|line| line.split('?').next().unwrap_or_default().to_owned())
            .collect();
        assert_eq!(sent, one_ping_round(&case), "{}", case["case"]);
        for request in script.requests() {
            let head = String::from_utf8_lossy(&request).to_ascii_lowercase();
            assert!(head.contains("\r\nhost: api.moby.localhost\r\n"), "{head}");
        }
    }
}

/// A path for a connection case of the probe, in `dir`.
fn crafted(dir: &Path, case: &str) -> PathBuf {
    let socket = dir.join("s");
    match case {
        "missing" => {}
        "refused" => drop(std::os::unix::net::UnixListener::bind(&socket).expect("bind")),
        "not a socket" => std::fs::write(&socket, b"").expect("a file"),
        "permission" => {
            drop(std::os::unix::net::UnixListener::bind(&socket).expect("bind"));
            std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o000))
                .expect("take the permissions");
        }
        "not a directory" => {
            std::fs::write(dir.join("plain"), b"").expect("a file");
            return dir.join("plain").join("s");
        }
        other => panic!("no connection case {other}"),
    }
    socket
}

#[tokio::test]
async fn unreachable_sockets_read_as_the_cli_printed_them() {
    let cases: Vec<_> = lines()
        .into_iter()
        .filter(|line| line.get("uid").is_some())
        .collect();
    assert_eq!(cases.len(), 5);
    for case in cases {
        let dir = Scratch(new_dir());
        let path = crafted(&dir.0, text(&case["case"]));
        let printed = unreachable(pull(&path).await);
        let expected = replace(
            &stderr(&case),
            text(&case["socket"]).as_bytes(),
            path_bytes(&path),
        );
        assert_text(&printed, &expected, &case["case"]);
    }
}

/// A case directory removed when the case ends, failed cases included.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("cannot remove {}: {error}", self.0.display());
        }
    }
}

/// The text for an empty refusal body names the status line.
fn empty_body_text(status: &str, socket: &Path) -> String {
    let url = api::request_url(path_bytes(socket), &pull_target("1.57"));
    format!(
        "request returned {status} for API route and version {}, check if the server supports the requested API version",
        String::from_utf8_lossy(&url)
    )
}

#[tokio::test]
async fn the_status_names_the_reason_the_engine_sent() {
    // Go `http.ReadResponse` keeps the reason from the wire as
    // `Response.Status`. For 413 the `http` crate names "Payload Too
    // Large" and Go's own table "Request Entity Too Large".
    for status in [
        "413 Payload Too Large",
        "413 Request Entity Too Large",
        "413 Anything",
        "500 Internal Server Error",
    ] {
        let refusal = answer(
            status.as_bytes(),
            &[("Content-Type", b"application/json")],
            b"",
        );
        let script = UnixScript::start(vec![ping_ok(), refusal]);
        let printed = cli_text(pull(script.path()).await);
        assert_eq!(
            String::from_utf8_lossy(&printed),
            empty_body_text(status, script.path())
        );
    }
}

#[tokio::test]
async fn an_endless_error_body_is_read_to_the_limit_only() {
    // The engine announces far more than it sends; reading past the limit
    // would end in a broken body instead of the CLI's text.
    let mut refusal = b"HTTP/1.1 500 Internal Server Error\r\nContent-Type: text/plain\r\nContent-Length: 1000000000\r\n\r\n".to_vec();
    refusal.extend(std::iter::repeat_n(b'x', 2 * BODY_LIMIT));
    let script = UnixScript::start(vec![ping_ok(), refusal]);
    let printed = cli_text(pull(script.path()).await);
    let url = api::request_url(path_bytes(script.path()), &pull_target("1.57"));
    assert_eq!(
        String::from_utf8_lossy(&printed),
        format!(
            "request returned 500 Internal Server Error with a message (> 1048576 bytes) for API route and version {}, check if the server supports the requested API version",
            String::from_utf8_lossy(&url)
        )
    );
}

#[tokio::test]
async fn paths_url_parsing_would_change_are_refused() {
    // Engine ids reach request paths; a `.` or `..` segment would send
    // another request than the one built.
    for path in [
        "/containers/../json",
        "/containers/./x/json",
        "/containers/../x?force=1/json",
        "/containers/x/..",
    ] {
        let script = UnixScript::start(vec![ping_ok()]);
        let daemon = Daemon::connect(script.path()).await.expect("a client");
        let result = daemon.send(Method::DELETE, path, &[], None).await;
        assert!(
            matches!(result, Err(DaemonError::Target(_))),
            "{path}: {result:?}"
        );
        assert_eq!(script.request_lines(), ["HEAD /_ping"], "{path}");
    }
}

#[tokio::test]
async fn a_json_body_goes_with_its_content_type() {
    let script = UnixScript::start(vec![ping_ok(), answer(b"201 Created", &[], b"{}")]);
    let daemon = Daemon::connect(script.path()).await.expect("a client");
    let body = br#"{"Name":"n"}"#.to_vec();
    let response = daemon
        .send(Method::POST, "/networks/create", &[], Some(body.clone()))
        .await
        .expect("the request");
    assert_eq!(response.status().as_u16(), 201);
    let requests = script.requests();
    let sent = String::from_utf8_lossy(&requests[1]).to_ascii_lowercase();
    assert!(
        sent.starts_with("post /v1.57/networks/create http/1.1\r\n"),
        "{sent}"
    );
    assert!(
        sent.contains("\r\ncontent-type: application/json\r\n"),
        "{sent}"
    );
    assert!(requests[1].ends_with(&body), "{sent}");
}

/// The value of the header `name` in a raw request.
pub(crate) fn header(request: &[u8], name: &str) -> Option<String> {
    let text = String::from_utf8_lossy(request);
    let head = text.split("\r\n\r\n").next().unwrap_or_default();
    head.split("\r\n").skip(1).find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name)
            .then(|| value.trim().to_owned())
    })
}

/// Go's client announces a zero length for `POST`, `PUT` and `PATCH`
/// without a body and none for other methods (`net/http/transfer.go`,
/// `shouldSendContentLength`); the CLI's pull carried `Content-Length: 0`
/// (measured against a stand-in engine).
#[tokio::test]
async fn a_request_without_a_body_announces_the_length_go_sends() {
    let cases = [
        (Method::POST, Some("0")),
        (Method::PUT, Some("0")),
        (Method::PATCH, Some("0")),
        (Method::GET, None),
        (Method::DELETE, None),
    ];
    for (method, expected) in cases {
        let script = UnixScript::start(vec![ping_ok(), answer(b"204 No Content", &[], b"")]);
        let daemon = Daemon::connect(script.path()).await.expect("a client");
        daemon
            .send(method.clone(), "/containers/c/start", &[], None)
            .await
            .expect("the request");
        let requests = script.requests();
        assert_eq!(
            header(&requests[1], "content-length").as_deref(),
            expected,
            "{method}"
        );
    }
}

#[tokio::test]
async fn a_connection_closed_without_an_answer_is_a_transport_failure() {
    let script = UnixScript::start(vec![ping_ok(), Vec::new()]);
    let result = pull(script.path()).await;
    assert!(
        matches!(result, Err(DaemonError::Transport(_))),
        "{result:?}"
    );
}

/// The socket the docker CLI reached for each `DOCKER_HOST`, measured with
/// `docker version` on the test machine (plan.md 2.8-4, 88-2).
#[test]
fn docker_host_names_the_socket_the_cli_reaches() {
    let reached = [
        (None, "/var/run/docker.sock"),
        (Some(""), "/var/run/docker.sock"),
        (Some("unix://"), "/var/run/docker.sock"),
        (Some("unix://  "), "/var/run/docker.sock"),
        (Some("unix:///var/run/docker.sock"), "/var/run/docker.sock"),
        (
            Some(" unix:///var/run/docker.sock "),
            "/var/run/docker.sock",
        ),
        (
            Some("\tunix:///var/run/docker.sock"),
            "/var/run/docker.sock",
        ),
        // The CLI dialed `var/run/docker.sock` and `/nonexistent.sock`.
        (Some("unix://var/run/docker.sock"), "var/run/docker.sock"),
        (Some("unix:///nonexistent.sock"), "/nonexistent.sock"),
        // The CLI dialed the query as part of the path.
        (
            Some("unix:///var/run/docker.sock?x=1"),
            "/var/run/docker.sock?x=1",
        ),
    ];
    for (host, socket) in reached {
        assert_eq!(socket_path(host), Ok(PathBuf::from(socket)), "{host:?}");
    }
}

/// The values the CLI did not read as a Unix socket: TCP, SSH and file
/// descriptor addresses, a bare path (the CLI read it as TCP), an upper
/// case scheme and a second scheme after `unix://`.
#[test]
fn a_docker_host_that_names_no_unix_socket_is_refused() {
    for host in [
        "tcp://127.0.0.1:1",
        "ssh://nobody@127.0.0.1:1",
        "fd://",
        "/var/run/docker.sock",
        "UNIX:///var/run/docker.sock",
        "unix://tcp://x",
    ] {
        assert_eq!(socket_path(Some(host)), Err(HostError), "{host:?}");
    }
}

/// Set for the child run of [`the_engine_is_reached_without_a_trust_store`].
#[cfg(target_os = "linux")]
const NO_TRUST_STORE: &str = "OPENRUNNER_TEST_NO_TRUST_STORE";

/// The child half: connects and pings when its parent set
/// [`NO_TRUST_STORE`], and does nothing in a plain run.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn connects_in_a_child_without_a_trust_store() {
    if std::env::var_os(NO_TRUST_STORE).is_none() {
        return;
    }
    let script = UnixScript::start(vec![ping_ok()]);
    Daemon::connect(script.path())
        .await
        .expect("a client without a trust store");
    assert_eq!(script.request_lines(), ["HEAD /_ping"]);
}

/// The socket carries no TLS, so the system certificates, which the
/// variables below point at missing files, play no part.
#[cfg(target_os = "linux")]
#[test]
fn the_engine_is_reached_without_a_trust_store() {
    let out = std::process::Command::new(std::env::current_exe().expect("the test binary"))
        .args([
            "--exact",
            "daemon::tests::connects_in_a_child_without_a_trust_store",
        ])
        .env(NO_TRUST_STORE, "1")
        .env("SSL_CERT_FILE", "/nonexistent/openrunner/ca.pem")
        .env("SSL_CERT_DIR", "/nonexistent/openrunner")
        .output()
        .expect("the child run");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stdout}{stderr}");
    assert!(stdout.contains("test result: ok. 1 passed"), "{stdout}");
}
