//! # autumn-edge
//!
//! The edge lane for [Autumn](https://crates.io/crates/autumn-web) apps: opt-in
//! read-path `GET` routes compiled into a portable `wasm32-wasip1` artifact
//! that a CDN can run, with the origin binary staying the authority and the
//! fallback.
//!
//! This is the only Autumn crate that compiles for **both** the host target and
//! `wasm32-wasip1`. It links no tokio, no hyper, no mio — just `axum` with
//! default features off, its `matchit` router, and a futures executor.
//!
//! ## The shape of it
//!
//! ```text
//!            ┌──────────── edge (wasm32-wasip1) ────────────┐
//!  request → │ capsule: same axum router, same handler code │ → response
//!            └───────────────────┬──────────────────────────┘
//!                                │ cannot serve this
//!                                ▼
//!            ┌──────────── origin (native binary) ──────────┐
//!  request → │ the whole app: db, sessions, auth, writes    │ → response
//!            └──────────────────────────────────────────────┘
//! ```
//!
//! An author writes one handler. The `#[edge]` macro emits a second, tiny
//! registration companion for it; `edge_routes![]` collects those into a
//! [`Vec<EdgeRoute>`]; `src/bin/edge-capsule.rs` hands them to [`serve`]. The
//! same function also stays mounted in the origin router, because the origin
//! serves everything — that is what makes fallthrough free of author glue.
//!
//! ## What the edge can and cannot do
//!
//! | Available | Not available |
//! | --- | --- |
//! | `Path`, `Query`, `HeaderMap` | sessions, auth, CSRF, flash |
//! | [`EdgeCache`] (a mediated, non-authoritative KV read) | a database, writes of any kind |
//! | any pure rendering | the `Clock`/`Rng` extractors, outbound HTTP |
//!
//! Ambient time and randomness (`SystemTime::now()`, `getrandom`) *compile* at
//! the edge but return whatever the host decides — Autumn's two hosts pin them
//! for determinism, a third-party host may not — so keep them out of handlers
//! (see `docs/guide/edge.md`).
//!
//! The restriction is enforced by the type system: an edge handler must be an
//! `axum` handler over the unit [`EdgeState`], so a native-only extractor
//! cannot satisfy the [`EdgeHandler`] bound and the author gets a diagnostic
//! naming the fix.
//!
//! ## Everything else is a decline, not a failure
//!
//! A request the edge cannot serve produces an [`EdgeOutcome::Fallthrough`]
//! and the host forwards it upstream unchanged. Unknown route, write method,
//! an unmediated capability, an unsupported wire version, a trap — all of them
//! land in the same channel, and the origin answers as it always would.
//!
//! ## Determinism is the contract
//!
//! Byte-identity between origin and edge only holds if the handler is a
//! function of its request. That means no wall clock, no randomness, no
//! `HashMap` iteration order in rendered output, and no reliance on a KV hit.
//! [`conformance`] provides the projection and verdict the CI test uses to
//! prove it for a corpus of requests; see `docs/guide/edge.md` for the full
//! rules.
//!
//! [`Vec<EdgeRoute>`]: EdgeRoute

// autumn-panic-gate: request-path crate — production code path must be panic-free.
// See CONTRIBUTING.md "Request-path panic gate". Justify exceptions with
// #[allow(clippy::<lint>, reason = "…")] at the narrowest scope.
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented,
        clippy::indexing_slicing,
        clippy::string_slice,
        clippy::arithmetic_side_effects,
    )
)]
#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod conformance;
pub mod extract;
pub mod handler;
pub mod identity;
pub mod kv;
pub mod negotiate;
pub mod paths;
pub mod prelude;
pub mod reexports;
pub mod route;
pub mod router;
pub mod runtime;
#[cfg(feature = "ui")]
#[cfg_attr(docsrs, doc(cfg(feature = "ui")))]
pub mod ui;
pub mod wire;

#[cfg(feature = "host")]
#[cfg_attr(docsrs, doc(cfg(feature = "host")))]
pub mod host;

#[cfg(feature = "host")]
#[cfg_attr(docsrs, doc(cfg(feature = "host")))]
pub mod gateway;

#[cfg(feature = "node")]
#[cfg_attr(docsrs, doc(cfg(feature = "node")))]
pub mod node;

#[cfg(not(target_arch = "wasm32"))]
pub mod js;

/// The route macros an edge-safe handler module needs.
///
/// An `#[edge]` module compiles for `wasm32-wasip1`, where `autumn-web` is not
/// in the dependency graph at all — so the macros have to be reachable from
/// here. This is target-clean: a proc-macro crate is compiled for the *host*
/// even when the crate using it is compiled for wasm, so `autumn-macros` never
/// enters a capsule's link graph.
///
/// The dependency runs one way only. `autumn-macros` emits `::autumn_edge::…`
/// paths as text and does not depend on this crate.
pub use autumn_macros::{edge, edge_routes, get};

/// Collect typed path helpers into a `pub mod paths`. See `autumn_web::paths!`.
///
/// An `#[edge]` route's helper compiles for `wasm32-wasip1`. An edge-safe
/// module can use `autumn_edge::paths![]`.
pub use autumn_macros::paths;

pub use extract::{EdgeCache, EdgeCacheUnavailable};
pub use handler::{EdgeExtract, EdgeHandler, EdgeLeaf, edge_get};
pub use identity::{EdgeIdentity, EdgeIdentityRequired, EdgeRole, EdgeUserId};
pub use kv::{EdgeKv, EmptyEdgeKv, InMemoryEdgeKv};
pub use route::{EdgeCapability, EdgeRoute, EdgeState};
pub use router::{CapabilityProbe, build_edge_router};
#[cfg(feature = "ui")]
pub use runtime::serve_io_with_assets;
pub use runtime::{serve, serve_io, strip_request_credentials};
pub use wire::{
    ALLOWED_REQUEST_HEADERS, EdgeOutcome, EdgeRequest, EdgeResponse, FALLTHROUGH_SENTINEL,
    FallthroughReason, WIRE_VERSION, WireError,
};

/// The thing that makes this crate portable is a *manifest* property, not a
/// source property: one `default-features = true` on `axum` would pull hyper
/// and tokio in and the capsule would stop compiling for `wasm32-wasip1` — with
/// an error pointing at a C-shaped dependency three levels down, not at the
/// line that caused it.
///
/// These tests read this crate's own manifest and fail on that edit directly.
/// The full graph assertion belongs in CI, where the target is installed:
///
/// ```sh
/// cargo build -p autumn-edge --target wasm32-wasip1
/// ! cargo tree -p autumn-edge --target wasm32-wasip1 | grep -Ei 'tokio|hyper|mio'
/// ```
#[cfg(test)]
mod manifest_guard {
    const MANIFEST: &str = include_str!("../Cargo.toml");

    /// Every `name = …` line in `[dependencies]`, comments dropped.
    fn dependency_lines() -> Vec<&'static str> {
        MANIFEST
            .lines()
            .skip_while(|line| line.trim() != "[dependencies]")
            .skip(1)
            .take_while(|line| !line.trim_start().starts_with('['))
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .collect()
    }

    #[test]
    fn axum_keeps_its_default_features_off() {
        let axum = dependency_lines()
            .into_iter()
            .find(|line| line.starts_with("axum"))
            .expect("axum is a dependency");

        assert!(
            axum.contains("default-features = false"),
            "axum's default features pull in hyper and tokio, which cannot compile for \
             wasm32-wasip1: {axum}"
        );
    }

    #[test]
    fn no_native_only_runtime_is_a_dependency() {
        for line in dependency_lines() {
            let name = line.split('=').next().unwrap_or_default().trim();
            // The `node` feature uses tokio, hyper and reqwest. They must
            // stay optional: a capsule never enables `node`.
            if matches!(name, "tokio" | "reqwest" | "hyper" | "hyper-util") {
                assert!(line.contains("optional = true"), "{line}");
                continue;
            }
            assert!(
                !matches!(
                    name,
                    "tokio" | "hyper" | "mio" | "tokio-util" | "hyper-util"
                ),
                "`{name}` cannot compile for wasm32-wasip1; the edge crate must stay free of it"
            );
        }
    }

    #[test]
    fn only_the_native_node_feature_enables_a_runtime() {
        let features: Vec<&str> = MANIFEST
            .lines()
            .skip_while(|line| line.trim() != "[features]")
            .skip(1)
            .take_while(|line| !line.trim_start().starts_with('['))
            .filter(|line| {
                [
                    "dep:tokio",
                    "dep:reqwest",
                    "dep:hyper",
                    "tokio/",
                    "reqwest/",
                    "hyper",
                    "\"node\"",
                ]
                .iter()
                .any(|needle| line.contains(needle))
            })
            .collect();
        assert_eq!(features.len(), 1, "{features:?}");
        assert!(
            features[0].trim_start().starts_with("node = "),
            "{features:?}"
        );
        assert!(
            MANIFEST.contains("default = []"),
            "no default feature may pull in a runtime"
        );
    }

    #[test]
    fn wasmi_is_optional_so_a_capsule_never_links_its_own_interpreter() {
        let wasmi = dependency_lines()
            .into_iter()
            .find(|line| line.starts_with("wasmi"))
            .expect("wasmi is a dependency");

        assert!(wasmi.contains("optional = true"), "{wasmi}");
        assert!(
            MANIFEST.contains(r#"host = ["dep:wasmi"]"#),
            "the `host` feature must be the only thing that enables wasmi"
        );
    }
}
