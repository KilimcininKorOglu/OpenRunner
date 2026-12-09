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
fn the_recorded_cancellation_names_its_job() {
    let (body, job) = recorded();
    assert_eq!(cancelled_job(&body), Ok(job));
}

#[test]
fn the_job_id_is_read_like_a_dotnet_guid_and_written_in_the_d_form() {
    // `new Guid(text)` reads upper-case digits, braces and the N form
    // (Guid.cs:419, 432, 518); the dispatcher compares Guid values, so the
    // form does not matter.
    let (_, job) = recorded();
    let upper = format!("{{{}}}", job.to_uppercase());
    let plain = job.replace('-', "");
    for text in [upper, plain] {
        let body = format!(r#"{{"jobId":"{text}"}}"#);
        assert_eq!(cancelled_job(&body), Ok(job.clone()), "{text}");
    }
}

#[test]
fn the_member_name_is_matched_without_case() {
    let (_, job) = recorded();
    let body = format!(r#"{{"JOBID":"{job}","timeout":"00:05:00"}}"#);
    assert_eq!(cancelled_job(&body), Ok(job));
}

#[test]
fn a_missing_job_id_names_the_empty_guid() {
    // Json.NET leaves the member at `default(Guid)`.
    assert_eq!(
        cancelled_job(r#"{"timeout":"00:05:00"}"#).as_deref(),
        Ok("00000000-0000-0000-0000-000000000000")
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
        assert_eq!(cancelled_job(body), Err(error), "{body:?}");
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
        assert_eq!(cancelled_job(body), Err(error), "{body}");
    }
}

#[test]
fn a_repeated_member_name_is_refused() {
    let (_, job) = recorded();
    let other = "00000000-0000-0000-0000-000000000001";
    let body = format!(r#"{{"jobId":"{other}","JobId":"{job}"}}"#);
    assert_eq!(cancelled_job(&body), Err(CancelError::Repeated));
}
