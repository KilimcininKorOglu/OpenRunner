//! The text of a script step: its shell, its script file, the lines that
//! describe it and the argument text of its run in the job container.
//!
//! Shell names compare without ASCII case: every name here is ASCII, and no
//! other character upper-cases to an ASCII letter in that comparison.

use std::borrow::Cow;

use crate::containers::escape;

/// The arguments a known shell gets; `{0}` stands for the script path.
const ARGUMENTS: [(&str, &str); 6] = [
    ("cmd", "/D /E:ON /V:OFF /S /C \"CALL \"{0}\"\""),
    ("pwsh", "-command \". '{0}'\""),
    ("powershell", "-command \". '{0}'\""),
    ("bash", "--noprofile --norc -e -o pipefail {0}"),
    ("sh", "-e {0}"),
    ("python", "{0}"),
];

/// The extension of the script file of a known shell.
const EXTENSIONS: [(&str, &str); 6] = [
    ("cmd", ".cmd"),
    ("pwsh", ".ps1"),
    ("powershell", ".ps1"),
    ("bash", ".sh"),
    ("sh", ".sh"),
    ("python", ".py"),
];

/// The command of the default shell.
pub const DEFAULT_COMMAND: &str = "sh";

/// The argument text that prints the path of `bash` in the job container,
/// after `exec` and the container id.
pub const BASH_LOOKUP: &str = "sh -c \"command -v bash\"";

/// Why a script step cannot run.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ScriptError {
    /// The argument format has no `{0}`.
    #[error(
        "Invalid shell option. Shell must be a valid built-in (bash, sh, cmd, powershell, pwsh) or a format string containing '{{0}}'"
    )]
    Shell,
    /// The argument format holds a format item other than `{0}`, `{{` and
    /// `}}`.
    #[error("The shell format '{0}' holds a format item other than {{0}}, {{{{ and }}}}.")]
    Format(String),
}

/// The shell of a step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shell {
    /// The shell's name: [`DEFAULT_COMMAND`], or the first word of the
    /// shell option. It picks the file extension and the fix-up of the
    /// script.
    pub command: String,
    /// What runs in the job container: the command, or for the default
    /// shell the path of `bash` that was found.
    pub program: String,
    /// The argument format; `{0}` stands for the script path.
    pub format: String,
}

impl Shell {
    /// The default shell: `program` with the arguments of `sh`.
    #[must_use]
    pub fn default_with(program: &str) -> Self {
        Self {
            command: DEFAULT_COMMAND.to_owned(),
            program: program.to_owned(),
            format: arguments_format(DEFAULT_COMMAND).to_owned(),
        }
    }

    /// The shell of a shell option: the text before the first space is the
    /// command; the rest without its leading white space is the format, or
    /// the command's known format when that is empty.
    #[must_use]
    pub fn from_option(option: &str) -> Self {
        let (command, rest) = option.split_once(' ').unwrap_or((option, ""));
        let format = match rest.trim_start() {
            "" => arguments_format(command),
            given => given,
        };
        Self {
            command: command.to_owned(),
            program: command.to_owned(),
            format: format.to_owned(),
        }
    }

    /// The `shell:` line of the step's details.
    #[must_use]
    pub fn line(&self) -> String {
        format!("shell: {} {}", self.program, self.format)
    }

    /// The arguments of the run: the format with `script` for `{0}`.
    ///
    /// # Errors
    ///
    /// [`ScriptError::Shell`] when the format has no `{0}`, and
    /// [`ScriptError::Format`] when it holds another format item.
    pub fn arguments(&self, script: &str) -> Result<String, ScriptError> {
        if !self.format.contains("{0}") {
            return Err(ScriptError::Shell);
        }
        format_with(&self.format, script).ok_or_else(|| ScriptError::Format(self.format.clone()))
    }

    /// The extension of the script file.
    #[must_use]
    pub fn extension(&self) -> &'static str {
        known(&EXTENSIONS, &self.command)
    }

    /// The script as it is written to its file.
    #[must_use]
    pub fn fix_up(&self, contents: &str) -> String {
        match self.command.as_str() {
            "cmd" => format!("@echo off\n{contents}"),
            "powershell" | "pwsh" => format!(
                "$ErrorActionPreference = 'stop'\n{contents}\nif ((Test-Path -LiteralPath variable:\\LASTEXITCODE)) {{ exit $LASTEXITCODE }}"
            ),
            _ => contents.to_owned(),
        }
    }
}

/// The known argument format of `command`, or an empty text.
#[must_use]
pub fn arguments_format(command: &str) -> &'static str {
    known(&ARGUMENTS, command)
}

fn known(table: &[(&str, &'static str)], name: &str) -> &'static str {
    table
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map_or("", |(_, value)| value)
}

/// `format` with `value` for each `{0}`, `{` for `{{` and `}` for `}}`;
/// none when it holds anything else in braces.
fn format_with(format: &str, value: &str) -> Option<String> {
    let mut out = String::with_capacity(format.len() + value.len());
    let mut rest = format;
    while let Some(at) = rest.find(['{', '}']) {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let (text, length) = if tail.starts_with("{{") {
            ("{", 2)
        } else if tail.starts_with("}}") {
            ("}", 2)
        } else if tail.starts_with("{0}") {
            (value, 3)
        } else {
            return None;
        };
        out.push_str(text);
        rest = &tail[length..];
    }
    out.push_str(rest);
    Some(out)
}

/// The first lines of the step's details: the group line with the first
/// line of the script, then each line of the script in bright cyan.
#[must_use]
pub fn script_lines(script: &str) -> Vec<String> {
    let first = script.trim_start_matches([' ', '\t', '\r', '\n']);
    let first = first.split(['\r', '\n']).next().unwrap_or_default();
    let mut lines = vec![format!("##[group]Run {first}")];
    let joined = script.replace("\r\n", "\n");
    lines.extend(
        joined
            .trim_end_matches('\n')
            .split('\n')
            .map(|line| format!("\u{1b}[36;1m{line}\u{1b}[0m")),
    );
    lines
}

/// The `env:` lines of the step's details: none without variables.
#[must_use]
pub fn env_lines(env: &[(String, String)]) -> Vec<String> {
    if env.is_empty() {
        return Vec::new();
    }
    let mut lines = vec!["env:".to_owned()];
    lines.extend(env.iter().map(|(key, value)| format!("  {key}: {value}")));
    lines
}

/// The path of the script file in the argument text: double quotes gain a
/// backslash.
#[must_use]
pub fn quoted_path(path: &str) -> String {
    path.replace('"', "\\\"")
}

/// What `docker exec` runs a script step with.
pub struct Exec<'a> {
    /// The working directory in the container.
    pub workdir: &'a str,
    /// The names of the variables the step gets, in order; their values
    /// come from the environment of the docker process.
    pub names: &'a [&'a str],
    pub container: &'a str,
    pub program: &'a str,
    pub arguments: &'a str,
}

impl Exec<'_> {
    /// The argument text: `exec -i --workdir {workdir}`, `-e` with each
    /// quoted name (an empty name adds an empty part), the container, the
    /// program and its arguments, joined by spaces.
    #[must_use]
    pub fn text(&self) -> String {
        let mut parts = vec![
            "exec".to_owned(),
            "-i".to_owned(),
            format!("--workdir {}", self.workdir),
        ];
        parts.extend(self.names.iter().map(|name| {
            if name.is_empty() {
                String::new()
            } else {
                format!("-e {}", escape(name))
            }
        }));
        parts.extend([self.container, self.program, self.arguments].map(str::to_owned));
        parts.join(" ")
    }
}

/// An output line of the step as it is written: the markers of an action's
/// start and end gain a backslash so the line cannot open or close one.
#[must_use]
pub fn output_line(line: &str) -> Cow<'_, str> {
    if line.contains("##[start-action") || line.contains("##[end-action") {
        Cow::Owned(
            line.replace("##[start-action", "##[\\start-action")
                .replace("##[end-action", "##[\\end-action"),
        )
    } else {
        Cow::Borrowed(line)
    }
}

/// The path of `bash` that [`BASH_LOOKUP`] printed: on exit code 0, its
/// first line that is not empty, when that is absolute and holds no space,
/// tab or double quote.
#[must_use]
pub fn found_bash(code: i32, lines: &[String]) -> Option<&str> {
    if code != 0 {
        return None;
    }
    let first = lines.iter().find(|line| !line.is_empty())?;
    let plain = !first.contains([' ', '\t', '"']);
    (first.starts_with('/') && plain).then_some(first.as_str())
}

#[cfg(test)]
#[path = "script_tests.rs"]
mod tests;
