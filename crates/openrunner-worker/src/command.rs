//! The docker commands the runner runs (`DockerCommandManager.cs`): the
//! engine requests the docker CLI sends for them and what it prints for the
//! answers, with its exit code.
//!
//! Every rule is measured: a stand-in engine gave the CLI crafted answers
//! (`tests/fixtures/docker/command-answers.jsonl`). The CLI reads a success
//! body with a Go `json.Decoder` into a typed answer: only the first value
//! counts, keys match without regard to case, the last key wins, and a
//! `null` leaves a field as it was.
//!
//! `OpenRunner` reads only the fields the CLI prints. The CLI also checks
//! the type of every other field of the answer and fails on a wrong one
//! (measured: `VersionResponse.Os`, `.0.Names`, `.0.Created`,
//! `InspectResponse.Id`, `InspectResponse.Config.Image`); `OpenRunner`
//! skips them (deviation, not runner behaviour).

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

    /// The CLI prints its error and a line break on stderr and exits with 1.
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
/// in a filter. The CLI sends any text the runner passes; `OpenRunner`
/// refuses the rest (deviation, not runner behaviour).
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
/// so it needs no escaping in a path, a filter or a JSON body (deviation,
/// not runner behaviour).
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

/// The part of `docker version --format` the runner asks for
/// (`DockerCommandManager.cs:57-62`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionPart {
    /// `'{{.Server.APIVersion}}'`: the engine's version from its answer.
    Server,
    /// `'{{.Client.APIVersion}}'`: the version the client settled after
    /// the ping. The CLI asks the engine all the same and fails with it.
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

/// `ApiVersion` of `system.VersionResponse`.
fn server_version(body: &[u8]) -> Result<String, PullError> {
    let mut reader = Reader::new(first_value(body)?);
    let mut version = String::new();
    match reader.kind()? {
        Kind::Null => {}
        // Go names the field by its tag in an error, not by the key it read.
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

/// The `docker ps` calls of `ContainerOperationProvider.cs`, all with
/// `--all` and `--no-trunc`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ps {
    /// `--quiet --filter "label={label}"`: the ids of the containers an
    /// earlier job left (`:76`).
    Label(String),
    /// `--filter id={id} --filter status=running --format "{{.ID}}
    /// {{.Status}}"` (`:246`).
    Running(ContainerId),
    /// `--filter id={id} --format "{{.ID}} {{.Status}}"` (`:250`).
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

    /// The `filters` query: Go marshals the map with its keys in order.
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

/// The two fields of `container.Summary` the runner's formats print.
#[derive(Debug, Default)]
struct Summary {
    id: String,
    status: String,
}

/// `[]container.Summary`.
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
/// for a container (`ContainerOperationProvider.cs:285-286`).
///
/// The CLI looks for the name among six kinds of objects when the engine
/// has no such container; `OpenRunner` asks for the container alone and
/// prints the CLI's final text for a missing object (deviation, not runner
/// behaviour).
pub async fn inspect_env(daemon: &Daemon, id: &ContainerId) -> Output {
    let answer = daemon.get(&format!("/containers/{id}/json"), &[]).await;
    inspect_answer(answer, id)
}

fn inspect_answer(answer: Result<Vec<u8>, DaemonError>, id: &ContainerId) -> Output {
    // The CLI ends its output with a line break whatever happens.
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

/// `Config.Env` of `container.InspectResponse`; `None` when `Config` is a
/// nil pointer.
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

/// `[]string`; `null` makes it nil and an element `null` an empty text.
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
/// CLI runs the template again on the raw JSON as a map, where the key must
/// be `Config` exactly. A raw `Config` that is not `null` while the typed
/// one is nil (a key in another case came later) is not run through a
/// template (deviation, not runner behaviour).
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

/// `docker start {id}` (`DockerCommandManager.cs:264-267`). The CLI does
/// not read the answer body; 204 and 304 both print the id.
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

/// `docker rm --force {id}` (`DockerCommandManager.cs:269-272`). A missing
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

/// The `X-Registry-Auth` value the CLI sends when its config holds no
/// credentials for the registry: `{}` in base64url (measured).
const NO_CREDENTIALS: &str = "e30=";

/// `docker pull {image}` (`DockerCommandManager.cs:96-102`).
///
/// The runner logs each line of the CLI's output as it comes, so each part
/// of the output goes to `stdout` as the CLI prints it; the returned
/// [`Output`] holds stderr and the exit code, and its stdout stays empty.
///
/// The CLI sends the credentials its config holds for the registry;
/// `OpenRunner` reads no docker config and sends the CLI's value for none
/// (deviation, not runner behaviour).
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
/// by part as the CLI shows it. The error is the text the CLI prints; it
/// may be empty.
///
/// The CLI reads a message of any size; `OpenRunner` refuses one past
/// [`ANSWER_LIMIT`] (deviation, not runner behaviour). The whole answer
/// has no limit, as in the CLI.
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

/// The CLI's exit for an error text; an empty text prints nothing.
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

/// `docker network prune --force --filter "label={label}"`
/// (`DockerCommandManager.cs:298-301`).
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

/// `NetworksDeleted` of `network.PruneReport`.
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
/// (`DockerCommandManager.cs:284-290`). The body is the one the CLI sends,
/// as Go marshals `network.CreateRequest`.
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

/// `Id` of `network.CreateResponse`. The CLI does not print `Warning` but
/// fails on a wrong type there; `OpenRunner` does not read it (deviation,
/// not runner behaviour).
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

/// What the CLI asks before it removes an ingress network.
const INGRESS_WARNING: &str = "WARNING! Before removing the routing-mesh network, make sure all the nodes in your swarm run the same docker engine version. Otherwise, removal may not be effective and functionality of newly create ingress networks will be impaired.\nAre you sure you want to continue? [y/N] ";

/// `docker network rm {network}` (`DockerCommandManager.cs:293-296`).
///
/// The CLI looks the network up first and ignores a failed lookup. For an
/// ingress network it asks for consent; the runner closes stdin
/// (`ProcessInvoker.cs:318-328`), so the answer is no and nothing is
/// removed. The CLI also checks the type of every other field of the
/// lookup, and a wrong one makes it skip the question and remove the
/// network; `OpenRunner` reads `Ingress` alone, and a lookup past
/// [`crate::daemon::ANSWER_LIMIT`] counts as failed, so the network is
/// removed where the CLI would ask (deviation, not runner behaviour).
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

/// `Ingress` of `network.Inspect`.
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

/// Where a value sits in the answer, as a Go type error names it.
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

/// The text the CLI prints for a failed request.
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
