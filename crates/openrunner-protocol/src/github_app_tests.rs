//! Expected requests and answers come from the GitHub REST API documentation
//! (version 2022-11-28): "Create a GitHub App from a manifest", "List
//! installations for the authenticated app", "Create an installation access
//! token for an app", "List repositories accessible to the app installation"
//! and "Create a registration token for a repository".

use std::time::Duration;

use openrunner_testkit::TlsMock;
use serde_json::{Value, json};
use wiremock::matchers::{header, header_exists, method, path, query_param};
use wiremock::{Mock, ResponseTemplate};

use super::*;

const ASSERTION: &str = "assertion-value-for-tests";
const TOKEN: &str = "installation-value-for-tests";
const PEM: &str = "pem-value-for-tests";

fn no_wait() -> Duration {
    Duration::ZERO
}

fn api(tls: &TlsMock) -> Api {
    Api::with_base(tls.url("/"), no_wait)
}

fn client(tls: &TlsMock) -> Client {
    tls.trusting(crate::http::client_builder()).build().unwrap()
}

fn secret(text: &str) -> Secret {
    Secret::new(text.to_owned())
}

fn repository(owner: &str, name: &str) -> Value {
    json!({ "id": 1, "name": name, "full_name": format!("{owner}/{name}"), "owner": { "login": owner } })
}

fn repositories(total: usize, names: &[String]) -> ResponseTemplate {
    let list: Vec<Value> = names
        .iter()
        .map(|name| repository("example-owner", name))
        .collect();
    ResponseTemplate::new(200).set_body_json(json!({
        "total_count": total,
        "repository_selection": "selected",
        "repositories": list,
    }))
}

fn names(range: std::ops::Range<usize>) -> Vec<String> {
    range
        .map(|number| format!("example-repo-{number}"))
        .collect()
}

async fn mount_page(tls: &TlsMock, page: &str, answer: ResponseTemplate, calls: u64) {
    Mock::given(method("GET"))
        .and(path("/installation/repositories"))
        .and(query_param("per_page", "100"))
        .and(query_param("page", page))
        .and(header("authorization", format!("Bearer {TOKEN}")))
        .respond_with(answer)
        .expect(calls)
        .mount(tls.server())
        .await;
}

async fn listed(tls: &TlsMock) -> Result<Vec<GitHubUrl>, RequestError> {
    api(tls)
        .installation_repositories(&client(tls), &secret(TOKEN))
        .await
}

fn is_refused(result: &Result<Vec<GitHubUrl>, RequestError>) -> bool {
    matches!(result, Err(RequestError::Invalid { .. }))
}

// convert_manifest

#[tokio::test]
async fn a_code_is_exchanged_for_the_app_and_its_key_without_authorization() {
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .and(path("/app-manifests/example-code_1/conversions"))
        .and(header("accept", "application/vnd.github+json"))
        .and(header("x-github-api-version", "2022-11-28"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "id": 7,
            "slug": "example-app",
            "client_id": "Iv23liEXAMPLEexample",
            "owner": { "login": "example-owner", "id": 1 },
            "pem": PEM,
            "webhook_secret": null,
            "client_secret": "client-secret-for-tests",
        })))
        .expect(1)
        .mount(tls.server())
        .await;

    let app = api(&tls)
        .convert_manifest(&client(&tls), "example-code_1")
        .await
        .unwrap();

    assert_eq!(app.id, 7);
    assert_eq!(app.slug, "example-app");
    assert_eq!(app.client_id, "Iv23liEXAMPLEexample");
    assert_eq!(app.owner, "example-owner");
    assert_eq!(app.pem.expose(), PEM);
    let requests = tls.server().received_requests().await.unwrap();
    assert!(!requests[0].headers.contains_key("authorization"));
}

#[tokio::test]
async fn a_code_that_is_no_single_path_part_is_refused_before_any_request() {
    let tls = TlsMock::start().await;
    Mock::given(header_exists("accept"))
        .respond_with(ResponseTemplate::new(201))
        .expect(0)
        .mount(tls.server())
        .await;
    let long = "a".repeat(129);
    for code in [
        "",
        "a/b",
        "../x",
        "a?b=c",
        "a#b",
        "a b",
        "a%2Fb",
        "kod\u{131}",
        &long,
    ] {
        let result = api(&tls).convert_manifest(&client(&tls), code).await;
        assert!(
            matches!(result, Err(RequestError::Invalid { .. })),
            "{code:?}"
        );
    }
}

#[tokio::test]
async fn an_app_without_a_key_is_refused_and_its_debug_text_hides_the_key() {
    let tls = TlsMock::start().await;
    let answer = |pem: &str| {
        ResponseTemplate::new(201).set_body_json(json!({
            "id": 7, "slug": "s", "client_id": "c", "owner": { "login": "o" }, "pem": pem,
        }))
    };
    Mock::given(path("/app-manifests/empty/conversions"))
        .respond_with(answer(""))
        .mount(tls.server())
        .await;
    Mock::given(path("/app-manifests/full/conversions"))
        .respond_with(answer(PEM))
        .mount(tls.server())
        .await;

    let empty = api(&tls).convert_manifest(&client(&tls), "empty").await;
    assert!(matches!(empty, Err(RequestError::Invalid { .. })));
    let full = api(&tls)
        .convert_manifest(&client(&tls), "full")
        .await
        .unwrap();
    assert!(!format!("{full:?}").contains(PEM));
}

// app_installations and installation_token

#[tokio::test]
async fn the_installations_are_asked_with_the_assertion_as_bearer() {
    let tls = TlsMock::start().await;
    Mock::given(method("GET"))
        .and(path("/app/installations"))
        .and(query_param("per_page", "100"))
        .and(header("authorization", format!("Bearer {ASSERTION}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "id": 11, "account": { "login": "example-owner" }, "repository_selection": "selected" },
            { "id": 12, "account": { "login": "example-org" }, "repository_selection": "all" },
        ])))
        .expect(1)
        .mount(tls.server())
        .await;

    let found = api(&tls)
        .app_installations(&client(&tls), &secret(ASSERTION))
        .await
        .unwrap();

    let expected = [(11, "example-owner"), (12, "example-org")].map(|(id, account)| Installation {
        id,
        account: account.to_owned(),
    });
    assert_eq!(found, expected);
}

#[tokio::test]
async fn an_installation_token_is_asked_for_the_installation() {
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .and(path("/app/installations/11/access_tokens"))
        .and(header("authorization", format!("Bearer {ASSERTION}")))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({
            "token": TOKEN,
            "expires_at": "2016-07-11T22:14:10Z",
        })))
        .expect(1)
        .mount(tls.server())
        .await;

    let token = api(&tls)
        .installation_token(&client(&tls), &secret(ASSERTION), 11)
        .await
        .unwrap();

    assert_eq!(token.expose(), TOKEN);
}

#[tokio::test]
async fn an_answer_without_an_installation_token_is_refused() {
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({ "token": "" })))
        .mount(tls.server())
        .await;
    let result = api(&tls)
        .installation_token(&client(&tls), &secret(ASSERTION), 11)
        .await;
    assert!(matches!(result, Err(RequestError::Invalid { .. })));
}

// installation_repositories

#[tokio::test]
async fn the_repositories_of_every_page_become_addresses() {
    let tls = TlsMock::start().await;
    mount_page(&tls, "1", repositories(101, &names(0..100)), 1).await;
    mount_page(&tls, "2", repositories(101, &names(100..101)), 1).await;

    let found = listed(&tls).await.unwrap();

    assert_eq!(found.len(), 101);
    assert_eq!(
        found[0].as_str(),
        "https://github.com/example-owner/example-repo-0"
    );
    assert_eq!(
        found[100].as_str(),
        "https://github.com/example-owner/example-repo-100"
    );
}

#[tokio::test]
async fn a_page_that_is_not_full_ends_the_list_whatever_the_count_says() {
    let tls = TlsMock::start().await;
    mount_page(&tls, "1", repositories(1000, &names(0..2)), 1).await;
    mount_page(&tls, "2", repositories(1000, &names(2..4)), 0).await;

    assert_eq!(listed(&tls).await.unwrap().len(), 2);
}

#[tokio::test]
async fn full_pages_without_an_end_stop_at_the_limit() {
    let tls = TlsMock::start().await;
    Mock::given(method("GET"))
        .and(path("/installation/repositories"))
        .respond_with(repositories(1000, &names(0..100)))
        .expect(10)
        .mount(tls.server())
        .await;

    assert_eq!(listed(&tls).await.unwrap().len(), REPOSITORY_LIMIT);
}

#[tokio::test]
async fn more_repositories_than_the_limit_are_refused() {
    let tls = TlsMock::start().await;
    mount_page(&tls, "1", repositories(1001, &names(0..100)), 1).await;

    assert!(is_refused(&listed(&tls).await));
}

#[tokio::test]
async fn a_name_that_is_not_the_name_of_a_repository_is_refused() {
    let cases = [
        ("example-owner", "../other"),
        ("example-owner", "a/b"),
        ("example-owner", ""),
        ("example-owner", ".."),
        ("example-owner", "a b"),
        ("example-owner", "a?b"),
        ("example-owner/x", "repo"),
        ("", "repo"),
        // Two parts that name an enterprise and no repository.
        ("enterprises", "example"),
    ];
    for (owner, name) in cases {
        let tls = TlsMock::start().await;
        let body = json!({ "total_count": 1, "repositories": [repository(owner, name)] });
        mount_page(&tls, "1", ResponseTemplate::new(200).set_body_json(body), 1).await;

        assert!(is_refused(&listed(&tls).await), "{owner:?} {name:?}");
    }
}

// app_runner_token

#[tokio::test]
async fn a_runner_token_is_asked_as_the_installation() {
    let url = GitHubUrl::parse("https://github.com/example-owner/example-repo").unwrap();
    for (kind, part) in [
        (TokenKind::Registration, "registration-token"),
        (TokenKind::Remove, "remove-token"),
    ] {
        let tls = TlsMock::start().await;
        Mock::given(method("POST"))
            .and(path(format!(
                "/repos/example-owner/example-repo/actions/runners/{part}"
            )))
            .and(header("authorization", format!("Bearer {TOKEN}")))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "token": "runner-value-for-tests",
                "expires_at": "2020-01-22T12:13:35.123-08:00",
            })))
            .expect(1)
            .mount(tls.server())
            .await;

        let token = api(&tls)
            .app_runner_token(&client(&tls), &url, &secret(TOKEN), kind)
            .await
            .unwrap();

        assert_eq!(token.expose(), "runner-value-for-tests");
    }
}
