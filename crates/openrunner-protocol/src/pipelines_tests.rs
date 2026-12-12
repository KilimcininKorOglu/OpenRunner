use std::time::Duration;

use openrunner_testkit::TlsMock;
use serde_json::json;
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, ResponseTemplate};

use super::*;

const CONNECTION: &str =
    include_str!("../../../tests/fixtures/protocol/official/get-apis-connectionData-200.json");
const POOLS: &str = include_str!(
    "../../../tests/fixtures/protocol/official/get-apis-distributedtask-pools-200.json"
);
const NO_AGENT: &str = include_str!(
    "../../../tests/fixtures/protocol/official/get-apis-distributedtask-pools-agents-200.json"
);
const EXISTING: &str = include_str!(
    "../../../tests/fixtures/protocol/official/get-apis-distributedtask-pools-agents-200-existing.json"
);
const ADD: &str = include_str!(
    "../../../tests/fixtures/protocol/official/post-apis-distributedtask-pools-agents-200.json"
);
const REPLACE: &str = include_str!(
    "../../../tests/fixtures/protocol/official/put-apis-distributedtask-pools-agents-200.json"
);

const DELETE: &str = include_str!(
    "../../../tests/fixtures/protocol/official/delete-apis-distributedtask-pools-agents-204.json"
);

const TENANT_TOKEN: &str = "tenant-value-for-tests";
const TENANT_PATH: &str = "/example-tenant";

fn fixture(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

fn no_pause(_: Duration) -> Duration {
    Duration::ZERO
}

fn pipelines(tls: &TlsMock) -> Pipelines {
    // The recorded tenant URL ends with `/`; this one does not, so the
    // endpoints must not depend on it.
    let tenant = Tenant {
        url: Url::parse(&tls.url(TENANT_PATH)).unwrap(),
        token: Secret::new(TENANT_TOKEN.to_owned()),
        use_runner_admin_flow: false,
    };
    Pipelines::with_pause(&tenant, vss::CONNECTION, no_pause)
}

fn client(tls: &TlsMock) -> Client {
    tls.trusting(crate::http::client_builder()).build().unwrap()
}

fn answer(exchange: &Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(&exchange["response"]["body"])
}

fn bearer() -> String {
    format!("Bearer {TENANT_TOKEN}")
}

fn new_agent(ephemeral: bool, disable_update: bool) -> NewAgent {
    NewAgent {
        name: "example-runner".to_owned(),
        labels: match labels("Linux", "ARM64", "openrunner", &["gpu".to_owned()], false) {
            Ok(labels) => labels,
            Err(error) => panic!("labels: {error}"),
        },
        public_key: PublicKey {
            modulus: vec![0xc0, 0x01],
            exponent: vec![0x01, 0x00, 0x01],
        },
        version: "3.0.0".to_owned(),
        os_description: "Linux 6.1.0".to_owned(),
        ephemeral,
        disable_update,
    }
}

/// The recorded request body with the fields this test chose in place of the
/// scrubbed ones and the flags it asks for (the recording asked for neither).
/// Every other key and value stays as recorded.
fn recorded_body(exchange: &Value, agent: &NewAgent) -> Value {
    let mut body = exchange["request"]["body"].clone();
    body["labels"] = serde_json::to_value(&agent.labels).unwrap();
    body["authorization"]["publicKey"] = json!({ "exponent": "AQAB", "modulus": "wAE=" });
    body["version"] = json!(agent.version);
    body["osDescription"] = json!(agent.os_description);
    body["ephemeral"] = json!(agent.ephemeral);
    body["disableUpdate"] = json!(agent.disable_update);
    body
}

// choose_pool.

fn pool(id: i32, name: &str, is_hosted: bool, is_internal: bool) -> Pool {
    Pool {
        id,
        name: name.to_owned(),
        is_hosted,
        is_internal,
    }
}

fn recorded_pools() -> Vec<Pool> {
    serde_json::from_value(fixture(POOLS)["response"]["body"]["value"].clone()).unwrap()
}

#[test]
fn without_a_group_the_internal_pool_is_chosen() {
    // The recorded add went to the internal, self-hosted pool 4.
    let pools = recorded_pools();
    assert_eq!(choose_pool(&pools, None).unwrap().id, 4);
}

#[test]
fn a_group_is_matched_without_case_among_self_hosted_pools() {
    let pools = [
        pool(1, "Default", false, true),
        pool(2, "Build Machines", false, false),
        pool(3, "Hosted", true, false),
    ];
    assert_eq!(choose_pool(&pools, Some("build machines")).unwrap().id, 2);
    assert_eq!(
        choose_pool(&pools, Some("hosted")),
        Err(PoolError::NoGroupNamed("hosted".to_owned()))
    );
    assert_eq!(
        choose_pool(&pools, Some("missing")),
        Err(PoolError::NoGroupNamed("missing".to_owned()))
    );
}

#[test]
fn the_group_name_defaults_to_default_without_an_internal_pool() {
    let pools = [pool(5, "DEFAULT", false, false)];
    assert_eq!(choose_pool(&pools, None).unwrap().id, 5);
    let pools = [pool(6, "other", false, false)];
    assert_eq!(
        choose_pool(&pools, None),
        Err(PoolError::NoGroupNamed("default".to_owned()))
    );
}

#[test]
fn with_only_hosted_pools_the_internal_pool_or_nothing() {
    let pools = [pool(7, "hosted", true, true)];
    assert_eq!(choose_pool(&pools, Some("ignored")).unwrap().id, 7);
    assert_eq!(
        choose_pool(&[pool(8, "hosted", true, false)], None),
        Err(PoolError::NoGroups)
    );
    assert_eq!(choose_pool(&[], None), Err(PoolError::NoGroups));
}

#[test]
fn group_names_compare_by_simple_upper_case() {
    // The case-blind compare maps each character on its own: ß has no single
    // upper-case character and stays ß.
    let pools = [pool(9, "Grüße", false, false)];
    assert_eq!(choose_pool(&pools, Some("GRÜßE")).unwrap().id, 9);
    assert!(choose_pool(&pools, Some("GRÜSSE")).is_err());
    assert!(choose_pool(&pools, Some("GRÜSE")).is_err());
}

#[test]
fn group_names_differ_where_a_letter_has_no_upper_case() {
    // ı and ſ stay unmapped, and ƛ has no upper case (Unicode 15).
    let pools = [
        pool(9, "\u{131}", false, false),
        pool(10, "\u{17f}", false, false),
        pool(11, "\u{19b}", false, false),
    ];
    assert!(choose_pool(&pools, Some("I")).is_err());
    assert!(choose_pool(&pools, Some("S")).is_err());
    assert!(choose_pool(&pools, Some("\u{a7dc}")).is_err());
    assert_eq!(choose_pool(&pools, Some("\u{17f}")).unwrap().id, 10);
}

// labels.

#[test]
fn the_system_labels_come_first_then_the_user_labels() {
    let labels = labels(
        "Linux",
        "X64",
        "openrunner",
        &["gpu".to_owned(), "big".to_owned()],
        false,
    )
    .unwrap();
    let wire = serde_json::to_value(&labels).unwrap();
    assert_eq!(
        wire,
        json!([
            { "id": 0, "name": "self-hosted", "type": "system" },
            { "id": 0, "name": "Linux", "type": "system" },
            { "id": 0, "name": "X64", "type": "system" },
            { "id": 0, "name": "openrunner", "type": "system" },
            { "id": 0, "name": "gpu", "type": "user" },
            { "id": 0, "name": "big", "type": "user" },
        ])
    );
}

#[test]
fn no_default_labels_keeps_only_the_user_labels() {
    let Ok(labels) = labels("Linux", "X64", "openrunner", &["gpu".to_owned()], true) else {
        panic!("labels failed");
    };
    assert_eq!(labels.len(), 1);
    assert_eq!((labels[0].name(), labels[0].is_system()), ("gpu", false));
    assert_eq!(labels_without_user(), Err(NoLabels));
}

#[test]
fn macos_arm64_system_labels_use_macos_and_arm64() {
    let Ok(labels) = labels("macOS", "ARM64", "openrunner", &[], false) else {
        panic!("valid system labels");
    };
    let names: Vec<&str> = labels.iter().map(Label::name).collect();
    assert_eq!(names, ["self-hosted", "macOS", "ARM64", "openrunner"]);
}

fn labels_without_user() -> Result<Vec<Label>, NoLabels> {
    labels("Linux", "X64", "openrunner", &[], true)
}

#[test]
fn rust_architectures_map_to_the_platform_labels() {
    assert_eq!(architecture_label("x86_64"), Some("X64"));
    assert_eq!(architecture_label("aarch64"), Some("ARM64"));
    assert_eq!(architecture_label("arm"), Some("ARM"));
    assert_eq!(architecture_label("x86"), Some("X86"));
    assert_eq!(architecture_label("riscv64"), None);
}

// delete_agent.

#[tokio::test(flavor = "current_thread")]
async fn delete_agent_sends_the_recorded_request() {
    let tls = TlsMock::start().await;
    let exchange = fixture(DELETE);
    let recorded = exchange["request"]["url"].as_str().unwrap();
    // The recorded path after the tenant: pool 0, then the agent id.
    let tail = &recorded[recorded.find("/_apis/").unwrap()..];
    assert_eq!(tail, "/_apis/distributedtask/pools/0/agents/1");
    Mock::given(method("DELETE"))
        .and(path(format!(
            "{TENANT_PATH}/_apis/distributedtask/pools/0/agents/42"
        )))
        .and(header(
            "Accept",
            exchange["request"]["headers"]["Accept"].as_str().unwrap(),
        ))
        .and(header("Authorization", bearer().as_str()))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(tls.server())
        .await;
    pipelines(&tls)
        .delete_agent(&client(&tls), 42)
        .await
        .unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn delete_agent_reports_a_refused_delete() {
    let tls = TlsMock::start().await;
    Mock::given(method("DELETE"))
        .respond_with(ResponseTemplate::new(403).set_body_string("denied"))
        .expect(1)
        .mount(tls.server())
        .await;
    let error = pipelines(&tls)
        .delete_agent(&client(&tls), 42)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, RequestError::Http(crate::http::HttpError::Status { status, .. }) if status.as_u16() == 403),
        "{error}"
    );
}

// connect, pools, find_agent.

#[tokio::test(flavor = "current_thread")]
async fn connect_asks_for_the_recorded_connection_data() {
    let tls = TlsMock::start().await;
    Mock::given(method("GET"))
        .and(path(format!("{TENANT_PATH}/_apis/connectionData")))
        .and(query_param("connectOptions", "1"))
        .and(query_param("lastChangeId", "-1"))
        .and(query_param("lastChangeId64", "-1"))
        .and(header("Accept", "application/json"))
        .and(header("Authorization", bearer().as_str()))
        .respond_with(answer(&fixture(CONNECTION)))
        .expect(1)
        .mount(tls.server())
        .await;
    pipelines(&tls).connect(&client(&tls)).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn the_policy_of_the_connection_sets_how_often_a_call_is_sent() {
    // GITHUB_ACTIONS_RUNNER_HTTP_RETRY=10 gives every VSS connection 10
    // retries, so 11 attempts.
    let tls = TlsMock::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(503))
        .expect(11)
        .mount(tls.server())
        .await;
    let tenant = Tenant {
        url: Url::parse(&tls.url(TENANT_PATH)).unwrap(),
        token: Secret::new(TENANT_TOKEN.to_owned()),
        use_runner_admin_flow: false,
    };
    let pipelines = Pipelines::with_pause(&tenant, vss::Policy::connection(10), no_pause);
    let error = pipelines.connect(&client(&tls)).await.unwrap_err();
    assert!(error.to_string().contains("503"), "{error}");
}

#[tokio::test(flavor = "current_thread")]
async fn pools_reads_the_recorded_pool_list() {
    let tls = TlsMock::start().await;
    Mock::given(method("GET"))
        .and(path(format!("{TENANT_PATH}/_apis/distributedtask/pools")))
        .and(query_param("poolType", "Automation"))
        .and(header(
            "Accept",
            "application/json; api-version=5.1-preview.1",
        ))
        .and(header("Authorization", bearer().as_str()))
        .respond_with(answer(&fixture(POOLS)))
        .expect(1)
        .mount(tls.server())
        .await;
    let pools = pipelines(&tls).pools(&client(&tls)).await.unwrap();
    assert_eq!(pools, recorded_pools());
    assert_eq!(pools.len(), 2);
}

async fn agent_search(tls: &TlsMock, exchange: &Value) {
    Mock::given(method("GET"))
        .and(path(format!(
            "{TENANT_PATH}/_apis/distributedtask/pools/0/agents"
        )))
        .and(query_param("agentName", "example-runner"))
        .and(query_param("includeCapabilities", "False"))
        .and(header(
            "Accept",
            "application/json; api-version=6.0-preview.2",
        ))
        .and(header("Authorization", bearer().as_str()))
        .respond_with(answer(exchange))
        .expect(1)
        .mount(tls.server())
        .await;
}

#[tokio::test(flavor = "current_thread")]
async fn find_agent_searches_every_pool_and_finds_nothing() {
    let tls = TlsMock::start().await;
    agent_search(&tls, &fixture(NO_AGENT)).await;
    let found = pipelines(&tls)
        .find_agent(&client(&tls), "example-runner")
        .await
        .unwrap();
    assert_eq!(found, None);
}

#[tokio::test(flavor = "current_thread")]
async fn find_agent_returns_the_recorded_runner() {
    let tls = TlsMock::start().await;
    let exchange = fixture(EXISTING);
    agent_search(&tls, &exchange).await;
    let found = pipelines(&tls)
        .find_agent(&client(&tls), "example-runner")
        .await
        .unwrap()
        .unwrap();
    let recorded = &exchange["response"]["body"]["value"][0];
    assert_eq!(found.id, 36);
    assert_eq!(json!(found.name), recorded["name"]);
}

#[tokio::test(flavor = "current_thread")]
async fn a_name_with_query_characters_stays_one_parameter() {
    let tls = TlsMock::start().await;
    Mock::given(method("GET"))
        .and(query_param("agentName", "a&b=c d"))
        .and(query_param("includeCapabilities", "False"))
        .respond_with(answer(&fixture(NO_AGENT)))
        .expect(1)
        .mount(tls.server())
        .await;
    pipelines(&tls)
        .find_agent(&client(&tls), "a&b=c d")
        .await
        .unwrap();
}

// add and replace.

async fn add_exchange(tls: &TlsMock, agent: &NewAgent, response: ResponseTemplate) {
    let exchange = fixture(ADD);
    Mock::given(method("POST"))
        .and(path(format!(
            "{TENANT_PATH}/_apis/distributedtask/pools/4/agents"
        )))
        .and(header(
            "Accept",
            "application/json; api-version=6.0-preview.2",
        ))
        .and(header(
            "Content-Type",
            "application/json; charset=utf-8; api-version=6.0-preview.2",
        ))
        .and(header("Authorization", bearer().as_str()))
        .and(body_json(added_body(&exchange, agent)))
        .respond_with(response)
        .expect(1)
        .mount(tls.server())
        .await;
}

fn added_body(exchange: &Value, agent: &NewAgent) -> Value {
    let mut body = recorded_body(exchange, agent);
    // Scrubbed in the fixture; the raw recording holds the default values.
    body["createdOn"] = json!("0001-01-01T00:00:00");
    body["id"] = json!(0);
    body["name"] = json!(agent.name);
    body
}

#[tokio::test(flavor = "current_thread")]
async fn add_sends_the_recorded_body_and_reads_the_answer() {
    let tls = TlsMock::start().await;
    let agent = new_agent(false, false);
    let exchange = fixture(ADD);
    add_exchange(&tls, &agent, answer(&exchange)).await;
    let registered = pipelines(&tls).add(&client(&tls), 4, &agent).await.unwrap();
    let body = &exchange["response"]["body"];
    let authorization = &body["authorization"];
    assert_eq!(json!(registered.agent_id), body["id"]);
    assert_eq!(json!(registered.name), body["name"]);
    assert_eq!(registered.pool_id, 4);
    assert_eq!(json!(registered.client_id), authorization["clientId"]);
    assert_eq!(
        json!(registered.authorization_url.as_str()),
        authorization["authorizationUrl"]
    );
    assert!(registered.require_fips_cryptography);
    assert_eq!(
        registered.server_url_v2.as_ref().map(Url::as_str),
        Some("https://broker.actions.githubusercontent.com/")
    );
    assert!(registered.use_v2_flow);
}

#[tokio::test(flavor = "current_thread")]
async fn replace_sends_the_found_runner_with_the_new_fields() {
    let tls = TlsMock::start().await;
    let agent = new_agent(false, false);
    let existing: ExistingAgent =
        serde_json::from_value(fixture(EXISTING)["response"]["body"]["value"][0].clone()).unwrap();
    let exchange = fixture(REPLACE);
    Mock::given(method("PUT"))
        .and(path(format!(
            "{TENANT_PATH}/_apis/distributedtask/pools/4/agents/36"
        )))
        .and(header(
            "Content-Type",
            "application/json; charset=utf-8; api-version=6.0-preview.2",
        ))
        .and(header("Authorization", bearer().as_str()))
        .and(body_json(recorded_body(&exchange, &agent)))
        .respond_with(answer(&exchange))
        .expect(1)
        .mount(tls.server())
        .await;
    let registered = pipelines(&tls)
        .replace(&client(&tls), 4, &existing, &agent)
        .await
        .unwrap();
    assert_eq!(registered.agent_id, 36);
}

/// An id above both `i32` and `u32` (kept in 64 unsigned bits).
const WIDE_ID: u64 = 4_294_967_297;

#[tokio::test(flavor = "current_thread")]
async fn a_runner_id_wider_than_32_bits_goes_through_replace() {
    let tls = TlsMock::start().await;
    let agent = new_agent(false, false);
    let mut found = fixture(EXISTING)["response"]["body"]["value"][0].clone();
    found["id"] = json!(WIDE_ID);
    let existing: ExistingAgent = serde_json::from_value(found).unwrap();
    let exchange = fixture(REPLACE);
    let mut body = recorded_body(&exchange, &agent);
    body["id"] = json!(WIDE_ID);
    let mut reply = exchange["response"]["body"].clone();
    reply["id"] = json!(WIDE_ID);
    Mock::given(method("PUT"))
        .and(path(format!(
            "{TENANT_PATH}/_apis/distributedtask/pools/4/agents/{WIDE_ID}"
        )))
        .and(body_json(body))
        .respond_with(ResponseTemplate::new(200).set_body_json(reply))
        .expect(1)
        .mount(tls.server())
        .await;
    let registered = pipelines(&tls)
        .replace(&client(&tls), 4, &existing, &agent)
        .await
        .unwrap();
    assert_eq!(registered.agent_id, WIDE_ID);
}

#[tokio::test(flavor = "current_thread")]
async fn a_negative_runner_id_is_refused() {
    let tls = TlsMock::start().await;
    let mut exchange = fixture(EXISTING);
    exchange["response"]["body"]["value"][0]["id"] = json!(-36);
    agent_search(&tls, &exchange).await;
    let error = pipelines(&tls)
        .find_agent(&client(&tls), "example-runner")
        .await
        .unwrap_err();
    assert!(matches!(error, RequestError::Json { .. }), "{error}");
}

#[tokio::test(flavor = "current_thread")]
async fn an_overloaded_server_gets_the_add_again() {
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(tls.server())
        .await;
    let agent = new_agent(false, false);
    add_exchange(&tls, &agent, answer(&fixture(ADD))).await;
    pipelines(&tls).add(&client(&tls), 4, &agent).await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn a_refused_add_keeps_the_server_answer() {
    let tls = TlsMock::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(409).set_body_string("{\"message\":\"exists\"}"))
        .expect(1)
        .mount(tls.server())
        .await;
    let error = pipelines(&tls)
        .add(&client(&tls), 4, &new_agent(false, false))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("exists"), "{error}");
}

// Hostile answers to add: the registration exists on the server, so the error names it.

async fn add_answered(answer_body: Value, agent: &NewAgent) -> AgentError {
    let tls = TlsMock::start().await;
    add_exchange(
        &tls,
        agent,
        ResponseTemplate::new(200).set_body_json(answer_body),
    )
    .await;
    pipelines(&tls)
        .add(&client(&tls), 4, agent)
        .await
        .unwrap_err()
}

fn recorded_answer() -> Value {
    fixture(ADD)["response"]["body"].clone()
}

async fn assert_unusable(answer_body: Value, agent: &NewAgent, reason: &str) {
    let recorded = recorded_answer();
    match add_answered(answer_body, agent).await {
        AgentError::Unusable(unusable) => {
            assert_eq!(unusable.pool_id, 4);
            assert_eq!(json!(unusable.agent_id), recorded["id"]);
            assert_eq!(json!(unusable.name), recorded["name"]);
            assert_eq!(unusable.reason, reason);
        }
        other @ AgentError::Request(_) => panic!("{other}"),
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_client_id_that_is_not_a_guid_is_refused() {
    let agent = new_agent(false, false);
    for value in [
        json!("not-a-guid"),
        json!("aee165f2-61b4-44e0-8629-f27b39e23f2"),
        json!("zee165f2-61b4-44e0-8629-f27b39e23f28"),
        json!(7),
    ] {
        let mut body = recorded_answer();
        body["authorization"]["clientId"] = value.clone();
        if value.is_string() {
            assert_unusable(body, &agent, "the client id is not a GUID").await;
        } else {
            assert!(matches!(
                add_answered(body, &agent).await,
                AgentError::Request(_)
            ));
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_client_id_in_another_guid_form_is_kept_in_the_d_form() {
    // The GUID is read in any form the parser accepts; `.credentials` holds
    // the `D` form.
    let tls = TlsMock::start().await;
    let agent = new_agent(false, false);
    let mut body = recorded_answer();
    let recorded = body["authorization"]["clientId"]
        .as_str()
        .unwrap()
        .to_owned();
    body["authorization"]["clientId"] = json!(format!(" {{{}}}\n", recorded.to_uppercase()));
    add_exchange(&tls, &agent, ResponseTemplate::new(200).set_body_json(body)).await;
    let registered = pipelines(&tls).add(&client(&tls), 4, &agent).await.unwrap();
    assert_eq!(registered.client_id, recorded.to_lowercase());
}

#[tokio::test(flavor = "current_thread")]
async fn an_empty_or_missing_client_id_is_refused() {
    let agent = new_agent(false, false);
    let mut body = recorded_answer();
    body["authorization"]["clientId"] = json!("00000000-0000-0000-0000-000000000000");
    assert_unusable(body, &agent, "the client id is empty").await;
    let mut body = recorded_answer();
    body["authorization"]
        .as_object_mut()
        .unwrap()
        .remove("clientId");
    assert_unusable(body, &agent, "the answer has no client id").await;
    let mut body = recorded_answer();
    body.as_object_mut().unwrap().remove("authorization");
    assert_unusable(body, &agent, "the answer has no authorization").await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_token_url_that_is_not_https_is_refused() {
    let agent = new_agent(false, false);
    for value in [
        json!("http://example.com/token"),
        json!("not a url"),
        json!(null),
    ] {
        let mut body = recorded_answer();
        body["authorization"]["authorizationUrl"] = value;
        assert_unusable(body, &agent, "the authorization URL is not an https URL").await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_broker_url_that_is_not_https_is_refused() {
    let agent = new_agent(false, false);
    for value in [json!("http://example.com/"), json!(5)] {
        let mut body = recorded_answer();
        body["properties"]["ServerUrlV2"]["$value"] = value;
        assert_unusable(body, &agent, "ServerUrlV2 is not an https URL").await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_flag_property_that_is_not_a_boolean_is_refused() {
    let agent = new_agent(false, false);
    for name in ["RequireFipsCryptography", "UseV2Flow"] {
        let mut body = recorded_answer();
        body["properties"][name]["$value"] = json!("true");
        assert_unusable(body, &agent, "a flag property is not a boolean").await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn missing_properties_take_the_defaults() {
    let tls = TlsMock::start().await;
    let agent = new_agent(false, false);
    let mut body = recorded_answer();
    body.as_object_mut().unwrap().remove("properties");
    add_exchange(&tls, &agent, ResponseTemplate::new(200).set_body_json(body)).await;
    let registered = pipelines(&tls).add(&client(&tls), 4, &agent).await.unwrap();
    // RequireFipsCryptography is true when absent; UseV2Flow is false when absent.
    assert!(registered.require_fips_cryptography);
    assert!(!registered.use_v2_flow);
    assert_eq!(registered.server_url_v2, None);
}

// The token URL migration: both properties are needed, the flag with false
// when absent and the URL as a non-empty string.

const MIGRATION_URL: &str = "https://example.com/token-v2";

fn with_migration(flag: Value, url: Value) -> Value {
    let mut body = recorded_answer();
    let properties = &mut body["properties"];
    properties["EnableAuthMigrationByDefault"] = json!({ "$type": "System.Boolean" });
    properties["EnableAuthMigrationByDefault"]["$value"] = flag;
    properties["AuthorizationUrlV2"] = json!({ "$type": "System.String" });
    properties["AuthorizationUrlV2"]["$value"] = url;
    body
}

async fn migration_url_of(body: Value) -> Option<Url> {
    let tls = TlsMock::start().await;
    let agent = new_agent(false, false);
    add_exchange(&tls, &agent, ResponseTemplate::new(200).set_body_json(body)).await;
    let registered = pipelines(&tls).add(&client(&tls), 4, &agent).await.unwrap();
    registered.authorization_url_v2
}

#[tokio::test(flavor = "current_thread")]
async fn the_migration_keeps_the_second_token_url() {
    let url = migration_url_of(with_migration(json!(true), json!(MIGRATION_URL))).await;
    assert_eq!(url.as_ref().map(Url::as_str), Some(MIGRATION_URL));
}

#[tokio::test(flavor = "current_thread")]
async fn the_migration_needs_the_flag_and_a_url() {
    assert_eq!(
        migration_url_of(with_migration(json!(false), json!(MIGRATION_URL))).await,
        None
    );
    assert_eq!(
        migration_url_of(with_migration(json!(true), json!(""))).await,
        None
    );
    let mut body = with_migration(json!(true), json!(MIGRATION_URL));
    body["properties"]
        .as_object_mut()
        .unwrap()
        .remove("EnableAuthMigrationByDefault");
    assert_eq!(migration_url_of(body).await, None);
    let mut body = with_migration(json!(true), json!(MIGRATION_URL));
    body["properties"]
        .as_object_mut()
        .unwrap()
        .remove("AuthorizationUrlV2");
    assert_eq!(migration_url_of(body).await, None);
    // The recorded answer carries neither property.
    assert_eq!(migration_url_of(recorded_answer()).await, None);
}

#[tokio::test(flavor = "current_thread")]
async fn a_bad_migration_property_is_refused() {
    let agent = new_agent(false, false);
    let body = with_migration(json!("true"), json!(MIGRATION_URL));
    assert_unusable(body, &agent, "a flag property is not a boolean").await;
    for url in [
        json!("http://example.com/token-v2"),
        json!("not a url"),
        json!(5),
    ] {
        // Refused even when the flag is off: the server sent a value no
        // registration may use.
        for flag in [json!(true), json!(false)] {
            let body = with_migration(flag, url.clone());
            assert_unusable(body, &agent, "AuthorizationUrlV2 is not an https URL").await;
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_server_that_drops_a_flag_does_not_support_it() {
    // The recorded answer echoes ephemeral and disableUpdate as false.
    assert_unusable(
        recorded_answer(),
        &new_agent(true, false),
        "the server does not support the --ephemeral flag",
    )
    .await;
    assert_unusable(
        recorded_answer(),
        &new_agent(false, true),
        "the server does not support the --disableupdate flag",
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
async fn an_answer_that_is_not_an_agent_is_refused() {
    let agent = new_agent(false, false);
    for body in [
        json!([]),
        json!({ "name": "x" }),
        json!({ "id": "1", "name": "x" }),
    ] {
        assert!(matches!(
            add_answered(body, &agent).await,
            AgentError::Request(_)
        ));
    }
}
