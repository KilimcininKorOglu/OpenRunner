use aws_lc_rs::signature::{
    RSA_PKCS1_2048_8192_SHA256, RSA_PSS_2048_8192_SHA256, RsaParameters as VerifyParameters,
    RsaPublicKeyComponents,
};
use serde_json::Map;

use super::*;
use crate::test_key;

const CLIENT_ID: &str = "00000000-0000-4000-8000-000000000001";
const AUDIENCE: &str = "https://token.example.com/oauth2/token";
const NOW_SECS: u64 = 1_700_000_000;

fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(NOW_SECS)
}

fn key() -> RunnerKey {
    RunnerKey::from_parameters(test_key::parameters()).unwrap()
}

/// The three parts of a compact JWT, each checked to be unpadded base64url.
fn parts(token: &str) -> [Vec<u8>; 3] {
    let pieces: Vec<&str> = token.split('.').collect();
    assert_eq!(pieces.len(), 3, "{token}");
    for piece in &pieces {
        assert!(
            piece
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "{piece}"
        );
    }
    [0, 1, 2].map(|i| URL_SAFE_NO_PAD.decode(pieces[i]).unwrap())
}

fn object(bytes: &[u8]) -> Map<String, Value> {
    match serde_json::from_slice(bytes).unwrap() {
        Value::Object(map) => map,
        other => panic!("not an object: {other}"),
    }
}

fn assertion(algorithm: SigningAlgorithm) -> String {
    client_assertion(&key(), algorithm, CLIENT_ID, AUDIENCE, now()).unwrap()
}

fn verifies(params: &'static VerifyParameters, token: &str) -> bool {
    let (signing_input, _) = token.rsplit_once('.').unwrap();
    let [_, _, signature] = parts(token);
    let public = key().public_key();
    RsaPublicKeyComponents {
        n: &public.modulus,
        e: &public.exponent,
    }
    .verify(params, signing_input.as_bytes(), &signature)
    .is_ok()
}

#[test]
fn the_header_names_the_algorithm_and_type_jwt() {
    for (algorithm, name) in [
        (SigningAlgorithm::Ps256, "PS256"),
        (SigningAlgorithm::Rs256, "RS256"),
    ] {
        let [header, _, _] = parts(&assertion(algorithm));
        let header = object(&header);
        assert_eq!(header.len(), 2);
        assert_eq!(header["alg"], name);
        assert_eq!(header["typ"], "JWT");
    }
}

#[test]
fn the_claims_follow_the_bearer_assertion_of_the_official_runner() {
    let [_, claims, _] = parts(&assertion(SigningAlgorithm::Ps256));
    let claims = object(&claims);
    let mut names: Vec<&str> = claims.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(names, ["aud", "exp", "iss", "jti", "nbf", "sub"]);
    assert_eq!(claims["iss"], CLIENT_ID);
    assert_eq!(claims["sub"], CLIENT_ID);
    assert_eq!(claims["aud"], AUDIENCE);
    assert_eq!(claims["nbf"], Value::from(NOW_SECS));
    assert_eq!(claims["exp"], Value::from(NOW_SECS + 300));
}

#[test]
fn the_token_id_is_a_lowercase_version_4_guid() {
    let [_, claims, _] = parts(&assertion(SigningAlgorithm::Rs256));
    let id = object(&claims)["jti"].as_str().unwrap().to_owned();
    assert_eq!(id.len(), 36, "{id}");
    for (index, c) in id.char_indices() {
        if matches!(index, 8 | 13 | 18 | 23) {
            assert_eq!(c, '-', "{id}");
        } else {
            assert!(matches!(c, '0'..='9' | 'a'..='f'), "{id}");
        }
    }
    assert_eq!(&id[14..15], "4", "{id}");
    assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"), "{id}");
}

#[test]
fn each_assertion_gets_a_new_token_id() {
    let id = |token: String| object(&parts(&token)[1])["jti"].clone();
    assert_ne!(
        id(assertion(SigningAlgorithm::Rs256)),
        id(assertion(SigningAlgorithm::Rs256))
    );
}

#[test]
fn a_ps256_assertion_verifies_with_pss_only() {
    let token = assertion(SigningAlgorithm::Ps256);
    assert!(verifies(&RSA_PSS_2048_8192_SHA256, &token));
    assert!(!verifies(&RSA_PKCS1_2048_8192_SHA256, &token));
}

#[test]
fn an_rs256_assertion_verifies_with_pkcs1_only() {
    let token = assertion(SigningAlgorithm::Rs256);
    assert!(verifies(&RSA_PKCS1_2048_8192_SHA256, &token));
    assert!(!verifies(&RSA_PSS_2048_8192_SHA256, &token));
}

#[test]
fn a_clock_before_1970_is_refused() {
    let before = UNIX_EPOCH - Duration::from_secs(1);
    assert!(matches!(
        client_assertion(&key(), SigningAlgorithm::Rs256, CLIENT_ID, AUDIENCE, before),
        Err(AssertionError::Clock)
    ));
}
