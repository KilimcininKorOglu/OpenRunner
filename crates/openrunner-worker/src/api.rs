//! What the docker CLI makes of the engine's answers: the API version it
//! settles on after the ping, the URL it names in an error, the text of a
//! refused request, and the text of a socket it cannot reach.
//!
//! The source is the moby client the recorded CLI vendors (`ping.go`,
//! `client.go`, `utils.go`, `request.go`) and the Go that built the CLI
//! (`net/url`, `net/http/status.go`, `strings.TrimSpace`). Every rule is
//! measured: a stand-in engine answered the CLI
//! (`tests/fixtures/docker/engine-answers.jsonl`).

use std::fmt;

use crate::jsonmessage;

/// The most the CLI's reader takes of an error body (`checkResponseErr`).
pub const BODY_LIMIT: usize = 1024 * 1024;

/// An engine API version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ApiVersion {
    major: i64,
    minor: i64,
}

impl ApiVersion {
    /// The newest version the CLI speaks (moby client `MaxAPIVersion`).
    pub const MAX: Self = Self {
        major: 1,
        minor: 57,
    };
    /// The oldest version the CLI accepts (`MinAPIVersion`).
    pub const MIN: Self = Self {
        major: 1,
        minor: 40,
    };

    /// The version the CLI uses after a ping whose answer carried
    /// `header` as `Api-Version`: the engine's when it is not newer than
    /// the CLI's, else the CLI's. An absent, empty, unreadable or too old
    /// version leaves the CLI's own; the CLI then pings again before the
    /// next request, which `OpenRunner` does not.
    #[must_use]
    pub fn negotiate(header: Option<&[u8]>) -> Self {
        header
            .and_then(Self::parse)
            .filter(|version| *version >= Self::MIN)
            .map_or(Self::MAX, |version| version.min(Self::MAX))
    }

    /// `parseAPIVersion`: two decimal integers around the first `.`, each
    /// as Go `strconv.Atoi` reads it. The HTTP reader has already dropped
    /// the spaces and tabs around a header value.
    fn parse(header: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(header).ok()?.trim_matches([' ', '\t']);
        let (major, minor) = text.split_once('.')?;
        Some(Self {
            major: major.parse().ok()?,
            minor: minor.parse().ok()?,
        })
    }
}

impl fmt::Display for ApiVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// The section of a URL Go escapes a byte for (`net/url` `encoding`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Host,
    Path,
    QueryComponent,
}

/// Go `shouldEscape`.
fn should_escape(byte: u8, section: Section) -> bool {
    if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
        return false;
    }
    if section == Section::Host && b"!$&'()*+,;=:[]<>\"".contains(&byte) {
        return false;
    }
    match section {
        Section::Path => !b"$&+,/:;=@".contains(&byte),
        Section::Host | Section::QueryComponent => true,
    }
}

/// Go `url.escape`: `%` and two upper-case hex digits for each byte the
/// section does not allow; a space in a query component is `+`.
fn escape(bytes: &[u8], section: Section, out: &mut Vec<u8>) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &byte in bytes {
        if byte == b' ' && section == Section::QueryComponent {
            out.push(b'+');
        } else if should_escape(byte, section) {
            out.extend_from_slice(&[
                b'%',
                HEX[usize::from(byte >> 4)],
                HEX[usize::from(byte & 15)],
            ]);
        } else {
            out.push(byte);
        }
    }
}

/// The request target the CLI sends: the path as Go escapes a URL path,
/// and the query as Go `url.Values.Encode` writes it, sorted by key (a
/// stable sort, so the values of one key keep their order).
#[must_use]
pub fn request_target(path: &str, query: &[(&str, &str)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(path.len());
    escape(path.as_bytes(), Section::Path, &mut out);
    let mut pairs = query.to_vec();
    pairs.sort_by_key(|(key, _)| *key);
    for (index, (key, value)) in pairs.iter().enumerate() {
        out.push(if index == 0 { b'?' } else { b'&' });
        escape(key.as_bytes(), Section::QueryComponent, &mut out);
        out.push(b'=');
        escape(value.as_bytes(), Section::QueryComponent, &mut out);
    }
    out
}

/// The request URL the CLI names in an error: `http://`, the socket path
/// escaped as Go escapes a host, then the request target.
#[must_use]
pub fn request_url(socket: &[u8], target: &[u8]) -> Vec<u8> {
    let mut out = b"http://".to_vec();
    escape(socket, Section::Host, &mut out);
    out.extend_from_slice(target);
    out
}

/// Go `http.StatusText`: the classic names, an empty text for a code it
/// does not know.
const STATUS_TEXTS: [(u16, &str); 62] = [
    (100, "Continue"),
    (101, "Switching Protocols"),
    (102, "Processing"),
    (103, "Early Hints"),
    (200, "OK"),
    (201, "Created"),
    (202, "Accepted"),
    (203, "Non-Authoritative Information"),
    (204, "No Content"),
    (205, "Reset Content"),
    (206, "Partial Content"),
    (207, "Multi-Status"),
    (208, "Already Reported"),
    (226, "IM Used"),
    (300, "Multiple Choices"),
    (301, "Moved Permanently"),
    (302, "Found"),
    (303, "See Other"),
    (304, "Not Modified"),
    (305, "Use Proxy"),
    (307, "Temporary Redirect"),
    (308, "Permanent Redirect"),
    (400, "Bad Request"),
    (401, "Unauthorized"),
    (402, "Payment Required"),
    (403, "Forbidden"),
    (404, "Not Found"),
    (405, "Method Not Allowed"),
    (406, "Not Acceptable"),
    (407, "Proxy Authentication Required"),
    (408, "Request Timeout"),
    (409, "Conflict"),
    (410, "Gone"),
    (411, "Length Required"),
    (412, "Precondition Failed"),
    (413, "Request Entity Too Large"),
    (414, "Request URI Too Long"),
    (415, "Unsupported Media Type"),
    (416, "Requested Range Not Satisfiable"),
    (417, "Expectation Failed"),
    (418, "I'm a teapot"),
    (421, "Misdirected Request"),
    (422, "Unprocessable Entity"),
    (423, "Locked"),
    (424, "Failed Dependency"),
    (425, "Too Early"),
    (426, "Upgrade Required"),
    (428, "Precondition Required"),
    (429, "Too Many Requests"),
    (431, "Request Header Fields Too Large"),
    (451, "Unavailable For Legal Reasons"),
    (500, "Internal Server Error"),
    (501, "Not Implemented"),
    (502, "Bad Gateway"),
    (503, "Service Unavailable"),
    (504, "Gateway Timeout"),
    (505, "HTTP Version Not Supported"),
    (506, "Variant Also Negotiates"),
    (507, "Insufficient Storage"),
    (508, "Loop Detected"),
    (510, "Not Extended"),
    (511, "Network Authentication Required"),
];

fn status_text(code: u16) -> &'static str {
    STATUS_TEXTS
        .binary_search_by_key(&code, |(known, _)| *known)
        .map_or("", |index| STATUS_TEXTS[index].1)
}

/// Go `unicode.IsSpace`.
fn is_space(c: char) -> bool {
    matches!(
        c,
        '\t'..='\r'
            | ' '
            | '\u{85}'
            | '\u{a0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200a}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202f}'
            | '\u{205f}'
            | '\u{3000}'
    )
}

/// The space character `bytes` starts with, as its length.
fn leading_space(bytes: &[u8]) -> Option<usize> {
    let c = bytes.utf8_chunks().next()?.valid().chars().next()?;
    is_space(c).then(|| c.len_utf8())
}

/// The space character `bytes` ends with, as its length. Every space is
/// at most three bytes long.
fn trailing_space(bytes: &[u8]) -> Option<usize> {
    (1..=bytes.len().min(3)).find(|&length| {
        std::str::from_utf8(&bytes[bytes.len() - length..])
            .is_ok_and(|tail| tail.chars().count() == 1 && tail.chars().all(is_space))
    })
}

/// Go `strings.TrimSpace` on bytes: the space characters at both ends go;
/// a byte that is not part of a valid character stops the trimming.
fn trim_space(mut bytes: &[u8]) -> &[u8] {
    while let Some(length) = leading_space(bytes) {
        bytes = &bytes[length..];
    }
    while let Some(length) = trailing_space(bytes) {
        bytes = &bytes[..bytes.len() - length];
    }
    bytes
}

/// What the engine answered to a request with a status from 400 up.
pub struct Refusal<'a> {
    /// The status line after the version: the code, a space and the
    /// reason as the engine sent it (Go `Response.Status`).
    pub status: &'a [u8],
    pub code: u16,
    /// The first `Content-Type` value.
    pub content_type: Option<&'a [u8]>,
    /// The body, at most [`BODY_LIMIT`] bytes of it.
    pub body: &'a [u8],
}

/// The error text the CLI prints for a refused request
/// (`checkResponseErr`), without its line break; `url` from
/// [`request_url`].
#[must_use]
pub fn refusal_text(refusal: &Refusal<'_>, url: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    if refusal.body.len() >= BODY_LIMIT || refusal.body.is_empty() {
        out.extend_from_slice(b"request returned ");
        out.extend_from_slice(refusal.status);
        if !refusal.body.is_empty() {
            out.extend_from_slice(format!(" with a message (> {BODY_LIMIT} bytes)").as_bytes());
        }
        out.extend_from_slice(b" for API route and version ");
        out.extend_from_slice(url);
        out.extend_from_slice(b", check if the server supports the requested API version");
        return out;
    }
    if refusal.content_type != Some(b"application/json".as_slice()) {
        out.extend_from_slice(b"Error response from daemon: ");
        out.extend_from_slice(trim_space(refusal.body));
        return out;
    }
    match jsonmessage::error_message(refusal.body) {
        Err(error) => out.extend_from_slice(format!("error reading JSON: {error}").as_bytes()),
        Ok(message) if message.is_empty() => out.extend_from_slice(
            format!(
                "Error response from daemon: API returned a {} ({}) but provided no error-message",
                refusal.code,
                status_text(refusal.code)
            )
            .as_bytes(),
        ),
        Ok(message) => {
            out.extend_from_slice(b"Error response from daemon: ");
            out.extend_from_slice(trim_space(message.as_bytes()));
        }
    }
    out
}

/// Why the CLI could not reach the engine's socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unreachable {
    /// The connect failed with `EACCES` or `EPERM`.
    Permission,
    /// The connect failed with `ENOENT`.
    Missing,
    /// Any other connect failure: refused, not a socket, a path through a
    /// file.
    Other,
}

/// The error text the CLI prints when the connect to the socket fails
/// (`doRequest`), without its line break.
#[must_use]
pub fn unreachable_text(why: Unreachable, socket: &[u8]) -> Vec<u8> {
    let (before, after): (&[u8], &[u8]) = match why {
        Unreachable::Permission => (
            b"permission denied while trying to connect to the docker API at unix://",
            b"",
        ),
        Unreachable::Missing => (
            b"failed to connect to the docker API at unix://",
            b"; check if the path is correct and if the daemon is running: dial unix ",
        ),
        Unreachable::Other => (
            b"Cannot connect to the Docker daemon at unix://",
            b". Is the docker daemon running?",
        ),
    };
    let mut out = before.to_vec();
    out.extend_from_slice(socket);
    out.extend_from_slice(after);
    if why == Unreachable::Missing {
        out.extend_from_slice(socket);
        out.extend_from_slice(b": connect: no such file or directory");
    }
    out
}

#[cfg(test)]
#[path = "api_tests.rs"]
pub(crate) mod tests;
