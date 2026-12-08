//! The configure arguments as `config.sh` reads them (`CommandSettings.cs`,
//! `PromptManager.cs`). A value comes from the command line, else from an
//! `ACTIONS_RUNNER_INPUT_<NAME>` environment variable, else from a prompt.
//! A value from the command line or the environment is used once: when a
//! step fails and asks again, the user is prompted
//! (`CommandSettings.cs:404-408`).

use std::collections::{HashMap, HashSet};
use std::io;

/// The prefix of the environment variables that carry arguments
/// (`CommandSettings.cs:112`).
pub const ENV_PREFIX: &str = "ACTIONS_RUNNER_INPUT_";

/// `Constants.Path.WorkDirectory`, the default work folder.
pub const WORK_DIRECTORY: &str = "_work";

/// The arguments whose prompt does not echo the input (`Constants.cs:113-119`).
const SECRETS: [&str; 4] = ["pat", "token", "windowslogonpassword", "jitconfig"];

/// `GetRunnerGroupName` without a default pool (`CommandSettings.cs:242`).
const DEFAULT_GROUP: &str = "default";

/// The longest label `LabelsValidator` accepts, in UTF-16 code units.
const MAX_LABEL_LENGTH: usize = 256;

/// The console of `config.sh` (`Terminal.cs`).
pub trait Terminal {
    /// Writes `text` to standard output as it is.
    ///
    /// # Errors
    ///
    /// Fails when the output cannot be written.
    fn write(&mut self, text: &str) -> io::Result<()>;

    /// Writes `line` and a line end to standard error.
    ///
    /// # Errors
    ///
    /// Fails when the output cannot be written.
    fn write_error(&mut self, line: &str) -> io::Result<()>;

    /// One line without its line end; `None` at the end of input.
    ///
    /// # Errors
    ///
    /// Fails when the input cannot be read.
    fn read_line(&mut self) -> io::Result<Option<String>>;

    /// Like [`Terminal::read_line`], without echo.
    ///
    /// # Errors
    ///
    /// Fails when the input cannot be read.
    fn read_secret(&mut self) -> io::Result<Option<String>>;
}

#[derive(Debug, thiserror::Error)]
pub enum PromptError {
    #[error("Invalid configuration provided for {0}. Terminating unattended configuration.")]
    Unattended(&'static str),
    /// The official runner reads the end of input as an empty answer and
    /// asks again without end (`PromptManager.cs:99-100`); this stops.
    #[error("the input ended before a value for {0} was given")]
    EndOfInput(&'static str),
    #[error("cannot use the terminal: {0}")]
    Io(#[from] io::Error),
}

/// One `GetArgOrPrompt` call.
struct Prompt<'a> {
    name: &'static str,
    description: &'a str,
    default: &'a str,
    validator: fn(&str) -> bool,
    optional: bool,
}

impl Prompt<'_> {
    /// The answer for an empty input: the default, else an empty optional
    /// value (`PromptManager.cs:68-76`, `:103-113`).
    fn fallback(&self) -> Option<String> {
        if !self.default.is_empty() {
            return Some(self.default.to_owned());
        }
        self.optional.then(String::new)
    }
}

/// The arguments, flags and prompts of one configure.
pub struct CommandSettings<T> {
    /// Command-line arguments by lower-case name.
    args: HashMap<String, String>,
    /// `ACTIONS_RUNNER_INPUT_*` values by lower-case name.
    env_args: HashMap<String, String>,
    /// Command-line flags in lower case.
    flags: HashSet<String>,
    terminal: T,
}

impl<T: Terminal> CommandSettings<T> {
    /// `args` and `flags` come from the command line; `env` is the process
    /// environment, of which only the `ACTIONS_RUNNER_INPUT_*` values are
    /// kept, trimmed (`CommandSettings.cs:111-140`). Names match without
    /// regard to case.
    pub fn new(
        args: impl IntoIterator<Item = (String, String)>,
        flags: impl IntoIterator<Item = String>,
        env: impl IntoIterator<Item = (String, String)>,
        terminal: T,
    ) -> Self {
        Self {
            args: args
                .into_iter()
                .map(|(name, value)| (name.to_ascii_lowercase(), value))
                .collect(),
            env_args: env.into_iter().filter_map(input_variable).collect(),
            flags: flags
                .into_iter()
                .map(|name| name.to_ascii_lowercase())
                .collect(),
            terminal,
        }
    }

    pub fn unattended(&self) -> bool {
        self.flag("unattended")
    }

    pub fn disable_update(&self) -> bool {
        self.flag("disableupdate")
    }

    pub fn ephemeral(&self) -> bool {
        self.flag("ephemeral")
    }

    /// `--registration`, the `OpenRunner` directory name; never asked.
    pub fn get_registration(&self) -> Option<String> {
        self.arg("registration")
    }

    pub fn no_default_labels(&self) -> bool {
        self.flag("no-default-labels")
    }

    /// `--replace` was given; unlike [`CommandSettings::get_replace`] this
    /// never prompts.
    pub fn replace_given(&self) -> bool {
        self.flag("replace")
    }

    /// `GetReplace`.
    ///
    /// # Errors
    ///
    /// Fails when the terminal fails or the input ends.
    pub fn get_replace(&mut self) -> Result<bool, PromptError> {
        self.flag_or_prompt(
            "replace",
            "Would you like to replace the existing runner? (Y/N)",
            false,
        )
    }

    /// `GetUrl`.
    ///
    /// # Errors
    ///
    /// Fails unattended without a valid value, when the terminal fails or
    /// when the input ends.
    pub fn get_url(&mut self) -> Result<String, PromptError> {
        self.arg_or_prompt(&Prompt {
            name: "url",
            description: "What is the URL of your repository?",
            default: "",
            validator: is_server_url,
            optional: false,
        })
    }

    /// `GetJitConfig` of `run`: never prompted; empty is none
    /// (`CommandSettings.cs:222-226`, `Runner.cs:234-235`).
    pub fn get_jit_config(&self) -> Option<String> {
        self.arg("jitconfig").filter(|value| !value.is_empty())
    }

    /// The terminal, once the arguments are read.
    pub fn into_terminal(self) -> T {
        self.terminal
    }

    /// `--pat`, never prompted and never used up (`GetGitHubPersonalAccessToken`).
    pub fn get_pat(&self) -> Option<String> {
        self.arg("pat").filter(|pat| !pat.is_empty())
    }

    /// `GetRunnerRegisterToken`.
    ///
    /// # Errors
    ///
    /// Like [`CommandSettings::get_url`].
    pub fn get_runner_register_token(&mut self) -> Result<String, PromptError> {
        self.arg_or_prompt(&Prompt {
            name: "token",
            description: "What is your runner register token?",
            default: "",
            validator: is_not_empty,
            optional: false,
        })
    }

    /// `GetRunnerDeletionToken`.
    ///
    /// # Errors
    ///
    /// Like [`CommandSettings::get_url`].
    pub fn get_runner_deletion_token(&mut self) -> Result<String, PromptError> {
        self.arg_or_prompt(&Prompt {
            name: "token",
            description: "Enter runner remove token:",
            default: "",
            validator: is_not_empty,
            optional: false,
        })
    }

    /// `RemoveLocalConfig`: `--local`.
    pub fn remove_local(&self) -> bool {
        self.flag("local")
    }

    /// `GetRunnerGroupName`; `default` is the name of the default group.
    ///
    /// # Errors
    ///
    /// Like [`CommandSettings::get_url`].
    pub fn get_runner_group_name(&mut self, default: Option<&str>) -> Result<String, PromptError> {
        self.arg_or_prompt(&Prompt {
            name: "runnergroup",
            description: "Enter the name of the runner group to add this runner to:",
            default: default.unwrap_or(DEFAULT_GROUP),
            validator: is_not_empty,
            optional: false,
        })
    }

    /// `GetRunnerName`; `default` is the machine name.
    ///
    /// # Errors
    ///
    /// Like [`CommandSettings::get_url`].
    pub fn get_runner_name(&mut self, default: &str) -> Result<String, PromptError> {
        self.arg_or_prompt(&Prompt {
            name: "name",
            description: "Enter the name of runner:",
            default,
            validator: is_not_empty,
            optional: false,
        })
    }

    /// `GetLabels`: the labels split on `,`, empty ones dropped and repeats
    /// dropped without regard to case. `system` names the labels the prompt
    /// lists.
    ///
    /// # Errors
    ///
    /// Fails when the terminal fails.
    pub fn get_labels(&mut self, system: &[&str]) -> Result<Vec<String>, PromptError> {
        let listed: Vec<String> = system.iter().map(|label| format!("'{label}'")).collect();
        let description = format!(
            "This runner will have the following labels: {} \nEnter any additional labels (ex. label-1,label-2):",
            listed.join(", ")
        );
        let text = self.arg_or_prompt(&Prompt {
            name: "labels",
            description: &description,
            default: "",
            validator: are_labels,
            optional: true,
        })?;
        Ok(split_labels(&text))
    }

    /// `GetWork`.
    ///
    /// # Errors
    ///
    /// Fails when the terminal fails.
    pub fn get_work(&mut self) -> Result<String, PromptError> {
        self.arg_or_prompt(&Prompt {
            name: "work",
            description: "Enter name of work folder:",
            default: WORK_DIRECTORY,
            validator: is_not_empty,
            optional: false,
        })
    }

    /// `WriteLine`.
    ///
    /// # Errors
    ///
    /// Fails when the terminal fails.
    pub fn write_line(&mut self, line: &str) -> Result<(), PromptError> {
        Ok(self.terminal.write(&format!("{line}\n"))?)
    }

    /// `WriteSection`.
    ///
    /// # Errors
    ///
    /// Fails when the terminal fails.
    pub fn write_section(&mut self, title: &str) -> Result<(), PromptError> {
        Ok(self.terminal.write(&format!("\n# {title}\n\n"))?)
    }

    /// `WriteSuccessMessage`.
    ///
    /// # Errors
    ///
    /// Fails when the terminal fails.
    pub fn write_success(&mut self, message: &str) -> Result<(), PromptError> {
        Ok(self.terminal.write(&format!("\u{221a} {message}\n"))?)
    }

    /// `WriteError`.
    ///
    /// # Errors
    ///
    /// Fails when the terminal fails.
    pub fn write_error(&mut self, line: &str) -> Result<(), PromptError> {
        Ok(self.terminal.write_error(line)?)
    }

    /// `GetArg`: the command line first, then the environment.
    fn arg(&self, name: &str) -> Option<String> {
        match self.args.get(name) {
            Some(value) => Some(value.clone()),
            None => self.env_args.get(name).cloned(),
        }
    }

    /// `TestFlag`: a command-line flag, or an environment value `bool.TryParse` reads as true.
    fn flag(&self, name: &str) -> bool {
        self.flags.contains(name)
            || self
                .env_args
                .get(name)
                .is_some_and(|value| value.eq_ignore_ascii_case("true"))
    }

    /// `GetArgOrPrompt`: a given value is used up whether or not it is valid.
    fn arg_or_prompt(&mut self, prompt: &Prompt<'_>) -> Result<String, PromptError> {
        if let Some(value) = self.arg(prompt.name).filter(|value| !value.is_empty()) {
            self.args.remove(prompt.name);
            self.env_args.remove(prompt.name);
            if (prompt.validator)(&value) {
                return Ok(value);
            }
        }
        self.read_value(prompt)
    }

    /// `TestFlagOrPrompt` with `ReadBool`.
    fn flag_or_prompt(
        &mut self,
        name: &'static str,
        description: &str,
        default: bool,
    ) -> Result<bool, PromptError> {
        if self.flag(name) {
            return Ok(true);
        }
        let answer = self.read_value(&Prompt {
            name,
            description,
            default: if default { "Y" } else { "N" },
            validator: is_bool_answer,
            optional: false,
        })?;
        Ok(answer.eq_ignore_ascii_case("true") || answer.eq_ignore_ascii_case("y"))
    }

    /// `ReadValue`: unattended, the fallback or an error; otherwise ask until
    /// a valid value or a fallback comes.
    fn read_value(&mut self, prompt: &Prompt<'_>) -> Result<String, PromptError> {
        if self.unattended() {
            return prompt
                .fallback()
                .ok_or(PromptError::Unattended(prompt.name));
        }
        loop {
            if let Some(value) = self.read_once(prompt)? {
                return Ok(value);
            }
        }
    }

    /// One prompt and its answer: the value, or `None` to ask again.
    fn read_once(&mut self, prompt: &Prompt<'_>) -> Result<Option<String>, PromptError> {
        self.ask(prompt)?;
        let line = if SECRETS.contains(&prompt.name) {
            self.terminal.read_secret()?
        } else {
            self.terminal.read_line()?
        };
        // The source asks again at the end of input, forever; a default
        // would not end it either, as a declined replace asks again.
        let Some(line) = line else {
            return Err(PromptError::EndOfInput(prompt.name));
        };
        let value = line.trim();
        if value.is_empty() {
            return Ok(prompt.fallback());
        }
        if (prompt.validator)(value) {
            return Ok(Some(value.to_owned()));
        }
        self.write_line("Entered value is invalid")?;
        Ok(None)
    }

    fn ask(&mut self, prompt: &Prompt<'_>) -> Result<(), PromptError> {
        let hint = if !prompt.default.is_empty() {
            format!("[press Enter for {}] ", prompt.default)
        } else if prompt.optional {
            "[press Enter to skip] ".to_owned()
        } else {
            String::new()
        };
        Ok(self
            .terminal
            .write(&format!("{} {hint}", prompt.description))?)
    }
}

/// An `ACTIONS_RUNNER_INPUT_<NAME>` variable as `(name, value)`, the name in
/// lower case and the value trimmed; `None` for any other variable. An empty
/// value counts as absent where it is read.
fn input_variable((key, value): (String, String)) -> Option<(String, String)> {
    let name = key
        .get(..ENV_PREFIX.len())
        .filter(|head| head.eq_ignore_ascii_case(ENV_PREFIX))
        .map(|_| key[ENV_PREFIX.len()..].to_ascii_lowercase())?;
    Some((name, value.trim().to_owned()))
}

/// `Validators.ServerUrlValidator`: an absolute http or https URL.
fn is_server_url(value: &str) -> bool {
    url::Url::parse(value).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
}

/// `Validators.NonEmptyValidator`.
fn is_not_empty(value: &str) -> bool {
    !value.is_empty()
}

/// `Validators.BoolValidator`.
fn is_bool_answer(value: &str) -> bool {
    ["true", "false", "y", "n"]
        .iter()
        .any(|answer| value.eq_ignore_ascii_case(answer))
}

/// `Validators.LabelsValidator`: no label longer than 256 UTF-16 code units.
fn are_labels(value: &str) -> bool {
    value
        .split(',')
        .all(|label| label.encode_utf16().count() <= MAX_LABEL_LENGTH)
}

/// The labels of `GetLabels`: a set with `StringComparer.OrdinalIgnoreCase`,
/// kept in the order given.
fn split_labels(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    text.split(',')
        .filter(|label| !label.is_empty())
        .filter(|label| seen.insert(ordinal_key(label)))
        .map(str::to_owned)
        .collect()
}

/// `OrdinalIgnoreCase` compares each character in its simple upper case.
fn ordinal_key(text: &str) -> String {
    text.chars()
        .map(|c| {
            let mut upper = c.to_uppercase();
            match (upper.next(), upper.next()) {
                (Some(single), None) => single,
                _ => c,
            }
        })
        .collect()
}

#[cfg(test)]
#[path = "command_tests.rs"]
mod tests;
