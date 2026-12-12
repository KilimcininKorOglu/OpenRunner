//! The argument texts of the docker commands, as the `##[command]` lines and
//! the exit code errors show them.

use std::path::Path;

use crate::container::{DOCKER_SOCKET, JobContainer};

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

/// The options of `docker create` for the job container: name, label,
/// working directory, network, the empty create options (which leave two
/// spaces), the variables quoted, the watermark as it is, the mounts, the
/// entry point, the image and its arguments. When `SELinux` enforces, each
/// mount shows the `z` option the bind gets.
#[must_use]
pub fn create_arguments(container: &JobContainer, selinux: bool) -> String {
    let mut options = vec![
        format!("--name {}", container.name),
        format!("--label {}", container.label),
    ];
    if !container.workdir.is_empty() {
        options.push(format!("--workdir {}", container.workdir));
    }
    if !container.network.is_empty() {
        options.push(format!("--network {}", container.network));
    }
    options.push(String::new());
    let (variables, watermark) = container.split_env();
    options.extend(variables.iter().map(|entry| variable(entry)));
    options.extend(watermark.iter().map(|entry| format!("-e {entry}")));
    options.extend(container.mounts.iter().map(|mount| {
        let mut volume = format!(
            "-v \"{}\":\"{}\"",
            mount.source.replace('"', "\\\""),
            mount.target.replace('"', "\\\"")
        );
        let bind = mount.bind(selinux);
        let plain = format!("{}:{}", mount.source, mount.target);
        volume.push_str(&bind[plain.len()..]);
        volume
    }));
    options.push("--entrypoint \"tail\"".to_owned());
    options.push(container.image.clone());
    options.push("\"-f\" \"/dev/null\"".to_owned());
    options.join(" ")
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

/// Removes every entry under the mounted workspace in a fallback root container.
pub(super) fn clean_workspace_run_arguments(
    container: &JobContainer,
    host_workspace: &str,
    selinux: bool,
) -> String {
    let suffix = if selinux { ":z" } else { "" };
    format!(
        "run --rm --user 0 --label {} -v \"{}\":\"{}\"{suffix} --entrypoint sh {} -c \"find \\\"$1\\\" -mindepth 1 -maxdepth 1 -exec rm -rf -- {{}} +\" _ {}",
        container.label,
        host_workspace.replace('"', "\\\""),
        container.workdir.replace('"', "\\\""),
        container.image,
        escape(&container.workdir)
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
