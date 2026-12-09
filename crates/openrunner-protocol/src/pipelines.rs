//! The pipelines (VSS) calls of `config.sh` when runner-registration does not
//! select the runner-admin flow: the connection check, the runner groups, the
//! search for a runner with the same name, and adding or replacing the runner
//! (`ConfigurationManager.cs:218-420`, `RunnerServer.cs`). Every call carries
//! the tenant token and goes through the VSS retry policy.

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use reqwest::{Client, RequestBuilder, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::github::{self, RequestError, Secret, Tenant};
use crate::guid::Guid;
use crate::http;
use crate::key::PublicKey;
use crate::vss;

const ACCEPT_JSON: &str = "application/json";
/// The API version of the pool list (`official/get-apis-distributedtask-pools-200.json`).
const ACCEPT_POOLS: &str = "application/json; api-version=5.1-preview.1";
/// The API version of the agent calls (`official/*-pools-agents-*.json`).
const ACCEPT_AGENTS: &str = "application/json; api-version=6.0-preview.2";
const AGENT_BODY: &str = "application/json; charset=utf-8; api-version=6.0-preview.2";

/// The agent search covers every pool (`RunnerServer.cs:236`).
const ALL_POOLS: i32 = 0;
/// `GetRunnerGroupName` without a default pool.
const DEFAULT_GROUP: &str = "default";
/// A new agent's fields the server fills in, as the recorded POST sends them.
const NEW_CREATED_ON: &str = "0001-01-01T00:00:00";
const PROVISIONED: &str = "Provisioned";

/// A runner group (`TaskAgentPool`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pool {
    pub id: i32,
    pub name: String,
    #[serde(default)]
    pub is_hosted: bool,
    #[serde(default)]
    pub is_internal: bool,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum PoolError {
    #[error("could not find any self-hosted runner groups")]
    NoGroups,
    #[error("could not find any self-hosted runner group named \"{0}\"")]
    NoGroupNamed(String),
}

/// The pool a runner joins (`ConfigurationManager.cs:226-251`): when a
/// self-hosted pool exists, the one named `group` (default: the internal
/// pool's name, else `default`), compared without case; otherwise the
/// internal pool.
///
/// # Errors
///
/// Fails when no pool matches.
pub fn choose_pool<'a>(pools: &'a [Pool], group: Option<&str>) -> Result<&'a Pool, PoolError> {
    let internal = pools.iter().find(|pool| pool.is_internal);
    if pools.iter().all(|pool| pool.is_hosted) {
        return internal.ok_or(PoolError::NoGroups);
    }
    let name = group
        .or(internal.map(|pool| pool.name.as_str()))
        .unwrap_or(DEFAULT_GROUP);
    pools
        .iter()
        .find(|pool| !pool.is_hosted && same_ignoring_case(&pool.name, name))
        .ok_or_else(|| PoolError::NoGroupNamed(name.to_owned()))
}

/// `StringComparison.OrdinalIgnoreCase`: each character in its simple upper
/// case.
fn same_ignoring_case(left: &str, right: &str) -> bool {
    left.chars()
        .map(simple_upper)
        .eq(right.chars().map(simple_upper))
}

fn simple_upper(c: char) -> char {
    let mut upper = c.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(single), None) => single,
        _ => c,
    }
}

/// The architecture label of `VarUtil.OSArchitecture` for a Rust target
/// architecture (`std::env::consts::ARCH`).
#[must_use]
pub fn architecture_label(arch: &str) -> Option<&'static str> {
    match arch {
        "x86_64" => Some("X64"),
        "aarch64" => Some("ARM64"),
        "arm" => Some("ARM"),
        "x86" => Some("X86"),
        _ => None,
    }
}

/// `AgentLabel` with its default id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Label {
    id: i32,
    name: String,
    #[serde(rename = "type")]
    kind: &'static str,
}

impl Label {
    fn new(name: &str, kind: &'static str) -> Self {
        Self {
            id: 0,
            name: name.to_owned(),
            kind,
        }
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub fn is_system(&self) -> bool {
        self.kind == "system"
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "disabling default labels via --no-default-labels without specifying --labels is not supported"
)]
pub struct NoLabels;

/// The labels of a runner (`ConfigurationManager.cs:655-670`): the system
/// labels `self-hosted`, `Linux`, the architecture and the `OpenRunner`
/// label, then the user labels. `--no-default-labels` drops every system
/// label.
///
/// # Errors
///
/// Refuses `--no-default-labels` without user labels.
pub fn labels(
    architecture: &str,
    product: &str,
    user: &[String],
    no_default_labels: bool,
) -> Result<Vec<Label>, NoLabels> {
    if no_default_labels && user.is_empty() {
        return Err(NoLabels);
    }
    let system = if no_default_labels {
        Vec::new()
    } else {
        vec!["self-hosted", "Linux", architecture, product]
    };
    let system = system.into_iter().map(|name| Label::new(name, "system"));
    let user = user.iter().map(|name| Label::new(name, "user"));
    Ok(system.chain(user).collect())
}

/// What `config.sh` sends about a runner.
#[derive(Clone, Debug)]
pub struct NewAgent {
    pub name: String,
    pub labels: Vec<Label>,
    pub public_key: PublicKey,
    pub version: String,
    pub os_description: String,
    pub ephemeral: bool,
    pub disable_update: bool,
}

#[derive(Serialize)]
struct WirePublicKey {
    exponent: String,
    modulus: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WireAuthorization {
    public_key: WirePublicKey,
}

impl WireAuthorization {
    fn of(key: &PublicKey) -> Self {
        Self {
            public_key: WirePublicKey {
                exponent: BASE64.encode(&key.exponent),
                modulus: BASE64.encode(&key.modulus),
            },
        }
    }
}

/// The body of `POST pools/{pool}/agents` (`CreateNewAgent`).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AddBody<'a> {
    labels: &'a [Label],
    max_parallelism: i32,
    created_on: &'static str,
    authorization: WireAuthorization,
    id: i32,
    name: &'a str,
    version: &'a str,
    os_description: &'a str,
    ephemeral: bool,
    disable_update: bool,
    status: i32,
    provisioning_state: &'static str,
}

impl<'a> AddBody<'a> {
    fn of(agent: &'a NewAgent) -> Self {
        Self {
            labels: &agent.labels,
            max_parallelism: 1,
            created_on: NEW_CREATED_ON,
            authorization: WireAuthorization::of(&agent.public_key),
            id: 0,
            name: &agent.name,
            version: &agent.version,
            os_description: &agent.os_description,
            ephemeral: agent.ephemeral,
            disable_update: agent.disable_update,
            status: 0,
            provisioning_state: PROVISIONED,
        }
    }
}

/// A runner the agent search found. The fields the server owns go back
/// unchanged in a replace.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExistingAgent {
    pub id: u64,
    pub name: String,
    #[serde(default)]
    created_on: Value,
    #[serde(default)]
    enabled: Value,
    #[serde(default)]
    status: Value,
    #[serde(default)]
    provisioning_state: Value,
}

/// The body of `PUT pools/{pool}/agents/{id}` (`UpdateExistingAgent`).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ReplaceBody<'a> {
    labels: &'a [Label],
    max_parallelism: i32,
    #[serde(skip_serializing_if = "Value::is_null")]
    created_on: &'a Value,
    authorization: WireAuthorization,
    id: u64,
    name: &'a str,
    version: &'a str,
    os_description: &'a str,
    #[serde(skip_serializing_if = "Value::is_null")]
    enabled: &'a Value,
    ephemeral: bool,
    disable_update: bool,
    #[serde(skip_serializing_if = "Value::is_null")]
    status: &'a Value,
    #[serde(skip_serializing_if = "Value::is_null")]
    provisioning_state: &'a Value,
}

impl<'a> ReplaceBody<'a> {
    fn of(existing: &'a ExistingAgent, agent: &'a NewAgent) -> Self {
        Self {
            labels: &agent.labels,
            max_parallelism: 1,
            created_on: &existing.created_on,
            authorization: WireAuthorization::of(&agent.public_key),
            id: existing.id,
            name: &existing.name,
            version: &agent.version,
            os_description: &agent.os_description,
            enabled: &existing.enabled,
            ephemeral: agent.ephemeral,
            disable_update: agent.disable_update,
            status: &existing.status,
            provisioning_state: &existing.provisioning_state,
        }
    }
}

/// A registered runner: what `.runner` and `.credentials` need.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registered {
    pub pool_id: i32,
    pub agent_id: u64,
    pub name: String,
    pub client_id: String,
    /// The URL the token request goes to.
    pub authorization_url: Url,
    /// Set when the server turns on the token URL migration; `.credentials`
    /// then also holds `enableAuthMigrationByDefault` and `authorizationUrlV2`
    /// (`ConfigurationManager.cs:409-415`).
    pub authorization_url_v2: Option<Url>,
    pub require_fips_cryptography: bool,
    pub server_url_v2: Option<Url>,
    pub use_v2_flow: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentAnswer {
    id: u64,
    name: String,
    #[serde(default)]
    ephemeral: bool,
    #[serde(default)]
    disable_update: bool,
    authorization: Option<AnswerAuthorization>,
    #[serde(default)]
    properties: serde_json::Map<String, Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnswerAuthorization {
    authorization_url: Option<String>,
    client_id: Option<String>,
}

#[derive(Deserialize)]
struct AgentList {
    #[serde(default)]
    value: Vec<ExistingAgent>,
}

#[derive(Deserialize)]
struct PoolList {
    #[serde(default)]
    value: Vec<Pool>,
}

/// An answer to add or replace that leaves a runner on the server which this
/// process cannot use; the user has to remove it.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "runner {name} (id {agent_id}) is registered in runner group {pool_id}, but {reason}; remove it before you configure again"
)]
pub struct Unusable {
    pub pool_id: i32,
    pub agent_id: u64,
    pub name: String,
    pub reason: &'static str,
}

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error(transparent)]
    Request(#[from] RequestError),
    #[error(transparent)]
    Unusable(#[from] Unusable),
}

/// The pipelines API of one tenant.
#[derive(Clone, Debug)]
pub struct Pipelines {
    /// The tenant URL, with or without a closing `/`.
    base: Url,
    token: Secret,
    /// The retries of the connection (`GITHUB_ACTIONS_RUNNER_HTTP_RETRY`).
    policy: vss::Policy,
    /// Turns each retry wait into the time slept; tests sleep zero.
    pause: fn(Duration) -> Duration,
}

impl Pipelines {
    #[must_use]
    pub fn new(tenant: &Tenant, policy: vss::Policy) -> Self {
        Self::with_pause(tenant, policy, |wait| wait)
    }

    #[must_use]
    pub fn with_pause(
        tenant: &Tenant,
        policy: vss::Policy,
        pause: fn(Duration) -> Duration,
    ) -> Self {
        Self {
            base: tenant.url.clone(),
            token: tenant.token.clone(),
            policy,
            pause,
        }
    }

    /// The retry policy of every call.
    #[must_use]
    pub const fn policy(&self) -> vss::Policy {
        self.policy
    }

    pub(crate) fn endpoint(&self, segments: &[&str], query: &[(&str, &str)]) -> Url {
        let mut url = self.base.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop_if_empty().extend(segments);
        }
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        url
    }

    pub(crate) async fn send<B>(
        &self,
        endpoint: &Url,
        build: B,
    ) -> Result<reqwest::Response, RequestError>
    where
        B: Fn() -> RequestBuilder,
    {
        let response = vss::send_with(
            self.policy,
            endpoint.as_str(),
            || build().bearer_auth(self.token.expose()),
            self.pause,
        )
        .await?;
        Ok(response)
    }

    /// `GET _apis/connectionData`, the connection check of `ConnectAsync`.
    ///
    /// # Errors
    ///
    /// Fails on a transport error, a non-success status or an answer that is
    /// not JSON.
    pub async fn connect(&self, client: &Client) -> Result<(), RequestError> {
        let query = [
            ("connectOptions", "1"),
            ("lastChangeId", "-1"),
            ("lastChangeId64", "-1"),
        ];
        let endpoint = self.endpoint(&["_apis", "connectionData"], &query);
        let response = self
            .send(&endpoint, || {
                client.get(endpoint.clone()).header(ACCEPT, ACCEPT_JSON)
            })
            .await?;
        github::json::<Value>(&endpoint, response).await.map(drop)
    }

    /// The runner groups (`GetAgentPoolsAsync`).
    ///
    /// # Errors
    ///
    /// Fails on a transport error, a non-success status or an answer that is
    /// not a pool list.
    pub async fn pools(&self, client: &Client) -> Result<Vec<Pool>, RequestError> {
        let endpoint = self.endpoint(
            &["_apis", "distributedtask", "pools"],
            &[("poolType", "Automation")],
        );
        let response = self
            .send(&endpoint, || {
                client.get(endpoint.clone()).header(ACCEPT, ACCEPT_POOLS)
            })
            .await?;
        let list: PoolList = github::json(&endpoint, response).await?;
        Ok(list.value)
    }

    /// The first runner named `name` in any pool (`GetAgentsAsync`).
    ///
    /// # Errors
    ///
    /// Fails on a transport error, a non-success status or an answer that is
    /// not an agent list.
    pub async fn find_agent(
        &self,
        client: &Client,
        name: &str,
    ) -> Result<Option<ExistingAgent>, RequestError> {
        let pool = ALL_POOLS.to_string();
        let endpoint = self.endpoint(
            &["_apis", "distributedtask", "pools", &pool, "agents"],
            &[("agentName", name), ("includeCapabilities", "False")],
        );
        let response = self
            .send(&endpoint, || {
                client.get(endpoint.clone()).header(ACCEPT, ACCEPT_AGENTS)
            })
            .await?;
        let list: AgentList = github::json(&endpoint, response).await?;
        Ok(list.value.into_iter().next())
    }

    /// Deletes runner `agent_id` (`DeleteAgentAsync`). The runner sends pool
    /// 0; the server ignores the pool (`RunnerServer.cs:251-254`).
    ///
    /// # Errors
    ///
    /// Fails on a transport error and a non-success status.
    pub async fn delete_agent(&self, client: &Client, agent_id: u64) -> Result<(), RequestError> {
        let pool = ALL_POOLS.to_string();
        let id = agent_id.to_string();
        let endpoint = self.endpoint(
            &["_apis", "distributedtask", "pools", &pool, "agents", &id],
            &[],
        );
        let response = self
            .send(&endpoint, || {
                client
                    .delete(endpoint.clone())
                    .header(ACCEPT, ACCEPT_AGENTS)
            })
            .await?;
        http::success_body(response).await?;
        Ok(())
    }

    /// Adds a runner to `pool_id` (`AddAgentAsync`).
    ///
    /// # Errors
    ///
    /// Fails on a transport error, a non-success status, and with
    /// [`Unusable`] when the answer cannot be used.
    pub async fn add(
        &self,
        client: &Client,
        pool_id: i32,
        agent: &NewAgent,
    ) -> Result<Registered, AgentError> {
        let pool = pool_id.to_string();
        let endpoint = self.endpoint(&["_apis", "distributedtask", "pools", &pool, "agents"], &[]);
        let body =
            serde_json::to_string(&AddBody::of(agent)).map_err(|source| RequestError::Json {
                url: endpoint.to_string(),
                source,
            })?;
        let response = self
            .send(&endpoint, || {
                agent_request(client.post(endpoint.clone()), &body)
            })
            .await?;
        let answer: AgentAnswer = github::json(&endpoint, response).await?;
        Ok(registered(pool_id, agent, &answer)?)
    }

    /// Replaces `existing` with `agent` in `pool_id` (`ReplaceAgentAsync`).
    ///
    /// # Errors
    ///
    /// Fails on a transport error, a non-success status, and with
    /// [`Unusable`] when the answer cannot be used.
    pub async fn replace(
        &self,
        client: &Client,
        pool_id: i32,
        existing: &ExistingAgent,
        agent: &NewAgent,
    ) -> Result<Registered, AgentError> {
        let pool = pool_id.to_string();
        let id = existing.id.to_string();
        let endpoint = self.endpoint(
            &["_apis", "distributedtask", "pools", &pool, "agents", &id],
            &[],
        );
        let body = serde_json::to_string(&ReplaceBody::of(existing, agent)).map_err(|source| {
            RequestError::Json {
                url: endpoint.to_string(),
                source,
            }
        })?;
        let response = self
            .send(&endpoint, || {
                agent_request(client.put(endpoint.clone()), &body)
            })
            .await?;
        let answer: AgentAnswer = github::json(&endpoint, response).await?;
        Ok(registered(pool_id, agent, &answer)?)
    }
}

fn agent_request(builder: RequestBuilder, body: &str) -> RequestBuilder {
    builder
        .header(ACCEPT, ACCEPT_AGENTS)
        .header(CONTENT_TYPE, AGENT_BODY)
        .body(body.to_owned())
}

/// Checks the answer of add or replace (`ConfigurationManager.cs:310-320`,
/// `:372-382`, `:389-404`).
fn registered(
    pool_id: i32,
    agent: &NewAgent,
    answer: &AgentAnswer,
) -> Result<Registered, Unusable> {
    let unusable = |reason| Unusable {
        pool_id,
        agent_id: answer.id,
        name: answer.name.clone(),
        reason,
    };
    check_flags(agent, answer).map_err(unusable)?;
    let authorization = answer
        .authorization
        .as_ref()
        .ok_or_else(|| unusable("the answer has no authorization"))?;
    let client_id = client_id(authorization.client_id.as_deref()).map_err(unusable)?;
    let authorization_url =
        https_url(authorization.authorization_url.as_deref()).map_err(unusable)?;
    let properties = Properties::read(&answer.properties).map_err(unusable)?;
    Ok(Registered {
        pool_id,
        agent_id: answer.id,
        name: answer.name.clone(),
        client_id,
        authorization_url,
        authorization_url_v2: properties.authorization_url_v2,
        require_fips_cryptography: properties.require_fips_cryptography,
        server_url_v2: properties.server_url_v2,
        use_v2_flow: properties.use_v2_flow,
    })
}

/// A server that drops `--ephemeral` or `--disableupdate` does not support it.
fn check_flags(agent: &NewAgent, answer: &AgentAnswer) -> Result<(), &'static str> {
    if agent.disable_update && !answer.disable_update {
        return Err("the server does not support the --disableupdate flag");
    }
    if agent.ephemeral && !answer.ephemeral {
        return Err("the server does not support the --ephemeral flag");
    }
    Ok(())
}

/// A non-empty GUID in any form .NET reads, in the `D` format the credentials
/// file keeps (`ToString("D")`, `ConfigurationManager.cs:401-406`).
pub(crate) fn client_id(value: Option<&str>) -> Result<String, &'static str> {
    let value = value.ok_or("the answer has no client id")?;
    let guid = Guid::parse(value).ok_or("the client id is not a GUID")?;
    if guid.is_empty() {
        return Err("the client id is empty");
    }
    Ok(guid.to_string())
}

fn https_url(value: Option<&str>) -> Result<Url, &'static str> {
    value
        .and_then(|text| Url::parse(text).ok())
        .filter(|url| url.scheme() == "https")
        .ok_or("the authorization URL is not an https URL")
}

/// The `properties` of an agent answer: `{"Name": {"$type": ..., "$value": ...}}`.
struct Properties {
    require_fips_cryptography: bool,
    server_url_v2: Option<Url>,
    use_v2_flow: bool,
    authorization_url_v2: Option<Url>,
}

impl Properties {
    fn read(map: &serde_json::Map<String, Value>) -> Result<Self, &'static str> {
        let migration = flag(map, "EnableAuthMigrationByDefault", false)?;
        let authorization_url_v2 = migration_url(map)?.filter(|_| migration);
        let server_url_v2 = match property(map, "ServerUrlV2") {
            None => None,
            Some(value) => Some(
                value
                    .as_str()
                    .and_then(|text| Url::parse(text).ok())
                    .filter(|url| url.scheme() == "https")
                    .ok_or("ServerUrlV2 is not an https URL")?,
            ),
        };
        Ok(Self {
            require_fips_cryptography: flag(map, "RequireFipsCryptography", true)?,
            server_url_v2,
            use_v2_flow: flag(map, "UseV2Flow", false)?,
            authorization_url_v2,
        })
    }
}

/// `AuthorizationUrlV2`: the runner keeps it only when it is a non-empty
/// string (`TryGetValue<string>` and `IsNullOrEmpty`); a value it would keep
/// must be an https URL.
fn migration_url(map: &serde_json::Map<String, Value>) -> Result<Option<Url>, &'static str> {
    let refused = "AuthorizationUrlV2 is not an https URL";
    match property(map, "AuthorizationUrlV2") {
        None => Ok(None),
        Some(Value::String(text)) if text.is_empty() => Ok(None),
        Some(Value::String(text)) => Url::parse(text)
            .ok()
            .filter(|url| url.scheme() == "https")
            .map(Some)
            .ok_or(refused),
        Some(_) => Err(refused),
    }
}

fn property<'a>(map: &'a serde_json::Map<String, Value>, name: &str) -> Option<&'a Value> {
    map.get(name).and_then(|entry| entry.get("$value"))
}

/// `PropertiesCollection.GetValue(name, default)`.
fn flag(
    map: &serde_json::Map<String, Value>,
    name: &str,
    default: bool,
) -> Result<bool, &'static str> {
    match property(map, name) {
        None => Ok(default),
        Some(value) => value.as_bool().ok_or("a flag property is not a boolean"),
    }
}

#[cfg(test)]
#[path = "pipelines_tests.rs"]
mod tests;
