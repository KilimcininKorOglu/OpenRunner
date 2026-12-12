use std::rc::Rc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use super::{JobResult, Metrics, serve_with_timeout};

async fn send_raw(addr: std::net::SocketAddr, request: &[u8]) -> String {
    let Ok(mut stream) = TcpStream::connect(addr).await else {
        panic!("connect metrics server");
    };
    assert!(stream.write_all(request).await.is_ok());
    let mut buf = Vec::new();
    let Ok(_) = stream.read_to_end(&mut buf).await else {
        panic!("read metrics response");
    };
    String::from_utf8_lossy(&buf).into_owned()
}

#[test]
fn counters_and_gauges_render_prometheus_exposition_format() {
    let m = Metrics::new();
    m.dec_connected();
    m.dec_jobs_running();
    m.inc_connected();
    m.inc_connected();
    m.dec_connected();
    m.inc_reconnects();
    m.inc_jobs_running();
    m.dec_jobs_running();
    m.record_job_result(JobResult::Succeeded, Duration::from_millis(1500));
    m.record_job_result(JobResult::Failed, Duration::from_millis(500));
    m.record_job_result(JobResult::Canceled, Duration::from_millis(250));
    m.inc_lock_renew_errors();
    m.add_crash_cleanups(4);

    let text = m.render();
    for expected in [
        "# TYPE openrunner_registrations_connected gauge",
        "openrunner_registrations_connected 1",
        "openrunner_reconnects_total 1",
        "openrunner_jobs_running 0",
        "openrunner_jobs_total{result=\"succeeded\"} 1",
        "openrunner_jobs_total{result=\"failed\"} 1",
        "openrunner_jobs_total{result=\"canceled\"} 1",
        "# TYPE openrunner_job_duration_seconds summary",
        "openrunner_job_duration_seconds_sum 2.25",
        "openrunner_job_duration_seconds_count 3",
        "openrunner_lock_renew_errors_total 1",
        "openrunner_crash_cleanups_total 4",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn metrics_http_server_handles_valid_and_hostile_requests() {
    let Ok(listener) = TcpListener::bind("127.0.0.1:0").await else {
        panic!("bind loopback");
    };
    let Ok(addr) = listener.local_addr() else {
        panic!("local addr");
    };
    let metrics = Rc::new(Metrics::new());
    metrics.inc_connected();
    let (stop, shutdown) = watch::channel(false);

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async move {
            let task = tokio::task::spawn_local(serve_with_timeout(
                listener,
                Rc::clone(&metrics),
                shutdown,
                Duration::from_millis(50),
            ));

            let ok = send_raw(addr, b"GET /metrics HTTP/1.1\r\nHost: localhost\r\n\r\n").await;
            assert!(ok.starts_with("HTTP/1.1 200 OK\r\n"), "{ok}");
            assert!(
                ok.contains("Content-Type: text/plain; version=0.0.4; charset=utf-8\r\n"),
                "{ok}"
            );
            assert!(
                ok.contains("openrunner_registrations_connected 1\n"),
                "{ok}"
            );

            let head = send_raw(addr, b"HEAD /metrics HTTP/1.1\r\nHost: localhost\r\n\r\n").await;
            assert!(head.starts_with("HTTP/1.1 200 OK\r\n"), "{head}");
            assert!(
                !head.contains("openrunner_registrations_connected"),
                "{head}"
            );

            let not_found = send_raw(addr, b"GET /other HTTP/1.1\r\nHost: localhost\r\n\r\n").await;
            assert!(
                not_found.starts_with("HTTP/1.1 404 Not Found\r\n"),
                "{not_found}"
            );

            let bad_method =
                send_raw(addr, b"POST /metrics HTTP/1.1\r\nHost: localhost\r\n\r\n").await;
            assert!(
                bad_method.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"),
                "{bad_method}"
            );

            let malformed = send_raw(addr, b"BADREQUEST\r\n\r\n").await;
            assert!(
                malformed.starts_with("HTTP/1.1 400 Bad Request\r\n"),
                "{malformed}"
            );

            let nul_inject =
                send_raw(addr, b"GET /metrics\0x HTTP/1.1\r\nHost: localhost\r\n\r\n").await;
            assert!(
                nul_inject.starts_with("HTTP/1.1 400 Bad Request\r\n"),
                "{nul_inject}"
            );

            let mut oversized = b"GET /metrics HTTP/1.1\r\nX-Big: ".to_vec();
            oversized.extend(std::iter::repeat_n(b'a', 9000));
            oversized.extend_from_slice(b"\r\n\r\n");
            let too_large = send_raw(addr, &oversized).await;
            assert!(
                too_large.starts_with("HTTP/1.1 431 Request Header Fields Too Large\r\n"),
                "{too_large}"
            );

            let Ok(mut slow) = TcpStream::connect(addr).await else {
                panic!("connect slow client");
            };
            assert!(slow.write_all(b"GET /metrics HTTP/1.1\r\n").await.is_ok());
            let mut timeout_buf = Vec::new();
            assert!(slow.read_to_end(&mut timeout_buf).await.is_ok());
            let timeout_resp = String::from_utf8_lossy(&timeout_buf);
            assert!(
                timeout_resp.starts_with("HTTP/1.1 408 Request Timeout\r\n"),
                "{timeout_resp}"
            );

            stop.send_replace(true);
            assert!(task.await.is_ok());
        })
        .await;
}
