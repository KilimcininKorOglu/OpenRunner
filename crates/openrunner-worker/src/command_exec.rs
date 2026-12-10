//! `docker exec` (`DockerCommandManager.cs:303-308`, `StepHost.cs:189`,
//! `:236-288`) as the docker CLI runs it (`cli/command/container/exec.go`):
//! a dummy inspect of the container, the exec create, the start request
//! that switches the connection to the exec's stream, and the exec inspect
//! that gives the exit code.

use reqwest::{Method, Upgraded};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use super::create::{FLAG_ERROR, env_error, env_name, go_list, go_string, looked_up};
use super::logs::inspected;
use super::stdcopy::{Frames, Stream};
use super::{ContainerId, Output, Place, error_text, mismatch, text};
use crate::daemon::{Daemon, DaemonError};
use crate::jsonmessage::{Kind, PullError, Reader, field, first_value, object};

/// What the CLI prints after a flag error (measured: `docker exec -i -e B=2
/// -e =x {id} sh`).
const USAGE: &str = "\n\nUsage:  docker exec [OPTIONS] CONTAINER COMMAND [ARG...]\n\nRun 'docker exec --help' for more information\n";

/// The start request body (`ExecAttach`: no detach, no TTY, no console
/// size), measured.
const START_BODY: &[u8] = br#"{"Detach":false,"Tty":false}"#;

/// The CLI's exit code when the exec inspect cannot reach the engine
/// (`exec.go:207-211`: `StatusError{StatusCode: -1}`, as Linux keeps it).
const DAEMON_GONE: i32 = 255;

/// The size of each read of the stream, the buffer of Go's `io.Copy`.
const READ_SIZE: usize = 32 * 1024;

/// What the runner passes to `docker exec`. Its `Debug` shows the variable
/// names only: the values may hold secrets.
#[derive(Clone, PartialEq, Eq)]
pub struct Exec {
    /// `-i`: the exec's stdin is attached. The runner's steps pass it; its
    /// release check does not.
    pub interactive: bool,
    /// `--workdir`, empty when not given.
    pub workdir: String,
    /// The `-e` values, `NAME=value` or a bare `NAME`.
    pub env: Vec<String>,
    pub container: ContainerId,
    /// The program the exec runs.
    pub program: String,
    /// The program's arguments.
    pub args: Vec<String>,
}

impl std::fmt::Debug for Exec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.env.iter().map(|entry| env_name(entry)).collect();
        f.debug_struct("Exec")
            .field("interactive", &self.interactive)
            .field("workdir", &self.workdir)
            .field("env", &names)
            .field("container", &self.container)
            .field("program", &self.program)
            .field("args", &self.args)
            .finish()
    }
}

impl Exec {
    /// The `container.ExecCreateRequest` body, as Go marshals it. `Env`
    /// keeps the `-e` values in their order, repeats included
    /// (`opts.ReadKVEnvStrings`), each bare name with the value `lookup`
    /// gives.
    fn body(&self, lookup: &dyn Fn(&str) -> Option<String>) -> Vec<u8> {
        let env: Vec<String> = self
            .env
            .iter()
            .map(|value| looked_up(value, lookup))
            .collect();
        let mut command = Vec::with_capacity(self.args.len() + 1);
        command.push(self.program.clone());
        command.extend_from_slice(&self.args);
        let mut out = String::from(r#"{"User":"","Privileged":false,"Tty":false,"AttachStdin":"#);
        out.push_str(if self.interactive { "true" } else { "false" });
        out.push_str(r#","AttachStderr":true,"AttachStdout":true,"DetachKeys":"","Env":"#);
        go_list(&mut out, &env);
        out.push_str(r#","WorkingDir":"#);
        go_string(&mut out, &self.workdir);
        out.push_str(r#","Cmd":"#);
        go_list(&mut out, &command);
        out.push('}');
        out.into_bytes()
    }
}

/// `docker exec` for `spec`. The runner logs each line of both output
/// streams as it comes (`StepHost.cs:262-269`), so each part of the exec's
/// output goes to `out` with its stream as the CLI writes it; the returned
/// [`Output`] holds the CLI's own error text and the exit code, and its
/// stdout stays empty. `lookup` gives the value of a bare `-e NAME`, as the
/// CLI's environment does.
///
/// The CLI sends any exec id the engine names; `OpenRunner` refuses one
/// outside the characters of a [`ContainerId`] (deviation, not runner
/// behaviour).
pub async fn exec(
    daemon: &Daemon,
    spec: &Exec,
    lookup: &dyn Fn(&str) -> Option<String>,
    out: &mut dyn FnMut(Stream, &[u8]),
) -> Output {
    if let Some(error) = env_error(&spec.env, USAGE) {
        return Output {
            stdout: Vec::new(),
            stderr: error.into_bytes(),
            code: FLAG_ERROR,
        };
    }
    if let Err(output) = inspect(daemon, &spec.container).await {
        return output;
    }
    let id = match create(daemon, spec, lookup).await {
        Ok(id) => id,
        Err(output) => return output,
    };
    let path = format!("/exec/{id}/start");
    let connection = match daemon.switch(&path, START_BODY.to_vec()).await {
        Ok(connection) => connection,
        Err(error) => return Output::failed(Vec::new(), &error_text(&error)),
    };
    if let Err(text) = stream(connection, out).await {
        return Output::failed(Vec::new(), &text);
    }
    exit_status(daemon, &id).await
}

/// The dummy `ContainerInspect` that puts "no such container" first
/// (`exec.go:96-102`). Its answer is decoded and dropped; the exec create
/// names the container as the runner passed it.
async fn inspect(daemon: &Daemon, id: &ContainerId) -> Result<(), Output> {
    let fail = |text: &[u8]| Output::failed(Vec::new(), text);
    let body = daemon
        .get(&format!("/containers/{id}/json"), &[])
        .await
        .map_err(|error| fail(&error_text(&error)))?;
    inspected(&body).map_err(|error| fail(error.to_string().as_bytes()))?;
    Ok(())
}

/// `ExecCreate`, and the exec id it names.
async fn create(
    daemon: &Daemon,
    spec: &Exec,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<ContainerId, Output> {
    let fail = |text: &[u8]| Output::failed(Vec::new(), text);
    let path = format!("/containers/{}/exec", spec.container);
    let body = daemon
        .read(Method::POST, &path, &[], Some(spec.body(lookup)))
        .await
        .map_err(|error| fail(&error_text(&error)))?;
    let id = exec_id(&body).map_err(|error| fail(error.to_string().as_bytes()))?;
    if id.is_empty() {
        return Err(fail(b"exec ID empty"));
    }
    ContainerId::new(&id).map_err(|error| fail(error.to_string().as_bytes()))
}

/// `Id` of `common.IDResponse`.
fn exec_id(body: &[u8]) -> Result<String, PullError> {
    let mut reader = Reader::new(first_value(body)?);
    let mut id = String::new();
    match reader.kind()? {
        Kind::Null => {}
        Kind::Object => object(&mut reader, |reader, key| {
            if field(key, &["Id"]).is_some() {
                text(reader, &mut id, &Place::Field("IDResponse.Id"))
            } else {
                reader.skip()
            }
        })?,
        kind => return Err(mismatch(kind, &Place::Root, "common.IDResponse")),
    }
    Ok(id)
}

/// The exec's output: the CLI's input side closes at once, as the runner
/// gives the CLI no input, then the frames are split until the engine
/// closes.
async fn stream(
    mut connection: Upgraded,
    out: &mut dyn FnMut(Stream, &[u8]),
) -> Result<(), Vec<u8>> {
    // The CLI only logs a failed close at debug level and goes on reading
    // (`hijack.go:194-196`).
    if let Err(error) = connection.shutdown().await {
        drop(error);
    }
    let mut frames = Frames::default();
    let mut buffer = vec![0; READ_SIZE];
    loop {
        let read = connection
            .read(&mut buffer)
            .await
            .map_err(|error| error.to_string().into_bytes())?;
        if read == 0 {
            return Ok(());
        }
        frames.push(&buffer[..read], out)?;
    }
}

/// `getExecExitStatus`: the exit code of the exec inspect, as the CLI
/// exits with it.
async fn exit_status(daemon: &Daemon, id: &ContainerId) -> Output {
    let body = match daemon.get(&format!("/exec/{id}/json"), &[]).await {
        Ok(body) => body,
        Err(DaemonError::Unreachable(_)) => {
            return Output {
                code: DAEMON_GONE,
                ..Output::default()
            };
        }
        Err(error) => return Output::failed(Vec::new(), &error_text(&error)),
    };
    match exit_code(&body) {
        Ok(code) => Output {
            code: process_code(code.unwrap_or(0)),
            ..Output::default()
        },
        Err(error) => Output::failed(Vec::new(), error.to_string().as_bytes()),
    }
}

/// The code a process that exits with `code` leaves on Linux: its low byte
/// (measured: 256 gives 0, -1 gives 255).
fn process_code(code: i64) -> i32 {
    i32::from(code.to_le_bytes()[0])
}

/// The `ExitCode` pointer of `container.ExecInspectResponse`: `null` drops
/// it, a later key replaces it.
fn exit_code(body: &[u8]) -> Result<Option<i64>, PullError> {
    let mut reader = Reader::new(first_value(body)?);
    let mut code = None;
    match reader.kind()? {
        Kind::Null => {}
        Kind::Object => object(&mut reader, |reader, key| {
            if field(key, &["ExitCode"]).is_some() {
                exit_field(reader, &mut code)
            } else {
                reader.skip()
            }
        })?,
        kind => {
            return Err(mismatch(
                kind,
                &Place::Root,
                "container.ExecInspectResponse",
            ));
        }
    }
    Ok(code)
}

/// A Go `*int` field; a number it cannot hold names its text.
fn exit_field(reader: &mut Reader<'_>, code: &mut Option<i64>) -> Result<(), PullError> {
    let path = "ExecInspectResponse.ExitCode";
    match reader.kind()? {
        Kind::Null => {
            *code = None;
            reader.skip()
        }
        Kind::Number => {
            let number = reader.number()?;
            let parsed = number.parse().map_err(|_| {
                PullError::Cli(format!(
                    "json: cannot unmarshal number {number} into Go struct field {path} of type int"
                ))
            })?;
            *code = Some(parsed);
            Ok(())
        }
        kind => Err(mismatch(kind, &Place::Field(path), "int")),
    }
}

#[cfg(test)]
#[path = "command_exec_tests.rs"]
mod tests;
