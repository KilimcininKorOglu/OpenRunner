//! The docker commands of a job: the engine requests sent for them and the
//! text printed for the answers, with the exit code.
//!
//! The expected requests and texts are in
//! `tests/fixtures/docker/command-answers.jsonl`. A success body is read as
//! a JSON stream into a typed answer: only the first value counts, keys
//! match without regard to case, the last key wins, and a `null` leaves a
//! field as it was. Only the fields that are printed are read; the other
//! fields of an answer are skipped.

use std::fmt;

use reqwest::Method;

use crate::api::ApiVersion;
use crate::daemon::{ANSWER_LIMIT, Daemon, DaemonError};
use crate::engine::version_output;
use crate::jsonmessage::{Kind, PullDisplay, PullError, Reader, field, first_value, object};
use crate::reference::{self, DEFAULT_TAG_LINE};

#[path = "command_create.rs"]
mod create;

pub use create::{Create, create, docker_env};

#[path = "command_stdcopy.rs"]
mod stdcopy;

pub use stdcopy::Stream;

#[path = "command_logs.rs"]
mod logs;

pub use logs::logs;

#[path = "command_exec.rs"]
mod exec;

pub use exec::{Exec, exec};

/// What a docker command printed and the code it exited with.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Output {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub code: i32,
}

impl Output {
    fn printed(stdout: Vec<u8>) -> Self {
        Self {
            stdout,
            stderr: Vec::new(),
            code: 0,
        }
    }

    /// The error and a line break go to stderr and the exit code is 1.
    fn failed(stdout: Vec<u8>, error: &[u8]) -> Self {
        let mut stderr = error.to_vec();
        stderr.push(b'\n');
        Self {
            stdout,
            stderr,
            code: 1,
        }
    }
}

/// A name `OpenRunner` refuses to send to the engine.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("the docker object name {0:?} holds a character OpenRunner does not send to the engine")]
pub struct BadName(String);

/// A container id or name. It starts with an ASCII letter or digit and
/// holds only those, `_`, `.` and `-`, so it needs no escaping in a path or
/// in a filter. Any other text is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerId(String);

impl ContainerId {
    /// # Errors
    ///
    /// [`BadName`] for a text outside the characters above.
    pub fn new(text: &str) -> Result<Self, BadName> {
        plain_name(text).map(|()| Self(text.to_owned()))
    }
}

impl fmt::Display for ContainerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A network name or a label, held to the characters of a [`ContainerId`],
/// so it needs no escaping in a path, a filter or a JSON body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Name(String);

impl Name {
    /// # Errors
    ///
    /// [`BadName`] for a text outside the characters of a [`ContainerId`].
    pub fn new(text: &str) -> Result<Self, BadName> {
        plain_name(text).map(|()| Self(text.to_owned()))
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn plain_name(text: &str) -> Result<(), BadName> {
    let starts = text
        .bytes()
        .next()
        .is_some_and(|byte| byte.is_ascii_alphanumeric());
    let rest = text
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte));
    if starts && rest {
        Ok(())
    } else {
        Err(BadName(text.to_owned()))
    }
}

/// The part of `docker version --format` that is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionPart {
    /// `'{{.Server.APIVersion}}'`: the engine's version from its answer.
    Server,
    /// `'{{.Client.APIVersion}}'`: the version the client settled after
    /// the ping. The engine is asked all the same, and its failure fails
    /// the command.
    Client,
}

/// `docker version --format '{{.Server.APIVersion}}'` or the client form.
pub async fn version(daemon: &Daemon, part: VersionPart) -> Output {
    let answer = daemon.get("/version", &[]).await;
    version_answer(answer, part, daemon.version())
}

fn version_answer(
    answer: Result<Vec<u8>, DaemonError>,
    part: VersionPart,
    client: ApiVersion,
) -> Output {
    let server = answer
        .map_err(|error| error_text(&error))
        .and_then(|body| server_version(&body).map_err(|error| error.to_string().into_bytes()));
    let stdout = match (part, &server) {
        (VersionPart::Server, Ok(version)) => version_output(version),
        // The template stops at the server part the engine did not give.
        (VersionPart::Server, Err(_)) => "'\n".to_owned(),
        (VersionPart::Client, _) => version_output(&client.to_string()),
    };
    match server {
        Ok(_) => Output::printed(stdout.into_bytes()),
        Err(error) => Output::failed(stdout.into_bytes(), &error),
    }
}

/// `ApiVersion` of the engine's version answer.
fn server_version(body: &[u8]) -> Result<String, PullError> {
    let mut reader = Reader::new(first_value(body)?);
    let mut version = String::new();
    match reader.kind()? {
        Kind::Null => {}
        // The error names the field by its tag, not by the key it read.
        Kind::Object => object(&mut reader, |reader, key| {
            match field(key, &["ApiVersion"]) {
                Some(name) => text(
                    reader,
                    &mut version,
                    &Place::Field(&format!("VersionResponse.{name}")),
                ),
                None => reader.skip(),
            }
        })?,
        kind => return Err(mismatch(kind, &Place::Root, "system.VersionResponse")),
    }
    Ok(version)
}

/// The `docker ps` calls of a job, all with `--all` and `--no-trunc`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ps {
    /// `--quiet --filter "label={label}"`: the ids of the containers an
    /// earlier job left.
    Label(String),
    /// `--filter id={id} --filter status=running --format "{{.ID}}
    /// {{.Status}}"`: the job container while it runs.
    Running(ContainerId),
    /// `--filter id={id} --format "{{.ID}} {{.Status}}"`: the job container
    /// in any state.
    Any(ContainerId),
}

impl Ps {
    /// The listing of the containers with `label`.
    ///
    /// # Errors
    ///
    /// [`BadName`] as for a [`ContainerId`].
    pub fn label(label: &str) -> Result<Self, BadName> {
        plain_name(label).map(|()| Self::Label(label.to_owned()))
    }

    /// The `filters` query: a JSON object with its keys in sorted order.
    fn filters(&self) -> String {
        match self {
            Self::Label(label) => format!(r#"{{"label":{{"{label}":true}}}}"#),
            Self::Running(id) => format!(r#"{{"id":{{"{id}":true}},"status":{{"running":true}}}}"#),
            Self::Any(id) => format!(r#"{{"id":{{"{id}":true}}}}"#),
        }
    }

    /// One line for a container.
    fn line(&self, summary: &Summary, out: &mut Vec<u8>) {
        out.extend_from_slice(summary.id.as_bytes());
        if !matches!(self, Self::Label(_)) {
            out.push(b' ');
            out.extend_from_slice(summary.status.as_bytes());
        }
        out.push(b'\n');
    }
}

/// `docker ps` for `query`.
pub async fn ps(daemon: &Daemon, query: &Ps) -> Output {
    let filters = query.filters();
    let answer = daemon
        .get("/containers/json", &[("all", "1"), ("filters", &filters)])
        .await;
    ps_answer(answer, query)
}

fn ps_answer(answer: Result<Vec<u8>, DaemonError>, query: &Ps) -> Output {
    let body = match answer {
        Ok(body) => body,
        Err(error) => return Output::failed(Vec::new(), &error_text(&error)),
    };
    match containers(&body) {
        Ok(list) => {
            let mut stdout = Vec::new();
            for summary in &list {
                query.line(summary, &mut stdout);
            }
            Output::printed(stdout)
        }
        Err(error) => Output::failed(Vec::new(), error.to_string().as_bytes()),
    }
}

/// The two fields of a listed container that the formats print.
#[derive(Debug, Default)]
struct Summary {
    id: String,
    status: String,
}

/// The list of containers the engine answers.
fn containers(body: &[u8]) -> Result<Vec<Summary>, PullError> {
    let mut reader = Reader::new(first_value(body)?);
    let mut list = Vec::new();
    match reader.kind()? {
        Kind::Null => {}
        Kind::Array => array(&mut reader, |reader, index| {
            list.push(summary(reader, index)?);
            Ok(())
        })?,
        kind => return Err(mismatch(kind, &Place::Root, "[]container.Summary")),
    }
    Ok(list)
}

fn summary(reader: &mut Reader<'_>, index: usize) -> Result<Summary, PullError> {
    let mut summary = Summary::default();
    match reader.kind()? {
        Kind::Null => reader.skip()?,
        Kind::Object => object(reader, |reader, key| {
            let Some(name) = field(key, &["Id", "Status"]) else {
                return reader.skip();
            };
            let place = Place::Field(&format!(".{index}.{name}"));
            let target = if name == "Id" {
                &mut summary.id
            } else {
                &mut summary.status
            };
            text(reader, target, &place)
        })?,
        kind => {
            let place = format!(".{index}");
            return Err(mismatch(kind, &Place::Element(&place), "container.Summary"));
        }
    }
    Ok(summary)
}

/// `docker inspect --format "{{range .Config.Env}}{{println .}}{{end}}"`
/// for a container.
///
/// Only the container is asked for; a missing one prints the text of a
/// missing object.
pub async fn inspect_env(daemon: &Daemon, id: &ContainerId) -> Output {
    let answer = daemon.get(&format!("/containers/{id}/json"), &[]).await;
    inspect_answer(answer, id)
}

fn inspect_answer(answer: Result<Vec<u8>, DaemonError>, id: &ContainerId) -> Output {
    // The output ends with a line break whatever happens.
    let newline = b"\n".to_vec();
    let body = match answer {
        Ok(body) => body,
        Err(DaemonError::Refused { code: 404, .. }) => {
            return Output::failed(newline, format!("error: no such object: {id}").as_bytes());
        }
        Err(error) => return Output::failed(newline, &error_text(&error)),
    };
    match config_env(&body) {
        Ok(Some(env)) => {
            let mut stdout = Vec::new();
            for entry in env {
                stdout.extend_from_slice(entry.as_bytes());
                stdout.push(b'\n');
            }
            stdout.push(b'\n');
            Output::printed(stdout)
        }
        Ok(None) => Output::failed(newline, template_error(&body).as_bytes()),
        Err(error) => Output::failed(newline, error.to_string().as_bytes()),
    }
}

/// `Config.Env` of the engine's inspect answer; `None` when `Config` is
/// `null`.
fn config_env(body: &[u8]) -> Result<Option<Vec<String>>, PullError> {
    let mut reader = Reader::new(first_value(body)?);
    let mut config = None;
    match reader.kind()? {
        Kind::Null => {}
        Kind::Object => object(&mut reader, |reader, key| {
            if field(key, &["Config"]).is_some() {
                config_field(reader, &mut config, "InspectResponse.Config")
            } else {
                reader.skip()
            }
        })?,
        kind => return Err(mismatch(kind, &Place::Root, "container.InspectResponse")),
    }
    Ok(config)
}

/// A pointer field: an object fills the struct already there, `null` drops
/// it.
fn config_field(
    reader: &mut Reader<'_>,
    config: &mut Option<Vec<String>>,
    path: &str,
) -> Result<(), PullError> {
    match reader.kind()? {
        Kind::Null => {
            *config = None;
            reader.skip()
        }
        Kind::Object => {
            let env = config.get_or_insert_default();
            object(reader, |reader, key| {
                if field(key, &["Env"]).is_some() {
                    text_list(reader, env, &format!("{path}.Env"))
                } else {
                    reader.skip()
                }
            })
        }
        kind => Err(mismatch(kind, &Place::Field(path), "container.Config")),
    }
}

/// A list of texts; `null` makes it absent and an element `null` an empty
/// text.
fn text_list(reader: &mut Reader<'_>, list: &mut Vec<String>, path: &str) -> Result<(), PullError> {
    match reader.kind()? {
        Kind::Null => {
            list.clear();
            reader.skip()
        }
        Kind::Array => {
            list.clear();
            array(reader, |reader, index| {
                let mut entry = String::new();
                text(
                    reader,
                    &mut entry,
                    &Place::Element(&format!("{path}.{index}")),
                )?;
                list.push(entry);
                Ok(())
            })
        }
        kind => Err(mismatch(kind, &Place::Field(path), "[]string")),
    }
}

/// A `bool` struct field; `null` leaves it as it was.
fn boolean(reader: &mut Reader<'_>, target: &mut bool, path: &str) -> Result<(), PullError> {
    match reader.kind()? {
        Kind::Bool => {
            *target = reader.peek()? == b't';
            reader.skip()
        }
        Kind::Null => reader.skip(),
        kind => Err(mismatch(kind, &Place::Field(path), "bool")),
    }
}

/// The error of the template once the typed answer has no `Config`: the
/// template runs again on the raw JSON as a map, where the key must be
/// `Config` exactly. A raw `Config` that is not `null` while the typed one
/// is absent (a key in another case came later) is not run through a
/// template.
fn template_error(body: &[u8]) -> String {
    let reason = match raw_config(body) {
        Ok(RawConfig::NoData) => r#"nil data; no entry for key "Config""#,
        Ok(RawConfig::Missing) => r#"map has no entry for key "Config""#,
        Ok(RawConfig::Null) => "nil pointer evaluating interface {}.Env",
        Ok(RawConfig::Other) | Err(_) => "OpenRunner does not run the template on this answer",
    };
    format!(r#"template parsing error: template: :1:15: executing "" at <.Config.Env>: {reason}"#)
}

enum RawConfig {
    NoData,
    Missing,
    Null,
    Other,
}

fn raw_config(body: &[u8]) -> Result<RawConfig, PullError> {
    let mut reader = Reader::new(first_value(body)?);
    if reader.kind()? == Kind::Null {
        return Ok(RawConfig::NoData);
    }
    let mut found = RawConfig::Missing;
    object(&mut reader, |reader, key| {
        if key == "Config" {
            found = if reader.kind()? == Kind::Null {
                RawConfig::Null
            } else {
                RawConfig::Other
            };
        }
        reader.skip()
    })?;
    Ok(found)
}

/// `docker start {id}`. The answer body is not read; 204 and 304 both
/// print the id.
pub async fn start(daemon: &Daemon, id: &ContainerId) -> Output {
    let path = format!("/containers/{id}/start");
    match daemon.send(Method::POST, &path, &[], None).await {
        Ok(_) => Output::printed(format!("{id}\n").into_bytes()),
        Err(error) => {
            let mut text = error_text(&error);
            text.extend_from_slice(format!("\nfailed to start containers: {id}").as_bytes());
            Output::failed(Vec::new(), &text)
        }
    }
}

/// `docker rm --force {id}`. A missing
/// container prints nothing and exits 0.
pub async fn rm(daemon: &Daemon, id: &ContainerId) -> Output {
    let path = format!("/containers/{id}");
    match daemon
        .send(Method::DELETE, &path, &[("force", "1")], None)
        .await
    {
        Ok(_) => Output::printed(format!("{id}\n").into_bytes()),
        Err(DaemonError::Refused { code: 404, .. }) => Output::default(),
        Err(error) => Output::failed(Vec::new(), &error_text(&error)),
    }
}

/// The `X-Registry-Auth` value for no credentials: `{}` in base64url.
const NO_CREDENTIALS: &str = "e30=";

/// `docker pull {image}`.
///
/// Each part of the output goes to `stdout` as it is printed, so the
/// caller can log each line as it comes; the returned [`Output`] holds
/// stderr and the exit code, and its stdout stays empty.
///
/// No docker config is read: the request carries the value for no
/// credentials.
pub async fn pull(daemon: &Daemon, image: &str, stdout: &mut dyn FnMut(&[u8])) -> Output {
    let wanted = match reference::pull(image) {
        Ok(wanted) => wanted,
        Err(error) => return Output::failed(Vec::new(), error.to_string().as_bytes()),
    };
    if wanted.default_tag {
        stdout(format!("{DEFAULT_TAG_LINE}\n").as_bytes());
    }
    match image_create(daemon, &wanted.from_image, &wanted.tag, stdout).await {
        Ok(()) => {
            stdout(format!("{}\n", wanted.reference).as_bytes());
            Output::default()
        }
        Err(error) => ended(&error),
    }
}

/// `POST /images/create` for `from_image` and `tag`, the answer shown part
/// by part as it is printed. The error is the printed error text; it may
/// be empty.
///
/// A message past [`ANSWER_LIMIT`] is refused. The whole answer has no
/// limit.
async fn image_create(
    daemon: &Daemon,
    from_image: &str,
    tag: &str,
    stdout: &mut dyn FnMut(&[u8]),
) -> Result<(), Vec<u8>> {
    let query = [("fromImage", from_image), ("tag", tag)];
    let headers = [("X-Registry-Auth", NO_CREDENTIALS)];
    let mut response = daemon
        .send_with(Method::POST, "/images/create", &query, &headers, None)
        .await
        .map_err(|error| error_text(&error))?;
    let mut display = PullDisplay::new();
    let mut shown = String::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| error_text(&DaemonError::Transport(error)))?
    {
        let read = display.push(&chunk, &mut shown);
        flush(&mut shown, stdout);
        read.map_err(|error| error.to_string().into_bytes())?;
        if display.held() > ANSWER_LIMIT {
            return Err(error_text(&DaemonError::TooLarge));
        }
    }
    let read = display.finish(&mut shown);
    flush(&mut shown, stdout);
    read.map_err(|error| error.to_string().into_bytes())
}

/// Hands what the display printed to `stdout`.
fn flush(shown: &mut String, stdout: &mut dyn FnMut(&[u8])) {
    if !shown.is_empty() {
        stdout(shown.as_bytes());
        shown.clear();
    }
}

/// The exit for an error text; an empty text prints nothing.
fn ended(error: &[u8]) -> Output {
    if error.is_empty() {
        Output {
            code: 1,
            ..Output::default()
        }
    } else {
        Output::failed(Vec::new(), error)
    }
}

/// `docker network prune --force --filter "label={label}"`.
pub async fn network_prune(daemon: &Daemon, label: &Name) -> Output {
    let filters = format!(r#"{{"label":{{"{label}":true}}}}"#);
    let answer = daemon
        .read(
            Method::POST,
            "/networks/prune",
            &[("filters", &filters)],
            None,
        )
        .await;
    let body = match answer {
        Ok(body) => body,
        Err(error) => return Output::failed(Vec::new(), &error_text(&error)),
    };
    match deleted_networks(&body) {
        Ok(names) if names.is_empty() => Output::default(),
        Ok(names) => {
            let mut stdout = b"Deleted Networks:\n".to_vec();
            for name in names {
                stdout.extend_from_slice(name.as_bytes());
                stdout.push(b'\n');
            }
            stdout.push(b'\n');
            Output::printed(stdout)
        }
        Err(error) => {
            let text = format!("Error retrieving network prune report: {error}");
            Output::failed(Vec::new(), text.as_bytes())
        }
    }
}

/// `NetworksDeleted` of the engine's prune answer.
fn deleted_networks(body: &[u8]) -> Result<Vec<String>, PullError> {
    let mut reader = Reader::new(first_value(body)?);
    let mut names = Vec::new();
    match reader.kind()? {
        Kind::Null => {}
        Kind::Object => object(&mut reader, |reader, key| {
            match field(key, &["NetworksDeleted"]) {
                Some(name) => text_list(reader, &mut names, &format!("PruneReport.{name}")),
                None => reader.skip(),
            }
        })?,
        kind => return Err(mismatch(kind, &Place::Root, "network.PruneReport")),
    }
    Ok(names)
}

/// `docker network create --label {label} {network}`
/// The body matches the recorded request byte for byte.
pub async fn network_create(daemon: &Daemon, label: &Name, network: &Name) -> Output {
    let body = format!(
        r#"{{"Name":"{network}","Driver":"bridge","Scope":"","IPAM":{{"Driver":"default","Options":{{}},"Config":[]}},"Internal":false,"Attachable":false,"Ingress":false,"ConfigOnly":false,"ConfigFrom":null,"Options":{{}},"Labels":{{"{label}":""}}}}"#
    );
    let answer = daemon
        .read(
            Method::POST,
            "/networks/create",
            &[],
            Some(body.into_bytes()),
        )
        .await;
    let body = match answer {
        Ok(body) => body,
        Err(error) => return Output::failed(Vec::new(), &error_text(&error)),
    };
    match network_id(&body) {
        Ok(id) => Output::printed(format!("{id}\n").into_bytes()),
        Err(error) => Output::failed(Vec::new(), error.to_string().as_bytes()),
    }
}

/// `Id` of the engine's network create answer; `Warning` is not read.
fn network_id(body: &[u8]) -> Result<String, PullError> {
    let mut reader = Reader::new(first_value(body)?);
    let mut id = String::new();
    match reader.kind()? {
        Kind::Null => {}
        Kind::Object => object(&mut reader, |reader, key| match field(key, &["Id"]) {
            Some(name) => text(
                reader,
                &mut id,
                &Place::Field(&format!("CreateResponse.{name}")),
            ),
            None => reader.skip(),
        })?,
        kind => return Err(mismatch(kind, &Place::Root, "network.CreateResponse")),
    }
    Ok(id)
}

/// The question printed before an ingress network is removed.
const INGRESS_WARNING: &str = "WARNING! Before removing the routing-mesh network, make sure all the nodes in your swarm run the same docker engine version. Otherwise, removal may not be effective and functionality of newly create ingress networks will be impaired.\nAre you sure you want to continue? [y/N] ";

/// `docker network rm {network}`.
///
/// The network is looked up first, and a failed lookup is ignored. An
/// ingress network prints the question; stdin is closed, so the answer is
/// no and nothing is removed. Only `Ingress` of the lookup is read; a
/// lookup past [`crate::daemon::ANSWER_LIMIT`] counts as failed, so the
/// network is removed.
pub async fn network_rm(daemon: &Daemon, network: &Name) -> Output {
    let path = format!("/networks/{network}");
    if let Ok(body) = daemon.get(&path, &[]).await
        && matches!(ingress(&body), Ok(true))
    {
        return Output::printed(INGRESS_WARNING.as_bytes().to_vec());
    }
    match daemon.send(Method::DELETE, &path, &[], None).await {
        Ok(_) => Output::printed(format!("{network}\n").into_bytes()),
        Err(error) => {
            let mut text = error_text(&error);
            text.extend_from_slice(b"\nexit status 1");
            Output::failed(Vec::new(), &text)
        }
    }
}

/// `Ingress` of the engine's network lookup answer.
fn ingress(body: &[u8]) -> Result<bool, PullError> {
    let mut reader = Reader::new(first_value(body)?);
    let mut ingress = false;
    match reader.kind()? {
        Kind::Null => {}
        Kind::Object => object(&mut reader, |reader, key| match field(key, &["Ingress"]) {
            Some(name) => boolean(reader, &mut ingress, &format!("Inspect.{name}")),
            None => reader.skip(),
        })?,
        kind => return Err(mismatch(kind, &Place::Root, "network.Inspect")),
    }
    Ok(ingress)
}

/// Where a value sits in the answer, as a type error names it.
enum Place<'a> {
    Root,
    /// A struct field: the path from the answer's struct.
    Field(&'a str),
    /// An element of a slice.
    Element(&'a str),
}

fn mismatch(kind: Kind, place: &Place<'_>, type_name: &str) -> PullError {
    let what = kind.name();
    PullError::Cli(match place {
        Place::Root => format!("json: cannot unmarshal {what} into Go value of type {type_name}"),
        Place::Field(path) => {
            format!("json: cannot unmarshal {what} into Go struct field {path} of type {type_name}")
        }
        Place::Element(path) => {
            format!("json: cannot unmarshal {what} into {path} of type {type_name}")
        }
    })
}

/// A string; `null` leaves it as it was.
fn text(reader: &mut Reader<'_>, target: &mut String, place: &Place<'_>) -> Result<(), PullError> {
    match reader.kind()? {
        Kind::String => {
            *target = reader.string()?;
            Ok(())
        }
        Kind::Null => reader.skip(),
        kind => Err(mismatch(kind, place, "string")),
    }
}

/// Reads the array at the reader and hands each element and its index to
/// `element`, which reads it.
fn array(
    reader: &mut Reader<'_>,
    mut element: impl FnMut(&mut Reader<'_>, usize) -> Result<(), PullError>,
) -> Result<(), PullError> {
    reader.expect(b'[')?;
    if reader.peek()? == b']' {
        return reader.expect(b']');
    }
    let mut index = 0;
    loop {
        element(reader, index)?;
        index += 1;
        if reader.peek()? == b']' {
            return reader.expect(b']');
        }
        reader.expect(b',')?;
    }
}

/// The text printed for a failed request.
fn error_text(error: &DaemonError) -> Vec<u8> {
    match error {
        DaemonError::Refused { text, .. } | DaemonError::Unreachable(text) => text.clone(),
        other => other.to_string().into_bytes(),
    }
}

#[cfg(test)]
#[path = "command_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "command_pull_tests.rs"]
mod pull_tests;
