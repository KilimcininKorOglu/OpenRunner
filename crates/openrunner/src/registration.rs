//! The three files of one registration: `.runner` (settings), `.credentials`
//! (OAuth client) and `.credentials_rsaparams` (the RSA private key).
//!
//! Keys are written in `camelCase` (`agentId`, `scheme`). A JIT config from
//! GitHub carries the same files with `PascalCase` keys (`AgentId`). Keys are
//! read without regard to case, so both load.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::de::{Error as _, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

/// `.credentials_rsaparams`: the components of the RSA private key.
pub use openrunner_protocol::key::RsaParameters;

use crate::files::{self, Access, FileError};

pub const RUNNER_FILE: &str = ".runner";
pub const CREDENTIALS_FILE: &str = ".credentials";
pub const RSA_PARAMS_FILE: &str = ".credentials_rsaparams";
/// The settings a config refresh wrote.
pub const RUNNER_MIGRATED_FILE: &str = ".runner_migrated";
/// The credentials a config refresh wrote.
pub const CREDENTIALS_MIGRATED_FILE: &str = ".credentials_migrated";

/// The credential scheme written for a registration.
const OAUTH_SCHEME: &str = "OAuth";

/// The `.runner` keys, as they are written.
const RUNNER_KEYS: [&str; 14] = [
    "isHostedServer",
    "agentId",
    "agentName",
    "skipSessionRecover",
    "poolId",
    "poolName",
    "disableUpdate",
    "ephemeral",
    "serverUrl",
    "gitHubUrl",
    "workFolder",
    "useV2Flow",
    "useRunnerAdminFlow",
    "serverUrlV2",
];

/// The `.credentials` keys, as they are written.
const CREDENTIAL_KEYS: [&str; 2] = ["scheme", "data"];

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

pub(crate) fn invalid(path: &Path, reason: impl Into<String>) -> RegistrationError {
    RegistrationError::Invalid {
        path: path.to_path_buf(),
        reason: reason.into(),
    }
}

pub(crate) fn json_error(path: &Path, source: serde_json::Error) -> RegistrationError {
    RegistrationError::Json {
        path: path.to_path_buf(),
        source,
    }
}

/// `.runner`: the settings of one registration. A false, zero or absent
/// value is not written. A number or a bool may also come as text: a JIT
/// config from GitHub holds every `.runner` value as a JSON string
/// (`"AgentId": "38"`, `"Ephemeral": "True"`), and such text is read as the
/// field's type.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RunnerSettings {
    /// True for github.com.
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "optional_bool_or_text"
    )]
    pub is_hosted_server: Option<bool>,
    /// Never zero: loading refuses it.
    #[serde(deserialize_with = "number_or_text")]
    pub agent_id: u64,
    pub agent_name: String,
    #[serde(skip_serializing_if = "is_false", deserialize_with = "bool_or_text")]
    pub skip_session_recover: bool,
    #[serde(
        skip_serializing_if = "is_zero_i32",
        deserialize_with = "number_or_text"
    )]
    pub pool_id: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool_name: Option<String>,
    #[serde(flatten)]
    pub options: RunnerOptions,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_url: Option<String>,
    /// Empty for a registration configured from a JIT config.
    #[serde(rename = "gitHubUrl", skip_serializing_if = "Option::is_none")]
    pub github_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_folder: Option<String>,
    #[serde(flatten)]
    pub flow: ProtocolFlow,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_url_v2: Option<String>,
}

/// The hosts of github.com and of its data residency tenants.
const HOSTED_GITHUB: [&str; 3] = ["github.com", "www.github.com", "github.localhost"];
const HOSTED_GITHUB_SUFFIXES: [&str; 2] = [".ghe.localhost", ".ghe.com"];

/// The hosts of the pipelines service (`ServerUrl`) of github.com.
const HOSTED_PIPELINES_SUFFIXES: [&str; 2] = [".actions.githubusercontent.com", ".codedev.ms"];

/// The hosts of the broker (`ServerUrlV2`) of github.com.
const HOSTED_BROKER_SUFFIXES: [&str; 5] = [
    ".actions.githubusercontent.com",
    ".githubapp.com",
    ".ghe.com",
    ".actions.localhost",
    ".ghe.localhost",
];

/// The variable that makes a registration without `isHostedServer` one of
/// another server.
pub const FORCE_GHES: &str = "GITHUB_ACTIONS_RUNNER_FORCE_GHES";

/// The variable that makes a registration without `isHostedServer` and
/// without a GitHub URL one of github.com.
pub const FORCE_HOSTED: &str = "GITHUB_ACTIONS_RUNNER_FORCE_EMPTY_GITHUB_URL_IS_HOSTED";

impl RunnerSettings {
    /// Whether the registration belongs to github.com: what
    /// `isHostedServer` says, else what the environment that `is_on` reads
    /// says, else what the first URL that is set says. Without a URL it does.
    #[must_use]
    pub fn is_hosted(&self, is_on: &dyn Fn(&str) -> bool) -> bool {
        if let Some(hosted) = self.is_hosted_server {
            return hosted;
        }
        let set = |url: &Option<String>| url.clone().filter(|url| !url.is_empty());
        if let Some(url) = set(&self.github_url) {
            return !is_on(FORCE_GHES) && host_is(&url, &HOSTED_GITHUB, &HOSTED_GITHUB_SUFFIXES);
        }
        if is_on(FORCE_HOSTED) {
            return true;
        }
        if is_on(FORCE_GHES) {
            return false;
        }
        if let Some(url) = set(&self.server_url) {
            return host_is(&url, &[], &HOSTED_PIPELINES_SUFFIXES);
        }
        set(&self.server_url_v2).is_none_or(|url| host_is(&url, &[], &HOSTED_BROKER_SUFFIXES))
    }
}

/// Whether the host of `url`, which may lack its scheme, is one of `names`
/// or ends with one of `suffixes`.
fn host_is(url: &str, names: &[&str], suffixes: &[&str]) -> bool {
    let parsed = if url.contains("://") {
        url::Url::parse(url)
    } else {
        url::Url::parse(&format!("http://{url}"))
    };
    // A parsed host is in lower case.
    parsed.is_ok_and(|url| {
        url.host_str().is_some_and(|host| {
            names.contains(&host) || suffixes.iter().any(|suffix| host.ends_with(suffix))
        })
    })
}

/// Options chosen at registration time; stored in `.runner` next to the other settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct RunnerOptions {
    #[serde(skip_serializing_if = "is_false", deserialize_with = "bool_or_text")]
    pub disable_update: bool,
    /// The registration takes one job and is then removed.
    #[serde(skip_serializing_if = "is_false", deserialize_with = "bool_or_text")]
    pub ephemeral: bool,
}

/// Which protocol the server chose at registration; stored in `.runner`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ProtocolFlow {
    /// Messages come from the broker at `serverUrlV2`.
    #[serde(
        rename = "useV2Flow",
        skip_serializing_if = "is_false",
        deserialize_with = "bool_or_text"
    )]
    pub use_v2_flow: bool,
    /// The registration went through `actions/runners/register`.
    #[serde(skip_serializing_if = "is_false", deserialize_with = "bool_or_text")]
    pub use_runner_admin_flow: bool,
}

/// A number or a bool as a JSON value of its own type or as JSON text.
#[derive(Deserialize)]
#[serde(untagged)]
enum OrText<T> {
    Value(T),
    Text(String),
}

/// A whole number, or text that holds one: white space around the digits
/// and one leading sign are allowed, nothing else.
fn number_or_text<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + FromStr,
{
    match OrText::<T>::deserialize(deserializer)? {
        OrText::Value(value) => Ok(value),
        OrText::Text(text) => text
            .trim_matches(['\t', '\n', '\u{b}', '\u{c}', '\r', ' '])
            .parse()
            .map_err(|_| D::Error::custom(format!("expected a whole number, got {text:?}"))),
    }
}

/// A bool, or text that holds one: "true" or "false" in any case, with white
/// space and null characters around it.
fn bool_or_text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    match OrText::<bool>::deserialize(deserializer)? {
        OrText::Value(value) => Ok(value),
        OrText::Text(text) => bool_from_text(&text)
            .ok_or_else(|| D::Error::custom(format!("expected a bool, got {text:?}"))),
    }
}

/// [`bool_or_text`] for an optional bool: null and empty text are no value.
fn optional_bool_or_text<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<bool>, D::Error> {
    match Option::<OrText<bool>>::deserialize(deserializer)? {
        None => Ok(None),
        Some(OrText::Value(value)) => Ok(Some(value)),
        Some(OrText::Text(text)) if text.is_empty() => Ok(None),
        Some(OrText::Text(text)) => bool_from_text(&text)
            .map(Some)
            .ok_or_else(|| D::Error::custom(format!("expected a bool, got {text:?}"))),
    }
}

fn bool_from_text(text: &str) -> Option<bool> {
    let text = text.trim_matches(|c: char| c.is_whitespace() || c == '\0');
    if text.eq_ignore_ascii_case("true") {
        Some(true)
    } else if text.eq_ignore_ascii_case("false") {
        Some(false)
    } else {
        None
    }
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde passes a reference"
)]
fn is_false(value: &bool) -> bool {
    !*value
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde passes a reference"
)]
fn is_zero_i32(value: &i32) -> bool {
    *value == 0
}

/// `.credentials`: the OAuth client that signs token requests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OAuthCredentials {
    pub client_id: String,
    /// Audience of the client assertion JWT.
    pub authorization_url: String,
    /// Where the token request goes; `authorization_url` when the file has
    /// no `oauthEndpointUrl`.
    pub oauth_endpoint_url: Option<String>,
    pub require_fips_cryptography: bool,
    /// The file has an `enableAuthMigrationByDefault` key, whatever its
    /// value; the token URL migration is then allowed from the start.
    pub enable_auth_migration_by_default: bool,
    /// The token URL used once the migration is allowed.
    pub authorization_url_v2: Option<String>,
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

/// All three files of one registration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registration {
    pub settings: RunnerSettings,
    pub credentials: OAuthCredentials,
    pub rsa: RsaParameters,
}

impl Registration {
    /// Parses the three files; `read` gives the text of the file it is
    /// named and the path that names that text in errors.
    pub(crate) fn read_with(
        mut read: impl FnMut(&str) -> Result<(PathBuf, String), RegistrationError>,
    ) -> Result<Self, RegistrationError> {
        let (path, text) = read(RUNNER_FILE)?;
        let settings = settings_from_text(&path, &text)?;
        let (path, text) = read(CREDENTIALS_FILE)?;
        let credentials = credentials_from_text(&path, &text)?;
        let (path, text) = read(RSA_PARAMS_FILE)?;
        let rsa = rsa_from_text(&path, &text)?;
        Ok(Self {
            settings,
            credentials,
            rsa,
        })
    }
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
    /// repeats a key, lacks a required field, or holds a URL that is not https.
    pub fn load(&self) -> Result<Registration, RegistrationError> {
        Registration::read_with(|name| {
            let path = self.dir.join(name);
            let text = if name == RSA_PARAMS_FILE {
                files::read_sealed(&path)?
            } else {
                files::read_text(&path, Access::Private)?
            };
            Ok((path, text))
        })
    }

    /// Reads and checks `.runner` alone, for a removal.
    ///
    /// # Errors
    ///
    /// Fails like [`RegistrationDir::load`] does for `.runner`.
    pub fn load_settings(&self) -> Result<RunnerSettings, RegistrationError> {
        let path = self.dir.join(RUNNER_FILE);
        let text = files::read_text(&path, Access::Private)?;
        settings_from_text(&path, &text)
    }

    /// Writes all three files, each atomically
    /// with mode 0600. On Windows the private key is encrypted with a key of
    /// the machine. `.runner` goes last, so a save that stops half way
    /// leaves no new settings file next to keys it did not write.
    ///
    /// # Errors
    ///
    /// Fails when a file cannot be written; files written before the failure stay.
    pub fn save(&self, registration: &Registration) -> Result<(), RegistrationError> {
        let rsa = rsa_json(&registration.rsa);
        let credentials = credentials_json(&registration.credentials);
        let path = self.dir.join(RSA_PARAMS_FILE);
        files::write_sealed(&path, &json_bytes(&path, &rsa)?)?;
        self.write_json(CREDENTIALS_FILE, &credentials)?;
        self.write_json(RUNNER_FILE, &registration.settings)
    }

    fn write_json(&self, name: &str, value: &impl Serialize) -> Result<(), RegistrationError> {
        let path = self.dir.join(name);
        Ok(files::write_private(&path, &json_bytes(&path, value)?)?)
    }
}

fn json_bytes(path: &Path, value: &impl Serialize) -> Result<Vec<u8>, RegistrationError> {
    serde_json::to_vec_pretty(value).map_err(|source| json_error(path, source))
}

/// The members of a JSON object in file order, repeated keys kept, so that a
/// repeated key can be refused instead of silently taking one of the values.
pub(crate) struct Members<V>(pub(crate) Vec<(String, V)>);

impl<'de, V: Deserialize<'de>> Deserialize<'de> for Members<V> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(MembersVisitor(PhantomData))
    }
}

struct MembersVisitor<V>(PhantomData<V>);

impl<'de, V: Deserialize<'de>> Visitor<'de> for MembersVisitor<V> {
    type Value = Members<V>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut members = Vec::new();
        while let Some(member) = map.next_entry()? {
            members.push(member);
        }
        Ok(Members(members))
    }
}

/// Maps each key to the name in `names` it matches without regard to case.
/// Keys outside `names` are dropped. A key that appears twice, in any case,
/// is refused.
fn fold<V>(
    path: &Path,
    members: Members<V>,
    names: &[&'static str],
) -> Result<BTreeMap<&'static str, V>, RegistrationError> {
    let mut seen = BTreeSet::new();
    let mut folded = BTreeMap::new();
    for (key, value) in members.0 {
        if !seen.insert(key.to_ascii_lowercase()) {
            return Err(invalid(path, format!("{key} appears twice")));
        }
        if let Some(name) = names.iter().find(|name| name.eq_ignore_ascii_case(&key)) {
            folded.insert(*name, value);
        }
    }
    Ok(folded)
}

fn from_json<T: for<'de> Deserialize<'de>>(
    path: &Path,
    text: &str,
) -> Result<T, RegistrationError> {
    serde_json::from_str(text).map_err(|source| json_error(path, source))
}

pub(crate) fn settings_from_text(
    path: &Path,
    text: &str,
) -> Result<RunnerSettings, RegistrationError> {
    let members: Members<serde_json::Value> = from_json(path, text)?;
    let object = fold(path, members, &RUNNER_KEYS)?
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect();
    let settings: RunnerSettings = serde_json::from_value(serde_json::Value::Object(object))
        .map_err(|source| json_error(path, source))?;
    check_settings(path, &settings)?;
    Ok(settings)
}

fn check_settings(path: &Path, settings: &RunnerSettings) -> Result<(), RegistrationError> {
    if settings.agent_id == 0 {
        return Err(invalid(path, "agentId is missing"));
    }
    if settings.agent_name.trim().is_empty() {
        return Err(invalid(path, "agentName is missing"));
    }
    let github_url = settings.github_url.as_deref().filter(|url| !url.is_empty());
    check_https(path, "gitHubUrl", github_url)?;
    check_https(path, "serverUrl", settings.server_url.as_deref())?;
    check_https(path, "serverUrlV2", settings.server_url_v2.as_deref())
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

/// A member of `.credentials`: `scheme` is text, `data` is an object. A null
/// member reads as absent.
#[derive(Deserialize)]
#[serde(untagged)]
enum CredentialMember {
    Null(()),
    Text(String),
    Object(Members<String>),
}

/// The `data` map with keys compared without ASCII case.
struct CredentialData {
    path: PathBuf,
    entries: BTreeMap<String, String>,
}

impl CredentialData {
    fn new(path: &Path, members: Members<String>) -> Result<Self, RegistrationError> {
        let mut entries = BTreeMap::new();
        for (key, value) in members.0 {
            if entries.insert(key.to_ascii_lowercase(), value).is_some() {
                return Err(invalid(path, format!("data.{key} appears twice")));
            }
        }
        Ok(Self {
            path: path.to_path_buf(),
            entries,
        })
    }

    /// The key is present, even with an empty value.
    fn contains(&self, key: &str) -> bool {
        self.entries.contains_key(&key.to_ascii_lowercase())
    }

    fn optional(&self, key: &str) -> Option<String> {
        self.entries
            .get(&key.to_ascii_lowercase())
            .filter(|v| !v.is_empty())
            .cloned()
    }

    fn required(&self, key: &str) -> Result<String, RegistrationError> {
        self.optional(key)
            .ok_or_else(|| invalid(&self.path, format!("data.{key} is missing")))
    }
}

pub(crate) fn credentials_from_text(
    path: &Path,
    text: &str,
) -> Result<OAuthCredentials, RegistrationError> {
    let (scheme, data) = credential_members(path, text)?;
    let Some(CredentialMember::Text(scheme)) = scheme else {
        return Err(invalid(path, "scheme is missing"));
    };
    if !scheme.eq_ignore_ascii_case(OAUTH_SCHEME) {
        return Err(invalid(path, format!("scheme {scheme} is not OAuth")));
    }
    credentials_from_data(path, data)
}

/// `.credentials_migrated`: only a scheme equal to `OAuth`, case included,
/// replaces `.credentials`; a file with another scheme, or none, is passed
/// over. A file that does not parse is an error.
pub(crate) fn migrated_credentials_from_text(
    path: &Path,
    text: &str,
) -> Result<Option<OAuthCredentials>, RegistrationError> {
    let (scheme, data) = credential_members(path, text)?;
    match scheme {
        Some(CredentialMember::Text(scheme)) if scheme == OAUTH_SCHEME => {}
        Some(CredentialMember::Object(_)) => return Err(invalid(path, "scheme is not text")),
        _ => return Ok(None),
    }
    credentials_from_data(path, data).map(Some)
}

/// The scheme of a credentials file as written, or `None` when it is
/// missing or null.
pub(crate) fn credential_scheme(
    path: &Path,
    text: &str,
) -> Result<Option<String>, RegistrationError> {
    match credential_members(path, text)?.0 {
        Some(CredentialMember::Text(scheme)) => Ok(Some(scheme)),
        Some(CredentialMember::Object(_)) => Err(invalid(path, "scheme is not text")),
        Some(CredentialMember::Null(())) | None => Ok(None),
    }
}

/// Whether `data` holds `key` in any case, even with an empty value.
pub(crate) fn credential_data_has(
    path: &Path,
    text: &str,
    key: &str,
) -> Result<bool, RegistrationError> {
    match credential_members(path, text)?.1 {
        Some(CredentialMember::Object(data)) => Ok(CredentialData::new(path, data)?.contains(key)),
        _ => Ok(false),
    }
}

/// The `scheme` and `data` members of a credentials file.
fn credential_members(
    path: &Path,
    text: &str,
) -> Result<(Option<CredentialMember>, Option<CredentialMember>), RegistrationError> {
    let members: Members<CredentialMember> = from_json(path, text)?;
    let mut members = fold(path, members, &CREDENTIAL_KEYS)?;
    Ok((members.remove("scheme"), members.remove("data")))
}

fn credentials_from_data(
    path: &Path,
    data: Option<CredentialMember>,
) -> Result<OAuthCredentials, RegistrationError> {
    let Some(CredentialMember::Object(data)) = data else {
        return Err(invalid(path, "data is missing"));
    };
    oauth_credentials(path, &CredentialData::new(path, data)?)
}

/// The OAuth fields of `data`: `clientId` and
/// `authorizationUrl` must not be empty.
fn oauth_credentials(
    path: &Path,
    data: &CredentialData,
) -> Result<OAuthCredentials, RegistrationError> {
    let credentials = OAuthCredentials {
        client_id: data.required("clientId")?,
        authorization_url: data.required("authorizationUrl")?,
        oauth_endpoint_url: data.optional("oauthEndpointUrl"),
        require_fips_cryptography: parse_bool(data.optional("requireFipsCryptography").as_deref()),
        enable_auth_migration_by_default: data.contains("enableAuthMigrationByDefault"),
        authorization_url_v2: data.optional("authorizationUrlV2"),
    };
    let urls = [
        (
            "data.authorizationUrl",
            Some(&credentials.authorization_url),
        ),
        (
            "data.oauthEndpointUrl",
            credentials.oauth_endpoint_url.as_ref(),
        ),
        (
            "data.authorizationUrlV2",
            credentials.authorization_url_v2.as_ref(),
        ),
    ];
    for (field, value) in urls {
        check_https(path, field, value.map(String::as_str))?;
    }
    Ok(credentials)
}

/// "1", "true" and "$true" are true, in any case; every other value, and no
/// value, is false.
fn parse_bool(value: Option<&str>) -> bool {
    value.is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "$true"))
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
    // Written as "True" or "False".
    let fips = if credentials.require_fips_cryptography {
        "True"
    } else {
        "False"
    };
    data.insert("requireFipsCryptography".into(), fips.into());
    // Written as "true", with the URL.
    if credentials.enable_auth_migration_by_default {
        data.insert("enableAuthMigrationByDefault".into(), "true".into());
    }
    if let Some(url) = &credentials.authorization_url_v2 {
        data.insert("authorizationUrlV2".into(), url.clone().into());
    }
    serde_json::json!({ "scheme": OAUTH_SCHEME, "data": data })
}

/// The key names of `.credentials_rsaparams`, matched with case; the values
/// are base64.
const RSA_FIELDS: [&str; 8] = ["modulus", "exponent", "d", "p", "q", "dp", "dq", "inverseQ"];

fn rsa_from_text(path: &Path, text: &str) -> Result<RsaParameters, RegistrationError> {
    let raw = exact_members(path, from_json(path, text)?)?;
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

/// The members keyed by their exact names; a key that appears twice is refused.
fn exact_members(
    path: &Path,
    members: Members<String>,
) -> Result<BTreeMap<String, String>, RegistrationError> {
    let mut map = BTreeMap::new();
    for (key, value) in members.0 {
        if map.contains_key(&key) {
            return Err(invalid(path, format!("{key} appears twice")));
        }
        map.insert(key, value);
    }
    Ok(map)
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
