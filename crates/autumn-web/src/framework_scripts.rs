//! The framework's own scripts: one fingerprinted bundle at `/static/js/`.
//!
//! Each script keeps its plain path and also gets a content-hashed one. The
//! router mounts them, the route listing names them, and
//! [`crate::assets::asset_url`] and [`crate::assets::asset_map`] resolve them.

/// The framework's own scripts as a fingerprinted bundle mounted at
/// `/static/`, so each keeps its historical plain path and also gets a
/// content-hashed one. Logical paths are relative to `/static/`.
///
/// The htmx scripts need the `htmx` feature. The theme and CSRF fill scripts
/// do not: `Document::theme_from_cookie` and `Document::csrf_from_origin`
/// link them on a page with no htmx.
pub static FRAMEWORK_SCRIPTS: crate::assets::PluginAssets =
    crate::assets::PluginAssets::framework(&[
        #[cfg(feature = "htmx")]
        ("js/htmx.min.js", crate::htmx::HTMX_JS),
        #[cfg(feature = "htmx")]
        ("js/sse.js", crate::htmx::HTMX_SSE_JS),
        #[cfg(feature = "htmx")]
        ("js/autumn-widgets.js", crate::htmx::AUTUMN_WIDGETS_JS),
        #[cfg(feature = "htmx")]
        (
            "js/autumn-htmx-csrf.js",
            crate::htmx::HTMX_CSRF_JS.as_bytes(),
        ),
        #[cfg(feature = "htmx")]
        ("js/idiomorph.min.js", crate::htmx::IDIOMORPH_JS),
        (
            "js/autumn-theme.js",
            autumn_ui::scripts::THEME_JS.as_bytes(),
        ),
        ("js/autumn-csrf.js", autumn_ui::scripts::CSRF_JS.as_bytes()),
        #[cfg(feature = "webmcp")]
        ("js/autumn-webmcp.js", crate::webmcp::SHIM_JS.as_bytes()),
    ]);

/// `true` when the framework serves `logical_path` itself. htmx is the one
/// exception: once an app pins its own copy with `autumn assets add htmx@…`,
/// `ServeDir` serves that file and the built-in one steps aside.
fn framework_serves(logical_path: &str) -> bool {
    logical_path != "js/htmx.min.js" || !crate::assets::htmx_is_vendored()
}

/// The framework script at `logical_path` (relative to `/static/`), when the
/// framework is serving it.
pub fn framework_script(logical_path: &str) -> Option<&'static crate::assets::PluginAsset> {
    FRAMEWORK_SCRIPTS
        .get(logical_path)
        .filter(|asset| framework_serves(asset.logical_path()))
}

/// Every framework script the framework is serving.
pub fn framework_scripts() -> impl Iterator<Item = &'static crate::assets::PluginAsset> {
    FRAMEWORK_SCRIPTS
        .iter()
        .filter(|asset| framework_serves(asset.logical_path()))
}

/// `true` when `rel_path` (relative to `/static/`) is the fingerprinted path
/// of a framework script the framework is serving.
pub fn is_framework_script_fingerprint(rel_path: &str) -> bool {
    framework_scripts().any(|asset| asset.url().strip_prefix("/static/") == Some(rel_path))
}
