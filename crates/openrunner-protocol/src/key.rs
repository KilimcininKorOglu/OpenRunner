//! The registration's RSA key: generating it, loading it from the parts in
//! `.credentials_rsaparams`, signing, and the public key forms the
//! registration calls send.

use std::fmt;

use aws_lc_rs::encoding::AsDer as _;
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::rsa::{KeyPair, KeySize};
use aws_lc_rs::signature::{RSA_PKCS1_SHA256, RSA_PSS_SHA256, RsaEncoding};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;

use crate::der::{self, DerError, OCTET_STRING, Reader, SEQUENCE};

/// The smallest modulus used for signing.
pub const MIN_KEY_BITS: usize = 2048;

/// The parts of an RSA private key as unsigned big-endian bytes, named as
/// in `.credentials_rsaparams`.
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

#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error("the RSA key has {bits} bits; at least {MIN_KEY_BITS} are needed")]
    TooSmall { bits: usize },
    #[error("the RSA key parts do not form a valid key: {0}")]
    Rejected(String),
    #[error("generating an RSA key failed")]
    Generate,
    #[error("the generated RSA key could not be read: {0}")]
    Export(#[from] DerError),
    #[error("the generated RSA key has a part longer than its modulus allows")]
    PartTooLong,
    #[error("signing with the RSA key failed")]
    Sign,
    #[error("the text is not one RSA private key between its PEM lines")]
    NotPem,
}

/// The label in the first and the last PEM line of an `RSAPrivateKey`
/// (RFC 7468 section 2).
pub(crate) const PEM_LABEL: &str = "RSA PRIVATE KEY";

/// What is between the two PEM lines with `label`, or none when `pem` is
/// not one such block.
fn pem_body<'a>(pem: &'a str, label: &str) -> Option<&'a str> {
    let body = pem.trim().strip_prefix("-----BEGIN ")?;
    let body = body.strip_prefix(label)?.strip_prefix("-----")?;
    let body = body.strip_suffix("-----")?.strip_suffix(label)?;
    body.strip_suffix("-----END ")
}

/// The JWT signature algorithms in use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SigningAlgorithm {
    /// RSASSA-PKCS1-v1_5 with SHA-256.
    Rs256,
    /// RSASSA-PSS with SHA-256.
    Ps256,
}

impl SigningAlgorithm {
    /// PS256 when the credentials require FIPS cryptography, RS256 otherwise.
    #[must_use]
    pub fn for_credentials(require_fips_cryptography: bool) -> Self {
        if require_fips_cryptography {
            Self::Ps256
        } else {
            Self::Rs256
        }
    }

    /// The JWT `alg` name (RFC 7518 section 3.1).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Rs256 => "RS256",
            Self::Ps256 => "PS256",
        }
    }

    fn encoding(self) -> &'static dyn RsaEncoding {
        match self {
            Self::Rs256 => &RSA_PKCS1_SHA256,
            Self::Ps256 => &RSA_PSS_SHA256,
        }
    }
}

/// The public part of the key, unsigned big-endian without leading zeros.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicKey {
    pub modulus: Vec<u8>,
    pub exponent: Vec<u8>,
}

impl PublicKey {
    /// The public key XML form the runner-admin registration sends.
    #[must_use]
    pub fn to_xml(&self) -> String {
        format!(
            "<RSAKeyValue><Modulus>{}</Modulus><Exponent>{}</Exponent></RSAKeyValue>",
            BASE64.encode(&self.modulus),
            BASE64.encode(&self.exponent)
        )
    }
}

/// An RSA key that signs.
pub struct RunnerKey {
    pair: KeyPair,
    parameters: RsaParameters,
}

impl fmt::Debug for RunnerKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunnerKey")
            .field("modulus_bits", &bit_length(&self.parameters.modulus))
            .finish_non_exhaustive()
    }
}

impl RunnerKey {
    /// A new 2048-bit key.
    ///
    /// # Errors
    ///
    /// Fails when aws-lc-rs cannot generate or export the key.
    pub fn generate() -> Result<Self, KeyError> {
        let pair = KeyPair::generate(KeySize::Rsa2048).map_err(|_| KeyError::Generate)?;
        let pkcs8 = pair.as_der().map_err(|_| KeyError::Generate)?;
        let parameters = parameters_from_pkcs8(pkcs8.as_ref())?;
        Ok(Self { pair, parameters })
    }

    /// The key that `parameters` describe.
    ///
    /// # Errors
    ///
    /// Refuses a modulus below [`MIN_KEY_BITS`] and parts that do not form a
    /// valid RSA key.
    pub fn from_parameters(parameters: RsaParameters) -> Result<Self, KeyError> {
        let bits = bit_length(&parameters.modulus);
        if bits < MIN_KEY_BITS {
            return Err(KeyError::TooSmall { bits });
        }
        let pair = KeyPair::from_der(&private_key_der(&parameters))
            .map_err(|rejected| KeyError::Rejected(rejected.to_string()))?;
        Ok(Self { pair, parameters })
    }

    /// The key of a PEM text that holds one `RSAPrivateKey`
    /// (RFC 8017 appendix A.1.2) and nothing else.
    ///
    /// # Errors
    ///
    /// Refuses a text with other PEM lines, a body that is not base64 or not
    /// that structure, and every key that [`Self::from_parameters`] refuses.
    pub fn from_rsa_pem(pem: &str) -> Result<Self, KeyError> {
        let body = pem_body(pem, PEM_LABEL).ok_or(KeyError::NotPem)?;
        let text: String = body.split_ascii_whitespace().collect();
        let der = BASE64.decode(text).map_err(|_| KeyError::NotPem)?;
        let parts = rsa_private_key_parts(&der).map_err(|_| KeyError::NotPem)?;
        Self::from_parameters(padded(parts)?)
    }

    #[must_use]
    pub fn parameters(&self) -> &RsaParameters {
        &self.parameters
    }

    #[must_use]
    pub fn public_key(&self) -> PublicKey {
        PublicKey {
            modulus: der::strip_leading_zeros(&self.parameters.modulus).to_vec(),
            exponent: der::strip_leading_zeros(&self.parameters.exponent).to_vec(),
        }
    }

    /// The signature of `message`, as long as the modulus.
    ///
    /// # Errors
    ///
    /// Fails when aws-lc-rs cannot sign.
    pub fn sign(&self, algorithm: SigningAlgorithm, message: &[u8]) -> Result<Vec<u8>, KeyError> {
        let mut signature = vec![0; self.pair.public_modulus_len()];
        self.pair
            .sign(
                algorithm.encoding(),
                &SystemRandom::new(),
                message,
                &mut signature,
            )
            .map_err(|_| KeyError::Sign)?;
        Ok(signature)
    }
}

/// The number of significant bits in an unsigned big-endian value.
fn bit_length(bytes: &[u8]) -> usize {
    let digits = der::strip_leading_zeros(bytes);
    match digits.first() {
        None => 0,
        Some(&top) => (digits.len() - 1) * 8 + top.bit_width() as usize,
    }
}

/// `RSAPrivateKey` (RFC 8017 appendix A.1.2), version 0.
fn private_key_der(parameters: &RsaParameters) -> Vec<u8> {
    let parts = [
        &[][..],
        &parameters.modulus,
        &parameters.exponent,
        &parameters.d,
        &parameters.p,
        &parameters.q,
        &parameters.dp,
        &parameters.dq,
        &parameters.inverse_q,
    ];
    let fields: Vec<u8> = parts.into_iter().flat_map(der::integer).collect();
    der::sequence(&fields)
}

/// The parts of the `RSAPrivateKey` inside a PKCS#8 `PrivateKeyInfo`
/// (RFC 5208 section 5), padded to fixed widths: the private exponent as long as the modulus, the two primes, the
/// two CRT exponents and the CRT coefficient (RFC 8017 appendix A.1.2) half
/// as long, rounded up.
fn parameters_from_pkcs8(pkcs8: &[u8]) -> Result<RsaParameters, KeyError> {
    padded(rsa_private_key_parts(private_key_info(pkcs8)?)?)
}

/// The parts of an `RSAPrivateKey` at their fixed widths.
fn padded(parts: [&[u8]; 8]) -> Result<RsaParameters, KeyError> {
    let [modulus, exponent, d, p, q, dp, dq, inverse_q] = parts;
    let full = modulus.len();
    let half = full.div_ceil(2);
    Ok(RsaParameters {
        modulus: modulus.to_vec(),
        exponent: exponent.to_vec(),
        d: pad(d, full)?,
        p: pad(p, half)?,
        q: pad(q, half)?,
        dp: pad(dp, half)?,
        dq: pad(dq, half)?,
        inverse_q: pad(inverse_q, half)?,
    })
}

/// The `privateKey` OCTET STRING contents of a `PrivateKeyInfo`.
fn private_key_info(pkcs8: &[u8]) -> Result<&[u8], DerError> {
    let mut document = Reader::new(pkcs8);
    let mut info = Reader::new(document.read(SEQUENCE)?);
    document.finish()?;
    info.integer()?; // version
    info.read(SEQUENCE)?; // privateKeyAlgorithm
    info.read(OCTET_STRING)
}

/// The eight INTEGERs after the version of an `RSAPrivateKey`.
fn rsa_private_key_parts(rsa_private_key: &[u8]) -> Result<[&[u8]; 8], DerError> {
    let mut key = Reader::new(rsa_private_key);
    let mut fields = Reader::new(key.read(SEQUENCE)?);
    key.finish()?;
    fields.integer()?; // version
    let mut parts = [&[][..]; 8];
    for part in &mut parts {
        *part = fields.integer()?;
    }
    fields.finish()?;
    Ok(parts)
}

fn pad(value: &[u8], width: usize) -> Result<Vec<u8>, KeyError> {
    let zeros = width
        .checked_sub(value.len())
        .ok_or(KeyError::PartTooLong)?;
    let mut padded = vec![0; zeros];
    padded.extend_from_slice(value);
    Ok(padded)
}

#[cfg(test)]
#[path = "key_tests.rs"]
mod tests;
