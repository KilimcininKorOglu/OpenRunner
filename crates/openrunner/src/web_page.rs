//! The page of the web interface: its files, which are part of the program,
//! and the theme and the language that the server puts in it.

use hyper::header::{self, HeaderMap};
use serde::Deserialize;

use crate::web::cookie;

/// A file of the page.
pub struct Asset {
    path: &'static str,
    pub kind: &'static str,
    pub text: &'static str,
}

const PAGE: &str = include_str!("../web/index.html");

const SCRIPT: &str = "text/javascript; charset=utf-8";

const ASSETS: [Asset; 17] = [
    Asset {
        path: "/github_app.js",
        kind: SCRIPT,
        text: include_str!("../web/github_app.js"),
    },
    Asset {
        path: "/operation.js",
        kind: SCRIPT,
        text: include_str!("../web/operation.js"),
    },
    Asset {
        path: "/registrations.js",
        kind: SCRIPT,
        text: include_str!("../web/registrations.js"),
    },
    Asset {
        path: "/settings.js",
        kind: SCRIPT,
        text: include_str!("../web/settings.js"),
    },
    Asset {
        path: "/system.js",
        kind: SCRIPT,
        text: include_str!("../web/system.js"),
    },
    Asset {
        path: "/ask.js",
        kind: SCRIPT,
        text: include_str!("../web/ask.js"),
    },
    Asset {
        path: "/style.css",
        kind: "text/css; charset=utf-8",
        text: include_str!("../web/style.css"),
    },
    Asset {
        path: "/favicon.svg",
        kind: "image/svg+xml",
        text: include_str!("../web/favicon.svg"),
    },
    Asset {
        path: "/app.js",
        kind: SCRIPT,
        text: include_str!("../web/app.js"),
    },
    Asset {
        path: "/api.js",
        kind: SCRIPT,
        text: include_str!("../web/api.js"),
    },
    Asset {
        path: "/dom.js",
        kind: SCRIPT,
        text: include_str!("../web/dom.js"),
    },
    Asset {
        path: "/texts.js",
        kind: SCRIPT,
        text: include_str!("../web/texts.js"),
    },
    Asset {
        path: "/jobs.js",
        kind: SCRIPT,
        text: include_str!("../web/jobs.js"),
    },
    Asset {
        path: "/job.js",
        kind: SCRIPT,
        text: include_str!("../web/job.js"),
    },
    Asset {
        path: "/log.js",
        kind: SCRIPT,
        text: include_str!("../web/log.js"),
    },
    Asset {
        path: "/log_lines.js",
        kind: SCRIPT,
        text: include_str!("../web/log_lines.js"),
    },
    Asset {
        path: "/markdown.js",
        kind: SCRIPT,
        text: include_str!("../web/markdown.js"),
    },
];

#[must_use]
pub fn asset(path: &str) -> Option<&'static Asset> {
    ASSETS.iter().find(|asset| asset.path == path)
}

pub const THEME_COOKIE: &str = "__Host-openrunner-theme";
pub const LANGUAGE_COOKIE: &str = "__Host-openrunner-language";

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    /// The one of the system of the reader.
    System,
    Light,
    Dark,
}

impl Theme {
    const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    En,
    Tr,
}

impl Language {
    const ALL: [Self; 2] = [Self::En, Self::Tr];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Tr => "tr",
        }
    }

    fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|known| known.name() == name)
    }

    /// The language of a request with `headers`: the known one of its
    /// cookie, else the one the browser asks for, else English.
    #[must_use]
    pub fn of(headers: &HeaderMap) -> Self {
        let asked = || {
            let accepted = headers.get(header::ACCEPT_LANGUAGE)?.to_str().ok()?;
            Self::accepted(accepted)
        };
        cookie(headers, LANGUAGE_COOKIE)
            .and_then(Self::named)
            .or_else(asked)
            .unwrap_or(Self::En)
    }

    /// The known language that `accepted`, an `Accept-Language` value, likes
    /// most; the first of several with the same weight.
    fn accepted(accepted: &str) -> Option<Self> {
        let mut best = None;
        let mut best_weight = 0.0;
        for range in accepted.split(',') {
            let mut parts = range.split(';').map(str::trim);
            let tag = parts.next().unwrap_or_default().to_ascii_lowercase();
            let weight = parts
                .find_map(|part| part.strip_prefix("q="))
                .map_or(1.0, |weight| weight.parse().unwrap_or(0.0));
            let known = tag.split('-').next().and_then(Self::named);
            if known.is_some() && weight > best_weight {
                best = known;
                best_weight = weight;
            }
        }
        best
    }
}

/// What the reader chose; a choice that is left out stays as it is.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preferences {
    pub theme: Option<Theme>,
    pub language: Option<Language>,
}

/// The page with the theme and the language of the cookies. Only a known
/// value of a cookie is used; without one the theme is the one of the system
/// and the language the one the browser asks for.
#[must_use]
pub fn page(headers: &HeaderMap) -> String {
    let theme = cookie(headers, THEME_COOKIE)
        .and_then(|name| Theme::ALL.into_iter().find(|theme| theme.name() == name))
        .unwrap_or(Theme::System);
    PAGE.replace("{{theme}}", theme.name())
        .replace("{{language}}", Language::of(headers).name())
}
