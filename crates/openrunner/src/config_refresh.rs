//! `RunnerRefreshConfig` (`src/Runner.Listener/RunnerConfigUpdater.cs` at
//! actions/runner d1eb12d4): the runner sends its `.runner` or
//! `.credentials` to the runner server and keeps the answer as
//! `.runner_migrated` or `.credentials_migrated` once it passes the checks of
//! the source and of the file readers. Every outcome but "no change" is
//! reported with `UpdateAgentUpdateState` and written as a line; a failed
//! report is written as an error and the message loop goes on.
//!
//! The message's `configRefreshURL` is checked for presence only and never
//! opened, as in the source. The checks compare with the original files, read
//! fresh for each message. The traces sent to the service carry neither file
//! content nor a local path; the source puts the new file into its
//! conversion traces. The file readers are stricter than Json.NET (https
//! URLs, required fields), so some answers the source refuses with a "does
//! not match" trace are refused here with a conversion trace.

use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use openrunner_protocol::config_refresh::ConfigType;
use serde_json::Value;

use crate::auth_migration::NO_V2_DEFERRAL;
use crate::files;
use crate::jit;
use crate::job::printable;
use crate::listener::{Listener, Output};
use crate::registration::{
    self, CREDENTIALS_FILE, OAuthCredentials, RUNNER_FILE, RegistrationError, RunnerSettings,
};

/// How long the exchange with the service may take, and each report
/// (`RunnerConfigUpdater.cs:51`, `:269`).
pub const REFRESH_LIMIT: Duration = Duration::from_secs(30);

/// `Constants.Configuration.OAuth`, compared with case.
const OAUTH: &str = "OAuth";

/// Names the answer of the service in reader errors, in place of a path.
const REFRESHED_RUNNER: &str = "refreshed .runner";
const REFRESHED_CREDENTIALS: &str = "refreshed .credentials";

/// `RunnerRefreshConfigMessage` (`RunnerRefreshConfigMessage.cs:11-51`).
#[derive(Default)]
struct Request {
    qualified_id: String,
    config_type: String,
    service_type: String,
    refresh_url: String,
}

impl Request {
    /// Json.NET matches the member names without case and leaves a missing
    /// or null member null.
    fn parse(body: &str) -> Result<Self, String> {
        let Ok(Value::Object(members)) = serde_json::from_str(body) else {
            return Err("its body is not a JSON object".to_owned());
        };
        let member = |name: &str| match members
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
        {
            None | Some((_, Value::Null)) => Ok(String::new()),
            Some((_, Value::String(text))) => Ok(text.clone()),
            Some(_) => Err(format!("{name} is not text")),
        };
        Ok(Self {
            qualified_id: member("runnerQualifiedId")?,
            config_type: member("configType")?,
            service_type: member("serviceType")?,
            refresh_url: member("configRefreshURL")?,
        })
    }

    /// The first member that `ArgUtil.NotNullOrEmpty` refuses.
    fn missing(&self) -> Option<&'static str> {
        [
            ("runnerQualifiedId", &self.qualified_id),
            ("configType", &self.config_type),
            ("serviceType", &self.service_type),
            ("configRefreshUrl", &self.refresh_url),
        ]
        .into_iter()
        .find(|(_, value)| value.is_empty())
        .map(|(name, _)| name)
    }

    /// The trace of a failure the source catches at the top
    /// (`RunnerConfigUpdater.cs:68-73`).
    fn failed(&self, reason: &str) -> String {
        format!(
            "Failed to update runner '{}' config: {reason}",
            self.config_type
        )
    }
}

/// What the exchange with the service gave.
enum Exchanged {
    /// The service has no new file.
    Unchanged,
    /// The new file, decoded.
    New(String),
    /// The trace of a failure.
    Failed(String),
}

/// Handles one `RunnerRefreshConfig` message; `limit` bounds the exchange
/// and each report. Gives whether the session restarts: after a `runner`
/// message, whatever the updater did (`Runner.cs:808-816`).
///
/// # Errors
///
/// Fails when the output cannot be written.
pub async fn refresh<O, P>(
    listener: &mut Listener<O, P>,
    body: &str,
    limit: Duration,
) -> io::Result<bool>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    let request = match Request::parse(body) {
        Ok(request) => request,
        Err(reason) => {
            listener.output().error(&format!(
                "Cannot read the RunnerRefreshConfig message: {reason}."
            ))?;
            return Ok(false);
        }
    };
    listener.output().line(&format!(
        "Received RunnerRefreshConfigMessage for '{}' config file",
        printable(&request.config_type)
    ))?;
    let restart = request.config_type.eq_ignore_ascii_case("runner");
    let Some((runner, settings)) = original_settings(listener)? else {
        return Ok(restart);
    };
    if let Some(trace) = update(listener, &request, &runner, &settings, limit).await? {
        report(listener, &settings, &trace, limit).await?;
    }
    Ok(restart)
}

/// The text of `.runner` and its settings, which the updater reads when it
/// starts (`RunnerConfigUpdater.cs:26-33`); `None` after an error line.
fn original_settings<O, P>(
    listener: &mut Listener<O, P>,
) -> io::Result<Option<(String, RunnerSettings)>>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    let read = listener
        .store()
        .original_text(ConfigType::Runner)
        .and_then(|text| {
            let settings = registration::settings_from_text(Path::new(RUNNER_FILE), &text)?;
            Ok((text, settings))
        });
    match read {
        Ok(read) => Ok(Some(read)),
        Err(error) => {
            listener
                .output()
                .error(&format!("Cannot refresh the configuration: {error}"))?;
            Ok(None)
        }
    }
}

/// `UpdateRunnerConfigAsync`: the trace to report, or `None` when the
/// service has no new file.
async fn update<O, P>(
    listener: &mut Listener<O, P>,
    request: &Request,
    runner: &str,
    settings: &RunnerSettings,
    limit: Duration,
) -> io::Result<Option<String>>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    if let Some(name) = request.missing() {
        return Ok(Some(request.failed(&format!("{name} is empty."))));
    }
    if !is_this_runner(&request.qualified_id, settings.agent_id) {
        return Ok(Some(format!(
            "Runner qualified id '{}' does not match the current runner '{}'.",
            request.qualified_id, settings.agent_id
        )));
    }
    match request.config_type.to_lowercase().as_str() {
        "runner" => update_settings(listener, request, runner, settings, limit).await,
        "credentials" => update_credentials(listener, request, settings, limit).await,
        _ => Ok(Some(format!(
            "Invalid config type '{}'.",
            request.config_type
        ))),
    }
}

/// `VerifyRunnerQualifiedId`: four parts once empty ones are dropped, the
/// last one the agent id as text.
fn is_this_runner(qualified_id: &str, agent_id: u64) -> bool {
    let parts: Vec<&str> = qualified_id
        .split('/')
        .filter(|part| !part.is_empty())
        .collect();
    parts.len() == 4 && parts[3] == agent_id.to_string()
}

/// `UpdateRunnerSettingsAsync`.
async fn update_settings<O, P>(
    listener: &mut Listener<O, P>,
    request: &Request,
    runner: &str,
    settings: &RunnerSettings,
    limit: Duration,
) -> io::Result<Option<String>>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    let text = match exchange(
        listener,
        request,
        settings,
        ConfigType::Runner,
        runner,
        limit,
    )
    .await
    {
        Exchanged::Unchanged => return Ok(None),
        Exchanged::Failed(trace) => return Ok(Some(trace)),
        Exchanged::New(text) => text,
    };
    let refreshed = match registration::settings_from_text(Path::new(REFRESHED_RUNNER), &text) {
        Ok(refreshed) => refreshed,
        Err(error) => {
            return Ok(Some(format!(
                "Failed to convert runner config from json: {error}"
            )));
        }
    };
    if let Some(trace) = settings_mismatch(settings, &refreshed) {
        return Ok(Some(trace));
    }
    save(
        listener,
        request,
        ConfigType::Runner,
        &text,
        "Runner settings updated successfully.",
    )
}

/// The id and name of the refreshed settings must be the runner's own.
fn settings_mismatch(current: &RunnerSettings, refreshed: &RunnerSettings) -> Option<String> {
    if refreshed.agent_id != current.agent_id {
        return Some(format!(
            "Runner id in refreshed config '{}' does not match the current runner '{}'.",
            refreshed.agent_id, current.agent_id
        ));
    }
    if refreshed.agent_name != current.agent_name {
        return Some(format!(
            "Runner name in refreshed config '{}' does not match the current runner '{}'.",
            refreshed.agent_name, current.agent_name
        ));
    }
    None
}

/// `UpdateRunnerCredentialsAsync`.
async fn update_credentials<O, P>(
    listener: &mut Listener<O, P>,
    request: &Request,
    settings: &RunnerSettings,
    limit: Duration,
) -> io::Result<Option<String>>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    let (original, current) = match original_credentials(listener) {
        Ok(Original::OAuth(text, current)) => (text, current),
        Ok(Original::Unsupported(trace)) => return Ok(Some(trace)),
        Err(error) => {
            listener
                .output()
                .error(&format!("Cannot refresh the credentials: {error}"))?;
            return Ok(Some(
                request.failed(&format!("{CREDENTIALS_FILE} cannot be read.")),
            ));
        }
    };
    let text = match exchange(
        listener,
        request,
        settings,
        ConfigType::Credentials,
        &original,
        limit,
    )
    .await
    {
        Exchanged::Unchanged => return Ok(None),
        Exchanged::Failed(trace) => return Ok(Some(trace)),
        Exchanged::New(text) => text,
    };
    let migration = match check_credentials(&current, &text) {
        Ok(migration) => migration,
        Err(trace) => return Ok(Some(trace)),
    };
    if let Err(trace) = keep(listener, request, ConfigType::Credentials, &text)? {
        return Ok(Some(trace));
    }
    // RunnerConfigUpdater.cs:213-223, after the file is saved.
    let now = Instant::now();
    let success = if migration {
        listener.migration().enable(now, "Credential file updated");
        "Runner credentials updated successfully. Auth migration is enabled."
    } else {
        let trace = "Credential file does not contain authorizationUrlV2";
        listener.migration().defer(now, NO_V2_DEFERRAL, trace);
        "Runner credentials updated successfully. Auth migration is disabled."
    };
    Ok(Some(success.to_owned()))
}

/// The original `.credentials`.
enum Original {
    /// Its text and OAuth client.
    OAuth(String, OAuthCredentials),
    /// The trace of a scheme other than `OAuth` (`RunnerConfigUpdater.cs:145-156`).
    Unsupported(String),
}

fn original_credentials<O, P>(listener: &mut Listener<O, P>) -> Result<Original, RegistrationError>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    let text = listener.store().original_text(ConfigType::Credentials)?;
    let label = Path::new(CREDENTIALS_FILE);
    let scheme = registration::credential_scheme(label, &text)?;
    if scheme.as_deref() != Some(OAUTH) {
        return Ok(Original::Unsupported(format!(
            "Not supported credential scheme '{}'.",
            scheme.unwrap_or_default()
        )));
    }
    let current = registration::credentials_from_text(label, &text)?;
    Ok(Original::OAuth(text, current))
}

/// The checks of the refreshed credentials; whether they turn auth
/// migration on: `data` holds `authorizationUrlV2`, even empty
/// (`RunnerConfigUpdater.cs:181-225`).
fn check_credentials(current: &OAuthCredentials, text: &str) -> Result<bool, String> {
    let label = Path::new(REFRESHED_CREDENTIALS);
    let convert = |error: RegistrationError| {
        format!("Failed to convert credentials config from json: {error}")
    };
    let scheme = registration::credential_scheme(label, text).map_err(convert)?;
    if scheme.as_deref() != Some(OAUTH) {
        return Err(format!(
            "Credential scheme in refreshed config '{}' does not match the current credential scheme '{OAUTH}'.",
            scheme.as_deref().unwrap_or("Empty")
        ));
    }
    let refreshed = match registration::migrated_credentials_from_text(label, text) {
        Ok(Some(refreshed)) => refreshed,
        Ok(None) => return Err(convert(registration::invalid(label, "scheme is not OAuth"))),
        Err(error) => return Err(convert(error)),
    };
    if let Some(trace) = client_mismatch(current, &refreshed) {
        return Err(trace);
    }
    registration::credential_data_has(label, text, "authorizationUrlV2").map_err(convert)
}

/// The `clientId` and `authorizationUrl` of the refreshed credentials must
/// be the runner's own.
fn client_mismatch(current: &OAuthCredentials, refreshed: &OAuthCredentials) -> Option<String> {
    if refreshed.client_id != current.client_id {
        return Some(format!(
            "Credential clientId in refreshed config '{}' does not match the current credential clientId '{}'.",
            refreshed.client_id, current.client_id
        ));
    }
    if refreshed.authorization_url != current.authorization_url {
        return Some(format!(
            "Credential authorizationUrl in refreshed config '{}' does not match the current credential authorizationUrl '{}'.",
            refreshed.authorization_url, current.authorization_url
        ));
    }
    None
}

/// `RefreshRunnerConfigAsync` and the decoding of its answer.
async fn exchange<O, P>(
    listener: &mut Listener<O, P>,
    request: &Request,
    settings: &RunnerSettings,
    config_type: ConfigType,
    original: &str,
    limit: Duration,
) -> Exchanged
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    match request.service_type.to_lowercase().as_str() {
        "pipelines" => {}
        "runner-admin" => {
            return Exchanged::Failed(request.failed("Runner admin service is not supported."));
        }
        _ => {
            return Exchanged::Failed(format!("Invalid service type '{}'.", request.service_type));
        }
    }
    let encoded = BASE64.encode(original.as_bytes());
    let agent_id = settings.agent_id;
    let call = listener.pipelines(async |pipelines, client| {
        pipelines
            .refresh_config(client, agent_id, config_type, &encoded)
            .await
    });
    let name = config_type.as_str();
    let answer = match tokio::time::timeout(limit, call).await {
        Ok(Ok(answer)) => answer,
        Ok(Err(error)) => {
            return Exchanged::Failed(format!("Failed to refresh {name} config: {error}"));
        }
        Err(_) => {
            return Exchanged::Failed(format!(
                "Failed to refresh {name} config: no answer within {limit:?}"
            ));
        }
    };
    let Some(answer) = answer else {
        return Exchanged::Unchanged;
    };
    match decode(config_type, &answer) {
        Ok(text) => Exchanged::New(text),
        Err(error) => Exchanged::Failed(request.failed(&error.to_string())),
    }
}

/// `Convert.FromBase64String`, then the size and UTF-8 checks of a file.
fn decode(config_type: ConfigType, answer: &str) -> Result<String, RegistrationError> {
    let label = Path::new(match config_type {
        ConfigType::Runner => REFRESHED_RUNNER,
        ConfigType::Credentials => REFRESHED_CREDENTIALS,
    });
    let bytes = jit::base64_bytes(label, answer)?;
    Ok(files::text_from_bytes(label, bytes)?)
}

/// `SaveMigratedSettings`, `SaveMigratedCredential`: `success` once the file
/// is kept. A local failure is written in full as an error line; the trace
/// names only the file.
fn save<O, P>(
    listener: &mut Listener<O, P>,
    request: &Request,
    config_type: ConfigType,
    text: &str,
    success: &str,
) -> io::Result<Option<String>>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    Ok(Some(match keep(listener, request, config_type, text)? {
        Ok(()) => success.to_owned(),
        Err(trace) => trace,
    }))
}

/// Saves the refreshed file; the trace of the failure when it cannot.
fn keep<O, P>(
    listener: &mut Listener<O, P>,
    request: &Request,
    config_type: ConfigType,
    text: &str,
) -> io::Result<Result<(), String>>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    let Err(error) = listener.store().save_migrated(config_type, text) else {
        return Ok(Ok(()));
    };
    listener
        .output()
        .error(&format!("Cannot keep the refreshed file: {error}"))?;
    Ok(Err(request.failed(&format!(
        "the refreshed {} file cannot be saved.",
        config_type.as_str()
    ))))
}

/// `ReportTelemetryAsync`: writes `trace` and sends it as the update state.
async fn report<O, P>(
    listener: &mut Listener<O, P>,
    settings: &RunnerSettings,
    trace: &str,
    limit: Duration,
) -> io::Result<()>
where
    O: Output,
    P: FnMut(Duration) -> Duration + Copy,
{
    listener
        .output()
        .line(&format!("Config refresh: {trace}"))?;
    let (pool_id, agent_id) = (settings.pool_id, settings.agent_id);
    let call = listener.pipelines(async |pipelines, client| {
        pipelines
            .update_state(client, pool_id, agent_id, trace)
            .await
    });
    let failure = match tokio::time::timeout(limit, call).await {
        Ok(Ok(())) => return Ok(()),
        Ok(Err(error)) => error.to_string(),
        Err(_) => format!("no answer within {limit:?}"),
    };
    listener
        .output()
        .error(&format!("Failed to report telemetry: {failure}"))
}

#[cfg(test)]
#[path = "config_refresh_tests.rs"]
mod tests;
