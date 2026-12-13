#![cfg(feature = "preview")]
//! The preview server: routes, files, mocks, policy and live reload.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;

use autumn_ui::fixture::{Catalogue, Fixture, Method, MockRequest};
use autumn_ui::preview::{DEFAULT_CSP, Preview, Request, Response};
use autumn_ui::scripts;
use autumn_ui::{AssetUrls, Document};
use maud::{Markup, html};

fn card(_: &dyn AssetUrls) -> Markup {
    html! { input name="q" hx-get="/search" hx-target="#hits"; ul id="hits" {} }
}

fn full(assets: &dyn AssetUrls) -> Markup {
    Document::new("Full", html! { p { "whole page" } }).render(assets)
}

fn hits(req: &MockRequest<'_>) -> Markup {
    html! { li { (req.param("q").unwrap_or_default()) " in " (req.hx_target.unwrap_or("-")) } }
}

fn create(req: &MockRequest<'_>) -> Markup {
    html! { li { "made " (req.param("title").unwrap_or_default()) } }
}

fn show(req: &MockRequest<'_>) -> Markup {
    html! { p { "todo " (req.path_param("id").unwrap_or_default()) } }
}

fn catalogue() -> Catalogue {
    Catalogue::new()
        .fixture(Fixture::fragment("search", "Search box", card).group("Forms"))
        .fixture(Fixture::page("full", "Full page", full).group("Pages"))
        .fixture(Fixture::fragment("plain", "Ungrouped", card))
        .mock(Method::Get, "/search", hits)
        .mock(Method::Post, "/todos", create)
        .mock(Method::Get, "/todos/{id}", show)
}

/// A fresh directory under the system temp directory.
fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("autumn-ui-preview-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn write(path: &PathBuf, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn get(preview: &Preview, target: &str) -> Response {
    preview.handle(&Request::new("GET", target))
}

#[test]
fn the_index_lists_every_fixture_by_group() {
    let response = get(&Preview::new(catalogue()), "/");
    assert_eq!(response.status, 200);
    let html = response.text();
    let forms = html.find("<h2>Forms</h2>").expect("Forms heading");
    let pages = html.find("<h2>Pages</h2>").expect("Pages heading");
    assert!(forms < pages, "groups keep catalogue order");
    assert!(html.contains(r#"<a href="/_autumn/ui/fixtures/search">Search box</a>"#));
    assert!(html.contains(r#"<a href="/_autumn/ui/fixtures/plain">Ungrouped</a>"#));
    assert!(html.contains(r#"<link rel="stylesheet" href="/static/css/autumn-widgets.css">"#));
    assert!(html.contains(r#"<script src="/__autumn/live-reload.js" defer></script></head>"#));

    let empty = get(&Preview::new(Catalogue::new()), "/").text();
    assert!(empty.contains("no fixtures"));
}

#[test]
fn a_fixture_is_a_whole_page_with_the_reload_client() {
    let preview = Preview::new(catalogue());
    let fragment = get(&preview, "/_autumn/ui/fixtures/search").text();
    assert!(fragment.starts_with("<!DOCTYPE html>"), "{fragment}");
    assert!(fragment.contains("<title>Search box</title>"));
    assert!(fragment.contains(r#"hx-get="/search""#));
    assert!(fragment.contains("live-reload.js"));

    let page = get(&preview, "/_autumn/ui/fixtures/full").text();
    assert!(page.contains("whole page") && page.contains("live-reload.js"));

    assert_eq!(get(&preview, "/_autumn/ui/fixtures/nope").status, 404);
}

#[test]
fn every_response_carries_the_policy_and_no_cache() {
    let preview = Preview::new(catalogue());
    for target in ["/", "/static/js/htmx.min.js", "/search?q=a", "/missing"] {
        let response = get(&preview, target);
        assert_eq!(
            response.header_value("content-security-policy"),
            Some(DEFAULT_CSP),
            "{target}"
        );
        assert_eq!(response.header_value("cache-control"), Some("no-store"));
        assert_eq!(
            response.header_value("x-content-type-options"),
            Some("nosniff")
        );
    }
    let custom = get(&Preview::new(catalogue()).csp("default-src 'none'"), "/");
    assert_eq!(
        custom.header_value("content-security-policy"),
        Some("default-src 'none'")
    );
    let none = get(&Preview::new(catalogue()).csp(""), "/");
    assert_eq!(none.header_value("content-security-policy"), None);
}

#[test]
fn the_framework_files_are_served_at_their_paths() {
    let preview = Preview::new(Catalogue::new());
    for (path, body) in [
        (scripts::HTMX_JS_PATH, scripts::HTMX_JS),
        (scripts::HTMX_SSE_JS_PATH, scripts::HTMX_SSE_JS),
        (scripts::IDIOMORPH_JS_PATH, scripts::IDIOMORPH_JS),
        (scripts::HTMX_CSRF_JS_PATH, scripts::HTMX_CSRF_JS.as_bytes()),
        (
            scripts::LIVE_RELOAD_SCRIPT_PATH,
            scripts::LIVE_RELOAD_JS.as_bytes(),
        ),
    ] {
        let response = get(&preview, path);
        assert_eq!(response.status, 200, "{path}");
        assert_eq!(response.body, body, "{path}");
        assert_eq!(
            response.header_value("content-type"),
            Some("text/javascript; charset=utf-8")
        );
    }
    let css = get(&preview, "/static/css/autumn-widgets.css");
    assert_eq!(css.text(), autumn_ui::widgets_css::WIDGETS_CSS_ALL);
    assert!(css.text().starts_with(autumn_ui::tokens::TOKENS_CSS));
    for rule in [
        ".autumn-card",
        ".autumn-search-empty",
        ".autumn-transition-controls",
    ] {
        assert!(css.text().contains(rule), "the preview must style {rule}");
    }
    assert_eq!(get(&preview, "/static/js/nope.js").status, 404);
}

#[test]
fn the_app_static_tree_is_served_and_wins_over_the_framework() {
    let dir = temp_dir("static");
    write(&dir.join("js/app.js"), "console.log('app');");
    write(&dir.join("css/app.css"), "body{}");
    write(&dir.join("js/htmx.min.js"), "/* pinned htmx */");
    write(&dir.join("my file.txt"), "spaced");
    let preview = Preview::new(Catalogue::new()).static_dir(&dir);

    let js = get(&preview, "/static/js/app.js");
    assert_eq!(js.text(), "console.log('app');");
    assert_eq!(
        js.header_value("content-type"),
        Some("text/javascript; charset=utf-8")
    );
    assert_eq!(
        get(&preview, "/static/css/app.css").header_value("content-type"),
        Some("text/css; charset=utf-8")
    );
    assert_eq!(
        get(&preview, "/static/js/htmx.min.js").text(),
        "/* pinned htmx */"
    );
    assert_eq!(get(&preview, "/static/my%20file.txt").text(), "spaced");
    // A framework file the app does not override is still served.
    assert_eq!(get(&preview, scripts::HTMX_SSE_JS_PATH).status, 200);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn no_path_escapes_a_served_directory() {
    let root = temp_dir("escape");
    let dir = root.join("static");
    write(&dir.join("ok.txt"), "ok");
    write(&root.join("secret.txt"), "secret");
    let preview = Preview::new(Catalogue::new()).static_dir(&dir);
    assert_eq!(get(&preview, "/static/ok.txt").status, 200);
    for target in [
        "/static/../secret.txt",
        "/static/%2e%2e/secret.txt",
        "/static/%2E%2E%2Fsecret.txt",
        "/static/./ok.txt",
        "/static//ok.txt",
        "/static/..%5Csecret.txt",
        "/static/",
        "/static/js",
    ] {
        let response = get(&preview, target);
        assert_eq!(response.status, 404, "{target}");
        assert_ne!(response.text(), "secret", "{target}");
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn plugin_assets_are_served_under_their_namespace() {
    let dir = temp_dir("plugin");
    write(&dir.join("motion.js"), "motion();");
    let preview = Preview::new(Catalogue::new()).plugin_assets("motion", &dir);
    assert_eq!(
        get(&preview, "/static/_plugins/motion/motion.js").text(),
        "motion();"
    );
    assert_eq!(get(&preview, "/static/_plugins/motion/none.js").status, 404);
    assert_eq!(
        get(&preview, "/static/_plugins/other/motion.js").status,
        404
    );
    assert_eq!(get(&preview, "/static/_plugins/motion").status, 404);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn mock_routes_answer_htmx_requests() {
    let preview = Preview::new(catalogue());
    let search = preview.handle(&Request::new("GET", "/search?q=ada").header("HX-Target", "#hits"));
    assert_eq!(search.status, 200);
    assert_eq!(search.text(), "<li>ada in #hits</li>");

    let post = preview.handle(
        &Request::new("POST", "/todos")
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body("title=Buy+milk"),
    );
    assert_eq!(post.text(), "<li>made Buy milk</li>");
    assert_eq!(get(&preview, "/todos/7").text(), "<p>todo 7</p>");

    // A fragment gets no reload client: htmx swaps it into a page that has one.
    assert!(!search.text().contains("live-reload"));
    assert_eq!(
        preview.handle(&Request::new("DELETE", "/todos")).status,
        404
    );
    assert_eq!(preview.handle(&Request::new("BREW", "/")).status, 405);
}

#[test]
fn head_is_answered_like_get() {
    let preview = Preview::new(catalogue());
    let head = preview.handle(&Request::new("HEAD", "/_autumn/ui/fixtures/search"));
    assert_eq!(head.status, 200);
}

#[test]
fn live_reload_reports_the_start_or_the_state_file() {
    let state = get(
        &Preview::new(Catalogue::new()).reload_state_file("/no/such/state.json"),
        scripts::LIVE_RELOAD_PATH,
    );
    let text = state.text();
    assert!(
        text.starts_with(r#"{"version":"#) && text.ends_with(r#","kind":"full"}"#),
        "{text}"
    );
    assert_eq!(state.header_value("content-type"), Some("application/json"));

    let dir = temp_dir("reload");
    let file = dir.join("state.json");
    write(&file, r#"{"version":7,"kind":"css"}"#);
    let preview = Preview::new(Catalogue::new()).reload_state_file(&file);
    assert_eq!(
        get(&preview, scripts::LIVE_RELOAD_PATH).text(),
        r#"{"version":7,"kind":"css"}"#
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// One raw exchange with a running server.
fn exchange(addr: std::net::SocketAddr, raw: &str) -> String {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream.write_all(raw.as_bytes()).unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).unwrap();
    out
}

#[test]
fn the_server_answers_over_a_socket() {
    let server = Preview::new(catalogue()).bind("127.0.0.1:0").expect("bind");
    let addr = server.local_addr().unwrap();
    std::thread::spawn(move || server.run());

    let index = exchange(addr, "GET / HTTP/1.1\r\nHost: x\r\n\r\n");
    assert!(index.starts_with("HTTP/1.1 200 OK\r\n"), "{index}");
    assert!(index.contains("Connection: close\r\n"));
    assert!(index.contains("Search box"));

    let post = exchange(
        addr,
        "POST /todos HTTP/1.1\r\nContent-Length: 9\r\n\r\ntitle=tea",
    );
    assert!(post.ends_with("<li>made tea</li>"), "{post}");

    let head = exchange(addr, "HEAD / HTTP/1.1\r\n\r\n");
    assert!(head.starts_with("HTTP/1.1 200 OK"));
    assert!(head.ends_with("\r\n\r\n"), "HEAD sends no body: {head}");

    let bad = exchange(addr, "nonsense\r\n\r\n");
    assert!(bad.starts_with("HTTP/1.1 400 Bad Request"), "{bad}");
}
