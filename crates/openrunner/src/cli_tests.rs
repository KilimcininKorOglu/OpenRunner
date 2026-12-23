use std::ffi::OsString;

use super::*;

fn line(words: &[&str]) -> CommandLine {
    parse(words.iter().map(OsString::from)).unwrap()
}

fn owned(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_owned()).collect()
}

fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

#[test]
fn words_before_the_first_option_are_commands() {
    // A word after an option value is no command.
    let parsed = line(&["cmd1", "cmd2", "--arg1", "arg1val", "badcmd"]);
    assert_eq!(parsed.commands, owned(&["cmd1", "cmd2"]));
    assert_eq!(parsed.command(), Some("cmd1"));
    assert_eq!(parsed.args, pairs(&[("arg1", "arg1val")]));
}

#[test]
fn an_option_with_a_value_is_an_argument() {
    // `--name value` pairs become arguments.
    let parsed = line(&["cmd1", "--arg1", "arg1val", "--arg2", "arg2val"]);
    assert_eq!(
        parsed.args,
        pairs(&[("arg1", "arg1val"), ("arg2", "arg2val")])
    );
    assert_eq!(parsed.flags, Vec::<String>::new());
}

#[test]
fn an_option_without_a_value_is_a_flag() {
    // An option without a value becomes a flag.
    let parsed = line(&["cmd1", "--flag1", "--arg1", "arg1val", "--flag2"]);
    assert_eq!(parsed.flags, owned(&["flag1", "flag2"]));
    assert_eq!(parsed.args, pairs(&[("arg1", "arg1val")]));
}

#[test]
fn the_first_value_of_an_argument_wins_without_regard_to_case() {
    // A repeated argument name, compared without case, keeps the first
    // value; the repeated name then ends as a flag.
    let parsed = line(&["configure", "--url", "first", "--URL", "second"]);
    assert_eq!(parsed.args, pairs(&[("url", "first")]));
    assert!(parsed.has_flag("url"));
}

#[test]
fn a_word_with_one_dash_is_ignored() {
    let parsed = line(&["configure", "--url", "-x", "--", "value", "-"]);
    assert_eq!(parsed.args, pairs(&[("url", "value")]));
    assert_eq!(parsed.flags, Vec::<String>::new());
}

#[test]
fn a_slash_question_mark_asks_for_help() {
    let parsed = line(&["/?"]);
    assert!(parsed.has_flag("HELP"));
    assert_eq!(parsed.commands, Vec::<String>::new());
}

#[test]
fn a_word_that_is_not_text_is_refused() {
    use std::os::unix::ffi::OsStringExt;
    let words = vec![
        OsString::from("configure"),
        OsString::from("--name"),
        OsString::from_vec(vec![0x66, 0xff]),
    ];
    let error = parse(words).unwrap_err();
    assert_eq!(error.position, 3);
    assert_eq!(
        error.to_string(),
        "command-line input argument 3 is not UTF-8 text"
    );
}

#[test]
fn an_unknown_command_is_reported() {
    // An unknown command is reported.
    assert_eq!(line(&["badcommand"]).unknown(), owned(&["badcommand"]));
    assert_eq!(
        line(&["configure", "badcommand"]).unknown(),
        owned(&["badcommand"])
    );
}

#[test]
fn configure_takes_the_options_of_config_sh() {
    // The options of configure, compared without case, and the generic flags.
    let parsed = line(&[
        "Configure",
        "--disableupdate",
        "--ephemeral",
        "--generateserviceconfig",
        "--replace",
        "--runasservice",
        "--UNATTENDED",
        "--no-default-labels",
        "--help",
        "--version",
        "--auth",
        "a",
        "--labels",
        "b",
        "--monitorsocketaddress",
        "c",
        "--name",
        "d",
        "--pat",
        "e",
        "--runnergroup",
        "f",
        "--token",
        "g",
        "--url",
        "h",
        "--username",
        "i",
        "--windowslogonaccount",
        "j",
        "--windowslogonpassword",
        "k",
        "--work",
        "l",
        "--registration",
        "m",
    ]);
    assert_eq!(parsed.unknown(), Vec::<String>::new());
}

#[test]
fn configure_reports_options_it_does_not_take() {
    // jitconfig and startuptype belong to run, local to remove.
    let parsed = line(&[
        "configure",
        "--jitconfig",
        "x",
        "--startuptype",
        "y",
        "--local",
        "--once",
    ]);
    assert_eq!(
        parsed.unknown(),
        owned(&["local", "once", "jitconfig", "startuptype"])
    );
    // A generic flag given a value is an argument, which no command takes.
    assert_eq!(
        line(&["configure", "--help", "x"]).unknown(),
        owned(&["help"])
    );
}

#[test]
fn remove_takes_token_pat_local_and_the_registration() {
    // The options of remove, plus the OpenRunner directory name.
    let parsed = line(&[
        "REMOVE",
        "--local",
        "--help",
        "--token",
        "a",
        "--pat",
        "b",
        "--registration",
        "c",
    ]);
    assert_eq!(parsed.unknown(), Vec::<String>::new());
    assert!(parsed.has_command("remove"));
    let parsed = line(&["remove", "--url", "x", "--unattended"]);
    assert_eq!(parsed.unknown(), owned(&["unattended", "url"]));
    assert_eq!(
        unknown_message(&parsed, &parsed.unknown()),
        "Unrecognized command-line input arguments for command remove: 'unattended, url'. For usage refer to: openrunner --help"
    );
}

#[test]
fn each_command_reports_the_options_it_does_not_take() {
    // Every command is checked in the given order, flags before arguments;
    // configure is named first.
    let parsed = line(&["remove", "configure", "--local", "--url", "x"]);
    assert_eq!(parsed.unknown(), owned(&["url", "local"]));
    assert_eq!(parsed.command_name(), Some("configure"));
}

#[test]
fn the_unknown_input_message_names_the_help_command() {
    // The lines for unknown input, with the OpenRunner help command.
    let parsed = line(&["configure", "--jitconfig", "x", "--local"]);
    let unknown = parsed.unknown();
    assert_eq!(
        unknown_message(&parsed, &unknown),
        "Unrecognized command-line input arguments for command configure: 'local, jitconfig'. For usage refer to: openrunner --help"
    );
    let parsed = line(&["badcommand"]);
    assert_eq!(
        unknown_message(&parsed, &parsed.unknown()),
        "This command does not recognize the command-line input arguments: 'badcommand'. For usage refer to: openrunner --help"
    );
}

#[test]
fn reload_is_a_command_without_options() {
    let parsed = line(&["Reload", "--force"]);
    assert_eq!(parsed.command_name(), Some("reload"));
    assert_eq!(parsed.unknown(), owned(&["force"]));
}

/// A value may be a word that names a command.
#[test]
fn the_words_after_set_are_values_and_no_commands() {
    let parsed = line(&["Set", "label", " run ", "--registration", "remove"]);
    assert_eq!(parsed.commands, owned(&["Set"]));
    assert_eq!(parsed.values, owned(&["label", " run "]));
    assert_eq!(parsed.command_name(), Some("set"));
    assert_eq!(parsed.arg("registration"), Some("remove"));
    assert_eq!(parsed.unknown(), Vec::<String>::new());
    let parsed = line(&["set", "history_max_days", "-1", "--force"]);
    assert_eq!(parsed.values, owned(&["history_max_days", "-1"]));
    assert_eq!(parsed.unknown(), owned(&["force"]));
}

#[test]
fn update_accepts_its_options_and_rejects_others() {
    let parsed = line(&[
        "UPDATE",
        "--check",
        "--force",
        "--version",
        "0.2.0",
        "--bin-link",
        "/usr/local/bin/openrunner",
    ]);
    assert!(parsed.has_command("update"));
    assert_eq!(parsed.unknown(), Vec::<String>::new());

    let bad = line(&["update", "--url", "https://example.test", "--local"]);
    assert_eq!(bad.unknown(), owned(&["local", "url"]));
}
