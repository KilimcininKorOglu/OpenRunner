//! Work that waits for the disk or keeps the processor busy, away from the
//! one thread that serves every job and connection.

use std::io;

/// Runs `work` on the blocking pool. It goes on to its end when the returned
/// future is dropped.
///
/// # Errors
///
/// The error of `work`, or an I/O error when `work` panicked.
pub async fn off_thread<T, E>(work: impl FnOnce() -> Result<T, E> + Send + 'static) -> Result<T, E>
where
    T: Send + 'static,
    E: From<io::Error> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| Err(E::from(io::Error::other(error))))
}
