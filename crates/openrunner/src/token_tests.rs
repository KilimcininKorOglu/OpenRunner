use super::*;
use crate::password::tests::Console;

pub(crate) const TOKEN: &str = "mcp-token-for-tests-0123456789abcdefghijklm";

/// The SHA-256 of [`TOKEN`], computed with the Python standard library.
const KNOWN: &str = "sha256:mZ9kKANZb0mFgvcd4q50/9IzoPTEwkJm0PwjrJn8l/c=";

#[test]
fn a_hash_verifies_only_its_token() {
    let hash: TokenHash = KNOWN.parse().unwrap();
    assert!(hash.verifies(TOKEN));
    for wrong in ["", KNOWN, &TOKEN[1..], &TOKEN.to_uppercase()] {
        assert!(!hash.verifies(wrong), "{wrong}");
    }
    assert_eq!(hash.to_string(), KNOWN);
}

/// The token itself may be written there by mistake.
#[test]
fn a_value_that_is_no_hash_is_refused_and_not_repeated() {
    let hash = KNOWN.strip_prefix("sha256:").unwrap();
    for refused in [
        TOKEN.to_owned(),
        hash.to_owned(),
        format!("sha1:{hash}"),
        format!("sha256:{TOKEN}"),
        "sha256:".to_owned(),
        "sha256:AAECAw==".to_owned(),
        format!("{KNOWN}:more"),
        "pbkdf2-sha256:600000:AAECAwQFBgcICQoLDA0ODw==:7xdxRO7JQgy8EJPSqLNEqSvFBtDU7JwCjdGfgyTYweY="
            .to_owned(),
    ] {
        let error = refused.parse::<TokenHash>().unwrap_err();
        assert!(error.contains("openrunner mcp-token"), "{refused}");
        assert!(!error.contains(TOKEN), "{error}");
    }
}

#[test]
fn the_debug_text_of_a_hash_does_not_show_it() {
    let text = format!("{:?}", TokenHash::of(TOKEN));
    assert!(
        !text.contains(&KNOWN[7..20]) && !text.contains("153"),
        "{text}"
    );
}

/// The output can be appended to the config file, which jobs can read.
#[test]
fn the_command_writes_only_the_hash_of_a_new_token_to_the_output() {
    let mut tokens = Vec::new();
    for _ in 0..2 {
        let mut console = Console::default();
        make(&mut console).unwrap();
        let written: toml::Table = toml::from_str(console.output()).unwrap();
        assert_eq!(written.len(), 1);
        let hash: TokenHash = written["mcp_token_hash"].as_str().unwrap().parse().unwrap();
        let told: Vec<&String> = console
            .errors
            .iter()
            .filter(|line| hash.verifies(line))
            .collect();
        assert_eq!(told.len(), 1, "{:?}", console.errors);
        // 256 bits in base64 without padding.
        assert_eq!(told[0].len(), 43);
        assert!(!console.output().contains(told[0].as_str()));
        tokens.push(told[0].clone());
    }
    assert_ne!(tokens[0], tokens[1]);
}
