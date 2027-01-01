//! Fingerprinted asset pipeline for cache-busted static file delivery.
//!
//! In release builds, [`asset_url`] resolves a logical asset path to a
//! content-hashed URL using the manifest written by `autumn build --release`.
//! In development, it returns the plain `/static/...` URL so edits are
//! immediately visible without a build step.
//!
//! # Usage
//!
//! ```rust,ignore
//! use autumn_web::prelude::*;
//!
//! html! {
//!     link rel="stylesheet" href=(asset_url("css/autumn.css"));
//!     // debug:   /static/css/autumn.css
//!     // release: /static/css/autumn.a1b2c3d4.css
//! }
//! ```
//!
//! # Manifest
//!
//! The manifest is written by `autumn build --release` to
//! `static/.autumn-manifest.json`.  It maps logical paths (relative to
//! `static/`) to fingerprinted paths:
//!
//! ```json
//! {
//!   "version": "1",
//!   "files": {
//!     "css/autumn.css": "css/autumn.a1b2c3d4.css"
//!   }
//! }
//! ```

use std::collections::HashMap;
use std::sync::OnceLock;
#[cfg(feature = "embed-assets")]
use std::sync::RwLock;

pub mod plugin;

pub use plugin::{PLUGIN_ASSETS_PREFIX, PLUGIN_ASSETS_ROUTE_MARKER, PluginAsset, PluginAssets};

/// Filename of the fingerprint manifest within the `static/` tree.
#[cfg(any(not(debug_assertions), feature = "embed-assets"))]
const ASSET_MANIFEST_FILE: &str = ".autumn-manifest.json";

/// On-disk format of `static/.autumn-manifest.json`.
#[cfg(any(not(debug_assertions), feature = "embed-assets"))]
#[derive(Debug, serde::Deserialize)]
struct AssetManifest {
    files: HashMap<String, String>,
    /// Every value of `files`, so membership is one lookup rather than a
    /// scan of the whole manifest on each `/static/` request.
    #[serde(skip)]
    fingerprinted: std::collections::HashSet<String>,
}

#[cfg(any(not(debug_assertions), feature = "embed-assets"))]
impl AssetManifest {
    /// Parse the manifest JSON; `None` when it is not a valid manifest.
    fn parse(json: &str) -> Option<Self> {
        let mut manifest: Self = serde_json::from_str(json).ok()?;
        manifest.fingerprinted = manifest.files.values().cloned().collect();
        Some(manifest)
    }

    /// `true` if `rel_path` is exactly one of the fingerprinted paths.
    fn is_fingerprinted(&self, rel_path: &str) -> bool {
        self.fingerprinted.contains(rel_path)
    }
}

#[cfg(not(debug_assertions))]
static ASSET_MANIFEST: OnceLock<Option<AssetManifest>> = OnceLock::new();

#[cfg(not(debug_assertions))]
fn load_manifest() -> &'static Option<AssetManifest> {
    ASSET_MANIFEST.get_or_init(|| {
        let manifest_path =
            crate::app::project_dir("static", &crate::config::OsEnv).join(ASSET_MANIFEST_FILE);
        let contents = std::fs::read_to_string(manifest_path).ok()?;
        AssetManifest::parse(&contents)
    })
}

// ── Vendor asset manifest (.autumn-assets.json) ──────────────────────────────

/// Filename of the vendor asset manifest within the `static/` tree.
pub(crate) const VENDOR_MANIFEST_FILE: &str = ".autumn-assets.json";

/// A single vendored JS dependency recorded in the vendor manifest.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct VendorAsset {
    /// Pinned version string (e.g. `"2.0.4"`).
    pub version: String,
    /// Original download URL.
    pub source: String,
    /// Path relative to `static/` where the file is vendored (e.g. `"js/htmx.min.js"`).
    pub file: String,
    /// `sha384-<base64>` Subresource Integrity hash.
    pub integrity: String,
}

/// On-disk format of `static/.autumn-assets.json`.
#[derive(Debug, serde::Deserialize, serde::Serialize)]
pub struct VendorManifest {
    /// Format version; currently `"1"`.
    pub version: String,
    /// Map from logical name (e.g. `"htmx"`) to asset metadata.
    pub assets: HashMap<String, VendorAsset>,
}

static VENDOR_MANIFEST: OnceLock<Option<VendorManifest>> = OnceLock::new();

fn load_vendor_manifest() -> Option<&'static VendorManifest> {
    VENDOR_MANIFEST
        .get_or_init(|| {
            // In single-binary builds the embedded dir is the sole source of truth.
            #[cfg(feature = "embed-assets")]
            if embedded_static_dir().is_some() {
                return load_embedded_vendor_manifest();
            }
            let manifest_path =
                crate::app::project_dir("static", &crate::config::OsEnv).join(VENDOR_MANIFEST_FILE);
            let contents = std::fs::read_to_string(manifest_path).ok()?;
            serde_json::from_str(&contents).ok()
        })
        .as_ref()
}

/// Returns `true` when htmx has been pinned via `autumn assets add htmx@…`.
///
/// The router uses this to skip the built-in embedded htmx handler so the
/// vendored file (and its pinned integrity hash) is served by `ServeDir` instead.
pub(crate) fn htmx_is_vendored() -> bool {
    load_vendor_manifest().is_some_and(|m| m.assets.contains_key("htmx"))
}

#[cfg(feature = "embed-assets")]
fn load_embedded_vendor_manifest() -> Option<VendorManifest> {
    EMBEDDED_STATIC
        .get()?
        .0
        .get_file(VENDOR_MANIFEST_FILE)
        .and_then(include_dir::File::contents_utf8)
        .and_then(|s| serde_json::from_str(s).ok())
}

/// Render a `<script>` tag for a vendored JS dependency.
///
/// Resolves the asset URL against the app's own manifest (fingerprinted in
/// release, plain in dev) and emits `integrity` + `crossorigin="anonymous"`
/// for SRI. Never the framework's compiled copy: the pinned `integrity` hash
/// describes the vendored file in `static/`, not the framework's bytes.
#[cfg(feature = "maud")]
fn render_javascript_tag(asset: &VendorAsset) -> maud::Html {
    maud::html! {
        script
            src=(app_asset_url(&asset.file))
            integrity=(asset.integrity)
            crossorigin="anonymous"
            {}
    }
}

/// Render a `<script>` tag for a named vendored JS dependency.
///
/// Looks up `name` in `static/.autumn-assets.json` and emits:
/// ```html
/// <script src="{url}" integrity="{sri}" crossorigin="anonymous"></script>
/// ```
/// where `{url}` is fingerprinted in release builds and plain in dev.
///
/// When `name` is not found in the manifest the helper logs a `tracing::warn!`
/// and returns a visible HTML comment so the gap is discoverable in View Source.
/// In debug builds a `<script>console.error(…)</script>` is also emitted so the
/// error appears in the browser `DevTools` console.
///
/// # Example
///
/// ```rust,ignore
/// use autumn_web::prelude::*;
///
/// html! {
///     head {
///         (javascript_include_tag("htmx"))
///     }
/// }
/// ```
#[cfg(feature = "maud")]
#[must_use]
#[allow(clippy::option_if_let_else)] // side-effecting else branch makes map_or_else harder to read
pub fn javascript_include_tag(name: &str) -> maud::Html {
    if let Some(asset) = load_vendor_manifest().and_then(|m| m.assets.get(name)) {
        render_javascript_tag(asset)
    } else {
        tracing::warn!(
            asset = name,
            "javascript_include_tag: asset not found in {}; \
             run `autumn assets add {name}@<version>` to pin it",
            VENDOR_MANIFEST_FILE,
        );
        missing_asset_markup(name)
    }
}

/// Diagnostic markup returned when [`javascript_include_tag`] cannot find a
/// named asset.  Always contains an HTML comment visible in View Source; in
/// debug builds also fires `console.error` so `DevTools` catches the gap early.
#[cfg(feature = "maud")]
fn missing_asset_markup(name: &str) -> maud::Html {
    let comment = format!(
        "<!-- autumn: asset '{name}' not found in {VENDOR_MANIFEST_FILE}; \
         run `autumn assets add {name}@<version>` -->"
    );
    if cfg!(debug_assertions) {
        let console_err = format!(
            "console.error('[autumn] asset not found: {name} \
             \u{2014} run autumn assets add {name}@<version>');"
        );
        maud::html! {
            (maud::Html::from_already_escaped(comment))
            script { (maud::Html::from_already_escaped(console_err)) }
        }
    } else {
        maud::html! { (maud::Html::from_already_escaped(comment)) }
    }
}

// ── Embedded assets (feature = "embed-assets") ──────────────────────────────
//
// Once `AppBuilder::embedded_static` registers a dir, URLs resolve against the manifest baked into
// the binary and `/static/*` serves the embedded bytes, so manifest and files cannot drift. This
// holds in debug builds too; dev builds never register a dir and keep serving from disk.

/// A `static/` directory embedded into the binary at compile time.
///
/// Produced by [`embed_static!`](crate::embed_static) and handed to
/// [`AppBuilder::embedded_static`](crate::app::AppBuilder::embedded_static).
#[cfg(feature = "embed-assets")]
#[derive(Clone, Copy)]
pub struct EmbeddedStaticDir(pub &'static include_dir::Dir<'static>);

#[cfg(feature = "embed-assets")]
impl std::fmt::Debug for EmbeddedStaticDir {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmbeddedStaticDir")
            .field("path", &self.0.path())
            .finish()
    }
}

#[cfg(feature = "embed-assets")]
static EMBEDDED_STATIC: OnceLock<EmbeddedStaticDir> = OnceLock::new();

#[cfg(feature = "embed-assets")]
static EMBEDDED_MANIFEST: OnceLock<Option<AssetManifest>> = OnceLock::new();

/// Register the embedded `static/` tree as the process-wide asset source.
///
/// Parses the embedded `.autumn-manifest.json` so [`asset_url`] and
/// [`is_manifest_asset`] resolve against it. Called by the framework during
/// `AppBuilder::run` before the router is built; calling it more than once is a
/// no-op (the first registration wins).
#[cfg(feature = "embed-assets")]
pub fn register_embedded_static(dir: EmbeddedStaticDir) {
    let _ = EMBEDDED_STATIC.set(dir);
    let _ = EMBEDDED_MANIFEST.set(
        dir.0
            .get_file(ASSET_MANIFEST_FILE)
            .and_then(include_dir::File::contents_utf8)
            .and_then(AssetManifest::parse),
    );
}

/// The registered embedded `static/` dir, if [`register_embedded_static`] ran.
#[cfg(feature = "embed-assets")]
#[must_use]
pub fn embedded_static_dir() -> Option<EmbeddedStaticDir> {
    EMBEDDED_STATIC.get().copied()
}

/// Look up a logical asset path in the embedded manifest, returning the
/// fingerprinted path when present.
#[cfg(feature = "embed-assets")]
fn embedded_manifest_lookup(path: &str) -> Option<String> {
    EMBEDDED_MANIFEST.get()?.as_ref()?.files.get(path).cloned()
}

/// `true` if `rel_path` is a fingerprinted value in the embedded manifest.
#[cfg(feature = "embed-assets")]
fn embedded_is_manifest_asset(rel_path: &str) -> bool {
    EMBEDDED_MANIFEST
        .get()
        .and_then(Option::as_ref)
        .is_some_and(|m| m.is_fingerprinted(rel_path))
}

/// Return the URL for a static asset, fingerprinted in release builds.
///
/// - **Debug builds** (`cargo run` / `autumn dev`): returns `/static/{path}`
///   with no manifest lookup so edits are always visible immediately.
/// - **Release builds** (`cargo build --release`): looks up `path` in the
///   manifest produced by `autumn build --release` and returns the
///   content-hashed URL (e.g. `/static/css/autumn.a1b2c3d4.css`).
///   Falls back to `/static/{path}` when the manifest is absent or the path
///   is not listed, so the app keeps serving without fingerprinted assets.
/// - **Files compiled into a crate** get their content-hashed URL in every
///   build profile, because their hash comes from the compiled bytes:
///   - `_plugins/<namespace>/<file>` names a file in a
///     [`PluginAssets`] bundle installed with
///     [`AppBuilder::plugin_assets`](crate::app::AppBuilder::plugin_assets).
///   - `js/htmx.min.js`, `js/sse.js`, `js/idiomorph.min.js`,
///     `js/autumn-htmx-csrf.js` and `js/autumn-widgets.js` name the
///     framework's own scripts (htmx steps aside when the app pins its own
///     copy with `autumn assets add htmx@…`).
///
/// # Example
///
/// ```rust,ignore
/// link rel="stylesheet" href=(asset_url("css/autumn.css"));
/// // debug:   /static/css/autumn.css
/// // release: /static/css/autumn.a1b2c3d4.css
///
/// script src=(asset_url("js/htmx.min.js")) {}
/// // always:  /static/js/htmx.min.<hash>.js
///
/// script src=(asset_url("_plugins/motion/init.js")) {}
/// // always:  /static/_plugins/motion/init.<hash>.js
/// ```
#[must_use]
pub fn asset_url(path: &str) -> String {
    // Files compiled into a crate (plugin bundles under `_plugins/<ns>/`, and
    // the framework's own scripts) carry a fingerprint derived from their
    // bytes, which is valid in every build profile and wins over any manifest.
    compiled_asset_url(path).unwrap_or_else(|| app_asset_url(path))
}

/// [`asset_url`] as an [`autumn_ui::AssetUrls`], for markup from a UI crate.
///
/// autumn-ui markup names each file by its served path
/// (`"/static/css/app.css"`). This gives the URL [`asset_url`] gives for it:
///
/// - A framework script or a plugin bundle file gets its content-hashed URL
///   in every build profile.
/// - An app file gets its content-hashed URL when the build reads a manifest:
///   a release build, or a build with an embedded `static/` tree. In any other
///   debug build it keeps its bare path, so an edit shows at once.
/// - A path outside `/static/` comes back as it is.
///
/// ```rust
/// use autumn_ui::AssetUrls as _;
/// use autumn_web::assets::Fingerprinted;
///
/// assert_eq!(Fingerprinted.url("/_autumn/ui/x"), "/_autumn/ui/x");
///
/// // An app file that no manifest lists keeps its bare path.
/// assert_eq!(Fingerprinted.url("/static/css/app.css"), "/static/css/app.css");
///
/// // A framework script is hashed in every build profile.
/// # #[cfg(feature = "htmx")]
/// assert_ne!(
///     Fingerprinted.url(autumn_web::htmx::HTMX_JS_PATH),
///     autumn_web::htmx::HTMX_JS_PATH,
/// );
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct Fingerprinted;

impl autumn_ui::AssetUrls for Fingerprinted {
    fn url(&self, path: &'static str) -> String {
        path.strip_prefix("/static/")
            .map_or_else(|| path.to_owned(), asset_url)
    }
}

/// Set by `autumn build` to a file path: the app writes [`asset_map`] there
/// and exits. The edge capsule bakes that file in.
pub const DUMP_ASSET_MAP_ENV: &str = "AUTUMN_DUMP_ASSET_MAP";

/// Every served asset path this process gives a URL other than its bare path,
/// with that URL, as [`Fingerprinted`] gives it.
///
/// It reads the app's manifest (in release builds, or the embedded one), the
/// framework scripts and each registered plugin bundle. A path that is not in
/// the map keeps its bare path, as [`asset_url`] gives it. So an
/// [`autumn_ui::AssetMap`] built from this answers each path as this process
/// does.
#[must_use]
pub fn asset_map() -> autumn_ui::AssetMap {
    let mut served: Vec<String> = plugin::registered_plain_urls();
    served.extend(
        crate::framework_scripts::FRAMEWORK_SCRIPTS
            .iter()
            .map(|asset| asset.plain_url().to_owned()),
    );
    served.extend(
        app_manifest_paths()
            .into_iter()
            .map(|rel| format!("/static/{rel}")),
    );

    let mut map = autumn_ui::AssetMap::new();
    for path in served {
        let Some(rel) = path.strip_prefix("/static/") else {
            continue;
        };
        let url = asset_url(rel);
        if url != path {
            // A path with a tab or a line end cannot be in a map. Such a
            // path keeps its bare URL on the edge, and the route that links
            // it shows a divergence in conformance.
            let _ = map.insert(path, url);
        }
    }
    map
}

/// The logical paths of the app's own manifest, when this build reads one.
// A debug build without `embed-assets` reads no manifest, so the body is
// const there and not in the other builds.
#[allow(clippy::missing_const_for_fn)]
fn app_manifest_paths() -> Vec<String> {
    #[cfg(feature = "embed-assets")]
    {
        if embedded_static_dir().is_some() {
            return EMBEDDED_MANIFEST
                .get()
                .and_then(Option::as_ref)
                .map(|m| m.files.keys().cloned().collect())
                .unwrap_or_default();
        }
    }
    #[cfg(not(debug_assertions))]
    {
        load_manifest()
            .as_ref()
            .map(|m| m.files.keys().cloned().collect())
            .unwrap_or_default()
    }
    #[cfg(debug_assertions)]
    {
        Vec::new()
    }
}

/// [`asset_url`] for a file in the app's own `static/` tree: the manifest
/// lookup alone, without the compiled-asset lookup.
fn app_asset_url(path: &str) -> String {
    // With an embedded tree, a manifest miss means the asset is not fingerprinted. Never fall
    // through to a disk manifest: it could name a hashed file that was never baked in.
    #[cfg(feature = "embed-assets")]
    {
        if embedded_static_dir().is_some() {
            return embedded_manifest_lookup(path)
                .map_or_else(|| format!("/static/{path}"), |fp| format!("/static/{fp}"));
        }
    }
    #[cfg(debug_assertions)]
    {
        format!("/static/{path}")
    }
    #[cfg(not(debug_assertions))]
    {
        if let Some(manifest) = load_manifest() {
            if let Some(fingerprinted) = manifest.files.get(path) {
                return format!("/static/{fingerprinted}");
            }
        }
        format!("/static/{path}")
    }
}

/// Returns `true` if `rel_path` (the portion of the URL after `/static/`) is
/// listed as a fingerprinted value in the release asset manifest.
///
/// Gating the `immutable` cache header on manifest membership rather than
/// filename pattern alone ensures that user-authored assets whose names
/// happen to match `<stem>.<8hex>.<ext>` (e.g. `vendor.deadbeef.js`) are
/// never given a year-long cache lifetime.
///
/// Always returns `false` in debug builds — the manifest does not exist there.
// Not `const fn`: the body branches on build profile/feature, and the
// release/embedded arms perform non-const lookups.
#[allow(clippy::missing_const_for_fn)]
pub(crate) fn is_manifest_asset(rel_path: &str) -> bool {
    if is_compiled_fingerprint(rel_path) {
        return true;
    }
    // With an embedded tree, its manifest alone decides immutability, in debug builds too.
    #[cfg(feature = "embed-assets")]
    {
        if embedded_static_dir().is_some() {
            return embedded_is_manifest_asset(rel_path);
        }
    }
    #[cfg(not(debug_assertions))]
    {
        load_manifest()
            .as_ref()
            .is_some_and(|m| m.is_fingerprinted(rel_path))
    }
    #[cfg(debug_assertions)]
    {
        let _ = rel_path;
        false
    }
}

/// The fingerprinted URL of a file compiled into a crate: a registered plugin
/// bundle's file (`_plugins/<ns>/<path>`) or one of the framework's own
/// scripts (`js/htmx.min.js`, …).
fn compiled_asset_url(path: &str) -> Option<String> {
    if let Some(url) = plugin::resolve_registered_url(path) {
        return Some(url);
    }
    if let Some(asset) = crate::framework_scripts::framework_script(path) {
        return Some(asset.url().to_owned());
    }
    None
}

/// `true` when `rel_path` is the fingerprinted path of a file compiled into a
/// crate. See [`compiled_asset_url`].
fn is_compiled_fingerprint(rel_path: &str) -> bool {
    if plugin::is_registered_fingerprint(rel_path) {
        return true;
    }
    if crate::framework_scripts::is_framework_script_fingerprint(rel_path) {
        return true;
    }
    false
}

/// Returns `true` if the URI path segment looks like a fingerprinted asset
/// by filename convention (`<stem>.<8-hex-chars>.<ext>`).
///
/// Only used in tests; the cache middleware uses [`is_manifest_asset`] for
/// production cache decisions.
#[cfg(test)]
pub(crate) fn is_fingerprinted_path(uri_path: &str) -> bool {
    let filename = uri_path.rsplit('/').next().unwrap_or("");
    let parts: Vec<&str> = filename.split('.').collect();
    if parts.len() < 3 {
        return false;
    }
    let hash_candidate = parts[parts.len() - 2];
    hash_candidate.len() == 8
        && hash_candidate
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Cache-control policy for `/static/*` responses.
///
/// Fingerprinted assets (members of the manifest, embedded or on-disk) get a
/// year-long `immutable` lifetime; everything else gets `must-revalidate` so
/// returning visitors always pick up the latest file after a deploy. Manifest
/// membership — rather than filename pattern — gates the `immutable` policy so a
/// user-authored `vendor.deadbeef.js` is never frozen for a year.
///
/// Applied as a middleware layer over both the on-disk (`ServeDir`) and the
/// embedded static-serving paths so the policy is identical regardless of where
/// the bytes come from.
pub async fn asset_cache_control(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let header = cache_control_for_request(&req);
    let mut resp = next.run(req).await;
    apply_cache_control(&mut resp, header);
    resp
}

/// `Cache-Control` value a `/static/...` request's successful response should
/// carry, or `None` for any request that is not a static-asset request.
///
/// Resolved from the request *before* the response exists so the decision costs
/// no allocation: the old form owned the path in a `String` for the whole
/// downstream call, purely to re-read it afterwards.
///
/// One consequence of resolving up front: [`is_manifest_asset`] now runs for
/// every `/static/...` request rather than only for successful ones, so a `404`
/// for a missing asset can be the call that populates the process-lifetime
/// manifest `OnceLock`. The manifest is written by `autumn build` before the
/// server starts and never changes while it runs, so *which* request warms it
/// is not observable; non-asset requests are unaffected either way, since
/// `strip_prefix` returns `None` before any manifest lookup happens.
fn cache_control_for_request<B>(req: &axum::http::Request<B>) -> Option<&'static str> {
    req.uri().path().strip_prefix("/static/").map(|rel| {
        if is_manifest_asset(rel) {
            "public, max-age=31536000, immutable"
        } else {
            "public, max-age=0, must-revalidate"
        }
    })
}

/// Stamp `header` onto `resp` when the request was for a static asset and the
/// response succeeded. Shared by [`asset_cache_control`] and
/// [`AssetCacheControlFuture`] so the two forms cannot drift.
fn apply_cache_control<B>(resp: &mut axum::http::Response<B>, header: Option<&'static str>) {
    if let Some(header) = header
        && resp.status().is_success()
    {
        resp.headers_mut().insert(
            http::header::CACHE_CONTROL,
            http::HeaderValue::from_static(header),
        );
    }
}

/// Tower [`Layer`](tower::Layer) form of [`asset_cache_control`], used by the
/// framework's ingress stack.
///
/// The `axum::middleware::from_fn` this replaces cost a `Box::pin` of the
/// wrapped async block on every request — every request in the app, not just
/// requests for `/static/...`, because this layer is applied globally — plus a
/// deep clone of the erased service beneath it and a `String` clone of the
/// request path (issue #2214). None of that survives here: the header is a
/// `&'static str` decided up front and the future is the inner service's own.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AssetCacheControlLayer;

impl<S> tower::Layer<S> for AssetCacheControlLayer {
    type Service = AssetCacheControlService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        AssetCacheControlService { inner }
    }
}

/// Tower [`Service`](tower::Service) produced by [`AssetCacheControlLayer`].
#[derive(Clone, Debug)]
pub(crate) struct AssetCacheControlService<S> {
    inner: S,
}

impl<S, ReqBody, ResBody> tower::Service<axum::http::Request<ReqBody>>
    for AssetCacheControlService<S>
where
    S: tower::Service<axum::http::Request<ReqBody>, Response = axum::http::Response<ResBody>>,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = AssetCacheControlFuture<S::Future>;

    fn poll_ready(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: axum::http::Request<ReqBody>) -> Self::Future {
        AssetCacheControlFuture {
            header: cache_control_for_request(&req),
            inner: self.inner.call(req),
        }
    }
}

pin_project_lite::pin_project! {
    /// Future returned by [`AssetCacheControlService`]: the inner service's own
    /// future plus the `&'static str` header to stamp on its response.
    pub(crate) struct AssetCacheControlFuture<F> {
        #[pin]
        inner: F,
        header: Option<&'static str>,
    }
}

impl<F, ResBody, E> std::future::Future for AssetCacheControlFuture<F>
where
    F: std::future::Future<Output = Result<axum::http::Response<ResBody>, E>>,
{
    type Output = Result<axum::http::Response<ResBody>, E>;

    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let this = self.project();
        let mut response = std::task::ready!(this.inner.poll(cx))?;
        apply_cache_control(&mut response, *this.header);
        std::task::Poll::Ready(Ok(response))
    }
}

/// Best-effort `Content-Type` for a static/embedded asset, derived from its
/// extension. Covers the closed set of asset types Autumn apps ship; unknown
/// extensions fall back to `application/octet-stream`.
///
/// Used both by the embedded-asset serving path and by the static-first
/// (SSG/ISR) middleware, which serves manifest-backed files from `dist/` and
/// needs an accurate MIME type so the response compression layer only encodes
/// compressible content types (and skips binary assets).
#[must_use]
pub(crate) fn content_type_for(path: &str) -> &'static str {
    content_type_for_opt(path).unwrap_or("application/octet-stream")
}

/// Like [`content_type_for`], but returns `Some(mime)` **only** when the final
/// path segment carries a *recognized* asset extension, and `None` otherwise
/// (extensionless input, or an extension not in the closed asset set).
///
/// This lets callers distinguish "the route names a real asset type" from "no
/// idea, fall back to octet-stream". The static-first middleware relies on that
/// distinction: a generated page whose slug merely *contains* a dot
/// (`/posts/release.v1`, `/users/alice@example.com`) has an unrecognized
/// trailing extension, so it returns `None` here and the caller derives the
/// MIME from the served `index.html` file instead of mislabeling HTML as
/// `application/octet-stream`.
///
/// Only the last `/`-delimited segment's extension is inspected, so dotted
/// *ancestor* directories never affect the result.
#[must_use]
pub(crate) fn content_type_for_opt(path: &str) -> Option<&'static str> {
    // Lowercase the extension into a small stack buffer (extensions are short
    // and ASCII) to avoid a per-request heap allocation on the serving path.
    let raw = path
        .rsplit('/')
        .next()
        .unwrap_or("")
        .rsplit_once('.')
        .map_or("", |(_, e)| e);
    let mut buf = [0u8; 8];
    let ext = if raw.is_ascii() && raw.len() <= buf.len() {
        buf[..raw.len()].copy_from_slice(raw.as_bytes());
        buf[..raw.len()].make_ascii_lowercase();
        std::str::from_utf8(&buf[..raw.len()]).unwrap_or("")
    } else {
        "" // unknown long/non-ASCII extension → unrecognized
    };
    let mime = match ext {
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" | "map" => "application/json",
        "html" | "htm" => "text/html; charset=utf-8",
        "txt" => "text/plain; charset=utf-8",
        "xml" => "application/xml",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        _ => return None,
    };
    Some(mime)
}

/// Process-wide cache of computed embedded-asset `ETag`s, keyed by the stable
/// `&'static` byte pointer of the asset's contents.
///
/// SHA-256-hashing a whole asset on every request is a hot-path CPU cost for
/// large full `GET`s. Embedded asset bytes are `&'static`, so their start
/// pointer is a stable per-asset identity for the process lifetime — memoizing
/// the tag against it computes the hash once per asset and reuses it thereafter.
/// Two empty assets can share a pointer, but their content hash is identical, so
/// a collision still returns the correct tag.
#[cfg(feature = "embed-assets")]
static EMBEDDED_ETAG_CACHE: OnceLock<RwLock<HashMap<usize, crate::etag::ETag>>> = OnceLock::new();

/// Return the strong content-hash `ETag` for an embedded asset, computing it on
/// the first serve and reusing the cached value thereafter.
///
/// Preserves the exact tag value/format produced by [`embedded_etag`] so
/// `If-Range` validation is unchanged.
#[cfg(feature = "embed-assets")]
fn embedded_etag_cached(bytes: &[u8]) -> crate::etag::ETag {
    let key = bytes.as_ptr() as usize;
    let cache = EMBEDDED_ETAG_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    if let Some(etag) = cache
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
    {
        return etag.clone();
    }
    let etag = embedded_etag(bytes);
    cache
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key, etag.clone());
    etag
}

/// Derive a stable **strong** `ETag` from an embedded asset's bytes.
///
/// A content hash gives embedded assets a meaningful `If-Range` (and
/// conditional-GET) validator: the tag changes only when the bytes change, so a
/// client's cached range stays valid across restarts of the same binary.
#[cfg(feature = "embed-assets")]
fn embedded_etag(bytes: &[u8]) -> crate::etag::ETag {
    use sha2::{Digest as _, Sha256};
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        hex.push(HEX[(b >> 4) as usize] as char);
        hex.push(HEX[(b & 0x0f) as usize] as char);
    }
    crate::etag::ETag::strong(hex)
}

/// Serve a single file from the registered embedded `static/` tree.
///
/// Returns `404` for path-traversal attempts, the framework manifest
/// (`.autumn-manifest.json`, which must never be exposed), missing files, or
/// when no embedded dir is registered. Other files — including legitimate
/// dotfile assets — are served, matching the on-disk `ServeDir` behavior.
///
/// Honours HTTP `Range` requests (RFC 7233) via [`crate::range`]: a satisfiable
/// `Range` yields `206 Partial Content` with `Content-Range`, an unsatisfiable
/// one yields `416`, and every response advertises `Accept-Ranges: bytes`. A
/// strong content-hash `ETag` gates `If-Range`.
#[cfg(feature = "embed-assets")]
fn embedded_response(rel_path: &str, req_headers: &http::HeaderMap) -> axum::response::Response {
    use axum::response::IntoResponse;

    let is_traversal = rel_path
        .split('/')
        .any(|seg| seg.is_empty() || seg == "." || seg == "..");
    let is_manifest = rel_path
        .rsplit('/')
        .next()
        .is_some_and(|name| name == ASSET_MANIFEST_FILE || name == VENDOR_MANIFEST_FILE);
    if is_traversal || is_manifest {
        return http::StatusCode::NOT_FOUND.into_response();
    }
    let Some(dir) = embedded_static_dir() else {
        return http::StatusCode::NOT_FOUND.into_response();
    };
    dir.0.get_file(rel_path).map_or_else(
        || http::StatusCode::NOT_FOUND.into_response(),
        |file| {
            // `contents()` is `&'static [u8]`; wrap it without a per-request
            // copy so a full response still serves the static bytes directly.
            let bytes = bytes::Bytes::from_static(file.contents());
            let total = bytes.len() as u64;
            let etag = embedded_etag_cached(&bytes);
            let validator = crate::range::Validator::new().with_etag(&etag);
            let resolution = crate::range::resolve(req_headers, total, Some(validator));
            let mut response = crate::range::partial_bytes_response(&resolution, bytes);
            let headers = response.headers_mut();
            headers.insert(
                http::header::CONTENT_TYPE,
                http::HeaderValue::from_static(content_type_for(rel_path)),
            );
            headers.insert(http::header::ETAG, etag.header_value());
            response
        },
    )
}

/// Axum handler serving `/static/{*path}` from the embedded tree.
///
/// Takes the request and borrows its headers: the `HeaderMap` extractor would
/// clone every header just to be read here.
#[cfg(feature = "embed-assets")]
pub(crate) async fn serve_embedded(
    axum::extract::Path(path): axum::extract::Path<String>,
    request: axum::extract::Request,
) -> axum::response::Response {
    embedded_response(&path, request.headers())
}

/// A standalone router that serves `/static/*` from the registered embedded
/// tree with the [`asset_cache_control`] policy applied.
///
/// The framework wires the embedded handler directly into the typed
/// application router; this helper exposes the same serving behavior as a
/// self-contained `Router` for tests and embedding into custom setups.
#[cfg(feature = "embed-assets")]
pub fn embedded_static_router() -> axum::Router {
    axum::Router::new()
        .route("/static/{*path}", axum::routing::get(serve_embedded))
        .layer(AssetCacheControlLayer)
}

/// Test support: tells whether a handler held a second copy of the request's
/// header values while it ran.
///
/// A request from [`request`](header_probe::request) carries one header whose
/// value shares a reference-counted buffer with a probe kept in the request's
/// extensions. The probe is dropped with the request, after the request's own
/// header map (`http` declares `headers` before `extensions`), and records
/// whether its handle on the buffer was the last one. A handler that took the
/// header map by value still holds its copy at that moment, so the buffer is
/// still shared; a handler that borrowed the request's map leaves none.
#[cfg(test)]
mod header_probe {
    use std::sync::{Arc, Mutex, PoisonError};

    use axum::body::Body;

    /// What the probes of one request saw, in drop order.
    #[derive(Clone, Default)]
    pub(super) struct Observed(Arc<Mutex<Vec<bool>>>);

    impl Observed {
        /// One entry per dropped request: `true` when nothing but the request
        /// itself held the probed header value.
        pub(super) fn take(&self) -> Vec<bool> {
            std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
        }
    }

    #[derive(Clone)]
    struct Probe {
        value: bytes::Bytes,
        observed: Observed,
    }

    impl Drop for Probe {
        fn drop(&mut self) {
            self.observed
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(self.value.is_unique());
        }
    }

    /// A bodyless `GET uri` carrying the probed header.
    pub(super) fn request(uri: &str) -> (http::Request<Body>, Observed) {
        let observed = Observed::default();
        let value = bytes::Bytes::copy_from_slice(b"probe");
        let header =
            http::HeaderValue::from_maybe_shared(value.clone()).expect("a valid header value");
        let mut request = http::Request::builder()
            .uri(uri)
            .header("x-header-probe", header)
            .body(Body::empty())
            .expect("request builds");
        request.extensions_mut().insert(Probe {
            value,
            observed: observed.clone(),
        });
        (request, observed)
    }

    #[test]
    fn a_request_dropped_whole_held_the_only_copy() {
        let (request, observed) = request("/");
        drop(request);
        assert_eq!(observed.take(), [true]);
    }

    #[test]
    fn a_header_map_that_outlives_the_request_is_seen() {
        let (request, observed) = request("/");
        let copy = request.headers().clone();
        drop(request);
        assert_eq!(observed.take(), [false]);
        drop(copy);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The embedded handler reads the request's own header map; it does not
    /// take a copy of every header to do so. Whether a tree is registered is
    /// process-wide state, so the status is not asserted: the handler runs
    /// for this path either way.
    #[cfg(feature = "embed-assets")]
    #[tokio::test]
    async fn the_embedded_handler_does_not_copy_the_request_headers() {
        use tower::ServiceExt as _;

        let (request, observed) = header_probe::request("/static/css/app.css");
        let _response = embedded_static_router()
            .oneshot(request)
            .await
            .expect("infallible");
        assert_eq!(observed.take(), [true]);
    }

    #[test]
    fn asset_url_returns_static_prefix() {
        let url = asset_url("css/autumn.css");
        assert!(
            url.starts_with("/static/"),
            "url must have /static/ prefix: {url}"
        );
        assert!(
            url.contains("autumn.css"),
            "url must contain asset name: {url}"
        );
    }

    #[test]
    fn fingerprinted_path_detected() {
        assert!(is_fingerprinted_path("/static/css/autumn.a1b2c3d4.css"));
        assert!(is_fingerprinted_path("/static/js/app.00000000.js"));
        assert!(is_fingerprinted_path("/static/img/logo.deadbeef.png"));
    }

    #[test]
    fn non_fingerprinted_paths_rejected() {
        assert!(!is_fingerprinted_path("/static/css/autumn.css"));
        assert!(!is_fingerprinted_path("/static/js/htmx.min.js"));
        assert!(!is_fingerprinted_path("/static/img/logo.png"));
        // Hash too short
        assert!(!is_fingerprinted_path("/static/css/autumn.abc.css"));
        // Hash too long
        assert!(!is_fingerprinted_path("/static/css/autumn.a1b2c3d4e5.css"));
        // Hash contains uppercase (not hex-lowercase)
        assert!(!is_fingerprinted_path("/static/css/autumn.A1B2C3D4.css"));
        // No extension
        assert!(!is_fingerprinted_path("/static/file.a1b2c3d4"));
    }

    #[cfg(feature = "maud")]
    #[test]
    fn vendor_manifest_parses_json() {
        let json = r#"{
            "version": "1",
            "assets": {
                "htmx": {
                    "version": "2.0.4",
                    "source": "https://cdn.jsdelivr.net/npm/htmx.org@2.0.4/dist/htmx.min.js",
                    "file": "js/htmx.min.js",
                    "integrity": "sha384-testintegrityhash"
                }
            }
        }"#;
        let manifest: VendorManifest = serde_json::from_str(json).unwrap();
        assert_eq!(manifest.version, "1");
        let htmx = manifest.assets.get("htmx").unwrap();
        assert_eq!(htmx.version, "2.0.4");
        assert_eq!(htmx.file, "js/htmx.min.js");
        assert_eq!(htmx.integrity, "sha384-testintegrityhash");
    }

    #[cfg(feature = "maud")]
    #[test]
    fn render_javascript_tag_has_src_integrity_crossorigin() {
        let asset = VendorAsset {
            version: "2.0.4".into(),
            source: "https://cdn.jsdelivr.net/npm/htmx.org@2.0.4/dist/htmx.min.js".into(),
            file: "js/htmx.min.js".into(),
            integrity: "sha384-abc123".into(),
        };
        let markup = render_javascript_tag(&asset);
        let html = markup.into_string();
        assert!(
            html.contains("src=\"/static/js/htmx.min.js\""),
            "missing src: {html}"
        );
        assert!(
            html.contains("integrity=\"sha384-abc123\""),
            "missing integrity: {html}"
        );
        assert!(
            html.contains("crossorigin=\"anonymous\""),
            "missing crossorigin: {html}"
        );
    }

    #[cfg(feature = "maud")]
    #[test]
    fn javascript_include_tag_unknown_name_returns_diagnostic_comment() {
        let markup = javascript_include_tag("__nonexistent_pkg__");
        let html = markup.into_string();
        assert!(
            html.contains("<!-- autumn: asset '__nonexistent_pkg__' not found"),
            "expected HTML comment diagnostic for unknown asset, got: {html}"
        );
    }

    #[cfg(feature = "embed-assets")]
    #[test]
    fn content_type_covers_common_assets() {
        assert_eq!(content_type_for("css/app.css"), "text/css; charset=utf-8");
        assert_eq!(
            content_type_for("js/app.js"),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(content_type_for("img/logo.svg"), "image/svg+xml");
        assert_eq!(content_type_for("img/logo.png"), "image/png");
        assert_eq!(content_type_for("fonts/inter.woff2"), "font/woff2");
        assert_eq!(content_type_for("favicon.ico"), "image/x-icon");
        assert_eq!(content_type_for("data.bin"), "application/octet-stream");
        assert_eq!(content_type_for("LICENSE"), "application/octet-stream");
    }

    /// Manifest membership is exact byte equality against a fingerprinted
    /// value: logical keys, prefixes, case and normalisation variants do not
    /// count unless they are themselves a value.
    #[cfg(any(not(debug_assertions), feature = "embed-assets"))]
    #[test]
    fn manifest_membership_is_exact_value_equality() {
        let manifest = AssetManifest::parse(
            r#"{"files": {
                "css/app.css": "css/app.0123abcd.css",
                "css/dup.css": "css/app.0123abcd.css",
                "js/café.js": "js/café.89abcdef.js",
                "blank": ""
            }, "fingerprinted": ["js/injected.js"]}"#,
        )
        .expect("a valid manifest");
        assert!(manifest.is_fingerprinted("css/app.0123abcd.css"));
        assert!(manifest.is_fingerprinted("js/caf\u{e9}.89abcdef.js"));
        assert!(manifest.is_fingerprinted(""));
        assert!(!manifest.is_fingerprinted("css/app.css"));
        assert!(!manifest.is_fingerprinted("css/app.0123abcd"));
        assert!(!manifest.is_fingerprinted("CSS/app.0123abcd.css"));
        assert!(!manifest.is_fingerprinted("js/cafe\u{301}.89abcdef.js"));
        assert!(!manifest.is_fingerprinted("/css/app.0123abcd.css"));
        // The set is built from the file map, never read from the JSON.
        assert!(!manifest.is_fingerprinted("js/injected.js"));

        assert!(AssetManifest::parse("").is_none());
        assert!(AssetManifest::parse("{}").is_none());
        assert!(AssetManifest::parse(r#"{"files": ["a"]}"#).is_none());
        let empty = AssetManifest::parse(r#"{"files": {}}"#).expect("a valid manifest");
        assert!(!empty.is_fingerprinted(""));
    }

    #[cfg(any(not(debug_assertions), feature = "embed-assets"))]
    proptest::proptest! {
        /// A parsed manifest answers membership exactly as a scan of its
        /// values does, for any manifest and any probe, including probes
        /// drawn from its own keys and values.
        #[test]
        fn manifest_membership_matches_a_scan_of_the_values(
            files in proptest::collection::hash_map("[a-c\u{e9}/.]{0,4}", "[a-c\u{e9}/.]{0,4}", 0..12),
            probes in proptest::collection::vec("[a-c\u{e9}/.]{0,4}", 0..12),
        ) {
            let json = serde_json::json!({ "files": &files }).to_string();
            let manifest = AssetManifest::parse(&json).expect("a valid manifest");
            for probe in probes.iter().chain(files.keys()).chain(files.values()) {
                proptest::prop_assert_eq!(
                    manifest.is_fingerprinted(probe),
                    files.values().any(|value| value == probe),
                    "{:?}", probe
                );
            }
        }
    }
}

/// Direct coverage for [`AssetCacheControlService`] (issue #2214).
///
/// The framework's ingress installs the *layer*; the retained
/// [`asset_cache_control`] `async fn` is what every pre-existing test exercises.
/// An end-to-end test cannot cover the layer under default features either: the
/// `/static` route is a `ServeDir` over a `static/` directory this crate does
/// not ship, so every `/static/...` request in the test suite 404s and the
/// success branch — the entire point of this middleware — is never reached.
/// Driving the service directly over a stub inner service closes that.
#[cfg(test)]
mod cache_control_service_tests {
    use super::{AssetCacheControlLayer, cache_control_for_request};
    use axum::body::Body;
    use axum::http::{Request, Response, StatusCode};
    use tower::{Layer, Service, ServiceExt};

    const REVALIDATE: &str = "public, max-age=0, must-revalidate";

    /// Inner service that answers every request with `status` and no
    /// `Cache-Control`, so any header on the way out came from the layer.
    fn responder(
        status: StatusCode,
    ) -> impl Service<Request<Body>, Response = Response<Body>, Error = std::convert::Infallible> + Clone
    {
        tower::service_fn(move |_req: Request<Body>| async move {
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(status)
                    .body(Body::empty())
                    .expect("response builds"),
            )
        })
    }

    /// `#[allow(future_not_send)]`: `tower::service_fn`'s closure is not
    /// `Sync`, so this helper's future is `!Send`. It only ever runs on a
    /// `#[tokio::test]` current-thread runtime, which never moves it.
    #[allow(clippy::future_not_send)]
    async fn cache_control_for(path: &str, status: StatusCode) -> Option<String> {
        let service = AssetCacheControlLayer.layer(responder(status));
        let response = service
            .oneshot(
                Request::builder()
                    .uri(path)
                    .body(Body::empty())
                    .expect("request builds"),
            )
            .await
            .expect("infallible");
        response
            .headers()
            .get(http::header::CACHE_CONTROL)
            .map(|v| v.to_str().expect("ascii header").to_owned())
    }

    #[tokio::test]
    async fn stamps_successful_static_responses() {
        // Debug builds have no fingerprint manifest, so every asset is the
        // revalidate (non-immutable) case.
        assert_eq!(
            cache_control_for("/static/css/app.css", StatusCode::OK).await,
            Some(REVALIDATE.to_owned()),
        );
    }

    #[tokio::test]
    async fn leaves_non_static_routes_alone() {
        assert_eq!(cache_control_for("/ping", StatusCode::OK).await, None);
        // The predicate is a `/static/` prefix, so `/static` alone is not an asset path.
        assert_eq!(cache_control_for("/static", StatusCode::OK).await, None);
        assert_eq!(cache_control_for("/staticky/x", StatusCode::OK).await, None);
    }

    #[tokio::test]
    async fn leaves_unsuccessful_static_responses_alone() {
        for status in [
            StatusCode::NOT_FOUND,
            StatusCode::FOUND,
            StatusCode::INTERNAL_SERVER_ERROR,
        ] {
            assert_eq!(
                cache_control_for("/static/css/app.css", status).await,
                None,
                "only a successful response may be given a Cache-Control"
            );
        }
    }

    /// The request-side half of the decision, isolated: `/static/` exactly
    /// yields an empty relative path and still counts as an asset request,
    /// matching the original `starts_with(..) && strip_prefix(..)` pair.
    #[test]
    fn the_predicate_matches_the_original_starts_with_form() {
        let req = |path: &str| {
            Request::builder()
                .uri(path)
                .body(Body::empty())
                .expect("request builds")
        };
        assert!(cache_control_for_request(&req("/static/")).is_some());
        assert!(cache_control_for_request(&req("/static/a.css")).is_some());
        // Query strings are not part of `Uri::path()`, so they cannot affect it.
        assert!(cache_control_for_request(&req("/static/a.css?v=1")).is_some());
        assert!(cache_control_for_request(&req("/static")).is_none());
        assert!(cache_control_for_request(&req("/")).is_none());
    }
}

#[cfg(test)]
mod fingerprinted_tests {
    use super::{Fingerprinted, app_manifest_paths, asset_map, asset_url};
    use autumn_ui::AssetUrls as _;

    #[test]
    fn a_static_path_gets_the_asset_url() {
        assert_eq!(
            Fingerprinted.url("/static/css/app.css"),
            asset_url("css/app.css")
        );
    }

    #[test]
    fn an_app_file_that_no_manifest_lists_keeps_its_bare_path() {
        let path = "/static/css/not-in-a-manifest.css";
        assert_eq!(Fingerprinted.url(path), path);
    }

    #[cfg(feature = "htmx")]
    #[test]
    fn a_framework_script_gets_its_hashed_url() {
        let url = Fingerprinted.url(crate::htmx::HTMX_JS_PATH);
        assert_ne!(url, crate::htmx::HTMX_JS_PATH);
        assert!(super::is_fingerprinted_path(&url), "{url}");
    }

    #[test]
    fn a_path_outside_static_is_unchanged() {
        assert_eq!(Fingerprinted.url("/_stories/x"), "/_stories/x");
    }

    /// Each entry is what `asset_url` gives for its path, and no entry maps
    /// a path to itself.
    #[test]
    fn the_asset_map_answers_each_path_as_asset_url_does() {
        let map = asset_map();
        for (path, url) in map.iter() {
            let rel = path.strip_prefix("/static/").expect("a /static/ path");
            assert_eq!(asset_url(rel), url, "{path}");
            assert_ne!(path, url, "{path}");
        }
    }

    #[cfg(feature = "htmx")]
    #[test]
    fn the_asset_map_names_each_framework_script() {
        let map = asset_map();
        for asset in crate::framework_scripts::FRAMEWORK_SCRIPTS.iter() {
            let plain = asset.plain_url();
            let rel = plain.strip_prefix("/static/").expect("a /static/ path");
            if asset_url(rel) != plain {
                assert_eq!(map.get(plain), Some(asset_url(rel).as_str()), "{plain}");
            }
        }
    }

    #[test]
    fn a_debug_build_without_embedded_assets_reads_no_app_manifest() {
        #[cfg(all(debug_assertions, not(feature = "embed-assets")))]
        assert!(app_manifest_paths().is_empty());
    }
}
