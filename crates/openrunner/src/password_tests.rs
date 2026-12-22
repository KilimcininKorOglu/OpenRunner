use std::collections::VecDeque;

use super::*;

const PASSWORD: &str = "correct horse battery staple";

/// The hash of [`PASSWORD`] with the salt 00 01 .. 0f, computed with the
/// PBKDF2 of the Python standard library.
const KNOWN: &str =
    "pbkdf2-sha256:600000:AAECAwQFBgcICQoLDA0ODw==:7xdxRO7JQgy8EJPSqLNEqSvFBtDU7JwCjdGfgyTYweY=";

/// Gives the secrets in order; output and errors are kept apart.
#[derive(Default)]
pub(crate) struct Console {
    secrets: VecDeque<&'static str>,
    output: String,
    pub(crate) errors: Vec<String>,
}

impl Console {
    fn with(secrets: &[&'static str]) -> Self {
        Self {
            secrets: secrets.iter().copied().collect(),
            ..Self::default()
        }
    }

    pub(crate) fn output(&self) -> &str {
        &self.output
    }
}

impl Terminal for Console {
    fn write(&mut self, text: &str) -> io::Result<()> {
        self.output.push_str(text);
        Ok(())
    }

    fn write_error(&mut self, line: &str) -> io::Result<()> {
        self.errors.push(line.to_owned());
        Ok(())
    }

    fn read_line(&mut self) -> io::Result<Option<String>> {
        Ok(None)
    }

    fn read_secret(&mut self) -> io::Result<Option<String>> {
        Ok(self.secrets.pop_front().map(str::to_owned))
    }
}

#[test]
fn a_hash_of_another_program_verifies_only_its_password() {
    let hash: PasswordHash = KNOWN.parse().unwrap();
    assert!(hash.verifies(PASSWORD));
    for wrong in [
        "",
        "correct horse battery stapl",
        "Correct horse battery staple",
    ] {
        assert!(!hash.verifies(wrong), "{wrong}");
    }
    assert_eq!(hash.to_string(), KNOWN);
}

#[test]
fn a_value_that_is_no_strong_hash_is_refused() {
    let salt = "AAECAwQFBgcICQoLDA0ODw==";
    let hash = "7xdxRO7JQgy8EJPSqLNEqSvFBtDU7JwCjdGfgyTYweY=";
    for refused in [
        String::new(),
        PASSWORD.to_owned(),
        format!("pbkdf2-sha1:600000:{salt}:{hash}"),
        format!("pbkdf2-sha256:599999:{salt}:{hash}"),
        format!("pbkdf2-sha256:10000001:{salt}:{hash}"),
        format!("pbkdf2-sha256:0:{salt}:{hash}"),
        format!("pbkdf2-sha256:600000:AAECAw==:{hash}"),
        format!("pbkdf2-sha256:600000:{salt}:AAECAw=="),
        format!("pbkdf2-sha256:600000:{salt}:"),
        format!("pbkdf2-sha256:600000:{salt}"),
        format!("{KNOWN}:more"),
    ] {
        let error = refused.parse::<PasswordHash>().unwrap_err();
        assert!(error.contains("openrunner web-password"), "{refused}");
    }
}

#[test]
fn the_debug_text_of_a_hash_shows_neither_salt_nor_hash() {
    let hash: PasswordHash = KNOWN.parse().unwrap();
    let text = format!("{hash:?}");
    assert!(text.contains("600000"), "{text}");
    assert!(!text.contains("salt") && !text.contains("hash"), "{text}");
}

#[test]
fn the_command_writes_only_a_config_line_that_verifies_the_password() {
    let mut lines = Vec::new();
    for _ in 0..2 {
        let mut console = Console::with(&[PASSWORD, PASSWORD]);
        ask(&mut console).unwrap();
        let written: toml::Table = toml::from_str(&console.output).unwrap();
        let hash = written["web_admin_password_hash"].as_str().unwrap();
        assert!(hash.parse::<PasswordHash>().unwrap().verifies(PASSWORD));
        assert_eq!(written.len(), 1);
        assert!(!console.errors.concat().contains(PASSWORD));
        lines.push(console.output);
    }
    // Each hash has a salt of its own.
    assert_ne!(lines[0], lines[1]);
}

#[test]
fn the_command_writes_nothing_for_a_password_it_refuses() {
    let refused: [(&[&'static str], &str); 4] = [
        (&["fourteen chars", "fourteen chars"], "at least 15"),
        // Fifteen bytes, but fewer characters.
        (&["çççççççç", "çççççççç"], "at least 15"),
        (&[PASSWORD, "correct horse battery stable"], "differ"),
        (&[PASSWORD], "input ended"),
    ];
    for (secrets, reason) in refused {
        let mut console = Console::with(secrets);
        let error = ask(&mut console).unwrap_err().to_string();
        assert!(error.contains(reason), "{secrets:?}: {error}");
        assert_eq!(console.output, "", "{secrets:?}");
    }
}
