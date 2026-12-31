//! Agent readiness (AEO) wiring: Markdown negotiation, homepage `Link`
//! headers, and the generated documents served from the router fallback.

use autumn_web::config::AutumnConfig;
use autumn_web::prelude::*;
use autumn_web::reexports::axum::response::Html;
use autumn_web::test::{TestApp, TestClient};

#[get("/", seo(title = "Home", description = "Start here"))]
async fn home() -> maud::Html {
    html! {
        (maud::DOCTYPE)
        html {
            head { title { "Home" } meta name="description" content="Start here"; }
            body {
                nav { a href="/about" { "About" } }
                main { h1 { "Welcome" } p { "Read " a href="/about" { "about us" } "." } }
            }
        }
    }
}

#[get("/about", seo(title = "About", description = "Who we are"))]
async fn about() -> maud::Html {
    html! { html { body { main { h1 { "About" } } } } }
}

#[get("/tagged")]
async fn tagged() -> impl IntoResponse {
    (
        [
            ("etag", "\"v1\""),
            ("last-modified", "Wed, 21 Oct 2015 07:28:00 GMT"),
        ],
        Html("<p>tagged</p>"),
    )
}

/// Answers `304` for a matching `If-None-Match`, as a caching app does.
#[get("/conditional")]
async fn conditional(
    headers: autumn_web::reexports::http::HeaderMap,
) -> autumn_web::reexports::axum::response::Response {
    let matches = headers
        .get("if-none-match")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',')
                .any(|t| matches!(t.trim(), "\"v1\"" | "W/\"v1\""))
        });
    if matches {
        return (
            autumn_web::reexports::http::StatusCode::NOT_MODIFIED,
            [("etag", "\"v1\"")],
        )
            .into_response();
    }
    ([("etag", "\"v1\"")], Html("<p>cond</p>")).into_response()
}

#[get("/ascii")]
async fn ascii() -> impl IntoResponse {
    (
        [("content-type", "text/html; charset=us-ascii")],
        "<p>ascii</p>",
    )
}

#[get("/profiled")]
async fn profiled() -> impl IntoResponse {
    (
        [(
            "content-type",
            "text/html; profile=\"https://example.test/p\"",
        )],
        "<p>profiled</p>",
    )
}

#[get("/big")]
async fn big() -> Html<String> {
    Html(format!("<p>{}</p>", "x".repeat(4096)))
}

#[get("/data")]
async fn data() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "ok": true }))
}

#[get("/llms.txt")]
async fn custom_llms() -> &'static str {
    "# Custom\n"
}

fn client() -> TestClient {
    TestApp::new()
        .routes(routes![home, about, tagged, big, data, ascii, profiled])
        .build()
}

fn client_with(config: AutumnConfig) -> TestClient {
    TestApp::new()
        .config(config)
        .routes(routes![home, about, tagged, big, data])
        .build()
}

fn vary_has_accept(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        v.split(',')
            .any(|p| p.trim().eq_ignore_ascii_case("accept"))
    })
}

// ── Markdown negotiation ─────────────────────────────────────────────────

#[tokio::test]
async fn accept_markdown_returns_markdown() {
    let res = client()
        .get("/")
        .header("accept", "text/markdown")
        .send()
        .await;
    res.assert_ok();
    assert_eq!(
        res.header("content-type"),
        Some("text/markdown; charset=utf-8; variant=GFM")
    );
    assert!(
        vary_has_accept(res.header("vary")),
        "{:?}",
        res.header("vary")
    );
    let tokens: usize = res.header("x-markdown-tokens").unwrap().parse().unwrap();
    assert!(tokens > 0);
    assert_eq!(
        res.header("content-signal"),
        Some("search=yes, ai-input=yes, ai-train=no")
    );
    let body = res.text();
    assert!(body.starts_with("---\ntitle: \"Home\"\n"), "{body}");
    assert!(body.contains("# Welcome"), "{body}");
    assert!(body.contains("[about us](/about)"), "{body}");
    assert!(!body.contains("<main>"), "{body}");
}

#[tokio::test]
async fn browsers_still_get_html_with_vary_accept() {
    let res = client()
        .get("/about")
        .header("accept", "text/html,application/xhtml+xml,*/*;q=0.8")
        .send()
        .await;
    res.assert_ok();
    assert!(res.header("content-type").unwrap().starts_with("text/html"));
    assert!(
        vary_has_accept(res.header("vary")),
        "{:?}",
        res.header("vary")
    );
    assert!(res.text().contains("<h1>About</h1>"));
}

#[tokio::test]
async fn html_preferred_by_q_value_stays_html() {
    let res = client()
        .get("/about")
        .header("accept", "text/html, text/markdown;q=0.5")
        .send()
        .await;
    assert!(res.header("content-type").unwrap().starts_with("text/html"));
}

/// An HTML range is matched against the charset the page declares.
#[tokio::test]
async fn an_html_range_for_the_page_charset_keeps_html() {
    let res = client()
        .get("/ascii")
        .header(
            "accept",
            "text/html;charset=us-ascii;q=1, text/markdown;q=0.5",
        )
        .send()
        .await;
    res.assert_ok();
    assert_eq!(
        res.header("content-type"),
        Some("text/html; charset=us-ascii")
    );

    let res = client()
        .get("/ascii")
        .header("accept", "text/html;charset=utf-8;q=1, text/markdown;q=0.5")
        .send()
        .await;
    res.assert_ok();
    assert_eq!(
        res.header("content-type"),
        Some("text/markdown; charset=utf-8; variant=GFM")
    );
}

/// An HTML range's parameters are matched against the page's own type.
#[tokio::test]
async fn an_html_range_for_the_page_profile_keeps_html() {
    let res = client()
        .get("/profiled")
        .header(
            "accept",
            "text/html;profile=\"https://example.test/p\", text/markdown;q=0.5",
        )
        .send()
        .await;
    res.assert_ok();
    assert!(
        res.header("content-type").unwrap().starts_with("text/html"),
        "{:?}",
        res.header("content-type")
    );
}

#[tokio::test]
async fn markdown_rewrites_validators() {
    let res = client()
        .get("/tagged")
        .header("accept", "text/markdown")
        .send()
        .await;
    assert_eq!(
        res.header("content-type"),
        Some("text/markdown; charset=utf-8; variant=GFM")
    );
    let etag = res.header("etag").expect("etag kept as a markdown variant");
    assert!(etag.starts_with("W/") && etag != "\"v1\"", "{etag}");
    assert!(res.header("last-modified").is_none());
    assert_eq!(res.text(), "tagged\n");
}

#[tokio::test]
async fn markdown_revalidates_against_the_markdown_etag() {
    let c = TestApp::new().routes(routes![conditional]).build();
    let md = |inm: &str| {
        c.get("/conditional")
            .header("accept", "text/markdown")
            .header("if-none-match", inm)
    };
    let first = c
        .get("/conditional")
        .header("accept", "text/markdown")
        .send()
        .await;
    let etag = first.header("etag").unwrap().to_owned();
    assert_eq!(etag, "W/\"v1-md\"");

    let again = md(&etag).send().await;
    assert_eq!(again.status, 304, "the Markdown ETag revalidates");
    assert_eq!(again.header("etag"), Some(etag.as_str()));
    assert!(vary_has_accept(again.header("vary")));

    // An HTML validator never yields a 304 for the Markdown copy.
    let html_tag = md("\"v1\"").send().await;
    html_tag.assert_ok();
    assert_eq!(html_tag.text(), "cond\n");
}

#[tokio::test]
async fn an_html_revalidation_keeps_vary_accept() {
    let c = TestApp::new().routes(routes![conditional]).build();
    let html = c.get("/conditional").send().await;
    assert!(vary_has_accept(html.header("vary")));
    let etag = html.header("etag").unwrap().to_owned();
    let again = c
        .get("/conditional")
        .header("if-none-match", &etag)
        .send()
        .await;
    assert_eq!(again.status, 304);
    assert!(
        vary_has_accept(again.header("vary")),
        "{:?}",
        again.header("vary")
    );
}

#[get("/tagged.json")]
async fn tagged_json() -> impl IntoResponse {
    (
        [("etag", "\"j1\"")],
        Json(serde_json::json!({ "ok": true })),
    )
}

#[tokio::test]
async fn a_markdown_request_for_json_keeps_its_validators() {
    let c = TestApp::new().routes(routes![tagged_json]).build();
    for inm in ["\"j1\"", "*"] {
        let res = c
            .get("/tagged.json")
            .header("accept", "text/markdown")
            .header("if-none-match", inm)
            .send()
            .await;
        assert_eq!(res.status, 304, "{inm}");
        assert_eq!(
            res.header("etag"),
            Some("\"j1\""),
            "no Markdown tag for JSON"
        );
    }
}

#[tokio::test]
async fn oversized_pages_stay_html() {
    let mut config = AutumnConfig::default();
    config.aeo.markdown_max_bytes = 1024;
    let res = client_with(config)
        .get("/big")
        .header("accept", "text/markdown")
        .send()
        .await;
    res.assert_ok();
    assert!(res.header("content-type").unwrap().starts_with("text/html"));
    assert_eq!(res.text().len(), 4096 + "<p></p>".len());
}

/// HEAD of a dynamic page gets GET's headers, its `Content-Length` too.
#[tokio::test]
async fn head_of_a_dynamic_page_mirrors_the_markdown_get() {
    let c = client();
    let get = c
        .get("/about")
        .header("accept", "text/markdown")
        .send()
        .await;
    let head = c
        .head("/about")
        .header("accept", "text/markdown")
        .send()
        .await;
    head.assert_ok();
    assert_eq!(head.header("content-type"), get.header("content-type"));
    assert_eq!(
        head.header("content-length").map(str::to_owned),
        Some(get.text().len().to_string())
    );
    assert_eq!(
        head.header("x-markdown-tokens"),
        get.header("x-markdown-tokens")
    );
    assert!(head.text().is_empty());
}

#[tokio::test]
async fn a_home_page_from_a_merged_router_stays_in_the_sitemap() {
    let mut config = AutumnConfig::default();
    config.seo.base_url = Some("https://shop.example.com".to_owned());
    let merged = autumn_web::reexports::axum::Router::new().route(
        "/",
        autumn_web::reexports::axum::routing::get(|| async { Html("<p>home</p>") }),
    );
    let body = TestApp::new()
        .config(config)
        .routes(routes![data])
        .merge(merged)
        .build()
        .get("/sitemap.xml")
        .send()
        .await
        .text();
    assert!(
        body.contains("<loc>https://shop.example.com/</loc>"),
        "{body}"
    );
}

#[tokio::test]
async fn documents_use_the_host_a_trusted_proxy_reports() {
    let mut config = AutumnConfig::default();
    config.security.trusted_proxies.trust_forwarded_headers = true;
    // The trusted-host check reads the raw `Host`, the proxy's internal one.
    config.security.trusted_hosts.hosts = vec!["internal.svc.cluster.local".to_owned()];
    let res = client_with(config)
        .get("/llms.txt")
        .header("host", "internal.svc.cluster.local")
        .header("x-forwarded-host", "app.example")
        .header("x-forwarded-proto", "https")
        .send()
        .await;
    res.assert_ok();
    let body = res.text();
    assert!(body.contains("https://app.example/sitemap.xml"), "{body}");
    assert!(!body.contains("internal.svc"), "{body}");
}

#[get("/docs/page")]
async fn based_page() -> impl IntoResponse {
    Html(
        "<html><head><base href=\"../assets/\"></head>\
         <body><a href=\"guide?v=2\">Guide</a></body></html>",
    )
}

#[tokio::test]
async fn a_relative_base_resolves_against_the_requested_page() {
    let res = TestApp::new()
        .routes(routes![based_page])
        .build()
        .get("/docs/page")
        .header("accept", "text/markdown")
        .send()
        .await;
    res.assert_ok();
    // A browser follows `/assets/guide`, not `/docs/guide`.
    assert_eq!(res.text(), "[Guide](/assets/guide?v=2)\n");
}

#[tokio::test]
async fn oversized_pages_stay_html_for_head_too() {
    let mut config = AutumnConfig::default();
    config.aeo.markdown_max_bytes = 1024;
    let res = client_with(config)
        .head("/big")
        .header("accept", "text/markdown")
        .send()
        .await;
    res.assert_ok();
    assert!(res.header("content-type").unwrap().starts_with("text/html"));
    assert!(res.header("x-markdown-tokens").is_none());
}

#[get("/streamed")]
async fn streamed() -> impl IntoResponse {
    let chunks = futures::stream::iter(["<p>", "streamed", "</p>"].map(|chunk| {
        Ok::<_, std::io::Error>(autumn_web::reexports::axum::body::Bytes::from_static(
            chunk.as_bytes(),
        ))
    }));
    (
        [("content-type", "text/html; charset=utf-8")],
        autumn_web::reexports::axum::body::Body::from_stream(chunks),
    )
}

#[tokio::test]
async fn head_of_a_page_of_unknown_length_stays_html() {
    // GET may outgrow the limit while it buffers, and then sends HTML, so
    // HEAD cannot promise Markdown.
    let c = TestApp::new().routes(routes![streamed]).build();
    let res = c
        .head("/streamed")
        .header("accept", "text/markdown")
        .send()
        .await;
    res.assert_ok();
    assert!(res.header("content-type").unwrap().starts_with("text/html"));
    assert!(vary_has_accept(res.header("vary")));
}

#[tokio::test]
async fn non_html_and_error_responses_are_untouched() {
    let c = client();
    let json = c
        .get("/data")
        .header("accept", "text/markdown")
        .send()
        .await;
    assert!(
        json.header("content-type")
            .unwrap()
            .starts_with("application/json")
    );
    let missing = c
        .get("/nope")
        .header("accept", "text/markdown")
        .send()
        .await;
    assert_eq!(missing.status, 404);
    assert_ne!(
        missing.header("content-type"),
        Some("text/markdown; charset=utf-8; variant=GFM")
    );
}

#[tokio::test]
async fn markdown_can_be_turned_off() {
    let mut config = AutumnConfig::default();
    config.aeo.markdown = false;
    let res = client_with(config)
        .get("/")
        .header("accept", "text/markdown")
        .send()
        .await;
    assert!(res.header("content-type").unwrap().starts_with("text/html"));
    assert!(!vary_has_accept(res.header("vary")));
}

// ── Homepage Link headers ────────────────────────────────────────────────

#[tokio::test]
async fn homepage_sends_agent_link_headers() {
    let c = client();
    let res = c.get("/").send().await;
    let link = res.header("link").expect("homepage Link header");
    assert!(link.contains("rel=\"describedby\""), "{link}");
    assert!(link.contains("rel=\"ai-catalog\""), "{link}");
    assert!(c.get("/about").send().await.header("link").is_none());
}

// ── Generated documents ──────────────────────────────────────────────────

#[tokio::test]
async fn llms_txt_lists_seo_pages() {
    let res = client().get("/llms.txt").send().await;
    res.assert_ok();
    assert_eq!(
        res.header("content-type"),
        Some("text/plain; charset=utf-8")
    );
    let body = res.text();
    assert!(
        body.contains("- [About](http://localhost/about): Who we are"),
        "{body}"
    );
}

/// `autumn build` renders pages and agent documents with no `Host`, under
/// the `prod` profile, whose trusted-host check refuses a request with none.
/// A build render is internal, so it passes; a live request still does not.
#[tokio::test]
async fn an_internal_render_needs_no_host_under_prod() {
    use autumn_web::reexports::axum::body::Body;
    use autumn_web::reexports::http::Request;
    use tower::ServiceExt as _;

    let mut config = AutumnConfig::default();
    config.seo.base_url = Some("https://example.com".to_owned());
    let router = TestApp::new()
        .config(config)
        .profile("prod")
        .routes(routes![home])
        .build()
        .into_router();
    for path in ["/", "/llms.txt"] {
        let render = Request::get(path)
            .extension(autumn_web::static_gen::RenderDeadlineExempt)
            .body(Body::empty())
            .unwrap();
        let res = router.clone().oneshot(render).await.unwrap();
        assert_eq!(res.status(), 200, "{path}: a build render is internal");
        let live = Request::get(path).body(Body::empty()).unwrap();
        let res = router.clone().oneshot(live).await.unwrap();
        assert_eq!(res.status(), 400, "{path}: a live request needs a Host");
    }
}

#[tokio::test]
async fn an_app_route_wins_over_a_generated_document() {
    let res = TestApp::new()
        .routes(routes![custom_llms])
        .build()
        .get("/llms.txt")
        .send()
        .await;
    assert_eq!(res.text(), "# Custom\n");
}

#[tokio::test]
async fn skills_and_ard_are_served() {
    let c = client();
    let index = c.get("/.well-known/agent-skills/index.json").send().await;
    index.assert_ok();
    let json: serde_json::Value = serde_json::from_str(&index.text()).unwrap();
    let url = json["skills"][0]["url"].as_str().unwrap().to_owned();
    // An absolute URL at this site.
    let path = url.strip_prefix("http://localhost").expect("absolute URL");
    let skill = c.get(path).send().await;
    skill.assert_ok();
    assert!(skill.text().starts_with("---\nname: site-guide\n"));

    let ard = c.get("/.well-known/ai-catalog.json").send().await;
    ard.assert_ok();
    assert_eq!(ard.header("access-control-allow-origin"), Some("*"));
}

#[tokio::test]
async fn a_weakened_document_etag_still_revalidates() {
    let c = client();
    let etag = c
        .get("/llms.txt")
        .send()
        .await
        .header("etag")
        .unwrap()
        .to_owned();
    let res = c
        .get("/llms.txt")
        .header("if-none-match", &format!("\"other\", W/{etag}"))
        .send()
        .await;
    assert_eq!(res.status, 304);
}

#[test]
fn an_x402_route_that_can_never_match_is_refused() {
    let mut config = AutumnConfig::default();
    config.aeo.paid_routes =
        vec![toml::from_str("method = \"GET\"\npath = \"api\"\namount = \"1\"").unwrap()];
    let err = config.validate().unwrap_err().to_string();
    assert!(err.contains("must start with `/`"), "{err}");

    config.aeo.enabled = false;
    assert!(config.validate().is_ok(), "AEO off: nothing is priced");
}

#[tokio::test]
async fn documents_answer_get_and_head_only() {
    let c = client();
    let get = c.get("/llms.txt").send().await;
    let head = c.head("/llms.txt").send().await;
    head.assert_ok();
    assert!(head.text().is_empty(), "HEAD has no body");
    assert_eq!(head.header("content-length"), get.header("content-length"));
    assert_eq!(head.header("content-type"), get.header("content-type"));
    let post = c.post("/llms.txt").send().await;
    assert_ne!(post.status, 200);
}

#[tokio::test]
async fn disabled_aeo_serves_nothing() {
    let mut config = AutumnConfig::default();
    config.aeo.enabled = false;
    let c = client_with(config);
    assert_eq!(c.get("/llms.txt").send().await.status, 404);
    assert!(c.get("/").send().await.header("link").is_none());
    let md = c.get("/").header("accept", "text/markdown").send().await;
    assert!(md.header("content-type").unwrap().starts_with("text/html"));
}

#[get("/robots.txt")]
async fn custom_robots() -> &'static str {
    "User-agent: *\nDisallow: /private\n"
}

#[get("/private")]
async fn private_page() -> impl IntoResponse {
    (
        autumn_web::reexports::http::StatusCode::UNAUTHORIZED,
        "sign in",
    )
}

#[tokio::test]
async fn without_a_base_url_the_401_hint_uses_the_request_host() {
    let mut config = AutumnConfig::default();
    config.aeo.oauth.authorization_servers = vec!["https://auth.example.com".to_owned()];
    config.security.trusted_hosts.hosts = vec!["shop.example.com".to_owned()];
    let res = TestApp::new()
        .config(config)
        .routes(routes![private_page])
        .build()
        .get("/private")
        .header("host", "shop.example.com")
        .send()
        .await;
    assert_eq!(res.status, 401);
    assert_eq!(
        res.header("www-authenticate"),
        Some(
            "Bearer resource_metadata=\"https://shop.example.com/.well-known/oauth-protected-resource\""
        )
    );
}

#[get("/bearer")]
async fn bearer_page() -> impl IntoResponse {
    (
        autumn_web::reexports::http::StatusCode::UNAUTHORIZED,
        [("www-authenticate", "Bearer realm=\"api\"")],
        "sign in",
    )
}

#[tokio::test]
async fn a_handlers_bearer_challenge_gets_the_resource_metadata() {
    let mut config = AutumnConfig::default();
    config.seo.base_url = Some("https://shop.example.com".to_owned());
    config.aeo.oauth.authorization_servers = vec!["https://auth.example.com".to_owned()];
    let res = TestApp::new()
        .config(config)
        .routes(routes![bearer_page])
        .build()
        .get("/bearer")
        .send()
        .await;
    assert_eq!(res.status, 401);
    assert_eq!(
        res.header("www-authenticate"),
        Some(
            "Bearer realm=\"api\", resource_metadata=\"https://shop.example.com/.well-known/oauth-protected-resource\""
        )
    );
}

#[tokio::test]
async fn robots_txt_is_served_by_default_and_an_app_route_wins() {
    let res = client().get("/robots.txt").send().await;
    res.assert_ok();
    let body = res.text();
    assert!(body.contains("User-agent: *"), "{body}");
    assert!(body.contains("User-agent: GPTBot"), "{body}");
    assert!(body.contains("Content-Signal: search=yes"), "{body}");

    let custom = TestApp::new()
        .routes(routes![custom_robots])
        .build()
        .get("/robots.txt")
        .send()
        .await;
    assert_eq!(custom.text(), "User-agent: *\nDisallow: /private\n");
}

#[tokio::test]
async fn the_sitemap_llms_txt_links_to_is_served() {
    let c = client();
    let llms = c.get("/llms.txt").send().await.text();
    assert!(llms.contains("/sitemap.xml"), "{llms}");
    let sitemap = c.get("/sitemap.xml").send().await;
    sitemap.assert_ok();
    assert_eq!(sitemap.header("content-type"), Some("application/xml"));
    assert!(
        sitemap.text().contains("<loc>http://localhost/</loc>"),
        "{}",
        sitemap.text()
    );
}

#[tokio::test]
async fn documents_carry_an_etag_and_answer_304() {
    let c = client();
    let first = c.get("/llms.txt").send().await;
    let etag = first.header("etag").expect("etag").to_owned();
    let again = c
        .get("/llms.txt")
        .header("if-none-match", &etag)
        .send()
        .await;
    assert_eq!(again.status, 304);
}

#[tokio::test]
async fn head_with_markdown_accept_mirrors_get_headers() {
    let res = client()
        .head("/about")
        .header("accept", "text/markdown")
        .send()
        .await;
    res.assert_ok();
    assert_eq!(
        res.header("content-type"),
        Some("text/markdown; charset=utf-8; variant=GFM")
    );
    assert!(vary_has_accept(res.header("vary")));
}

#[tokio::test]
async fn documents_never_carry_a_set_cookie() {
    let mut config = AutumnConfig::default();
    config.security.csrf.enabled = true;
    let c = client_with(config);
    let page = c.get("/about").send().await;
    let doc = c.get("/llms.txt").send().await;
    doc.assert_ok();
    assert!(doc.header("set-cookie").is_none(), "{:?}", doc.headers);
    // Control: the CSRF layer does set its cookie on a page.
    assert!(page.header("set-cookie").is_some(), "{:?}", page.headers);
}

#[tokio::test]
async fn a_401_points_at_the_protected_resource_metadata() {
    let mut config = AutumnConfig::default();
    config.seo.base_url = Some("https://shop.example.com".to_owned());
    config.aeo.oauth.authorization_servers = vec!["https://auth.example.com".to_owned()];
    let res = TestApp::new()
        .config(config)
        .routes(routes![private_page])
        .build()
        .get("/private")
        .send()
        .await;
    assert_eq!(res.status, 401);
    assert_eq!(
        res.header("www-authenticate"),
        Some(
            "Bearer resource_metadata=\"https://shop.example.com/.well-known/oauth-protected-resource\""
        )
    );
}

#[cfg(feature = "mcp")]
mod with_mcp {
    use super::*;

    #[get("/api/todos")]
    #[api_doc(mcp, summary = "List todos")]
    async fn list_todos() -> Json<Vec<String>> {
        Json(vec!["one".to_owned()])
    }

    fn mcp_client(secure: bool) -> TestClient {
        let mut config = AutumnConfig::default();
        config.aeo.auth_md.registration_url = Some("https://todos.example/tokens".to_owned());
        let app = TestApp::new()
            .config(config)
            .routes(routes![home, list_todos])
            .openapi(autumn_web::openapi::OpenApiConfig::new("Todos", "3.0.0"))
            .mount_mcp("/mcp");
        let app = if secure {
            let store = std::sync::Arc::new(autumn_web::auth::InMemoryApiTokenStore::default());
            app.secure_mcp(autumn_web::auth::RequireApiToken::new(store))
        } else {
            app
        };
        app.build()
    }

    #[tokio::test]
    async fn server_card_api_catalog_and_link_headers() {
        let c = mcp_client(false);
        for path in ["/.well-known/mcp/server-card.json", "/mcp/server-card"] {
            let res = c.get(path).send().await;
            res.assert_ok();
            let card: serde_json::Value = serde_json::from_str(&res.text()).unwrap();
            assert_eq!(card["serverInfo"]["version"], "3.0.0", "{path}");
            assert_eq!(card["tools"][0]["name"], "list_todos", "{card}");
        }
        let catalog = c.get("/.well-known/api-catalog").send().await;
        catalog.assert_ok();
        assert!(
            catalog
                .header("content-type")
                .unwrap()
                .starts_with("application/linkset+json")
        );
        assert_eq!(catalog.header("access-control-allow-origin"), Some("*"));
        assert_eq!(
            catalog.header("access-control-expose-headers"),
            Some("ETag")
        );
        let head = c.head("/.well-known/api-catalog").send().await;
        assert!(head.header("link").unwrap().contains("rel=\"api-catalog\""));
        // A cross-origin revalidation's preflight succeeds.
        let preflight = c.options("/.well-known/api-catalog").send().await;
        assert_eq!(preflight.status, 204);
        assert_eq!(preflight.header("access-control-allow-origin"), Some("*"));

        let link = c.get("/").send().await.header("link").unwrap().to_owned();
        assert!(link.contains("rel=\"api-catalog\""), "{link}");
        assert!(link.contains("rel=\"service-desc\""), "{link}");

        let auth = c.get("/auth.md").send().await;
        auth.assert_ok();
        assert!(auth.text().starts_with("# Todos auth.md\n"));

        let preflight = c.options("/mcp/server-card").send().await;
        assert_eq!(preflight.status, 204);
        assert_eq!(preflight.header("access-control-allow-origin"), Some("*"));

        let js = c.get("/_autumn/webmcp.js").send().await;
        js.assert_ok();
        assert!(js.text().contains("registerTool"));
        assert!(js.text().contains("\"list_todos\""));
    }

    #[tokio::test]
    async fn secured_mcp_hides_tools() {
        let card = mcp_client(true)
            .get("/.well-known/mcp/server-card.json")
            .send()
            .await;
        card.assert_ok();
        let card: serde_json::Value = serde_json::from_str(&card.text()).unwrap();
        assert!(card.get("tools").is_none(), "{card}");
    }
}

#[tokio::test]
async fn registered_skills_are_published() {
    let skill =
        autumn_web::aeo::AgentSkill::new("refunds", "Draft a refund.", "# Refunds\n").unwrap();
    let c = TestApp::new().agent_skill(skill).build();
    let res = c
        .get("/.well-known/agent-skills/refunds/SKILL.md")
        .send()
        .await;
    res.assert_ok();
    assert!(res.text().contains("# Refunds"));
    let index = c.get("/.well-known/agent-skills/index.json").send().await;
    assert!(index.text().contains("\"refunds\""));
}

// ── Commerce ─────────────────────────────────────────────────────────────

#[cfg(feature = "http-client")]
mod commerce {
    use super::*;
    use autumn_web::aeo::commerce::{
        AcpDiscovery, PaidRoute, UcpProfile, decode_header, encode_header,
    };
    use serde_json::json;

    #[get("/api")]
    async fn api() -> Json<serde_json::Value> {
        Json(json!({ "data": 42 }))
    }

    /// A free route that differs from the priced `/api` only by its slash.
    #[get("/api/")]
    async fn api_slash() -> &'static str {
        "free"
    }

    #[get("/api/broken")]
    async fn broken() -> autumn_web::reexports::http::StatusCode {
        autumn_web::reexports::http::StatusCode::INTERNAL_SERVER_ERROR
    }

    #[get("/api/moved")]
    async fn moved() -> autumn_web::reexports::axum::response::Redirect {
        autumn_web::reexports::axum::response::Redirect::to("/login")
    }

    fn paid_config() -> AutumnConfig {
        let mut config = AutumnConfig::default();
        config.aeo.x402 = toml::from_str(
            r#"
            facilitator_url = "https://facilitator.example"
            pay_to = "0xabc"
            network = "eip155:84532"
            asset = "0xusdc"
            "#,
        )
        .unwrap();
        for path in ["/api", "/api/broken", "/api/moved"] {
            config.aeo.paid_routes.push(
                toml::from_str::<PaidRoute>(&format!(
                    "method = \"GET\"\npath = \"{path}\"\namount = \"10000\"\ndescription = \"Data\""
                ))
                .unwrap(),
            );
        }
        config
    }

    fn signature(accepted: &serde_json::Value) -> String {
        encode_header(&json!({
            "x402Version": 2,
            "accepted": accepted,
            "payload": { "signature": "0xsig" },
        }))
    }

    #[tokio::test]
    async fn unpaid_request_gets_a_402_challenge() {
        let res = TestApp::new()
            .config(paid_config())
            .routes(routes![api])
            .build()
            .get("/api")
            .send()
            .await;
        assert_eq!(res.status, 402);
        assert_eq!(res.header("cache-control"), Some("no-store"));
        // A cross-origin browser client can read the challenge.
        assert_eq!(
            res.header("access-control-expose-headers"),
            Some("PAYMENT-REQUIRED, PAYMENT-RESPONSE")
        );
        let required = decode_header(res.header("payment-required").unwrap()).unwrap();
        assert_eq!(required["x402Version"], 2);
        assert_eq!(required["accepts"][0]["amount"], "10000");
        assert_eq!(required["resource"]["url"], "http://localhost/api");
        // The route's type is not known, so none is claimed.
        assert!(required["resource"].get("mimeType").is_none(), "{required}");
    }

    /// Codex review (P2): a cross-origin browser's paid retry carries
    /// `PAYMENT-SIGNATURE`; the preflight allows it.
    #[tokio::test]
    async fn a_browser_may_send_the_payment_header_cross_origin() {
        let mut config = paid_config();
        config.cors.allowed_origins = vec!["https://app.example".to_owned()];
        let res = TestApp::new()
            .config(config)
            .routes(routes![api])
            .build()
            .options("/api")
            .header("origin", "https://app.example")
            .header("access-control-request-method", "GET")
            .header("access-control-request-headers", "payment-signature")
            .send()
            .await;
        let allowed = res
            .header("access-control-allow-headers")
            .unwrap_or("")
            .to_ascii_lowercase();
        assert!(allowed.contains("payment-signature"), "{allowed:?}");
    }

    /// Codex review (P2): with credentials, `*` is no wildcard, so the
    /// payment header is still named.
    #[tokio::test]
    async fn a_credentialed_wildcard_still_names_the_payment_header() {
        let mut config = paid_config();
        config.cors.allowed_origins = vec!["https://app.example".to_owned()];
        config.cors.allow_credentials = true;
        config.cors.allowed_headers = vec!["*".to_owned()];
        let res = TestApp::new()
            .config(config)
            .routes(routes![api])
            .build()
            .options("/api")
            .header("origin", "https://app.example")
            .header("access-control-request-method", "GET")
            .header("access-control-request-headers", "payment-signature")
            .send()
            .await;
        let allowed = res
            .header("access-control-allow-headers")
            .unwrap_or("")
            .to_ascii_lowercase();
        assert!(allowed.contains("payment-signature"), "{allowed:?}");
    }

    #[tokio::test]
    async fn an_incomplete_x402_config_fails_closed() {
        let mut config = paid_config();
        config.aeo.x402.pay_to = None;
        let res = TestApp::new()
            .config(config)
            .routes(routes![api])
            .build()
            .get("/api")
            .send()
            .await;
        assert_eq!(res.status, 503, "a priced route is never served free");
    }

    #[tokio::test]
    async fn an_internal_static_render_is_not_charged() {
        use autumn_web::reexports::axum::body::Body;
        use autumn_web::reexports::http::Request;
        use tower::ServiceExt as _;

        let router = TestApp::new()
            .config(paid_config())
            .routes(routes![api])
            .build()
            .into_router();
        let render = Request::get("/api")
            .extension(autumn_web::static_gen::RenderDeadlineExempt)
            .body(Body::empty())
            .unwrap();
        let res = router.clone().oneshot(render).await.unwrap();
        assert_eq!(res.status(), 200, "a build render is internal");
        let live = Request::get("/api").body(Body::empty()).unwrap();
        assert_eq!(router.oneshot(live).await.unwrap().status(), 402);
    }

    #[tokio::test]
    async fn an_unverified_payment_can_be_retried_after_a_facilitator_outage() {
        let mut app = TestApp::new().config(paid_config()).routes(routes![api]);
        let verify = app
            .http_mock("x402")
            .post("/verify")
            .respond_with(500, json!({ "error": "down" }));
        let c = app.build();
        let required = decode_header(
            c.get("/api")
                .send()
                .await
                .header("payment-required")
                .unwrap(),
        )
        .unwrap();
        let payment = signature(&required["accepts"][0]);
        for _ in 0..2 {
            let res = c
                .get("/api")
                .header("payment-signature", &payment)
                .send()
                .await;
            assert_eq!(res.status, 502, "never `payment already used`");
        }
        verify.expect_called(2);
    }

    #[get("/reports/{id}")]
    async fn report(
        autumn_web::reexports::axum::extract::Path(id): autumn_web::reexports::axum::extract::Path<
            String,
        >,
    ) -> String {
        id
    }

    #[get("/reports/admin")]
    async fn admin_report() -> &'static str {
        "admin"
    }

    #[tokio::test]
    async fn the_route_axum_matched_sets_the_price() {
        let mut config = paid_config();
        config.aeo.paid_routes = ["/reports/{rid}:1", "/reports/admin:100"]
            .iter()
            .map(|spec| {
                let (path, amount) = spec.split_once(':').unwrap();
                PaidRoute::new("GET", path, amount)
            })
            .collect();
        let c = TestApp::new()
            .config(config)
            .routes(routes![report, admin_report])
            .build();
        let amount = |res: autumn_web::test::TestResponse| {
            decode_header(res.header("payment-required").unwrap()).unwrap()["accepts"][0]["amount"]
                .clone()
        };
        assert_eq!(amount(c.get("/reports/admin").send().await), "100");
        assert_eq!(
            amount(c.get("/reports/7").send().await),
            "1",
            "capture names differ"
        );
    }

    #[tokio::test]
    async fn an_invalid_priced_route_fails_closed() {
        let mut config = paid_config();
        config.aeo.paid_routes.retain(|r| r.path == "/api");
        config.aeo.paid_routes[0].amount = "1.00".to_owned();
        let res = TestApp::new()
            .config(config)
            .routes(routes![api])
            .build()
            .get("/api")
            .send()
            .await;
        assert_eq!(res.status, 503, "an invalid price never serves free");
    }

    #[tokio::test]
    async fn a_facilitator_error_is_a_502_whatever_its_body_says() {
        let mut app = TestApp::new().config(paid_config()).routes(routes![api]);
        let verify = app
            .http_mock("x402")
            .post("/verify")
            .respond_with(500, json!({ "isValid": true }));
        let c = app.build();
        let required = decode_header(
            c.get("/api")
                .send()
                .await
                .header("payment-required")
                .unwrap(),
        )
        .unwrap();
        let res = c
            .get("/api")
            .header("payment-signature", &signature(&required["accepts"][0]))
            .send()
            .await;
        assert_eq!(res.status, 502);
        verify.expect_called(1);
    }

    #[tokio::test]
    async fn paid_request_is_verified_served_and_settled() {
        let mut app = TestApp::new().config(paid_config()).routes(routes![api]);
        let verify = app
            .http_mock("x402")
            .post("/verify")
            .respond_with(200, json!({ "isValid": true, "payer": "0xpayer" }));
        let settle = app.http_mock("x402").post("/settle").respond_with(
            200,
            json!({ "success": true, "transaction": "0xtx", "network": "eip155:84532" }),
        );
        let c = app.build();
        let challenge = c.get("/api").send().await;
        let required = decode_header(challenge.header("payment-required").unwrap()).unwrap();
        let res = c
            .get("/api")
            .header("payment-signature", &signature(&required["accepts"][0]))
            .send()
            .await;
        res.assert_ok();
        assert!(res.text().contains("42"));
        assert_eq!(
            res.header("access-control-expose-headers"),
            Some("PAYMENT-REQUIRED, PAYMENT-RESPONSE")
        );
        let receipt = decode_header(res.header("payment-response").unwrap()).unwrap();
        assert_eq!(receipt["transaction"], "0xtx");
        verify.expect_called(1);
        settle.expect_called(1);
    }

    #[tokio::test]
    async fn invalid_or_mismatched_payments_are_refused() {
        let mut app = TestApp::new().config(paid_config()).routes(routes![api]);
        let verify = app.http_mock("x402").post("/verify").respond_with(
            200,
            json!({ "isValid": false, "invalidReason": "insufficient_funds" }),
        );
        let c = app.build();
        let required = decode_header(
            c.get("/api")
                .send()
                .await
                .header("payment-required")
                .unwrap(),
        )
        .unwrap();
        let res = c
            .get("/api")
            .header("payment-signature", &signature(&required["accepts"][0]))
            .send()
            .await;
        assert_eq!(res.status, 402);
        let again = decode_header(res.header("payment-required").unwrap()).unwrap();
        assert_eq!(again["error"], "insufficient_funds");

        let mut cheap = required["accepts"][0].clone();
        cheap["amount"] = json!("1");
        let res = c
            .get("/api")
            .header("payment-signature", &signature(&cheap))
            .send()
            .await;
        assert_eq!(res.status, 402);
        verify.expect_called(1);

        let res = c
            .get("/api")
            .header("payment-signature", "%%%")
            .send()
            .await;
        assert_eq!(res.status, 400);
    }

    #[tokio::test]
    async fn a_failed_or_redirected_handler_is_never_settled() {
        let mut app = TestApp::new()
            .config(paid_config())
            .routes(routes![broken, moved]);
        let verify = app
            .http_mock("x402")
            .post("/verify")
            .respond_with(200, json!({ "isValid": true }));
        let settle = app
            .http_mock("x402")
            .post("/settle")
            .respond_with(200, json!({ "success": true }));
        let c = app.build();
        for (path, status) in [("/api/broken", 500), ("/api/moved", 303)] {
            let required =
                decode_header(c.get(path).send().await.header("payment-required").unwrap())
                    .unwrap();
            let payment = encode_header(&json!({
                "x402Version": 2,
                "accepted": required["accepts"][0],
                "payload": { "signature": format!("0xsig{path}") },
            }));
            // Never settled, so never spent: the same proof can be retried.
            for _ in 0..2 {
                let res = c
                    .get(path)
                    .header("payment-signature", &payment)
                    .send()
                    .await;
                assert_eq!(res.status, status, "{path}: never `payment already used`");
            }
        }
        verify.expect_called(4);
        settle.expect_called(0);
    }

    #[get("/api/slow")]
    async fn slow() -> Json<serde_json::Value> {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        Json(json!({ "late": true }))
    }

    /// A request cut short by the request timeout spent nothing: its proof
    /// is free again, never `payment already used`.
    #[tokio::test]
    async fn a_timed_out_paid_request_frees_its_payment() {
        let mut config = paid_config();
        config.server.timeouts.request_timeout_ms = Some(50);
        config.aeo.paid_routes.push(
            toml::from_str::<PaidRoute>(
                "method = \"GET\"\npath = \"/api/slow\"\namount = \"10000\"\ndescription = \"Slow\"",
            )
            .unwrap(),
        );
        let mut app = TestApp::new().config(config).routes(routes![slow]);
        let verify = app
            .http_mock("x402")
            .post("/verify")
            .respond_with(200, json!({ "isValid": true }));
        let settle = app
            .http_mock("x402")
            .post("/settle")
            .respond_with(200, json!({ "success": true }));
        let c = app.build();
        // The first request of a fresh process pays the app's one-time
        // warm-up, which can pass the 50 ms timeout and answer 503. Ask
        // again until the unpaid request reaches the 402.
        let mut probe = c.get("/api/slow").send().await;
        for _ in 0..20 {
            if probe.status == 402 {
                break;
            }
            probe = c.get("/api/slow").send().await;
        }
        assert_eq!(probe.status, 402, "the unpaid request asks for payment");
        let required = decode_header(probe.header("payment-required").unwrap()).unwrap();
        let payment = signature(&required["accepts"][0]);
        for _ in 0..2 {
            let res = c
                .get("/api/slow")
                .header("payment-signature", &payment)
                .send()
                .await;
            assert_eq!(res.status, 503, "the request timeout cut it short");
        }
        verify.expect_called(2);
        settle.expect_called(0);
    }

    #[post("/api/render")]
    async fn render_job() -> Json<serde_json::Value> {
        RENDERED.store(true, std::sync::atomic::Ordering::SeqCst);
        Json(json!({ "rendered": true }))
    }

    static RENDERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// Codex review (P1): axum routes `/api/` apart from `/api`, so a free
    /// `/api/` is not charged the price of `/api`.
    #[tokio::test]
    async fn a_free_trailing_slash_route_is_not_charged() {
        let c = TestApp::new()
            .config(paid_config())
            .routes(routes![api, api_slash])
            .build();
        let free = c.get("/api/").send().await;
        assert_eq!(free.status, 200);
        assert_eq!(free.text(), "free");
        assert_eq!(c.get("/api").send().await.status, 402);

        // With one form routed, a config `/api/` still prices the app's `/api`.
        let mut config = paid_config();
        for route in &mut config.aeo.paid_routes {
            if route.path == "/api" {
                route.path = "/api/".to_owned();
            }
        }
        let c = TestApp::new().config(config).routes(routes![api]).build();
        assert_eq!(c.get("/api").send().await.status, 402);
    }

    #[tokio::test]
    async fn head_and_trailing_slash_requests_are_charged() {
        let c = TestApp::new()
            .config(paid_config())
            .routes(routes![api])
            .build();
        assert_eq!(c.head("/api").send().await.status, 402);
        assert_eq!(c.get("/api/").send().await.status, 402);
    }

    #[tokio::test]
    async fn a_payment_header_works_once_and_paid_answers_are_private() {
        let mut app = TestApp::new().config(paid_config()).routes(routes![api]);
        let _verify = app
            .http_mock("x402")
            .post("/verify")
            .respond_with(200, json!({ "isValid": true }));
        let _settle = app
            .http_mock("x402")
            .post("/settle")
            .respond_with(200, json!({ "success": true, "transaction": "0xtx" }));
        let c = app.build();
        let required = decode_header(
            c.get("/api")
                .send()
                .await
                .header("payment-required")
                .unwrap(),
        )
        .unwrap();
        let sig = signature(&required["accepts"][0]);
        let paid = c.get("/api").header("payment-signature", &sig).send().await;
        paid.assert_ok();
        assert_eq!(paid.header("cache-control"), Some("private, no-store"));
        let replay = c.get("/api").header("payment-signature", &sig).send().await;
        assert_eq!(replay.status, 402);
        let again = decode_header(replay.header("payment-required").unwrap()).unwrap();
        assert_eq!(again["error"], "payment already used");
        // The same proof written another way is the same payment.
        let rewritten = encode_header(&json!({
            "x402Version": 2,
            "accepted": required["accepts"][0],
            "payload": { "signature": "0xSIG" },
        }));
        assert_ne!(rewritten, sig);
        let replay = c
            .get("/api")
            .header("payment-signature", &rewritten)
            .send()
            .await;
        assert_eq!(replay.status, 402);
        let again = decode_header(replay.header("payment-required").unwrap()).unwrap();
        assert_eq!(again["error"], "payment already used");
    }

    #[post("/api/order")]
    async fn order() -> Json<serde_json::Value> {
        Json(json!({ "ordered": true }))
    }

    #[cfg(feature = "mcp")]
    #[get("/api/task-report")]
    #[api_doc(mcp, task, summary = "Build a report")]
    async fn task_report() -> Json<Vec<String>> {
        Json(vec!["report".to_owned()])
    }

    #[cfg(feature = "mcp")]
    #[post("/api/checkout")]
    #[api_doc(mcp, summary = "Check out")]
    async fn checkout() -> Json<Vec<String>> {
        Json(vec!["checked_out".to_owned()])
    }

    /// Codex review (P2): a priced tool answers on `/mcp` even when the
    /// client asks for a task, so the challenge (and later the receipt)
    /// reaches the client.
    #[cfg(feature = "mcp")]
    #[tokio::test]
    async fn a_priced_task_tool_answers_with_its_challenge() {
        let mut config = paid_config();
        config.aeo.paid_routes = vec![PaidRoute::new("GET", "/api/task-report", "500")];
        let c = TestApp::new()
            .config(config)
            .routes(routes![task_report])
            .openapi(autumn_web::openapi::OpenApiConfig::new("Shop", "1.0.0"))
            .mount_mcp("/mcp")
            .build();
        let call = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {
                "name": "task_report",
                "arguments": {},
                "_meta": {
                    "io.modelcontextprotocol/clientCapabilities": {
                        "extensions": { "io.modelcontextprotocol/tasks": {} }
                    }
                },
            },
        });
        let res = c.post("/mcp").json(&call).send().await;
        assert!(
            res.header("payment-required").is_some(),
            "no challenge: {}",
            res.text()
        );
        let body = res.json::<serde_json::Value>();
        assert!(body["result"].get("task").is_none(), "{body}");
    }

    /// Codex review (P1): with locale-prefix routing, a bare `POST
    /// /api/checkout` is the router's 308 to `/en/api/checkout`. It is not
    /// charged: a payment settled there would be spent on the redirect.
    #[cfg(all(feature = "i18n", feature = "mcp"))]
    #[tokio::test]
    async fn a_locale_redirect_is_not_charged() {
        let mut config = paid_config();
        config.aeo.paid_routes = vec![PaidRoute::new("POST", "/api/checkout", "500")];
        config.i18n.locale_prefix_enabled = true;
        config.i18n.supported_locales = vec!["en".to_owned(), "fr".to_owned()];
        config.i18n.default_locale = "en".to_owned();
        let c = TestApp::new()
            .config(config)
            .routes(routes![checkout])
            .build();
        let bare = c.post("/api/checkout").send().await;
        assert_eq!(bare.status, 308, "{}", bare.text());
        assert!(bare.header("payment-required").is_none());
        assert_eq!(c.post("/en/api/checkout").send().await.status, 402);
    }

    /// A priced tool called through `POST /mcp` with CSRF on: the envelope
    /// carries no route of its own, and the replay to the tool's route is
    /// what CSRF and x402 see.
    #[cfg(feature = "mcp")]
    #[tokio::test]
    async fn csrf_lets_a_paid_mcp_tool_call_reach_x402() {
        let mut config = paid_config();
        config.security.csrf.enabled = true;
        config.aeo.paid_routes = vec![PaidRoute::new("POST", "/api/checkout", "500")];
        let mut app = TestApp::new()
            .config(config)
            .routes(routes![checkout])
            .openapi(autumn_web::openapi::OpenApiConfig::new("Shop", "1.0.0"))
            .mount_mcp("/mcp");
        let _verify = app
            .http_mock("x402")
            .post("/verify")
            .respond_with(200, json!({ "isValid": true }));
        let _settle = app
            .http_mock("x402")
            .post("/settle")
            .respond_with(200, json!({ "success": true, "transaction": "0xtx" }));
        let c = app.build();
        let call = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "checkout", "arguments": {} },
        });
        let challenge = c.post("/mcp").json(&call).send().await;
        assert_ne!(challenge.status, 403, "{}", challenge.text());
        let required = challenge
            .header("payment-required")
            .unwrap_or_else(|| panic!("no challenge: {}", challenge.text()))
            .to_owned();
        let required = decode_header(&required).unwrap();
        let paid = c
            .post("/mcp")
            .header("payment-signature", &signature(&required["accepts"][0]))
            .json(&call)
            .send()
            .await;
        paid.assert_ok();
        assert!(paid.text().contains("checked_out"), "{}", paid.text());
    }

    #[tokio::test]
    async fn csrf_lets_a_payment_client_reach_x402() {
        let mut config = paid_config();
        config.security.csrf.enabled = true;
        config.aeo.paid_routes = vec![PaidRoute::new("POST", "/api/order", "500")];
        let mut app = TestApp::new().config(config).routes(routes![order]);
        let _verify = app
            .http_mock("x402")
            .post("/verify")
            .respond_with(200, json!({ "isValid": true }));
        let _settle = app
            .http_mock("x402")
            .post("/settle")
            .respond_with(200, json!({ "success": true, "transaction": "0xtx" }));
        let c = app.build();
        // A payment client sends no cookie: it gets the challenge, not 403.
        let challenge = c.post("/api/order").send().await;
        assert_eq!(challenge.status, 402);
        let required = decode_header(challenge.header("payment-required").unwrap()).unwrap();
        let paid = c
            .post("/api/order")
            .header("payment-signature", &signature(&required["accepts"][0]))
            .send()
            .await;
        paid.assert_ok();
        // A browser request carries cookies, and still needs its CSRF token.
        let browser = c
            .post("/api/order")
            .header("cookie", "session=abc")
            .send()
            .await;
        assert_eq!(browser.status, 403);
    }

    #[tokio::test]
    async fn an_unsafe_method_settles_before_its_handler_runs() {
        let mut config = paid_config();
        config.aeo.paid_routes = vec![PaidRoute::new("POST", "/api/render", "500")];
        let mut app = TestApp::new().config(config).routes(routes![render_job]);
        let _verify = app
            .http_mock("x402")
            .post("/verify")
            .respond_with(200, json!({ "isValid": true }));
        let _settle = app.http_mock("x402").post("/settle").respond_with(
            200,
            json!({ "success": false, "errorReason": "insufficient_funds" }),
        );
        let c = app.build();
        let required = decode_header(
            c.post("/api/render")
                .send()
                .await
                .header("payment-required")
                .unwrap(),
        )
        .unwrap();
        let payment = signature(&required["accepts"][0]);
        // A rejected settlement spent nothing: the same proof can be retried,
        // and is rejected on its own merits, never as already used.
        for _ in 0..2 {
            let res = c
                .post("/api/render")
                .header("payment-signature", &payment)
                .send()
                .await;
            assert_eq!(res.status, 402);
            let again = decode_header(res.header("payment-required").unwrap()).unwrap();
            assert_eq!(again["error"], "settlement failed");
        }
        assert!(
            !RENDERED.load(std::sync::atomic::Ordering::SeqCst),
            "the handler must not run when settlement fails"
        );
    }

    #[tokio::test]
    async fn an_mpp_route_is_left_to_the_app() {
        let mut config = paid_config();
        for route in &mut config.aeo.paid_routes {
            route.mpp_method = Some("stripe".to_owned());
        }
        let res = TestApp::new()
            .config(config)
            .routes(routes![api])
            .build()
            .get("/api")
            .send()
            .await;
        res.assert_ok();
    }

    #[tokio::test]
    async fn ucp_and_acp_documents_are_served() {
        let ucp = UcpProfile::new(
            json!({"ucp": {"version": "2026-08-25", "services": {}, "payment_handlers": {}}}),
        )
        .unwrap();
        let acp = AcpDiscovery::new(json!({
            "protocol": {"name": "acp", "version": "2025-09-29", "supported_versions": ["2025-09-29"]},
            "api_base_url": "https://shop.example/api",
            "transports": ["rest"],
            "capabilities": {"services": ["checkout"]}
        }))
        .unwrap();
        let c = TestApp::new().ucp_profile(ucp).acp_discovery(acp).build();
        let res = c.get("/.well-known/ucp").send().await;
        res.assert_ok();
        assert!(res.text().contains("payment_handlers"));
        let res = c.get("/.well-known/acp.json").send().await;
        res.assert_ok();
        assert!(res.text().contains("\"acp\""));
    }

    #[cfg(feature = "openapi")]
    #[tokio::test]
    async fn mpp_payment_info_reaches_openapi() {
        let mut config = paid_config();
        config.aeo.paid_routes[0].mpp_method = Some("stripe".to_owned());
        let res = TestApp::new()
            .config(config)
            .routes(routes![api])
            .openapi(autumn_web::openapi::OpenApiConfig::new("Shop", "1.0.0"))
            .build()
            .get("/openapi.json")
            .send()
            .await;
        res.assert_ok();
        let spec: serde_json::Value = serde_json::from_str(&res.text()).unwrap();
        let op = &spec["paths"]["/api"]["get"];
        assert_eq!(op["x-payment-info"]["method"], "stripe", "{op}");
        assert_eq!(op["responses"]["402"]["description"], "Payment Required");
    }
}
