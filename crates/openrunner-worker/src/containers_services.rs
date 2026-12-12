//! Service container initialization, registry authentication, and healthcheck helpers.

use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use openrunner_protocol::guid::new_guid;

use crate::container::{JobContainer, RegistryCredentials, parse_registry_hostname};
use crate::containers::{ContainerError, Docker, Run, State, total_seconds};

const MAX_AUTH_TRIES: u32 = 3;

/// Creates and tracks a private `.docker_*` config directory removed on drop.
pub(super) struct TempDockerConfig {
    path: Option<PathBuf>,
}

impl TempDockerConfig {
    pub(super) fn new(temp_dir: &Path) -> Result<Self, ContainerError> {
        let suffix = new_guid().map_err(|error| ContainerError::Mount(error.to_string()))?;
        let path = create_config_dir(temp_dir, &suffix)?;
        Ok(Self { path: Some(path) })
    }

    pub(super) fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub(super) fn cleanup(mut self) -> Result<(), ContainerError> {
        if let Some(path) = self.path.take()
            && path.exists()
        {
            fs::remove_dir_all(&path).map_err(|error| {
                ContainerError::Mount(format!(
                    "Failed to remove directory containing Docker client credentials: {error}"
                ))
            })?;
        }
        Ok(())
    }
}

impl Drop for TempDockerConfig {
    fn drop(&mut self) {
        if let Some(path) = self.path.take()
            && path.exists()
        {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

pub(super) fn create_config_dir(base: &Path, suffix: &str) -> Result<PathBuf, ContainerError> {
    let path = base.join(format!(".docker_{suffix}"));
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder.create(&path).map_err(|error| {
        ContainerError::Mount(format!(
            "Failed to create directory to store registry client credentials: {error}"
        ))
    })?;
    Ok(path)
}

/// Validates the job container and all service containers before Docker runs.
pub(super) fn validate_all(
    container: &JobContainer,
    services: &[JobContainer],
) -> Result<(), ContainerError> {
    validate_container(container)?;
    for svc in services {
        validate_container(svc)?;
    }
    Ok(())
}

/// Validates workflow and config fields before building Docker commands.
pub(super) fn validate_container(container: &JobContainer) -> Result<(), ContainerError> {
    validate_token("Container image", &container.image)?;
    for (field, value) in [
        ("Container options", Some(container.options.as_str())),
        ("Container entrypoint", container.entrypoint.as_deref()),
        ("Container command", container.command_args.as_deref()),
    ] {
        validate_opt_ctl(field, value)?;
    }
    for port in &container.ports {
        validate_token("Container port", port)?;
    }
    validate_opt_token("CPU limit", container.cpus.as_deref())?;
    validate_opt_token("Memory limit", container.memory.as_deref())?;
    validate_credentials(container.credentials.as_ref())
}

fn validate_opt_ctl(field: &str, value: Option<&str>) -> Result<(), ContainerError> {
    match value {
        Some(text) => validate_no_ctl(field, text),
        None => Ok(()),
    }
}

fn validate_opt_token(field: &str, value: Option<&str>) -> Result<(), ContainerError> {
    match value {
        Some(text) => validate_token(field, text),
        None => Ok(()),
    }
}

fn validate_credentials(creds: Option<&RegistryCredentials>) -> Result<(), ContainerError> {
    let Some(creds) = creds else {
        return Ok(());
    };
    if !creds.username.is_empty() {
        validate_token("Registry username", &creds.username)?;
    }
    if creds.password.contains('\0') {
        return Err(ContainerError::InvalidInput(
            "Registry password contains an invalid null byte.".to_owned(),
        ));
    }
    Ok(())
}

fn validate_token(field: &str, value: &str) -> Result<(), ContainerError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(ContainerError::InvalidInput(format!(
            "{field} cannot be empty."
        )));
    }
    if trimmed.starts_with('-') {
        return Err(ContainerError::InvalidInput(format!(
            "{field} cannot start with '-'."
        )));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(ContainerError::InvalidInput(format!(
            "{field} cannot contain whitespace."
        )));
    }
    validate_no_ctl(field, trimmed)
}

fn validate_no_ctl(field: &str, value: &str) -> Result<(), ContainerError> {
    if value.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
        return Err(ContainerError::InvalidInput(format!(
            "{field} contains forbidden control characters."
        )));
    }
    Ok(())
}

/// Logs a warning when a volume attempts to bind-mount host `/`.
pub(super) fn warn_root_mounts<R: Run>(docker: &mut Docker<'_, R>, container: &JobContainer) {
    for mount in &container.mounts {
        if mount.source == "/" {
            let ro = if mount.read_only { ":ro" } else { "" };
            docker.log.warning(&format!(
                "Volume mount {}:{}{} is going to mount '/' into the container which may cause file ownership change in the entire file system and cause Actions Runner to lose permission to access the disk.",
                mount.source, mount.target, ro
            ));
        }
    }
}

/// Authenticates with `docker login` when credentials are configured, pulls `image`,
/// and guarantees removal of any temporary config directory.
pub(super) async fn login_and_pull<R: Run>(
    docker: &mut Docker<'_, R>,
    container: &JobContainer,
    temp_dir: &Path,
    backoff: &mut dyn FnMut() -> u64,
) -> Result<(), ContainerError> {
    let config = maybe_login(docker, container, temp_dir, backoff).await?;
    let pull_res = pull_with_config(
        docker,
        &container.image,
        config.as_ref().and_then(TempDockerConfig::path),
        backoff,
    )
    .await;
    if let Some(cfg) = config {
        cfg.cleanup()?;
    }
    pull_res
}

async fn maybe_login<R: Run>(
    docker: &mut Docker<'_, R>,
    container: &JobContainer,
    temp_dir: &Path,
    backoff: &mut dyn FnMut() -> u64,
) -> Result<Option<TempDockerConfig>, ContainerError> {
    let Some(creds) = container.credentials.as_ref() else {
        return Ok(None);
    };
    if creds.username.is_empty() || creds.password.is_empty() {
        return Ok(None);
    }
    let config = TempDockerConfig::new(temp_dir)?;
    let Some(config_path) = config.path() else {
        return Ok(Some(config));
    };
    let registry = parse_registry_hostname(&container.image);
    login_with_retries(docker, config_path, registry, creds, backoff).await?;
    Ok(Some(config))
}

async fn login_with_retries<R: Run>(
    docker: &mut Docker<'_, R>,
    config_dir: &Path,
    registry: &str,
    creds: &RegistryCredentials,
    backoff: &mut dyn FnMut() -> u64,
) -> Result<(), ContainerError> {
    let args = crate::containers::args::login_arguments(config_dir, registry, &creds.username);
    let mut tries = 0;
    loop {
        let code = docker
            .code_with_stdin(&args, false, Some(creds.password.as_bytes()))
            .await?;
        if code == 0 {
            return Ok(());
        }
        tries += 1;
        if tries == MAX_AUTH_TRIES {
            return Err(ContainerError::Login {
                registry: registry.to_owned(),
                code,
            });
        }
        let wait = backoff();
        docker.log.warning(&format!(
            "Docker login for '{registry}' failed with exit code {code}, back off {} seconds before retry.",
            total_seconds(wait)
        ));
        docker
            .runner
            .sleep(Duration::from_millis(wait), false)
            .await?;
    }
}

async fn pull_with_config<R: Run>(
    docker: &mut Docker<'_, R>,
    image: &str,
    config_dir: Option<&Path>,
    backoff: &mut dyn FnMut() -> u64,
) -> Result<(), ContainerError> {
    let arguments = crate::containers::args::pull_arguments(config_dir, image);
    let mut tries = 0;
    loop {
        let code = docker.code(&arguments).await?;
        if code == 0 {
            return Ok(());
        }
        tries += 1;
        if tries == MAX_AUTH_TRIES {
            return Err(ContainerError::Pull(code));
        }
        let wait = backoff();
        docker.log.warning(&format!(
            "Docker pull failed with exit code {code}, back off {} seconds before retry.",
            total_seconds(wait)
        ));
        docker
            .runner
            .sleep(Duration::from_millis(wait), false)
            .await?;
    }
}

/// Polls Docker healthchecks on all started service containers.
pub(super) async fn check_service_health<R: Run>(
    docker: &mut Docker<'_, R>,
    state: &mut State,
) -> Result<(), ContainerError> {
    docker
        .log
        .output("##[group]Waiting for all services to be ready");
    let mut unhealthy = Vec::new();
    for (idx, svc) in state.services.iter().enumerate() {
        if healthcheck_one(docker, &svc.alias, &svc.id).await? {
            docker
                .log
                .output(&format!("{} service is healthy.", svc.alias));
        } else {
            unhealthy.push(idx);
        }
    }
    docker.log.output("##[endgroup]");
    if unhealthy.is_empty() {
        return Ok(());
    }
    report_unhealthy_services(docker, state, &unhealthy).await?;
    Err(ContainerError::ServicesFailed)
}

async fn healthcheck_one<R: Run>(
    docker: &mut Docker<'_, R>,
    alias: &str,
    id: &str,
) -> Result<bool, ContainerError> {
    let inspect_args = crate::containers::args::healthcheck_inspect_arguments(id);
    let mut lines = docker.listed(&inspect_args).await?;
    let mut status = lines.pop().unwrap_or_default();
    if status.trim().is_empty() {
        return Ok(true);
    }
    let mut retry: u32 = 0;
    while status.trim().eq_ignore_ascii_case("starting") {
        let wait_secs = (2_u64 << retry.min(4)).min(32);
        docker.log.output(&format!(
            "{alias} service is starting, waiting {wait_secs} seconds before checking again."
        ));
        docker
            .runner
            .sleep(Duration::from_secs(wait_secs), true)
            .await?;
        let mut next = docker.listed(&inspect_args).await?;
        status = next.pop().unwrap_or_default();
        retry = retry.saturating_add(1);
    }
    Ok(status.trim().eq_ignore_ascii_case("healthy"))
}

async fn report_unhealthy_services<R: Run>(
    docker: &mut Docker<'_, R>,
    state: &mut State,
    unhealthy: &[usize],
) -> Result<(), ContainerError> {
    for &idx in unhealthy {
        let svc = &mut state.services[idx];
        docker
            .log
            .output(&format!("##[group]Service container {} failed.", svc.alias));
        let code = docker.code(&format!("logs --details {}", svc.id)).await?;
        if code != 0 {
            docker
                .log
                .warning(&format!("Docker logs fail with exit code {code}"));
        }
        docker
            .log
            .error(&format!("Failed to initialize container {}", svc.image));
        svc.failed_initialization = true;
        docker.log.output("##[endgroup]");
    }
    Ok(())
}

/// Prints logs for healthy services and removes all service containers.
pub(super) async fn stop_services<R: Run>(
    docker: &mut Docker<'_, R>,
    state: &State,
) -> Result<(), ContainerError> {
    for svc in &state.services {
        if !svc.failed_initialization {
            docker
                .log
                .output(&format!("Print service container logs: {}", svc.name));
            let code = docker.code(&format!("logs --details {}", svc.id)).await?;
            if code != 0 {
                docker
                    .log
                    .warning(&format!("Docker logs fail with exit code {code}"));
            }
        }
        docker
            .log
            .output(&format!("Stop and remove container: {}", svc.name));
        let code = docker.code(&format!("rm --force {}", svc.id)).await?;
        if code != 0 {
            docker
                .log
                .warning(&format!("Docker rm fail with exit code {code}"));
        }
    }
    Ok(())
}
