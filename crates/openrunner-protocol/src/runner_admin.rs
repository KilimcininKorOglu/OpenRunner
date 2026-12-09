//! The runner-admin calls of `config.sh`, used when runner-registration
//! selects that flow (`use_v2_flow`): the runner groups, the search for a
//! runner with the same name, and adding or replacing the runner
//! (`RunnerDotcomServer.cs:45-176`, `ConfigurationManager.cs:218-363`). Every
//! call goes to the github.com API with the registration token as
//! `RemoteAuth`, and `RetryRequest` tries it three times on any error but 404.
//! The checks of the answer run after the retry, so a refused answer never
//! sends the registration again.

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use reqwest::{Client, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::github::{self, ATTEMPTS, Api, GitHubUrl, JSON_UTF8, RequestError, Secret};
use crate::http;
use crate::pipelines::{self, AgentError, Label, NewAgent, Pool, Registered, Unusable};
use crate::retry;

/// A runner the name search found (`ListRunnersResponse.ToTaskAgents`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ExistingRunner {
    pub id: u64,
    pub name: String,
}

/// `RunnerGroupList`.
#[derive(Deserialize)]
struct GroupList {
    runner_groups: Option<Vec<Group>>,
}

/// `RunnerGroup`, read as a pool the way `ToAgentPoolList` does: the default
/// group is the internal pool.
#[derive(Deserialize)]
struct Group {
    id: i32,
    name: String,
    #[serde(default)]
    default: bool,
    #[serde(default)]
    is_hosted: bool,
}

impl Group {
    fn into_pool(self) -> Pool {
        Pool {
            id: self.id,
            name: self.name,
            is_hosted: self.is_hosted,
            is_internal: self.default,
        }
    }
}

/// `ListRunnersResponse`.
#[derive(Deserialize)]
struct RunnerList {
    runners: Option<Vec<ExistingRunner>>,
}

/// The body of `POST actions/runners/register`, in the order of
/// `AddOrReplaceRunner`.
#[derive(Serialize)]
struct RegisterBody<'a> {
    url: &'a str,
    group_id: i32,
    name: &'a str,
    version: &'a str,
    updates_disabled: bool,
    ephemeral: bool,
    labels: &'a [Label],
    public_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    runner_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    replace: Option<bool>,
}

/// `Runner`; the fields are checked after the retry.
#[derive(Deserialize)]
struct RunnerAnswer {
    id: Option<u64>,
    authorization: Option<RunnerAuthorization>,
}

#[derive(Deserialize)]
struct RunnerAuthorization {
    authorization_url: Option<String>,
    legacy_authorization_url: Option<String>,
    server_url: Option<String>,
    client_id: Option<String>,
}

impl Api {
    /// The runner groups of the scope (`GetRunnerGroupsAsync`).
    ///
    /// # Errors
    ///
    /// Fails when every attempt fails, at once on 404, and when the answer
    /// has no group list.
    pub async fn runner_groups(
        &self,
        client: &Client,
        url: &GitHubUrl,
        token: &Secret,
    ) -> Result<Vec<Pool>, RequestError> {
        let endpoint = self.endpoint(&format!("{}/actions/runner-groups", url.api_path()))?;
        let list: GroupList = self.admin_get(client, &endpoint, token).await?;
        let groups = list
            .runner_groups
            .ok_or_else(|| github::invalid(&endpoint, "the answer has no runner group list"))?;
        Ok(groups.into_iter().map(Group::into_pool).collect())
    }

    /// The first runner named `name` (`GetRunnerByNameAsync`).
    ///
    /// # Errors
    ///
    /// Fails when every attempt fails, at once on 404, and when the answer
    /// has no runner list.
    pub async fn find_runner(
        &self,
        client: &Client,
        url: &GitHubUrl,
        token: &Secret,
        name: &str,
    ) -> Result<Option<ExistingRunner>, RequestError> {
        let mut endpoint = self.endpoint(&format!("{}/actions/runners", url.api_path()))?;
        endpoint.set_query(Some(&format!("name={}", escape_data_string(name))));
        let list: RunnerList = self.admin_get(client, &endpoint, token).await?;
        let runners = list
            .runners
            .ok_or_else(|| github::invalid(&endpoint, "the answer has no runner list"))?;
        Ok(runners.into_iter().next())
    }

    /// Registers a new runner in group `group_id` (`AddRunnerAsync`).
    ///
    /// # Errors
    ///
    /// Fails like [`Api::replace_runner`].
    pub async fn add_runner(
        &self,
        client: &Client,
        url: &GitHubUrl,
        token: &Secret,
        group_id: i32,
        agent: &NewAgent,
    ) -> Result<Registered, AgentError> {
        self.register(client, url, token, group_id, agent, None)
            .await
    }

    /// Registers `agent` in place of `existing` (`ReplaceRunnerAsync`).
    ///
    /// # Errors
    ///
    /// [`AgentError::Request`] when every attempt fails, at once on 404, and
    /// when the answer has no runner id; [`AgentError::Unusable`] when the
    /// runner is registered but the answer cannot be used.
    pub async fn replace_runner(
        &self,
        client: &Client,
        url: &GitHubUrl,
        token: &Secret,
        group_id: i32,
        existing: &ExistingRunner,
        agent: &NewAgent,
    ) -> Result<Registered, AgentError> {
        self.register(client, url, token, group_id, agent, Some(existing.id))
            .await
    }

    /// Deletes runner `runner_id` with a remove token (`DeleteRunnerAsync`).
    /// Any success status ends the call; a body is read as JSON, as
    /// `RetryRequest` does, and the call is tried again when it is not.
    ///
    /// # Errors
    ///
    /// Fails when every attempt fails and at once on 404.
    pub async fn delete_runner(
        &self,
        client: &Client,
        url: &GitHubUrl,
        token: &Secret,
        runner_id: u64,
    ) -> Result<(), RequestError> {
        let endpoint = self.endpoint(&format!("{}/actions/runners/{runner_id}", url.api_path()))?;
        let authorization = github::remote_auth(&endpoint, token)?;
        retry::with_retries(ATTEMPTS, self.wait, || async {
            let response = client
                .delete(endpoint.clone())
                .header(AUTHORIZATION, authorization.clone())
                .timeout(http::REQUEST_TIMEOUT)
                .send()
                .await
                .map_err(|source| github::transport(&endpoint, source))?;
            let body = http::success_body(response).await?;
            if body.is_empty() {
                return Ok(());
            }
            serde_json::from_slice::<serde_json::Value>(&body)
                .map(drop)
                .map_err(|source| RequestError::Json {
                    url: endpoint.to_string(),
                    source,
                })
        })
        .await
    }

    async fn register(
        &self,
        client: &Client,
        url: &GitHubUrl,
        token: &Secret,
        group_id: i32,
        agent: &NewAgent,
        runner_id: Option<u64>,
    ) -> Result<Registered, AgentError> {
        let endpoint = self.endpoint("actions/runners/register")?;
        let body = RegisterBody {
            url: url.as_str(),
            group_id,
            name: &agent.name,
            version: &agent.version,
            updates_disabled: agent.disable_update,
            ephemeral: agent.ephemeral,
            labels: &agent.labels,
            public_key: agent.public_key.to_xml(),
            runner_id,
            replace: runner_id.map(|_| true),
        };
        let body = serde_json::to_string(&body).map_err(|source| RequestError::Json {
            url: endpoint.to_string(),
            source,
        })?;
        let authorization = github::remote_auth(&endpoint, token)?;
        let answer: RunnerAnswer = retry::with_retries(ATTEMPTS, self.wait, || async {
            let response = client
                .post(endpoint.clone())
                .header(AUTHORIZATION, authorization.clone())
                .header(CONTENT_TYPE, JSON_UTF8)
                .body(body.clone())
                .timeout(http::REQUEST_TIMEOUT)
                .send()
                .await
                .map_err(|source| github::transport(&endpoint, source))?;
            github::json(&endpoint, response).await
        })
        .await?;
        registered(&endpoint, group_id, &agent.name, answer)
    }

    async fn admin_get<T: DeserializeOwned>(
        &self,
        client: &Client,
        endpoint: &Url,
        token: &Secret,
    ) -> Result<T, RequestError> {
        let authorization = github::remote_auth(endpoint, token)?;
        retry::with_retries(ATTEMPTS, self.wait, || async {
            let response = client
                .get(endpoint.clone())
                .header(AUTHORIZATION, authorization.clone())
                .timeout(http::REQUEST_TIMEOUT)
                .send()
                .await
                .map_err(|source| github::transport(endpoint, source))?;
            github::json(endpoint, response).await
        })
        .await
    }
}

/// What the runner keeps of a runner-admin answer
/// (`ConfigurationManager.cs:288-299`, `:346-360`): the broker URL, the V2
/// flow, and, when a legacy token URL is given, the legacy URL for tokens
/// with the new one kept for the migration. The name is the runner's own.
fn registered(
    endpoint: &Url,
    pool_id: i32,
    name: &str,
    answer: RunnerAnswer,
) -> Result<Registered, AgentError> {
    let agent_id = answer
        .id
        .filter(|&id| id != 0)
        .ok_or_else(|| github::invalid(endpoint, "the answer has no runner id"))?;
    let unusable = |reason| Unusable {
        pool_id,
        agent_id,
        name: name.to_owned(),
        reason,
    };
    let authorization = answer
        .authorization
        .ok_or_else(|| unusable("the answer has no authorization"))?;
    let client_id = pipelines::client_id(authorization.client_id.as_deref()).map_err(unusable)?;
    let urls = AnswerUrls::read(&authorization).map_err(unusable)?;
    Ok(Registered {
        pool_id,
        agent_id,
        name: name.to_owned(),
        client_id,
        authorization_url: urls.authorization_url,
        authorization_url_v2: urls.authorization_url_v2,
        // The runner reads it from its own agent, which never holds it.
        require_fips_cryptography: true,
        server_url_v2: Some(urls.server_url),
        use_v2_flow: true,
    })
}

/// The URLs of a runner-admin answer as the runner keeps them.
struct AnswerUrls {
    authorization_url: Url,
    authorization_url_v2: Option<Url>,
    server_url: Url,
}

impl AnswerUrls {
    fn read(authorization: &RunnerAuthorization) -> Result<Self, &'static str> {
        let token_url = https_url(authorization.authorization_url.as_deref())
            .ok_or("the authorization URL is not an https URL")?;
        let server_url = https_url(authorization.server_url.as_deref())
            .ok_or("the server URL is not an https URL")?;
        let legacy = legacy_url(authorization.legacy_authorization_url.as_deref())?;
        Ok(match legacy {
            Some(legacy) => Self {
                authorization_url: legacy,
                authorization_url_v2: Some(token_url),
                server_url,
            },
            None => Self {
                authorization_url: token_url,
                authorization_url_v2: None,
                server_url,
            },
        })
    }
}

/// A present, non-empty https URL. Json.NET reads `""` as no URL
/// (`CoerceEmptyStringToNull`).
fn https_url(value: Option<&str>) -> Option<Url> {
    value
        .filter(|text| !text.is_empty())
        .and_then(|text| Url::parse(text).ok())
        .filter(|url| url.scheme() == "https")
}

/// The legacy token URL: absent or empty means none.
fn legacy_url(value: Option<&str>) -> Result<Option<Url>, &'static str> {
    match value.filter(|text| !text.is_empty()) {
        None => Ok(None),
        some => https_url(some)
            .map(Some)
            .ok_or("the legacy authorization URL is not an https URL"),
    }
}

/// `Uri.EscapeDataString`: every byte of the UTF-8 text but the RFC 3986
/// unreserved characters becomes `%XX` with upper-case digits.
pub(crate) fn escape_data_string(text: &str) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut escaped = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            escaped.push(char::from(byte));
        } else {
            escaped.push('%');
            escaped.push(char::from(DIGITS[usize::from(byte >> 4)]));
            escaped.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
        }
    }
    escaped
}

#[cfg(test)]
#[path = "runner_admin_tests.rs"]
mod tests;
