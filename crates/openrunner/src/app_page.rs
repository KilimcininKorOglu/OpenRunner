//! The pages of the server that connect a GitHub App for an admin who has
//! no open page of the server: the one that sends the form to GitHub, and
//! what the admin reads after GitHub sent the browser back. They hold no
//! script, and every value in them is written as text.

use std::cmp::Ordering;

use hyper::StatusCode;
use hyper::header::HeaderMap;

use crate::app_connect::Form;
use crate::github_app::ConnectedApp;
use crate::web::{Answer, text_answer};
use crate::web_page::Language;

/// The path of the style of the pages.
pub const STYLE_PATH: &str = "/github-app/page.css";
const STYLE: &str = include_str!("../web/github-app/page.css");

/// The answer with the style of the pages.
pub(crate) fn style() -> Answer {
    text_answer("text/css; charset=utf-8", STYLE)
}

/// What a page tells the admin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Told {
    /// The form that registers the App, with a button that sends it.
    Start(Form),
    /// The server has the App.
    Connected(ConnectedApp),
    /// The server starts to take the App, and another place tells the end.
    Taking,
    /// The server cannot take the App now, and the code stays good.
    Busy,
    /// The server did not take the App that GitHub registered.
    Failed,
    /// The address is none of a form that is out.
    Unknown,
}

/// The texts of one page in one language: the title, the paragraphs, and
/// the label of its button or link.
struct Texts {
    title: &'static str,
    lines: &'static [&'static str],
    action: &'static str,
}

const APP_LEFT: [&str; 2] = [
    "If your GitHub account shows the new App under Settings > Developer settings > GitHub \
     Apps, delete it there before you start again.",
    "GitHub hesabınızda Settings > Developer settings > GitHub Apps altında yeni App \
     görünüyorsa, yeniden başlamadan önce onu oradan silin.",
];

impl Told {
    fn english(&self) -> Texts {
        match self {
            Self::Start(_) => Texts {
                title: "Connect a GitHub App",
                lines: &[
                    "This server asks GitHub for a private App with the name below. The App can \
                     manage only the self-hosted runners of the repositories that you choose.",
                    "GitHub asks you to approve the App and then brings you back to this server.",
                ],
                action: "Continue on GitHub",
            },
            Self::Connected(_) => Texts {
                title: "The GitHub App is connected",
                lines: &[
                    "The server is connected with the App below. Choose the repositories of the \
                     App next. You can close this page then.",
                ],
                action: "Choose the repositories",
            },
            Self::Taking => Texts {
                title: "GitHub registered the App",
                lines: &[
                    "The server connects with the App now. Your AI client tells you the result. \
                     You can close this page.",
                ],
                action: "",
            },
            Self::Busy => Texts {
                title: "The server is busy",
                lines: &["The server carries out another operation. Reload this page in a moment."],
                action: "",
            },
            Self::Failed => Texts {
                title: "The GitHub App was not connected",
                lines: &[
                    "The server tells why: in the terminal of the command, or in the log of the \
                     service.",
                    APP_LEFT[0],
                ],
                action: "",
            },
            Self::Unknown => Texts {
                title: "This address is not in use",
                lines: &["Start the connection again on the server."],
                action: "",
            },
        }
    }

    fn turkish(&self) -> Texts {
        match self {
            Self::Start(_) => Texts {
                title: "GitHub App bağlama",
                lines: &[
                    "Bu sunucu GitHub'dan aşağıdaki adla özel bir App istiyor. App yalnızca sizin \
                     seçtiğiniz repoların self-hosted runner'larını yönetebilir.",
                    "GitHub, App'i onaylamanızı ister ve ardından sizi bu sunucuya geri getirir.",
                ],
                action: "GitHub'da devam et",
            },
            Self::Connected(_) => Texts {
                title: "GitHub App bağlandı",
                lines: &[
                    "Sunucu aşağıdaki App'e bağlandı. Şimdi App'in repolarını seçin. Ardından bu \
                     sayfayı kapatabilirsiniz.",
                ],
                action: "Repoları seçin",
            },
            Self::Taking => Texts {
                title: "GitHub App'i kaydetti",
                lines: &[
                    "Sunucu şimdi App'e bağlanıyor. Sonucu yapay zekâ istemciniz söyler. Bu \
                     sayfayı kapatabilirsiniz.",
                ],
                action: "",
            },
            Self::Busy => Texts {
                title: "Sunucu meşgul",
                lines: &["Sunucu başka bir işlem yürütüyor. Birazdan bu sayfayı yenileyin."],
                action: "",
            },
            Self::Failed => Texts {
                title: "GitHub App bağlanamadı",
                lines: &[
                    "Nedenini sunucu yazar: komutun terminalinde veya servisin log'unda.",
                    APP_LEFT[1],
                ],
                action: "",
            },
            Self::Unknown => Texts {
                title: "Bu adres kullanımda değil",
                lines: &["Bağlamayı sunucuda yeniden başlatın."],
                action: "",
            },
        }
    }

    /// The answer with the page, in the language that `headers` ask for.
    pub(crate) fn answer(&self, status: StatusCode, headers: &HeaderMap) -> Answer {
        let page = self.page(Language::of(headers));
        let mut answer = text_answer("text/html; charset=utf-8", page);
        *answer.status_mut() = status;
        answer
    }

    /// The part of the page that holds the values of this answer.
    fn detail(&self, action: &str) -> String {
        match self {
            Self::Start(form) => format!(
                "<p class=\"name\">{}</p>\
                 <form method=\"post\" action=\"{}\">\
                 <input type=\"hidden\" name=\"manifest\" value=\"{}\">\
                 <button type=\"submit\">{}</button></form>",
                escaped(&form.name),
                escaped(&form.action),
                escaped(&form.manifest),
                escaped(action)
            ),
            Self::Connected(app) => format!(
                "<p class=\"name\">{} ({})</p>\
                 <p><a class=\"button\" rel=\"noreferrer\" href=\"{}\">{}</a></p>",
                escaped(&app.slug),
                escaped(&app.owner),
                escaped(&app.install()),
                escaped(action)
            ),
            _ => String::new(),
        }
    }

    /// The page in `language`.
    #[must_use]
    pub fn page(&self, language: Language) -> String {
        let texts = match language {
            Language::En => self.english(),
            Language::Tr => self.turkish(),
        };
        let mut lines = texts.lines.iter();
        let first = lines.next().copied().unwrap_or_default();
        let mut rest = String::new();
        for line in lines {
            rest.push_str("<p>");
            rest.push_str(&escaped(line));
            rest.push_str("</p>");
        }
        let way = self.step().map(|now| steps(STEPS[language as usize], now));
        let shell = if way.is_some() {
            "shell"
        } else {
            "shell plain"
        };
        format!(
            "<!doctype html>\n<html lang=\"{}\"><head><meta charset=\"utf-8\">\
             <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
             <title>{} - OpenRunner</title>\
             <link rel=\"stylesheet\" href=\"{STYLE_PATH}\"></head>\
             <body{}><div class=\"{shell}\">\
             <p class=\"top\"><span class=\"brand\">OpenRunner</span>\
             <span class=\"tag\">GitHub App</span></p>\
             <main>{}<div class=\"body\"><h1>{}</h1><p>{}</p>{}{}</div></main>\
             </div></body></html>\n",
            language.name(),
            escaped(texts.title),
            self.mood(),
            way.unwrap_or_default(),
            escaped(texts.title),
            escaped(first),
            self.detail(texts.action),
            rest
        )
    }

    /// The place of the page among [`STEPS`]; none for a page beside them.
    const fn step(&self) -> Option<usize> {
        match self {
            Self::Start(_) => Some(0),
            Self::Connected(_) | Self::Taking => Some(1),
            Self::Busy | Self::Failed | Self::Unknown => None,
        }
    }

    /// The attribute of the page that picks the color of its end.
    const fn mood(&self) -> &'static str {
        match self {
            Self::Start(_) | Self::Taking => "",
            Self::Connected(_) => " class=\"good\"",
            Self::Busy => " class=\"wait\"",
            Self::Failed | Self::Unknown => " class=\"bad\"",
        }
    }
}

/// The steps that connect the App, in English and in Turkish.
const STEPS: [[&str; 3]; 2] = [
    [
        "Approve the App on GitHub",
        "Choose the repositories",
        "Done",
    ],
    ["App'i GitHub'da onaylayın", "Repoları seçin", "Bitti"],
];

/// The list of the steps `labels`, with the one at `now` and the ones
/// before it marked.
fn steps(labels: [&str; 3], now: usize) -> String {
    let mut list = String::from("<ol class=\"steps\">");
    for (place, label) in labels.iter().enumerate() {
        list.push_str(match place.cmp(&now) {
            Ordering::Less => "<li class=\"done\"><span>",
            Ordering::Equal => "<li class=\"now\" aria-current=\"step\"><span>",
            Ordering::Greater => "<li><span>",
        });
        list.push_str(&escaped(label));
        list.push_str("</span></li>");
    }
    list.push_str("</ol>");
    list
}

/// `text` as the text of a page or the value of an attribute in quotes.
fn escaped(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    for letter in text.chars() {
        match letter {
            '&' => plain.push_str("&amp;"),
            '<' => plain.push_str("&lt;"),
            '>' => plain.push_str("&gt;"),
            '"' => plain.push_str("&quot;"),
            '\'' => plain.push_str("&#39;"),
            other => plain.push(other),
        }
    }
    plain
}

#[cfg(test)]
#[path = "app_page_tests.rs"]
mod tests;
