//! The argument texts of the runner's docker commands, as its
//! `##[command]` lines and its exit code errors show them
//! (`DockerCommandManager.cs`, `ContainerOperationProvider.cs`).

use crate::command::{Ps, VersionPart};
use crate::container::JobContainer;

/// `$"{command} {options}".Trim()`. .NET trims `Char.IsWhiteSpace`
/// characters; the texts here hold no character on which that set and
/// Rust's `White_Space` differ.
pub(super) fn trimmed(arguments: &str) -> String {
    arguments.trim().to_owned()
}

/// `docker version --format '{{.Server.APIVersion}}'` or the client form
/// (`DockerCommandManager.cs:57`, `:60`).
pub(super) fn version(part: VersionPart) -> String {
    let field = match part {
        VersionPart::Server => "Server",
        VersionPart::Client => "Client",
    };
    format!("version --format '{{{{.{field}.APIVersion}}}}'")
}

/// The `docker ps` calls (`ContainerOperationProvider.cs:76`, `:246`,
/// `:250`).
pub(super) fn ps(query: &Ps) -> String {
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

/// The options of `docker create` for the job container
/// (`DockerCommandManager.cs:110-188`): name, label, working directory,
/// network, the empty `ContainerCreateOptions` (which leaves two spaces),
/// the variables quoted, the watermark as it is, the mounts, the entry
/// point, the image and its arguments.
///
/// `OpenRunner` deviation (not runner behaviour): when `SELinux` enforces,
/// each mount shows the `z` option the bind gets.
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

/// `DockerUtil.CreateEscapedOption("-e", key)` for an empty value, else
/// with `key=value` (`DockerUtil.cs:79-96`).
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

/// `DockerUtil.EscapeString` (`DockerUtil.cs:98-115`): each run of
/// backslashes before a `"` doubles and gains one more (`(\\*)"`), then the
/// run at the end doubles (`(\\+)$`), and the text goes between quotes.
pub(super) fn escape(value: &str) -> String {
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

/// `(\\+)$` replaced with `$1$1`. .NET's `$` also matches before a `\n`
/// that ends the text, so a run there doubles too.
fn double_end_run(text: &str) -> String {
    let body = text.strip_suffix('\n').unwrap_or(text);
    let run = body.len() - body.trim_end_matches('\\').len();
    let mut out = String::with_capacity(text.len() + run);
    out.push_str(body);
    out.push_str(&"\\".repeat(run));
    out.push_str(&text[body.len()..]);
    out
}
