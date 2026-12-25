use super::*;

// Expected values come from the shell tables, the script fix-up and the
// shell option split of the script step, the detail lines it writes, the
// argument text of its run in the job container, and the output escape.

#[test]
fn the_known_shells_have_their_argument_formats_and_extensions() {
    let cases = [
        ("cmd", "/D /E:ON /V:OFF /S /C \"CALL \"{0}\"\"", ".cmd"),
        ("pwsh", "-command \". '{0}'\"", ".ps1"),
        ("powershell", "-command \". '{0}'\"", ".ps1"),
        ("bash", "--noprofile --norc -e -o pipefail {0}", ".sh"),
        ("sh", "-e {0}", ".sh"),
        ("python", "{0}", ".py"),
        ("BASH", "--noprofile --norc -e -o pipefail {0}", ".sh"),
        ("Python", "{0}", ".py"),
        ("perl", "", ""),
        ("", "", ""),
    ];
    for (command, format, extension) in cases {
        assert_eq!(arguments_format(command), format, "{command}");
        assert_eq!(
            Shell::from_option(command).extension(),
            extension,
            "{command}"
        );
    }
}

#[test]
fn a_shell_option_splits_at_its_first_space() {
    let cases = [
        ("bash", "bash", "--noprofile --norc -e -o pipefail {0}"),
        ("bash ", "bash", "--noprofile --norc -e -o pipefail {0}"),
        ("bash -e {0}", "bash", "-e {0}"),
        ("bash   \t{0}", "bash", "{0}"),
        ("python3 -u {0}", "python3", "-u {0}"),
        ("perl", "perl", ""),
        (" bash", "", "bash"),
        ("pwsh -c a  b", "pwsh", "-c a  b"),
    ];
    for (option, command, format) in cases {
        let shell = Shell::from_option(option);
        assert_eq!(shell.command, command, "{option}");
        assert_eq!(shell.program, command, "{option}");
        assert_eq!(shell.format, format, "{option}");
    }
}

#[test]
fn the_default_shell_is_sh_with_the_program_it_runs() {
    let found = Shell::default_with("sh", "/opt/tools/bash");
    assert_eq!(found.command, "sh");
    assert_eq!(found.line(), "shell: /opt/tools/bash -e {0}");
    assert_eq!(found.extension(), ".sh");
    let plain = Shell::default_with("sh", "sh");
    assert_eq!(
        (plain.program.as_str(), plain.format.as_str()),
        ("sh", "-e {0}")
    );
    let power = Shell::default_with("powershell", "C:\\ps\\powershell.exe");
    assert_eq!(
        power.line(),
        "shell: C:\\ps\\powershell.exe -command \". '{0}'\""
    );
    assert_eq!(power.extension(), ".ps1");
}

#[test]
fn with_crlf_every_line_of_the_script_file_ends_that_way() {
    let cases = [
        ("cmd", "@echo off\r\na\r\nb\r\n\r\nc\rd"),
        (
            "pwsh",
            "$ErrorActionPreference = 'stop'\r\na\r\nb\r\n\r\nc\rd\r\nif ((Test-Path -LiteralPath variable:\\LASTEXITCODE)) { exit $LASTEXITCODE }",
        ),
        ("bash", "a\r\nb\r\n\r\nc\rd"),
    ];
    for (option, expected) in cases {
        let shell = Shell::from_option(option);
        assert_eq!(shell.fix_up("a\nb\r\n\nc\rd", "\r\n"), expected, "{option}");
    }
    let own = "a\nb\r\nc";
    assert_eq!(Shell::from_option("bash").fix_up(own, "\n"), own);
}

#[test]
fn the_shell_line_keeps_the_space_before_an_empty_format() {
    assert_eq!(Shell::from_option("perl").line(), "shell: perl ");
    assert_eq!(
        Shell::from_option("bash").line(),
        "shell: bash --noprofile --norc -e -o pipefail {0}"
    );
}

#[test]
fn a_format_without_0_is_refused_with_the_shell_message() {
    for option in ["perl", "bash -e", "bash {1}", "bash { 0}"] {
        let error = Shell::from_option(option).arguments("/x.sh");
        assert_eq!(error, Err(ScriptError::Shell), "{option}");
    }
    assert_eq!(
        ScriptError::Shell.to_string(),
        "Invalid shell option. Shell must be a valid built-in (bash, sh, cmd, powershell, pwsh) or a format string containing '{0}'"
    );
}

#[test]
fn the_format_puts_the_path_for_each_0_and_one_brace_for_two() {
    let cases = [
        ("sh", "-e /w/a.sh"),
        ("bash -c \"{0}\" {0}", "-c \"/w/a.sh\" /w/a.sh"),
        ("bash -c '{{ {0}; }}'", "-c '{ /w/a.sh; }'"),
        ("bash {{0}}", "{0}"),
        ("bash {0,10} {0}", "   /w/a.sh /w/a.sh"),
        ("bash {0:x} {0}", "/w/a.sh /w/a.sh"),
        ("cmd", "/D /E:ON /V:OFF /S /C \"CALL \"/w/a.sh\"\""),
    ];
    for (option, arguments) in cases {
        let shell = Shell::from_option(option);
        assert_eq!(
            shell.arguments("/w/a.sh").as_deref(),
            Ok(arguments),
            "{option}"
        );
    }
}

#[test]
fn a_format_with_missing_index_or_invalid_braces_gives_the_format_error() {
    let cases = [
        (
            "{1} {0}",
            "Index (zero based) must be greater than or equal to zero and less than the size of the argument list.",
        ),
        (
            "{0} }",
            "Input string was not in a correct format. Failure to parse near offset 5. Format item ends prematurely.",
        ),
        (
            "{0} {",
            "Input string was not in a correct format. Failure to parse near offset 5. Format item ends prematurely.",
        ),
        (
            "{0}{",
            "Input string was not in a correct format. Failure to parse near offset 4. Format item ends prematurely.",
        ),
    ];
    for (format, message) in cases {
        let shell = Shell::from_option(&format!("bash {format}"));
        assert_eq!(
            shell.arguments("/w/a.sh"),
            Err(ScriptError::Format(message.to_owned())),
            "{format}"
        );
    }
}

#[test]
fn the_fix_up_wraps_cmd_and_powershell_scripts_by_exact_name() {
    let pwsh = "$ErrorActionPreference = 'stop'\necho a\nif ((Test-Path -LiteralPath variable:\\LASTEXITCODE)) { exit $LASTEXITCODE }";
    assert_eq!(
        Shell::from_option("cmd").fix_up("echo a", "\n"),
        "@echo off\necho a"
    );
    for option in ["pwsh", "powershell"] {
        assert_eq!(Shell::from_option(option).fix_up("echo a", "\n"), pwsh);
    }
    for other in ["PWSH", "Cmd", "bash", "sh"] {
        assert_eq!(
            Shell::from_option(other).fix_up("echo a", "\n"),
            "echo a",
            "{other}"
        );
    }
}

#[test]
fn the_details_start_with_the_first_script_line_then_each_line_in_cyan() {
    let lines = script_lines("  \n\techo a\r\necho b\n\n");
    assert_eq!(
        lines,
        [
            "##[group]Run echo a",
            "\u{1b}[36;1m  \u{1b}[0m",
            "\u{1b}[36;1m\techo a\u{1b}[0m",
            "\u{1b}[36;1mecho b\u{1b}[0m",
        ]
    );
}

#[test]
fn a_lone_carriage_return_ends_the_first_line_but_not_a_cyan_line() {
    assert_eq!(
        script_lines("a\rb"),
        ["##[group]Run a", "\u{1b}[36;1ma\rb\u{1b}[0m"]
    );
}

#[test]
fn an_empty_script_gives_an_empty_run_line_and_one_empty_cyan_line() {
    assert_eq!(script_lines(""), ["##[group]Run ", "\u{1b}[36;1m\u{1b}[0m"]);
}

#[test]
fn the_env_lines_list_each_pair_once_and_none_without_pairs() {
    assert_eq!(env_lines(&[]), Vec::<String>::new());
    let env = [
        ("A".to_owned(), "1".to_owned()),
        ("B".to_owned(), "x\ny".to_owned()),
    ];
    assert_eq!(env_lines(&env), ["env:", "  A: 1", "  B: x\ny"]);
}

#[test]
fn the_exec_text_names_each_variable_and_leaves_the_workdir_unquoted() {
    let exec = Exec {
        workdir: "/__w/repo/my dir",
        names: &["A", "", "B\"C", "D\\"],
        prepend_path: None,
        container: "cid",
        program: "sh",
        arguments: "-e /__w/_temp/x.sh",
    };
    assert_eq!(
        exec.text(),
        "exec -i --workdir /__w/repo/my dir -e \"A\"  -e \"B\\\"C\" -e \"D\\\\\" cid sh -e /__w/_temp/x.sh"
    );

    let with_path = Exec {
        workdir: "/__w/repo",
        names: &["A"],
        prepend_path: Some("/opt/bin:/usr/bin"),
        container: "cid",
        program: "sh",
        arguments: "-e /__w/_temp/x.sh",
    };
    assert_eq!(
        with_path.text(),
        "exec -i --workdir /__w/repo -e \"A\" -e PATH=\"/opt/bin:/usr/bin\" cid sh -e /__w/_temp/x.sh"
    );
}

#[test]
fn a_double_quote_in_the_script_path_gains_a_backslash() {
    assert_eq!(quoted_path("/w/a\"b.sh"), "/w/a\\\"b.sh");
    assert_eq!(quoted_path("/w/a.sh"), "/w/a.sh");
}

#[test]
fn the_action_markers_in_output_gain_a_backslash() {
    assert_eq!(
        output_line("a ##[start-action b ##[end-action c ##[start-action"),
        "a ##[\\start-action b ##[\\end-action c ##[\\start-action"
    );
    assert_eq!(output_line("##[group]x"), "##[group]x");
    assert_eq!(output_line(""), "");
}

#[test]
fn bash_is_found_only_as_one_absolute_plain_path_after_exit_0() {
    let lines = |items: &[&str]| items.iter().map(|&s| s.to_owned()).collect::<Vec<_>>();
    assert_eq!(
        found_bash(0, &lines(&["", "/usr/bin/bash", "x"])),
        Some("/usr/bin/bash")
    );
    let refused: [(i32, &[&str]); 7] = [
        (1, &["/usr/bin/bash"]),
        (0, &[]),
        (0, &["", ""]),
        (0, &["bash"]),
        (0, &["/opt/my bash"]),
        (0, &["/opt/my\tbash"]),
        (0, &["/opt/a\"b"]),
    ];
    for (code, items) in refused {
        assert_eq!(found_bash(code, &lines(items)), None, "{code} {items:?}");
    }
}
