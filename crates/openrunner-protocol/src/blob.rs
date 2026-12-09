//! The upload of one log block to the signed URL the results service gives
//! (`ResultsHttpClient.UploadBlockFileAsync`, `ResultsHttpClient.cs:226-289`),
//! and of the blocks of a longer log to one append blob (`UploadLogFile`,
//! `CreateAppendFileAsync`, `UploadAppendFileAsync`, `:291-395`, `:424-451`).
//! Section 6 of `docs/protocol.md`.
//!
//! With the job variable `system.github.results_upload_with_sdk` and an Azure
//! blob the official runner uploads through the Azure Storage SDK: a
//! `Put Blob` with `If-None-Match: *` and the retry rules of the SDK. In every
//! other case it sends a plain PUT through the results client and its VSS
//! retry handler. Neither carries the results token: the query of the URL is
//! the credential, so no error shows it.
//!
//! The SDK rules are read from azure-sdk-for-net commit
//! `84e76f0ebc1bb8ce92b5c28b2eddfa6016cfdc4a` (Azure.Core) and
//! `ee03a772f5ed0c3561ce7e66cbf9855a8ffbd98a` (Azure.Storage.Blobs and
//! Azure.Storage.Common), the packages the runner's `Sdk.csproj` names.

use std::hash::{BuildHasher, RandomState};
use std::ops::Range;
use std::time::{Duration, SystemTime};

use reqwest::header::{
    ACCEPT, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderValue, IF_NONE_MATCH, RETRY_AFTER,
};
use reqwest::{Client, RequestBuilder, Response, StatusCode, Url};

use crate::http::{self, HttpError};
use crate::results::{LogUpload, ResultsError, SignedUrl};
use crate::retry::random_millis;
use crate::vss;

/// `BlobStorageTypes.AzureBlobStorage` (`Contracts.cs:209-213`).
pub const AZURE: &str = "BLOB_STORAGE_TYPE_AZURE";

/// The retries the runner gives the SDK client after the first attempt
/// (`DefaultBlobUploadRetries`, `ResultsHttpClient.cs:198-205`, `:627`); the
/// options' own default of 5 (`StorageClientOptions.cs:33`) is replaced.
const SDK_ATTEMPTS: u32 = 4;

/// `DefaultNetworkTimeoutInSeconds` (`ResultsHttpClient.cs:626`). The
/// response policy that applies it sits after the retry policy
/// (`HttpPipelineBuilder.cs:158-186`), so each attempt has its own.
pub const SDK_TIMEOUT: Duration = Duration::from_secs(30);

/// `RetryOptions`: the first wait and the longest computed wait.
const SDK_DELAY_MS: u64 = 800;
const SDK_MAX_DELAY: Duration = Duration::from_secs(60);

/// `DelayStrategy.DefaultJitterFactor` 0.2: each wait is 80 to 120 percent
/// of the computed one, in thousandths.
const JITTER_PER_MILLE: Range<u64> = 800..1_200;

/// The service version the SDK sends (`StorageVersionExtensions.LatestVersion`).
const SERVICE_VERSION: &str = "2026-10-06";

/// The Storage error codes that are retried at any error status
/// (`StorageResponseClassifier.cs:33-56`); compared as written.
const RETRIED_CODES: [&str; 3] = ["InternalError", "OperationTimedOut", "ServerBusy"];

const BLOB_TYPE: &str = "x-ms-blob-type";
const BLOCK_BLOB: &str = "BlockBlob";
const APPEND_BLOB: &str = "AppendBlob";
const BLOB_CONTENT_TYPE: &str = "x-ms-blob-content-type";
const BLOB_SEALED: &str = "x-ms-blob-sealed";

/// The content type `StringContent("")` carries before the runner adds its
/// own (`ResultsHttpClient.cs:327-330`).
const STRING_CONTENT_TYPE: &str = "text/plain; charset=utf-8";

/// The content type of an uploaded block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentType {
    /// Step and job logs (`ResultsHttpClient.cs:463-466`, `:488-491`).
    TextPlain,
}

impl ContentType {
    fn value(self) -> HeaderValue {
        match self {
            Self::TextPlain => HeaderValue::from_static("text/plain"),
        }
    }
}

/// The bytes of one block and the content type the runner gives it.
#[derive(Clone, Copy, Debug)]
pub struct Block<'a> {
    pub content: &'a [u8],
    pub content_type: Option<ContentType>,
}

/// Uploads `block` as the whole blob at `upload`. `use_sdk` is the job
/// variable `system.github.results_upload_with_sdk`; `policy` and `pause` are
/// those of the results client, which the plain upload goes through.
///
/// # Errors
///
/// Fails on a transport error and on an answer that is not a success: only
/// 201 for the SDK upload, any 2xx for the plain one. The error shows the URL
/// without its query and never the body of the answer.
pub async fn upload_block(
    client: &Client,
    upload: &LogUpload,
    use_sdk: bool,
    block: Block<'_>,
    policy: vss::Policy,
    pause: fn(Duration) -> Duration,
) -> Result<(), ResultsError> {
    let azure = upload.blob_storage_type.as_deref() == Some(AZURE);
    if use_sdk && azure {
        sdk_upload(client, &upload.url, block, pause).await
    } else {
        plain_upload(client, &upload.url, azure, block, policy, pause).await
    }
}

/// The plain PUT: the blob type header only for an Azure blob, the content
/// type as the content header, no condition and no service version.
async fn plain_upload(
    client: &Client,
    url: &SignedUrl,
    azure: bool,
    block: Block<'_>,
    policy: vss::Policy,
    pause: fn(Duration) -> Duration,
) -> Result<(), ResultsError> {
    let build = || {
        let mut request = client.put(url.expose().clone());
        if azure {
            request = request.header(BLOB_TYPE, BLOCK_BLOB);
        }
        if let Some(kind) = block.content_type {
            request = request.header(CONTENT_TYPE, kind.value());
        }
        request.body(block.content.to_vec())
    };
    plain_send(url, build, policy, pause).await
}

/// Sends a plain request through the results client's retry; any 2xx is a
/// success (`IsSuccessStatusCode`).
async fn plain_send<B>(
    url: &SignedUrl,
    build: B,
    policy: vss::Policy,
    pause: fn(Duration) -> Duration,
) -> Result<(), ResultsError>
where
    B: FnMut() -> RequestBuilder,
{
    let shown = url.redacted();
    let response = vss::send_with(policy, &shown, build, pause).await?;
    let status = response.status();
    if status.is_success() {
        Ok(())
    } else {
        Err(ResultsError::Status { url: shown, status })
    }
}

/// Where a block sits in its log. The runner passes it as `firstBlock` and
/// `finalize` (`UploadLogFile`, `ResultsHttpClient.cs:424-451`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// The one and only block: a block blob.
    Only,
    /// The first of several: the append blob is created, then appended to.
    First,
    /// Neither first nor last: appended.
    Middle,
    /// The last of several: appended, then sealed.
    Last,
}

impl Place {
    fn first(self) -> bool {
        matches!(self, Self::Only | Self::First)
    }

    fn last(self) -> bool {
        matches!(self, Self::Only | Self::Last)
    }
}

/// Uploads one block of a log at `upload`, which the results service gives
/// anew for each block. A block in `Place::Only` goes as `upload_block`; the
/// others go to one append blob. The arguments are those of `upload_block`.
///
/// # Errors
///
/// Fails as `upload_block`, and stops at the first request that fails: a
/// failed create sends no append, and a failed append no seal.
pub async fn upload_log_block(
    client: &Client,
    upload: &LogUpload,
    use_sdk: bool,
    block: Block<'_>,
    place: Place,
    policy: vss::Policy,
    pause: fn(Duration) -> Duration,
) -> Result<(), ResultsError> {
    if place == Place::Only {
        return upload_block(client, upload, use_sdk, block, policy, pause).await;
    }
    let azure = upload.blob_storage_type.as_deref() == Some(AZURE);
    if use_sdk && azure {
        sdk_append(client, &upload.url, block, place, pause).await
    } else {
        plain_append(client, &upload.url, azure, block, place, policy, pause).await
    }
}

/// `CreateAsync` with `IfNoneMatch = *`, `AppendBlockAsync`, `SealAsync`
/// (`ResultsHttpClient.cs:291-324`, `:354-371`). Each is its own SDK request
/// with its own request id and retries.
async fn sdk_append(
    client: &Client,
    url: &SignedUrl,
    block: Block<'_>,
    place: Place,
    pause: fn(Duration) -> Duration,
) -> Result<(), ResultsError> {
    if place.first() {
        let create = |id: &str| sdk_create(client, url, block, id);
        sdk_send(url, create, StatusCode::CREATED, pause).await?;
    }
    let append = |id: &str| {
        sdk_base(client, with_comp_first(url, "appendblock"), id)
            .header(CONTENT_TYPE, "application/octet-stream")
            .body(block.content.to_vec())
    };
    sdk_send(url, append, StatusCode::CREATED, pause).await?;
    if place.last() {
        let seal = |id: &str| {
            sdk_base(client, with_comp_first(url, "seal"), id)
                .header(CONTENT_LENGTH, "0")
                .body(Vec::new())
        };
        sdk_send(url, seal, StatusCode::OK, pause).await?;
    }
    Ok(())
}

/// The append blob create (`AppendBlobRestClient.cs:42-141`): no body and
/// no `Content-Type`.
fn sdk_create(
    client: &Client,
    url: &SignedUrl,
    block: Block<'_>,
    request_id: &str,
) -> RequestBuilder {
    let mut request =
        sdk_base(client, url.expose().clone(), request_id).header(BLOB_TYPE, APPEND_BLOB);
    if let Some(kind) = block.content_type {
        request = request.header(BLOB_CONTENT_TYPE, kind.value());
    }
    request
        .header(IF_NONE_MATCH, "*")
        .header(CONTENT_LENGTH, "0")
        .body(Vec::new())
}

/// The URL of an SDK operation with `comp`. The SDK keeps the signed query
/// apart and appends it after its own query
/// (`ResultsHttpClient.cs:181-192`, `:210-224`;
/// `AzureSasCredentialSynchronousPolicy.cs:26-55`), so `comp` comes first.
fn with_comp_first(url: &SignedUrl, comp: &str) -> Url {
    let mut target = url.expose().clone();
    let signed = url.expose().query().unwrap_or_default();
    target.set_query(Some(&format!("comp={comp}&{signed}")));
    target
}

/// The upload without the SDK (`ResultsHttpClient.cs:325-351`, `:372-394`).
async fn plain_append(
    client: &Client,
    url: &SignedUrl,
    azure: bool,
    block: Block<'_>,
    place: Place,
    policy: vss::Policy,
    pause: fn(Duration) -> Duration,
) -> Result<(), ResultsError> {
    if place.first() {
        let create = || plain_create(client, url, azure, block);
        plain_send(url, create, policy, pause).await?;
    }
    let last = place.last();
    let suffix = if last {
        "comp=appendblock&seal=true"
    } else {
        "comp=appendblock"
    };
    let append = || {
        let mut request = client.put(with_comp_last(url, suffix));
        if azure {
            // `finalize.ToString()`.
            request = request.header(BLOB_SEALED, if last { "True" } else { "False" });
        }
        request.body(block.content.to_vec())
    };
    plain_send(url, append, policy, pause).await
}

/// The append blob create without the SDK. The runner adds its content type
/// to a `StringContent("")` that already has one, which .NET refuses with a
/// `FormatException` before the request goes out
/// (`tests/fixtures/blob/plain-upload.jsonl`). `OpenRunner` sends the request
/// the runner builds, with its content type in place of the default one.
fn plain_create(client: &Client, url: &SignedUrl, azure: bool, block: Block<'_>) -> RequestBuilder {
    let mut request = client.put(url.expose().clone());
    if azure {
        request = request.header(BLOB_TYPE, APPEND_BLOB);
    }
    let kind = block.content_type.map_or(
        HeaderValue::from_static(STRING_CONTENT_TYPE),
        ContentType::value,
    );
    request
        .header(CONTENT_LENGTH, "0")
        .header(CONTENT_TYPE, kind)
        .body(Vec::new())
}

/// The runner appends `&{suffix}` to the URL text; the query is extended the
/// same way, and a fragment, which no request carries, stays out of it.
fn with_comp_last(url: &SignedUrl, suffix: &str) -> Url {
    let mut target = url.expose().clone();
    let signed = url.expose().query().unwrap_or_default();
    target.set_query(Some(&format!("{signed}&{suffix}")));
    target
}

/// `BlobClient.UploadAsync` with `IfNoneMatch = *` and the runner's retry
/// options.
async fn sdk_upload(
    client: &Client,
    url: &SignedUrl,
    block: Block<'_>,
    pause: fn(Duration) -> Duration,
) -> Result<(), ResultsError> {
    let upload = |id: &str| sdk_request(client, url, block, id);
    sdk_send(url, upload, StatusCode::CREATED, pause).await
}

/// One SDK operation: one client request id serves every attempt, and only
/// `expected` is a success.
async fn sdk_send<B>(
    url: &SignedUrl,
    build: B,
    expected: StatusCode,
    pause: fn(Duration) -> Duration,
) -> Result<(), ResultsError>
where
    B: Fn(&str) -> RequestBuilder,
{
    let request_id = request_id();
    let mut retries = 0;
    loop {
        let outcome = build(&request_id).send().await;
        match sdk_wait(retries, &outcome, SystemTime::now()) {
            Some(wait) => {
                tokio::time::sleep(pause(wait)).await;
                retries += 1;
            }
            None => return sdk_result(outcome, expected, url.redacted()),
        }
    }
}

/// The headers every SDK request carries.
fn sdk_base(client: &Client, target: Url, request_id: &str) -> RequestBuilder {
    client
        .put(target)
        .timeout(SDK_TIMEOUT)
        .header("x-ms-version", SERVICE_VERSION)
        .header(ACCEPT, "application/xml")
        .header("x-ms-client-request-id", request_id)
        .header("x-ms-return-client-request-id", "true")
}

/// The block blob upload the SDK sends, header for header as recorded.
fn sdk_request(
    client: &Client,
    url: &SignedUrl,
    block: Block<'_>,
    request_id: &str,
) -> RequestBuilder {
    let mut request =
        sdk_base(client, url.expose().clone(), request_id).header(BLOB_TYPE, BLOCK_BLOB);
    if let Some(kind) = block.content_type {
        request = request.header(BLOB_CONTENT_TYPE, kind.value());
    }
    request
        .header(IF_NONE_MATCH, "*")
        .header(CONTENT_TYPE, "application/octet-stream")
        .body(block.content.to_vec())
}

/// Each SDK operation takes one status as success: 201 for a block blob
/// upload (`BlockBlobRestClient.cs:210-215`), an append blob create and an
/// append (`AppendBlobRestClient.cs:174-180`, `:339-345`), 200 for a seal
/// (`:660-666`). The answer is dropped unread.
fn sdk_result(
    outcome: Result<Response, reqwest::Error>,
    expected: StatusCode,
    shown: String,
) -> Result<(), ResultsError> {
    match outcome {
        Ok(response) if response.status() == expected => Ok(()),
        Ok(response) => Err(ResultsError::Status {
            url: shown,
            status: response.status(),
        }),
        Err(source) => Err(HttpError::Transport {
            url: shown,
            source: source.without_url(),
        }
        .into()),
    }
}

/// The wait before the next attempt after `retries` retries, or `None` when
/// `outcome` is final (`RetryPolicy.cs:112-146`, `:198-213`). Every
/// transport error is retried, the attempt timeout included
/// (`ResponseClassifier.IsRetriable`).
fn sdk_wait(
    retries: u32,
    outcome: &Result<Response, reqwest::Error>,
    now: SystemTime,
) -> Option<Duration> {
    if retries + 1 >= SDK_ATTEMPTS {
        return None;
    }
    let asked = match outcome {
        Ok(response) if sdk_retries(response.status(), response.headers()) => {
            server_delay(response.headers(), now)
        }
        Ok(_) => return None,
        Err(_) => None,
    };
    Some(sdk_delay(
        retries + 1,
        random_millis(JITTER_PER_MILLE),
        asked,
    ))
}

/// An error answer (4xx or 5xx, `ResponseClassifier.IsErrorResponse`) the
/// SDK sends again: 408, 429, 500, 502, 503, 504, or a retried Storage error
/// code.
fn sdk_retries(status: StatusCode, headers: &HeaderMap) -> bool {
    let code = status.as_u16();
    if !(400..600).contains(&code) {
        return false;
    }
    matches!(code, 408 | 429 | 500 | 502 | 503 | 504)
        || retried_code(headers, "x-ms-error-code")
        || retried_code(headers, "x-ms-copy-source-error-code")
}

fn retried_code(headers: &HeaderMap, name: &str) -> bool {
    Sent::read(headers, name)
        .value()
        .is_some_and(|value| RETRIED_CODES.iter().any(|code| value == *code))
}

/// A response header as `Response.Headers.TryGetValue` gives it to the SDK.
/// Repeated values are joined with a comma
/// (`HttpClientTransport.Request.cs:404-439`), and no integer or error code
/// the SDK compares holds one, so a repeated header is present but unreadable.
enum Sent<'a> {
    Absent,
    Once(&'a HeaderValue),
    Repeated,
}

impl<'a> Sent<'a> {
    fn read(headers: &'a HeaderMap, name: &str) -> Self {
        let mut values = headers.get_all(name).iter();
        match (values.next(), values.next()) {
            (None, _) => Self::Absent,
            (Some(value), None) => Self::Once(value),
            (Some(_), Some(_)) => Self::Repeated,
        }
    }

    fn value(self) -> Option<&'a HeaderValue> {
        match self {
            Self::Once(value) => Some(value),
            Self::Absent | Self::Repeated => None,
        }
    }
}

/// `DelayStrategy.GetNextDelay` for retry `retry` (1 for the first):
/// `0.8 s * 2^(retry - 1)` scaled by `jitter_per_mille` thousandths, at most
/// 60 s, and never shorter than the wait the server `asked` for. The server's
/// wait has no upper bound, as in the SDK.
fn sdk_delay(retry: u32, jitter_per_mille: u64, asked: Option<Duration>) -> Duration {
    let base = SDK_DELAY_MS.saturating_mul(2_u64.saturating_pow(retry.saturating_sub(1)));
    // Milliseconds times thousandths are microseconds.
    let computed = Duration::from_micros(base.saturating_mul(jitter_per_mille));
    let capped = computed.min(SDK_MAX_DELAY);
    asked.map_or(capped, |asked| asked.max(capped))
}

/// `ResponseHeaders.RetryAfter` (`ResponseHeaders.cs:81-108`): milliseconds
/// from `retry-after-ms`, else from `x-ms-retry-after-ms`, then seconds or an
/// HTTP date from `Retry-After`. A negative value asks for no wait; a date in
/// the past and an unreadable value ask for nothing.
fn server_delay(headers: &HeaderMap, now: SystemTime) -> Option<Duration> {
    let millis = match Sent::read(headers, "retry-after-ms") {
        Sent::Absent => Sent::read(headers, "x-ms-retry-after-ms"),
        present => present,
    };
    if let Some(millis) = millis.value().and_then(int32) {
        return Some(u64::try_from(millis).map_or(Duration::ZERO, Duration::from_millis));
    }
    let value = Sent::read(headers, RETRY_AFTER.as_str()).value()?;
    if let Some(seconds) = int32(value) {
        return Some(u64::try_from(seconds).map_or(Duration::ZERO, Duration::from_secs));
    }
    let text = value.to_str().ok()?;
    httpdate::parse_http_date(text.trim())
        .ok()?
        .duration_since(now)
        .ok()
}

fn int32(value: &HeaderValue) -> Option<i32> {
    value.to_str().ok().and_then(http::int32)
}

/// A new GUID in the lower-case `D` form, as `Guid.NewGuid` gives the SDK
/// (`HttpClientTransport.Request.cs:34-36`): random, version 4. The bits come
/// from the standard library's per-process random hash keys.
fn request_id() -> String {
    let high = RandomState::new().hash_one(0_u8);
    let low = RandomState::new().hash_one(1_u8);
    let mut bits = (u128::from(high) << 64) | u128::from(low);
    bits = (bits & !(0xf_u128 << 76)) | (0x4_u128 << 76);
    bits = (bits & !(0x3_u128 << 62)) | (0x2_u128 << 62);
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        bits >> 96,
        (bits >> 80) & 0xffff,
        (bits >> 64) & 0xffff,
        (bits >> 48) & 0xffff,
        bits & 0xffff_ffff_ffff,
    )
}

#[cfg(test)]
#[path = "blob_tests.rs"]
mod tests;
