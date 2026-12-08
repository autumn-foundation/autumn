//! The browser scripts a page needs, embedded at compile time.
//!
//! autumn-web serves these at the paths below and at content-hashed URLs. The
//! preview serves the same bytes at the same paths, so a page that works in
//! the preview loads the same htmx in production.
//!
//! Each file lives in `vendor/` and has LF line ends on every OS
//! (`.gitattributes`). See `vendor/README.md` to update one.

/// htmx 2.x, minified.
pub const HTMX_JS: &[u8] = include_bytes!("../vendor/htmx.min.js");

/// Served path of [`HTMX_JS`].
pub const HTMX_JS_PATH: &str = "/static/js/htmx.min.js";

/// The htmx version in [`HTMX_JS`].
pub const HTMX_VERSION: &str = "2.0.4";

/// The htmx SSE extension.
pub const HTMX_SSE_JS: &[u8] = include_bytes!("../vendor/sse.js");

/// Served path of [`HTMX_SSE_JS`].
pub const HTMX_SSE_JS_PATH: &str = "/static/js/sse.js";

/// Idiomorph, for `hx-swap="morph"`.
pub const IDIOMORPH_JS: &[u8] = include_bytes!("../vendor/idiomorph.min.js");

/// Served path of [`IDIOMORPH_JS`].
pub const IDIOMORPH_JS_PATH: &str = "/static/js/idiomorph.min.js";

/// Adds the CSRF token to each htmx request.
///
/// It reads `<meta name="csrf-token">` or `<meta name="autumn-csrf-token">`
/// and sends the `content` in the header named by `data-header`, by default
/// `X-CSRF-Token`. It is an external file, so `script-src 'self'` allows it.
pub const HTMX_CSRF_JS: &str = r#"(function () {
  document.addEventListener("htmx:configRequest", function (evt) {
    var meta = document.querySelector('meta[name="csrf-token"], meta[name="autumn-csrf-token"]');

    if (!meta || !evt.detail || !evt.detail.headers) {
      return;
    }

    var header = meta.getAttribute("data-header") || "X-CSRF-Token";
    evt.detail.headers[header] = meta.getAttribute("content") || "";
  });
})();
"#;

/// Served path of [`HTMX_CSRF_JS`].
pub const HTMX_CSRF_JS_PATH: &str = "/static/js/autumn-htmx-csrf.js";

/// The `Content-Security-Policy` autumn-web sends by default, and the one
/// these scripts are written for.
///
/// - `script-src 'self'`: htmx and the CSRF helper load from `/static/js/`.
/// - `style-src 'self' 'unsafe-inline'`: htmx adds its indicator styles
///   inline.
/// - `connect-src 'self'`, `form-action 'self'`: requests stay on the origin.
/// - `frame-ancestors 'none'`, `base-uri 'self'`: no framing, no `<base>`
///   hijack.
pub const DEFAULT_CSP: &str = "default-src 'self'; \
     img-src 'self' data:; \
     style-src 'self' 'unsafe-inline'; \
     script-src 'self'; \
     connect-src 'self'; \
     form-action 'self'; \
     frame-ancestors 'none'; \
     base-uri 'self'";

/// Path that answers the live-reload state as JSON:
/// `{"version": <n>, "kind": "full" | "css"}`, with an optional `build_error`.
pub const LIVE_RELOAD_PATH: &str = "/__autumn/live-reload";

/// Served path of [`LIVE_RELOAD_JS`].
pub const LIVE_RELOAD_SCRIPT_PATH: &str = "/__autumn/live-reload.js";

/// The live-reload client.
///
/// It polls [`LIVE_RELOAD_PATH`]. When the version changes it reloads the
/// page, or only the `/static/` stylesheets when `kind` is `"css"`. A
/// `build_error` shows an overlay and keeps the page. The overlay writes
/// compiler output with `textContent` and styles through the CSSOM, so it
/// works under `script-src 'self'` and a nonce `style-src`.
pub const LIVE_RELOAD_JS: &str = include_str!("../vendor/live-reload.js");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_have_lf_line_ends() {
        for (name, bytes) in [
            ("htmx.min.js", HTMX_JS),
            ("sse.js", HTMX_SSE_JS),
            ("idiomorph.min.js", IDIOMORPH_JS),
            ("autumn-htmx-csrf.js", HTMX_CSRF_JS.as_bytes()),
            ("live-reload.js", LIVE_RELOAD_JS.as_bytes()),
        ] {
            assert!(!bytes.is_empty(), "{name} is empty");
            assert!(!bytes.contains(&b'\r'), "{name} has a CR byte");
        }
    }

    #[test]
    fn htmx_file_is_the_named_version() {
        let text = std::str::from_utf8(HTMX_JS).expect("htmx is UTF-8");
        assert!(
            text.contains(&format!("version:\"{HTMX_VERSION}\"")),
            "vendor/htmx.min.js is not htmx {HTMX_VERSION}"
        );
    }

    #[test]
    fn live_reload_client_polls_the_state_path_safely() {
        assert!(LIVE_RELOAD_JS.contains(&format!("\"{LIVE_RELOAD_PATH}\"")));
        assert!(LIVE_RELOAD_JS.contains("textContent"));
        assert!(!LIVE_RELOAD_JS.contains("innerHTML"));
        assert!(!LIVE_RELOAD_JS.contains(".cssText"));
        assert!(!LIVE_RELOAD_JS.contains(r#"setAttribute("style""#));
    }

    #[test]
    fn served_paths_are_under_static_js_or_the_dev_namespace() {
        for path in [
            HTMX_JS_PATH,
            HTMX_SSE_JS_PATH,
            IDIOMORPH_JS_PATH,
            HTMX_CSRF_JS_PATH,
        ] {
            assert!(path.starts_with("/static/js/"), "{path}");
        }
        assert!(LIVE_RELOAD_SCRIPT_PATH.starts_with("/__autumn/"));
    }
}
