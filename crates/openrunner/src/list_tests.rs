use std::fs;
use std::path::Path;

use serde_json::json;
use tempfile::TempDir;

use super::*;
use crate::remove::tests::{registration, settings};

/// Records the output; the input is closed.
#[derive(Default)]
struct Output(String);

impl Terminal for Output {
    fn write(&mut self, text: &str) -> io::Result<()> {
        self.0.push_str(text);
        Ok(())
    }

    fn write_error(&mut self, line: &str) -> io::Result<()> {
        Err(io::Error::other(line.to_owned()))
    }

    fn read_line(&mut self) -> io::Result<Option<String>> {
        Ok(None)
    }

    fn read_secret(&mut self) -> io::Result<Option<String>> {
        Ok(None)
    }
}

/// The settings of a process with the data directory `data` and `extra`
/// lines in its config file.
fn config(data: &Path, extra: &str) -> Config {
    let text = format!("data_dir = {:?}\n{extra}", data.display().to_string());
    Config::parse(&text, Path::new("config.toml"), &|_| None).unwrap()
}

/// The outcome of the command and the words of each line it wrote.
fn listed(config: &Config) -> (bool, Vec<Vec<String>>) {
    let mut output = Output::default();
    let readable = list(config, &mut output).unwrap();
    let lines = output.0.lines();
    let words = |line: &str| line.split_whitespace().map(str::to_owned).collect();
    (readable, lines.map(words).collect())
}

#[test]
fn each_registration_shows_its_address_and_the_mode_that_holds_for_it() {
    let data = TempDir::new().unwrap();
    for (name, repository) in [("web", "web"), ("api", "backend")] {
        let mut settings = settings(false);
        settings["gitHubUrl"] = json!(format!("https://github.com/example/{repository}"));
        registration(data.path(), name, &settings);
    }
    let config = config(
        data.path(),
        "execution_mode = \"host\"\n[registrations.web]\nexecution_mode = \"container\"\n",
    );
    let (readable, lines) = listed(&config);
    assert!(readable);
    assert_eq!(
        lines,
        [
            ["api", "https://github.com/example/backend", "host"],
            ["web", "https://github.com/example/web", "container"],
        ]
    );
}

#[test]
fn a_registration_that_cannot_be_read_hides_no_other_one() {
    let data = TempDir::new().unwrap();
    let broken = registration(data.path(), "a-broken", &settings(false));
    fs::write(broken.join(".runner"), "{").unwrap();
    registration(data.path(), "b-good", &settings(false));
    let (readable, lines) = listed(&config(data.path(), ""));
    assert!(!readable);
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0][..2], ["a-broken", "error:"]);
    assert_eq!(lines[1][0], "b-good");
    assert_eq!(lines[1][2], "auto");
}

/// The credential files hold the client id and the private key. A command
/// that never opens them works without them and cannot show them.
#[test]
fn the_credential_files_are_not_needed() {
    let data = TempDir::new().unwrap();
    let dir = registration(data.path(), "example", &settings(false));
    for file in [".credentials", ".credentials_rsaparams"] {
        fs::remove_file(dir.join(file)).unwrap();
    }
    let (readable, lines) = listed(&config(data.path(), ""));
    assert!(readable);
    assert_eq!(lines[0][0], "example");
}

/// A directory name and the settings file may hold any text. A terminal
/// carries out the escape sequences written to it.
#[test]
fn control_characters_do_not_reach_the_terminal() {
    // No file has a name with a control character on Windows.
    let name = if cfg!(windows) {
        "name"
    } else {
        "name\u{1b}]0;title\u{7}"
    };
    let data = TempDir::new().unwrap();
    let mut settings = settings(false);
    settings["gitHubUrl"] = json!("https://github.com/a\u{1b}[2J/b\nforged https://x auto");
    registration(data.path(), name, &settings);
    let mut output = Output::default();
    list(&config(data.path(), ""), &mut output).unwrap();
    let line = output.0.strip_suffix('\n').unwrap();
    assert!(line.contains("name"), "{line:?}");
    assert!(!line.contains(char::is_control), "{line:?}");
}

#[test]
fn a_data_directory_without_a_registration_is_no_failure() {
    let data = TempDir::new().unwrap();
    let mut output = Output::default();
    assert!(list(&config(data.path(), ""), &mut output).unwrap());
    assert!(output.0.contains("No registration"), "{}", output.0);
}

#[test]
fn registrations_that_cannot_be_listed_are_a_failure() {
    let data = TempDir::new().unwrap();
    fs::write(data.path().join("registrations"), "not a directory").unwrap();
    let mut output = Output::default();
    let failed = list(&config(data.path(), ""), &mut output);
    assert!(matches!(failed, Err(ListError::Store(_))), "{failed:?}");
    assert_eq!(output.0, "");
}

#[test]
fn the_cells_of_a_column_start_at_the_same_place() {
    let row = |cells: &[&str]| cells.iter().map(|cell| (*cell).to_owned()).collect();
    let rows = [
        row(&["a", "long address", "auto"]),
        row(&["ığüş", "x", "host"]),
        row(&["b", "error: a reason that is longer than any address"]),
    ];
    assert_eq!(
        columns(&rows),
        "a     long address  auto\n\
         ığüş  x             host\n\
         b     error: a reason that is longer than any address\n"
    );
}
