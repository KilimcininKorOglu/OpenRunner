//! The tokens that open something, and the hash of the one for MCP. The
//! config file holds only that hash, as `sha256:<hash>` in base64. It needs
//! no salt and is fast to check, because nobody can guess a token of random
//! bytes, and each request brings it.

use std::fmt;
use std::str::FromStr;

use aws_lc_rs::constant_time::verify_slices_are_equal;
use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::rand;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};

use crate::command::Terminal;
use crate::password::PasswordError;

const SCHEME: &str = "sha256";
const TOKEN_LENGTH: usize = 32;

/// Tells how to get a value that is taken, and nothing about the refused one,
/// which may be the token itself.
const NOT_A_HASH: &str = "must be a value that 'openrunner mcp-token' writes";

/// A token of random bytes.
///
/// # Errors
///
/// Fails when the system gives no random bytes.
pub fn random() -> Result<String, PasswordError> {
    let mut bytes = [0; TOKEN_LENGTH];
    rand::fill(&mut bytes).map_err(|_| PasswordError::Random)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// The digest of `token`.
#[must_use]
pub fn id(token: &str) -> Vec<u8> {
    digest(&SHA256, token.as_bytes()).as_ref().to_vec()
}

#[derive(Clone, PartialEq, Eq)]
pub struct TokenHash(Vec<u8>);

impl TokenHash {
    #[must_use]
    pub fn of(token: &str) -> Self {
        Self(id(token))
    }

    #[must_use]
    pub fn verifies(&self, token: &str) -> bool {
        verify_slices_are_equal(&id(token), &self.0).is_ok()
    }

    fn parse(text: &str) -> Option<Self> {
        let (scheme, hash) = text.split_once(':')?;
        let hash = STANDARD.decode(hash).ok()?;
        (scheme == SCHEME && hash.len() == SHA256.output_len()).then_some(Self(hash))
    }
}

impl fmt::Display for TokenHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{SCHEME}:{}", STANDARD.encode(&self.0))
    }
}

/// Without the hash, which is in no log then.
impl fmt::Debug for TokenHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenHash").finish_non_exhaustive()
    }
}

impl FromStr for TokenHash {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text).ok_or(NOT_A_HASH)
    }
}

/// `mcp-token`: makes a token and writes the line of the config file with its
/// hash. The token goes to standard error, so that standard output holds the
/// line alone and can be appended to the file.
///
/// # Errors
///
/// Fails when the system gives no random bytes or the terminal cannot be
/// used.
pub fn make<T: Terminal>(terminal: &mut T) -> Result<(), PasswordError> {
    let token = random()?;
    terminal.write_error("The token for the MCP client, which is shown only this time:")?;
    terminal.write_error(&token)?;
    terminal.write_error("The line for the config file:")?;
    terminal.write(&format!("mcp_token_hash = \"{}\"\n", TokenHash::of(&token)))?;
    Ok(())
}

#[cfg(test)]
#[path = "token_tests.rs"]
pub(crate) mod tests;
