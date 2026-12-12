//! Parser and state machine for workflow commands (`::cmd::` and `##[cmd]`).

/// Known workflow commands handled by the runner.
const REGISTERED_COMMANDS: [&str; 15] = [
    "stop-commands",
    "set-env",
    "set-output",
    "save-state",
    "add-mask",
    "add-path",
    "add-matcher",
    "remove-matcher",
    "debug",
    "warning",
    "error",
    "notice",
    "group",
    "endgroup",
    "echo",
];

const UNSUPPORTED_CMD_DEPRECATED: &str = "The `{0}` command is deprecated and will be disabled soon. Please upgrade to using Environment Files. For more information see: https://github.blog/changelog/2022-10-11-github-actions-deprecating-save-state-and-set-output-commands/";
const UNSUPPORTED_CMD_DISABLED: &str = "The `{0}` command is disabled. Please upgrade to using Environment Files or opt into unsecure command execution by setting the `ACTIONS_ALLOW_UNSECURE_COMMANDS` environment variable to `true`. For more information see: https://github.blog/changelog/2020-10-01-github-actions-deprecating-set-env-and-add-path-commands/";
const UNSUPPORTED_STOP_TOKEN: &str = "You cannot use a endToken that is an empty string, the string 'pause-logging', or another workflow command. For more information see: https://docs.github.com/actions/learn-github-actions/workflow-commands-for-github-actions#example-stopping-and-starting-workflow-commands or opt into insecure command execution by setting the `ACTIONS_ALLOW_UNSECURE_STOPCOMMAND_TOKENS` environment variable to `true`.";

/// Severity of a parsed workflow command issue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueLevel {
    Error,
    Warning,
    Notice,
}

/// Metadata extracted from `::error::`, `::warning::` or `::notice::`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedIssue {
    pub level: IssueLevel,
    pub message: String,
    pub file: Option<String>,
    pub line: Option<i64>,
    pub end_line: Option<i64>,
    pub col: Option<i64>,
    pub end_col: Option<i64>,
    pub title: Option<String>,
}

/// Parsed representation of one command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionCommand {
    pub command: String,
    pub properties: Vec<(String, String)>,
    pub data: String,
}

impl ActionCommand {
    /// Parses a V2 (`::cmd props::data`) or V1 (`##[cmd props]data`) command
    /// recognized in `REGISTERED_COMMANDS` or matching `active_stop_token`.
    #[must_use]
    pub fn parse(line: &str, active_stop_token: Option<&str>) -> Option<Self> {
        parse_v2(line, active_stop_token).or_else(|| parse_v1(line, active_stop_token))
    }

    /// Returns the first property matching `name` without ASCII case.
    #[must_use]
    pub fn property(&self, name: &str) -> Option<&str> {
        self.properties
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, val)| val.as_str())
    }

    fn set_property(&mut self, name: &str, value: String) {
        if let Some((_, existing)) = self
            .properties
            .iter_mut()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
        {
            *existing = value;
        } else {
            self.properties.push((name.to_owned(), value));
        }
    }

    fn remove_property(&mut self, name: &str) {
        self.properties
            .retain(|(key, _)| !key.eq_ignore_ascii_case(name));
    }
}

fn is_registered(name: &str, active_stop_token: Option<&str>) -> bool {
    REGISTERED_COMMANDS
        .iter()
        .any(|known| known.eq_ignore_ascii_case(name))
        || active_stop_token.is_some_and(|token| token.eq_ignore_ascii_case(name))
}

fn parse_v2(line: &str, active_stop_token: Option<&str>) -> Option<ActionCommand> {
    if line.is_empty() {
        return None;
    }
    let trimmed = line.trim_start();
    let rest = trimmed.strip_prefix("::")?;
    let end_offset = rest.find("::")?;
    let cmd_info = &rest[..end_offset];
    let (cmd_name, prop_part) = split_command_info(cmd_info);
    if !is_registered(cmd_name, active_stop_token) {
        return None;
    }
    let mut cmd = ActionCommand {
        command: cmd_name.to_owned(),
        properties: Vec::new(),
        data: unescape_data(&rest[end_offset + 2..]),
    };
    if let Some(props) = prop_part {
        parse_properties(props.trim(), ',', unescape_property, &mut cmd);
    }
    Some(cmd)
}

fn parse_v1(line: &str, active_stop_token: Option<&str>) -> Option<ActionCommand> {
    if line.is_empty() {
        return None;
    }
    let prefix_idx = line.find("##[")?;
    let after_prefix = &line[prefix_idx + 3..];
    let rb_offset = after_prefix.find(']')?;
    let cmd_info = &after_prefix[..rb_offset];
    let (cmd_name, prop_part) = split_command_info(cmd_info);
    if !is_registered(cmd_name, active_stop_token) {
        return None;
    }
    let mut cmd = ActionCommand {
        command: cmd_name.to_owned(),
        properties: Vec::new(),
        data: unescape_v1(&after_prefix[rb_offset + 1..]),
    };
    if let Some(props) = prop_part {
        parse_properties(props, ';', unescape_v1, &mut cmd);
    }
    Some(cmd)
}

fn split_command_info(cmd_info: &str) -> (&str, Option<&str>) {
    match cmd_info.find(' ') {
        Some(idx) if idx > 0 => (&cmd_info[..idx], Some(&cmd_info[idx + 1..])),
        Some(_) | None => (cmd_info, None),
    }
}

fn parse_properties(props: &str, sep: char, unescape: fn(&str) -> String, cmd: &mut ActionCommand) {
    for part in props.split(sep).filter(|item| !item.is_empty()) {
        if let Some((key, val)) = part.split_once('=')
            && !key.is_empty()
            && !val.is_empty()
        {
            cmd.set_property(key, unescape(val));
        }
    }
}

fn unescape_v1(input: &str) -> String {
    apply_unescape(
        input,
        &[
            ("%3B", ";"),
            ("%0D", "\r"),
            ("%0A", "\n"),
            ("%5D", "]"),
            ("%25", "%"),
        ],
    )
}

fn unescape_property(input: &str) -> String {
    apply_unescape(
        input,
        &[
            ("%0D", "\r"),
            ("%0A", "\n"),
            ("%3A", ":"),
            ("%2C", ","),
            ("%25", "%"),
        ],
    )
}

fn unescape_data(input: &str) -> String {
    apply_unescape(input, &[("%0D", "\r"), ("%0A", "\n"), ("%25", "%")])
}

fn apply_unescape(input: &str, mappings: &[(&str, &str)]) -> String {
    if input.is_empty() {
        return String::new();
    }
    let mut text = input.to_owned();
    for (from, to) in mappings {
        text = text.replace(from, to);
    }
    text
}

/// Configuration flags governing workflow command behavior for one step/job.
#[expect(
    clippy::struct_excessive_bools,
    reason = "four independent job configuration flags"
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CommandConfig {
    pub allow_unsecure_commands: bool,
    pub allow_unsecure_stop_tokens: bool,
    pub enhanced_annotations: bool,
    pub deprecate_step_output: bool,
}

/// Effects produced by executing one workflow command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandEffect {
    Output(String),
    Debug(String),
    AddMask {
        data: String,
    },
    Issue(ParsedIssue),
    SetOutput {
        name: String,
        value: String,
    },
    SaveState {
        name: String,
        value: String,
    },
    SetEnv {
        name: String,
        value: String,
    },
    AddPath(String),
    AddMatcher(String),
    RemoveMatcher {
        owner: Option<String>,
        file: Option<String>,
    },
    Telemetry(String),
    FailCommand,
}

/// Result of attempting to process a line as a workflow command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandOutcome {
    NotHandled { debug: Option<String> },
    Handled(Vec<CommandEffect>),
}

/// Stateful processor tracking `stop-commands`, `echo`, and one-time
/// deprecation telemetry across lines.
#[derive(Clone, Debug, Default)]
pub struct CommandState {
    stop_token: Option<String>,
    echo: bool,
    has_deprecated_set_output: bool,
    has_deprecated_save_state: bool,
}

impl CommandState {
    #[must_use]
    pub fn new(initial_echo: bool) -> Self {
        Self {
            stop_token: None,
            echo: initial_echo,
            has_deprecated_set_output: false,
            has_deprecated_save_state: false,
        }
    }

    #[must_use]
    pub fn echo(&self) -> bool {
        self.echo
    }

    pub fn set_echo(&mut self, echo: bool) {
        self.echo = echo;
    }

    #[must_use]
    pub fn stop_token(&self) -> Option<&str> {
        self.stop_token.as_deref()
    }

    /// Attempts to parse and execute `line` as a workflow command.
    pub fn process(&mut self, line: &str, config: CommandConfig) -> CommandOutcome {
        let Some(mut cmd) = ActionCommand::parse(line, self.stop_token.as_deref()) else {
            return CommandOutcome::NotHandled { debug: None };
        };
        if !config.enhanced_annotations && cmd.command.eq_ignore_ascii_case("notice") {
            return CommandOutcome::NotHandled {
                debug: Some(
                    "Enhanced Annotations not enabled on the server: 'notice' command will not be processed."
                        .to_owned(),
                ),
            };
        }
        if self.stop_token.is_some() {
            return self.process_stopped(line, &cmd.command);
        }
        if cmd.command.eq_ignore_ascii_case("stop-commands") {
            return CommandOutcome::Handled(self.process_stop_commands(line, &cmd.data, config));
        }
        CommandOutcome::Handled(self.dispatch_command(line, &mut cmd, config))
    }

    fn process_stopped(&mut self, line: &str, command: &str) -> CommandOutcome {
        let Some(active) = self.stop_token.as_deref() else {
            return CommandOutcome::NotHandled { debug: None };
        };
        if command.eq_ignore_ascii_case(active) {
            self.stop_token = None;
            return CommandOutcome::Handled(vec![
                CommandEffect::Output(line.to_owned()),
                CommandEffect::Debug("Resume processing commands".to_owned()),
            ]);
        }
        CommandOutcome::NotHandled {
            debug: Some(format!(
                "Process commands has been stopped and waiting for '##[{active}]' to resume."
            )),
        }
    }

    fn process_stop_commands(
        &mut self,
        line: &str,
        token: &str,
        config: CommandConfig,
    ) -> Vec<CommandEffect> {
        let mut effects = Vec::new();
        let invalid = is_registered(token, None)
            || token.is_empty()
            || token.eq_ignore_ascii_case("pause-logging");
        if invalid {
            effects.push(CommandEffect::Telemetry(format!(
                "Invoked ::stopCommand:: with token: [{token}]"
            )));
            if !config.allow_unsecure_stop_tokens {
                effects.push(error_issue(UNSUPPORTED_STOP_TOKEN.to_owned()));
                effects.push(CommandEffect::FailCommand);
                return effects;
            }
        }
        self.stop_token = Some(token.to_owned());
        if token.len() > 6 {
            effects.push(CommandEffect::AddMask {
                data: token.to_owned(),
            });
        }
        effects.push(CommandEffect::Output(line.to_owned()));
        effects.push(CommandEffect::Debug(
            "Paused processing commands until the token you called ::stopCommands:: with is received"
                .to_owned(),
        ));
        effects
    }

    fn dispatch_command(
        &mut self,
        line: &str,
        cmd: &mut ActionCommand,
        config: CommandConfig,
    ) -> Vec<CommandEffect> {
        let mut effects = Vec::new();
        let lower = cmd.command.to_ascii_lowercase();
        if self.echo && !omits_echo(&lower) {
            effects.push(CommandEffect::Output(line.to_owned()));
        }
        let result = self.execute_command(&lower, cmd, config, &mut effects);
        if let Err(err_msg) = result {
            let info = if omits_echo(&lower) {
                cmd.command.as_str()
            } else {
                line
            };
            effects.push(error_issue(format!(
                "Unable to process command '{info}' successfully."
            )));
            effects.push(error_issue(err_msg));
            effects.push(CommandEffect::FailCommand);
        }
        effects
    }

    fn execute_command(
        &mut self,
        lower: &str,
        cmd: &mut ActionCommand,
        config: CommandConfig,
        effects: &mut Vec<CommandEffect>,
    ) -> Result<(), String> {
        match lower {
            "debug" => effects.push(CommandEffect::Debug(cmd.data.clone())),
            "group" => effects.push(CommandEffect::Output(format!("##[group]{}", cmd.data))),
            "endgroup" => effects.push(CommandEffect::Output("##[endgroup]".to_owned())),
            "echo" => self.handle_echo(&cmd.data, effects)?,
            "add-mask" => self.handle_add_mask(&cmd.data, effects),
            "error" => handle_issue(IssueLevel::Error, cmd, config, effects),
            "warning" => handle_issue(IssueLevel::Warning, cmd, config, effects),
            "notice" => handle_issue(IssueLevel::Notice, cmd, config, effects),
            "set-env" => handle_set_env(cmd, config, effects)?,
            "add-path" => handle_add_path(cmd, config, effects)?,
            "set-output" => self.handle_set_output(cmd, config, effects)?,
            "save-state" => self.handle_save_state(cmd, config, effects)?,
            "add-matcher" => effects.push(CommandEffect::AddMatcher(cmd.data.clone())),
            "remove-matcher" => {
                effects.push(CommandEffect::RemoveMatcher {
                    owner: cmd.property("owner").map(str::to_owned),
                    file: (!cmd.data.is_empty()).then(|| cmd.data.clone()),
                });
            }
            other => effects.push(warning_issue(format!(
                "Can't find command extension for ##[{other}.command]."
            ))),
        }
        Ok(())
    }

    fn handle_echo(&mut self, data: &str, effects: &mut Vec<CommandEffect>) -> Result<(), String> {
        if data.is_empty() {
            return Err("Value cannot be null. (Parameter 'value')".to_owned());
        }
        match data.trim().to_ascii_uppercase().as_str() {
            "ON" => {
                self.echo = true;
                effects.push(CommandEffect::Debug(
                    "Setting echo command value to 'on'".to_owned(),
                ));
            }
            "OFF" => {
                self.echo = false;
                effects.push(CommandEffect::Debug(
                    "Setting echo command value to 'off'".to_owned(),
                ));
            }
            _ => {
                return Err(format!(
                    "Invalid echo command value. Possible values can be: 'on', 'off'. Current value is: '{data}'."
                ));
            }
        }
        Ok(())
    }

    fn handle_add_mask(&self, data: &str, effects: &mut Vec<CommandEffect>) {
        if data.trim().is_empty() {
            effects.push(warning_issue(
                "Can't add secret mask for empty string in ##[add-mask] command.".to_owned(),
            ));
            return;
        }
        if self.echo {
            effects.push(CommandEffect::Output("::add-mask::***".to_owned()));
        }
        effects.push(CommandEffect::AddMask {
            data: data.to_owned(),
        });
    }

    fn handle_set_output(
        &mut self,
        cmd: &ActionCommand,
        config: CommandConfig,
        effects: &mut Vec<CommandEffect>,
    ) -> Result<(), String> {
        if config.deprecate_step_output {
            effects.push(warning_issue(
                UNSUPPORTED_CMD_DEPRECATED.replace("{0}", &cmd.command),
            ));
        }
        if !self.has_deprecated_set_output {
            self.has_deprecated_set_output = true;
            effects.push(CommandEffect::Telemetry(
                "DeprecatedCommand: set-output".to_owned(),
            ));
        }
        let Some(name) = cmd.property("name").filter(|name| !name.is_empty()) else {
            return Err("Required field 'name' is missing in ##[set-output] command.".to_owned());
        };
        effects.push(CommandEffect::SetOutput {
            name: name.to_owned(),
            value: cmd.data.clone(),
        });
        Ok(())
    }

    fn handle_save_state(
        &mut self,
        cmd: &ActionCommand,
        config: CommandConfig,
        effects: &mut Vec<CommandEffect>,
    ) -> Result<(), String> {
        if config.deprecate_step_output {
            effects.push(warning_issue(
                UNSUPPORTED_CMD_DEPRECATED.replace("{0}", &cmd.command),
            ));
        }
        if !self.has_deprecated_save_state {
            self.has_deprecated_save_state = true;
            effects.push(CommandEffect::Telemetry(
                "DeprecatedCommand: save-state".to_owned(),
            ));
        }
        let Some(name) = cmd.property("name").filter(|name| !name.is_empty()) else {
            return Err("Required field 'name' is missing in ##[save-state] command.".to_owned());
        };
        effects.push(CommandEffect::SaveState {
            name: name.to_owned(),
            value: cmd.data.clone(),
        });
        Ok(())
    }
}

fn omits_echo(lower_cmd: &str) -> bool {
    matches!(
        lower_cmd,
        "add-mask" | "debug" | "warning" | "error" | "notice"
    )
}

fn error_issue(message: String) -> CommandEffect {
    CommandEffect::Issue(ParsedIssue {
        level: IssueLevel::Error,
        message,
        file: None,
        line: None,
        end_line: None,
        col: None,
        end_col: None,
        title: None,
    })
}

fn warning_issue(message: String) -> CommandEffect {
    CommandEffect::Issue(ParsedIssue {
        level: IssueLevel::Warning,
        message,
        file: None,
        line: None,
        end_line: None,
        col: None,
        end_col: None,
        title: None,
    })
}

fn handle_set_env(
    cmd: &ActionCommand,
    config: CommandConfig,
    effects: &mut Vec<CommandEffect>,
) -> Result<(), String> {
    if !config.allow_unsecure_commands {
        return Err(UNSUPPORTED_CMD_DISABLED.replace("{0}", &cmd.command));
    }
    let Some(name) = cmd.property("name").filter(|name| !name.is_empty()) else {
        return Err("Required field 'name' is missing in ##[set-env] command.".to_owned());
    };
    if let Some(blocked) = crate::file_commands::SET_ENV_BLOCKLIST
        .iter()
        .find(|blocked| blocked.eq_ignore_ascii_case(name))
    {
        effects.push(error_issue(format!(
            "Can't update {blocked} environment variable using ::set-env:: command."
        )));
        return Ok(());
    }
    effects.push(CommandEffect::SetEnv {
        name: name.to_owned(),
        value: cmd.data.clone(),
    });
    effects.push(CommandEffect::Debug(format!("{name}='{}'", cmd.data)));
    Ok(())
}

fn handle_add_path(
    cmd: &ActionCommand,
    config: CommandConfig,
    effects: &mut Vec<CommandEffect>,
) -> Result<(), String> {
    if !config.allow_unsecure_commands {
        return Err(UNSUPPORTED_CMD_DISABLED.replace("{0}", &cmd.command));
    }
    if cmd.data.is_empty() {
        return Err("Value cannot be null. (Parameter 'path')".to_owned());
    }
    effects.push(CommandEffect::AddPath(cmd.data.clone()));
    Ok(())
}

fn handle_issue(
    level: IssueLevel,
    cmd: &mut ActionCommand,
    config: CommandConfig,
    effects: &mut Vec<CommandEffect>,
) {
    validate_lines_and_columns(cmd, effects);
    if !config.enhanced_annotations {
        effects.push(CommandEffect::Debug(
            "Enhanced Annotations not enabled on the server. The 'title', 'end_line', and 'end_column' fields are unsupported."
                .to_owned(),
        ));
    }
    let parsed = ParsedIssue {
        level,
        message: cmd.data.clone(),
        file: cmd
            .property("file")
            .filter(|f| !f.is_empty())
            .map(str::to_owned),
        line: parse_i64_prop(cmd, "line"),
        end_line: parse_i64_prop(cmd, "endLine"),
        col: parse_i64_prop(cmd, "col"),
        end_col: parse_i64_prop(cmd, "endColumn"),
        title: cmd.property("title").map(str::to_owned),
    };
    effects.push(CommandEffect::Issue(parsed));
}

fn parse_i64_prop(cmd: &ActionCommand, name: &str) -> Option<i64> {
    cmd.property(name).and_then(|val| val.parse::<i64>().ok())
}

fn validate_lines_and_columns(cmd: &mut ActionCommand, effects: &mut Vec<CommandEffect>) {
    normalize_end_before_start(cmd, effects);
    drop_invalid_columns(cmd, effects);
    drop_inverted_ranges(cmd, effects);
}

fn normalize_end_before_start(cmd: &mut ActionCommand, effects: &mut Vec<CommandEffect>) {
    let has_line = parse_i64_prop(cmd, "line").is_some();
    if !has_line
        && let Some(end_line) = cmd.property("endLine").filter(|v| v.parse::<i64>().is_ok())
    {
        effects.push(CommandEffect::Debug(format!(
            "Invalid {} command value. 'endLine' can only be set if 'line' is provided",
            cmd.command
        )));
        let end_owned = end_line.to_owned();
        cmd.set_property("line", end_owned);
    }
    let has_col = parse_i64_prop(cmd, "col").is_some();
    if !has_col
        && let Some(end_col) = cmd
            .property("endColumn")
            .filter(|v| v.parse::<i64>().is_ok())
    {
        effects.push(CommandEffect::Debug(format!(
            "Invalid {} command value. 'endColumn' can only be set if 'col' is provided",
            cmd.command
        )));
        let end_owned = end_col.to_owned();
        cmd.set_property("col", end_owned);
    }
}

fn drop_invalid_columns(cmd: &mut ActionCommand, effects: &mut Vec<CommandEffect>) {
    let has_col =
        parse_i64_prop(cmd, "col").is_some() || parse_i64_prop(cmd, "endColumn").is_some();
    if !has_col {
        return;
    }
    if parse_i64_prop(cmd, "line").is_none() {
        effects.push(CommandEffect::Debug(format!(
            "Invalid {} command value. 'col' and 'endColumn' can only be set if 'line' value is provided.",
            cmd.command
        )));
        cmd.remove_property("col");
        cmd.remove_property("endColumn");
        return;
    }
    if parse_i64_prop(cmd, "endLine").is_some() && cmd.property("line") != cmd.property("endLine") {
        effects.push(CommandEffect::Debug(format!(
            "Invalid {} command value. 'col' and 'endColumn' cannot be set if 'line' and 'endLine' are different values.",
            cmd.command
        )));
        cmd.remove_property("col");
        cmd.remove_property("endColumn");
    }
}

fn drop_inverted_ranges(cmd: &mut ActionCommand, effects: &mut Vec<CommandEffect>) {
    if let (Some(line), Some(end_line)) =
        (parse_i64_prop(cmd, "line"), parse_i64_prop(cmd, "endLine"))
        && end_line < line
    {
        effects.push(CommandEffect::Debug(format!(
            "Invalid {} command value. 'endLine' cannot be less than 'line'.",
            cmd.command
        )));
        cmd.remove_property("line");
        cmd.remove_property("endLine");
    }
    if let (Some(col), Some(end_col)) =
        (parse_i64_prop(cmd, "col"), parse_i64_prop(cmd, "endColumn"))
        && end_col < col
    {
        effects.push(CommandEffect::Debug(format!(
            "Invalid {} command value. 'endColumn' cannot be less than 'col'.",
            cmd.command
        )));
        cmd.remove_property("col");
        cmd.remove_property("endColumn");
    }
}

#[cfg(test)]
#[path = "workflow_commands_tests.rs"]
mod tests;
