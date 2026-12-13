//! The public surface: document shell, fixtures and mock routes.
#![cfg(feature = "maud")]

use autumn_ui::fixture::{Catalogue, CatalogueError, Fixture, Method, MockRequest};
use autumn_ui::theme::{Density, Theme};
use autumn_ui::{AssetUrls, Document, Unhashed};
use maud::{Markup, html};

struct Hashed;

impl AssetUrls for Hashed {
    fn url(&self, path: &'static str) -> String {
        format!("{path}?h=abc")
    }
}

fn hello(_: &dyn AssetUrls) -> Markup {
    html! { p class="card" { "Hello" } }
}

fn page(assets: &dyn AssetUrls) -> Markup {
    Document::new("Home", hello(assets)).render(assets)
}

fn search(req: &MockRequest<'_>) -> Markup {
    let q = req.param("q").unwrap_or_default();
    html! { li { "match: " (q) } }
}

fn contact(req: &MockRequest<'_>) -> Markup {
    html! { p { "contact " (req.path_param("id").unwrap_or("?")) } }
}

#[test]
fn document_links_assets_through_the_resolver() {
    let doc = Document::new("Contacts", html! { main { "body" } })
        .stylesheet("/static/css/app.css")
        .script("/static/js/htmx.min.js")
        .deferred_script("/static/js/app.js")
        .render(&Hashed)
        .into_string();
    assert!(
        doc.starts_with("<!DOCTYPE html><html lang=\"en\">"),
        "{doc}"
    );
    assert!(doc.contains("<title>Contacts</title>"));
    assert!(doc.contains(r#"<link rel="stylesheet" href="/static/css/app.css?h=abc">"#));
    assert!(doc.contains(r#"<script src="/static/js/htmx.min.js?h=abc"></script>"#));
    assert!(doc.contains(r#"<script src="/static/js/app.js?h=abc" defer></script>"#));
    assert!(doc.contains("<main>body</main>"));
}

#[test]
fn document_order_is_the_order_of_calls() {
    let doc = Document::new("t", html! {})
        .script("/static/js/a.js")
        .script("/static/js/b.js")
        .render(&Unhashed)
        .into_string();
    let a = doc.find("a.js").unwrap();
    let b = doc.find("b.js").unwrap();
    assert!(a < b, "{doc}");
}

#[test]
fn document_sets_theme_density_and_csrf_only_when_asked() {
    let plain = Document::new("t", html! {}).render(&Unhashed).into_string();
    assert!(!plain.contains("data-theme"), "{plain}");
    assert!(!plain.contains("data-density"), "{plain}");
    assert!(!plain.contains("csrf-token"), "{plain}");

    let set = Document::new("t", html! {})
        .theme(Theme::Dark)
        .density(Density::Compact)
        .csrf_token("tok\"en")
        .lang("fr")
        .render(&Unhashed)
        .into_string();
    assert!(
        set.contains(r#"<html lang="fr" data-theme="dark" data-density="compact">"#),
        "{set}"
    );
    assert!(
        set.contains(r#"<meta name="csrf-token" content="tok&quot;en">"#),
        "{set}"
    );
}

#[test]
fn document_escapes_the_title_and_has_no_inline_script_or_style() {
    let doc = Document::new("<b>x</b>", html! {})
        .render(&Unhashed)
        .into_string();
    assert!(doc.contains("<title>&lt;b&gt;x&lt;/b&gt;</title>"), "{doc}");
    assert!(!doc.contains("<script>"), "{doc}");
    assert!(!doc.contains("<style"), "{doc}");
    assert!(!doc.contains("style="), "{doc}");
}

#[test]
fn catalogue_renders_pages_and_wraps_fragments() {
    let cat = Catalogue::new()
        .fixture(Fixture::page("home", "Home page", page))
        .fixture(Fixture::fragment("hello", "Hello card", hello).group("Cards"));
    assert_eq!(cat.fixtures().len(), 2);
    let home = cat.find("home").unwrap();
    assert_eq!(home.group, "Pages");
    assert_eq!(
        cat.render(home, &Unhashed).into_string(),
        page(&Unhashed).into_string()
    );

    let card = cat.find("hello").unwrap();
    assert_eq!(card.group, "Cards");
    let wrapped = cat.render(card, &Unhashed).into_string();
    assert!(wrapped.starts_with("<!DOCTYPE html>"), "{wrapped}");
    assert!(wrapped.contains("<title>Hello card</title>"));
    assert!(wrapped.contains(r#"<p class="card">Hello</p>"#));
    assert!(cat.find("nope").is_none());
}

#[test]
fn catalogue_shell_wraps_fragments_in_the_app_layout() {
    fn shell(title: &str, body: Markup) -> Document {
        Document::new(title, body).stylesheet("/static/css/app.css")
    }
    let cat = Catalogue::new()
        .shell(shell)
        .fixture(Fixture::fragment("hello", "Hello", hello));
    let out = cat
        .render(cat.find("hello").unwrap(), &Unhashed)
        .into_string();
    assert!(out.contains("/static/css/app.css"), "{out}");
}

#[test]
fn mocks_answer_htmx_requests_with_query_body_and_path_params() {
    let cat = Catalogue::new()
        .mock(Method::Get, "/contacts/search", search)
        .mock(Method::Post, "/contacts/search", search)
        .mock(Method::Get, "/contacts/{id}", contact);

    let get = cat
        .respond(&MockRequest::new(Method::Get, "/contacts/search").query("q=ada+l%C3%B6"))
        .unwrap()
        .into_string();
    assert_eq!(get, "<li>match: ada lö</li>");

    let post = cat
        .respond(&MockRequest::new(Method::Post, "/contacts/search").body("q=bob"))
        .unwrap()
        .into_string();
    assert_eq!(post, "<li>match: bob</li>");

    let by_id = cat
        .respond(&MockRequest::new(Method::Get, "/contacts/42"))
        .unwrap()
        .into_string();
    assert_eq!(by_id, "<p>contact 42</p>");

    assert!(
        cat.respond(&MockRequest::new(Method::Delete, "/contacts/42"))
            .is_none()
    );
    assert!(
        cat.respond(&MockRequest::new(Method::Get, "/contacts/42/notes"))
            .is_none()
    );
}

#[test]
fn mock_request_reads_htmx_headers() {
    let req = MockRequest::new(Method::Get, "/x").hx_target("list");
    assert_eq!(req.hx_target, Some("list"));
    assert_eq!(Method::parse("PATCH"), Some(Method::Patch));
    assert_eq!(Method::parse("TRACE"), None);
}

#[test]
fn validate_finds_duplicate_and_unsafe_ids_and_routes() {
    let ok = Catalogue::new()
        .fixture(Fixture::page("home", "Home", page))
        .mock(Method::Get, "/a", search);
    assert_eq!(ok.validate(), Ok(()));

    let bad = Catalogue::new()
        .fixture(Fixture::page("home", "Home", page))
        .fixture(Fixture::page("home", "Again", page))
        .fixture(Fixture::page("Bad Id", "Bad", page))
        .mock(Method::Get, "/a", search)
        .mock(Method::Get, "/a", search)
        .mock(Method::Get, "no-slash", search);
    let errors = bad.validate().unwrap_err();
    assert!(
        errors.contains(&CatalogueError::DuplicateFixture("home".into())),
        "{errors:?}"
    );
    assert!(
        errors.contains(&CatalogueError::BadFixtureId("Bad Id".into())),
        "{errors:?}"
    );
    assert!(
        errors.contains(&CatalogueError::DuplicateMock(Method::Get, "/a".into())),
        "{errors:?}"
    );
    assert!(
        errors.contains(&CatalogueError::BadMockPath("no-slash".into())),
        "{errors:?}"
    );
}
