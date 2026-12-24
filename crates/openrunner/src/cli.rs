//! The command line: the parser and the option check.
//!
//! Words before the first `--` are commands. After it, `--name value` is an
//! argument and a `--name` that no value follows is a flag; names match
//! without regard to case, the first value of an argument wins, and a word
//! that starts with a single `-` is ignored. An unknown option does not stop
//! the process: it is reported and the command goes on. The words after the
//! command `set` are its values and no commands.

use std::ffi::OsString;

pub const CONFIGURE: &str = "configure";
pub const REMOVE: &str = "remove";
pub const RUN: &str = "run";
pub const UPDATE: &str = "update";
pub const RELOAD: &str = "reload";
pub const LIST: &str = "list";
pub const STATUS: &str = "status";
pub const DOCTOR: &str = "doctor";
pub const SETTINGS: &str = "settings";
pub const SET: &str = "set";
pub const WEB_PASSWORD: &str = "web-password";
pub const MCP_TOKEN: &str = "mcp-token";
/// The two words of the command `app connect`.
pub const APP: &str = "app";
pub const CONNECT: &str = "connect";

/// Flags every command takes; `OpenRunner` has
/// no `--commit` or `--check`.
const GENERIC_OPTIONS: [&str; 2] = ["help", "version"];

/// The flags and arguments of `configure`, and `registration`, the
/// `OpenRunner` directory name. The Windows and service options are taken
/// and not read, so scripts that pass them still run.
const CONFIGURE_OPTIONS: [&str; 20] = [
    "disableupdate",
    "ephemeral",
    "generateServiceConfig",
    "replace",
    "runasservice",
    "unattended",
    "no-default-labels",
    "auth",
    "labels",
    "monitorsocketaddress",
    "name",
    "pat",
    "runnergroup",
    "token",
    "url",
    "username",
    "windowslogonaccount",
    "windowslogonpassword",
    "work",
    "registration",
];

/// The flags and arguments of `remove`, and
/// `registration`.
const REMOVE_OPTIONS: [&str; 4] = ["token", "pat", "local", "registration"];

/// The options of `run` that `OpenRunner` takes.
/// `startuptype` only tunes service detection and is not read; `once` is
/// reported, since `OpenRunner` does not do what it asks.
const RUN_OPTIONS: [&str; 2] = ["jitconfig", "startuptype"];

const UPDATE_OPTIONS: [&str; 4] = ["check", "version", "bin-link", "force"];

/// The option of `set`.
pub const REGISTRATION: &str = "registration";

/// The commands and their options, in the order they are tested.
const COMMANDS: [(&str, &[&str]); 14] = [
    (CONFIGURE, &CONFIGURE_OPTIONS),
    (REMOVE, &REMOVE_OPTIONS),
    (RUN, &RUN_OPTIONS),
    (UPDATE, &UPDATE_OPTIONS),
    (RELOAD, &[]),
    (LIST, &[]),
    (STATUS, &[]),
    (DOCTOR, &[]),
    (SETTINGS, &[]),
    (SET, &[REGISTRATION]),
    (WEB_PASSWORD, &[]),
    (MCP_TOKEN, &[]),
    (APP, &[]),
    (CONNECT, &[]),
];

/// The usage text of the commands `OpenRunner` has.
pub const USAGE: &str = "
Commands:
 openrunner configure     Configures a registration
 openrunner remove        Unconfigures a registration
 openrunner run           Runs every registration
 openrunner update        Updates the openrunner binary from a signed release
 openrunner reload        Makes the running service read its config file again now
 openrunner list          Lists the registrations on this machine
 openrunner status        Shows what the running service does
 openrunner doctor        Looks for what keeps this machine from running jobs
 openrunner settings      Lists the settings of the config file
 openrunner set           Changes a setting in the config file and in the running service
 openrunner web-password  Asks for a password and prints its config line for the web interface
 openrunner mcp-token     Makes a token for MCP clients and prints its config line
 openrunner app connect   Connects this server with a GitHub App of its own in your account

Options:
 --help     Prints the help for each command
 --version  Prints the OpenRunner version

Config Options:
 --unattended           Disable interactive prompts for missing arguments. Defaults will be used for missing options
 --url string           Repository to add the runner to. Required if unattended
 --token string         Registration token. Required if unattended
 --name string          Name of the runner to configure (default: the host name)
 --runnergroup string   Name of the runner group to add this runner to (defaults to the default runner group)
 --labels string        Custom labels that will be added to the runner. This option is mandatory if --no-default-labels is used.
 --no-default-labels    Disables adding the default labels: 'self-hosted,<os>,<architecture>' and the OpenRunner label
 --local                Removes the registration files from your local machine. Used as an option to the remove command
 --work string          Relative runner work directory (default _work)
 --replace              Replace any existing runner with the same name (default false)
 --pat                  GitHub personal access token with repo scope, used instead of --token
 --disableupdate        Disable self-hosted runner automatic update to the latest released version
 --ephemeral            Configure the runner to only take one job and then let the service un-configure the runner after the job finishes (default false)
 --registration string  Name of the registration directory (default: the runner name; for remove, the only registration)

Update Options:
 --check                Check whether a newer release exists without changing files
 --version string       Install a specific release version (for example 0.2.0)
 --bin-link path        Override the symlink path replaced by update
 --force                Install even when the target version matches or precedes the current version

Examples:
 Configure a runner non-interactively:
  openrunner configure --unattended --url <url> --token <token>
 Configure a runner non-interactively, replacing any existing runner with the same name:
  openrunner configure --unattended --url <url> --token <token> --replace [--name <name>]
 Configure a runner non-interactively with three extra labels:
  openrunner configure --unattended --url <url> --token <token> --labels L1,L2,L3
 Change a setting for every registration, or for one of them:
  openrunner set <setting> <value>
  openrunner set <setting> <value> --registration <name>
";

#[derive(Debug, thiserror::Error)]
#[error("command-line input argument {position} is not UTF-8 text")]
pub struct NotText {
    /// Counted from 1, after the program name.
    pub position: usize,
}

/// The parsed command line, in the order given.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CommandLine {
    pub commands: Vec<String>,
    /// The words after the command `set`, as they were given.
    pub values: Vec<String>,
    pub flags: Vec<String>,
    pub args: Vec<(String, String)>,
}

impl CommandLine {
    /// The command, which is the first word.
    #[must_use]
    pub fn command(&self) -> Option<&str> {
        self.commands.first().map(String::as_str)
    }

    #[must_use]
    pub fn has_flag(&self, name: &str) -> bool {
        self.flags
            .iter()
            .any(|flag| flag.eq_ignore_ascii_case(name))
    }

    fn add_flag(&mut self, name: &str) {
        let name = name.trim();
        if !self.has_flag(name) {
            self.flags.push(name.to_owned());
        }
    }

    fn has_arg(&self, name: &str) -> bool {
        self.args
            .iter()
            .any(|(arg, _)| arg.eq_ignore_ascii_case(name))
    }

    /// The value of the argument `name`.
    #[must_use]
    pub fn arg(&self, name: &str) -> Option<&str> {
        self.args
            .iter()
            .find(|(arg, _)| arg.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// The command word `name` was given.
    #[must_use]
    pub fn has_command(&self, name: &str) -> bool {
        self.commands
            .iter()
            .any(|command| command.eq_ignore_ascii_case(name))
    }

    /// The unknown commands, or else for each command the options it does
    /// not take.
    #[must_use]
    pub fn unknown(&self) -> Vec<String> {
        let unknown_commands: Vec<String> = self
            .commands
            .iter()
            .filter(|command| options_of(command).is_none())
            .cloned()
            .collect();
        if !unknown_commands.is_empty() {
            return unknown_commands;
        }
        let mut unknown = Vec::new();
        for options in self
            .commands
            .iter()
            .filter_map(|command| options_of(command))
        {
            let listed =
                |list: &[&str], name: &str| list.iter().any(|o| o.eq_ignore_ascii_case(name));
            let flags = self
                .flags
                .iter()
                .filter(|flag| !listed(options, flag) && !listed(&GENERIC_OPTIONS, flag));
            let args = self
                .args
                .iter()
                .map(|(name, _)| name)
                .filter(|name| !listed(options, name));
            unknown.extend(flags.chain(args).cloned());
        }
        unknown
    }

    /// The command name: the first known command in the order of `COMMANDS`.
    #[must_use]
    pub fn command_name(&self) -> Option<&'static str> {
        COMMANDS
            .iter()
            .map(|(name, _)| *name)
            .find(|name| self.has_command(name))
    }
}

fn options_of(command: &str) -> Option<&'static [&'static str]> {
    COMMANDS
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(command))
        .map(|(_, options)| *options)
}

/// The error line for unknown input, pointing at `openrunner --help`.
#[must_use]
pub fn unknown_message(line: &CommandLine, unknown: &[String]) -> String {
    let list = unknown.join(", ");
    let help = "For usage refer to: openrunner --help";
    match line.command_name() {
        Some(command) => format!(
            "Unrecognized command-line input arguments for command {command}: '{list}'. {help}"
        ),
        None => {
            format!(
                "This command does not recognize the command-line input arguments: '{list}'. {help}"
            )
        }
    }
}

/// Parses the command line.
///
/// # Errors
///
/// Fails on a word that is not UTF-8 text.
pub fn parse(words: impl IntoIterator<Item = OsString>) -> Result<CommandLine, NotText> {
    let mut line = CommandLine::default();
    let mut has_args = false;
    let mut scope: Option<String> = None;
    for (index, word) in words.into_iter().enumerate() {
        let word = word.into_string().map_err(|_| NotText {
            position: index + 1,
        })?;
        has_args = has_args || word.starts_with("--");
        if word == "/?" {
            line.add_flag("help");
        } else if !has_args && line.has_command(SET) {
            line.values.push(word);
        } else if !has_args {
            line.commands.push(word.trim().to_owned());
        } else {
            scope = option_word(&mut line, scope, word);
        }
    }
    if let Some(flag) = scope {
        line.add_flag(&flag);
    }
    Ok(line)
}

/// One word after the first `--`; returns the open option name.
fn option_word(line: &mut CommandLine, scope: Option<String>, word: String) -> Option<String> {
    if word.len() > 2 && word.starts_with("--") {
        if let Some(flag) = scope {
            line.add_flag(&flag);
        }
        return Some(word[2..].to_owned());
    }
    if word.starts_with('-') {
        return scope;
    }
    match scope {
        Some(name) if !line.has_arg(name.trim()) => {
            line.args.push((name.trim().to_owned(), word));
            None
        }
        other => other,
    }
}

#[cfg(test)]
#[path = "cli_tests.rs"]
mod tests;
