//! Converts evaluated `container:` and `services:` template tokens into host specs.

use std::fmt;

use openrunner_protocol::job_message::{Token, TokenValue};

use crate::convert::{ENVIRONMENT, string, string_pairs, string_sequence};

/// Registry credentials attached to a container or service container definition.
#[derive(Clone, PartialEq, Eq)]
pub struct ContainerCredentials {
    pub username: String,
    pub password: String,
}

impl fmt::Debug for ContainerCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContainerCredentials")
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .finish()
    }
}

/// Evaluated container specification from `jobContainer` or `jobServiceContainers`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobContainerSpec {
    pub image: String,
    pub options: String,
    pub entrypoint: Option<String>,
    pub command: Option<String>,
    pub env: Vec<(String, String)>,
    pub ports: Vec<String>,
    pub volumes: Vec<String>,
    pub credentials: Option<ContainerCredentials>,
}

pub(crate) fn job_container(token: &Token) -> Result<Option<JobContainerSpec>, String> {
    if let TokenValue::String(raw) = &token.value {
        return Ok(normalize_image(raw));
    }
    let TokenValue::Mapping(pairs) = &token.value else {
        return Err("Unexpected type while reading 'container'.".to_owned());
    };
    let mut spec = JobContainerSpec::default();
    for (k_tok, v_tok) in pairs {
        let key = string(k_tok, "container key")?;
        apply_container_field(&mut spec, &key, v_tok)?;
    }
    Ok(finish_spec(spec))
}

pub(crate) fn job_services(
    token: &Token,
) -> Result<Vec<(String, Option<JobContainerSpec>)>, String> {
    let TokenValue::Mapping(pairs) = &token.value else {
        return Err("Unexpected type while reading 'services'.".to_owned());
    };
    let mut out = Vec::with_capacity(pairs.len());
    for (alias_tok, def_tok) in pairs {
        let alias = string(alias_tok, "services key")?;
        let spec = job_container(def_tok)?;
        out.push((alias, spec));
    }
    Ok(out)
}

fn apply_container_field(
    spec: &mut JobContainerSpec,
    key: &str,
    val: &Token,
) -> Result<(), String> {
    match key {
        "image" => spec.image = string(val, "container image")?,
        "options" => spec.options = string(val, "container options")?,
        "entrypoint" => spec.entrypoint = Some(string(val, "container entrypoint")?),
        "command" => spec.command = Some(string(val, "container command")?),
        "env" => spec.env = string_pairs(val, &ENVIRONMENT, false)?,
        "ports" => spec.ports = string_sequence(val, "container ports")?,
        "volumes" => spec.volumes = string_sequence(val, "container volumes")?,
        "credentials" => spec.credentials = Some(credentials_from(val)?),
        other => return Err(format!("Unexpected container key '{other}'")),
    }
    Ok(())
}

fn credentials_from(token: &Token) -> Result<ContainerCredentials, String> {
    let TokenValue::Mapping(pairs) = &token.value else {
        return Err("Unexpected type while reading 'credentials'.".to_owned());
    };
    let mut username = String::new();
    let mut password = String::new();
    for (k_tok, v_tok) in pairs {
        let key = string(k_tok, "credentials key")?;
        match key.as_str() {
            "username" => username = string(v_tok, "username")?,
            "password" => password = string(v_tok, "password")?,
            other => return Err(format!("Unexpected credentials key '{other}'")),
        }
    }
    Ok(ContainerCredentials { username, password })
}

fn normalize_image(raw: &str) -> Option<JobContainerSpec> {
    let image = raw.strip_prefix("docker://").unwrap_or(raw);
    if image.is_empty() {
        return None;
    }
    Some(JobContainerSpec {
        image: image.to_owned(),
        ..JobContainerSpec::default()
    })
}

fn finish_spec(mut spec: JobContainerSpec) -> Option<JobContainerSpec> {
    if let Some(stripped) = spec.image.strip_prefix("docker://") {
        spec.image = stripped.to_owned();
    }
    if spec.image.is_empty() {
        return None;
    }
    Some(spec)
}

#[cfg(test)]
#[path = "container_tests.rs"]
mod tests;
