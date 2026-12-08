//! The two pipelines calls of a config refresh (`RunnerConfigUpdater.cs`):
//! the exchange of a settings file for its new version and the update-state
//! call that carries the telemetry of a refresh and of auth migration. Both go
//! through the generic pipelines connection, so they carry the tenant token
//! and follow the VSS retry policy (`RunnerServer.cs:321-332`).

use reqwest::header::{ACCEPT, CONTENT_TYPE};
use reqwest::{Client, Response, Url};
use serde_json::{Map, Value};

use crate::github::RequestError;
use crate::http;
use crate::oauth::is_json;
use crate::pipelines::Pipelines;
use crate::runner_admin::escape_data_string;

/// `ApiResourceVersion(6.0, 1)` against a location released at 0.0, so the
/// version is a preview (`VssHttpClientBase.cs:984-995`).
const ACCEPT_REFRESH: &str = "application/json; api-version=6.0-preview.1";
const REFRESH_BODY: &str = "application/json; charset=utf-8; api-version=6.0-preview.1";
/// `ApiResourceVersion(5.1, 1)` against a location released at 0.0.
const ACCEPT_UPDATES: &str = "application/json; api-version=5.1-preview.1";

/// The state every update of a refresh and of auth migration reports.
pub const REFRESH_STATE: &str = "RefreshConfig";

/// The file a refresh exchanges; the runner sends these literal names
/// (`RunnerConfigUpdater.cs:90`, `:159`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigType {
    Runner,
    Credentials,
}

impl ConfigType {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Runner => "runner",
            Self::Credentials => "credentials",
        }
    }
}

impl Pipelines {
    /// `RefreshRunnerConfigAsync`: sends `encoded`, the base64 of the current
    /// file, and returns the base64 of the new one. The SDK reads a string
    /// answer as a collection, so the string comes in the `value` member of
    /// a `{count, value}` wrapper (`VssHttpClientBase.cs:764-771`); github.com
    /// answers that way. `None` means the file has not changed: an answer
    /// without content, a missing or null `value` and an empty one all say
    /// so (`VssHttpClientBase.cs:785-792`, `RunnerConfigUpdater.cs:92-96`).
    ///
    /// The runner casts the agent id to a 32-bit number; ids above that
    /// range would wrap there, and are sent as they are here.
    ///
    /// # Errors
    ///
    /// Fails on a transport error, a non-success status, an answer over the
    /// body limit, and an answer with content that is not a JSON object
    /// whose `value` is a string or null.
    pub async fn refresh_config(
        &self,
        client: &Client,
        agent_id: u64,
        config_type: ConfigType,
        encoded: &str,
    ) -> Result<Option<String>, RequestError> {
        let id = agent_id.to_string();
        let endpoint = self.endpoint(
            &[
                "_apis",
                "distributedtask",
                "agents",
                &id,
                "runnerconfigrefresh",
                config_type.as_str(),
            ],
            &[],
        );
        let body = serde_json::to_string(encoded).map_err(|source| RequestError::Json {
            url: endpoint.to_string(),
            source,
        })?;
        let response = self
            .send(&endpoint, || {
                client
                    .post(endpoint.clone())
                    .header(ACCEPT, ACCEPT_REFRESH)
                    .header(CONTENT_TYPE, REFRESH_BODY)
                    .body(body.clone())
            })
            .await?;
        refreshed(&endpoint, response).await
    }

    /// `UpdateAgentUpdateStateAsync(poolId, agentId, "RefreshConfig",
    /// trace)`: a PUT without a body, the state and the trace in the query
    /// as `Uri.EscapeDataString` writes them (`UriExtensions.cs:149-158`).
    /// The answer, the runner, is not used.
    ///
    /// # Errors
    ///
    /// Fails on a transport error, a non-success status and an answer over
    /// the body limit.
    pub async fn update_state(
        &self,
        client: &Client,
        pool_id: u64,
        agent_id: u64,
        trace: &str,
    ) -> Result<(), RequestError> {
        let pool = pool_id.to_string();
        let id = agent_id.to_string();
        let mut endpoint = self.endpoint(
            &[
                "_apis",
                "distributedtask",
                "pools",
                &pool,
                "agents",
                &id,
                "updates",
            ],
            &[],
        );
        let query = format!(
            "currentState={}&updateTrace={}",
            escape_data_string(REFRESH_STATE),
            escape_data_string(trace)
        );
        endpoint.set_query(Some(&query));
        let response = self
            .send(&endpoint, || {
                client.put(endpoint.clone()).header(ACCEPT, ACCEPT_UPDATES)
            })
            .await?;
        http::success_body(response).await?;
        Ok(())
    }
}

/// The new file of a refresh answer, or `None` when it has not changed.
async fn refreshed(endpoint: &Url, response: Response) -> Result<Option<String>, RequestError> {
    let json = is_json(response.headers().get(CONTENT_TYPE));
    let body = http::success_body(response).await?;
    if body.is_empty() {
        return Ok(None);
    }
    if !json {
        return Err(RequestError::Invalid {
            url: endpoint.to_string(),
            reason: "the answer is not JSON",
        });
    }
    let wrapper: Map<String, Value> =
        serde_json::from_slice(&body).map_err(|source| RequestError::Json {
            url: endpoint.to_string(),
            source,
        })?;
    // Json.NET matches member names without case.
    let value = wrapper
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("value"))
        .map(|(_, value)| value);
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone()).filter(|text| !text.is_empty())),
        Some(_) => Err(RequestError::Invalid {
            url: endpoint.to_string(),
            reason: "the value of the answer is not a string",
        }),
    }
}

#[cfg(test)]
#[path = "config_refresh_tests.rs"]
mod tests;
