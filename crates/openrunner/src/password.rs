//! The password of the web interface. The config file holds only its salted
//! PBKDF2 hash, as `pbkdf2-sha256:<iterations>:<salt>:<hash>` with the salt
//! and the hash in base64. The form has no `$`, which shells and Compose
//! files replace.

use std::fmt;
use std::io;
use std::num::NonZeroU32;
use std::ops::RangeInclusive;
use std::str::FromStr;

use aws_lc_rs::digest::SHA256_OUTPUT_LEN;
use aws_lc_rs::pbkdf2::{self, PBKDF2_HMAC_SHA256};
use aws_lc_rs::rand;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::command::Terminal;

/// The shortest password taken, in characters.
pub const MIN_LENGTH: usize = 15;

const SCHEME: &str = "pbkdf2-sha256";
/// The iterations of a new hash, which are also the fewest taken: 600,000.
const ITERATIONS: NonZeroU32 = NonZeroU32::MIN.saturating_add(599_999);
/// More iterations would keep a login waiting for seconds.
const ACCEPTED: RangeInclusive<u32> = ITERATIONS.get()..=10_000_000;
const SALT_LENGTH: usize = 16;

/// Tells how to get a value that is taken, and nothing about the refused one.
const NOT_A_HASH: &str = "must be a value that 'openrunner web-password' writes";

#[derive(Debug, thiserror::Error)]
pub enum PasswordError {
    #[error("the password must have at least {MIN_LENGTH} characters")]
    TooShort,
    #[error("the two passwords differ")]
    Different,
    #[error("the input ended before the password was given")]
    EndOfInput,
    #[error("the system gave no random bytes")]
    Random,
    #[error("cannot use the terminal: {0}")]
    Io(#[from] io::Error),
    #[error("the password was not checked: {0}")]
    NotChecked(#[from] tokio::task::JoinError),
}

#[derive(Clone, PartialEq, Eq)]
pub struct PasswordHash {
    iterations: NonZeroU32,
    salt: Vec<u8>,
    hash: [u8; SHA256_OUTPUT_LEN],
}

impl PasswordHash {
    /// The hash of `password` with a new salt.
    ///
    /// # Errors
    ///
    /// Fails when the system gives no random bytes.
    pub fn new(password: &str) -> Result<Self, PasswordError> {
        let mut salt = vec![0; SALT_LENGTH];
        rand::fill(&mut salt).map_err(|_| PasswordError::Random)?;
        let mut hash = [0; SHA256_OUTPUT_LEN];
        pbkdf2::derive(
            PBKDF2_HMAC_SHA256,
            ITERATIONS,
            &salt,
            password.as_bytes(),
            &mut hash,
        );
        Ok(Self {
            iterations: ITERATIONS,
            salt,
            hash,
        })
    }

    /// Whether `password` has this hash. It takes long on purpose.
    #[must_use]
    pub fn verifies(&self, password: &str) -> bool {
        pbkdf2::verify(
            PBKDF2_HMAC_SHA256,
            self.iterations,
            &self.salt,
            password.as_bytes(),
            &self.hash,
        )
        .is_ok()
    }

    fn parse(text: &str) -> Option<Self> {
        let parts: Vec<&str> = text.split(':').collect();
        let [SCHEME, iterations, salt, hash] = parts[..] else {
            return None;
        };
        let iterations: NonZeroU32 = iterations.parse().ok()?;
        let salt = STANDARD.decode(salt).ok()?;
        if !ACCEPTED.contains(&iterations.get()) || salt.len() < SALT_LENGTH {
            return None;
        }
        Some(Self {
            iterations,
            salt,
            hash: STANDARD.decode(hash).ok()?.try_into().ok()?,
        })
    }
}

impl fmt::Display for PasswordHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{SCHEME}:{}:{}:{}",
            self.iterations,
            STANDARD.encode(&self.salt),
            STANDARD.encode(self.hash)
        )
    }
}

/// Without the salt and the hash, which are in no log then.
impl fmt::Debug for PasswordHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasswordHash")
            .field("iterations", &self.iterations)
            .finish_non_exhaustive()
    }
}

impl FromStr for PasswordHash {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text).ok_or(NOT_A_HASH)
    }
}

/// `web-password`: asks for a password twice and writes the line of the
/// config file with its hash. The questions go to standard error, so that
/// standard output holds the line alone.
///
/// # Errors
///
/// Fails when the password is too short, the two differ or the terminal
/// cannot be used.
pub fn ask<T: Terminal>(terminal: &mut T) -> Result<(), PasswordError> {
    let question = format!("Password for the web interface (at least {MIN_LENGTH} characters):");
    let password = secret(terminal, &question)?;
    if password.chars().count() < MIN_LENGTH {
        return Err(PasswordError::TooShort);
    }
    if secret(terminal, "The same password again:")? != password {
        return Err(PasswordError::Different);
    }
    let hash = PasswordHash::new(&password)?;
    terminal.write(&format!("web_admin_password_hash = \"{hash}\"\n"))?;
    Ok(())
}

fn secret<T: Terminal>(terminal: &mut T, question: &str) -> Result<String, PasswordError> {
    terminal.write_error(question)?;
    terminal.read_secret()?.ok_or(PasswordError::EndOfInput)
}

#[cfg(test)]
#[path = "password_tests.rs"]
pub(crate) mod tests;
