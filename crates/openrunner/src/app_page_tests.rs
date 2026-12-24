//! The pages carry values from outside the program: the name of the
//! machine in the manifest, and what GitHub answered about the App. A page
//! must show each one as text and run no script.

use std::fmt::Write;

use super::*;
use crate::github_app::tests::example_app;

fn form() -> Form {
    Form {
        action: "https://github.com/settings/apps/new?state=s-t_A9".to_owned(),
        manifest: r#"{"name":"openrunner-example-abc123","public":false}"#.to_owned(),
        name: "openrunner-example-abc123".to_owned(),
    }
}

#[test]
fn the_start_page_sends_the_form_of_the_server_to_its_address_with_one_button() {
    let page = Told::Start(form()).page(Language::En);

    let sent = concat!(
        r#"<form method="post" action="https://github.com/settings/apps/new?state=s-t_A9">"#,
        r#"<input type="hidden" name="manifest" value=""#,
        "{&quot;name&quot;:&quot;openrunner-example-abc123&quot;,&quot;public&quot;:false}",
        r#"">"#,
        r#"<button type="submit">Continue on GitHub</button></form>"#
    );
    assert!(page.contains(sent), "{page}");
    assert_eq!(page.matches("<form").count(), 1);
    assert_eq!(page.matches("<input").count(), 1);
    assert!(page.contains(r#"<p class="name">openrunner-example-abc123</p>"#));
    assert!(page.starts_with("<!doctype html>\n<html lang=\"en\">"));
    assert!(!page.contains("<script"), "{page}");
}

#[test]
fn a_page_comes_in_the_language_of_the_reader() {
    let english = Told::Start(form()).page(Language::En);
    let turkish = Told::Start(form()).page(Language::Tr);
    assert!(english.contains("<h1>Connect a GitHub App</h1>"));
    assert!(turkish.starts_with("<!doctype html>\n<html lang=\"tr\">"));
    assert!(turkish.contains("<h1>GitHub App bağlama</h1>"));
    assert!(turkish.contains(r#"<button type="submit">GitHub&#39;da devam et</button>"#));
}

#[test]
fn a_value_from_outside_is_text_on_the_page() {
    let hostile = "\"><script>alert(1)</script><img src=x onerror='a'>&";
    let app = ConnectedApp {
        slug: hostile.to_owned(),
        owner: hostile.to_owned(),
        ..example_app()
    };
    let form = Form {
        action: format!("https://github.com/settings/apps/new?state={hostile}"),
        manifest: hostile.to_owned(),
        name: hostile.to_owned(),
    };
    let written = "&quot;&gt;&lt;script&gt;alert(1)&lt;/script&gt;\
                   &lt;img src=x onerror=&#39;a&#39;&gt;&amp;";
    for told in [Told::Connected(app), Told::Start(form)] {
        for language in [Language::En, Language::Tr] {
            let page = told.page(language);
            assert!(page.contains(written), "{page}");
            assert!(!page.contains("<script"), "{page}");
            assert!(!page.contains("<img"), "{page}");
            assert!(!page.contains("onerror='"), "{page}");
        }
    }
}

#[test]
fn the_page_of_a_connected_app_leads_to_the_choice_of_its_repositories() {
    let page = Told::Connected(example_app()).page(Language::En);
    let link = concat!(
        r#"<a class="button" rel="noreferrer" "#,
        r#"href="https://github.com/apps/example-app/installations/new">"#,
        "Choose the repositories</a>"
    );
    assert!(page.contains(link), "{page}");
    assert!(page.contains(r#"<p class="name">example-app (example-owner)</p>"#));
    assert!(!page.contains("<form"), "{page}");
}

/// The list of the three steps with `marks` on its items.
fn steps(labels: [&str; 3], marks: [&str; 3]) -> String {
    let mut list = String::from(r#"<ol class="steps">"#);
    for (label, mark) in labels.iter().zip(marks) {
        write!(list, "<li{mark}><span>{label}</span></li>").unwrap();
    }
    list + "</ol>"
}

/// The owner asked for the way on the page: approve the App, choose its
/// repositories, done. The reader must see which step the page is at.
#[test]
fn a_page_of_the_way_marks_its_step_and_the_steps_before_it() {
    const NOW: &str = r#" class="now" aria-current="step""#;
    const DONE: &str = r#" class="done""#;
    let english = [
        "Approve the App on GitHub",
        "Choose the repositories",
        "Done",
    ];
    let turkish = [
        "App&#39;i GitHub&#39;da onaylayın",
        "Repoları seçin",
        "Bitti",
    ];
    let pages = [
        (Told::Start(form()), [NOW, "", ""]),
        (Told::Connected(example_app()), [DONE, NOW, ""]),
        (Told::Taking, [DONE, NOW, ""]),
    ];
    for (told, marks) in pages {
        for (language, labels) in [(Language::En, english), (Language::Tr, turkish)] {
            let page = told.page(language);
            assert!(page.contains(&steps(labels, marks)), "{page}");
            assert_eq!(page.matches("<ol").count(), 1, "{page}");
            assert!(page.contains(r#"<div class="shell">"#), "{page}");
        }
    }
}

/// These pages are no step of the way, so a list would mark a wrong one.
#[test]
fn a_page_beside_the_way_shows_no_steps() {
    for told in [Told::Busy, Told::Failed, Told::Unknown] {
        for language in [Language::En, Language::Tr] {
            let page = told.page(language);
            assert!(!page.contains("<ol"), "{page}");
            assert!(!page.contains("<li>") && !page.contains("<li "), "{page}");
            assert!(page.contains(r#"<div class="shell plain">"#), "{page}");
        }
    }
}

#[test]
fn a_page_that_sends_nothing_has_no_form_and_no_link() {
    for told in [Told::Taking, Told::Busy, Told::Failed, Told::Unknown] {
        for language in [Language::En, Language::Tr] {
            let page = told.page(language);
            assert!(!page.contains("<form"), "{page}");
            assert!(!page.contains("<a "), "{page}");
            assert!(!page.contains("<script"), "{page}");
        }
    }
}
