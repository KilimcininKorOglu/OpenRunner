//! Startup cleanup of stale containers, networks, temporary directories and
//! leftover workspaces from crashed runs.

use std::fs;
use std::path::Path;
use std::pin::pin;

use super::args::{self, Ps};
use super::{Run, ToolsOwner};
use crate::containers::Cli;
use crate::prepare::{self, PrepareError};
use crate::process::{Cancel, Ended, Stream, Waits};

const CLEANUP_WORKDIR: &str = "/__cleanup";

/// Inputs for cleaning up stale runner resources for one registration.
pub struct StaleCleanup<'a> {
    pub docker: Option<&'a str>,
    pub cwd: &'a Path,
    pub env: &'a [(String, String)],
    pub waits: Waits,
    pub label: &'a str,
    pub reg_work: &'a Path,
    pub image: &'a str,
    pub selinux: bool,
    pub host_only: bool,
    pub quiet_docker_errors: bool,
}

/// Inputs for giving the shared tool cache back to the service at startup.
pub struct ToolsRepair<'a> {
    /// The tool cache and the ids its entries go back to; `None` skips the
    /// repair.
    pub owner: Option<ToolsOwner<'a>>,
    pub cwd: &'a Path,
    pub env: &'a [(String, String)],
    pub waits: Waits,
    pub image: &'a str,
    pub selinux: bool,
}

/// Summary of resources removed or warnings produced during startup cleanup.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CleanupReport {
    pub containers_removed: u64,
    pub networks_removed: u64,
    pub workspaces_removed: u64,
    pub temp_cleaned: bool,
    pub warnings: Vec<String>,
}

/// Cleans stale Docker containers, networks, `_temp` contents and leftover
/// repository workspaces under `spec.reg_work`, while preserving `_actions` and
/// `_tool`.
pub async fn cleanup_stale(spec: &StaleCleanup<'_>) -> CleanupReport {
    match spec.docker {
        Some(docker) => {
            let pending = pin!(std::future::pending::<()>());
            let mut cancel = Cancel::new(pending);
            let mut cli = Cli {
                docker,
                directory: spec.cwd,
                env: spec.env,
                waits: spec.waits,
                cancel: &mut cancel,
            };
            run_cleanup_stale(Some((&mut cli, docker)), spec).await
        }
        None => run_cleanup_stale::<Cli<'_, '_>>(None, spec).await,
    }
}

/// Gives the tool cache entries another user owns back to the owner's ids
/// through a root container, when the host walk finds any; `find_docker`
/// runs only then. Returns the warnings.
pub async fn repair_tools_owner(
    spec: &ToolsRepair<'_>,
    find_docker: &dyn Fn() -> Option<String>,
) -> Vec<String> {
    let Some(owner) = spec.owner else {
        return Vec::new();
    };
    if !super::has_foreign_entry(owner.dir, owner.uid).await {
        return Vec::new();
    }
    let Some(docker) = find_docker() else {
        return vec![format!(
            "Docker CLI unavailable; tool cache '{}' keeps entries another user owns.",
            owner.dir.display()
        )];
    };
    let pending = pin!(std::future::pending::<()>());
    let mut cancel = Cancel::new(pending);
    let mut cli = Cli {
        docker: &docker,
        directory: spec.cwd,
        env: spec.env,
        waits: spec.waits,
        cancel: &mut cancel,
    };
    run_repair_tools_owner(&mut cli, &docker, owner, spec).await
}

/// Runs the root container that gives the tool cache back to `owner`, then
/// warns when an entry still belongs to another user.
pub(crate) async fn run_repair_tools_owner<R: Run>(
    runner: &mut R,
    docker_path: &str,
    owner: ToolsOwner<'_>,
    spec: &ToolsRepair<'_>,
) -> Vec<String> {
    if spec.image.trim().is_empty() {
        return vec![
            "Skipped tool cache owner restore container due to an empty image.".to_owned(),
        ];
    }
    let host = owner.dir.to_string_lossy();
    let arguments =
        args::own_dir_run_arguments(spec.image, &host, (owner.uid, owner.gid), spec.selinux);
    let mut warnings = Vec::new();
    match run_code(runner, docker_path, &arguments).await {
        Ok(0) => {}
        Ok(code) => warnings.push(format!(
            "Tool cache owner restore container exited with code {code}."
        )),
        Err(warning) => warnings.push(warning),
    }
    if super::has_foreign_entry(owner.dir, owner.uid).await {
        warnings.push(format!(
            "Tool cache '{}' still has entries another user owns.",
            owner.dir.display()
        ));
    }
    warnings
}

pub(crate) async fn run_cleanup_stale<R: Run>(
    mut runner: Option<(&mut R, &str)>,
    spec: &StaleCleanup<'_>,
) -> CleanupReport {
    let mut report = CleanupReport::default();
    clean_stale_docker(
        runner.as_mut().map(|(r, path)| (&mut **r, *path)),
        spec,
        &mut report,
    )
    .await;
    clean_temp_dir(
        runner.as_mut().map(|(r, path)| (&mut **r, *path)),
        spec,
        &mut report,
    )
    .await;
    clean_workspaces(
        runner.as_mut().map(|(r, path)| (&mut **r, *path)),
        spec,
        &mut report,
    )
    .await;
    report
}

fn push_docker_warning(report: &mut CleanupReport, spec: &StaleCleanup<'_>, warning: String) {
    if !spec.quiet_docker_errors {
        report.warnings.push(warning);
    }
}

async fn clean_stale_docker<R: Run>(
    runner: Option<(&mut R, &str)>,
    spec: &StaleCleanup<'_>,
    report: &mut CleanupReport,
) {
    if spec.host_only {
        return;
    }
    if let Err(error) = validate_token(spec.label, "label") {
        report.warnings.push(error);
    } else if let Some((r, path)) = runner {
        clean_containers(r, path, spec, report).await;
        clean_networks(r, path, spec, report).await;
    } else {
        push_docker_warning(
            report,
            spec,
            "Docker CLI unavailable; skipped stale container and network cleanup.".to_owned(),
        );
    }
}

fn validate_token(value: &str, kind: &str) -> Result<(), String> {
    let valid = !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    if valid {
        Ok(())
    } else {
        Err(format!("Invalid Docker {kind}; skipped cleanup filter."))
    }
}

async fn run_lines<R: Run>(
    runner: &mut R,
    docker_path: &str,
    arguments: &str,
) -> Result<Vec<String>, String> {
    let mut kept = Vec::new();
    let ended = runner
        .run(arguments, false, &mut |stream, line| {
            if !line.is_empty() && stream == Stream::Stdout {
                kept.push(line);
            }
        })
        .await
        .map_err(|error| format!("{docker_path} {arguments}: {error}"))?;
    match ended {
        Ended::Exited(0) => Ok(kept),
        Ended::Exited(code) => Err(format!(
            "Docker command '{docker_path} {arguments}' exited with code {code}."
        )),
        Ended::Canceled => Err(format!(
            "Docker command '{docker_path} {arguments}' canceled."
        )),
    }
}

async fn run_code<R: Run>(
    runner: &mut R,
    docker_path: &str,
    arguments: &str,
) -> Result<i32, String> {
    let ended = runner
        .run(arguments, false, &mut |_, _| {})
        .await
        .map_err(|error| format!("{docker_path} {arguments}: {error}"))?;
    match ended {
        Ended::Exited(code) => Ok(code),
        Ended::Canceled => Err(format!(
            "Docker command '{docker_path} {arguments}' canceled."
        )),
    }
}

async fn clean_containers<R: Run>(
    runner: &mut R,
    docker_path: &str,
    spec: &StaleCleanup<'_>,
    report: &mut CleanupReport,
) {
    let ids = match run_lines(runner, docker_path, &args::ps(Ps::Label(spec.label))).await {
        Ok(ids) => ids,
        Err(warning) => {
            push_docker_warning(report, spec, warning);
            return;
        }
    };
    for id in ids {
        if let Err(warning) = validate_token(&id, "container id") {
            report.warnings.push(warning);
            continue;
        }
        match run_code(runner, docker_path, &format!("rm --force {id}")).await {
            Ok(0) => report.containers_removed += 1,
            Ok(code) => push_docker_warning(
                report,
                spec,
                format!("Docker rm failed with exit code {code} for {id}."),
            ),
            Err(warning) => push_docker_warning(report, spec, warning),
        }
    }
}

async fn clean_networks<R: Run>(
    runner: &mut R,
    docker_path: &str,
    spec: &StaleCleanup<'_>,
    report: &mut CleanupReport,
) {
    let query = format!(
        "network ls --quiet --no-trunc --filter \"label={}\"",
        spec.label
    );
    let ids = match run_lines(runner, docker_path, &query).await {
        Ok(ids) => ids,
        Err(warning) => {
            push_docker_warning(report, spec, warning);
            return;
        }
    };
    for id in ids {
        if let Err(warning) = validate_token(&id, "network id") {
            report.warnings.push(warning);
            continue;
        }
        match run_code(runner, docker_path, &format!("network rm {id}")).await {
            Ok(0) => report.networks_removed += 1,
            Ok(code) => push_docker_warning(
                report,
                spec,
                format!("Docker network rm failed with exit code {code} for {id}."),
            ),
            Err(warning) => push_docker_warning(report, spec, warning),
        }
    }
}

async fn clean_temp_dir<R: Run>(
    mut runner: Option<(&mut R, &str)>,
    spec: &StaleCleanup<'_>,
    report: &mut CleanupReport,
) {
    let temp = spec.reg_work.join("_temp");
    if fs::symlink_metadata(&temp).is_err() {
        return;
    }
    if off_thread(&temp, empty_temp).await == Ok(true) {
        report.temp_cleaned = true;
        return;
    }
    if let Some((r, docker_path)) = runner.as_mut()
        && let Err(warning) = run_fallback_clean(*r, docker_path, &temp, spec).await
    {
        push_docker_warning(report, spec, warning);
    }
    match off_thread(&temp, empty_temp).await {
        Ok(true) => report.temp_cleaned = true,
        Ok(false) => report.warnings.push(format!(
            "Temporary directory '{}' still has entries.",
            temp.display()
        )),
        Err(error) => report.warnings.push(error),
    }
}

/// Runs `work` on `path` off the runtime thread, since a large directory
/// takes a while; the error is its text.
async fn off_thread<R, E>(path: &Path, work: fn(&Path) -> Result<R, E>) -> Result<R, String>
where
    R: Send + 'static,
    E: std::fmt::Display + Send + 'static,
{
    let path = path.to_path_buf();
    match tokio::task::spawn_blocking(move || work(&path)).await {
        Ok(done) => done.map_err(|error| error.to_string()),
        Err(error) => Err(error.to_string()),
    }
}

/// Clears `temp`; returns whether nothing is left in it.
fn empty_temp(temp: &Path) -> Result<bool, PrepareError> {
    prepare::init_temp(temp)?;
    Ok(matches!(prepare::is_dir_empty(temp), Ok(true)))
}

async fn clean_workspaces<R: Run>(
    mut runner: Option<(&mut R, &str)>,
    spec: &StaleCleanup<'_>,
    report: &mut CleanupReport,
) {
    let entries = match fs::read_dir(spec.reg_work) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            report.warnings.push(format!(
                "Cannot list work directory '{}': {error}",
                spec.reg_work.display()
            ));
            return;
        }
    };
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let name = entry.file_name();
        if matches!(name.to_str(), Some("_temp" | "_actions" | "_tool")) {
            continue;
        }
        remove_workspace_entry(
            &entry.path(),
            runner.as_mut().map(|(r, path)| (&mut **r, *path)),
            spec,
            report,
        )
        .await;
    }
}

async fn remove_workspace_entry<R: Run>(
    path: &Path,
    runner: Option<(&mut R, &str)>,
    spec: &StaleCleanup<'_>,
    report: &mut CleanupReport,
) {
    if off_thread(path, remove_host_entry).await.is_ok() {
        report.workspaces_removed += 1;
        return;
    }
    if let Some((r, docker_path)) = runner
        && let Err(warning) = run_fallback_clean(r, docker_path, path, spec).await
    {
        push_docker_warning(report, spec, warning);
    }
    match off_thread(path, remove_host_entry).await {
        Ok(()) => report.workspaces_removed += 1,
        Err(error) => report.warnings.push(format!(
            "Cannot remove stale workspace '{}': {error}",
            path.display()
        )),
    }
}

fn remove_host_entry(path: &Path) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return fs::remove_file(path);
    }
    fs::remove_dir_all(path)
}

async fn run_fallback_clean<R: Run>(
    runner: &mut R,
    docker_path: &str,
    host_dir: &Path,
    spec: &StaleCleanup<'_>,
) -> Result<(), String> {
    if validate_token(spec.label, "label").is_err() || spec.image.trim().is_empty() {
        return Err("Skipped fallback cleanup container due to invalid label or image.".to_owned());
    }
    let host_ws = host_dir.to_string_lossy();
    let args = args::clean_dir_run_arguments(
        spec.label,
        spec.image,
        &host_ws,
        CLEANUP_WORKDIR,
        spec.selinux,
    );
    let code = run_code(runner, docker_path, &args).await?;
    if code == 0 {
        Ok(())
    } else {
        Err(format!(
            "Fallback workspace cleanup container exited with code {code}."
        ))
    }
}
