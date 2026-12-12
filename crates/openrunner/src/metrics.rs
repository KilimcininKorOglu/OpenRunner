//! Optional single-thread Prometheus metrics registry and HTTP/1.1 endpoint.

use std::cell::Cell;
use std::fmt::Write as _;
use std::rc::Rc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

const DEFAULT_READ_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_HEADER_BYTES: usize = 8192;
const PROMETHEUS_CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// Job completion label recorded under `openrunner_jobs_total`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobResult {
    Succeeded,
    Failed,
    Canceled,
}

/// Process-wide counters and gauges updated on the runner's `current_thread` runtime.
#[derive(Default)]
pub struct Metrics {
    registrations_connected: Cell<u64>,
    reconnects_total: Cell<u64>,
    jobs_running: Cell<u64>,
    jobs_succeeded: Cell<u64>,
    jobs_failed: Cell<u64>,
    jobs_canceled: Cell<u64>,
    job_duration_sum_secs: Cell<f64>,
    job_duration_count: Cell<u64>,
    lock_renew_errors_total: Cell<u64>,
    crash_cleanups_total: Cell<u64>,
}

impl Metrics {
    /// Creates an empty metrics registry initialized to zero.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            registrations_connected: Cell::new(0),
            reconnects_total: Cell::new(0),
            jobs_running: Cell::new(0),
            jobs_succeeded: Cell::new(0),
            jobs_failed: Cell::new(0),
            jobs_canceled: Cell::new(0),
            job_duration_sum_secs: Cell::new(0.0),
            job_duration_count: Cell::new(0),
            lock_renew_errors_total: Cell::new(0),
            crash_cleanups_total: Cell::new(0),
        }
    }

    pub fn inc_connected(&self) {
        self.registrations_connected
            .set(self.registrations_connected.get().saturating_add(1));
    }

    pub fn dec_connected(&self) {
        self.registrations_connected
            .set(self.registrations_connected.get().saturating_sub(1));
    }

    pub fn inc_reconnects(&self) {
        self.reconnects_total
            .set(self.reconnects_total.get().saturating_add(1));
    }

    pub fn inc_jobs_running(&self) {
        self.jobs_running
            .set(self.jobs_running.get().saturating_add(1));
    }

    pub fn dec_jobs_running(&self) {
        self.jobs_running
            .set(self.jobs_running.get().saturating_sub(1));
    }

    pub fn record_job_result(&self, result: JobResult, elapsed: Duration) {
        let cell = match result {
            JobResult::Succeeded => &self.jobs_succeeded,
            JobResult::Failed => &self.jobs_failed,
            JobResult::Canceled => &self.jobs_canceled,
        };
        cell.set(cell.get().saturating_add(1));
        self.job_duration_sum_secs
            .set(self.job_duration_sum_secs.get() + elapsed.as_secs_f64());
        self.job_duration_count
            .set(self.job_duration_count.get().saturating_add(1));
    }

    pub fn inc_lock_renew_errors(&self) {
        self.lock_renew_errors_total
            .set(self.lock_renew_errors_total.get().saturating_add(1));
    }

    pub fn add_crash_cleanups(&self, count: u64) {
        self.crash_cleanups_total
            .set(self.crash_cleanups_total.get().saturating_add(count));
    }

    /// Formats all metrics in Prometheus text exposition format (`0.0.4`).
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::with_capacity(768);
        let duration_sum = self.job_duration_sum_secs.get();
        let safe_sum = if duration_sum.is_finite() {
            duration_sum
        } else {
            0.0
        };
        let _ = writeln!(
            out,
            "# HELP openrunner_registrations_connected Number of connected registrations.\n\
# TYPE openrunner_registrations_connected gauge\n\
openrunner_registrations_connected {}\n\
# HELP openrunner_reconnects_total Total number of session or poll reconnections.\n\
# TYPE openrunner_reconnects_total counter\n\
openrunner_reconnects_total {}\n\
# HELP openrunner_jobs_running Number of currently executing jobs.\n\
# TYPE openrunner_jobs_running gauge\n\
openrunner_jobs_running {}\n\
# HELP openrunner_jobs_total Total completed jobs partitioned by result.\n\
# TYPE openrunner_jobs_total counter\n\
openrunner_jobs_total{{result=\"succeeded\"}} {}\n\
openrunner_jobs_total{{result=\"failed\"}} {}\n\
openrunner_jobs_total{{result=\"canceled\"}} {}\n\
# HELP openrunner_job_duration_seconds Summary of job execution duration in seconds.\n\
# TYPE openrunner_job_duration_seconds summary\n\
openrunner_job_duration_seconds_sum {}\n\
openrunner_job_duration_seconds_count {}\n\
# HELP openrunner_lock_renew_errors_total Total failed job lock renewal attempts.\n\
# TYPE openrunner_lock_renew_errors_total counter\n\
openrunner_lock_renew_errors_total {}\n\
# HELP openrunner_crash_cleanups_total Total stale artifacts removed during startup cleanup.\n\
# TYPE openrunner_crash_cleanups_total counter\n\
openrunner_crash_cleanups_total {}",
            self.registrations_connected.get(),
            self.reconnects_total.get(),
            self.jobs_running.get(),
            self.jobs_succeeded.get(),
            self.jobs_failed.get(),
            self.jobs_canceled.get(),
            safe_sum,
            self.job_duration_count.get(),
            self.lock_renew_errors_total.get(),
            self.crash_cleanups_total.get(),
        );
        out
    }
}

/// Serves Prometheus `/metrics` over HTTP/1.1 until `shutdown` turns true.
pub async fn serve(listener: TcpListener, metrics: Rc<Metrics>, shutdown: watch::Receiver<bool>) {
    serve_with_timeout(listener, metrics, shutdown, DEFAULT_READ_TIMEOUT).await;
}

pub(crate) async fn serve_with_timeout(
    listener: TcpListener,
    metrics: Rc<Metrics>,
    mut shutdown: watch::Receiver<bool>,
    read_timeout: Duration,
) {
    loop {
        tokio::select! {
            () = wait_shutdown(&mut shutdown) => return,
            accepted = listener.accept() => {
                if let Ok((stream, _)) = accepted {
                    tokio::task::spawn_local(handle_connection(
                        stream,
                        Rc::clone(&metrics),
                        read_timeout,
                    ));
                }
            }
        }
    }
}

async fn wait_shutdown(shutdown: &mut watch::Receiver<bool>) {
    if shutdown.wait_for(|done| *done).await.is_err() {
        std::future::pending::<()>().await;
    }
}

enum Reject {
    Closed,
    BadRequest,
    TooLarge,
}

async fn handle_connection(mut stream: TcpStream, metrics: Rc<Metrics>, read_timeout: Duration) {
    let raw = match tokio::time::timeout(read_timeout, read_headers(&mut stream)).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(Reject::Closed)) => return,
        Ok(Err(Reject::BadRequest)) => {
            let _ = write_status(&mut stream, "400 Bad Request", "", false).await;
            return;
        }
        Ok(Err(Reject::TooLarge)) => {
            let _ = write_status(
                &mut stream,
                "431 Request Header Fields Too Large",
                "",
                false,
            )
            .await;
            return;
        }
        Err(_) => {
            let _ = write_status(&mut stream, "408 Request Timeout", "", false).await;
            return;
        }
    };
    let response = build_response(&raw, &metrics);
    let _ = tokio::time::timeout(read_timeout, write_all_and_close(&mut stream, &response)).await;
}

async fn read_headers(stream: &mut TcpStream) -> Result<Vec<u8>, Reject> {
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0_u8; 1024];
    loop {
        let Ok(read) = stream.read(&mut chunk).await else {
            return Err(Reject::Closed);
        };
        if read == 0 {
            return Err(if buf.is_empty() {
                Reject::Closed
            } else {
                Reject::BadRequest
            });
        }
        buf.extend_from_slice(&chunk[..read]);
        if buf.len() > MAX_HEADER_BYTES {
            return Err(Reject::TooLarge);
        }
        if has_header_end(&buf) {
            return Ok(buf);
        }
    }
}

fn has_header_end(buf: &[u8]) -> bool {
    buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.windows(2).any(|w| w == b"\n\n")
}

fn build_response(raw: &[u8], metrics: &Metrics) -> Vec<u8> {
    let Some((method, path)) = parse_request_line(raw) else {
        return format_http("400 Bad Request", &[], "");
    };
    let is_head = match method {
        "GET" => false,
        "HEAD" => true,
        _ => return format_http("405 Method Not Allowed", &[("Allow", "GET, HEAD")], ""),
    };
    if path != "/metrics" {
        return format_http("404 Not Found", &[], "");
    }
    let body = metrics.render();
    let len_header = body.len().to_string();
    let headers = [
        ("Content-Type", PROMETHEUS_CONTENT_TYPE),
        ("Content-Length", &len_header),
    ];
    let payload = if is_head { "" } else { &body };
    format_http("200 OK", &headers, payload)
}

fn parse_request_line(raw: &[u8]) -> Option<(&str, &str)> {
    let text = std::str::from_utf8(raw).ok()?;
    if text.bytes().any(|byte| byte == 0) {
        return None;
    }
    let line = text.lines().next()?;
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line.bytes().any(|byte| byte.is_ascii_control()) {
        return None;
    }
    split_request_line(line)
}

fn split_request_line(line: &str) -> Option<(&str, &str)> {
    let mut parts = line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    if method.is_empty() || target.is_empty() || (version != "HTTP/1.1" && version != "HTTP/1.0") {
        return None;
    }
    let path = target.split_once('?').map_or(target, |(p, _)| p);
    Some((method, path))
}

fn format_http(status: &str, headers: &[(&str, &str)], body: &str) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status}\r\n");
    for (name, value) in headers {
        let _ = write!(out, "{name}: {value}\r\n");
    }
    out.push_str("Connection: close\r\n\r\n");
    out.push_str(body);
    out.into_bytes()
}

async fn write_status(
    stream: &mut TcpStream,
    status: &str,
    body: &str,
    keep_body: bool,
) -> io::Result<()> {
    let bytes = format_http(status, &[], if keep_body { body } else { "" });
    write_all_and_close(stream, &bytes).await
}

async fn write_all_and_close(stream: &mut TcpStream, bytes: &[u8]) -> io::Result<()> {
    stream.write_all(bytes).await?;
    stream.shutdown().await
}

use std::io;

#[cfg(test)]
#[path = "metrics_tests.rs"]
mod tests;
