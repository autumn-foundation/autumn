//! autumn-ui at the edge: the same markup, tokens and widgets as the origin.
//!
//! autumn-ui depends on maud only, so an `#[edge]` handler can render a whole
//! page with it. This module re-exports the crate, and adds [`EdgeAssets`]:
//! the asset URLs the origin gives, on both lanes.
//!
//! ```rust
//! use autumn_edge::prelude::*;
//! use autumn_edge::ui::{Document, EdgeAssets};
//! use maud::html;
//!
//! async fn page(Path(name): Path<String>, assets: EdgeAssets) -> Html<String> {
//!     let body = html! { main { h1 { "Hello, " (name) } } };
//!     Html(
//!         Document::new("Hello", body)
//!             .stylesheet("/static/css/autumn.css")
//!             .render(&assets)
//!             .into_string(),
//!     )
//! }
//! ```
//!
//! | Substrate | What is behind [`EdgeAssets`] | Installed by |
//! | --- | --- | --- |
//! | Origin | `autumn_web::assets::Fingerprinted` | autumn-web, feature `edge` |
//! | Edge | the map `autumn build` baked into the capsule | [`serve`](crate::runtime::serve) |
//!
//! A capsule built without a map (a plain `cargo build`) installs no
//! [`EdgeAssets`], so a route that takes it falls through to the origin. It
//! never links a URL that the origin would not link.
//!
//! maud's `html!` names the `maud` crate, so an app that writes markup also
//! depends on `maud = "0.27"`. It needs no maud feature: `Html` sends the
//! text.

use std::fmt;
use std::sync::{Arc, OnceLock};

use axum::extract::FromRequestParts;
use std::any::TypeId;

use axum::response::{IntoResponse, Response};
use http::StatusCode;
use http::request::Parts;

pub use autumn_ui::*;

use crate::route::EdgeState;
use crate::wire::{FALLTHROUGH_SENTINEL, FallthroughReason};

/// The message the rejection renders.
const NOT_CONFIGURED: &str = "EdgeAssets not configured; build the capsule with `autumn build`, \
     which bakes in the origin's asset map, and turn on autumn-web's `edge` feature";

/// The asset map `autumn build` baked in, or empty text for none.
const BAKED: &str = include_str!(concat!(env!("OUT_DIR"), "/asset-map.txt"));

/// The asset URLs the origin gives, as an extractor.
///
/// Pass it to [`Document::render`] or any markup that takes an
/// [`AssetUrls`]. It arrives through a request extension, as
/// [`EdgeCache`](crate::EdgeCache) does, so one handler source serves both
/// lanes.
#[derive(Clone)]
pub struct EdgeAssets(Arc<dyn AssetUrls + Send + Sync>);

impl EdgeAssets {
    /// Wrap an [`AssetUrls`].
    #[must_use]
    pub fn new(urls: Arc<dyn AssetUrls + Send + Sync>) -> Self {
        Self(urls)
    }

    /// The map baked into this build by `autumn build`, if any.
    #[must_use]
    pub fn baked() -> Option<Self> {
        static MAP: OnceLock<Option<EdgeAssets>> = OnceLock::new();
        MAP.get_or_init(|| baked_assets(BAKED)).clone()
    }

    /// The extension value for one router.
    pub fn layer(urls: Arc<dyn AssetUrls + Send + Sync>) -> axum::Extension<Self> {
        axum::Extension(Self::new(urls))
    }

    /// Set the asset URLs of each origin route, once for the process.
    ///
    /// autumn-web calls this when it builds the router. A request extension
    /// costs an allocation per request; this costs none. The first call
    /// sets the value; a later call changes nothing. The edge lane
    /// ([`EdgeState`]) never reads it: there the capsule runtime gives the
    /// assets.
    pub fn install_origin_default(assets: Self) {
        let _ = ORIGIN_DEFAULT.set(assets);
    }
}

/// The asset URLs of the origin routes. See [`EdgeAssets::install_origin_default`].
static ORIGIN_DEFAULT: OnceLock<EdgeAssets> = OnceLock::new();

/// `None` for empty text.
fn baked_assets(text: &'static str) -> Option<EdgeAssets> {
    (!text.is_empty()).then(|| {
        EdgeAssets::new(Arc::new(BakedMap {
            text,
            map: OnceLock::new(),
        }))
    })
}

/// The baked map, parsed at the first URL a handler asks for. A host can start
/// a new instance for each request, and most routes ask for no URL.
struct BakedMap {
    text: &'static str,
    map: OnceLock<AssetMap>,
}

impl AssetUrls for BakedMap {
    fn url(&self, path: &'static str) -> String {
        self.map
            // The build script parsed this text and refused an invalid one, so
            // the default (bare paths) does not occur.
            .get_or_init(|| AssetMap::parse(self.text).unwrap_or_default())
            .url(path)
    }
}

impl AssetUrls for EdgeAssets {
    fn url(&self, path: &'static str) -> String {
        self.0.url(path)
    }
}

impl fmt::Debug for EdgeAssets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EdgeAssets(..)")
    }
}

/// Rejection when no [`EdgeAssets`] is installed for the request.
///
/// It carries the fallthrough sentinel, so the edge sends the request to the
/// origin. At the origin it is a `500` with an actionable message.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct EdgeAssetsUnavailable;

impl fmt::Display for EdgeAssetsUnavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(NOT_CONFIGURED)
    }
}

impl std::error::Error for EdgeAssetsUnavailable {}

impl IntoResponse for EdgeAssetsUnavailable {
    fn into_response(self) -> Response {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(
                FALLTHROUGH_SENTINEL,
                FallthroughReason::MissingCapability.as_str(),
            )],
            NOT_CONFIGURED,
        )
            .into_response()
    }
}

/// A request extension first. Else, off the edge lane, the origin default.
impl<S: Send + Sync + 'static> FromRequestParts<S> for EdgeAssets {
    type Rejection = EdgeAssetsUnavailable;

    fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> {
        let on_edge_lane = TypeId::of::<S>() == TypeId::of::<EdgeState>();
        std::future::ready(
            parts
                .extensions
                .get::<Self>()
                .or_else(|| (!on_edge_lane).then(|| ORIGIN_DEFAULT.get()).flatten())
                .cloned()
                .ok_or(EdgeAssetsUnavailable),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assets() -> EdgeAssets {
        let mut map = AssetMap::new();
        map.insert("/static/css/autumn.css", "/static/css/autumn.0123abcd.css")
            .expect("valid entry");
        EdgeAssets::new(Arc::new(map))
    }

    #[test]
    fn it_answers_as_the_map_it_wraps() {
        let assets = assets();
        assert_eq!(
            assets.url("/static/css/autumn.css"),
            "/static/css/autumn.0123abcd.css"
        );
        assert_eq!(assets.url("/static/img/a.png"), "/static/img/a.png");
        assert_eq!(format!("{assets:?}"), "EdgeAssets(..)");
    }

    #[test]
    fn empty_baked_text_is_no_map() {
        assert!(baked_assets("").is_none());
        let some =
            baked_assets("autumn-asset-map 1\n/static/a.css\t/static/a.1.css\n").expect("a map");
        assert_eq!(some.url("/static/a.css"), "/static/a.1.css");
    }

    #[test]
    fn a_baked_map_is_not_parsed_before_a_url_is_asked_for() {
        let baked = BakedMap {
            text: "autumn-asset-map 1\n/static/a.css\t/static/a.1.css\n",
            map: OnceLock::new(),
        };
        assert!(baked.map.get().is_none());
        assert_eq!(baked.url("/static/a.css"), "/static/a.1.css");
        assert_eq!(baked.url("/static/b.css"), "/static/b.css");
        assert!(baked.map.get().is_some());
    }

    #[test]
    fn a_plain_build_bakes_no_map() {
        // The test build sets no AUTUMN_EDGE_ASSET_MAP.
        if std::env::var_os("AUTUMN_EDGE_ASSET_MAP").is_none() {
            assert!(EdgeAssets::baked().is_none());
        }
    }

    #[test]
    fn extraction_finds_the_extension() {
        let axum::Extension(value) = EdgeAssets::layer(Arc::new(Unhashed));
        let mut parts = http::Request::builder()
            .uri("/")
            .extension(value)
            .body(())
            .expect("request")
            .into_parts()
            .0;
        let found = futures::executor::block_on(EdgeAssets::from_request_parts(&mut parts, &()))
            .expect("extension present");
        assert_eq!(found.url("/static/x.css"), "/static/x.css");
    }

    #[test]
    fn a_missing_extension_falls_through_with_an_actionable_message() {
        let mut parts = http::Request::builder()
            .uri("/")
            .body(())
            .expect("request")
            .into_parts()
            .0;
        // The edge lane state: the origin default, if another test set it,
        // does not apply.
        let rejection =
            futures::executor::block_on(EdgeAssets::from_request_parts(&mut parts, &EdgeState))
                .map(|_| ())
                .expect_err("no extension");
        let response = rejection.into_response();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            response
                .headers()
                .get(FALLTHROUGH_SENTINEL)
                .and_then(|value| value.to_str().ok()),
            Some("missing_capability")
        );
        assert!(rejection.to_string().contains("autumn build"));
    }

    #[test]
    fn an_origin_route_uses_the_origin_default_and_the_edge_lane_does_not() {
        EdgeAssets::install_origin_default(assets());
        let parts = || {
            http::Request::builder()
                .uri("/")
                .body(())
                .expect("request")
                .into_parts()
                .0
        };
        let origin = futures::executor::block_on(EdgeAssets::from_request_parts(&mut parts(), &()))
            .expect("the origin default");
        assert_eq!(
            origin.url("/static/css/autumn.css"),
            "/static/css/autumn.0123abcd.css"
        );
        assert!(
            futures::executor::block_on(EdgeAssets::from_request_parts(&mut parts(), &EdgeState))
                .is_err()
        );
    }
}
