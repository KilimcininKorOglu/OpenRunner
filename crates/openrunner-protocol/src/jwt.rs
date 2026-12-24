//! The client assertion a registration signs to get an OAuth access token:
//! the JWT Bearer profile of RFC 7523.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};

use crate::key::{KeyError, RunnerKey, SigningAlgorithm};

/// How long an assertion is valid.
pub const ASSERTION_LIFETIME: Duration = Duration::from_mins(5);

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

#[derive(Debug, thiserror::Error)]
pub enum AssertionError {
    #[error("the system clock is set before 1970")]
    Clock,
    #[error("no random bytes for the token id")]
    Random,
    #[error(transparent)]
    Key(#[from] KeyError),
}

/// A signed assertion for `client_id`, addressed to `audience` (the
/// authorization URL), valid from `now` for [`ASSERTION_LIFETIME`].
///
/// The header is `{"alg", "typ": "JWT"}`. The claims are `sub` and `iss` set
/// to the client id, `jti` a new GUID, `aud`, and `nbf` and `exp` in Unix
/// seconds; there is no `iat`. Each part is base64url without padding.
///
/// # Errors
///
/// Fails when the clock is before 1970, when no random bytes are available,
/// or when signing fails.
pub fn client_assertion(
    key: &RunnerKey,
    algorithm: SigningAlgorithm,
    client_id: &str,
    audience: &str,
    now: SystemTime,
) -> Result<String, AssertionError> {
    let not_before = now
        .duration_since(UNIX_EPOCH)
        .map_err(|_| AssertionError::Clock)?
        .as_secs();
    let header = json!({ "alg": algorithm.name(), "typ": "JWT" });
    let claims = json!({
        "sub": client_id,
        "jti": token_id()?,
        "iss": client_id,
        "aud": audience,
        "nbf": not_before,
        "exp": not_before.saturating_add(ASSERTION_LIFETIME.as_secs()),
    });
    signed(key, algorithm, &header, &claims)
}

/// How long an App assertion is valid after `now`.
pub const APP_ASSERTION_LIFETIME: Duration = Duration::from_mins(9);

/// How long before `now` an App assertion says it was issued, so that a
/// clock that runs fast does not make it one of the future.
const APP_ASSERTION_BACKDATE: Duration = Duration::from_mins(1);

/// A signed assertion that a GitHub App with `client_id` makes about itself.
///
/// The header is `{"alg": "RS256", "typ": "JWT"}`. The claims are `iss` set
/// to the client id, and `iat` and `exp` in Unix seconds.
///
/// # Errors
///
/// Fails when the clock is before 1970 or when signing fails.
pub fn app_assertion(
    key: &RunnerKey,
    client_id: &str,
    now: SystemTime,
) -> Result<String, AssertionError> {
    let now = now
        .duration_since(UNIX_EPOCH)
        .map_err(|_| AssertionError::Clock)?
        .as_secs();
    let algorithm = SigningAlgorithm::Rs256;
    let header = json!({ "alg": algorithm.name(), "typ": "JWT" });
    let claims = json!({
        "iat": now.saturating_sub(APP_ASSERTION_BACKDATE.as_secs()),
        "exp": now.saturating_add(APP_ASSERTION_LIFETIME.as_secs()),
        "iss": client_id,
    });
    signed(key, algorithm, &header, &claims)
}

fn signed(
    key: &RunnerKey,
    algorithm: SigningAlgorithm,
    header: &Value,
    claims: &Value,
) -> Result<String, AssertionError> {
    let signing_input = format!("{}.{}", encode(header), encode(claims));
    let signature = key.sign(algorithm, signing_input.as_bytes())?;
    Ok(format!(
        "{signing_input}.{}",
        URL_SAFE_NO_PAD.encode(signature)
    ))
}

fn encode(value: &Value) -> String {
    URL_SAFE_NO_PAD.encode(value.to_string())
}

/// A random (version 4) GUID in lowercase form
/// (RFC 9562 section 5.4).
fn token_id() -> Result<String, AssertionError> {
    let mut bytes = [0_u8; 16];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| AssertionError::Random)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut text = String::with_capacity(36);
    for (index, &byte) in bytes.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            text.push('-');
        }
        text.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(HEX_DIGITS[usize::from(byte & 0x0f)]));
    }
    Ok(text)
}

#[cfg(test)]
#[path = "jwt_tests.rs"]
mod tests;
