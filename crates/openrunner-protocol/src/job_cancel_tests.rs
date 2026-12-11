use serde_json::Value;

use super::*;

const RECORDED: &str =
    include_str!("../../../tests/fixtures/protocol/official/get-message-200-JobCancellation.json");

/// The body of the recorded cancellation and the job it names.
fn recorded() -> (String, String) {
    let exchange: Value = serde_json::from_str(RECORDED).unwrap();
    let body = exchange["response"]["body"]["body"]
        .as_str()
        .unwrap()
        .to_owned();
    let inner: Value = serde_json::from_str(&body).unwrap();
    let job = inner["jobId"].as_str().unwrap().to_owned();
    (body, job)
}

#[test]
fn the_scrubbed_recorded_cancellation_refuses_its_placeholder_timeout() {
    let (body, _) = recorded();
    assert_eq!(parse(&body), Err(CancelError::InvalidTimeout));
}

#[test]
fn valid_cancellation_timeout_formats_are_parsed() {
    let (_, job) = recorded();
    let cases = [
        (r#"{"jobId":"JOB"}"#, Duration::ZERO),
        (
            r#"{"jobId":"JOB","timeout":"00:05:00"}"#,
            Duration::from_secs(300),
        ),
        (
            r#"{"jobId":"JOB","timeout":"1.02:03:04.5678"}"#,
            Duration::from_secs(86_400 + 2 * 3_600 + 3 * 60 + 4) + Duration::from_micros(567_800),
        ),
        (r#"{"jobId":"JOB","timeout":"2"}"#, Duration::from_hours(48)),
        (
            r#"{"jobId":"JOB","timeout":"01:02"}"#,
            Duration::from_mins(62),
        ),
        (r#"{"jobId":"JOB","timeout":"-00:05:00"}"#, Duration::ZERO),
        (r#"{"jobId":"JOB","timeout":"-1"}"#, Duration::ZERO),
        (
            r#"{"jobId":"JOB","timeout":"10675199.02:48:05.4775807"}"#,
            Duration::from_secs(922_337_203_685) + Duration::from_nanos(477_580_700),
        ),
    ];
    for (template, timeout) in cases {
        let body = template.replace("JOB", &job);
        assert_eq!(
            parse(&body),
            Ok(Cancellation {
                job_id: job.clone(),
                timeout,
            }),
            "{body}"
        );
    }
}

#[test]
fn the_job_id_is_read_in_any_guid_form_and_written_in_the_d_form() {
    // Upper-case digits, braces and the N form are read; the dispatcher
    // compares GUID values, so the form does not matter.
    let (_, job) = recorded();
    let upper = format!("{{{}}}", job.to_uppercase());
    let plain = job.replace('-', "");
    for text in [upper, plain] {
        let body = format!(r#"{{"jobId":"{text}"}}"#);
        assert_eq!(
            parse(&body),
            Ok(Cancellation {
                job_id: job.clone(),
                timeout: Duration::ZERO,
            }),
            "{text}"
        );
    }
}

#[test]
fn the_member_name_is_matched_without_case() {
    let (_, job) = recorded();
    let body = format!(r#"{{"JOBID":"{job}","TIMEOUT":"00:05:00"}}"#);
    assert_eq!(
        parse(&body),
        Ok(Cancellation {
            job_id: job,
            timeout: Duration::from_secs(300),
        })
    );
}

#[test]
fn a_missing_job_id_names_the_empty_guid() {
    // A missing member gives the empty GUID.
    assert_eq!(
        parse(r#"{"timeout":"00:05:00"}"#),
        Ok(Cancellation {
            job_id: "00000000-0000-0000-0000-000000000000".to_owned(),
            timeout: Duration::from_secs(300),
        })
    );
}

#[test]
fn a_body_that_is_not_a_json_object_is_refused() {
    let cases = [
        ("", CancelError::NotJson),
        ("{\"jobId\":", CancelError::NotJson),
        ("null", CancelError::NotObject("null")),
        ("[]", CancelError::NotObject("an array")),
        ("\"text\"", CancelError::NotObject("a string")),
    ];
    for (body, error) in cases {
        assert_eq!(parse(body), Err(error), "{body:?}");
    }
}

#[test]
fn a_job_id_that_is_not_a_guid_string_is_refused() {
    let cases = [
        (r#"{"jobId":null}"#, CancelError::NotString("null")),
        (r#"{"jobId":7}"#, CancelError::NotString("a number")),
        (r#"{"jobId":{}}"#, CancelError::NotString("an object")),
        (r#"{"jobId":"not-a-guid"}"#, CancelError::NotGuid),
        (r#"{"jobId":""}"#, CancelError::NotGuid),
    ];
    for (body, error) in cases {
        assert_eq!(parse(body), Err(error), "{body}");
    }
}

#[test]
fn invalid_timeouts_are_refused() {
    let cases = [
        (r#"{"timeout":null}"#, CancelError::TimeoutNotString("null")),
        (
            r#"{"timeout":5}"#,
            CancelError::TimeoutNotString("a number"),
        ),
        (r#"{"timeout":""}"#, CancelError::InvalidTimeout),
        (r#"{"timeout":"24:00:00"}"#, CancelError::InvalidTimeout),
        (r#"{"timeout":"00:60:00"}"#, CancelError::InvalidTimeout),
        (r#"{"timeout":"00:00:60"}"#, CancelError::InvalidTimeout),
        (
            r#"{"timeout":"00:00:00.12345678"}"#,
            CancelError::InvalidTimeout,
        ),
        (
            r#"{"timeout":"10675199.02:48:05.4775808"}"#,
            CancelError::InvalidTimeout,
        ),
        (r#"{"timeout":"+00:01:00"}"#, CancelError::InvalidTimeout),
        (r#"{"timeout":"00:01:00."}"#, CancelError::InvalidTimeout),
        (r#"{"timeout":"00:01.5"}"#, CancelError::InvalidTimeout),
        (r#"{"timeout":"00:01:00:00"}"#, CancelError::InvalidTimeout),
    ];
    for (body, error) in cases {
        assert_eq!(parse(body), Err(error), "{body}");
    }
}

#[test]
fn kill_after_enforces_sixty_second_minimum_less_fifteen_second_grace() {
    assert_eq!(kill_after(Duration::ZERO), Duration::from_secs(45));
    assert_eq!(kill_after(Duration::from_secs(30)), Duration::from_secs(45));
    assert_eq!(kill_after(Duration::from_secs(60)), Duration::from_secs(45));
    assert_eq!(
        kill_after(Duration::from_secs(300)),
        Duration::from_secs(285)
    );
}

#[test]
fn a_repeated_member_name_is_refused() {
    let (_, job) = recorded();
    let other = "00000000-0000-0000-0000-000000000001";
    let body = format!(r#"{{"jobId":"{other}","JobId":"{job}"}}"#);
    assert_eq!(parse(&body), Err(CancelError::Repeated));
}
