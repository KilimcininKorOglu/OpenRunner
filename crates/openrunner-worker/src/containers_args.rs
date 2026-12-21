//! The argument texts of the docker commands, as the `##[command]` lines and
//! the exit code errors show them.

use std::path::Path;

use crate::container::{DOCKER_SOCKET, JobContainer, Mount};

/// The part of `docker version --format` that is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VersionPart {
    Server,
    Client,
}

/// The `docker ps` calls of a job, all with `--all` and `--no-trunc`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ps<'a> {
    /// The ids of the containers with the label.
    Label(&'a str),
    /// The container with the id while it runs, with its status.
    Running(&'a str),
    /// The container with the id in any state, with its status.
    Any(&'a str),
}

/// The command and its options with the white space at both ends trimmed.
pub(super) fn trimmed(arguments: &str) -> String {
    arguments.trim().to_owned()
}

/// `docker version --format '{{.Server.APIVersion}}'` or the client form.
pub(super) fn version(part: VersionPart) -> String {
    let field = match part {
        VersionPart::Server => "Server",
        VersionPart::Client => "Client",
    };
    format!("version --format '{{{{.{field}.APIVersion}}}}'")
}

/// The `docker ps` calls.
pub(super) fn ps(query: Ps<'_>) -> String {
    match query {
        Ps::Label(label) => {
            format!("ps --all --quiet --no-trunc --filter \"label={label}\"")
        }
        Ps::Running(id) => format!(
            "ps --all --filter id={id} --filter status=running --no-trunc --format \"{{{{.ID}}}} {{{{.Status}}}}\""
        ),
        Ps::Any(id) => {
            format!("ps --all --filter id={id} --no-trunc --format \"{{{{.ID}}}} {{{{.Status}}}}\"")
        }
    }
}

/// The options of `docker create` for the job or service container.
#[must_use]
pub fn create_arguments(container: &JobContainer, selinux: bool) -> String {
    let mut options = vec![
        format!("--name {}", container.name),
        format!("--label {}", container.label),
    ];
    push_non_empty(&mut options, "--workdir", &container.workdir);
    push_non_empty(&mut options, "--network", &container.network);
    push_non_empty(&mut options, "--network-alias", &container.network_alias);
    for port in &container.ports {
        options.push(format!("-p {port}"));
    }
    options.push(container.options.trim().to_owned());
    push_opt(&mut options, "--cpus", container.cpus.as_deref());
    push_opt(&mut options, "--memory", container.memory.as_deref());
    let (variables, watermark) = container.split_env();
    options.extend(variables.iter().map(|entry| variable(entry)));
    options.extend(watermark.iter().map(|entry| format!("-e {entry}")));
    options.extend(
        container
            .mounts
            .iter()
            .map(|mount| format_mount(mount, selinux)),
    );
    if let Some(ep) = container.entrypoint.as_deref().filter(|s| !s.is_empty()) {
        options.push(format!("--entrypoint \"{}\"", ep.replace('"', "\\\"")));
    }
    options.push(container.image.clone());
    if let Some(cmd) = container
        .command_args
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        options.push(cmd.to_owned());
    }
    options.join(" ")
}

fn push_non_empty(options: &mut Vec<String>, flag: &str, value: &str) {
    if !value.is_empty() {
        options.push(format!("{flag} {value}"));
    }
}

fn push_opt(options: &mut Vec<String>, flag: &str, value: Option<&str>) {
    if let Some(val) = value.filter(|s| !s.is_empty()) {
        options.push(format!("{flag} {val}"));
    }
}

fn format_mount(mount: &Mount, selinux: bool) -> String {
    let bind = mount.bind(selinux);
    if mount.source.is_empty() {
        let mut volume = format!("-v \"{}\"", mount.target.replace('"', "\\\""));
        volume.push_str(&bind[mount.target.len()..]);
        return volume;
    }
    let mut volume = format!(
        "-v \"{}\":\"{}\"",
        mount.source.replace('"', "\\\""),
        mount.target.replace('"', "\\\"")
    );
    let plain = format!("{}:{}", mount.source, mount.target);
    volume.push_str(&bind[plain.len()..]);
    volume
}

/// `-e` with the escaped name for an empty value, else with the escaped
/// `key=value`.
pub(super) fn variable(entry: &str) -> String {
    let text = match entry.split_once('=') {
        Some((name, "")) => name,
        _ => entry,
    };
    if text.is_empty() {
        return String::new();
    }
    format!("-e {}", escape(text))
}

/// Each run of backslashes before a `"` doubles and gains one more (`(\\*)"`), then the
/// run at the end doubles (`(\\+)$`), and the text goes between quotes.
pub(crate) fn escape(value: &str) -> String {
    let mut out = String::new();
    let mut run = 0;
    for c in value.chars() {
        match c {
            '\\' => run += 1,
            '"' => {
                out.push_str(&"\\".repeat(run * 2 + 1));
                out.push('"');
                run = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(run));
                out.push(c);
                run = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(run));
    format!("\"{}\"", double_end_run(&out))
}

/// Removes every entry under the container working directory as root.
pub(super) fn clean_workspace_exec_arguments(container_id: &str, workdir: &str) -> String {
    format!(
        "exec --user 0 {container_id} sh -c \"find \\\"$1\\\" -mindepth 1 -maxdepth 1 -exec rm -rf -- {{}} +\" _ {}",
        escape(workdir)
    )
}

/// The shell script, quoted for the argument text, that gives every entry
/// under `$1` that user `$2` does not own to `$2:$3`, without following
/// symlinks.
const OWN_SCRIPT: &str = "find \\\"$1\\\" ! -user \\\"$2\\\" -exec chown -h \\\"$2:$3\\\" {} +";

/// The tool cache directory inside the containers that mount it.
const TOOLS_TARGET: &str = "/__t";

/// Gives every entry under `dir` that `uid` does not own to `uid:gid`, as
/// root, without following symlinks.
pub(super) fn own_dir_exec_arguments(container_id: &str, dir: &str, uid: u32, gid: u32) -> String {
    format!(
        "exec --user 0 {container_id} sh -c \"{OWN_SCRIPT}\" _ {} {uid} {gid}",
        escape(dir)
    )
}

/// Gives every entry under the host directory `host_dir` that `uid` does not
/// own to `uid:gid` in a root container of `image` that mounts it.
pub(super) fn own_dir_run_arguments(
    image: &str,
    host_dir: &str,
    (uid, gid): (u32, u32),
    selinux: bool,
) -> String {
    let suffix = if selinux { ":z" } else { "" };
    format!(
        "run --rm --user 0 -v \"{}\":\"{TOOLS_TARGET}\"{suffix} --entrypoint sh {image} -c \"{OWN_SCRIPT}\" _ {} {uid} {gid}",
        host_dir.replace('"', "\\\""),
        escape(TOOLS_TARGET)
    )
}

/// Removes every entry under a mounted directory in a fallback root container.
pub(super) fn clean_dir_run_arguments(
    label: &str,
    image: &str,
    host_dir: &str,
    workdir: &str,
    selinux: bool,
) -> String {
    let suffix = if selinux { ":z" } else { "" };
    format!(
        "run --rm --user 0 --label {} -v \"{}\":\"{}\"{suffix} --entrypoint sh {} -c \"find \\\"$1\\\" -mindepth 1 -maxdepth 1 -exec rm -rf -- {{}} +\" _ {}",
        label,
        host_dir.replace('"', "\\\""),
        workdir.replace('"', "\\\""),
        image,
        escape(workdir)
    )
}

/// Removes every entry under the mounted workspace in a fallback root container.
pub(super) fn clean_workspace_run_arguments(
    container: &JobContainer,
    host_workspace: &str,
    selinux: bool,
) -> String {
    clean_dir_run_arguments(
        &container.label,
        &container.image,
        host_workspace,
        &container.workdir,
        selinux,
    )
}

/// The run of backslashes at the end doubles; a run before a `\n` that
/// ends the text doubles too.
fn double_end_run(text: &str) -> String {
    let body = text.strip_suffix('\n').unwrap_or(text);
    let run = body.len() - body.trim_end_matches('\\').len();
    let mut out = String::with_capacity(text.len() + run);
    out.push_str(body);
    out.push_str(&"\\".repeat(run));
    out.push_str(&text[body.len()..]);
    out
}

fn quote_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if text.contains([' ', '\t']) {
        format!("\"{}\"", text.replace('"', "\\\""))
    } else {
        text.into_owned()
    }
}

/// Formats `docker login --config <dir> [registry] -u <user> --password-stdin`.
#[must_use]
pub fn login_arguments(config_dir: &Path, registry: &str, username: &str) -> String {
    let cfg = quote_path(config_dir);
    if registry.is_empty() {
        format!("--config {cfg} login -u {username} --password-stdin")
    } else {
        format!("--config {cfg} login {registry} -u {username} --password-stdin")
    }
}

/// Formats `docker [--config <dir>] pull <image>`.
#[must_use]
pub fn pull_arguments(config_dir: Option<&Path>, image: &str) -> String {
    match config_dir {
        Some(dir) => format!("--config {} pull {image}", quote_path(dir)),
        None => trimmed(&format!("pull {image}")),
    }
}

/// Formats `docker port <id>`.
#[must_use]
pub fn port_arguments(id: &str) -> String {
    format!("port {id}")
}

/// Formats `docker inspect` to read the healthcheck status of `id`.
#[must_use]
pub fn healthcheck_inspect_arguments(id: &str) -> String {
    format!(
        "inspect --format=\"{{{{if .Config.Healthcheck}}}}{{{{print .State.Health.Status}}}}{{{{end}}}}\" {id}"
    )
}

/// Parameters required to format `docker run` arguments for a container action.
pub struct ActionRunArgs<'a> {
    pub name: &'a str,
    pub label: &'a str,
    pub image: &'a str,
    pub entrypoint: Option<&'a str>,
    pub network: Option<&'a str>,
    pub env_keys: &'a [&'a str],
    pub args: Option<&'a str>,
    pub temp_dir: &'a Path,
    pub home_dir: &'a Path,
    pub workflow_dir: &'a Path,
    pub file_commands_dir: &'a Path,
    pub workspace_dir: &'a Path,
}

/// Returns `true` when `image` identifies a local Dockerfile path rather than a registry image.
#[must_use]
pub fn is_dockerfile(image: &str) -> bool {
    if image.len() >= 9 && image[..9].eq_ignore_ascii_case("docker://") {
        return false;
    }
    let normalized = image.replace('\\', "/");
    let file_name = normalized.rsplit('/').next().unwrap_or(&normalized);
    file_name.len() >= 11 && file_name[..11].eq_ignore_ascii_case("dockerfile.")
        || file_name.len() >= 10
            && file_name[file_name.len() - 10..].eq_ignore_ascii_case("dockerfile")
}

/// Formats `docker build` arguments for a container action image.
#[must_use]
pub fn action_build_arguments(tag: &str, dockerfile: &Path, context_dir: &Path) -> String {
    format!(
        "build -t {tag} -f \"{}\" \"{}\"",
        dockerfile.to_string_lossy().replace('"', "\\\""),
        context_dir.to_string_lossy().replace('"', "\\\""),
    )
}

/// Formats `docker run` arguments for a container action step.
#[must_use]
pub fn action_run_arguments(spec: &ActionRunArgs<'_>, selinux: bool) -> String {
    let mut parts = vec![
        "run".to_owned(),
        format!("--name {}", spec.name),
        format!("--label {}", spec.label),
        "--workdir /github/workspace".to_owned(),
        "--rm".to_owned(),
    ];
    let mut has_ci = false;
    for key in spec.env_keys {
        if !key.is_empty() {
            parts.push(format!("-e {}", escape(key)));
            if *key == "CI" {
                has_ci = true;
            }
        }
    }
    parts.push("-e GITHUB_ACTIONS=true".to_owned());
    if !has_ci {
        parts.push("-e CI=true".to_owned());
    }
    if let Some(ep) = spec.entrypoint.filter(|s| !s.is_empty()) {
        parts.push(format!("--entrypoint \"{}\"", ep.replace('"', "\\\"")));
    }
    if let Some(net) = spec.network.filter(|s| !s.is_empty()) {
        parts.push(format!("--network {net}"));
    }
    append_action_mounts(&mut parts, spec, selinux);
    parts.push(spec.image.to_owned());
    if let Some(extra) = spec.args.filter(|s| !s.trim().is_empty()) {
        parts.push(extra.to_owned());
    }
    parts.join(" ")
}

fn append_action_mounts(parts: &mut Vec<String>, spec: &ActionRunArgs<'_>, selinux: bool) {
    let suffix = if selinux { ":z" } else { "" };
    let pairs = [
        (Path::new(DOCKER_SOCKET), DOCKER_SOCKET, false),
        (spec.temp_dir, "/github/runner_temp", true),
        (spec.home_dir, "/github/home", true),
        (spec.workflow_dir, "/github/workflow", true),
        (spec.file_commands_dir, "/github/file_commands", true),
        (spec.workspace_dir, "/github/workspace", true),
    ];
    for (host, container, relabel) in pairs {
        let host_esc = host.to_string_lossy().replace('"', "\\\"");
        let tail = if relabel { suffix } else { "" };
        parts.push(format!("-v \"{host_esc}\":\"{container}\"{tail}"));
    }
}
