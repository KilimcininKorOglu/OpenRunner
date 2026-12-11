use openrunner_testkit::{ConnectProxy, PROXIED_HOST, TlsMock};
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

use super::*;
use crate::http::client_builder;

/// The proxies of an environment that holds only `vars`.
fn from(vars: &[(&str, &str)]) -> (Proxies, Vec<Unusable>) {
    Proxies::from_env(&|name| {
        vars.iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_owned())
    })
}

fn proxies(vars: &[(&str, &str)]) -> Proxies {
    let (proxies, unusable) = from(vars);
    assert_eq!(unusable, []);
    proxies
}

/// The proxy URL for `destination`, as text.
fn route(proxies: &Proxies, destination: &str) -> Option<String> {
    let destination = Url::parse(destination).unwrap();
    proxies.proxy_for(&destination).map(Url::to_string)
}

const PROXY: &str = "http://proxy.example:3128/";

#[test]
fn the_lower_case_variable_is_read_first() {
    // HTTPS_PROXY only when https_proxy is empty.
    let both = proxies(&[
        ("https_proxy", "http://lower.example:1"),
        ("HTTPS_PROXY", "http://upper.example:2"),
    ]);
    assert_eq!(
        route(&both, "https://github.com/").as_deref(),
        Some("http://lower.example:1/")
    );
    let upper = proxies(&[
        ("https_proxy", ""),
        ("HTTPS_PROXY", "http://upper.example:2"),
    ]);
    assert_eq!(
        route(&upper, "https://github.com/").as_deref(),
        Some("http://upper.example:2/")
    );
}

#[test]
fn an_https_destination_takes_only_the_https_proxy() {
    let http_only = proxies(&[("http_proxy", PROXY)]);
    assert_eq!(route(&http_only, "https://github.com/"), None);
    assert_eq!(
        route(&http_only, "http://github.com/").as_deref(),
        Some(PROXY)
    );
}

#[test]
fn all_proxy_is_not_read() {
    let (proxies, unusable) = from(&[("ALL_PROXY", PROXY), ("all_proxy", PROXY)]);
    assert_eq!(route(&proxies, "https://github.com/"), None);
    assert_eq!(unusable, []);
}

#[test]
fn a_value_without_a_scheme_is_an_http_proxy() {
    let proxies = proxies(&[("https_proxy", "proxy.example:3128")]);
    assert_eq!(
        route(&proxies, "https://github.com/").as_deref(),
        Some(PROXY)
    );
}

#[test]
fn a_blank_value_is_no_proxy() {
    // The value is trimmed, then empty.
    let (proxies, unusable) = from(&[("https_proxy", "   ")]);
    assert_eq!(route(&proxies, "https://github.com/"), None);
    assert_eq!(unusable, []);
}

#[test]
fn loopback_destinations_go_direct() {
    // Loopback addresses go direct.
    let proxies = proxies(&[("https_proxy", PROXY)]);
    for destination in [
        "https://localhost/",
        "https://LOOPBACK:8443/",
        "https://127.1.2.3/",
        "https://[::1]/",
        "https://[::127.0.0.1]/",
        "https://[::ffff:127.0.0.1]/",
    ] {
        assert_eq!(route(&proxies, destination), None, "{destination}");
    }
    for destination in [
        "https://localhost.example/",
        "https://128.0.0.1/",
        "https://[::ffff:127.0.0.2]/",
        "https://[::2]/",
    ] {
        assert_eq!(
            route(&proxies, destination).as_deref(),
            Some(PROXY),
            "{destination}"
        );
    }
}

/// Whether `destination` goes direct with `no_proxy` set to `list`.
fn bypassed(list: &str, destination: &str) -> bool {
    let proxies = proxies(&[("https_proxy", PROXY), ("no_proxy", list)]);
    route(&proxies, destination).is_none()
}

#[test]
fn a_star_bypasses_every_destination() {
    assert!(bypassed("*", "https://github.com/"));
    assert!(bypassed("other.example, *", "https://api.github.com:8443/"));
}

#[test]
fn a_dot_entry_matches_names_under_it_only() {
    assert!(bypassed(".example.com", "https://a.example.com/"));
    assert!(!bypassed(".example.com", "https://example.com/"));
}

#[test]
fn a_name_entry_matches_the_name_and_names_under_it() {
    // Compared without case.
    assert!(bypassed("EXAMPLE.com", "https://example.com/"));
    assert!(bypassed("example.com", "https://a.b.example.com/"));
    assert!(!bypassed("example.com", "https://badexample.com/"));
}

#[test]
fn a_port_entry_matches_that_port_only() {
    // The destination port counts its default.
    assert!(bypassed("example.com:8443", "https://example.com:8443/"));
    assert!(!bypassed("example.com:8443", "https://example.com/"));
    assert!(bypassed("example.com:443", "https://example.com/"));
}

#[test]
fn an_ipv4_entry_is_left_out() {
    // An IP address in no_proxy is not supported.
    assert!(!bypassed("10.0.0.1", "https://10.0.0.1/"));
    assert!(bypassed("10.0.0.1, github.com", "https://github.com/"));
}

#[test]
fn the_credentials_leave_the_proxy_url() {
    let proxies = proxies(&[("https_proxy", "http://user:p%40ss@proxy.example:3128")]);
    assert_eq!(
        route(&proxies, "https://github.com/").as_deref(),
        Some(PROXY)
    );
    // Unescaped, then split at the first colon.
    let https = proxies.https.as_ref().unwrap();
    assert_eq!(
        https.credentials,
        Some(("user".to_owned(), "p@ss".to_owned()))
    );
}

#[test]
fn the_user_info_is_unescaped_and_split_in_two() {
    // The user info is unescaped and split into two parts at colons, empty
    // parts dropped: empty parts are skipped before the two parts are
    // filled, colons at the end of the password stay.
    for (info, expected) in [
        (":u:p", Some(("u", "p"))),
        ("u::p", Some(("u", "p"))),
        (":pass", Some(("pass", ""))),
        ("u:p:q", Some(("u", "p:q"))),
        ("u:", Some(("u", ""))),
        ("u:p::", Some(("u", "p::"))),
        ("u::p:", Some(("u", "p:"))),
        ("u:::", Some(("u", ""))),
        ("::u", Some(("u", ""))),
        ("u:p::q", Some(("u", "p::q"))),
        ("u:%3Ap", Some(("u", "p"))),
        ("u%3A:p", Some(("u", "p"))),
        (":::", None),
    ] {
        let value = format!("http://{info}@proxy.example:3128");
        let proxies = proxies(&[("https_proxy", value.as_str())]);
        let https = proxies.https.as_ref().unwrap();
        let wanted = expected.map(|(user, password)| (user.to_owned(), password.to_owned()));
        assert_eq!(https.credentials, wanted, "{info}");
    }
}

#[test]
fn the_masked_passwords_are_the_http_one_then_the_https_one() {
    // The http proxy first, each password unescaped.
    let both = proxies(&[
        ("https_proxy", "http://user:https%2Dpass@proxy.example:3128"),
        ("http_proxy", "http://user:http-pass@proxy.example:3128"),
    ]);
    // The password as the URL writes it follows, when it differs; `-`
    // stays unescaped, so `%2D` is a different written form.
    assert_eq!(
        both.passwords(),
        ["http-pass", "https-pass", "https%2Dpass"]
    );
}

#[test]
fn the_written_password_is_cut_where_the_unescaped_one_is() {
    // The user info is unescaped, then split at the
    // first colon, so an escaped colon in the user name starts the password.
    for (value, expected) in [
        (
            "http://a%3Ab%2fx:c@proxy.example:3128",
            ["b/x:c", "b%2fx:c"],
        ),
        ("http://a%3ab:c@proxy.example:3128", ["b:c", "b:c"]),
        ("http://u:p@x@proxy.example:3128/a@b", ["p@x", "p@x"]),
        ("http://u:pa%41ss@proxy.example:3128", ["paAss", "pa%41ss"]),
        ("http://u::p%2f@proxy.example:3128", ["p/", "p%2f"]),
        ("http://u:%3Ap%2f@proxy.example:3128", ["p/", "p%2f"]),
        ("http://:u:p%2f@proxy.example:3128", ["p/", "p%2f"]),
    ] {
        let proxies = proxies(&[("https_proxy", value)]);
        let mut wanted: Vec<&str> = expected.to_vec();
        wanted.dedup();
        assert_eq!(proxies.passwords(), wanted, "{value}");
    }
}

#[test]
fn a_user_name_alone_adds_no_written_password() {
    // `http://:pass@` unescapes to `:pass`; the empty part is dropped,
    // so `pass` is the user name and no password is masked. The written
    // form follows that.
    for value in [
        "http://:pass@proxy.example:3128",
        "http://%3Apass@proxy.example:3128",
    ] {
        let proxies = proxies(&[("https_proxy", value)]);
        assert_eq!(proxies.passwords(), Vec::<&str>::new(), "{value}");
    }
}

#[test]
fn a_proxy_without_a_password_adds_none() {
    for value in [
        "http://user@proxy.example:3128",
        "http://user:@proxy.example:3128",
        "http://proxy.example:3128",
    ] {
        let proxies = proxies(&[("https_proxy", value)]);
        assert_eq!(proxies.passwords(), Vec::<&str>::new(), "{value}");
    }
    assert_eq!(proxies(&[]).passwords(), Vec::<&str>::new());
}

#[test]
fn a_proxy_that_cannot_be_used_adds_no_password() {
    let (proxies, unusable) = from(&[("https_proxy", "socks5://user:secret-value@proxy.example")]);
    assert_eq!(unusable, [Unusable("https_proxy")]);
    assert_eq!(proxies.passwords(), Vec::<&str>::new());
}

#[test]
fn a_proxy_that_is_not_http_is_reported_by_name_only() {
    for value in [
        "socks5://user:secret-value@proxy.example:1080",
        "ftp://secret-value@proxy.example",
        "http://",
    ] {
        let (proxies, unusable) = from(&[("https_proxy", value), ("no_proxy", "*")]);
        assert_eq!(route(&proxies, "https://github.com/"), None, "{value}");
        assert_eq!(unusable, [Unusable("https_proxy")], "{value}");
        let line = unusable[0].to_string();
        assert!(line.starts_with("https_proxy "), "{line}");
        assert!(!line.contains("secret-value"), "{line}");
    }
}

// The job container's variables.

#[test]
fn a_job_container_gets_each_proxy_as_written_under_both_cases() {
    // The address is trimmed and keeps its credentials as written; no_proxy
    // goes as the environment holds it. The order:
    // HTTP, HTTPS, then NO_PROXY, upper case first.
    let proxies = proxies(&[
        ("https_proxy", " http://user:p%40ss@proxy.example:3128 "),
        ("HTTP_PROXY", "http://proxy.example:8080"),
        ("no_proxy", " localhost,.example.com "),
    ]);
    assert_eq!(
        proxies.container_env(),
        [
            ("HTTP_PROXY", "http://proxy.example:8080"),
            ("http_proxy", "http://proxy.example:8080"),
            ("HTTPS_PROXY", "http://user:p%40ss@proxy.example:3128"),
            ("https_proxy", "http://user:p%40ss@proxy.example:3128"),
            ("NO_PROXY", " localhost,.example.com "),
            ("no_proxy", " localhost,.example.com "),
        ]
    );
}

#[test]
fn a_job_container_gets_http_added_to_an_address_without_a_scheme() {
    // An address without a scheme gets `http://` in front.
    let proxies = proxies(&[("http_proxy", "192.0.2.1:3128")]);
    assert_eq!(
        proxies.container_env(),
        [
            ("HTTP_PROXY", "http://192.0.2.1:3128"),
            ("http_proxy", "http://192.0.2.1:3128"),
        ]
    );
}

#[test]
fn a_job_container_gets_no_bypass_list_without_a_proxy() {
    // no_proxy is not read when neither proxy is set.
    assert_eq!(proxies(&[("no_proxy", "localhost")]).container_env(), []);
    assert_eq!(proxies(&[]).container_env(), []);
}

#[test]
fn a_job_container_takes_the_upper_case_bypass_list_when_the_lower_is_empty() {
    let proxies = proxies(&[
        ("http_proxy", "http://proxy.example:8080"),
        ("no_proxy", ""),
        ("NO_PROXY", "internal.example"),
    ]);
    assert_eq!(
        proxies.container_env()[2..],
        [
            ("NO_PROXY", "internal.example"),
            ("no_proxy", "internal.example")
        ]
    );
}

// Through a client.

async fn mounted() -> TlsMock {
    let tls = TlsMock::start().await;
    Mock::given(method("GET"))
        .and(path("/hello"))
        .respond_with(ResponseTemplate::new(200))
        .mount(tls.server())
        .await;
    tls
}

/// The production builder with `proxies`, trusting only `tls`.
fn client_for(tls: &TlsMock, proxies: &Proxies) -> reqwest::Client {
    proxies
        .apply(tls.trusting(client_builder()))
        .build()
        .unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn a_request_goes_through_the_proxy_with_its_credentials() {
    let tls = mounted().await;
    let proxy = ConnectProxy::start(tls.port()).await;
    // RFC 7617, section 2: "Aladdin" and "open sesame".
    let address = proxy.url().replace("://", "://Aladdin:open%20sesame@");
    let proxies = proxies(&[("https_proxy", &address)]);
    // The name does not resolve: only the proxy can reach it.
    let url = format!("https://{PROXIED_HOST}:{}/hello", tls.port());
    let status = client_for(&tls, &proxies)
        .get(&url)
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status, 200);
    let heads = proxy.heads();
    assert_eq!(heads.len(), 1, "{heads:?}");
    let head = heads[0].to_ascii_lowercase();
    let connect = format!("connect {PROXIED_HOST}:{} http/1.1\r\n", tls.port());
    assert!(head.starts_with(&connect), "{head}");
    assert!(
        head.contains("\r\nproxy-authorization: basic qwxhzgrpbjpvcgvuihnlc2ftzq==\r\n"),
        "{head}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn a_loopback_destination_goes_direct_past_the_proxy() {
    let tls = mounted().await;
    let proxy = ConnectProxy::start(tls.port()).await;
    let proxies = proxies(&[("https_proxy", &proxy.url())]);
    let status = client_for(&tls, &proxies)
        .get(tls.url("/hello"))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status, 200);
    assert_eq!(proxy.heads(), Vec::<String>::new());
}

/// Run by [`all_proxy_in_the_process_environment_is_not_used`] with
/// `ALL_PROXY` set: the client the environment gives reaches the server
/// directly.
#[tokio::test(flavor = "current_thread")]
#[ignore = "run by its parent test with ALL_PROXY set"]
async fn child_without_the_system_proxy() {
    let tls = mounted().await;
    let (proxies, unusable) = Proxies::from_env(&|name| std::env::var(name).ok());
    assert_eq!(unusable, []);
    let status = client_for(&tls, &proxies)
        .get(tls.url("/hello"))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status, 200);
}

#[tokio::test(flavor = "current_thread")]
async fn all_proxy_in_the_process_environment_is_not_used() {
    // reqwest reads ALL_PROXY itself unless the builder turns that off.
    // The proxy tunnels nowhere useful: only a request that skips it works.
    let proxy = ConnectProxy::start(1).await;
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", "proxy::tests::child_without_the_system_proxy"])
        .arg("--ignored")
        .env("ALL_PROXY", proxy.url())
        .env("all_proxy", proxy.url());
    for name in HTTPS_NAMES.iter().chain(&HTTP_NAMES).chain(&NO_PROXY_NAMES) {
        child.env_remove(name);
    }
    let output = child.output().await.unwrap();
    let report = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{report}");
    assert!(report.contains("1 passed"), "{report}");
    assert_eq!(proxy.heads(), Vec::<String>::new());
}

#[test]
fn proxy_addresses_strip_credentials() {
    let p = proxies(&[
        ("http_proxy", "http://alice:s3cr3t@proxy.example:3128"),
        ("https_proxy", "https://bob:pw@secure.example:8443"),
    ]);
    assert_eq!(p.http_address(), Some("http://proxy.example:3128/"));
    assert_eq!(p.https_address(), Some("https://secure.example:8443/"));
    let empty = proxies(&[]);
    assert_eq!(empty.http_address(), None);
    assert_eq!(empty.https_address(), None);
}
