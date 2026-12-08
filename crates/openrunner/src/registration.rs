//! The three files of one registration, in the official runner's format:
//! `.runner` (settings), `.credentials` (OAuth client) and
//! `.credentials_rsaparams` (the RSA private key).
//!
//! Formats follow actions/runner at d1eb12d4: `RunnerSettings` in
//! `src/Runner.Common/ConfigurationStore.cs`, `CredentialData` in
//! `src/Runner.Common/CredentialData.cs`, the OAuth data written by
//! `src/Runner.Listener/Configuration/ConfigurationManager.cs:404-406` and read by
//! `src/Runner.Listener/Configuration/OAuthCredential.cs:27-47`, and
//! `RSAParametersSerializable` in `src/Runner.Listener/Configuration/IRSAKeyManager.cs`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};

use crate::files::{self, Access, FileError};

pub const RUNNER_FILE: &str = ".runner";
pub const CREDENTIALS_FILE: &str = ".credentials";
pub const RSA_PARAMS_FILE: &str = ".credentials_rsaparams";

/// The credential scheme the official runner writes for a registered runner.
const OAUTH_SCHEME: &str = "OAuth";

#[derive(Debug, thiserror::Error)]
pub enum RegistrationError {
    #[error(transparent)]
    File(#[from] FileError),
    #[error("{path}: {source}")]
    Json {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error("{path}: {reason}")]
    Invalid { path: PathBuf, reason: String },
}

fn invalid(path: &Path, reason: impl Into<String>) -> RegistrationError {
    RegistrationError::Invalid {
        path: path.to_path_buf(),
        reason: reason.into(),
    }
}

/// `.runner`: the settings of one registration.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerSettings {
    #[serde(rename = "AgentId", default)]
    pub agent_id: u64,
    #[serde(rename = "AgentName", default)]
    pub agent_name: String,
    #[serde(rename = "PoolId", default)]
    pub pool_id: i32,
    #[serde(rename = "PoolName", default, skip_serializing_if = "Option::is_none")]
    pub pool_name: Option<String>,
    #[serde(flatten)]
    pub options: RunnerOptions,
    #[serde(rename = "ServerUrl", default, skip_serializing_if = "Option::is_none")]
    pub server_url: Option<String>,
    #[serde(rename = "GitHubUrl", default)]
    pub github_url: String,
    #[serde(
        rename = "WorkFolder",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub work_folder: Option<String>,
    #[serde(flatten)]
    pub flow: ProtocolFlow,
    #[serde(
        rename = "ServerUrlV2",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub server_url_v2: Option<String>,
}

/// Options chosen at registration time; stored in `.runner` next to the other settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerOptions {
    #[serde(rename = "DisableUpdate", default)]
    pub disable_update: bool,
    /// The runner takes one job and is then removed.
    #[serde(rename = "Ephemeral", default)]
    pub ephemeral: bool,
}

/// Which protocol the server chose at registration; stored in `.runner`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtocolFlow {
    /// Messages come from the broker at `ServerUrlV2`.
    #[serde(rename = "UseV2Flow", default)]
    pub use_v2_flow: bool,
    /// The registration went through `actions/runners/register`.
    #[serde(rename = "UseRunnerAdminFlow", default)]
    pub use_runner_admin_flow: bool,
}

/// `.credentials`: the OAuth client that signs token requests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OAuthCredentials {
    pub client_id: String,
    /// Audience of the client assertion JWT.
    pub authorization_url: String,
    /// Where the token request goes; the official runner falls back to
    /// `authorization_url` when the file has no `oauthEndpointUrl`.
    pub oauth_endpoint_url: Option<String>,
    pub require_fips_cryptography: bool,
}

impl OAuthCredentials {
    /// The URL a token request goes to.
    #[must_use]
    pub fn token_url(&self) -> &str {
        self.oauth_endpoint_url
            .as_deref()
            .unwrap_or(&self.authorization_url)
    }
}

/// `.credentials_rsaparams`: the components of the RSA private key.
#[derive(Clone, PartialEq, Eq)]
pub struct RsaParameters {
    pub modulus: Vec<u8>,
    pub exponent: Vec<u8>,
    pub d: Vec<u8>,
    pub p: Vec<u8>,
    pub q: Vec<u8>,
    pub dp: Vec<u8>,
    pub dq: Vec<u8>,
    pub inverse_q: Vec<u8>,
}

impl fmt::Debug for RsaParameters {
    // Private key material never reaches a log line.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RsaParameters")
            .field("modulus_bytes", &self.modulus.len())
            .finish_non_exhaustive()
    }
}

/// All three files of one registration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registration {
    pub settings: RunnerSettings,
    pub credentials: OAuthCredentials,
    pub rsa: RsaParameters,
}

/// The directory that holds one registration's files.
#[derive(Clone, Debug)]
pub struct RegistrationDir {
    dir: PathBuf,
}

impl RegistrationDir {
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Reads and checks all three files. Each must be private to its owner.
    ///
    /// # Errors
    ///
    /// Fails when a file cannot be read, is not JSON of the expected shape,
    /// lacks a required field, or holds a URL that is not https.
    pub fn load(&self) -> Result<Registration, RegistrationError> {
        Ok(Registration {
            settings: parse_settings(&self.dir.join(RUNNER_FILE))?,
            credentials: parse_credentials(&self.dir.join(CREDENTIALS_FILE))?,
            rsa: parse_rsa(&self.dir.join(RSA_PARAMS_FILE))?,
        })
    }

    /// Writes all three files, each atomically with mode 0600. `.runner` goes
    /// last, so a save that stops half way leaves no new settings file next to
    /// keys it did not write.
    ///
    /// # Errors
    ///
    /// Fails when a file cannot be written; files written before the failure stay.
    pub fn save(&self, registration: &Registration) -> Result<(), RegistrationError> {
        let rsa = rsa_json(&registration.rsa);
        let credentials = credentials_json(&registration.credentials);
        self.write_json(RSA_PARAMS_FILE, &rsa)?;
        self.write_json(CREDENTIALS_FILE, &credentials)?;
        self.write_json(RUNNER_FILE, &registration.settings)
    }

    fn write_json(&self, name: &str, value: &impl Serialize) -> Result<(), RegistrationError> {
        let path = self.dir.join(name);
        let json = serde_json::to_vec_pretty(value).map_err(|source| RegistrationError::Json {
            path: path.clone(),
            source,
        })?;
        Ok(files::write_private(&path, &json)?)
    }
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, RegistrationError> {
    let text = files::read_text(path, Access::Private)?;
    serde_json::from_str(&text).map_err(|source| RegistrationError::Json {
        path: path.to_path_buf(),
        source,
    })
}

fn parse_settings(path: &Path) -> Result<RunnerSettings, RegistrationError> {
    let settings: RunnerSettings = read_json(path)?;
    if settings.agent_id == 0 {
        return Err(invalid(path, "AgentId is missing"));
    }
    if settings.agent_name.trim().is_empty() {
        return Err(invalid(path, "AgentName is missing"));
    }
    check_https(path, "GitHubUrl", Some(&settings.github_url))?;
    check_https(path, "ServerUrl", settings.server_url.as_deref())?;
    check_https(path, "ServerUrlV2", settings.server_url_v2.as_deref())?;
    Ok(settings)
}

/// Fails unless `value` is absent or an absolute https URL. The URL standard
/// requires a host for https, so a parsed https URL always has one.
fn check_https(path: &Path, field: &str, value: Option<&str>) -> Result<(), RegistrationError> {
    let Some(value) = value else {
        return Ok(());
    };
    match url::Url::parse(value) {
        Ok(url) if url.scheme() == "https" => Ok(()),
        _ => Err(invalid(path, format!("{field} is not an https URL"))),
    }
}

#[derive(Deserialize)]
struct CredentialFile {
    #[serde(rename = "Scheme", alias = "scheme")]
    scheme: String,
    #[serde(rename = "Data", alias = "data", default)]
    data: BTreeMap<String, String>,
}

/// The `Data` map with keys compared without case, as `CredentialData` does.
struct CredentialData {
    path: PathBuf,
    entries: BTreeMap<String, String>,
}

impl CredentialData {
    fn new(path: &Path, raw: BTreeMap<String, String>) -> Result<Self, RegistrationError> {
        let mut entries = BTreeMap::new();
        for (key, value) in raw {
            if entries.insert(key.to_ascii_lowercase(), value).is_some() {
                return Err(invalid(path, format!("Data has the key {key} twice")));
            }
        }
        Ok(Self {
            path: path.to_path_buf(),
            entries,
        })
    }

    fn optional(&self, key: &str) -> Option<String> {
        self.entries
            .get(&key.to_ascii_lowercase())
            .filter(|v| !v.is_empty())
            .cloned()
    }

    fn required(&self, key: &str) -> Result<String, RegistrationError> {
        self.optional(key)
            .ok_or_else(|| invalid(&self.path, format!("Data.{key} is missing")))
    }
}

fn parse_credentials(path: &Path) -> Result<OAuthCredentials, RegistrationError> {
    let file: CredentialFile = read_json(path)?;
    if !file.scheme.eq_ignore_ascii_case(OAUTH_SCHEME) {
        return Err(invalid(
            path,
            format!("Scheme {} is not OAuth", file.scheme),
        ));
    }
    let data = CredentialData::new(path, file.data)?;
    let credentials = OAuthCredentials {
        client_id: data.required("clientId")?,
        authorization_url: data.required("authorizationUrl")?,
        oauth_endpoint_url: data.optional("oauthEndpointUrl"),
        require_fips_cryptography: parse_bool(data.optional("requireFipsCryptography").as_deref()),
    };
    if !is_guid(&credentials.client_id) {
        return Err(invalid(path, "Data.clientId is not a GUID"));
    }
    check_https(
        path,
        "Data.authorizationUrl",
        Some(&credentials.authorization_url),
    )?;
    check_https(
        path,
        "Data.oauthEndpointUrl",
        credentials.oauth_endpoint_url.as_deref(),
    )?;
    Ok(credentials)
}

/// `StringUtil.ConvertToBoolean` with a false default: "1", "true" and "$true"
/// are true, in any case; every other value is false.
fn parse_bool(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "$true"))
}

/// A GUID in the "D" format the official runner writes: 8-4-4-4-12 hex digits.
fn is_guid(value: &str) -> bool {
    let groups: Vec<&str> = value.split('-').collect();
    let lengths = [8, 4, 4, 4, 12];
    groups.len() == lengths.len()
        && groups
            .iter()
            .zip(lengths)
            .all(|(g, n)| g.len() == n && g.chars().all(|c| c.is_ascii_hexdigit()))
}

fn credentials_json(credentials: &OAuthCredentials) -> serde_json::Value {
    let mut data = serde_json::Map::new();
    data.insert("clientId".into(), credentials.client_id.clone().into());
    data.insert(
        "authorizationUrl".into(),
        credentials.authorization_url.clone().into(),
    );
    if let Some(url) = &credentials.oauth_endpoint_url {
        data.insert("oauthEndpointUrl".into(), url.clone().into());
    }
    // `bool.ToString()` in .NET: "True" or "False".
    let fips = if credentials.require_fips_cryptography {
        "True"
    } else {
        "False"
    };
    data.insert("requireFipsCryptography".into(), fips.into());
    serde_json::json!({ "Scheme": OAUTH_SCHEME, "Data": data })
}

/// The key names `RSAParametersSerializable.GetObjectData` writes; the values
/// are base64, as Json.NET writes a byte array.
const RSA_FIELDS: [&str; 8] = ["modulus", "exponent", "d", "p", "q", "dp", "dq", "inverseQ"];

fn parse_rsa(path: &Path) -> Result<RsaParameters, RegistrationError> {
    let raw: BTreeMap<String, String> = read_json(path)?;
    let mut parts: Vec<Vec<u8>> = Vec::with_capacity(RSA_FIELDS.len());
    for field in RSA_FIELDS {
        let value = raw
            .get(field)
            .ok_or_else(|| invalid(path, format!("{field} is missing")))?;
        let bytes = BASE64
            .decode(value)
            .map_err(|_| invalid(path, format!("{field} is not base64")))?;
        if bytes.is_empty() {
            return Err(invalid(path, format!("{field} is empty")));
        }
        parts.push(bytes);
    }
    let [modulus, exponent, d, p, q, dp, dq, inverse_q] =
        <[Vec<u8>; 8]>::try_from(parts).map_err(|_| invalid(path, "wrong number of key parts"))?;
    Ok(RsaParameters {
        modulus,
        exponent,
        d,
        p,
        q,
        dp,
        dq,
        inverse_q,
    })
}

fn rsa_json(rsa: &RsaParameters) -> BTreeMap<&'static str, String> {
    let values = [
        &rsa.modulus,
        &rsa.exponent,
        &rsa.d,
        &rsa.p,
        &rsa.q,
        &rsa.dp,
        &rsa.dq,
        &rsa.inverse_q,
    ];
    RSA_FIELDS
        .into_iter()
        .zip(values)
        .map(|(name, bytes)| (name, BASE64.encode(bytes)))
        .collect()
}

#[cfg(test)]
#[path = "registration_tests.rs"]
mod tests;
