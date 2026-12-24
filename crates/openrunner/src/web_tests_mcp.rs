//! The MCP server through its HTTP path. The expected answers are those of the
//! protocol, version 2026-07-28.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

use super::*;
use crate::app_connect::PAGE;
use crate::mcp_tools::TOOLS;

const MCP: &str = "/mcp";
const VERSION: &str = "2026-07-28";
const VERSION_FIELD: &str = "io.modelcontextprotocol/protocolVersion";
const CAPABILITIES_FIELD: &str = "io.modelcontextprotocol/clientCapabilities";
const SERVER_FIELD: &str = "io.modelcontextprotocol/serverInfo";

type Headers = Vec<(&'static str, String)>;

/// A request with the fields that every one needs.
fn message(method: &str, params: Value) -> Value {
    let mut params = params;
    params["_meta"] = json!({ VERSION_FIELD: VERSION, CAPABILITIES_FIELD: {} });
    json!({ "jsonrpc": "2.0", "id": 7, "method": method, "params": params })
}

fn tool_call(name: &str, arguments: &Value) -> Value {
    message(
        "tools/call",
        json!({ "name": name, "arguments": arguments }),
    )
}

/// The headers a client sends with `message`.
fn headers_of(message: &Value) -> Headers {
    let mut headers = vec![
        ("authorization", format!("Bearer {MCP_TOKEN}")),
        ("content-type", "application/json".to_owned()),
        ("mcp-protocol-version", VERSION.to_owned()),
        (
            "mcp-method",
            message["method"].as_str().unwrap_or_default().to_owned(),
        ),
    ];
    if let Some(name) = message["params"]["name"].as_str() {
        headers.push(("mcp-name", name.to_owned()));
    }
    headers
}

fn without(headers: &Headers, name: &str) -> Headers {
    let kept = headers.iter().filter(|(known, _)| *known != name);
    kept.cloned().collect()
}

fn with(headers: &Headers, name: &'static str, value: &str) -> Headers {
    let mut headers = without(headers, name);
    headers.push((name, value.to_owned()));
    headers
}

fn post(server: &Server, headers: &Headers, body: impl Into<String>) -> RequestBuilder {
    let mut request = server.request(Method::POST, MCP).body(body.into());
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    request
}

/// The answer to `message`, sent as a client does.
async fn ask(server: &Server, message: &Value) -> (u16, Value) {
    let request = post(server, &headers_of(message), message.to_string());
    let (status, _, answer) = send(request).await;
    (status, answer)
}

/// Whether the tool refused and what it answered.
async fn call(server: &Server, name: &str, arguments: &Value) -> (bool, Value) {
    let (status, answer) = ask(server, &tool_call(name, arguments)).await;
    assert_eq!((status, &answer["id"]), (200, &json!(7)), "{name}");
    let result = &answer["result"];
    assert_eq!(result["resultType"], "complete", "{name}");
    assert_eq!(result["content"][0]["type"], "text", "{name}");
    let text = result["content"][0]["text"].as_str().unwrap();
    (
        result["isError"].as_bool().unwrap(),
        serde_json::from_str(text).unwrap(),
    )
}

async fn done(server: &Server, name: &str, arguments: &Value) -> Value {
    let (refused, answer) = call(server, name, arguments).await;
    assert!(!refused, "{name}: {answer}");
    answer
}

async fn refused_by(server: &Server, name: &str, arguments: &Value) -> Value {
    let (refused, answer) = call(server, name, arguments).await;
    assert!(refused, "{name}: {answer}");
    answer
}

#[tokio::test(flavor = "current_thread")]
async fn a_client_finds_the_server_and_its_tools() {
    Server::run(async |server| {
        let mut discover = message("server/discover", json!({}));
        discover["id"] = json!("a text");
        let (status, answer) = ask(&server, &discover).await;
        assert_eq!((status, &answer["id"]), (200, &json!("a text")));
        assert_eq!(answer["jsonrpc"], "2.0");
        let found = &answer["result"];
        assert_eq!(found["resultType"], "complete");
        assert_eq!(found["supportedVersions"], json!([VERSION]));
        assert!(found["capabilities"]["tools"].is_object());
        assert!(found["ttlMs"].is_u64());
        assert_eq!(found["cacheScope"], "private");
        assert_eq!(found["_meta"][SERVER_FIELD]["name"], "openrunner");

        let list = message("tools/list", json!({}));
        let (status, answer) = ask(&server, &list).await;
        let listed = &answer["result"];
        assert_eq!((status, &listed["resultType"]), (200, &json!("complete")));
        assert!(listed["ttlMs"].is_u64());
        assert_eq!(listed["cacheScope"], "private");
        for tool in listed["tools"].as_array().unwrap() {
            assert_ne!(tool["name"].as_str().unwrap(), "");
            assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
        }
        assert_eq!(ask(&server, &list).await.1, answer);
    })
    .await;
}

/// Everything the web interface does can be done here too, except what is
/// about its own login. A new path of the web interface needs a line here.
#[test]
fn each_path_of_the_web_interface_has_its_tools() {
    fn tools(path: &Guarded) -> &'static [&'static str] {
        match path {
            Guarded::Session => &[],
            Guarded::Status => &["get_status"],
            Guarded::Jobs => &["list_jobs"],
            Guarded::Job(_) => &["get_job"],
            Guarded::Log(..) => &["get_step_log"],
            Guarded::Summary(..) => &["get_step_summary"],
            Guarded::Cancel(_) => &["cancel_job"],
            Guarded::Restart => &["restart_service"],
            Guarded::Settings => &["get_settings", "change_settings"],
            Guarded::Operation => &["get_operation"],
            Guarded::Start(Start::AddRegistration) => &["add_registration"],
            Guarded::Start(Start::RemoveRegistration) => &["remove_registration"],
            Guarded::Start(Start::Update) => &["install_update"],
            Guarded::ConnectApp => &["connect_github_app"],
            Guarded::Start(Start::App) => &["finish_github_app_connection"],
        }
    }
    let text = String::new;
    let mut expected: Vec<&str> = [
        Guarded::Session,
        Guarded::Status,
        Guarded::Jobs,
        Guarded::Job(text()),
        Guarded::Log(text(), text()),
        Guarded::Summary(text(), text()),
        Guarded::Cancel(text()),
        Guarded::Restart,
        Guarded::Settings,
        Guarded::Operation,
        Guarded::Start(Start::AddRegistration),
        Guarded::Start(Start::RemoveRegistration),
        Guarded::Start(Start::Update),
        Guarded::ConnectApp,
        Guarded::Start(Start::App),
    ]
    .iter()
    .flat_map(tools)
    .copied()
    .collect();
    let mut names: Vec<&str> = TOOLS.iter().map(|tool| tool.name).collect();
    expected.sort_unstable();
    names.sort_unstable();
    assert_eq!(names, expected);
}

/// A value of the type that `schema` names.
fn example(schema: &Value) -> Value {
    match schema["type"].as_str().unwrap() {
        "string" => json!("x"),
        "integer" => json!(1),
        "boolean" => json!(false),
        "object" => json!({}),
        other => panic!("{other}"),
    }
}

/// A model fills the arguments from the schema alone.
#[tokio::test(flavor = "current_thread")]
async fn each_tool_takes_the_arguments_of_its_schema_and_no_others() {
    Server::run(async |server| {
        let wrong = json!({ "error": "bad_request" });
        for tool in TOOLS.iter().map(crate::mcp_tools::Tool::shown) {
            let name = tool["name"].as_str().unwrap();
            let schema = &tool["inputSchema"];
            let mut whole = json!({});
            for (key, property) in schema["properties"].as_object().into_iter().flatten() {
                whole[key] = example(property);
            }
            let mut more = whole.clone();
            more["no_such_argument"] = json!(true);
            assert_eq!(refused_by(&server, name, &more).await, wrong, "{name}");
            for key in schema["required"].as_array().into_iter().flatten() {
                let mut less = whole.clone();
                less.as_object_mut().unwrap().remove(key.as_str().unwrap());
                let answer = refused_by(&server, name, &less).await;
                assert_eq!(answer, wrong, "{name} without {key}");
            }
            let (_, answer) = call(&server, name, &whole).await;
            assert_ne!(answer, wrong, "{name}");
        }
    })
    .await;
}

/// Neither a wrong token nor the session of the admin opens MCP, and the
/// token opens nothing else.
#[tokio::test(flavor = "current_thread")]
async fn only_the_token_opens_mcp_and_it_opens_nothing_else() {
    Server::run(async |server| {
        let pair = server.cookie().await;
        let (_job, path, told) = server.running_job().await;
        let id = path.split('/').nth(3).unwrap();
        let cancel = tool_call("cancel_job", &json!({ "job": id }));
        let right = headers_of(&cancel);
        let none = without(&right, "authorization");
        let longer = format!("Bearer {MCP_TOKEN}x");
        let mut refused = vec![none.clone(), with(&none, "cookie", &pair)];
        for value in [
            "",
            "Bearer",
            "Bearer ",
            "Bearer wrong",
            longer.as_str(),
            MCP_TOKEN,
            &format!("Basic {MCP_TOKEN}"),
            &format!("Bearer {}", TokenHash::of(MCP_TOKEN)),
        ] {
            refused.push(with(&right, "authorization", value));
        }
        let mut twice = right.clone();
        twice.push(("authorization", "Bearer wrong".to_owned()));
        refused.push(twice);
        for headers in refused {
            let (status, answered, body) = send(post(&server, &headers, cancel.to_string())).await;
            let shown = (status, body);
            assert_eq!(
                shown,
                (401, json!({ "error": "wrong_token" })),
                "{headers:?}"
            );
            assert_eq!(answered[header::WWW_AUTHENTICATE], "Bearer");
        }
        assert_eq!(*told.borrow(), Stop::Run);

        let bearer = format!("Bearer {MCP_TOKEN}");
        for path in ["/api/session", "/api/status", SETTINGS] {
            let request = server.request(Method::GET, path);
            let request = request.header(header::AUTHORIZATION, &bearer);
            assert_eq!(refusal(request).await, refused_with(401, "signed_out"));
        }

        // The name of the scheme has no case.
        let lower = with(&right, "authorization", &format!("bearer {MCP_TOKEN}"));
        let request = post(&server, &lower, cancel.to_string());
        assert_eq!(send(request).await.0, 200);
        assert_eq!(*told.borrow(), Stop::Cancel);
    })
    .await;
}

/// A page of another site can be made to send requests to this host, and a
/// name can be pointed at it.
#[tokio::test(flavor = "current_thread")]
async fn mcp_answers_no_page_of_another_site() {
    Server::run(async |server| {
        let restart = tool_call("restart_service", &json!({}));
        let headers = headers_of(&restart);
        let other_port = format!("http://127.0.0.1:{}", server.address.port() ^ 1);
        for origin in ["null", "https://attacker.example", other_port.as_str(), ""] {
            let request = post(
                &server,
                &with(&headers, "origin", origin),
                restart.to_string(),
            );
            let refused = refusal(request).await;
            assert_eq!(refused, refused_with(403, "wrong_origin"), "{origin}");
        }
        for host in ["attacker.example", "localhost"] {
            let request = post(&server, &with(&headers, "host", host), restart.to_string());
            let refused = refusal(request).await;
            assert_eq!(refused, refused_with(403, "unknown_host"), "{host}");
        }
        assert!(!*server.requested.borrow());

        let status = tool_call("get_status", &json!({}));
        for origin in [server.own_origin(), URL.to_owned()] {
            let headers = with(&headers_of(&status), "origin", &origin);
            let request = post(&server, &headers, status.to_string());
            assert_eq!(send(request).await.0, 200, "{origin}");
        }
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn without_its_secret_each_half_is_not_there() {
    let no_token = Config {
        mcp_token_hash: None,
        ..config()
    };
    Server::run_as(&no_token, true, async |server| {
        let status = tool_call("get_status", &json!({}));
        let request = post(&server, &headers_of(&status), status.to_string());
        assert_eq!(refusal(request).await, refused_with(404, "not_found"));
        let request = server.request(Method::GET, MCP);
        assert_eq!(refusal(request).await, refused_with(404, "not_found"));
        assert_eq!(send(server.login(PASSWORD)).await.0, 200);
    })
    .await;
    let no_login = Config {
        web_admin_password_hash: None,
        ..config()
    };
    Server::run_as(&no_login, true, async |server| {
        for path in ["/", "/app.js", SESSION, "/api/status"] {
            let refused = refusal(server.request(Method::GET, path)).await;
            assert_eq!(refused, refused_with(404, "not_found"), "{path}");
        }
        let refused = refusal(server.login(PASSWORD)).await;
        assert_eq!(refused, refused_with(404, "not_found"));
        let status = done(&server, "get_status", &json!({})).await;
        assert_eq!(status["version"], env!("CARGO_PKG_VERSION"));
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn mcp_takes_only_small_json_that_is_posted() {
    Server::run(async |server| {
        let status = tool_call("get_status", &json!({}));
        let headers = headers_of(&status);
        for method in [Method::GET, Method::DELETE, Method::PUT] {
            let mut request = server.request(method.clone(), MCP);
            for (name, value) in &headers {
                request = request.header(*name, value);
            }
            let (code, answered, _) = send(request).await;
            assert_eq!(code, 405, "{method}");
            assert_eq!(answered[header::ALLOW], "POST", "{method}");
        }
        let form = with(&headers, "content-type", "text/plain");
        let refused = refusal(post(&server, &form, status.to_string())).await;
        assert_eq!(refused, refused_with(415, "not_json"));
        let long = " ".repeat(64 * 1024 + 1);
        let refused = refusal(post(&server, &headers, long)).await;
        assert_eq!(refused, refused_with(413, "too_large"));
    })
    .await;
}

/// The status and the code of the error for `body`, and whether the error
/// names the request.
async fn fault(server: &Server, headers: &Headers, body: &str) -> (u16, i64, bool) {
    let (status, _, answer) = send(post(server, headers, body)).await;
    assert_eq!(answer["jsonrpc"], "2.0", "{body}");
    assert!(answer.get("result").is_none(), "{body}");
    let named = answer.get("id") == Some(&json!(7));
    assert!(named || answer.get("id").is_none(), "{body}: {answer}");
    let code = answer["error"]["code"].as_i64().unwrap();
    assert!(answer["error"]["message"].is_string(), "{body}");
    (status, code, named)
}

#[tokio::test(flavor = "current_thread")]
async fn a_body_that_is_no_request_is_refused() {
    Server::run(async |server| {
        let status = tool_call("get_status", &json!({}));
        let headers = headers_of(&status);
        let changed = |key: &str, value: Value| {
            let mut body = status.clone();
            body[key] = value;
            body.to_string()
        };
        assert_eq!(fault(&server, &headers, "{").await, (400, -32700, false));
        assert_eq!(fault(&server, &headers, "").await, (400, -32700, false));
        for body in [
            format!("[{status}]"),
            "\"tools/list\"".to_owned(),
            "{}".to_owned(),
            changed("jsonrpc", json!("1.0")),
            changed("method", json!(1)),
            changed("id", Value::Null),
            changed("id", json!(1.5)),
            changed("id", json!({})),
        ] {
            let refused = fault(&server, &headers, &body).await;
            assert_eq!(refused, (400, -32600, false), "{body}");
        }
    })
    .await;
}

/// A proxy may decide by the headers, so they must tell what the body does.
#[tokio::test(flavor = "current_thread")]
async fn a_request_whose_headers_tell_something_else_is_refused_and_not_carried_out() {
    Server::run(async |server| {
        let restart = tool_call("restart_service", &json!({}));
        let right = headers_of(&restart);
        for headers in [
            without(&right, "mcp-protocol-version"),
            with(&right, "mcp-protocol-version", "2025-11-25"),
            without(&right, "mcp-method"),
            with(&right, "mcp-method", "tools/list"),
            with(&right, "mcp-method", "Tools/Call"),
            without(&right, "mcp-name"),
            with(&right, "mcp-name", "get_status"),
            with(&right, "mcp-name", "=?base64?Z2V0X3N0YXR1cw==?="),
            with(&right, "mcp-name", "=?base64?***?="),
        ] {
            let refused = fault(&server, &headers, &restart.to_string()).await;
            assert_eq!(refused, (400, -32020, true), "{headers:?}");
        }
        assert!(!*server.requested.borrow());

        // The base64 of the name.
        let headers = with(&right, "mcp-name", "=?base64?cmVzdGFydF9zZXJ2aWNl?=");
        let request = post(&server, &headers, restart.to_string());
        assert_eq!(send(request).await.0, 200);
        assert!(*server.requested.borrow());
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_request_that_the_server_cannot_read_or_does_not_know_is_refused() {
    Server::run(async |server| {
        let mut no_params = message("tools/list", json!({}));
        no_params.as_object_mut().unwrap().remove("params");
        let mut no_version = message("tools/list", json!({}));
        no_version["params"]["_meta"] = json!({ CAPABILITIES_FIELD: {} });
        let mut no_capabilities = message("tools/list", json!({}));
        no_capabilities["params"]["_meta"] = json!({ VERSION_FIELD: VERSION });
        for (body, status, code) in [
            (no_params, 400, -32602),
            (no_version, 400, -32602),
            (no_capabilities, 400, -32602),
            (message("tools/list", json!({ "cursor": "x" })), 400, -32602),
            (message("tools/call", json!({})), 400, -32602),
            (tool_call("no_such_tool", &json!({})), 400, -32602),
            (tool_call("get_status", &json!([])), 400, -32602),
            (message("resources/list", json!({})), 404, -32601),
            (message("ping", json!({})), 404, -32601),
        ] {
            let refused = fault(&server, &headers_of(&body), &body.to_string()).await;
            assert_eq!(refused, (status, code, true), "{body}");
        }
    })
    .await;
}

/// The error is all that a client of another version can show its reader.
#[tokio::test(flavor = "current_thread")]
async fn a_client_of_another_version_is_told_the_one_it_needs() {
    Server::run(async |server| {
        let mut other = tool_call("restart_service", &json!({}));
        other["params"]["_meta"][VERSION_FIELD] = json!("2025-11-25");
        let headers = with(&headers_of(&other), "mcp-protocol-version", "2025-11-25");
        let old = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "initialize",
            "params": { "protocolVersion": "2025-11-25", "capabilities": {} },
        });
        let without_new = without(
            &without(&headers_of(&old), "mcp-method"),
            "mcp-protocol-version",
        );
        for (headers, body) in [(headers, other), (without_new, old)] {
            let (status, _, answer) = send(post(&server, &headers, body.to_string())).await;
            assert_eq!((status, &answer["id"]), (400, &json!(7)), "{body}");
            assert_eq!(answer["error"]["code"], -32022, "{body}");
            let expected = json!({ "supported": [VERSION], "requested": "2025-11-25" });
            assert_eq!(answer["error"]["data"], expected, "{body}");
            let text = answer["error"]["message"].as_str().unwrap();
            assert!(text.contains(VERSION), "{text}");
        }
        assert!(!*server.requested.borrow());
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_notification_is_taken_without_an_answer() {
    Server::run(async |server| {
        let mut notification = tool_call("restart_service", &json!({}));
        notification.as_object_mut().unwrap().remove("id");
        let headers = headers_of(&notification);
        let request = post(&server, &headers, notification.to_string());
        let response = request.send().await.unwrap();
        assert_eq!(response.status(), 202);
        assert_eq!(response.text().await.unwrap(), "");
        assert!(!*server.requested.borrow());
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_client_reads_a_job_and_cancels_only_the_named_one() {
    Server::run(async |server| {
        let job = server.ended_job().await;
        let (_running, path, told) = server.running_job().await;
        let running = path.split('/').nth(3).unwrap();
        let jobs = done(&server, "list_jobs", &json!({})).await;
        assert_eq!(jobs["total"], 2);
        assert_eq!(jobs["jobs"][0]["id"], running);
        let next_page = done(&server, "list_jobs", &json!({ "page": 2 })).await;
        assert_eq!(next_page["jobs"], json!([]));
        let shown = done(&server, "get_job", &json!({ "job": job })).await;
        assert_eq!(shown["record"]["conclusion"], "success");
        assert_eq!(shown["summaries"], json!([STEP]));
        let of_step = json!({ "job": job, "step": STEP });
        let summary = done(&server, "get_step_summary", &of_step).await;
        let expected = json!({ "text": "<b>two</b>", "next": 10, "more": false });
        assert_eq!(summary, expected);

        for job in [job.as_str(), "..", ""] {
            let refused = refused_by(&server, "cancel_job", &json!({ "job": job })).await;
            assert_eq!(refused, json!({ "error": "not_running" }), "{job}");
        }
        for (tool, arguments) in [
            ("get_job", json!({ "job": "../.." })),
            ("get_step_log", json!({ "job": job, "step": "../job" })),
            ("get_step_summary", json!({ "job": running, "step": STEP })),
        ] {
            let refused = refused_by(&server, tool, &arguments).await;
            assert_eq!(refused, json!({ "error": "not_found" }), "{tool}");
        }
        assert_eq!(*told.borrow(), Stop::Run);
        done(&server, "cancel_job", &json!({ "job": running })).await;
        assert_eq!(*told.borrow(), Stop::Cancel);
    })
    .await;
}

/// A model takes less at once than a page.
#[tokio::test(flavor = "current_thread")]
async fn a_long_log_comes_in_parts_that_a_model_can_take() {
    Server::run(async |server| {
        let job = server.ended_job().await;
        let line = format!("{}\n", "x".repeat(99));
        let whole = line.repeat(700);
        let file = server.root.path().join("history").join(&job);
        fs::write(file.join(format!("{STEP}.1")), &whole).unwrap();
        let mut read = String::new();
        let mut place = json!({ "job": job, "step": STEP });
        for more in [true, true, false] {
            let part = done(&server, "get_step_log", &place).await;
            let text = part["text"].as_str().unwrap();
            assert!(text.len() <= 32 * 1024, "{}", text.len());
            read.push_str(text);
            assert_eq!(part["more"], more);
            place["block"] = part["next"]["block"].clone();
            place["offset"] = part["next"]["offset"].clone();
        }
        assert_eq!(read, whole);
    })
    .await;
}

/// The end of a part falls into a character of two bytes here.
#[tokio::test(flavor = "current_thread")]
async fn a_long_summary_comes_in_the_same_parts_without_a_cut_character() {
    Server::run(async |server| {
        let job = server.ended_job().await;
        let whole = format!("x{}", "é".repeat(40_000));
        let file = server.root.path().join("history").join(&job);
        fs::write(file.join(format!("{STEP}.summary")), &whole).unwrap();
        let mut read = String::new();
        let mut place = json!({ "job": job, "step": STEP });
        for more in [true, true, false] {
            let part = done(&server, "get_step_summary", &place).await;
            let text = part["text"].as_str().unwrap();
            assert!(text.len() <= 32 * 1024, "{}", text.len());
            read.push_str(text);
            assert_eq!(part["more"], more);
            place["offset"] = part["next"].clone();
        }
        assert!(read == whole, "{} of {} bytes", read.len(), whole.len());

        place["offset"] = json!(u64::MAX);
        let after = done(&server, "get_step_summary", &place).await;
        assert_eq!(
            (&after["text"], &after["more"]),
            (&json!(""), &json!(false))
        );
        for offset in [json!(-1), json!("0"), json!(1.5)] {
            place["offset"] = offset.clone();
            let refused = refused_by(&server, "get_step_summary", &place).await;
            assert_eq!(refused, json!({ "error": "bad_request" }), "{offset}");
        }
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_client_changes_the_settings_and_never_a_secret() {
    Server::run(async |server| {
        let file = server.root.path().join(CONFIG);
        let shown = done(&server, "get_settings", &json!({})).await;
        let revision = &shown["revision"];
        let change = |settings: Value| json!({ "revision": revision, "settings": settings });
        for key in [
            "mcp_token_hash",
            "web_admin_password_hash",
            "web_admin_user",
        ] {
            let asked = change(json!({ key: "x" }));
            let refused = refused_by(&server, "change_settings", &asked).await;
            assert_eq!(refused, json!({ "error": "bad_request" }), "{key}");
        }
        let wrong = change(json!({ "history_max_days": 0 }));
        let refused = refused_by(&server, "change_settings", &wrong).await;
        let expected = json!({ "error": "invalid_setting", "key": "history_max_days" });
        assert_eq!(refused, expected);
        assert!(!file.exists());

        let label = change(json!({ "label": "team" }));
        let after = done(&server, "change_settings", &label).await;
        assert_eq!(fs::read_to_string(&file).unwrap(), "label = \"team\"\n");
        assert_eq!(done(&server, "get_settings", &json!({})).await, after);
        let refused = refused_by(&server, "change_settings", &label).await;
        assert_eq!(refused, json!({ "error": "file_changed" }));
    })
    .await;
}

/// The hashes are in the file, and an error of the file quotes its line.
#[tokio::test(flavor = "current_thread")]
async fn no_answer_holds_a_hash_of_the_config_file() {
    Server::run(async |server| {
        let pair = server.cookie().await;
        let file = server.root.path().join(CONFIG);
        let hash = TokenHash::of(MCP_TOKEN).to_string();
        let line = format!("mcp_token_hash = \"{hash}\"");
        fs::write(&file, format!("{line}\n")).unwrap();
        let shown = done(&server, "get_settings", &json!({})).await;
        assert!(!shown.to_string().contains("mcp_token"), "{shown}");
        assert!(!shown.to_string().contains(&hash), "{shown}");
        let (_, shown) = server.get(SETTINGS, &pair).await;
        assert!(!shown.to_string().contains("mcp_token"), "{shown}");

        fs::write(&file, format!("{line} x\n")).unwrap();
        let refused = refused_by(&server, "get_settings", &json!({})).await;
        assert_eq!(refused, json!({ "error": "broken_file" }));
        let refused = refused_by(&server, "restart_service", &json!({})).await;
        assert_eq!(refused, json!({ "error": "cannot_start" }));
        assert!(!*server.requested.borrow());
        // The log of the service has the reasons.
        let reasons = std::mem::take(&mut server.terminal.borrow_mut().errors);
        assert_eq!(reasons.len(), 2, "{reasons:?}");
    })
    .await;
}

/// The owner opens the address in a browser and brings back the text that
/// its page shows: the code of GitHub, a `.` and the secret of the form.
#[tokio::test(flavor = "current_thread")]
async fn a_client_connects_a_github_app_with_the_text_that_the_owner_brings() {
    Server::run(async |server| {
        let state = async || {
            let started = done(&server, "connect_github_app", &json!({})).await;
            let url = started["url"].as_str().unwrap();
            let carried = url.strip_prefix(PAGE).unwrap().strip_prefix('#').unwrap();
            let carried = URL_SAFE_NO_PAD.decode(carried).unwrap();
            let carried: Value = serde_json::from_slice(&carried).unwrap();
            let manifest = carried["manifest"].as_str().unwrap();
            let manifest: Value = serde_json::from_str(manifest).unwrap();
            assert_eq!(manifest["redirect_url"], PAGE);
            let (_, state) = carried["action"]
                .as_str()
                .unwrap()
                .split_once("?state=")
                .unwrap();
            state.to_owned()
        };
        let finish = |text: String| json!({ "answer": text });
        let old = state().await;
        let new = state().await;
        for wrong in [
            CODE.to_owned(),
            format!("{CODE}.wrong"),
            format!("{CODE}.{old}"),
        ] {
            let refused = refused_by(&server, "finish_github_app_connection", &finish(wrong)).await;
            assert_eq!(refused, json!({ "error": "wrong_state" }));
        }
        // A wrong answer ended the form.
        let late = finish(format!("{CODE}.{new}"));
        let refused = refused_by(&server, "finish_github_app_connection", &late).await;
        assert_eq!(refused, json!({ "error": "wrong_state" }));
        let none = done(&server, "get_operation", &json!({})).await;
        assert_eq!(none, json!({ "operation": null }));

        let answer = finish(format!("{CODE}.{}\n", state().await));
        let started = done(&server, "finish_github_app_connection", &answer).await;
        let operation = &started["operation"];
        assert_eq!(
            (&operation["kind"], &operation["name"], &operation["state"]),
            (&json!("connect"), &json!("github-app"), &json!("running"))
        );
        assert!(!started.to_string().contains(CODE), "{started}");
    })
    .await;
    Server::run(async |server| {
        connect_example(server.root.path());
        let refused = refused_by(&server, "connect_github_app", &json!({})).await;
        assert_eq!(refused, json!({ "error": "app_connected" }));
        let status = done(&server, "get_status", &json!({})).await;
        assert_eq!(status["github_app"]["slug"], "example-app");
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_client_adds_and_removes_registrations_and_installs_a_version() {
    Server::run(async |server| {
        let kept = server.root.path().join("registrations/kept");
        fs::create_dir_all(&kept).unwrap();
        let none = done(&server, "get_operation", &json!({})).await;
        assert_eq!(none, json!({ "operation": null }));
        let both = json!({ "url": addition()["url"], "token": TOKEN, "pat": TOKEN });
        let unknown = json!({ "registration": "../kept", "token": TOKEN });
        let named = json!({ "url": addition()["url"], TOKEN: true });
        for (tool, arguments, code) in [
            ("add_registration", both, "one_token"),
            ("add_registration", named, "bad_request"),
            ("remove_registration", unknown, "unknown_registration"),
            ("install_update", json!({}), "cannot_install"),
        ] {
            let refused = refused_by(&server, tool, &arguments).await;
            assert_eq!(refused, json!({ "error": code }), "{tool}");
        }
        let none = done(&server, "get_operation", &json!({})).await;
        assert_eq!(none, json!({ "operation": null }));

        let started = done(&server, "add_registration", &addition()).await;
        let operation = &started["operation"];
        assert_eq!(
            (&operation["kind"], &operation["name"]),
            (&json!("add"), &json!("repo-a"))
        );
        assert_eq!(operation["state"], "running");
        assert!(!started.to_string().contains(TOKEN), "{started}");
        assert_eq!(done(&server, "get_operation", &json!({})).await, started);
        // One at a time, whoever asks.
        let local = json!({ "registration": "kept", "local": true });
        let refused = refused_by(&server, "remove_registration", &local).await;
        assert_eq!(refused, json!({ "error": "operation_runs" }));
        let pair = server.cookie().await;
        assert_eq!(server.operation(&pair).await, *operation);
        assert!(kept.exists());
    })
    .await;
    Server::run(async |server| {
        server.make_updatable();
        let status = done(&server, "get_status", &json!({})).await;
        assert_eq!(status["new_version"], NEW);
        let started = done(&server, "install_update", &json!({})).await;
        assert_eq!(started["operation"]["kind"], "update");
        assert_eq!(started["operation"]["name"], NEW);
    })
    .await;
}
