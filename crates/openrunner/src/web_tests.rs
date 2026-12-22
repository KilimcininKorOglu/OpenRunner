use std::net::SocketAddr;

use reqwest::{Client, RequestBuilder};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::task::LocalSet;

use super::*;
use crate::access::tests::{PASSWORD, USER, settings};
use crate::password::tests::Console;

const URL: &str = "https://runner.example.com";

/// A served web interface with [`URL`] as its address outside of the host.
struct Server {
    address: SocketAddr,
    client: Client,
}

impl Server {
    /// Runs `work` while the server answers, which must report no failure.
    async fn run<T>(work: impl AsyncFnOnce(Self) -> T) -> T {
        let terminal = Rc::new(RefCell::new(Console::default()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = Self {
            address: listener.local_addr().unwrap(),
            client: Client::builder().no_proxy().build().unwrap(),
        };
        let access = Rc::new(Access::new(&settings(Some(URL))));
        let (_stop, shutdown) = watch::channel(false);
        let local = LocalSet::new();
        let done = local
            .run_until(async {
                tokio::select! {
                    ended = serve(listener, access, shutdown, &terminal) => {
                        panic!("the server ended: {ended:?}")
                    }
                    done = work(server) => done,
                }
            })
            .await;
        assert_eq!(terminal.borrow().errors, Vec::<String>::new());
        done
    }

    fn own_origin(&self) -> String {
        format!("http://{}", self.address)
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.own_origin()))
    }

    fn post(&self, path: &str) -> RequestBuilder {
        self.request(Method::POST, path)
            .header(header::ORIGIN, self.own_origin())
    }

    fn login(&self, password: &str) -> RequestBuilder {
        let body = json!({ "user": USER, "password": password });
        self.post(LOGIN)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
    }

    /// The cookie of a new session, as `name=value`.
    async fn cookie(&self) -> String {
        let (status, headers, _) = send(self.login(PASSWORD)).await;
        assert_eq!(status, 200);
        let cookie = headers[header::SET_COOKIE].to_str().unwrap();
        cookie.split(';').next().unwrap().to_owned()
    }

    async fn session(&self, cookie: &str) -> (u16, Value) {
        let request = self.request(Method::GET, SESSION);
        let (status, _, body) = send(request.header(header::COOKIE, cookie)).await;
        (status, body)
    }
}

async fn send(request: RequestBuilder) -> (u16, HeaderMap, Value) {
    let response = request.send().await.unwrap();
    let (status, headers) = (response.status().as_u16(), response.headers().clone());
    let body = response.bytes().await.unwrap();
    (status, headers, serde_json::from_slice(&body).unwrap())
}

/// The status and the code of the refusal of `request`, which opens no
/// session.
async fn refusal(request: RequestBuilder) -> (u16, String) {
    let (status, headers, body) = send(request).await;
    assert!(!headers.contains_key(header::SET_COOKIE));
    (status, body["error"].as_str().unwrap().to_owned())
}

fn refused_with(status: u16, code: &str) -> (u16, String) {
    (status, code.to_owned())
}

#[tokio::test(flavor = "current_thread")]
async fn a_right_login_opens_a_session_until_the_logout() {
    Server::run(async |server| {
        let (status, headers, body) = send(server.login(PASSWORD)).await;
        assert_eq!((status, body), (200, json!({ "user": USER })));
        let cookie = headers[header::SET_COOKIE].to_str().unwrap().to_owned();
        let mut parts: Vec<&str> = cookie.split("; ").collect();
        let pair = parts.remove(0);
        assert!(pair.starts_with("__Host-openrunner="), "{pair}");
        parts.sort_unstable();
        // Seven days.
        let attributes = [
            "HttpOnly",
            "Max-Age=604800",
            "Path=/",
            "SameSite=Strict",
            "Secure",
        ];
        assert_eq!(parts, attributes);

        let kept = format!("theme=dark; {pair}");
        assert_eq!(server.session(&kept).await, (200, json!({ "user": USER })));
        let (status, headers, _) = send(server.post(LOGOUT).header(header::COOKIE, pair)).await;
        assert_eq!(status, 200);
        let ended = headers[header::SET_COOKIE].to_str().unwrap();
        assert!(ended.starts_with("__Host-openrunner=;"), "{ended}");
        assert!(ended.contains("Max-Age=0;"), "{ended}");
        assert_eq!(server.session(pair).await.0, 401);
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_look_at_the_session_renews_its_cookie() {
    Server::run(async |server| {
        let pair = server.cookie().await;
        let request = server.request(Method::GET, SESSION);
        let (_, headers, _) = send(request.header(header::COOKIE, &pair)).await;
        let renewed = headers[header::SET_COOKIE].to_str().unwrap();
        assert!(renewed.starts_with(&format!("{pair};")), "{renewed}");
        assert!(renewed.contains("Max-Age=604800"), "{renewed}");
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_request_without_an_open_session_is_signed_out() {
    Server::run(async |server| {
        let request = server.request(Method::GET, SESSION);
        assert_eq!(refusal(request).await, refused_with(401, "signed_out"));
        for cookie in [
            "__Host-openrunner=",
            "__Host-openrunner=guess",
            "openrunner=x",
        ] {
            assert_eq!(server.session(cookie).await.0, 401, "{cookie}");
        }
        let (status, headers, body) = send(server.login("wrong password here")).await;
        assert_eq!((status, body), (401, json!({ "error": "wrong_login" })));
        assert!(!headers.contains_key(header::SET_COOKIE));
    })
    .await;
}

/// A name that was pointed at the loopback address reaches the server with
/// its own `Host`.
#[tokio::test(flavor = "current_thread")]
async fn a_request_under_another_name_is_refused() {
    Server::run(async |server| {
        let pair = server.cookie().await;
        let with_host = |host: &str| {
            server
                .request(Method::GET, SESSION)
                .header(header::COOKIE, &pair)
                .header(header::HOST, host)
        };
        for host in [
            "attacker.example",
            "attacker.example:8090",
            "localhost.attacker.example",
            "127.0.0.1.attacker.example",
            "localhost@attacker.example",
            "attacker@localhost",
            "192.0.2.1",
            "0.0.0.0",
            "runner.example.com.attacker.example",
            "runner.example.com:8443",
            "localhost",
            "127.0.0.1",
            "localhost:9",
            "[::1]:9",
        ] {
            let refused = refusal(with_host(host)).await;
            assert_eq!(refused, refused_with(403, "unknown_host"), "{host}");
        }
        let localhost = format!("localhost:{}", server.address.port());
        for host in [
            localhost.as_str(),
            "runner.example.com",
            "Runner.Example.com",
        ] {
            assert_eq!(send(with_host(host)).await.0, 200, "{host}");
        }
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_change_that_another_page_asks_for_is_refused_and_not_made() {
    Server::run(async |server| {
        let pair = server.cookie().await;
        let logout = || {
            server
                .request(Method::POST, LOGOUT)
                .header(header::COOKIE, &pair)
        };
        let wrong_origin = refused_with(403, "wrong_origin");
        assert_eq!(refusal(logout()).await, wrong_origin);
        let other_port = format!("http://127.0.0.1:{}", server.address.port() ^ 1);
        for origin in [
            "null",
            "https://attacker.example",
            "http://runner.example.com",
            "https://runner.example.com.attacker.example",
            other_port.as_str(),
        ] {
            let refused = refusal(logout().header(header::ORIGIN, origin)).await;
            assert_eq!(refused, wrong_origin, "{origin}");
        }
        assert_eq!(server.session(&pair).await.0, 200);

        // The page of the outside address, through a proxy that sends its
        // own name for the server.
        assert_eq!(send(logout().header(header::ORIGIN, URL)).await.0, 200);
        assert_eq!(server.session(&pair).await.0, 401);
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_login_that_is_no_small_json_object_is_refused() {
    Server::run(async |server| {
        let login = |kind: &str, body: String| {
            server
                .post(LOGIN)
                .header(header::CONTENT_TYPE, kind)
                .body(body)
        };
        let json_kind = "application/json; charset=utf-8";
        let right = json!({ "user": USER, "password": PASSWORD }).to_string();
        assert_eq!(send(login(json_kind, right.clone())).await.0, 200);
        // A form of another page can send these kinds without a question.
        for kind in ["text/plain", "application/x-www-form-urlencoded", ""] {
            let refused = refusal(login(kind, right.clone())).await;
            assert_eq!(refused, refused_with(415, "not_json"), "{kind}");
        }
        for body in [
            "",
            "{",
            "[]",
            "{\"user\":\"admin\"}",
            "{\"user\":1,\"password\":2}",
        ] {
            let refused = refusal(login(json_kind, body.to_owned())).await;
            assert_eq!(refused, refused_with(400, "bad_request"), "{body}");
        }
        let long = json!({ "user": USER, "password": "x".repeat(64 * 1024) }).to_string();
        assert_eq!(
            refusal(login(json_kind, long)).await,
            refused_with(413, "too_large")
        );
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn another_method_or_path_is_refused() {
    Server::run(async |server| {
        for (method, path, allowed) in [
            (Method::GET, LOGIN, "POST"),
            (Method::GET, LOGOUT, "POST"),
            (Method::DELETE, SESSION, "GET"),
        ] {
            let request = server
                .request(method, path)
                .header(header::ORIGIN, server.own_origin());
            let (status, headers, _) = send(request).await;
            assert_eq!(
                (status, &headers[header::ALLOW]),
                (405, &HeaderValue::from_static(allowed))
            );
        }
        for path in [
            "/",
            "/api",
            "/api/login/",
            "/api/../api/session2",
            "/metrics",
        ] {
            let refused = refusal(server.request(Method::GET, path)).await;
            assert_eq!(refused, refused_with(404, "not_found"), "{path}");
        }
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn every_answer_keeps_browsers_from_storing_or_framing_it() {
    Server::run(async |server| {
        for request in [
            server.login(PASSWORD),
            server.request(Method::GET, SESSION),
            server.request(Method::GET, "/missing"),
        ] {
            let (_, headers, _) = send(request).await;
            assert_eq!(headers[header::CACHE_CONTROL], "no-store");
            assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
            assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
            assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
            let policy = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
            assert!(policy.contains("default-src 'none'"), "{policy}");
            assert!(policy.contains("frame-ancestors 'none'"), "{policy}");
        }
    })
    .await;
}

/// Clients that connect and stay silent take every place until their
/// headers are due; the next client is answered then.
#[tokio::test(flavor = "current_thread")]
async fn silent_connections_lose_their_places() {
    Server::run(async |server| {
        let mut silent = Vec::new();
        for _ in 0..64 {
            silent.push(TcpStream::connect(server.address).await.unwrap());
        }
        let next = refusal(server.request(Method::GET, SESSION));
        tokio::pin!(next);
        let early = tokio::time::timeout(Duration::from_secs(2), &mut next).await;
        assert!(early.is_err(), "{early:?}");
        let answered = tokio::time::timeout(Duration::from_secs(20), next).await;
        assert_eq!(answered.unwrap(), refused_with(401, "signed_out"));
    })
    .await;
}

/// The names a browser sends for the server; it leaves port 80 out.
#[test]
fn the_local_names_are_the_ones_a_browser_sends() {
    let names = |address: &str| local_names(address.parse().unwrap());
    assert_eq!(
        names("127.0.0.1:8090"),
        ["127.0.0.1:8090", "localhost:8090"]
    );
    assert_eq!(names("[::1]:8090"), ["[::1]:8090", "localhost:8090"]);
    assert_eq!(names("127.0.0.1:80"), ["127.0.0.1", "localhost"]);
}

/// A client that never sends the body it announced must not keep its place.
#[tokio::test(flavor = "current_thread")]
async fn a_body_that_does_not_come_ends_the_request() {
    Server::run(async |server| {
        let address = server.address;
        let mut stream = TcpStream::connect(address).await.unwrap();
        let head = format!(
            "POST {LOGIN} HTTP/1.1\r\nHost: {address}\r\nOrigin: http://{address}\r\nContent-Type: application/json\r\nContent-Length: 10\r\nExpect: 100-continue\r\n\r\n"
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        // The server says so once it waits for the body.
        let mut waits = [0; b"HTTP/1.1 100 Continue\r\n\r\n".len()];
        stream.read_exact(&mut waits).await.unwrap();
        assert!(waits.starts_with(b"HTTP/1.1 100 "), "{waits:?}");
        tokio::time::pause();
        let started = Instant::now();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with("HTTP/1.1 408 "), "{answer}");
        let waited = started.elapsed();
        // The limit is 30 s; a timer rounds up to its next tick.
        assert!(waited < Duration::from_secs(31), "{waited:?}");
    })
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn headers_over_the_limit_get_no_answer_of_a_page() {
    Server::run(async |server| {
        let mut stream = TcpStream::connect(server.address).await.unwrap();
        let request = format!(
            "GET {SESSION} HTTP/1.1\r\nHost: {}\r\nX-Long: {}\r\n\r\n",
            server.address,
            "x".repeat(MAX_BUFFER)
        );
        // The server may close before it has read everything.
        let written = stream.write_all(request.as_bytes()).await;
        let mut answer = Vec::new();
        let read = stream.read_to_end(&mut answer).await;
        let answer = String::from_utf8(answer).unwrap();
        assert!(
            answer.starts_with("HTTP/1.1 431 ") || written.is_err() || read.is_err(),
            "{answer}"
        );
        assert!(!answer.contains("signed_out"), "{answer}");
    })
    .await;
}
