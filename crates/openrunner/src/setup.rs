//! The "Set up job" step a job gets before `OpenRunner` closes it. Its record,
//! its log and the job log go to the results service as the runner's
//! `JobExtension.InitializeJob` writes them and its queues send them
//! (`JobRunner.cs:64-84`, `:290-295`). The step fails with the reason the
//! job cannot run, as the `catch` of `InitializeJob` fails it
//! (`JobExtension.cs:710-737`).
//!
//! The runner starts a results client only for a job message with a results
//! endpoint and an access token (`JobServerQueue.cs:121-139`); without them
//! the job closes without logs here too.

use std::cell::RefCell;
use std::fs::DirBuilder;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use openrunner_protocol::feed::{Feed, FeedError, Wss, feed_url};
use openrunner_protocol::guid::{RandomError, new_guid};
use openrunner_protocol::job_message::{JobBody, VariableValue};
use openrunner_protocol::results::{Results, ResultsError};
use openrunner_protocol::run_service::AcquiredJob;
use openrunner_protocol::vss;
use openrunner_worker::log::LogError;
use openrunner_worker::mask::{self, SecretMasker};
use openrunner_worker::queue::Queues;
use openrunner_worker::timeline::{RunnerLines, Timeline, fail_setup};
use openrunner_worker::upload::ResultsSender;
use reqwest::Client;

use crate::job::{JobInputs, printable};
use crate::listener::Output;
use crate::slots::Slots;

const RESULTS_ENDPOINT: &str = "system.github.results_endpoint";
const UPLOAD_WITH_SDK: &str = "system.github.results_upload_with_sdk";
const RUNNER_GROUP_NAME: &str = "system.runnerGroupName";
/// `WellKnownServiceEndpointNames.SystemVssConnection`.
const SYSTEM_CONNECTION: &str = "SystemVssConnection";
const FEED_STREAM_URL: &str = "FeedStreamUrl";

/// What every job of the process shares.
pub struct JobSettings {
    /// `<data_dir>/pages`: each job writes its log blocks to a directory of
    /// its own under it, named by the job id.
    pub pages: PathBuf,
    /// The client of the live feed: HTTP/1.1 only, as
    /// [`openrunner_protocol::http::upgrade_client`] builds it.
    pub feed_client: Client,
    /// The values every job's masker starts with: the proxy passwords.
    pub host_secrets: Vec<String>,
    /// The retries of the results calls and the log uploads.
    pub policy: vss::Policy,
    pub pause: fn(Duration) -> Duration,
    /// The wait between two renews of a running job's lock:
    /// [`crate::job::RENEW_INTERVAL`] outside tests.
    pub renew_interval: Duration,
    /// The time of each log line and record, and of a renew's deadline.
    pub clock: fn() -> SystemTime,
    /// `Environment.MachineName`.
    pub machine_name: String,
    /// The job slots of the process: a job runs only while it holds one.
    pub slots: Slots,
}

#[derive(Debug, thiserror::Error)]
enum SetupError {
    #[error(transparent)]
    Results(#[from] ResultsError),
    #[error("the log directory could not be created: {0}")]
    CreateDir(#[source] io::Error),
    #[error("the empty log directory could not be removed: {0}")]
    RemoveDir(#[source] io::Error),
    #[error("the secret masker could not be built: {0}")]
    Mask(#[from] mask::Error),
    #[error("the secret masker task did not finish")]
    Blocking,
    #[error(transparent)]
    Random(#[from] RandomError),
    #[error("the log could not be written: {0}")]
    Log(#[from] LogError),
}

/// Sends the failed "Set up job" step of `job` with `reason` as its error,
/// when the job message names a results endpoint and gives an access token.
/// Each failure is written as an error line; the caller completes the job
/// either way.
///
/// # Errors
///
/// Fails when an error line cannot be written.
pub async fn send_failed_setup<O: Output>(
    inputs: &mut JobInputs<O>,
    job: &AcquiredJob,
    body: &JobBody,
    reason: &str,
) -> io::Result<()> {
    let Some(endpoint) = results_endpoint(job, body) else {
        return Ok(());
    };
    let failures = Rc::new(RefCell::new(Vec::new()));
    let sent = send(inputs, job, body, endpoint, reason, &failures).await;
    let output = &mut inputs.output;
    for failure in failures.take() {
        output.error(&printable(&failure))?;
    }
    if let Err(error) = sent {
        output.error(&format!(
            "The Set up job step could not be sent: {}",
            printable(&error.to_string())
        ))?;
    }
    Ok(())
}

/// The results endpoint, when it and the access token are not empty.
fn results_endpoint<'a>(job: &AcquiredJob, body: &'a JobBody) -> Option<&'a str> {
    let endpoint = variable(body, RESULTS_ENDPOINT).filter(|value| !value.is_empty())?;
    (!job.connection.token.expose().is_empty()).then_some(endpoint)
}

/// The queues serve the step while it is written, then drain; the job's
/// directory is removed when no block is left in it.
async fn send<O>(
    inputs: &JobInputs<O>,
    job: &AcquiredJob,
    body: &JobBody,
    endpoint: &str,
    reason: &str,
    failures: &Rc<RefCell<Vec<String>>>,
) -> Result<(), SetupError> {
    let settings = &inputs.settings;
    let sender = sender(inputs, job, body, endpoint, failures)?;
    let masker = masker(body, &settings.host_secrets).await?;
    let step_id = new_guid()?;
    let dir = job_dir(&settings.pages, &new_guid()?)?;
    let runner = RunnerLines {
        version: &inputs.version,
        name: &inputs.agent_name,
        group: variable(body, RUNNER_GROUP_NAME),
        machine: &settings.machine_name,
    };
    let queues = Queues::new(sender);
    let written = queues
        .serve(async {
            let timeline = Timeline::new(&queues, masker, &dir, &job.job_id, settings.clock)?;
            fail_setup(timeline, &step_id, &runner, reason)
        })
        .await;
    let removed = remove_if_empty(&dir);
    written?;
    removed
}

/// The sender of the job's queues; each failure it meets, and a feed that
/// cannot start, goes to `failures` as a line.
fn sender<O>(
    inputs: &JobInputs<O>,
    job: &AcquiredJob,
    body: &JobBody,
    endpoint: &str,
    failures: &Rc<RefCell<Vec<String>>>,
) -> Result<ResultsSender, SetupError> {
    let settings = &inputs.settings;
    let token = job.connection.token.clone();
    let results = Results::new(endpoint, token, settings.policy, settings.pause)?;
    let feed = feed(job, body, settings).unwrap_or_else(|error| {
        let line = format!("The live console feed was not started: {error}");
        failures.borrow_mut().push(line);
        None
    });
    let report = Rc::clone(failures);
    Ok(ResultsSender {
        client: inputs.client.clone(),
        results,
        plan_id: job.plan_id.clone(),
        job_id: job.job_id.clone(),
        use_sdk: to_boolean(variable(body, UPLOAD_WITH_SDK)),
        policy: settings.policy,
        pause: settings.pause,
        clock: settings.clock,
        feed,
        report: Box::new(move |error| {
            let line = format!("A job log queue call failed: {error}");
            report.borrow_mut().push(line);
        }),
    })
}

/// `<pages>/<attempt>`, created with mode 0700 like `pages` when missing.
/// Each attempt gets a new GUID: a job that comes again keeps its id, and
/// the block files of its first attempt may still be there.
fn job_dir(pages: &Path, attempt: &str) -> Result<PathBuf, SetupError> {
    let dir = pages.join(attempt);
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(SetupError::CreateDir)?;
    Ok(dir)
}

/// Blocks whose upload failed stay, as the runner keeps them
/// (`JobServerQueue.cs:979-1007`), and so does their directory.
fn remove_if_empty(dir: &Path) -> Result<(), SetupError> {
    match std::fs::remove_dir(dir) {
        Err(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(()),
        removed => removed.map_err(SetupError::RemoveDir),
    }
}

/// `SecretMasker::for_job` off the runtime thread: it compiles the regex
/// mask hints and runs every encoder.
async fn masker(body: &JobBody, host_secrets: &[String]) -> Result<SecretMasker, SetupError> {
    let body = body.clone();
    let host_secrets = host_secrets.to_vec();
    tokio::task::spawn_blocking(move || {
        let values: Vec<&str> = host_secrets.iter().map(String::as_str).collect();
        SecretMasker::for_job(&body, &values)
    })
    .await
    .map_err(|_| SetupError::Blocking)?
    .map_err(SetupError::Mask)
}

/// The live feed of the `FeedStreamUrl` of the `SystemVssConnection`
/// endpoint, both names compared without case (`JobServerQueue.cs:113`,
/// `:131-135`; `ServiceEndpoint.Data` ignores case). None without one.
fn feed(
    job: &AcquiredJob,
    body: &JobBody,
    settings: &JobSettings,
) -> Result<Option<Feed<Wss>>, FeedError> {
    let url = body
        .endpoints
        .iter()
        .find(|endpoint| {
            endpoint
                .name
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(SYSTEM_CONNECTION))
        })
        .and_then(|endpoint| {
            endpoint
                .data
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(FEED_STREAM_URL))
        })
        .map(|(_, url)| url.as_str())
        .filter(|url| !url.is_empty());
    let Some(url) = url else {
        return Ok(None);
    };
    let wss = Wss::new(
        settings.feed_client.clone(),
        feed_url(url)?,
        job.connection.token.clone(),
    );
    Ok(Some(Feed::new(wss)))
}

/// The value of the job variable `name`, a secret one included.
fn variable<'a>(body: &'a JobBody, name: &str) -> Option<&'a str> {
    body.variable(name).map(|value| match value {
        VariableValue::Plain(text) => text.as_str(),
        VariableValue::Secret(secret) => secret.expose(),
    })
}

/// `StringUtil.ConvertToBoolean` with a false default
/// (`StringUtil.cs:46-66`).
fn to_boolean(value: Option<&str>) -> bool {
    value.is_some_and(|text| ["1", "true", "$true"].contains(&text.to_lowercase().as_str()))
}

#[cfg(test)]
#[path = "setup_tests.rs"]
mod tests;
