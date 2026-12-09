use std::collections::VecDeque;

use super::*;

/// A terminal that answers from a script; the end of the script is the end
/// of input.
#[derive(Default)]
struct Script {
    input: VecDeque<String>,
    output: String,
    errors: Vec<String>,
    line_reads: usize,
    secret_reads: usize,
}

impl Terminal for Script {
    fn write(&mut self, text: &str) -> io::Result<()> {
        self.output.push_str(text);
        Ok(())
    }

    fn write_error(&mut self, line: &str) -> io::Result<()> {
        self.errors.push(line.to_owned());
        Ok(())
    }

    fn read_line(&mut self) -> io::Result<Option<String>> {
        self.line_reads += 1;
        Ok(self.input.pop_front())
    }

    fn read_secret(&mut self) -> io::Result<Option<String>> {
        self.secret_reads += 1;
        Ok(self.input.pop_front())
    }
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

fn settings(
    args: &[(&str, &str)],
    flags: &[&str],
    env: &[(&str, &str)],
    input: &[&str],
) -> CommandSettings<Script> {
    let script = Script {
        input: input.iter().map(|line| (*line).to_owned()).collect(),
        ..Script::default()
    };
    let flags = flags.iter().map(|flag| (*flag).to_owned());
    CommandSettings::new(pairs(args), flags, pairs(env), script)
}

const URL: &str = "https://github.com/example-owner/example-repo";

#[test]
fn a_command_line_value_is_used_without_a_prompt() {
    let mut command = settings(&[("url", URL)], &[], &[], &[]);
    assert_eq!(command.get_url().unwrap(), URL);
    assert_eq!(command.terminal.output, "");
    assert_eq!(command.terminal.line_reads, 0);
}

#[test]
fn a_given_value_is_used_once_and_then_prompted() {
    // CommandSettings.cs:404-408: a retry asks instead of reusing the value.
    let mut command = settings(&[("name", "first")], &[], &[], &["second"]);
    assert_eq!(command.get_runner_name("host").unwrap(), "first");
    assert_eq!(command.get_runner_name("host").unwrap(), "second");
    assert_eq!(
        command.terminal.output,
        "Enter the name of runner: [press Enter for host] "
    );
}

#[test]
fn an_invalid_given_value_is_dropped_and_prompted() {
    let mut command = settings(&[("url", "github.com/o/r")], &[], &[], &[URL]);
    assert_eq!(command.get_url().unwrap(), URL);
    assert_eq!(
        command.terminal.output,
        "What is the URL of your repository? "
    );
}

#[test]
fn input_variables_give_values_and_the_command_line_wins() {
    let env = [
        (
            "actions_runner_input_Url",
            "  https://github.com/example-org  ",
        ),
        ("ACTIONS_RUNNER_INPUT_NAME", "from-env"),
        ("ACTIONS_RUNNER_INPUT_WORK", "   "),
        ("RUNNER_INPUT_LABELS", "ignored"),
    ];
    let mut command = settings(&[("name", "from-args")], &[], &env, &["", "", ""]);
    assert_eq!(command.get_url().unwrap(), "https://github.com/example-org");
    assert_eq!(command.get_runner_name("host").unwrap(), "from-args");
    // An empty value is not kept, so the prompt default applies.
    assert_eq!(command.get_work().unwrap(), "_work");
    assert_eq!(command.get_labels(&[]).unwrap(), Vec::<String>::new());
}

#[test]
fn the_registration_name_comes_from_the_command_line_or_the_environment() {
    let env = [("ACTIONS_RUNNER_INPUT_REGISTRATION", "from-env")];
    let command = settings(&[("Registration", "from-args")], &[], &env, &[]);
    assert_eq!(command.get_registration().as_deref(), Some("from-args"));
    let command = settings(&[], &[], &env, &[]);
    assert_eq!(command.get_registration().as_deref(), Some("from-env"));
    let command = settings(&[], &[], &[], &[]);
    assert_eq!(command.get_registration(), None);
}

#[test]
fn a_given_value_from_the_environment_is_also_used_once() {
    let env = [("ACTIONS_RUNNER_INPUT_TOKEN", "registration-value-for-tests")];
    let mut command = settings(&[], &[], &env, &["typed-value-for-tests"]);
    assert_eq!(
        command.get_runner_register_token().unwrap(),
        "registration-value-for-tests"
    );
    assert_eq!(
        command.get_runner_register_token().unwrap(),
        "typed-value-for-tests"
    );
}

#[test]
fn flags_come_from_the_command_line_or_a_true_input_variable() {
    // TestFlag: bool.TryParse of the value, which accepts true in any case.
    let env = [
        ("ACTIONS_RUNNER_INPUT_REPLACE", "True"),
        ("ACTIONS_RUNNER_INPUT_EPHEMERAL", "yes"),
        ("ACTIONS_RUNNER_INPUT_DISABLEUPDATE", "1"),
    ];
    let command = settings(&[], &["Unattended", "no-default-labels"], &env, &[]);
    assert!(command.replace_given());
    assert!(!command.ephemeral());
    assert!(!command.disable_update());
    assert!(command.unattended());
    assert!(command.no_default_labels());
}

#[test]
fn unattended_falls_back_to_the_default_or_fails() {
    let mut command = settings(&[], &["unattended"], &[], &[]);
    let error = command.get_url().unwrap_err();
    assert_eq!(
        error.to_string(),
        "Invalid configuration provided for url. Terminating unattended configuration."
    );
    assert!(matches!(
        command.get_runner_register_token(),
        Err(PromptError::Unattended("token"))
    ));
    assert_eq!(command.get_runner_name("host").unwrap(), "host");
    assert_eq!(command.get_runner_group_name(None).unwrap(), "default");
    assert_eq!(command.get_work().unwrap(), "_work");
    assert_eq!(command.get_labels(&[]).unwrap(), Vec::<String>::new());
    assert!(!command.get_replace().unwrap());
    assert_eq!(command.terminal.output, "");
    assert_eq!(command.terminal.line_reads, 0);
}

#[test]
fn unattended_invalid_labels_become_no_labels() {
    // The invalid value is dropped and the optional prompt answers empty.
    let long = "x".repeat(257);
    let mut command = settings(&[("labels", &long)], &["unattended"], &[], &[]);
    assert_eq!(command.get_labels(&[]).unwrap(), Vec::<String>::new());
}

#[test]
fn an_empty_answer_takes_the_default() {
    let mut command = settings(&[], &[], &[], &[" "]);
    assert_eq!(
        command.get_runner_group_name(Some("Default")).unwrap(),
        "Default"
    );
    assert_eq!(
        command.terminal.output,
        "Enter the name of the runner group to add this runner to: [press Enter for Default] "
    );
}

#[test]
fn an_empty_answer_without_a_default_asks_again() {
    let mut command = settings(&[], &[], &[], &["", URL]);
    assert_eq!(command.get_url().unwrap(), URL);
    let prompt = "What is the URL of your repository? ";
    assert_eq!(command.terminal.output, prompt.repeat(2));
}

#[test]
fn an_invalid_answer_is_reported_and_asked_again() {
    let mut command = settings(&[], &[], &[], &["ftp://example.com/x", URL]);
    assert_eq!(command.get_url().unwrap(), URL);
    let prompt = "What is the URL of your repository? ";
    assert_eq!(
        command.terminal.output,
        format!("{prompt}Entered value is invalid\n{prompt}")
    );
}

#[test]
fn answers_are_trimmed() {
    let mut command = settings(&[], &[], &[], &["  runner-a \t"]);
    assert_eq!(command.get_runner_name("host").unwrap(), "runner-a");
}

#[test]
fn the_end_of_input_stops_every_prompt() {
    let mut command = settings(&[], &[], &[], &[]);
    assert!(matches!(
        command.get_url(),
        Err(PromptError::EndOfInput("url"))
    ));
    // A default does not answer for a closed input: a loop that asks again
    // would take it forever.
    assert!(matches!(
        command.get_work(),
        Err(PromptError::EndOfInput("work"))
    ));
    assert!(matches!(
        command.get_replace(),
        Err(PromptError::EndOfInput("replace"))
    ));
}

#[test]
fn secret_arguments_are_read_without_echo() {
    let mut command = settings(&[], &[], &[], &["typed-value-for-tests", URL]);
    command.get_runner_register_token().unwrap();
    assert_eq!(
        (command.terminal.secret_reads, command.terminal.line_reads),
        (1, 0)
    );
    command.get_url().unwrap();
    assert_eq!(
        (command.terminal.secret_reads, command.terminal.line_reads),
        (1, 1)
    );
}

#[test]
fn the_pat_is_never_prompted_and_never_used_up() {
    let command = settings(&[("pat", "pat-value-for-tests")], &[], &[], &[]);
    assert_eq!(command.get_pat().as_deref(), Some("pat-value-for-tests"));
    assert_eq!(command.get_pat().as_deref(), Some("pat-value-for-tests"));
    let empty = settings(&[("pat", "")], &[], &[], &[]);
    assert_eq!(empty.get_pat(), None);
    assert_eq!(command.terminal.output, "");
}

#[test]
fn replace_asks_yes_or_no_with_no_as_the_default() {
    let mut command = settings(&[], &[], &[], &["maybe", "y", "TRUE", "n", ""]);
    assert!(command.get_replace().unwrap());
    assert!(command.get_replace().unwrap());
    assert!(!command.get_replace().unwrap());
    assert!(!command.get_replace().unwrap());
    let prompt = "Would you like to replace the existing runner? (Y/N) [press Enter for N] ";
    assert_eq!(
        command.terminal.output,
        format!("{prompt}Entered value is invalid\n{}", prompt.repeat(4))
    );
}

#[test]
fn the_replace_flag_answers_without_a_prompt() {
    let mut command = settings(&[], &["replace"], &[], &[]);
    assert!(command.get_replace().unwrap());
    assert_eq!(command.terminal.output, "");
}

#[test]
fn labels_drop_empty_and_repeated_names_without_regard_to_case() {
    let mut command = settings(&[("labels", "gpu,,GPU,Ä,ä,big gpu")], &[], &[], &[]);
    assert_eq!(command.get_labels(&[]).unwrap(), ["gpu", "Ä", "big gpu"]);
}

/// `StringComparer.OrdinalIgnoreCase` on the runner's .NET leaves `ı` and
/// `ſ` unmapped and has no upper case for `ƛ` (Unicode 15), so each of
/// these labels stays apart from the one it resembles.
#[test]
fn labels_differ_where_the_runner_has_no_upper_case() {
    let mut command = settings(
        &[("labels", "I,\u{131},S,\u{17f},\u{a7dc},\u{19b}")],
        &[],
        &[],
        &[],
    );
    assert_eq!(
        command.get_labels(&[]).unwrap(),
        ["I", "\u{131}", "S", "\u{17f}", "\u{a7dc}", "\u{19b}"]
    );
}

#[test]
fn the_labels_prompt_lists_the_system_labels_and_can_be_skipped() {
    let mut command = settings(&[], &[], &[], &[""]);
    let labels = command
        .get_labels(&["self-hosted", "Linux", "X64"])
        .unwrap();
    assert_eq!(labels, Vec::<String>::new());
    assert_eq!(
        command.terminal.output,
        "This runner will have the following labels: 'self-hosted', 'Linux', 'X64' \nEnter any additional labels (ex. label-1,label-2): [press Enter to skip] "
    );
}

#[test]
fn a_label_may_hold_at_most_256_utf16_code_units() {
    // String.Length counts UTF-16 code units: each emoji counts two.
    assert!(are_labels(&"x".repeat(256)));
    assert!(!are_labels(&"x".repeat(257)));
    assert!(are_labels(&"\u{1f680}".repeat(128)));
    assert!(!are_labels(&"\u{1f680}".repeat(129)));
    assert!(!are_labels(&format!("ok,{}", "x".repeat(257))));
}

#[test]
fn the_server_url_must_be_absolute_http_or_https() {
    assert!(is_server_url("https://github.com/o/r"));
    assert!(is_server_url("http://github.example.com/o"));
    for bad in ["github.com/o/r", "ftp://github.com/o", "", "/o/r"] {
        assert!(!is_server_url(bad), "{bad}");
    }
}

#[test]
fn messages_have_the_terminal_shapes() {
    let mut command = settings(&[], &[], &[], &[]);
    command.write_section("Authentication").unwrap();
    command.write_success("Connected to GitHub").unwrap();
    command.write_line("").unwrap();
    command.write_error("Failed to connect.").unwrap();
    assert_eq!(
        command.terminal.output,
        "\n# Authentication\n\n\u{221a} Connected to GitHub\n\n"
    );
    assert_eq!(command.terminal.errors, ["Failed to connect."]);
}
