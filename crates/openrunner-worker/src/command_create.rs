//! `docker create` (`DockerCommandManager.cs:110-191`): the body the CLI
//! sends, its pull of a missing image, and what it prints.
//!
//! The CLI builds `Env` and `Binds` from Go maps, so their order changes
//! from run to run (measured). `OpenRunner` sends them in the runner's
//! order, a repeated entry at its first place (deviation, not runner
//! behaviour). The CLI also adds the proxies of its docker config to `Env`
//! (`ParseProxyConfig`) and checks each `-v` with `volumespec.Parse`;
//! `OpenRunner` reads no docker config and sends the binds as they are
//! (deviation, not runner behaviour).

use reqwest::Method;

use super::{Output, Place, error_text, image_create, mismatch, text, text_list};
use crate::container::JobContainer;
use crate::daemon::{Daemon, DaemonError};
use crate::jsonmessage::{
    Kind, PullError, Reader, field, first_value, object, push_hex, quote_bytes,
};
use crate::reference::{self, Missing};

/// The entry point and its arguments the runner gives the job container
/// (`ContainerOperationProvider.cs:324-325`).
const JOB_ENTRYPOINT: &str = "tail";
const JOB_ARGS: [&str; 2] = ["-f", "/dev/null"];

/// What the runner passes to `docker create`. Its `Debug` shows the
/// variable names only: the values hold proxy credentials.
#[derive(Clone, PartialEq, Eq)]
pub struct Create {
    /// `--name`.
    pub name: String,
    /// `--label`.
    pub label: String,
    /// `--workdir`.
    pub workdir: String,
    /// `--network`.
    pub network: String,
    /// The `-e` values, `NAME=value` or a bare `NAME`.
    pub env: Vec<String>,
    /// The `-v` values, each `source:target` with its options.
    pub binds: Vec<String>,
    /// `--entrypoint`.
    pub entrypoint: String,
    pub image: String,
    /// The arguments after the image.
    pub args: Vec<String>,
}

impl std::fmt::Debug for Create {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.env.iter().map(|entry| env_name(entry)).collect();
        f.debug_struct("Create")
            .field("name", &self.name)
            .field("label", &self.label)
            .field("workdir", &self.workdir)
            .field("network", &self.network)
            .field("env", &names)
            .field("binds", &self.binds)
            .field("entrypoint", &self.entrypoint)
            .field("image", &self.image)
            .field("args", &self.args)
            .finish()
    }
}

impl Create {
    /// The job container as the runner creates it, its binds relabelled
    /// for `SELinux` when `selinux` is set.
    #[must_use]
    pub fn job(container: &JobContainer, selinux: bool) -> Self {
        Self {
            name: container.name.clone(),
            label: container.label.clone(),
            workdir: container.workdir.clone(),
            network: container.network.clone(),
            env: container.env.clone(),
            binds: container
                .mounts
                .iter()
                .map(|mount| mount.bind(selinux))
                .collect(),
            entrypoint: JOB_ENTRYPOINT.to_owned(),
            image: container.image.clone(),
            args: JOB_ARGS.map(str::to_owned).to_vec(),
        }
    }

    /// The `container.CreateRequest` body, as Go marshals it.
    fn body(&self, lookup: &dyn Fn(&str) -> Option<String>) -> Vec<u8> {
        let env = docker_env(&self.env, lookup);
        let binds = unique(&self.binds);
        let entrypoint: &[String] = if self.entrypoint.is_empty() {
            &[]
        } else {
            std::slice::from_ref(&self.entrypoint)
        };
        let mut out = String::from(
            r#"{"Hostname":"","Domainname":"","User":"","AttachStdin":false,"AttachStdout":true,"AttachStderr":true,"Tty":false,"OpenStdin":false,"StdinOnce":false,"Env":"#,
        );
        go_list(&mut out, &env);
        out.push_str(r#","Cmd":"#);
        go_list(&mut out, &self.args);
        out.push_str(r#","Image":"#);
        go_string(&mut out, &self.image);
        out.push_str(r#","Volumes":{},"WorkingDir":"#);
        go_string(&mut out, &self.workdir);
        out.push_str(r#","Entrypoint":"#);
        go_list(&mut out, entrypoint);
        out.push_str(r#","Labels":{"#);
        go_string(&mut out, &self.label);
        out.push_str(r#":""},"HostConfig":{"Binds":"#);
        go_list(&mut out, &binds);
        out.push_str(r#","ContainerIDFile":"","LogConfig":{"Type":"","Config":{}},"NetworkMode":"#);
        go_string(&mut out, &self.network);
        out.push_str(HOST_CONFIG_REST);
        out.into_bytes()
    }
}

/// The `HostConfig` fields after `NetworkMode` and the networking config,
/// none of which the runner sets.
const HOST_CONFIG_REST: &str = r#","PortBindings":{},"RestartPolicy":{"Name":"no","MaximumRetryCount":0},"AutoRemove":false,"VolumeDriver":"","VolumesFrom":null,"ConsoleSize":[0,0],"CapAdd":null,"CapDrop":null,"CgroupnsMode":"","Dns":null,"DnsOptions":[],"DnsSearch":[],"ExtraHosts":null,"GroupAdd":null,"IpcMode":"","Cgroup":"","Links":null,"OomScoreAdj":0,"PidMode":"","Privileged":false,"PublishAllPorts":false,"ReadonlyRootfs":false,"SecurityOpt":null,"UTSMode":"","UsernsMode":"","ShmSize":0,"Isolation":"","CpuShares":0,"Memory":0,"NanoCpus":0,"CgroupParent":"","BlkioWeight":0,"BlkioWeightDevice":[],"BlkioDeviceReadBps":[],"BlkioDeviceWriteBps":[],"BlkioDeviceReadIOps":[],"BlkioDeviceWriteIOps":[],"CpuPeriod":0,"CpuQuota":0,"CpuRealtimePeriod":0,"CpuRealtimeRuntime":0,"CpusetCpus":"","CpusetMems":"","Devices":[],"DeviceCgroupRules":null,"DeviceRequests":null,"MemoryReservation":0,"MemorySwap":0,"MemorySwappiness":-1,"OomKillDisable":false,"PidsLimit":0,"Ulimits":null,"CpuCount":0,"CpuPercent":0,"IOMaximumIOps":0,"IOMaximumBandwidth":0,"MaskedPaths":null,"ReadonlyPaths":null},"NetworkingConfig":{"EndpointsConfig":{}}}"#;

/// The `Env` the CLI makes of the `-e` values (`opts.ValidateEnv`, then
/// `ParseProxyConfig`'s map): a bare name takes the value `lookup` gives
/// and stays bare without one, and the last value of a name wins.
pub fn docker_env(values: &[String], lookup: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    let mut env: Vec<String> = Vec::new();
    for value in values {
        let entry = looked_up(value, lookup);
        match env
            .iter_mut()
            .find(|known| env_name(known) == env_name(&entry))
        {
            Some(known) => *known = entry,
            None => env.push(entry),
        }
    }
    env
}

/// A `-e` value as `opts.ValidateEnv` reads it: a bare name takes the
/// value `lookup` gives and stays bare without one.
pub(super) fn looked_up(value: &str, lookup: &dyn Fn(&str) -> Option<String>) -> String {
    if value.contains('=') {
        return value.to_owned();
    }
    lookup(value).map_or_else(|| value.to_owned(), |found| format!("{value}={found}"))
}

pub(super) fn env_name(entry: &str) -> &str {
    entry.split_once('=').map_or(entry, |(name, _)| name)
}

/// The values without repeats, each at its first place.
fn unique(values: &[String]) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    for value in values {
        if !seen.contains(value) {
            seen.push(value.clone());
        }
    }
    seen
}

/// A Go `[]string`: `null` when empty, as the CLI's nil slices are.
pub(super) fn go_list(out: &mut String, values: &[String]) {
    if values.is_empty() {
        out.push_str("null");
        return;
    }
    out.push('[');
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        go_string(out, value);
    }
    out.push(']');
}

/// A Go `encoding/json` string with HTML escaping (measured): `"` and `\`
/// get a backslash, `\b`, `\f`, `\n`, `\r` and `\t` their short form, the
/// other control characters, `<`, `>`, `&`, U+2028 and U+2029 a `\u`
/// escape; everything else, DEL included, stays as it is.
pub(super) fn go_string(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        if let Some(short) = short_escape(ch) {
            out.push_str(short);
        } else if matches!(
            ch,
            '\0'..='\u{1f}' | '<' | '>' | '&' | '\u{2028}' | '\u{2029}'
        ) {
            push_hex(out, "\\u", u32::from(ch), 4);
        } else {
            out.push(ch);
        }
    }
    out.push('"');
}

fn short_escape(ch: char) -> Option<&'static str> {
    Some(match ch {
        '"' => "\\\"",
        '\\' => "\\\\",
        '\u{8}' => "\\b",
        '\u{c}' => "\\f",
        '\n' => "\\n",
        '\r' => "\\r",
        '\t' => "\\t",
        _ => return None,
    })
}

/// What the CLI prints after a flag error, and its exit code then
/// (measured: `docker create -e =x busybox:1`).
const USAGE: &str = "\n\nUsage:  docker create [OPTIONS] IMAGE [COMMAND] [ARG...]\n\nRun 'docker create --help' for more information\n";
pub(super) const FLAG_ERROR: i32 = 125;

/// The flag error for the first `-e` value with an empty name
/// (`opts.ValidateEnv`, pflag's `invalid argument %q for %q flag: %v`),
/// followed by the command's `usage`.
pub(super) fn env_error(values: &[String], usage: &str) -> Option<String> {
    let value = values.iter().find(|value| env_name(value).is_empty())?;
    Some(format!(
        "invalid argument {} for \"-e, --env\" flag: invalid environment variable: {value}{usage}",
        quote_bytes(value.as_bytes())
    ))
}

/// `docker create` for `spec` (`create.go` `runCreate`).
///
/// The runner logs each line of the CLI's output as it comes, so stderr
/// goes to `stderr` part by part: the missing image line, the pull, the
/// warnings and the error. The returned [`Output`] holds the id line and
/// the exit code; its stderr stays empty. `lookup` gives the value of a
/// bare `-e NAME`, as the CLI's environment does.
pub async fn create(
    daemon: &Daemon,
    spec: &Create,
    lookup: &dyn Fn(&str) -> Option<String>,
    stderr: &mut dyn FnMut(&[u8]),
) -> Output {
    if let Some(error) = env_error(&spec.env, USAGE) {
        stderr(error.as_bytes());
        return Output {
            code: FLAG_ERROR,
            ..Output::default()
        };
    }
    let missing = match reference::create(&spec.image) {
        Ok(missing) => missing,
        Err(error) => return failed(error.to_string().as_bytes(), stderr),
    };
    let body = spec.body(lookup);
    let mut answer = container_create(daemon, spec, &body).await;
    let not_found = matches!(answer, Err(DaemonError::Refused { code: 404, .. }));
    if let (
        true,
        Missing::Named {
            familiar,
            from_image,
            tag,
        },
    ) = (not_found, &missing)
    {
        stderr(format!("Unable to find image '{familiar}' locally\n").as_bytes());
        if let Err(error) = image_create(daemon, from_image, tag, stderr).await {
            return failed(&error, stderr);
        }
        answer = container_create(daemon, spec, &body).await;
    }
    let body = match answer {
        Ok(body) => body,
        Err(error) => return failed(&error_text(&error), stderr),
    };
    match created(&body) {
        Ok((id, warnings)) => printed(&id, &warnings, stderr),
        Err(error) => failed(error.to_string().as_bytes(), stderr),
    }
}

async fn container_create(
    daemon: &Daemon,
    spec: &Create,
    body: &[u8],
) -> Result<Vec<u8>, DaemonError> {
    daemon
        .read(
            Method::POST,
            "/containers/create",
            &[("name", &spec.name)],
            Some(body.to_vec()),
        )
        .await
}

/// The warnings on stderr, then the id on stdout.
fn printed(id: &str, warnings: &[String], stderr: &mut dyn FnMut(&[u8])) -> Output {
    for warning in warnings {
        stderr(format!("WARNING: {warning}\n").as_bytes());
    }
    Output {
        stdout: format!("{id}\n").into_bytes(),
        ..Output::default()
    }
}

/// The CLI's exit for an error text: the text and a line break on stderr,
/// nothing for an empty text, and exit code 1.
fn failed(error: &[u8], stderr: &mut dyn FnMut(&[u8])) -> Output {
    if !error.is_empty() {
        let mut line = error.to_vec();
        line.push(b'\n');
        stderr(&line);
    }
    Output {
        code: 1,
        ..Output::default()
    }
}

/// `Id` and `Warnings` of `container.CreateResponse`.
fn created(body: &[u8]) -> Result<(String, Vec<String>), PullError> {
    let mut reader = Reader::new(first_value(body)?);
    let mut id = String::new();
    let mut warnings = Vec::new();
    match reader.kind()? {
        Kind::Null => {}
        Kind::Object => object(&mut reader, |reader, key| {
            match field(key, &["Id", "Warnings"]) {
                Some("Id") => text(reader, &mut id, &Place::Field("CreateResponse.Id")),
                Some(_) => text_list(reader, &mut warnings, "CreateResponse.Warnings"),
                None => reader.skip(),
            }
        })?,
        kind => return Err(mismatch(kind, &Place::Root, "container.CreateResponse")),
    }
    Ok((id, warnings))
}

#[cfg(test)]
#[path = "command_create_tests.rs"]
mod tests;
