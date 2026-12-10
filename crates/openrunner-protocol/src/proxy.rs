//! The proxy the official runner takes from the environment
//! (`RunnerWebProxy.cs`): `https_proxy` and `http_proxy`, each read under its
//! lower-case name first, and the `no_proxy` bypass list. `ALL_PROXY` is not
//! read, and loopback destinations never go through a proxy.

use std::collections::HashSet;
use std::fmt;
use std::net::Ipv6Addr;
use std::sync::Arc;

use percent_encoding::percent_decode_str;
use reqwest::{ClientBuilder, Proxy, Url};
use url::Host;

/// The variables of the HTTPS proxy, in the order they are read.
const HTTPS_NAMES: [&str; 2] = ["https_proxy", "HTTPS_PROXY"];
/// The variables of the HTTP proxy, in the order they are read.
const HTTP_NAMES: [&str; 2] = ["http_proxy", "HTTP_PROXY"];
/// The variables of the bypass list, in the order they are read.
const NO_PROXY_NAMES: [&str; 2] = ["no_proxy", "NO_PROXY"];

/// The proxies of the environment and the destinations that bypass them.
#[derive(Clone, Default)]
pub struct Proxies {
    https: Option<Address>,
    http: Option<Address>,
    bypass: Vec<Bypass>,
    /// The `no_proxy` value as the environment holds it, not trimmed.
    no_proxy: Option<String>,
}

/// A proxy URL without its user information, the Basic credentials taken
/// from it, the address as written, credentials included, and the password
/// as that text writes it.
#[derive(Clone)]
struct Address {
    url: Url,
    credentials: Option<(String, String)>,
    text: String,
    written_password: Option<String>,
}

/// A `no_proxy` entry: a host, or `.suffix`, or `*`, and an optional port.
#[derive(Clone)]
struct Bypass {
    host: String,
    port: Option<String>,
}

/// A proxy variable whose value is not an `http` or `https` URL. The value
/// is never shown, as it may carry a password.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unusable(pub &'static str);

impl fmt::Display for Unusable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} does not hold an http or https proxy URL; requests go without this proxy.",
            self.0
        )
    }
}

impl Proxies {
    /// The proxies `variable` gives, and each proxy variable whose value
    /// cannot be used. The official runner leaves such a value out without
    /// a word; the requests go without a proxy in both.
    pub fn from_env(variable: &dyn Fn(&str) -> Option<String>) -> (Self, Vec<Unusable>) {
        let mut unusable = Vec::new();
        let mut address = |names: [&'static str; 2]| {
            let (name, value) = read(variable, names)?;
            let parsed = parse_address(&value);
            if parsed.is_none() {
                unusable.push(Unusable(name));
            }
            parsed
        };
        let http = address(HTTP_NAMES);
        let https = address(HTTPS_NAMES);
        let no_proxy = if http.is_some() || https.is_some() {
            NO_PROXY_NAMES
                .into_iter()
                .find_map(|name| variable(name).filter(|value| !value.is_empty()))
        } else {
            None
        };
        let bypass = no_proxy.as_deref().map_or_else(Vec::new, bypass_list);
        let proxies = Self {
            https,
            http,
            bypass,
            no_proxy,
        };
        (proxies, unusable)
    }

    /// The proxy variables the runner gives a job container
    /// (`ContainerInfo.cs:253-271`), in its order: each proxy address as
    /// written, credentials included, under both cases, then the `no_proxy`
    /// value as the environment holds it (`RunnerWebProxy.cs:76-145`).
    #[must_use]
    pub fn container_env(&self) -> Vec<(&'static str, &str)> {
        let mut env = Vec::new();
        let addresses = [
            ("HTTP_PROXY", "http_proxy", &self.http),
            ("HTTPS_PROXY", "https_proxy", &self.https),
        ];
        for (upper, lower, address) in addresses {
            if let Some(address) = address {
                env.extend([
                    (upper, address.text.as_str()),
                    (lower, address.text.as_str()),
                ]);
            }
        }
        if let Some(no_proxy) = &self.no_proxy {
            env.extend([
                ("NO_PROXY", no_proxy.as_str()),
                ("no_proxy", no_proxy.as_str()),
            ]);
        }
        env
    }

    /// The proxy for `destination`, or `None` when it goes direct
    /// (`GetProxy` and `IsBypassed`, `RunnerWebProxy.cs:181-211`).
    #[must_use]
    pub fn proxy_for(&self, destination: &Url) -> Option<&Url> {
        let address = if is_secure(destination) {
            self.https.as_ref()
        } else {
            self.http.as_ref()
        }?;
        if is_loopback(destination) || self.is_listed(destination) {
            return None;
        }
        Some(&address.url)
    }

    /// The proxy passwords for the secret masker: the http proxy's, then the
    /// https proxy's, each unescaped and only when it is not empty, as the
    /// runner adds them (`HostContext.cs:178-212`). After each comes the
    /// password as the address text writes it, when that differs (deviation,
    /// not runner behaviour): the runner's encoders give only the
    /// `Uri.EscapeDataString` form, so a password written with other escapes,
    /// such as `%2f` or `%41` or an unescaped `!`, stayed visible in the proxy
    /// variables of the container's command line.
    #[must_use]
    pub fn passwords(&self) -> Vec<&str> {
        let mut passwords = Vec::new();
        for address in [&self.http, &self.https].into_iter().flatten() {
            let Some((_, password)) = &address.credentials else {
                continue;
            };
            if password.is_empty() {
                continue;
            }
            passwords.push(password.as_str());
            if let Some(written) = &address.written_password
                && written != password
            {
                passwords.push(written.as_str());
            }
        }
        passwords
    }

    /// `builder` with these proxies added. A builder from
    /// [`crate::http::client_builder`] has no other: reqwest's own reading
    /// of the environment, `ALL_PROXY` included, is turned off there.
    pub fn apply(&self, mut builder: ClientBuilder) -> ClientBuilder {
        let rules = Arc::new(self.clone());
        for (secure, address) in [(true, &self.https), (false, &self.http)] {
            let Some(address) = address else {
                continue;
            };
            let rules = Arc::clone(&rules);
            let mut proxy = Proxy::custom(move |url| {
                (is_secure(url) == secure)
                    .then(|| rules.proxy_for(url).cloned())
                    .flatten()
            });
            if let Some((username, password)) = &address.credentials {
                proxy = proxy.basic_auth(username, password);
            }
            builder = builder.proxy(proxy);
        }
        builder
    }

    /// `IsUriInBypassList` (`RunnerWebProxy.cs:213-250`).
    fn is_listed(&self, destination: &Url) -> bool {
        let host = destination
            .host_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let port = destination
            .port_or_known_default()
            .map(|port| port.to_string());
        self.bypass.iter().any(|entry| {
            let port_matches = entry.port.is_none() || entry.port == port;
            entry.host == "*" || (port_matches && host_matches(&entry.host, &host))
        })
    }
}

/// The lower-case variable when it is not empty, else the upper-case one,
/// trimmed (`RunnerWebProxy.cs:47-65`); `None` when that leaves nothing.
fn read(
    variable: &dyn Fn(&str) -> Option<String>,
    names: [&'static str; 2],
) -> Option<(&'static str, String)> {
    let (name, value) = names.into_iter().find_map(|name| {
        variable(name)
            .filter(|value| !value.is_empty())
            .map(|value| (name, value))
    })?;
    let value = value.trim();
    (!value.is_empty()).then(|| (name, value.to_owned()))
}

/// A proxy URL. A value with no scheme gets `http://`, which the official
/// runner does after Go's rule (`RunnerWebProxy.cs:252-265`). Only `http`
/// and `https` proxies with a host are taken.
fn parse_address(value: &str) -> Option<Address> {
    let text = if value.contains("://") {
        value.to_owned()
    } else {
        format!("http://{value}")
    };
    let mut url = Url::parse(&text).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return None;
    }
    let credentials = credentials(&url);
    url.set_username("").ok()?;
    url.set_password(None).ok()?;
    let written_password = written_password(&text);
    Some(Address {
        url,
        credentials,
        text,
        written_password,
    })
}

/// The password as `text` writes it, not unescaped: the user information
/// (before the last `@` of the authority, as the URL parser reads it) cut
/// where [`credentials`] cuts the unescaped text, `%3A` counting as a colon.
/// `None` when that is empty.
fn written_password(text: &str) -> Option<String> {
    let rest = text.split_once("://")?.1;
    let authority = rest.split(['/', '\\', '?', '#']).next()?;
    let (info, _) = authority.rsplit_once('@')?;
    let (_, password) = split_user_info(info, true)?;
    (!password.is_empty()).then(|| password.to_owned())
}

/// The user information unescaped and split as the runner splits it
/// (`RunnerWebProxy.cs:85-103`).
fn credentials(url: &Url) -> Option<(String, String)> {
    let raw = match url.password() {
        Some(password) => format!("{}:{password}", url.username()),
        None => url.username().to_owned(),
    };
    let info = percent_decode_str(&raw).decode_utf8_lossy();
    let (username, password) = split_user_info(&info, false)?;
    Some((username.to_owned(), password.to_owned()))
}

/// `Split(':', 2, StringSplitOptions.RemoveEmptyEntries)`, measured on the
/// runner's target framework: colons at the start are skipped, the user name runs to the next
/// colon, the colons after it are skipped, and the password is the rest,
/// colons at its end kept (`::u` gives `u`; `u::p:` gives `u` and `p:`).
/// With `escaped`, `%3A` in either case is a colon too. `None` when only
/// colons are left.
fn split_user_info(info: &str, escaped: bool) -> Option<(&str, &str)> {
    let start = skip_colons(info, 0, escaped);
    if start == info.len() {
        return None;
    }
    let end = (start..info.len())
        .find(|&at| colon_at(info, at, escaped).is_some())
        .unwrap_or(info.len());
    let password = &info[skip_colons(info, end, escaped)..];
    Some((&info[start..end], password))
}

/// The first byte from `at` on that does not start a colon.
fn skip_colons(info: &str, mut at: usize, escaped: bool) -> usize {
    while let Some(length) = colon_at(info, at, escaped) {
        at += length;
    }
    at
}

/// The length of the colon that starts at byte `at`: `:`, or with `escaped`
/// `%3A` in either case.
fn colon_at(info: &str, at: usize, escaped: bool) -> Option<usize> {
    let rest = info.as_bytes().get(at..)?;
    if rest.first() == Some(&b':') {
        return Some(1);
    }
    let percent = rest
        .get(..3)
        .is_some_and(|three| three.eq_ignore_ascii_case(b"%3a"));
    (escaped && percent).then_some(3)
}

/// The `no_proxy` entries: split at commas, trimmed, each once whatever
/// its case; IPv4 addresses are left out (`RunnerWebProxy.cs:140-178`).
fn bypass_list(value: &str) -> Vec<Bypass> {
    let mut seen = HashSet::new();
    let mut list = Vec::new();
    for entry in value.split(',').map(str::trim) {
        if entry.is_empty() || !seen.insert(entry.to_ascii_lowercase()) {
            continue;
        }
        let mut parts = entry.splitn(2, ':').filter(|part| !part.is_empty());
        let Some(host) = parts.next() else {
            continue;
        };
        if is_ipv4(host) {
            continue;
        }
        list.push(Bypass {
            host: host.to_ascii_lowercase(),
            port: parts.next().map(str::to_owned),
        });
    }
    list
}

/// The runner's IPv4 pattern: four decimal numbers from 0 to 255 without
/// leading zeros (`RunnerWebProxy.cs:28`).
fn is_ipv4(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    parts.len() == 4 && parts.iter().all(|part| is_octet(part))
}

fn is_octet(part: &str) -> bool {
    let digits = !part.is_empty() && part.len() <= 3 && part.bytes().all(|b| b.is_ascii_digit());
    let no_leading_zero = part == "0" || !part.starts_with('0');
    digits && no_leading_zero && part.parse::<u16>().is_ok_and(|n| n <= 255)
}

/// A `.suffix` entry matches the end of the host; any other entry matches
/// the host or a name under it (`RunnerWebProxy.cs:234-241`).
fn host_matches(entry: &str, host: &str) -> bool {
    if entry.starts_with('.') {
        return host.ends_with(entry);
    }
    host == entry || host.ends_with(&format!(".{entry}"))
}

fn is_secure(url: &Url) -> bool {
    matches!(url.scheme(), "https" | "wss")
}

/// `Uri.IsLoopback`: the names `localhost` and `loopback`, 127.0.0.0/8,
/// `::1`, and 127.0.0.1 written as `::127.0.0.1` or `::ffff:127.0.0.1`.
fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(name)) => {
            name.eq_ignore_ascii_case("localhost") || name.eq_ignore_ascii_case("loopback")
        }
        Some(Host::Ipv4(address)) => address.octets()[0] == 127,
        Some(Host::Ipv6(address)) => is_loopback_v6(address),
        None => false,
    }
}

fn is_loopback_v6(address: Ipv6Addr) -> bool {
    let s = address.segments();
    if s[..5] != [0; 5] {
        return false;
    }
    let one = s[5] == 0 && s[6] == 0 && s[7] == 1;
    let embedded = s[6] == 0x7f00 && s[7] == 1 && (s[5] == 0 || s[5] == 0xffff);
    one || embedded
}

#[cfg(test)]
#[path = "proxy_tests.rs"]
mod tests;
