//! The body of a `JobCancellation` message, which is read and handed to the
//! job dispatcher. Only the job id is read: the
//! cancel timeout is for a worker that runs steps.

use crate::guid::Guid;
use crate::json_tree::{Fields, Node};

/// The empty GUID, which stands for a missing `jobId`. No running
/// job has it, so such a cancellation is ignored.
const EMPTY: &str = "00000000-0000-0000-0000-000000000000";

/// Why a cancellation body cannot be read. It names a JSON kind, never a
/// value or a member name of the body.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum CancelError {
    #[error("it is not JSON")]
    NotJson,
    #[error("it is {0}, not an object")]
    NotObject(&'static str),
    /// The job message reader refuses a repeated name, and so does this
    /// one.
    #[error("a member name appears twice")]
    Repeated,
    #[error("its jobId is {0}, not a string")]
    NotString(&'static str),
    #[error("its jobId is not a GUID")]
    NotGuid,
}

/// The job a cancellation names, in the lower-case `D` form of
/// [`AcquiredJob::job_id`](crate::run_service::AcquiredJob), so the two
/// compare as GUID values. The member name is matched without case; the id
/// is read with the GUID parser.
///
/// # Errors
///
/// Fails on a body that is
/// not a JSON object (`null` included, which the dispatcher cannot read), and a `jobId`
/// that is not a GUID string. A repeated member name fails too.
pub fn cancelled_job(body: &str) -> Result<String, CancelError> {
    let members = match serde_json::from_str(body) {
        Ok(Node::Object(members)) => members,
        Ok(other) => return Err(CancelError::NotObject(other.kind())),
        Err(_) => return Err(CancelError::NotJson),
    };
    let mut fields = Fields::new(members).map_err(|_| CancelError::Repeated)?;
    match fields.take("jobId") {
        None => Ok(EMPTY.to_owned()),
        Some(Node::String(text)) => Guid::parse(&text)
            .map(|guid| guid.to_string())
            .ok_or(CancelError::NotGuid),
        Some(other) => Err(CancelError::NotString(other.kind())),
    }
}

#[cfg(test)]
#[path = "job_cancel_tests.rs"]
mod tests;
