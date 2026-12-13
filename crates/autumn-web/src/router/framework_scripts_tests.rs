#[cfg(feature = "htmx")]
use super::framework_assets::framework_scripts_router;

use super::*;
use http::StatusCode;
use http_body_util::BodyExt;
use tower::ServiceExt as _;

async fn get(path: &str, if_none_match: Option<&str>) -> axum::response::Response {
    let mut request = http::Request::builder().uri(path);
    if let Some(tag) = if_none_match {
        request = request.header(http::header::IF_NONE_MATCH, tag);
    }
    framework_scripts_router()
        .with_state(AppState::for_test())
        .oneshot(request.body(axum::body::Body::empty()).unwrap())
        .await
        .unwrap()
}

fn header(response: &axum::response::Response, name: http::HeaderName) -> &str {
    response
        .headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

/// Every framework script keeps its historical plain path. That path is
/// not content-fingerprinted, so it must revalidate (with a weak,
/// content-derived `ETag`) rather than advertise a year-long `immutable`
/// cache; otherwise returning clients run a stale copy after an upgrade.
#[tokio::test]
async fn plain_paths_revalidate_with_a_weak_etag() {
    for (path, bytes) in [
        (crate::htmx::HTMX_JS_PATH, crate::htmx::HTMX_JS),
        (crate::htmx::HTMX_SSE_JS_PATH, crate::htmx::HTMX_SSE_JS),
        (crate::htmx::IDIOMORPH_JS_PATH, crate::htmx::IDIOMORPH_JS),
        (
            crate::htmx::AUTUMN_WIDGETS_JS_PATH,
            crate::htmx::AUTUMN_WIDGETS_JS,
        ),
        (
            crate::htmx::HTMX_CSRF_JS_PATH,
            crate::htmx::HTMX_CSRF_JS.as_bytes(),
        ),
    ] {
        let response = get(path, None).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        assert_eq!(
            header(&response, http::header::CONTENT_TYPE),
            "text/javascript; charset=utf-8",
            "{path}"
        );
        let cc = header(&response, http::header::CACHE_CONTROL);
        assert!(cc.contains("must-revalidate"), "{path}: {cc}");
        assert!(!cc.contains("immutable"), "{path}: {cc}");
        let etag = header(&response, http::header::ETAG);
        assert!(etag.starts_with("W/\""), "{path}: {etag}");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], bytes, "{path}");
    }
}

/// The hashed path of every framework script is cached `immutable`, and
/// `asset_url` hands it out for the plain logical path.
#[tokio::test]
async fn fingerprinted_paths_are_immutable_and_resolved_by_asset_url() {
    let mut seen = 0;
    for asset in crate::framework_scripts::framework_scripts() {
        seen += 1;
        assert_eq!(
            crate::assets::asset_url(asset.logical_path()),
            asset.url(),
            "asset_url must return the hashed URL"
        );
        assert_ne!(asset.url(), asset.plain_url());
        let response = get(asset.url(), None).await;
        assert_eq!(response.status(), StatusCode::OK, "{}", asset.url());
        assert_eq!(
            header(&response, http::header::CACHE_CONTROL),
            "public, max-age=31536000, immutable"
        );
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], asset.bytes());
    }
    // The `webmcp` feature adds the WebMCP shim (#2619).
    // Five htmx scripts, then the theme and CSRF fill scripts, which serve
    // without htmx.
    let expected =
        2 + 5 * usize::from(cfg!(feature = "htmx")) + usize::from(cfg!(feature = "webmcp"));
    assert_eq!(
        seen, expected,
        "htmx, sse, idiomorph, csrf helper, widgets, theme, csrf fill (+ webmcp)"
    );
}

#[tokio::test]
async fn revalidation_with_the_current_etag_is_not_modified() {
    let first = get(crate::htmx::HTMX_JS_PATH, None).await;
    let etag = header(&first, http::header::ETAG).to_owned();
    let second = get(crate::htmx::HTMX_JS_PATH, Some(&etag)).await;
    assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
    let body = second.into_body().collect().await.unwrap().to_bytes();
    assert!(body.is_empty());
}
