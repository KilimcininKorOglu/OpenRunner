//! The client assertion the runner signs to get an OAuth access token: the
//! JWT Bearer profile of RFC 7523, built as `VssOAuthJwtBearerAssertion` and
//! `JsonWebToken` build it.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};

use crate::key::{KeyError, RunnerKey, SigningAlgorithm};

/// How long an assertion is valid
/// (`VssOAuthJwtBearerAssertion.BearerTokenLifetime`).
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
/// The header is `{"alg", "typ": "JWT"}` (`JWTHeader`). The claims are `sub`
/// and `iss` set to the client id, `jti` a new GUID, `aud`, and `nbf` and
/// `exp` in Unix seconds; there is no `iat` (`VssOAuthJwtBearerAssertion.cs`,
/// `JsonWebToken.Create`). Each part is base64url without padding
/// (`ToBase64StringNoPadding`).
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
    let signing_input = format!("{}.{}", encode(&header), encode(&claims));
    let signature = key.sign(algorithm, signing_input.as_bytes())?;
    Ok(format!(
        "{signing_input}.{}",
        URL_SAFE_NO_PAD.encode(signature)
    ))
}

fn encode(value: &Value) -> String {
    URL_SAFE_NO_PAD.encode(value.to_string())
}

/// A random (version 4) GUID in the lowercase form `Guid.ToString()` writes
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
