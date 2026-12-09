//! The secrets of a job, as the runner adds them to its masker.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use openrunner_protocol::job_message::{JobBody, MaskHint, VariableValue};

use super::{Error, SecretMasker};

/// Secret variables the runner leaves unmasked, without regard to case
/// (`Worker.cs:27-31`, `SecretVariableMaskWhitelist`).
const UNMASKED_VARIABLES: [&str; 2] = ["ACTIONS_STEP_DEBUG", "ACTIONS_RUNNER_DEBUG"];

impl SecretMasker {
    /// The masker of a job: the values of the host (the proxy passwords of
    /// `HostContext.cs:192-210`), then the job message as
    /// `Worker.InitializeSecretMasker` (`Worker.cs:148-205`) and
    /// `ExecutionContext.cs:1025-1027` add it.
    ///
    /// # Errors
    ///
    /// Fails when a regex mask hint is refused or an encoder search fails.
    pub fn for_job(body: &JobBody, host_values: &[&str]) -> Result<Self, Error> {
        let mut masker = Self::new();
        for value in host_values {
            masker.add_value(value)?;
        }
        masker.add_variables(body)?;
        masker.add_mask_hints(body)?;
        for endpoint in &body.endpoints {
            for (_, parameter) in &endpoint.parameters {
                masker.add_value(parameter.expose())?;
            }
        }
        masker.add_value(&access_token_base64(body))?;
        Ok(masker)
    }

    /// A secret variable: the trimmed value and each of its trimmed lines
    /// (`Worker.cs:160-171`).
    ///
    /// # Errors
    ///
    /// Fails when an encoder search fails.
    pub fn add_variable(&mut self, value: &str) -> Result<(), Error> {
        let value = value.trim();
        self.add_value(value)?;
        self.add_lines(value)
    }

    /// The data of an `add-mask` command: the value as it is and each of
    /// its trimmed lines (`ActionCommandManager.cs:429-448`). Returns false,
    /// and adds nothing, for blank data, which the runner answers with a
    /// warning.
    ///
    /// # Errors
    ///
    /// Fails when an encoder search fails.
    pub fn add_mask_command(&mut self, data: &str) -> Result<bool, Error> {
        if data.trim().is_empty() {
            return Ok(false);
        }
        self.add_value(data)?;
        self.add_lines(data)?;
        Ok(true)
    }

    fn add_variables(&mut self, body: &JobBody) -> Result<(), Error> {
        for (name, value) in &body.variables {
            let masked = !UNMASKED_VARIABLES
                .iter()
                .any(|unmasked| name.eq_ignore_ascii_case(unmasked));
            if let VariableValue::Secret(secret) = value
                && masked
            {
                self.add_variable(secret.expose())?;
            }
        }
        Ok(())
    }

    /// A regex hint is also added as a value, because the runner writes the
    /// job message to its diagnostic log (`Worker.cs:177-184`). Other hint
    /// types are skipped.
    fn add_mask_hints(&mut self, body: &JobBody) -> Result<(), Error> {
        for hint in &body.mask {
            if let MaskHint::Regex(pattern) = hint {
                self.add_regex(pattern.expose())?;
                self.add_value(pattern.expose())?;
            }
        }
        Ok(())
    }

    /// `Split(new[] { '\r', '\n' }, RemoveEmptyEntries | TrimEntries)`.
    fn add_lines(&mut self, value: &str) -> Result<(), Error> {
        value
            .split(['\r', '\n'])
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .try_for_each(|line| self.add_value(line))
    }
}

/// The Base64 form of `x-access-token:{system.github.token}` that git sends
/// in its authorization header; a missing token is empty.
fn access_token_base64(body: &JobBody) -> String {
    let token = match body.variable("system.github.token") {
        Some(VariableValue::Plain(value)) => value.as_str(),
        Some(VariableValue::Secret(value)) => value.expose(),
        None => "",
    };
    STANDARD.encode(format!("x-access-token:{token}"))
}
