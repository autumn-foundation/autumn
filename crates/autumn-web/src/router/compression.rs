//! The response compression predicate and layer.

use crate::config::AutumnConfig;
/// With `idempotency` off no layer is ever built, so `Identity` stands in.
#[cfg(not(feature = "idempotency"))]
use tower::layer::util::Identity as IdempotencyLayer;

/// Content-type prefixes `CompressionPredicate` skips beyond what
/// `tower_http`'s own `DefaultPredicate` already excludes (images, gRPC,
/// SSE, small bodies): binary media and already-compressed formats waste CPU
/// to (re)compress, inflate archive transfer size, or can confuse media
/// players.
pub(super) const COMPRESSION_EXCLUDED_CONTENT_TYPES: &[&str] = &[
    // Binary media: already encoded by its codec.
    "audio/",
    "video/",
    "application/octet-stream",
    // Archives: already compressed.
    "application/zip",
    "application/gzip",
    "application/x-gzip",
    "application/zstd",
    "application/x-bzip2",
    "application/x-bzip",
    "application/x-rar-compressed",
    "application/vnd.rar",
    "application/x-7z-compressed",
    // WOFF/WOFF2 embed their own compression. Raw `font/ttf` and `font/otf` are not excluded:
    // they are uncompressed and benefit from it.
    "font/woff",
    "font/woff2",
];

/// `compress_when` predicate shared by both compression call sites (this
/// function's SSG/ISG path and `apply_middleware`'s inline fully-dynamic
/// path, #2371).
///
/// A hand-rolled `Predicate` wrapping `DefaultPredicate`, rather than
/// `DefaultPredicate` extended with 13 chained
/// `.and(NotForContentType::const_new(...))` calls (the form this replaces):
/// each `NotForContentType` embeds a ~24-byte `Str` enum, so 13 of them
/// nested via `tower_http`'s `And<Lhs, Rhs>` inflated `CompressionLayer`'s
/// own static SIZE by several hundred bytes — harmless while that size only
/// affected `apply_compression_middleware`'s own local, but #2371 also made
/// this predicate a member of `apply_middleware`'s `option_layer` `Either`,
/// whose size is fixed by its larger (`Some`) branch even in the `None`
/// (compression-off, the default) case. That inflated the per-request byte
/// count `config_alloc_gate.rs` gates for every app, not just ones with
/// compression on — caught by CI, not by this repo's `middleware_stack_depth.rs`
/// probe, which only counts clone *events*, not their size (see that file's
/// own "What this gate is blind to" section). A `&'static [&'static str]`
/// slice checked in a loop costs 16 bytes regardless of how many entries it
/// lists.
#[derive(Clone)]
pub(super) struct CompressionPredicate {
    default: tower_http::compression::predicate::DefaultPredicate,
}

impl tower_http::compression::predicate::Predicate for CompressionPredicate {
    fn should_compress<B>(&self, response: &http::Response<B>) -> bool
    where
        B: http_body::Body,
    {
        // A digest covers the bytes the handler sent; encoding them after
        // would break it, and any signature made over it (Web Bot Auth).
        let headers = response.headers();
        self.default.should_compress(response)
            && !headers.contains_key("content-digest")
            && !headers.contains_key("repr-digest")
            && response
                .headers()
                .get(http::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_none_or(|content_type| !is_compression_excluded(content_type))
    }
}

/// Returns true if `content_type` starts with an excluded prefix. The match
/// ignores ASCII case (RFC 9110 §8.3.1). The header is not changed.
pub(super) fn is_compression_excluded(content_type: &str) -> bool {
    COMPRESSION_EXCLUDED_CONTENT_TYPES.iter().any(|excluded| {
        content_type
            .as_bytes()
            .get(..excluded.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(excluded.as_bytes()))
    })
}

pub(super) fn compression_predicate() -> CompressionPredicate {
    CompressionPredicate {
        default: tower_http::compression::predicate::DefaultPredicate::new(),
    }
}

/// Apply response compression, when enabled.
///
/// Used only by the SSG/ISG static path (`try_build_router_with_static_inner`),
/// which keeps this as its own standalone `Router::layer` call. The
/// fully-dynamic path (`apply_middleware`) instead folds the equivalent
/// `(NormalizeBodyLayer, CompressionLayer)` pair directly into its single
/// merged tuple via `option_layer` (#2371) — see the `compression_layer`
/// local there for why the pairing is required: `CompressionLayer`'s service
/// changes the response BODY type, which `Route::layer` absorbs via
/// `IntoResponse` but `option_layer`'s `Either` cannot on its own — both of
/// its branches must share one `Response` type.
pub(super) fn apply_compression_middleware<S>(
    mut router: axum::Router<S>,
    config: &AutumnConfig,
) -> axum::Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    if config.compression.enabled {
        router = router.layer(
            tower_http::compression::CompressionLayer::new().compress_when(compression_predicate()),
        );
        tracing::info!("Response compression enabled (gzip/brotli)");
    }
    router
}
