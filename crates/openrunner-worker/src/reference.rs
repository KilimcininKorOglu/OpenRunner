//! The job image reference, read as the docker CLI reads it in
//! `docker pull {image}` (the runner's `DockerPull`,
//! `DockerCommandManager.cs:96-100`).
//!
//! The CLI (`cli/command/image/pull.go`) parses the reference with
//! distribution/reference `ParseNormalizedNamed`, adds the tag `latest` to a
//! name alone and prints `Using default tag: latest`, asks the engine for the
//! image, and prints the reference in full. The engine client
//! (`client/image_pull.go`) parses the familiar form of the reference again
//! and sends that name as `fromImage`, and the digest, else the tag, as
//! `tag`. Digests are checked as go-digest `Validate` checks them.
//!
//! Go's `\w` and `[[:xdigit:]]` are ASCII, so the patterns spell their
//! classes out. Go's `strings.ToLower` maps each rune on its own; see
//! [`go_lower`]. The recorded CLI is built with a Go whose Unicode tables
//! are version 17.0.0; the pinned Rust toolchain has newer ones, so the
//! case mapping comes from that Go's tables.

use std::fmt;
use std::sync::LazyLock;

use regex::Regex;

use crate::go_unicode::to_lower;

/// The line the CLI prints before the pull of a name without tag or digest.
pub const DEFAULT_TAG_LINE: &str = "Using default tag: latest";

const DEFAULT_TAG: &str = "latest";
const DEFAULT_DOMAIN: &str = "docker.io";
const LEGACY_DEFAULT_DOMAIN: &str = "index.docker.io";
const LOCALHOST: &str = "localhost";
const OFFICIAL_REPO_PREFIX: &str = "library/";
const NAME_TOTAL_LENGTH_MAX: usize = 255;

// distribution/reference regexp.go.
const ALPHANUMERIC: &str = "[a-z0-9]+";
const SEPARATOR: &str = "(?:[._]|__|[-]+)";
const DOMAIN_NAME_COMPONENT: &str = "(?:[a-zA-Z0-9]|[a-zA-Z0-9][a-zA-Z0-9-]*[a-zA-Z0-9])";
const OPTIONAL_PORT: &str = "(?::[0-9]+)?";
const TAG: &str = "[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}";
const DIGEST: &str = "[A-Za-z][A-Za-z0-9]*(?:[-_+.][A-Za-z][A-Za-z0-9]*)*[:][0-9A-Fa-f]{32,}";
const IPV6_ADDRESS: &str = r"\[(?:[a-fA-F0-9:]+)\]";
const ANCHORED_IDENTIFIER: &str = "^[a-f0-9]{64}$";
// go-digest digest.go `DigestRegexpAnchored`.
const ANCHORED_DIGEST: &str = "^[a-z0-9]+(?:[.+_-][a-z0-9]+)*:[a-zA-Z0-9=_-]+$";

/// Why the CLI refuses an image reference. Each text is the error the CLI
/// prints, followed by a line break, on stderr; it then exits with 1.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReferenceError {
    /// The whole reference is 64 lowercase hex digits (`normalize.go`).
    #[error("invalid repository name ({0}), cannot specify 64-byte hexadecimal strings")]
    Identifier(String),
    /// The repository part before the first `:` has uppercase letters
    /// (`normalize.go`).
    #[error("invalid reference format: repository name ({0}) must be lowercase")]
    RemoteUppercase(String),
    /// `ErrReferenceInvalidFormat`.
    #[error("invalid reference format")]
    InvalidFormat,
    /// `ErrNameContainsUppercase`: the reference matches once lowercased.
    #[error("repository name must be lowercase")]
    ContainsUppercase,
    /// `ErrNameTooLong`: the path after the domain is longer than 255 bytes.
    #[error("repository name must not be more than 255 characters")]
    NameTooLong,
    /// go-digest `ErrDigestInvalidFormat`.
    #[error("invalid checksum digest format")]
    DigestFormat,
    /// go-digest `ErrDigestInvalidLength`.
    #[error("invalid checksum digest length")]
    DigestLength,
    /// go-digest `ErrDigestUnsupported`.
    #[error("unsupported digest algorithm")]
    DigestUnsupported,
    /// The reference patterns did not compile; the CLI has no text for it.
    #[error("the image reference patterns do not compile: {0}")]
    Pattern(String),
}

/// What `docker pull {image}` does with the reference before and after it
/// asks the engine.
#[derive(Debug, PartialEq, Eq)]
pub struct Pull {
    /// The CLI printed [`DEFAULT_TAG_LINE`] first.
    pub default_tag: bool,
    /// The `fromImage` query value of `POST /images/create`.
    pub from_image: String,
    /// The `tag` query value: the digest when there is one, else the tag.
    pub tag: String,
    /// The last line the CLI prints: the reference in full.
    pub reference: String,
}

/// Reads `image` as `docker pull {image}` reads it (`pull.go` `runPull`).
///
/// # Errors
///
/// The error the CLI prints for a reference it refuses.
pub fn pull(image: &str) -> Result<Pull, ReferenceError> {
    let parsed = Reference::parse_normalized_named(image)?;
    let default_tag = parsed.is_name_only();
    let reference = parsed.tag_name_only();
    let (from_image, tag) = reference.pull_query()?;
    Ok(Pull {
        default_tag,
        from_image,
        tag,
        reference: reference.to_string(),
    })
}

/// What `docker create {image}` does when the engine has no such image
/// (`create.go` `createContainer`).
#[derive(Debug, PartialEq, Eq)]
pub enum Missing {
    /// An image id or a digest: the CLI prints the engine's error and pulls
    /// nothing.
    Unnamed,
    /// A name: the CLI prints `Unable to find image '{familiar}' locally`
    /// on stderr and pulls `from_image` with `tag`.
    Named {
        familiar: String,
        from_image: String,
        tag: String,
    },
}

/// Reads `image` as `docker create` reads it, with distribution/reference
/// `ParseAnyReference`: 64 lowercase hex digits or a valid digest name no
/// repository; anything else is parsed as `docker pull` parses it.
///
/// # Errors
///
/// The error the CLI prints for a reference it refuses; it then sends no
/// create request.
pub fn create(image: &str) -> Result<Missing, ReferenceError> {
    let patterns = patterns()?;
    if patterns.identifier.is_match(image) || validate_digest(image, patterns).is_ok() {
        return Ok(Missing::Unnamed);
    }
    let reference = Reference::parse_normalized_named(image)?.tag_name_only();
    let (from_image, tag) = reference.pull_query()?;
    Ok(Missing::Named {
        familiar: reference.familiar_string(),
        from_image,
        tag,
    })
}

/// A named reference: a domain, a path, and an optional tag and digest.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Reference {
    domain: String,
    path: String,
    tag: Option<String>,
    digest: Option<String>,
}

impl Reference {
    /// `ParseNormalizedNamed`: the domain and the `library/` prefix of
    /// Docker Hub are added, then the whole reference is parsed.
    fn parse_normalized_named(text: &str) -> Result<Self, ReferenceError> {
        let patterns = patterns()?;
        if patterns.identifier.is_match(text) {
            return Err(ReferenceError::Identifier(text.to_owned()));
        }
        let (domain, remainder) = split_docker_domain(text);
        let remote = remainder
            .split_once(':')
            .map_or(remainder.as_str(), |(remote, _)| remote);
        if go_lower(remote) != remote {
            return Err(ReferenceError::RemoteUppercase(remote.to_owned()));
        }
        parse(&format!("{domain}/{remainder}"), patterns)
    }

    /// `IsNameOnly`: neither a tag nor a digest.
    fn is_name_only(&self) -> bool {
        self.tag.is_none() && self.digest.is_none()
    }

    /// `TagNameOnly`: a name alone gets the tag `latest`.
    fn tag_name_only(mut self) -> Self {
        if self.is_name_only() {
            self.tag = Some(DEFAULT_TAG.to_owned());
        }
        self
    }

    /// `FamiliarString`: Docker Hub's domain goes, and so does its
    /// `library/` prefix when no other `/` follows it.
    fn familiar_string(&self) -> String {
        let mut familiar = self.clone();
        if familiar.domain == DEFAULT_DOMAIN {
            familiar.domain.clear();
            if let Some(rest) = familiar.path.strip_prefix(OFFICIAL_REPO_PREFIX)
                && !rest.contains('/')
            {
                familiar.path = rest.to_owned();
            }
        }
        familiar.to_string()
    }

    /// The engine client's query (`image_pull.go`): it parses the familiar
    /// form again and sends that name, and the digest, else the tag after
    /// `TagNameOnly` (`getAPITagFromNamedRef`).
    fn pull_query(&self) -> Result<(String, String), ReferenceError> {
        let again = Self::parse_normalized_named(&self.familiar_string())?.tag_name_only();
        let name = again.name();
        Ok((name, again.digest.or(again.tag).unwrap_or_default()))
    }

    /// `Name`: the domain and the path, or the path when there is no domain.
    fn name(&self) -> String {
        if self.domain.is_empty() {
            self.path.clone()
        } else {
            format!("{}/{}", self.domain, self.path)
        }
    }
}

impl fmt::Display for Reference {
    /// `String`: the name, then `:tag`, then `@digest`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name())?;
        if let Some(tag) = &self.tag {
            write!(f, ":{tag}")?;
        }
        if let Some(digest) = &self.digest {
            write!(f, "@{digest}")?;
        }
        Ok(())
    }
}

struct Patterns {
    reference: Regex,
    name: Regex,
    identifier: Regex,
    digest: Regex,
}

impl Patterns {
    fn new() -> Result<Self, regex::Error> {
        let domain_name = format!(r"{DOMAIN_NAME_COMPONENT}(?:\.{DOMAIN_NAME_COMPONENT})*");
        let domain_and_port = format!("(?:{domain_name}|{IPV6_ADDRESS}){OPTIONAL_PORT}");
        let path_component = format!("{ALPHANUMERIC}(?:{SEPARATOR}{ALPHANUMERIC})*");
        let remote_name = format!("{path_component}(?:/{path_component})*");
        Ok(Self {
            reference: Regex::new(&format!(
                "^((?:{domain_and_port}/)?{remote_name})(?::({TAG}))?(?:@({DIGEST}))?$"
            ))?,
            name: Regex::new(&format!("^(?:({domain_and_port})/)?({remote_name})$"))?,
            identifier: Regex::new(ANCHORED_IDENTIFIER)?,
            digest: Regex::new(ANCHORED_DIGEST)?,
        })
    }
}

fn patterns() -> Result<&'static Patterns, ReferenceError> {
    static PATTERNS: LazyLock<Result<Patterns, regex::Error>> = LazyLock::new(Patterns::new);
    PATTERNS
        .as_ref()
        .map_err(|error| ReferenceError::Pattern(error.to_string()))
}

/// `splitDockerDomain`: the part before the first `/` is the domain when it
/// is `localhost`, holds a `.` or a `:`, or has uppercase letters;
/// `index.docker.io` becomes `docker.io`; otherwise the domain is
/// `docker.io`. A Docker Hub path without `/` gets the `library/` prefix.
fn split_docker_domain(name: &str) -> (&str, String) {
    let Some((maybe_domain, maybe_remote)) = name.split_once('/') else {
        return (DEFAULT_DOMAIN, format!("{OFFICIAL_REPO_PREFIX}{name}"));
    };
    let (domain, remote) = if maybe_domain == LEGACY_DEFAULT_DOMAIN {
        (DEFAULT_DOMAIN, maybe_remote)
    } else if maybe_domain == LOCALHOST
        || maybe_domain.contains(['.', ':'])
        || go_lower(maybe_domain) != maybe_domain
    {
        (maybe_domain, maybe_remote)
    } else {
        (DEFAULT_DOMAIN, name)
    };
    if domain == DEFAULT_DOMAIN && !remote.contains('/') {
        return (domain, format!("{OFFICIAL_REPO_PREFIX}{remote}"));
    }
    (domain, remote.to_owned())
}

/// `Parse` for a reference that has a domain, as `ParseNormalizedNamed`
/// always passes one.
fn parse(text: &str, patterns: &Patterns) -> Result<Reference, ReferenceError> {
    let Some(captures) = patterns.reference.captures(text) else {
        if patterns.reference.is_match(&go_lower(text)) {
            return Err(ReferenceError::ContainsUppercase);
        }
        return Err(ReferenceError::InvalidFormat);
    };
    let name = captures.get(1).map_or("", |found| found.as_str());
    let (domain, path) = patterns.name.captures(name).map_or(("", name), |parts| {
        (
            parts.get(1).map_or("", |found| found.as_str()),
            parts.get(2).map_or(name, |found| found.as_str()),
        )
    });
    if path.len() > NAME_TOTAL_LENGTH_MAX {
        return Err(ReferenceError::NameTooLong);
    }
    let digest = captures.get(3).map(|found| found.as_str());
    if let Some(digest) = digest {
        validate_digest(digest, patterns)?;
    }
    Ok(Reference {
        domain: domain.to_owned(),
        path: path.to_owned(),
        tag: captures.get(2).map(|found| found.as_str().to_owned()),
        digest: digest.map(str::to_owned),
    })
}

/// go-digest `Digest.Validate` with the algorithms the CLI links: sha256,
/// sha384 and sha512 take that many lowercase hex digits; any other
/// algorithm is unsupported when the digest has the general form.
fn validate_digest(digest: &str, patterns: &Patterns) -> Result<(), ReferenceError> {
    let (algorithm, encoded) = digest.split_once(':').ok_or(ReferenceError::DigestFormat)?;
    let size = match algorithm {
        "sha256" => 64,
        "sha384" => 96,
        "sha512" => 128,
        _ if patterns.digest.is_match(digest) => return Err(ReferenceError::DigestUnsupported),
        _ => return Err(ReferenceError::DigestFormat),
    };
    if encoded.len() != size {
        return Err(ReferenceError::DigestLength);
    }
    if encoded
        .bytes()
        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        Ok(())
    } else {
        Err(ReferenceError::DigestFormat)
    }
}

/// Go's `strings.ToLower`: each rune through `unicode.ToLower`, with the
/// case tables of the Go that built the recorded CLI.
fn go_lower(text: &str) -> String {
    text.chars().map(to_lower).collect()
}

#[cfg(test)]
#[path = "reference_tests.rs"]
mod tests;
