use aws_lc_rs::signature::{
    RSA_PKCS1_2048_8192_SHA256, RSA_PSS_2048_8192_SHA256, RsaParameters as VerifyParameters,
    RsaPublicKeyComponents,
};

use super::*;
use crate::test_key;

fn verifies(
    key: &PublicKey,
    params: &'static VerifyParameters,
    message: &[u8],
    signature: &[u8],
) -> bool {
    RsaPublicKeyComponents {
        n: &key.modulus,
        e: &key.exponent,
    }
    .verify(params, message, signature)
    .is_ok()
}

fn rfc_key() -> RunnerKey {
    RunnerKey::from_parameters(test_key::parameters()).unwrap()
}

#[test]
fn the_rfc_7515_key_gives_the_rs256_signature_of_appendix_a2() {
    let signature = rfc_key()
        .sign(SigningAlgorithm::Rs256, test_key::SIGNING_INPUT.as_bytes())
        .unwrap();
    assert_eq!(signature, test_key::decode(test_key::SIGNATURE));
}

#[test]
fn ps256_signs_with_pss_and_not_with_pkcs1() {
    let key = rfc_key();
    let message = b"header.payload";
    let signature = key.sign(SigningAlgorithm::Ps256, message).unwrap();
    let public = key.public_key();
    assert!(verifies(
        &public,
        &RSA_PSS_2048_8192_SHA256,
        message,
        &signature
    ));
    assert!(!verifies(
        &public,
        &RSA_PKCS1_2048_8192_SHA256,
        message,
        &signature
    ));
}

#[test]
fn rs256_signs_with_pkcs1_and_not_with_pss() {
    let key = rfc_key();
    let message = b"header.payload";
    let signature = key.sign(SigningAlgorithm::Rs256, message).unwrap();
    let public = key.public_key();
    assert!(verifies(
        &public,
        &RSA_PKCS1_2048_8192_SHA256,
        message,
        &signature
    ));
    assert!(!verifies(
        &public,
        &RSA_PSS_2048_8192_SHA256,
        message,
        &signature
    ));
}

#[test]
fn fips_credentials_choose_ps256_and_others_rs256() {
    assert_eq!(
        SigningAlgorithm::for_credentials(true),
        SigningAlgorithm::Ps256
    );
    assert_eq!(
        SigningAlgorithm::for_credentials(false),
        SigningAlgorithm::Rs256
    );
    assert_eq!(SigningAlgorithm::Ps256.name(), "PS256");
    assert_eq!(SigningAlgorithm::Rs256.name(), "RS256");
}

#[test]
fn the_public_key_is_the_modulus_and_exponent_of_the_rfc_key() {
    let public = rfc_key().public_key();
    assert_eq!(public.modulus, test_key::decode(test_key::N));
    assert_eq!(public.exponent, [1, 0, 1]);
}

#[test]
fn the_xml_public_key_is_an_rsa_key_value_element() {
    let modulus = BASE64.encode(test_key::decode(test_key::N));
    let expected =
        format!("<RSAKeyValue><Modulus>{modulus}</Modulus><Exponent>AQAB</Exponent></RSAKeyValue>");
    assert_eq!(rfc_key().public_key().to_xml(), expected);
}

#[test]
fn padded_parts_load_like_unpadded_ones() {
    let mut parameters = test_key::parameters();
    parameters.modulus.insert(0, 0);
    parameters.p.insert(0, 0);
    let key = RunnerKey::from_parameters(parameters).unwrap();
    let signature = key
        .sign(SigningAlgorithm::Rs256, test_key::SIGNING_INPUT.as_bytes())
        .unwrap();
    assert_eq!(signature, test_key::decode(test_key::SIGNATURE));
    assert_eq!(key.public_key().modulus, test_key::decode(test_key::N));
}

#[test]
fn a_generated_key_has_2048_bits_and_fixed_part_widths() {
    let key = RunnerKey::generate().unwrap();
    let parts = key.parameters();
    assert_eq!(bit_length(&parts.modulus), 2048);
    assert_eq!(parts.modulus.len(), 256);
    assert_eq!(parts.d.len(), 256);
    for half in [&parts.p, &parts.q, &parts.dp, &parts.dq, &parts.inverse_q] {
        assert_eq!(half.len(), 128);
    }
}

#[test]
fn a_generated_key_loads_back_from_its_parts_and_signs_the_same() {
    let key = RunnerKey::generate().unwrap();
    let loaded = RunnerKey::from_parameters(key.parameters().clone()).unwrap();
    let message = b"header.payload";
    let signature = loaded.sign(SigningAlgorithm::Rs256, message).unwrap();
    assert_eq!(
        signature,
        key.sign(SigningAlgorithm::Rs256, message).unwrap()
    );
    assert!(verifies(
        &key.public_key(),
        &RSA_PKCS1_2048_8192_SHA256,
        message,
        &signature
    ));
}

#[test]
fn a_key_under_2048_bits_is_refused() {
    let mut parameters = test_key::parameters();
    parameters.modulus.truncate(128);
    assert!(matches!(
        RunnerKey::from_parameters(parameters),
        Err(KeyError::TooSmall { bits: 1024 })
    ));
}

#[test]
fn a_modulus_of_256_bytes_with_a_leading_zero_is_refused() {
    // The RFC modulus starts with the bytes 0xa1 0xf8; with the first byte
    // cleared, 255 bytes remain and the top one has all eight bits in use.
    let mut parameters = test_key::parameters();
    assert_eq!(parameters.modulus[..2], [0xa1, 0xf8]);
    parameters.modulus[0] = 0;
    assert!(matches!(
        RunnerKey::from_parameters(parameters),
        Err(KeyError::TooSmall { bits: 2040 })
    ));
}

#[test]
fn an_empty_modulus_is_refused() {
    let mut parameters = test_key::parameters();
    parameters.modulus.clear();
    assert!(matches!(
        RunnerKey::from_parameters(parameters),
        Err(KeyError::TooSmall { bits: 0 })
    ));
}

#[test]
fn a_changed_private_exponent_is_refused() {
    let mut parameters = test_key::parameters();
    parameters.d[100] ^= 1;
    assert!(matches!(
        RunnerKey::from_parameters(parameters),
        Err(KeyError::Rejected(_))
    ));
}

#[test]
fn a_changed_prime_is_refused() {
    let mut parameters = test_key::parameters();
    parameters.p[60] ^= 1;
    assert!(matches!(
        RunnerKey::from_parameters(parameters),
        Err(KeyError::Rejected(_))
    ));
}

#[test]
fn a_changed_crt_coefficient_is_refused() {
    let mut parameters = test_key::parameters();
    parameters.inverse_q[60] ^= 1;
    assert!(matches!(
        RunnerKey::from_parameters(parameters),
        Err(KeyError::Rejected(_))
    ));
}

#[test]
fn a_zero_exponent_is_refused() {
    let mut parameters = test_key::parameters();
    parameters.exponent = vec![0];
    assert!(matches!(
        RunnerKey::from_parameters(parameters),
        Err(KeyError::Rejected(_))
    ));
}

/// `der` between the PEM lines of an RSA private key (RFC 7468 section 2),
/// with 64 characters in a line.
fn rsa_pem(der: &[u8], line_end: &str) -> String {
    let body = BASE64.encode(der);
    let lines: Vec<&str> = body
        .as_bytes()
        .chunks(64)
        .map(|line| std::str::from_utf8(line).unwrap())
        .collect();
    format!(
        "-----BEGIN {PEM_LABEL}-----{line_end}{}{line_end}-----END {PEM_LABEL}-----{line_end}",
        lines.join(line_end)
    )
}

fn rfc_key_der() -> Vec<u8> {
    private_key_der(&test_key::parameters())
}

#[test]
fn a_pem_key_gives_the_rs256_signature_of_rfc_7515_appendix_a2() {
    for line_end in ["\n", "\r\n"] {
        let key = RunnerKey::from_rsa_pem(&rsa_pem(&rfc_key_der(), line_end)).unwrap();
        let signature = key
            .sign(SigningAlgorithm::Rs256, test_key::SIGNING_INPUT.as_bytes())
            .unwrap();
        assert_eq!(signature, test_key::decode(test_key::SIGNATURE));
        assert_eq!(key.public_key().modulus, test_key::decode(test_key::N));
    }
}

#[test]
fn text_that_is_not_one_rsa_pem_key_is_refused() {
    let pem = rsa_pem(&rfc_key_der(), "\n");
    let truncated = rfc_key_der();
    let truncated = &truncated[..truncated.len() - 1];
    let mut longer = rfc_key_der();
    longer.push(0);
    let cases = [
        String::new(),
        "not a key".to_owned(),
        // The PEM lines of another structure.
        pem.replace("RSA PRIVATE KEY", "PRIVATE KEY"),
        pem.replace("RSA PRIVATE KEY", "CERTIFICATE"),
        format!("{pem}{pem}"),
        format!("{pem}more text"),
        format!("more text\n{pem}"),
        pem.replacen('M', "!", 1),
        rsa_pem(truncated, "\n"),
        rsa_pem(&longer, "\n"),
        rsa_pem(&[], "\n"),
    ];
    for text in cases {
        assert!(
            matches!(RunnerKey::from_rsa_pem(&text), Err(KeyError::NotPem)),
            "{} characters",
            text.len()
        );
    }
}

#[test]
fn debug_output_never_shows_key_parts() {
    // RFC 7515 A.2 `d` starts with "Eq5x", the bytes 18, 174, 113.
    let key = rfc_key();
    for text in [format!("{key:?}"), format!("{:?}", key.parameters())] {
        assert!(!text.contains("18, 174, 113"), "{text}");
        assert!(!text.contains("Eq5x"), "{text}");
    }
}
