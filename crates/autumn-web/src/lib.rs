//! # Autumn
//!
//! An opinionated, convention-over-configuration web framework for Rust.
//!
//! Autumn assembles proven Rust crates ([Axum], [Maud], [Diesel], htmx, Tailwind)
//! into a Spring Boot-style developer experience with proc-macro-driven
//! conventions and customization options at every level.
//!
//! ## Quick start
//!
//! ```rust,no_run
//! use autumn_web::prelude::*;
//!
//! #[get("/")]
//! async fn index() -> Html {
//!     html! { h1 { "Hello, Autumn!" } }
//! }
//!
//! #[autumn_web::main]
//! async fn main() {
//!     autumn_web::app()
//!         .routes(routes![index])
//!         .run()
//!         .await;
//! }
//! ```
//!
//! ## Architecture overview
//!
//! | Layer | Crate | Purpose |
//! |-------|-------|---------|
//! | HTTP server | [Axum] | Routing, extractors, middleware |
//! | HTML templates | [Maud] | Type-safe, compiled HTML via `html!` macro |
//! | Database | [Diesel] | Async Postgres via `diesel-async` + deadpool |
//! | Client interactivity | htmx | Embedded JS served from same-origin `/static/js/` routes |
//! | Styling | Tailwind CSS | Downloaded + managed by `autumn-cli` |
//!
//! ## Modules
//!
//! - [`mod@app`] -- Application builder for configuring and launching the server.
//! - [`config`] -- Layered configuration: defaults, `autumn.toml`, env overrides.
//! - [`db`] -- Database connection pool and the [`Db`] request extractor.
//! - [`error`] -- Framework error type ([`AutumnError`]) and result alias.
//! - [`extract`] -- Re-exported Axum extractors ([`Form`],
//!   [`Json`], [`Path`], [`Query`], and optional multipart support).
//! - [`health`] -- Compatibility alias for readiness plus legacy health helpers.
//! - [`metrics`] -- One-line app-defined counters, gauges, and timers,
//!   exposed automatically on `/actuator/prometheus` and `/actuator/metrics`.

//! - [`middleware`] -- Built-in middleware (request IDs).
//! - [`pagination`] -- Standardized `page`/`size` extractor and response wrapper.
//! - [`prelude`] -- Glob import for the most common types.

//!
//! ## Zero-config defaults
//!
//! An Autumn app runs out of the box with no configuration file. Every
//! setting has a sensible default (port 3000, `info` log level, etc.).
//! Override via `autumn.toml` or `AUTUMN_*` environment variables.
//! See [`config::AutumnConfig`] for the full list.
//!
//! [Axum]: https://docs.rs/axum
//! [Maud]: https://maud.lambda.xyz
//! [Diesel]: https://diesel.rs

// Production code in this crate has no `unwrap()`. Keep it at zero.
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

// Lets `::autumn_web::` paths emitted by proc macros resolve inside this crate.
#[allow(unused_extern_crates)]
extern crate self as autumn_web;

#[cfg(all(feature = "db", not(any(feature = "postgres", feature = "sqlite"))))]
compile_error!(
    "autumn-web: the `db` feature needs a database backend. Enable `postgres` \
     (a default feature) or `sqlite`."
);

// A module with its own `//!` docs takes no outer `///` below: rustdoc merges the two and
// resolves their intra-doc links in the crate root, where they break.

/// Typed accessible UI primitives (issue #1706).
///
/// These make the accessible name a compile-time obligation. See [`mod@a11y`].
#[cfg(feature = "maud")]
pub mod a11y;
pub mod actuator;
pub mod admission;
pub mod agent_authority;
pub mod aggregate;
/// Operator alerts for built-in failure conditions.
///
/// Connects built-in failure signals (dead-lettered jobs, Down health
/// indicators, 5xx-rate spikes, scheduled-task failures) to the app's
/// configured mailer and signed outbound webhook behind `[alerts]` config —
/// with zero application code. See [`mod@alerts`].
#[cfg_attr(not(feature = "alerts"), path = "alerts_off.rs")]
pub mod alerts;
pub mod app;
pub mod assets;
pub mod audit;
pub mod auth;
pub mod authorization;
pub mod background;
pub mod backoff;
pub mod batches;
/// Locating a usable Chromium/Chrome binary on the host.
///
/// Shared by the `system_test` harness (feature `system-tests`, hence no
/// intra-doc link from this always-compiled item) and `autumn doctor`;
/// deliberately not behind that feature so the CLI can report on browser
/// availability without depending on a headless-browser stack.
pub mod browser_detect;
pub mod build_info;
pub mod bulkhead;
pub mod cache;
#[cfg(feature = "ws")]
pub mod channels;
#[cfg(feature = "ws")]
pub use channels::{
    Broadcast, BroadcastError, BroadcastPayload, ChannelBackendConfigError, ChannelMessage,
    ChannelPublishError, ChannelStats, Channels, ChannelsBackend, LocalChannelsBackend,
};
pub mod canary;
#[cfg(feature = "db")]
pub mod cell_router;
// Ungated: `route_listing` and `router` consult it on every boot.
pub mod capacity;
/// Deterministic replay capsules: record a failing request (redacted request,
/// clock reads, database traffic, outcome) and replay it offline.
///
/// Enabled by the `reporting` Cargo feature (on by default), armed by
/// `[failure_capture] enabled = true` (off by default).
#[cfg(feature = "reporting")]
pub mod capsule;
pub mod circuit_breaker;
pub mod classify;
#[cfg(feature = "cluster")]
pub mod cluster;
#[cfg(feature = "collab")]
pub mod collab;
pub mod confidential;
pub mod config;
pub mod consent;
/// Constela, the constrained JSON UI language a language model can write
/// without a code path, re-exported from the `autumn-constela` crate.
///
/// The engine is its own crate so a crate that needs it without the web
/// stack (autumn-view, a native client, a tool) depends on it alone. Here it
/// is the same module it always was: every `autumn_web::constela::…` path
/// names the same item, and `?` on a
/// [`ConstelaError`](autumn_constela::ConstelaError) in a handler answers
/// `422`. The `markdown` feature turns on its `markdown` node kind.
#[cfg(feature = "constela")]
#[doc(inline)]
pub use autumn_constela as constela;
pub mod cost;
pub mod credentials;
pub mod current;
#[cfg(feature = "custom-domains")]
pub mod custom_domain;
#[cfg(feature = "db")]
pub mod db;
#[cfg(feature = "db")]
pub(crate) mod db_ping;
pub mod db_roles;
pub(crate) mod db_url;
pub mod deadline;
pub mod dotenv;
pub mod download;
#[cfg(feature = "db")]
pub mod fleet;
pub mod fleet_layout;
mod fs_atomic; // Owner-only atomic write shared by `acme::store` and `capsule::persist`.
// Length-prefixed hash field framing, shared by `idempotency`,
// `repository_commit_hooks`, `money::ledger` and `derivation`.
mod hashing;
mod media_type; // Case-insensitive media-type match shared by the form gates (#3267).
#[cfg(test)]
pub(crate) mod test_urls;
mod typed_id; // The shared string-id newtype macro (ADR 0061).
/// The edge capsule's read lane (issue #1790), re-exported from `autumn-edge`.
///
/// [`EdgeRoute`](autumn_edge::EdgeRoute), [`EdgeCache`](autumn_edge::EdgeCache),
/// [`EdgeKv`](autumn_edge::EdgeKv) and the capsule runtime live in their own
/// crate because that crate — and only that crate — also compiles for
/// `wasm32-wasip1`. Re-exporting it here means an origin-side app that already
/// depends on `autumn-web` can name the seam without a second manifest entry.
///
/// Origin-side glue lives in [`edge_support`]; wire it up with
/// [`AppBuilder::with_edge_kv`](app::AppBuilder::with_edge_kv).
#[cfg(feature = "edge")]
pub use autumn_edge as edge;
#[cfg(feature = "edge")]
pub mod edge_support;
#[cfg(feature = "edge")]
pub use edge_support::CacheEdgeKv;
pub mod aeo;
pub mod encryption;
pub mod entropy;
pub mod error;
#[cfg(feature = "maud")]
pub mod error_pages;
pub mod extract;
/// Deterministic fake-data generation backing factory `.fake()` support.
pub mod fake;
pub mod fault_injection;
pub mod feed;
/// View-layer value formatting helpers (currency, delimited numbers,
/// pluralize, truncate, relative/absolute dates) for Maud templates.
///
/// See [`mod@format`] for the full API.
pub mod format;
pub mod health;
pub(crate) mod health_cache;
pub mod hedge;
#[cfg(feature = "db")]
pub mod hooks;
/// [`http3`] — serve HTTP/3 over QUIC beside the `[server.tls]` listener.
/// Gated behind the off-by-default `http3` feature.
#[cfg(feature = "http3")]
pub mod http3;
// The HTTP/3 server core: the TLS listener and the iroh endpoint share it.
#[cfg(any(feature = "http3", feature = "iroh"))]
pub(crate) mod h3_server;
pub mod http_server;
#[cfg(feature = "i18n")]
pub mod i18n;
#[cfg_attr(not(feature = "idempotency"), path = "idempotency_off.rs")]
pub mod idempotency;
/// [`iroh`] — an endpoint that peers dial by public key, through NAT.
/// Gated behind the off-by-default `iroh` feature.
#[cfg(feature = "iroh")]
pub mod iroh;
pub mod range;
#[cfg(feature = "db")]
pub mod search;
pub mod seo;
/// Translation lookup macro with compile-time key validation.
///
/// Re-exported from [`crate::i18n::t`] for ergonomic
/// `autumn_web::t!(locale, "key")` usage.
#[cfg(feature = "i18n")]
pub use crate::i18n::t;
pub(crate) mod accept_drain;
pub mod devtools;
#[cfg(feature = "inbound-mail")]
pub mod inbound_mail;
pub mod inspector;
pub mod interceptor;
#[cfg(feature = "mail")]
pub mod mail;
pub mod maintenance;
#[cfg(feature = "managed-pg")]
pub mod managed_pg;
/// One-line call-site facade for app-defined counters, gauges, and timers.
///
/// Recorded metrics are exposed automatically by the actuator — see
/// [`mod@metrics`].
pub mod metrics;
#[cfg(feature = "db")]
pub mod migrate;
pub(crate) mod pg_conn_str;
pub mod plugin;
/// The refusal [`AppBuilder::plugin_route_infos`](app::AppBuilder::plugin_route_infos)
/// and [`route_listing::collect_route_infos`] return.
///
/// Re-exported from the crate-private `router` module because both of those
/// are public functions that hand it back: without this, a caller could not
/// name the type, match its variants, or write the signature of a function
/// that forwards it.
pub use router::RouterBuildError;
#[cfg(feature = "plugin-conformance")]
pub mod plugin_conformance;
pub mod plugin_contract;
#[cfg(feature = "plugin-sandbox")]
pub mod plugin_sandbox;
pub mod probe;
pub mod query_string;

/// Re-export of the [`include_dir`](https://docs.rs/include_dir) crate.
///
/// Lets apps embed their `static/` and `i18n/` trees without adding `include_dir`
/// as a direct dependency. Used by the [`embed_static!`] and [`embed_locales!`]
/// macros. Nested in a module (rather than a crate-root `pub use`) so the
/// re-export resolves for external consumers, mirroring [`reexports`].
#[cfg(feature = "embed-assets")]
pub mod include_dir {
    pub use ::include_dir::*;
}

/// Embed the app's `static/` directory (including the `.autumn-manifest.json`
/// written by `autumn build --embed`) into the binary at compile time.
///
/// Expands to an [`include_dir::Dir`] rooted at the **calling crate's**
/// `static/` directory (resolved via `$CARGO_MANIFEST_DIR`, exactly like
/// `embed_migrations!`). Pass the result to
/// [`AppBuilder::embedded_static`](crate::app::AppBuilder::embedded_static):
///
/// ```rust,ignore
/// static STATIC: autumn_web::include_dir::Dir = autumn_web::embed_static!();
///
/// #[autumn_web::main]
/// async fn main() {
///     autumn_web::app().embedded_static(&STATIC).run().await;
/// }
/// ```
#[cfg(feature = "embed-assets")]
#[macro_export]
macro_rules! embed_static {
    () => {{
        // `include_dir!` emits `include_dir::…` paths resolved at the call site; this import
        // makes them resolve to our re-export, so apps need no `include_dir` dependency.
        #[allow(unused_imports)]
        use $crate::include_dir;
        $crate::include_dir::include_dir!("$CARGO_MANIFEST_DIR/static")
    }};
}

/// Embed a plugin crate's asset directory as a fingerprinted
/// [`PluginAssets`](crate::assets::PluginAssets) bundle.
///
/// The first argument is the bundle's namespace, which becomes the URL
/// segment under `/static/_plugins/`. The second is the directory, resolved
/// like `include_dir!` (so `$CARGO_MANIFEST_DIR` means the **calling**
/// crate); it defaults to `"$CARGO_MANIFEST_DIR/assets"`.
///
/// ```rust,ignore
/// use autumn_web::assets::PluginAssets;
///
/// pub static ASSETS: PluginAssets = autumn_web::plugin_assets!("motion");
/// // or a custom directory:
/// pub static ASSETS: PluginAssets =
///     autumn_web::plugin_assets!("motion", "$CARGO_MANIFEST_DIR/vendor");
/// ```
///
/// Install the bundle with
/// [`AppBuilder::plugin_assets`](crate::app::AppBuilder::plugin_assets).
/// Without the `embed-assets` feature, list the files with
/// [`PluginAssets::from_files`](crate::assets::PluginAssets::from_files)
/// instead.
#[cfg(feature = "embed-assets")]
#[macro_export]
macro_rules! plugin_assets {
    ($namespace:literal) => {
        $crate::plugin_assets!($namespace, "$CARGO_MANIFEST_DIR/assets")
    };
    // `$dir` is a `tt`, not a `literal`: a captured `literal` fragment is
    // forwarded as an opaque group, and `include_dir!`'s parser only accepts a
    // bare string token.
    ($namespace:literal, $dir:tt) => {{
        // `include_dir!` emits `include_dir::…` paths resolved at the call
        // site; see `embed_static!`.
        #[allow(unused_imports)]
        use $crate::include_dir;
        static DIR: $crate::include_dir::Dir<'static> = $crate::include_dir::include_dir!($dir);
        $crate::assets::PluginAssets::from_dir($namespace, &DIR)
    }};
}

/// Embed the app's i18n locale bundles (the `i18n/` directory, or a custom
/// directory) into the binary at compile time.
///
/// Pass the result to
/// [`AppBuilder::embedded_locales`](crate::app::AppBuilder::embedded_locales).
///
/// ```rust,ignore
/// static LOCALES: autumn_web::include_dir::Dir = autumn_web::embed_locales!();
/// // or a custom directory:
/// static LOCALES: autumn_web::include_dir::Dir = autumn_web::embed_locales!("translations");
/// ```
#[cfg(all(feature = "embed-assets", feature = "i18n"))]
#[macro_export]
macro_rules! embed_locales {
    () => {{
        #[allow(unused_imports)]
        use $crate::include_dir;
        $crate::include_dir::include_dir!("$CARGO_MANIFEST_DIR/i18n")
    }};
    ($dir:literal) => {{
        #[allow(unused_imports)]
        use $crate::include_dir;
        $crate::include_dir::include_dir!(concat!("$CARGO_MANIFEST_DIR/", $dir))
    }};
}
#[cfg(feature = "system-info")]
pub mod system_info;
pub use plugin::{Plugin, Plugins};

mod one_handler;
pub(crate) mod route_group;
pub mod route_listing;

/// In-place upgrades: swap a running app to a new binary without dropping
/// connections or in-memory state (#1674).
///
/// Documented from inside the module: the `SIGUSR2` handoff protocol, the
/// designated live-state block, and the compile-checked
/// [`state_migration!`](crate::state_migration) between shapes.
#[cfg_attr(not(feature = "upgrade"), path = "upgrade_off.rs")]
pub mod upgrade;

/// Inbound (server-side) TLS support (issues #1603 and #1640).
///
/// Load and validate a certificate + key, build a reloadable rustls
/// `ServerConfig`, inspect leaf-certificate expiry, and — through
/// [`tls::client_auth`] — verify client certificates and hand the verified
/// machine identity to handlers and policies. Gated behind the off-by-default
/// `tls` feature.
#[cfg(feature = "tls")]
pub mod tls;

/// Automatic ACME (Let's Encrypt) certificate provisioning + renewal (#1608).
///
/// Builds on the [`tls`] listener: the certificate obtained over the ACME
/// HTTP-01 challenge hot-swaps into the same `ReloadableCertResolver` the TLS
/// listener serves. Gated behind the off-by-default `acme` feature.
#[cfg(feature = "acme")]
pub mod acme;

#[cfg(feature = "db")]
pub mod sharding;

// Reached through `repository`, which re-exports the public half.
#[cfg(feature = "db")]
pub(crate) mod counter_cache;

/// Maintained derived read models: `#[derivation]` (#1769).
#[cfg(feature = "db")]
pub mod derivation;

#[cfg(feature = "db")]
pub mod commentable;

/// Continuous SQLite replication with point-in-time restore (issue #1628).
#[cfg(feature = "db")]
pub mod replication;
#[cfg(feature = "db")]
pub mod repository;
#[cfg(feature = "db")]
pub(crate) mod repository_commit_hooks;
/// AWS Signature Version 4 request signing, shared by the replication and
/// offsite-backup S3 clients (issues #1628 / #1619).
pub mod sigv4;
#[cfg(feature = "db")]
pub use repository::RepositoryError;
#[cfg(feature = "db")]
pub mod retention;

// Not gated on `db`: idempotency, webhook replay, sessions and the audit archive exist in
// database-free builds too, and their retention policy must still be reportable.
#[cfg(feature = "data-retention")]
pub mod data_retention;

/// Read-your-own-writes routing support.
///
/// When `database.read_your_writes` is `request` or `session`, generated
/// repository read methods consult the per-request task-local at acquire time
/// and redirect replica-eligible reads to the primary when a write has
/// occurred in the same request (or within the session cookie window).
#[cfg(feature = "db")]
pub mod read_your_writes;

/// Offline-first local `SQLite` store and background sync engine for
/// occasionally-connected apps (e.g. Tauri mobile).
///
/// See the [`sync`] module documentation for the architecture (change
/// tracking, tombstoning, conflict resolution) and wiring examples.
#[cfg(feature = "offline-sync")]
pub mod sync;

// Typed money and a double-entry money ledger; `ledger` below is row history. `Money` is not
// re-exported at the crate root: it is too likely an application type name.
#[cfg(feature = "money")]
pub mod money;

#[cfg(feature = "ledger-capture")]
pub mod ledger_capture;

/// Bitemporal, tamper-evident record ledger for `#[repository]` writes.
///
/// See [`ledger`] module documentation for the full API (issue #1699). This
/// records the history of a row. For money, see [`money`].
#[cfg(feature = "ledger")]
pub mod ledger;
// `LedgerLiveState` and `LedgerHighWaterState` stay unexported: they only feed one `ledger::`
// function.
#[cfg(feature = "ledger")]
pub use ledger::{
    LedgerAsOf, LedgerBreak, LedgerBreakReport, LedgerDiff, LedgerError, LedgerHead,
    LedgerHighWater, LedgerPin, LedgerRevision, LedgerVerification, LedgeredRecord,
};

/// Automatic record version history for `#[repository]` writes.
///
/// See [`version_history`] module documentation for the full API.
#[cfg(feature = "version-history")]
pub mod version_history;
#[cfg(feature = "version-history")]
pub use version_history::{
    ColumnChange, VersionEntry, VersionFilter, VersionOp, VersionPage, VersionedRecord,
    compute_delete_changes, compute_delete_changes_owned, compute_diff, compute_diff_owned,
    compute_insert_changes, compute_insert_changes_owned,
};

/// Router construction and integration with Axum.
///
/// This module is responsible for taking the application's configuration,
/// defined routes, middleware, and state, and building the final `axum::Router`
/// that will handle incoming HTTP requests.
pub(crate) mod router;

/// Fuzzing-only re-export surface.
///
/// Compiled only when the crate is built with `--cfg fuzzing` (as cargo-fuzz
/// does for the workspace-root `fuzz/` crate). It re-exports otherwise-private
/// or `pub(crate)` request-path parsing seams so the fuzz targets can drive
/// them over raw untrusted bytes. Everything here is guarded by `#[cfg(fuzzing)]`
/// so normal builds — and `cargo package` output — are byte-identical.
///
/// Not part of the public API; no stability guarantees.
#[cfg(fuzzing)]
#[doc(hidden)]
pub mod __fuzz {
    pub use crate::router::{
        extract_host_without_port, join_nested_path, path_matches_route_prefix,
    };
    // The `fuzz/` crate enables `openapi` so this seam exists when fuzzing.
    #[cfg(feature = "openapi")]
    pub use crate::router::extract_path_params;

    pub use crate::security::trusted_proxies::{
        __fuzz_parse_forwarded_ip as parse_forwarded_ip,
        __fuzz_parse_trusted_proxy as parse_trusted_proxy,
        __fuzz_resolve_forwarded as resolve_forwarded,
    };

    pub use crate::session::__fuzz_decode_cookie as decode_cookie;

    // DNS-01 probe responses come off a UDP socket, so anyone on-path can shape them.
    #[cfg(feature = "acme")]
    pub use crate::acme::dns::resolver::parse_response as parse_dns_response;
    // Sandboxed-plugin decoders parse bytes from an unaudited artifact: the `.autumn-plugin`
    // container and the NDJSON frames a guest writes.
    #[cfg(feature = "plugin-sandbox")]
    pub use crate::plugin_sandbox::__fuzz_parse_guest_frame as parse_sandbox_guest_frame;
    #[cfg(feature = "plugin-sandbox")]
    pub use crate::plugin_sandbox::__fuzz_parse_manifest as parse_sandbox_manifest;
    #[cfg(feature = "plugin-sandbox")]
    pub use crate::plugin_sandbox::__fuzz_read_artifact as read_sandbox_artifact;
    // The guest-supplied fragment tree becomes browser markup: a bug here is stored XSS.
    #[cfg(feature = "plugin-sandbox")]
    pub use crate::plugin_sandbox::__fuzz_render_fragment as render_sandbox_fragment;

    pub use crate::form::__fuzz_decode_urlencoded as decode_urlencoded_form;
    #[cfg(feature = "inbound-mail")]
    pub use crate::inbound_mail::{
        __fuzz_parse_address_list as parse_address_list, __fuzz_parse_generic as parse_generic,
        __fuzz_parse_mailgun_form_data as parse_mailgun_form_data, __fuzz_parse_ses as parse_ses,
    };
}

#[cfg(feature = "db")]
pub use hooks::{
    DraftField, FieldDiff, MutationContext, MutationHooks, MutationOp, NoHooks, Patch, UpdateDraft,
};
pub mod etag;
/// Traced outbound HTTP client with retries and test mocks.
///
/// See [`http_client::Client`] for the full API. The module is exposed as
/// `autumn_web::http` so handler code can write `use autumn_web::http::Client`.
#[cfg(feature = "http-client")]
pub mod http_client;
/// The rustls crypto provider for framework TLS: `aws-lc-rs` with
/// post-quantum key exchange first.
#[cfg(any(
    feature = "http-client",
    feature = "postgres",
    feature = "redis",
    feature = "tls",
    feature = "mail",
    feature = "iroh"
))]
pub mod tls_provider;
// TLS for the framework's `reqwest` clients: the post-quantum provider and Mozilla roots.
#[cfg(any(feature = "http-client", feature = "acme"))]
pub(crate) mod reqwest_tls;
#[cfg(feature = "http-client")]
pub use http_client as http;
#[cfg(feature = "http-client")]
pub(crate) mod retry_budget;
pub(crate) mod sync_shim;
/// The crate-private types that the loom and Shuttle model checks drive.
/// Built only under `--cfg loom_models` or `--cfg shuttle_models`.
#[cfg(any(loom_models, shuttle_models))]
#[doc(hidden)]
pub mod __concurrency_models {
    pub use crate::retry_budget::{MAX_HOSTS, RetryBudget, RetryBudgets, RetryKind};
}

#[cfg(feature = "flash")]
pub mod flash;
pub(crate) mod framework_scripts;
#[cfg(feature = "htmx")]
pub mod htmx;
/// Declarative live-broadcast trait for `#[repository(Model, broadcasts = "topic")]`.
///
/// Implement [`live::LiveFragment`] on a model to enable automatic `hx-swap-oob`
/// broadcasts after each `save`/`update`/`delete_by_id` call. Requires the
/// `ws`, `maud`, and `htmx` features.
#[cfg(all(feature = "htmx", feature = "maud"))]
pub mod live;
pub mod lock;
pub mod log;
pub(crate) mod logging;
/// Project typed JSON endpoints as Model Context Protocol (MCP) tools so AI
/// agents can call the real, authenticated handler pipeline.
///
/// Enable with the Cargo feature `mcp` (which implies `openapi`).
#[cfg(feature = "mcp")]
pub mod mcp;
pub mod middleware;
/// Content-negotiated success responder (`Negotiate` / `Negotiated` / `Format`).
#[cfg(feature = "maud")]
pub mod negotiate;
pub mod notifications;
pub mod openapi;
pub mod pagination;
pub mod paths;
/// Render server-side templates to downloadable PDF documents.
///
/// Enable with the Cargo feature `pdf`.
#[cfg(feature = "pdf")]
pub mod pdf;
/// Eager-loading (preload) runtime for `#[model]` associations.
///
/// See [`preload`] for [`preload::Preloaded`], [`preload::NotLoaded`], and the
/// [`preload::Preloadable`] trait that generated code implements.
pub mod preload;
pub mod prelude;
#[cfg(feature = "push")]
pub mod push;
/// Compile-time per-route database query budgets (#1667).
///
/// See [`query_budget::StaticQueryBudget`] and the
/// [`query_budget`](macro@crate::query_budget) attribute macro.
pub mod query_budget;
/// Build-checked typed contracts between two Autumn services (issue #1755).
///
/// See the [`wire`] module for the mechanism and `docs/guide/wire-contracts.md`
/// for the guide.
pub mod wire;
pub use paths::PathExt;
#[cfg(feature = "presence")]
pub mod presence;
#[cfg(all(feature = "presence", feature = "maud"))]
pub use presence::presence_badge;
#[cfg(all(
    feature = "presence",
    feature = "ws",
    feature = "maud",
    feature = "htmx"
))]
pub use presence::presence_stream;
#[cfg(feature = "presence")]
pub use presence::{Presence, PresenceEntry, PresenceEvent, PresenceHandle};
pub(crate) mod route;
pub use admission::Criticality;
pub use route::{RepositoryApiMeta, Route, RouteGroup, RouteIdempotency, RouteTimeout};
// Lets a hand-built `Route { .. }` name all its field types from the crate root.
pub use seo::SeoRouteDefaults;
/// First-class Markdown rendering with frontmatter parsing and SSG integration.
///
/// Enable with the Cargo feature `markdown`.
#[cfg(feature = "markdown")]
pub mod markdown;
/// Redis `PING` health indicator (issue #3059).
#[cfg(feature = "redis")]
pub mod redis_health;
/// Process-wide rustls `CryptoProvider` guard for TLS Redis (`rediss://`)
/// URLs — see [`redis_tls::open_client`] (issue #2172).
#[cfg(feature = "redis")]
pub mod redis_tls;
/// Pluggable error reporting: catch handler panics and route panics + 5xx
/// responses to configured [`ErrorReporter`](reporting::ErrorReporter)s.
///
/// Enabled by the `error-reporting` Cargo feature (on by default). The
/// `reporting` feature adds failure capture, the `capsule` module.
#[cfg(feature = "error-reporting")]
pub mod reporting;
pub mod scheduler;
pub mod security;
pub mod session;
/// Live-traffic shadow mirroring and response diffing.
///
/// Samples `GET`/`HEAD` traffic to a candidate build and compares the two
/// responses before cutover (issue #1653) — see
/// `docs/guide/staged-deploys.md`.
pub mod shadow;
/// URL-safe slug generation (`slugify`).
///
/// Shared by the scaffold generator's `slug:slug{from:...}` DSL token and any
/// hand-written app. Also holds `contains_letter_or_number`, the input check
/// `slugify` cannot answer because it never returns an empty string.
pub mod slug;
pub use slug::{contains_letter_or_number, slugify};
#[cfg(feature = "redis")]
pub(crate) mod session_redis;
#[cfg(feature = "sla")]
pub mod sla;
pub mod sse;
/// Static site generation support.
pub mod static_gen;
pub mod step_up;
#[cfg(feature = "storage")]
pub mod storage;
pub mod tenancy;
pub mod tenant_cell;
pub mod time;
pub mod time_zone;
pub mod user_agent;

pub mod events;
#[cfg(feature = "experiments")]
pub mod experiments;
#[cfg(feature = "feature-flags")]
pub mod feature_flags;
pub mod form;
#[cfg(feature = "gdpr")]
pub mod gdpr;
#[cfg(feature = "graph")]
pub mod graph;
pub mod job;
pub mod job_tracking;
/// Schema.org structured data: [`json_ld::JsonLd`] nodes rendered as
/// escaped `<script type="application/ld+json">` blocks.
pub mod json_ld;
/// Safe, method-aware link helpers: [`links::link_to`] anchors and
/// [`links::button_to`] CSRF-protected action buttons.
pub mod links;
#[cfg(feature = "nested-form")]
pub mod nested_form;
pub mod payload_version;
pub(crate) mod ppm;
#[cfg(feature = "repl")]
pub mod repl;
#[cfg(feature = "runtime-config")]
pub mod runtime_config;
#[cfg(feature = "seed")]
pub mod seed;
#[cfg(feature = "slo")]
pub mod slo;
#[cfg(feature = "slo")]
pub mod slo_meter;

// ── Fake-seeder registration forwarding ─────────────────────────────────────
//
// `#[model]` always calls `__autumn_register_fake_seeder!`. A `#[cfg(feature = "seed")]` in the
// emitted code would test the application's features, not autumn-web's, so the cfg lives on
// these two macro definitions instead: a real registration with `seed`, a no-op without.

/// Register a model's factory as a CLI-callable fake seeder (internal; invoked
/// by `#[model]`). Expands to an `inventory::submit!` of a
/// [`seed::FakeSeeder`](crate::seed::FakeSeeder).
#[cfg(feature = "seed")]
#[macro_export]
#[doc(hidden)]
macro_rules! __autumn_register_fake_seeder {
    ($model:ty, $name:expr) => {
        $crate::reexports::inventory::submit! {
            $crate::seed::FakeSeeder {
                model: $name,
                run: |__pool, __count| ::std::boxed::Box::pin(async move {
                    <$model>::factory().fake().create_many(__count, __pool).await.len()
                }),
            }
        }
    };
}

/// No-op fake-seeder registration (internal): emitted when autumn-web is built
/// without the `seed` feature, so `#[model]` compiles unchanged.
#[cfg(not(feature = "seed"))]
#[macro_export]
#[doc(hidden)]
macro_rules! __autumn_register_fake_seeder {
    ($model:ty, $name:expr) => {};
}

// ── Console REPL registration forwarding ────────────────────────────────────
//
// Same pattern as the fake seeder: autumn-web's `repl` feature selects the body, so Rhai reaches
// a build only when that feature is on.

/// Register a model with the console REPL (internal; invoked by `#[model]`).
///
/// `serde` projects a row through its `Serialize` impl. `fields [...]` projects
/// the listed fields through a view struct that keeps their serde attributes
/// (a model with `#[classified]` columns has no `Serialize` impl).
#[cfg(feature = "repl")]
#[macro_export]
#[doc(hidden)]
macro_rules! __autumn_register_repl_model {
    ($model:ty, $name:expr, $table:expr, [$($field:literal),* $(,)?], serde) => {
        $crate::__autumn_register_repl_model!(@entry $name, $table, [$($field),*]);
        impl $crate::repl::ReplRow for $model {
            fn to_repl_value(
                &self,
            ) -> ::core::result::Result<$crate::reexports::serde_json::Value, ::std::string::String>
            {
                $crate::reexports::serde_json::to_value(self)
                    .map_err(|err| ::std::string::ToString::to_string(&err))
            }
        }
    };
    (
        $model:ty, $name:expr, $table:expr, [$($field:literal),* $(,)?],
        fields [$($(#[$attr:meta])* $ident:ident : $ty:ty),* $(,)?]
    ) => {
        $crate::__autumn_register_repl_model!(@entry $name, $table, [$($field),*]);
        impl $crate::repl::ReplRow for $model {
            fn to_repl_value(
                &self,
            ) -> ::core::result::Result<$crate::reexports::serde_json::Value, ::std::string::String>
            {
                #[derive(::serde::Serialize)]
                struct __AutumnReplView {
                    $($(#[$attr])* $ident: $ty,)*
                }
                let view = __AutumnReplView {
                    $($ident: ::core::clone::Clone::clone(&self.$ident),)*
                };
                $crate::reexports::serde_json::to_value(&view)
                    .map_err(|err| ::std::string::ToString::to_string(&err))
            }
        }
    };
    (@entry $name:expr, $table:expr, [$($field:literal),*]) => {
        $crate::reexports::inventory::submit! {
            $crate::repl::ReplModel {
                name: $name,
                module_path: ::core::module_path!(),
                table: $table,
                fields: &[$($field),*],
            }
        }
    };
}

/// No-op REPL model registration (internal): autumn-web is built without `repl`.
#[cfg(not(feature = "repl"))]
#[macro_export]
#[doc(hidden)]
macro_rules! __autumn_register_repl_model {
    ($($tokens:tt)*) => {};
}

/// Register a repository with the console REPL (internal; invoked by
/// `#[repository]`). Registers `find_all`, `find_by_id` and `count`.
///
/// It expands in the repository's own module, so it can set the private
/// statement timeout: a call the prompt gives up on also stops on the server.
#[cfg(feature = "repl")]
#[macro_export]
#[doc(hidden)]
macro_rules! __autumn_register_repl_repository {
    ($repository:path, $pg:ty, $model:ty, $name:expr, $model_name:expr) => {
        $crate::reexports::inventory::submit! {
            $crate::repl::ReplRepository {
                name: $name,
                module_path: ::core::module_path!(),
                model: $model_name,
                find_all: |__pool, __timeout_ms| ::std::boxed::Box::pin(async move {
                    let mut __repo =
                        <$pg>::with_pool_untracked(::core::clone::Clone::clone(__pool));
                    __repo.__autumn_statement_timeout_ms =
                        ::core::option::Option::Some(__timeout_ms);
                    $crate::repl::__project_all(
                        <$pg as $repository>::find_all(&__repo).await,
                        $crate::__autumn_repl_projector!($model),
                    )
                }),
                find_by_id: |__pool, __timeout_ms, __id| ::std::boxed::Box::pin(async move {
                    let mut __repo =
                        <$pg>::with_pool_untracked(::core::clone::Clone::clone(__pool));
                    __repo.__autumn_statement_timeout_ms =
                        ::core::option::Option::Some(__timeout_ms);
                    $crate::repl::__project_one(
                        <$pg as $repository>::find_by_id(&__repo, __id).await,
                        $crate::__autumn_repl_projector!($model),
                    )
                }),
                count: |__pool, __timeout_ms| ::std::boxed::Box::pin(async move {
                    let mut __repo =
                        <$pg>::with_pool_untracked(::core::clone::Clone::clone(__pool));
                    __repo.__autumn_statement_timeout_ms =
                        ::core::option::Option::Some(__timeout_ms);
                    $crate::repl::__count(<$pg as $repository>::count(&__repo).await)
                }),
            }
        }
    };
}

/// The row projection for a repository's model (internal): `ReplRow`, then
/// `Serialize`, then an error.
#[cfg(feature = "repl")]
#[macro_export]
#[doc(hidden)]
macro_rules! __autumn_repl_projector {
    ($model:ty) => {{
        #[allow(unused_imports)]
        use $crate::repl::{__ViaNone as _, __ViaRow as _, __ViaSerde as _};
        (&&&$crate::repl::__Probe::<$model>::new()).__projector()
    }};
}

/// No-op REPL repository registration (internal): autumn-web is built without
/// `repl`.
#[cfg(not(feature = "repl"))]
#[macro_export]
#[doc(hidden)]
macro_rules! __autumn_register_repl_repository {
    ($($tokens:tt)*) => {};
}

/// Widget story gallery (issue #1526).
///
/// Browsable `/_stories` UI plus a CI anti-rot registry of zero-arg widget
/// render examples.
#[cfg(feature = "maud")]
pub mod stories;
pub mod task;
pub mod telemetry;
pub mod ui;
/// Widget packs: the plugin seam for widgets (issue #3400).
///
/// See [`widget_pack`] for the widget contract and
/// [`widget_pack::WidgetPack`].
#[cfg(feature = "maud")]
pub mod widget_pack;
/// Server-rendered widgets: layout, navigation, feedback and data display,
/// plus the opt-in search, social, workflow and chart families.
///
/// See [`widgets`] for the full API and the feature of each family.
pub mod widgets;
/// First-class multi-step form wizards with session-backed state and per-step validation.
///
/// See [`wizard`] for the full API including [`wizard::WizardContext`] and
/// [`wizard::wizard_progress`].
#[cfg(feature = "wizard")]
pub mod wizard;
/// Changeset type carrying submitted values + per-field errors.
pub use form::Changeset;
/// Changeset form extractor — decodes body + validates, captures errors in [`form::Changeset`].
pub use form::ChangesetForm;
/// Trait implemented for all `validator::Validate` types to produce a [`Changeset`].
pub use form::IntoChangeset;
#[cfg(all(feature = "maud", feature = "nested-form"))]
pub use nested_form::{InputsForOptions, RowScope, inputs_for, nested_row_fragment};
/// Nested (`has_many`) form binding: parent + one child collection.
#[cfg(feature = "nested-form")]
pub use nested_form::{
    NestedChangeset, NestedChangesetForm, NestedChild, NestedRow, decode_nested_urlencoded,
};
pub mod data;
pub mod input;
pub mod normalize;
#[cfg(feature = "db")]
pub mod outbox;
pub mod validation;
pub mod webhook;
#[cfg(feature = "http-client")]
pub mod webhook_outbound;
/// Project tagged routes as `WebMCP` tools for the agent in the user's
/// browser. Enable with the Cargo feature `webmcp` (it implies `mcp`).
#[cfg(feature = "webmcp")]
pub mod webmcp;
#[cfg(feature = "ws")]
pub mod ws;

/// Keep the items only when the `postgres` feature is on (#2605).
///
/// Generated code that names a Postgres type uses this. Semver-exempt.
#[cfg(feature = "postgres")]
#[doc(hidden)]
#[macro_export]
macro_rules! __if_postgres {
    ($($item:tt)*) => {
        $($item)*
    };
}

/// See the `postgres` variant. Without `postgres`, drop the items.
#[cfg(not(feature = "postgres"))]
#[doc(hidden)]
#[macro_export]
macro_rules! __if_postgres {
    ($($item:tt)*) => {};
}

/// Private runtime helpers for code generated by Autumn proc macros.
///
/// This module is semver-exempt. Do not use it directly.
#[doc(hidden)]
pub mod __private {
    // The dependencies `__string_id!` names, so a crate that declares an id
    // needs none of them itself.
    #[cfg(feature = "db")]
    pub use ::diesel;
    pub use ::inventory;
    pub use ::serde;
    pub use ::serde_json;

    /// The current tenant as a `String`, for generated code that compares it
    /// with a `String` column.
    #[must_use]
    pub fn current_tenant_string() -> Option<String> {
        crate::tenancy::TenantId::current().map(crate::tenancy::TenantId::into_string)
    }

    /// `#[model]` calls this for a `tenant_id: String` or
    /// `tenant_id: Option<String>` field, so the build warns at the field.
    #[deprecated(
        since = "0.13.0",
        note = "declare `tenant_id: autumn_web::tenancy::TenantId` (or \
                `Option<TenantId>`); a `String` tenant_id goes away in a later release"
    )]
    pub const fn string_tenant_id_field() {}

    #[cfg(feature = "db")]
    pub use crate::db::is_retryable_txn_error;
    #[cfg(feature = "db")]
    pub use crate::db::maybe_immediate_transaction;
    #[cfg(feature = "db")]
    pub use crate::db::note_route_statement_timeout;
    #[cfg(feature = "db")]
    pub use crate::db::scoped_immediate_transaction;
    #[cfg(feature = "db")]
    pub use crate::db::scoped_transaction;
    #[cfg(all(feature = "db", not(feature = "sqlite")))]
    pub use crate::db::set_session_timeout;
    #[cfg(feature = "db")]
    pub use crate::db::unless_empty_update;
    #[cfg(feature = "db")]
    pub use crate::ledger::LedgeredTableDescriptor;
    pub use crate::one_handler::one_handler;
    #[cfg(feature = "db")]
    pub use crate::repository::position_advisory_lock;
    #[cfg(feature = "db")]
    pub use crate::repository::{position_retry_delay, position_skips_locked_rows};
    #[cfg(all(feature = "db", feature = "ws"))]
    pub use crate::repository_commit_hooks::CURRENT_CHANNELS;
    #[cfg(feature = "db")]
    pub use crate::repository_commit_hooks::{
        RepositoryCommitHookDescriptor, catch_repository_after_hook_unwind,
        discard_repository_commit_hook_pending, enqueue_repository_commit_hook_on_conn,
        enqueue_repository_commit_hook_pending_on_conn,
        enqueue_repository_commit_hooks_bulk_on_conn,
        enqueue_repository_commit_hooks_pending_bulk_on_conn,
        finalize_repository_commit_hook_after_hook, kick_repository_commit_hook_dispatcher,
        mark_repository_commit_hook_after_hook_failed, register_repository_commit_hook_runner,
        start_repository_commit_hook_pending_finalizer_heartbeat,
        start_repository_commit_hook_worker,
    };
    #[cfg(feature = "db")]
    pub use crate::repository_commit_hooks::{
        clear_global_channels, get_global_channels, set_global_channels,
    };
    #[cfg(feature = "db")]
    pub use crate::version_history::VersionedRepositoryDescriptor;

    pub use crate::router::check_sunset;

    // Bounds cyclic `#[factory_assoc]` chains across one `create()` chain. Task-local, not
    // thread-local: the future can migrate between worker threads.
    tokio::task_local! {
        pub static FACTORY_DEPTH: u32;
    }

    /// Borrowed twin of [`crate::TransitionEffect`] for the `on_commit` job
    /// payload.
    ///
    /// The `#[state_machine]` `on_commit` codegen (#1973) serializes this, so
    /// firing an effect does not copy the literal model/field/state names into
    /// owned `String`s only for `serde_json::to_value` to copy them again.
    ///
    /// Serializes to exactly the JSON `TransitionEffect` does (same field
    /// names, same order), so the job still receives a `TransitionEffect`. The
    /// `From` impl destructures `TransitionEffect` exhaustively: a field added
    /// there fails to compile here until this twin carries it too.
    #[derive(serde::Serialize)]
    pub struct TransitionEffectRef<'a> {
        pub model: &'a str,
        pub field: &'a str,
        pub record_id: &'a str,
        pub from_state: &'a str,
        pub to_state: &'a str,
        pub idempotency_key: &'a str,
    }

    impl<'a> From<&'a crate::TransitionEffect> for TransitionEffectRef<'a> {
        fn from(effect: &'a crate::TransitionEffect) -> Self {
            let crate::TransitionEffect {
                model,
                field,
                record_id,
                from_state,
                to_state,
                idempotency_key,
            } = effect;
            Self {
                model,
                field,
                record_id,
                from_state,
                to_state,
                idempotency_key,
            }
        }
    }
}

pub use crate::router::RouteVersionMetadata;

/// Create a new [`app::AppBuilder`] for configuring and launching an Autumn server.
///
/// This is the primary entry point for every Autumn application.
///
/// # Examples
///
/// ```rust,no_run
/// use autumn_web::prelude::*;
///
/// #[get("/")]
/// async fn index() -> &'static str { "hello" }
///
/// #[autumn_web::main]
/// async fn main() {
///     autumn_web::app()
///         .routes(routes![index])
///         .run()
///         .await;
/// }
/// ```
pub use app::app;
pub use app::{ApiVersion, RegisteredApiVersions};
/// Async database connection extractor.
///
/// Declare `db: Db` in a handler signature to get a pooled Postgres
/// connection. See [`db::Db`] for full documentation and examples.
#[cfg(feature = "db")]
pub use db::Db;

/// Transaction options (isolation level + retry policy) and the savepoint
/// helper for [`Db::tx_with`]. See [`db::TxOptions`].
#[cfg(feature = "db")]
pub use db::{IsolationLevel, TxOptions, savepoint};

/// Lazy database connection extractor.
///
/// Use `LazyDb` instead of `Db` in a handler that also takes a body
/// extractor (`Form`, `Json`, `Multipart`, ...). `Db` checks out a pooled
/// connection before the body is read. `LazyDb` waits until the handler
/// calls [`db::LazyDb::checkout`]. See [`db::LazyDb`] for the full contract
/// and an example.
#[cfg(feature = "db")]
pub use db::LazyDb;

/// The runtime database connection type (Postgres by default; `SQLite` under the
/// `sqlite` feature). Named by generated `#[repository]`/`#[model]` code as
/// `::autumn_web::RuntimeConnection`. See [`db::RuntimeConnection`].
#[cfg(feature = "db")]
pub use db::RuntimeConnection;

/// The runtime diesel query backend (`diesel::pg::Pg` by default;
/// `diesel::sqlite::Sqlite` under the `sqlite` feature). Named by generated
/// `#[repository]`/`#[model]` code as `::autumn_web::RuntimeBackend`. See
/// [`db::RuntimeBackend`].
#[cfg(feature = "db")]
pub use db::RuntimeBackend;

/// Framework error type and result alias.
///
/// [`AutumnError`] wraps any `Error + Send + Sync` with an HTTP status code.
/// [`AutumnResult<T>`] is `Result<T, AutumnError>`.
/// See the [`error`] module for details.
pub use error::{AutumnError, AutumnResult};

pub use tenant_cell::{
    QuotaExceeded, TenantAllocationError, TenantArena, TenantBytes, TenantCell, TenantCellHandle,
    TenantCellRegistry, TenantString,
};

/// Paginated list response wrapper with navigation metadata.
///
/// See the [`pagination`] module for the full query contract and usage
/// patterns.
pub use pagination::Page;

/// Pagination parameters extracted from the query string.
///
/// See the [`pagination`] module for the full query contract and usage
/// patterns.
pub use pagination::PageRequest;

/// Allowlisted sort/filter parameters extracted from the query string, and the
/// canonical [`SortDir`] direction. Compose with [`PageRequest`] to drive the
/// `#[repository]`-generated `list()` method.
///
/// See the [`pagination`] module for the security model (the allowlist is the
/// injection boundary) and the query contract.
pub use pagination::{ListQuery, SortDir};

/// Cursor pagination response wrapper. Companion to [`CursorRequest`]
/// for keyset/seek pagination of real-time feeds.
///
/// See the [`pagination`] module for the full query contract and usage
/// patterns.
pub use pagination::CursorPage;

/// Eager-loaded record wrapper and the typed `NotLoaded` accessor error.
///
/// See the [`preload`] module for declaring `#[belongs_to]` / `#[has_many]` /
/// `#[has_one]` associations and loading them with a `#[repository]`
/// `preload(...)` call.
pub use preload::{NotLoaded, Preloaded};

/// Cursor pagination parameters extracted from the query string.
///
/// See the [`pagination`] module for the full query contract and usage
/// patterns.
pub use pagination::CursorRequest;

/// Auto-validating extractor. Wraps `Json<T>`, `Form<T>`, or `Query<T>`
/// and validates via `validator::Validate` before the handler runs.
/// Returns 422 with structured error details on validation failure.
pub use validation::Valid;

/// Proof that `T` has passed validation. See [`validation`] module.
pub use validation::Validated;

/// Declare who may submit an input type. See [`input`].
pub use autumn_macros::Input;

/// htmx version string embedded in the binary.
///
/// Useful for cache-busting or diagnostic logging. The corresponding
/// minified JS is served automatically at `/static/js/htmx.min.js`.
#[cfg(feature = "htmx")]
pub use htmx::{
    AUTUMN_WIDGETS_JS_PATH, HTMX_CSRF_JS_PATH, HTMX_JS, HTMX_JS_PATH, HTMX_SSE_JS,
    HTMX_SSE_JS_PATH, HTMX_VERSION, IDIOMORPH_JS, IDIOMORPH_JS_PATH,
};
#[cfg(all(feature = "htmx", feature = "maud"))]
pub use htmx::{HtmxFragments, OobSwap};
/// Trait for rendering a model instance as an htmx `hx-swap-oob` fragment.
///
/// Implement this on your model and declare `broadcasts = "topic"` on the
/// `#[repository]` attribute to enable automatic live broadcasts.
#[cfg(all(feature = "htmx", feature = "maud"))]
pub use live::LiveFragment;
#[cfg(feature = "mail")]
pub use mail::{
    Mail, MailAttachment, MailConfig, MailDeliveryQueue, MailDeliveryQueueHandle, MailError,
    MailTransport, Mailer, SmtpConfig, TlsMode, Transport,
};
/// Extension trait adding `.validate()` to all `validator::Validate` types.
pub use validation::ValidateExt;

// ── Proc-macro re-exports ──────────────────────────────────────────

/// Annotate an async function as a `DELETE` route handler.
///
/// Generates a companion function that returns a [`crate::route::Route`]
/// pairing the path with an Axum handler. In debug builds
/// `#[axum::debug_handler]` is applied automatically for better error
/// messages (zero cost in release).
///
/// # Examples
///
/// ```rust,no_run
/// use autumn_web::prelude::*;
///
/// #[delete("/items/{id}")]
/// async fn remove_item() -> &'static str {
///     "removed"
/// }
/// ```
pub use autumn_macros::delete;

/// Enrich a route handler's auto-generated `OpenAPI` documentation.
///
/// See the [`openapi`] module and the [`autumn_macros::api_doc`]
/// attribute docs for details on the supported keys.
///
/// # Example
///
/// ```rust,no_run
/// use autumn_web::prelude::*;
///
/// #[get("/users/{id}")]
/// #[api_doc(summary = "Fetch a user by id", tag = "users")]
/// async fn get_user(Path(id): Path<i32>) -> String {
///     format!("User {id}")
/// }
/// ```
pub use autumn_macros::api_doc;

/// Annotate an async function as a `GET` route handler.
///
/// Generates a companion function that returns a [`crate::route::Route`]
/// pairing the path with an Axum handler. In debug builds
/// `#[axum::debug_handler]` is applied automatically for better error
/// messages (zero cost in release).
///
/// # Examples
///
/// ```rust,no_run
/// use autumn_web::prelude::*;
///
/// #[get("/hello")]
/// async fn hello() -> &'static str {
///     "Hello, Autumn!"
/// }
/// ```
pub use autumn_macros::get;
/// Annotate an async function as a first-class inbound mail handler.
///
/// See [`inbound_mail`] for usage documentation.
#[cfg(feature = "inbound-mail")]
pub use autumn_macros::inbound_mail;
/// Collect mailer preview registrations into an `AppBuilder`.
#[cfg(feature = "mail")]
pub use autumn_macros::mail_previews;
/// Generate ergonomic `send_*` and `deliver_later_*` helpers for mailer impls.
#[cfg(feature = "mail")]
pub use autumn_macros::mailer;
/// Register zero-argument mail template previews for the dev mail UI.
#[cfg(feature = "mail")]
pub use autumn_macros::mailer_preview;
/// Set up the Tokio async runtime for an Autumn application.
///
/// A thin wrapper around `#[tokio::main]`. The real framework setup
/// happens inside [`app::AppBuilder::run`].
///
/// # Examples
///
/// ```rust,no_run
/// use autumn_web::prelude::*;
///
/// #[get("/")]
/// async fn index() -> &'static str { "hi" }
///
/// #[autumn_web::main]
/// async fn main() {
///     autumn_web::app()
///         .routes(routes![index])
///         .run()
///         .await;
/// }
/// ```
///
/// # Tuning the runtime
///
/// The attribute owns the `tokio::runtime::Builder` call, so its optional
/// arguments reach the builder knobs an app would otherwise have to drop the
/// macro to set: `flavor` (`"multi_thread"`, the default, or
/// `"current_thread"`), `worker_threads`, `max_blocking_threads`,
/// `thread_name`, `thread_stack_size`, `thread_keep_alive` (a duration string
/// such as `"30s"`), and `configure` — the path of a
/// `fn(&mut tokio::runtime::Builder)` that runs last, after the others, for
/// everything the list does not name.
///
/// ```rust,no_run
/// use autumn_web::prelude::*;
/// use autumn_web::reexports::tokio;
///
/// #[get("/")]
/// async fn index() -> &'static str { "hi" }
///
/// fn tune_runtime(builder: &mut tokio::runtime::Builder) {
///     builder.global_queue_interval(64);
/// }
///
/// #[autumn_web::main(worker_threads = 4, thread_name = "autumn-worker", configure = tune_runtime)]
/// async fn main() {
///     autumn_web::app()
///         .routes(routes![index])
///         .run()
///         .await;
/// }
/// ```
///
/// With no arguments the runtime is `Builder::new_multi_thread().enable_all()`
/// — tokio's defaults, which is what most apps should keep. Autumn's own
/// background work (jobs, scheduled tasks, the mailer) shares this runtime, so
/// a worker count set below what the machine offers throttles that too.
pub use autumn_macros::main;
/// Annotate an async function as a deterministic simulation test (S-1797).
///
/// Expands into a synchronous `#[test]` that reads a seed from
/// `AUTUMN_SIM_SEED` (hex `0x..` or decimal, default `0`), builds a paused
/// current-thread runtime, constructs a [`sim::Sim`] from the seed, runs the
/// body, and prints a copy-pasteable replay line on panic. The function must be
/// `async` and take exactly one argument — the [`sim::Sim`] handle.
///
/// See the [`sim`] module for the full quick-start.
pub use autumn_macros::sim_test;
/// Author a widget story for the `/_stories` gallery:
/// `story!{ "Group", "Name", { ... } }`.
///
/// Also available as [`stories::story`], the macro's module home.
#[cfg(feature = "maud")]
pub use autumn_macros::story;

/// Annotate an OAuth2/OIDC callback handler.
///
/// Convenience alias for `#[get(...)]` with callback-focused naming.
pub use autumn_macros::oauth2_callback;
/// Derive Diesel and Serde traits for a database model struct.
///
/// Applies `Queryable`, `Selectable`, `Insertable`, `Serialize`, and
/// `Deserialize` derives plus a `#[diesel(table_name = ...)]` attribute.
/// The table name is either specified explicitly or inferred from the
/// struct name (`PascalCase` -> `snake_case` + `s`).
///
/// # Examples
///
/// Explicit table name:
///
/// ```rust,ignore
/// use autumn_web::model;
///
/// #[model(table = "users")]
/// pub struct User {
///     pub id: i64,
///     pub name: String,
/// }
/// ```
///
/// Inferred table name (`BlogPost` -> `blog_posts`):
///
/// ```rust,ignore
/// use autumn_web::model;
///
/// #[model]
/// pub struct BlogPost {
///     pub id: i64,
///     pub title: String,
/// }
/// ```
///
/// # Maintained derived columns
///
/// `#[belongs_to(Post, counter_cache)]` maintains `posts.comment_count` from
/// this model's repository. `#[derivation]` is its filtered and weighted
/// superset (#1769): it maintains a `count` or a `sum(<field>)` over the child
/// rows a filter accepts, on a column of the parent.
///
/// ```rust,ignore
/// use autumn_web::model;
///
/// #[model(table = "comments")]
/// #[belongs_to(Post, fk = post_id)]
/// #[derivation(Post, column = "published_comment_count", filter = published)]
/// #[derivation(Post, column = "visible_score", transform = sum(score),
///              filter = published && score > 0)]
/// pub struct Comment {
///     #[id]
///     pub id: i64,
///     pub post_id: i64,
///     pub published: bool,
///     pub score: i64,
/// }
/// ```
///
/// Write it **below** `#[model]`, which consumes it. Both columns are
/// maintained by every generated repository mutation, inside the same
/// transaction as the row mutation, with atomic set-based SQL. The filter is
/// lowered to a Rust predicate and to a SQL predicate from one declaration, so
/// the two cannot disagree; it accepts `bool`, integer and `String` fields and
/// their `Option` forms.
///
/// The parent column is the application's migration (`BIGINT NOT NULL DEFAULT
/// 0`). Each derivation is content-addressed, so a changed definition enqueues a
/// resumable backfill at startup. See the [`derivation`] module for the
/// registry, backfill and status API, `GET /actuator/derivations` for state and
/// drift, and `docs/guide/derivations.md` for the guide.
#[cfg(feature = "db")]
pub use autumn_macros_model::model;

/// Adds the serde attributes that each `Patch<T>` field of a hand-written struct needs.
///
/// See [`hooks::Patch`].
#[cfg(feature = "db")]
pub use autumn_macros::patch_input;

/// Derive a repository with CRUD operations and derived queries.
///
/// See [`macro@repository`] for details.
#[cfg(feature = "db")]
pub use autumn_macros_repository::repository;

/// Define a service for cross-model orchestration and non-DB side effects.
///
/// Generates a `XxxServiceImpl` struct with dependency injection.
/// Use when logic spans multiple repositories or involves non-DB work.
/// For single-model CRUD, use [`macro@repository`] instead.
///
/// # Examples
///
/// ```rust,ignore
/// use autumn_web::service;
///
/// #[service]
/// pub trait OrderService {
///     fn deps(order_repo: PgOrderRepository, inventory_repo: PgInventoryRepository);
/// }
///
/// impl OrderServiceImpl {
///     pub async fn place_order(&self, req: PlaceOrderRequest) -> AutumnResult<Order> {
///         let order = self.order_repo.save(&req.into()).await?;
///         self.inventory_repo.reserve(order.id).await?;
///         Ok(order)
///     }
/// }
/// ```
#[cfg(feature = "db")]
pub use autumn_macros_model::service;

/// Mark a typed handler as a service endpoint (issue #1755).
///
/// **Experimental** — see `STABILITY.md`.
///
/// See the [`wire`] module for the mechanism and
/// `docs/guide/wire-contracts.md` for the guide.
pub use autumn_macros::endpoint;

/// Check every service call in a function against the callee's contract
/// (issue #1755).
///
/// **Experimental** — see `STABILITY.md`.
pub use autumn_macros::contract_checked;

/// Derive a type's serde-visible wire shape (issue #1755).
///
/// **Experimental** — see `STABILITY.md`.
pub use autumn_macros::WireShape;

/// Generate a typed client for another Autumn service's endpoints (issue #1755).
///
/// **Experimental** — see `STABILITY.md`.
///
/// The generated methods call through [`http_client::Client`], so this needs
/// the `http-client` feature.
#[cfg(feature = "http-client")]
pub use autumn_macros::wire_client;

/// Annotate an async function as a `PATCH` route handler.
///
/// Generates a companion function that returns a [`crate::route::Route`]
/// and a typed `__autumn_path_{name}(…) -> String` path helper.
///
/// # Examples
///
/// ```rust,no_run
/// use autumn_web::patch;
///
/// #[patch("/items/{id}")]
/// async fn patch_item() -> &'static str {
///     "patched"
/// }
/// ```
pub use autumn_macros::patch;

/// Emit a `pub mod paths { … }` re-exporting typed path helpers.
///
/// Takes the same comma-separated handler list as [`routes!`]. Invoke once
/// in the module where your handlers live:
///
/// ```ignore
/// autumn_web::paths![show_post, create_post];
/// // callers can then: use crate::routes::paths;
/// //                    paths::show_post(42)
/// ```
pub use autumn_macros::paths;

/// HTTP redirect response.
///
/// Re-exported from [Axum](https://docs.rs/axum) so route handlers can
/// return a redirect without a direct `axum` dependency.
///
/// Use [`Redirect::to`] with a path helper:
///
/// ```ignore
/// use autumn_web::Redirect;
/// Redirect::to(&paths::show_post(id))
/// ```
pub use axum::response::Redirect;

/// Annotate an async function as a `POST` route handler.
///
/// Generates a companion function that returns a [`crate::route::Route`]
/// pairing the path with an Axum handler. In debug builds
/// `#[axum::debug_handler]` is applied automatically for better error
/// messages (zero cost in release).
///
/// # Examples
///
/// ```rust,no_run
/// use autumn_web::prelude::*;
///
/// #[post("/items")]
/// async fn create_item() -> &'static str {
///     "created"
/// }
/// ```
pub use autumn_macros::post;

/// Annotate an async function as a `PUT` route handler.
///
/// Generates a companion function that returns a [`crate::route::Route`]
/// pairing the path with an Axum handler. In debug builds
/// `#[axum::debug_handler]` is applied automatically for better error
/// messages (zero cost in release).
///
/// # Examples
///
/// ```rust,no_run
/// use autumn_web::prelude::*;
///
/// #[put("/items/{id}")]
/// async fn update_item() -> &'static str {
///     "updated"
/// }
/// ```
pub use autumn_macros::put;

/// Collect route-annotated handlers into a `Vec<Route>`.
///
/// Each handler must have been annotated with a route macro ([`get`],
/// [`post`], [`put`], [`delete`]) which generates a companion
/// `__autumn_route_info_{name}()` function.
///
/// # Examples
///
/// ```rust,no_run
/// use autumn_web::prelude::*;
///
/// #[get("/hello")]
/// async fn hello() -> &'static str { "hello" }
///
/// #[post("/create")]
/// async fn create() -> &'static str { "created" }
///
/// # #[autumn_web::main]
/// # async fn main() {
/// let all_routes = routes![hello, create];
/// autumn_web::app().routes(all_routes).run().await;
/// # }
/// ```
pub use autumn_macros::routes;

/// Cache the return value of a function based on its arguments.
///
/// Wraps a function with an in-memory cache backed by a static
/// [`MokaCache`](cache::MokaCache) (default) via the [`Cache`](cache::Cache)
/// trait. Arguments must implement `Hash + Clone`; the return type must
/// be `Clone + Send + Sync + 'static`.
///
/// Use `result` to only cache `Ok` values from `Result`-returning
/// functions (common with [`AutumnResult`]).
///
/// # Examples
///
/// ```rust,ignore
/// use autumn_web::cached;
///
/// #[cached(ttl = "5m", max = 100, result)]
/// async fn get_user(id: i64) -> AutumnResult<User> {
///     db.find(id).await
/// }
/// ```
pub use autumn_macros::cached;

/// Scope every `#[cached]` method of an `impl` block by its type.
///
/// Keeps same-named associated functions in one module from sharing cache keys.
pub use autumn_macros::cached_impl;

/// Annotate an async function as a WebSocket route handler.
///
/// The function follows the **two-function pattern**: it runs at HTTP
/// upgrade time and returns a closure implementing [`ws::WsHandler`]
/// that handles the live WebSocket connection.
///
/// Generates a GET route for the WebSocket upgrade, compatible with
/// [`routes!`]. Requires the `ws` feature.
///
/// # Examples
///
/// ```rust,ignore
/// use autumn_web::prelude::*;
/// use autumn_web::ws::{WebSocket, Message, WsHandler};
///
/// #[ws("/echo")]
/// async fn echo() -> impl WsHandler {
///     |mut socket: WebSocket| async move {
///         while let Some(Ok(msg)) = socket.recv().await {
///             if let Message::Text(text) = msg {
///                 socket.send(Message::Text(text)).await.ok();
///             }
///         }
///     }
/// }
/// ```
#[cfg(feature = "ws")]
pub use autumn_macros::ws;

/// Declare a typed domain event. See [`mod@events`] module.
pub use autumn_macros::event;
/// Check a function that reads an `#[event]` payload, such as an outbox
/// topic handler. See [`mod@events`] module.
pub use autumn_macros::event_consumer;
/// Declare an on-demand background job. See [`mod@job`] module.
pub use autumn_macros::job;
/// Declare an event listener. See [`mod@events`] module.
pub use autumn_macros::listener;
/// Declare a scheduled background task. See [`mod@task`] module.
pub use autumn_macros::scheduled;
/// Declare a one-off operational task. See [`task::OneOffTaskInfo`].
pub use autumn_macros::task;

/// Extractor that yields a verified bearer-token principal for API routes.
///
/// Must be used with [`auth::RequireApiToken`] middleware. See the
/// [`auth`] module for a complete quick-start example.
pub use auth::ApiToken;

/// Tower layer that validates `Authorization: Bearer <token>` on API routes.
///
/// Verifies tokens against any [`auth::ApiTokenStore`] implementation.
/// Returns `401 Unauthorized` for missing, unknown, revoked, or expired tokens.
pub use auth::RequireApiToken;

/// Scoped service-token types and helpers: mint named, scoped, optionally
/// expiring tokens whose granted scopes flow into the policy layer.
pub use auth::{
    ApiTokenScopes, IssueTokenSpec, TokenMetadata, VerifiedToken, issue_scoped_api_token,
    list_api_tokens, rotate_api_token,
};

/// Postgres-backed API token store (requires the `postgres` feature).
///
/// Production replacement for [`auth::InMemoryApiTokenStore`]. Hashes tokens
/// at rest and persists them across restarts. Use with [`API_TOKEN_MIGRATIONS`]
/// for dev/test startup checks; `autumn migrate` applies the token-table
/// framework migration in production.
#[cfg(feature = "postgres")]
pub use auth::DbApiTokenStore;

/// Embedded Diesel migrations for the `api_tokens` table (requires `db` feature).
///
/// Pass to `app().migrations()` so that dev/test startup migration checks can
/// create and validate the `api_tokens` table alongside your application
/// migrations.
#[cfg(feature = "db")]
pub use auth::API_TOKEN_MIGRATIONS;

/// Secure a route handler with authentication and optional role checks.
///
/// Applied before a route macro (`#[get]`, `#[post]`, etc.), this attribute
/// injects an authentication guard at the top of the handler. The guard
/// checks the session for the configured auth key (default: `"user_id"`)
/// and, when roles are specified, verifies the user's role matches.
///
/// Returns `401 Unauthorized` if not authenticated, or `403 Forbidden`
/// if the user lacks the required role.
///
/// The handler must return [`AutumnResult<T>`] so the guard can use `?`
/// to short-circuit on failure.
///
/// # Forms
///
/// - `#[secured]` -- require authentication only
/// - `#[secured("admin")]` -- require a specific role
/// - `#[secured("admin", "editor")]` -- require any of the listed roles
///
/// # Examples
///
/// ```rust,no_run
/// use autumn_web::prelude::*;
///
/// #[get("/dashboard")]
/// #[secured]
/// async fn dashboard() -> AutumnResult<&'static str> {
///     Ok("welcome")
/// }
///
/// #[get("/admin")]
/// #[secured("admin")]
/// async fn admin_panel() -> AutumnResult<&'static str> {
///     Ok("admin area")
/// }
///
/// #[get("/content")]
/// #[secured("admin", "editor")]
/// async fn manage_content() -> AutumnResult<&'static str> {
///     Ok("content manager")
/// }
/// ```
pub use autumn_macros::secured;

/// Declare a route handler as deliberately public (unauthenticated).
///
/// A compile-time marker that records intent: it injects no runtime guard and
/// leaves the handler signature untouched, but surfaces on the route's
/// [`ApiDoc::public`](crate::openapi::ApiDoc::public) so the build-time security
/// classifier (`autumn routes audit`) treats the route as an explicit opt-out
/// of authentication rather than an oversight.
///
/// # Example
///
/// ```rust,no_run
/// use autumn_web::prelude::*;
///
/// #[get("/pricing")]
/// #[public]
/// async fn pricing() -> &'static str { "free" }
/// ```
pub use autumn_macros::public;

/// Require fresh ("step-up") authentication before a route handler runs.
///
/// The handler is guarded by a freshness check on the session's
/// `last_strong_auth_at` claim. When the claim is missing or older than
/// `max_age` (default: 5 minutes) the request is handled as follows:
///
/// - **Browser clients**: redirect to `/reauth?return_to=<current-path>`.
/// - **API / JSON clients** (`Accept: application/json`): `401` with
///   RFC 7807 problem-details and `WWW-Authenticate: StepUp max-age=N`.
///
/// # Examples
///
/// ```rust,ignore
/// use autumn_web::prelude::*;
///
/// // Default 5-minute window.
/// #[delete("/account")]
/// #[step_up]
/// async fn destroy_account() -> AutumnResult<Redirect> {
///     Ok(Redirect::to("/bye"))
/// }
///
/// // Custom window.
/// #[post("/auth/mfa/remove")]
/// #[step_up(max_age = "2m")]
/// async fn remove_mfa() -> AutumnResult<&'static str> {
///     Ok("removed")
/// }
/// ```
pub use autumn_macros::step_up;

/// Apply a per-route rate limit that composes with the global limiter.
///
/// # Forms
///
/// - `#[throttle(limit = 5, per = "1m")]` — inline limit; keying strategy
///   matches the global limiter (`[security.rate_limit]`).
/// - `#[throttle(limit = 5, per = "1m", key = "ip" | "principal" | "token")]`
///   — inline limit with an explicit key strategy.
/// - `#[throttle("login")]` — reference a named limiter defined in
///   `[security.rate_limit.named.login]`.
///
/// Requests denied by the per-route bucket receive `429 Too Many Requests`
/// with a `Retry-After` header and the standard `x-ratelimit-*` headers.
/// [`RateLimitExempt`](crate::security::RateLimitExempt) still bypasses the
/// per-route throttle.
///
/// # Example
///
/// ```rust,ignore
/// use autumn_web::prelude::*;
///
/// #[post("/login")]
/// #[throttle(limit = 5, per = "1m", key = "ip")]
/// async fn login() -> AutumnResult<&'static str> {
///     Ok("welcome back")
/// }
/// ```
pub use autumn_macros::throttle;

/// Bound a handler's database query count at compile time.
///
/// `#[query_budget(N)]` fails the build when a statically reachable path
/// through the handler can issue more than `N` queries — the classic N+1 (a
/// repository call inside a loop over runtime-sized rows) is the canonical
/// case. Unlike the runtime tools (the dev inspector and
/// [`crate::test::TestResponse::assert_max_queries`]), the gate fires on every
/// branch, tested or not.
///
/// ```ignore
/// use autumn_web::{get, query_budget};
///
/// #[get("/posts")]
/// #[query_budget(2)]
/// async fn index(repo: PgPostRepository) -> AutumnResult<Html> {
///     let posts = repo.find_all().await?;
///     let posts = repo.preload(posts, Post::preload().author()).await?;
///     Ok(render(&posts))
/// }
/// ```
///
/// Escape hatches: `#[query_budget(unbounded, reason = "…")]` on the handler,
/// and `#[query_cost(N)]` / `#[query_exempt(reason = "…")]` on a statement.
/// See [`query_budget::StaticQueryBudget`] for the constant the expansion
/// leaves behind, and `docs/guide/query-budgets.md` for the guide.
pub use autumn_macros::query_budget;

/// Declare what an agent-operable handler is allowed to do, and check it.
///
/// `#[agent_operable(grant = TheGrant)]` derives the handler's static effect
/// set — bounded and unbounded writes, cross-tenant queries, outbound calls,
/// webhook dispatches, job enqueues — and fails the build at the offending call
/// when the declared [`agent_authority::Grant`] does not cover it. Effects it
/// cannot prove are errors, not silence; `#[agent_effect(...)]` on the
/// statement is the escape hatch, and it declares effects that are checked
/// exactly like proved ones.
///
/// ```ignore
/// use autumn_web::prelude::*;
///
/// autumn_web::authority_grant! {
///     pub RefundDrafter {
///         writes: [Refund],
///         reversibility: compensable,
///     }
/// }
///
/// #[post("/refunds")]
/// #[api_doc(mcp, summary = "Draft a refund")]
/// #[agent_operable(grant = RefundDrafter)]
/// async fn draft_refund(
///     repo: PgRefundRepository,
///     Json(body): Json<NewRefund>,
/// ) -> AutumnResult<Json<Refund>> {
///     Ok(Json(repo.create(&body).await?)) // allowed: `writes: [Refund]`
/// }
/// ```
///
/// See [`agent_authority`] for the vocabulary and
/// `docs/guide/agent-authority.md` for the guide.
pub use autumn_macros::agent_operable;

/// Gate a route handler on a named feature flag. If the flag is disabled for
/// the current actor the handler responds with `404 Not Found` (default) or
/// delegates to a custom fallback specified with `fallback = my_fn`.
///
/// Requires a [`FeatureFlagService`](crate::feature_flags::FeatureFlagService)
/// installed in the app's [`AppState`] extensions.
///
/// # Example
///
/// ```rust,ignore
/// use autumn_web::prelude::*;
///
/// #[get("/beta")]
/// #[feature_flag("beta_dashboard")]
/// async fn beta_dashboard() -> Html {
///     html! { h1 { "Beta!" } }
/// }
/// ```
#[cfg(feature = "feature-flags")]
pub use autumn_macros::feature_flag;

/// Enforce a record-level [`Policy`](crate::authorization::Policy)
/// before a handler runs. Coexists with [`secured`](macro@secured):
/// `#[secured]` answers "are you in?", `#[authorize]` answers
/// "are you allowed to act on *this record*?"
///
/// # Examples
///
/// ```rust,ignore
/// use autumn_web::prelude::*;
///
/// #[get("/posts/{id}/edit")]
/// #[authorize("update", resource = Post)]
/// async fn edit_post(post: Post) -> AutumnResult<Html> {
///     Ok(html! { h1 { (post.title) } })
/// }
/// ```
pub use autumn_macros::authorize;
/// Collect `#[job]` handlers into a `Vec<JobInfo>`.
pub use autumn_macros::jobs;
/// Collect `#[listener]` handlers into a `Vec<events::ListenerInfo>`.
pub use autumn_macros::listeners;

/// Collect `#[task]` handlers into a `Vec<task::OneOffTaskInfo>`.
pub use autumn_macros::one_off_tasks;

/// Collect `#[scheduled]` task handlers into a `Vec<TaskInfo>`.
pub use autumn_macros::tasks;

/// Collect `#[static_get]` handlers into a `Vec<StaticRouteMeta>`.
pub use autumn_macros::static_routes;

/// Annotate an async function as a statically pre-rendered GET route.
///
/// Like [`get`], this generates a route companion for Axum routing.
/// Additionally, it emits a `__autumn_static_meta_{name}()` companion
/// that registers the route for static HTML generation at build time
/// (`autumn build`).
///
/// Phase 1 restriction: path parameters (`{id}`) are **not** supported.
/// Use [`get`] for parameterized routes.
///
/// # Examples
///
/// ```rust,no_run
/// use autumn_web::prelude::*;
///
/// #[static_get("/about")]
/// async fn about() -> &'static str {
///     "About us"
/// }
/// ```
pub use autumn_macros::static_get;

/// Mark a read-path `GET` route as eligible for the edge capsule (#1790).
///
/// A compile-time marker, like [`public`]: it injects no runtime guard and
/// leaves the handler signature alone. The route macro reads it back and emits
/// an extra `__autumn_edge_route_{name}()` companion returning an
/// `autumn_edge::EdgeRoute`, while gating the native companions behind
/// `#[cfg(not(target_arch = "wasm32"))]` — so one handler source compiles for
/// both the origin binary and the `wasm32-wasip1` capsule.
///
/// Marking a handler makes it *eligible*; [`edge_routes!`](macro@edge_routes)
/// is what puts it in the capsule. Use `#[edge(needs(kv))]` when the handler
/// reads the mediated key/value seam, and install that seam at the origin with
/// `AppBuilder::with_edge_kv` (the `edge` feature).
///
/// The edge lane is read-path only, so a non-`GET` method, a `#[secured]` /
/// `#[authorize]` / `#[step_up]` / `#[throttle]` guard, or `#[static_get]` are
/// all compile errors. This macro is available with or without the `edge`
/// feature — the feature is what wires the origin-side seam, not what allows a
/// route to be marked.
///
/// # Examples
///
/// ```rust,ignore
/// use autumn_edge::prelude::{EdgeCache, Path};
/// use autumn_web::{edge, get};
///
/// #[get("/greet/{name}")]
/// #[edge]
/// async fn greet(Path(name): Path<String>) -> String {
///     format!("Hello, {name}!")
/// }
/// ```
pub use autumn_macros::edge;

/// Collect `#[edge]` handlers into a `Vec<EdgeRoute>` (#1790).
///
/// The edge-lane counterpart of [`routes!`](macro@routes): each entry resolves
/// to the handler's `__autumn_edge_route_{name}()` companion, so a handler that
/// was never marked [`#[edge]`](macro@edge) fails to resolve rather than
/// silently vanishing from the capsule.
///
/// ```rust,ignore
/// use autumn_web::{edge, edge_routes, get};
///
/// #[get("/greet")]
/// #[edge]
/// async fn greet() -> &'static str { "hi" }
///
/// pub fn capsule_routes() -> Vec<autumn_edge::EdgeRoute> {
///     edge_routes![greet]
/// }
/// ```
pub use autumn_macros::edge_routes;

/// Turn a plain state enum into a statically-verified lifecycle.
///
/// Applied to an enum with an `initial` state, one or more `terminal` states,
/// and a set of `transitions`, this preserves the original enum and appends
/// metadata consts (`LIFECYCLE_INITIAL`, `LIFECYCLE_TERMINALS`,
/// `LIFECYCLE_STATES`, `LIFECYCLE_TRANSITIONS`) plus `can_transition_to` on the
/// enum, and a typestate transition module (named after the enum in
/// `snake_case`) whose `Machine<S>` only exposes `to_<target>` methods for
/// declared edges — firing an undeclared transition is a compile error.
///
/// The declared graph is proven structurally sound at compile time: a state
/// unreachable from `initial`, or a reachable non-terminal state with no path
/// to a terminal, is a compile error naming the variant.
///
/// # Examples
///
/// ```rust,ignore
/// use autumn_web::lifecycle;
///
/// #[lifecycle(
///     initial = Draft,
///     terminal(Archived),
///     transitions(
///         Draft -> Published,
///         Published -> Archived,
///         Published -> Draft,
///     )
/// )]
/// #[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// pub enum ArticleState { Draft, Published, Archived }
/// ```
pub use autumn_macros::lifecycle;

/// Declare a business-time obligation on a struct (issue #1826).
///
/// It adds a `<name>_obligation(&self)` method that returns an
/// [`sla::Obligation`]. See the [`sla`] module.
///
/// ```rust,ignore
/// use autumn_web::obligation;
///
/// #[obligation(
///     name = first_response,
///     within = "2 business days",
///     calendar = "support",
///     starts = opened_at,
///     met = responded_at,
///     zone = customer_zone,
/// )]
/// pub struct Ticket {
///     pub id: i64,
///     pub opened_at: autumn_web::time::Timestamp,
///     pub responded_at: Option<autumn_web::time::Timestamp>,
///     pub customer_zone: String,
/// }
///
/// let obligation = ticket.first_response_obligation();
/// ```
#[cfg(feature = "sla")]
pub use autumn_macros::obligation;

/// Marker trait implemented by every `#[lifecycle]` enum, exposing that
/// lifecycle's transition edges as a string-keyed table.
///
/// This is the bridge that lets a field-level `#[state_machine(lifecycle = X)]`
/// on a `#[model]` derive its runtime transitions table from a `#[lifecycle]`
/// enum `X` instead of an inline `transitions(...)` list — "transitions defined
/// once, typed" (issue #1911). The `#[lifecycle]` macro is the *only* thing that
/// implements this trait; referencing a type that is not a `#[lifecycle]` enum in
/// `#[state_machine(lifecycle = ...)]` therefore fails to compile with an
/// unsatisfied `T: Lifecycle` trait bound rather than a cryptic
/// "no associated const" error.
///
/// [`STATE_MACHINE_TRANSITIONS`](Lifecycle::STATE_MACHINE_TRANSITIONS) has the
/// exact `(from, to, guard)` shape the field-level `#[state_machine]` inline
/// table uses, so a lifecycle-derived state machine is byte-for-byte the same
/// runtime construct as the equivalent inline one. Lifecycle transitions carry
/// no guards, so every `guard` slot is `None` (see the `#[state_machine]` docs
/// for the guards rationale).
pub trait Lifecycle {
    /// This lifecycle's declared transition edges as
    /// `(from_variant_name, to_variant_name, guard)` triples, where the variant
    /// names are the enum variants rendered as strings (matching the value
    /// stored in the model's `String` column). The `guard` slot is always
    /// `None` — lifecycle transitions are unguarded.
    const STATE_MACHINE_TRANSITIONS: &'static [(
        &'static str,
        &'static str,
        ::core::option::Option<&'static str>,
    )];
}

/// Context payload delivered to an `on_commit` transition-effect job
/// (issue #1973).
///
/// When a `#[state_machine]` edge declares `on_commit = SomeJob`, firing that
/// edge via the generated `transition_{field}_to_on_conn` method enqueues
/// `SomeJob` **transactionally** on the caller's connection with an instance of
/// this struct as its payload. Because the enqueue writes the job row inside the
/// caller's own transaction, a rollback drops the effect; the durable worker
/// runs it post-commit with full `AppState` (at-least-once delivery).
///
/// Declare the job to receive it, deduping on the derived key so a retried
/// transition coalesces into a single delivery:
///
/// ```rust,ignore
/// #[job(name = "send_shipped_email", unique_by = "idempotency_key")]
/// async fn send_shipped_email(
///     state: AppState,
///     effect: TransitionEffect,
/// ) -> AutumnResult<()> {
///     // effect.model / .field / .record_id / .from_state / .to_state
///     Ok(())
/// }
/// ```
///
/// The [`idempotency_key`](TransitionEffect::idempotency_key) is derived from
/// `(model, field, record_id, from_state, to_state)`, so declaring the job
/// `unique_by = "idempotency_key"` gives idempotent, coalescing delivery.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TransitionEffect {
    /// The model type name whose field transitioned (e.g. `"Order"`).
    pub model: String,
    /// The state-machine field name that transitioned (e.g. `"status"`).
    pub field: String,
    /// The record's primary-key value, rendered as a string.
    pub record_id: String,
    /// The state the field moved from.
    pub from_state: String,
    /// The state the field moved to.
    pub to_state: String,
    /// Derived dedup key:
    /// `"{model}:{field}:{record_id}:{from_state}:{to_state}"`.
    pub idempotency_key: String,
}

/// Internal: returns `true` if `(from, to)` appears as an edge in a
/// `#[lifecycle]` enum's `STATE_MACHINE_TRANSITIONS` table. Used by
/// `#[state_machine(lifecycle = ..., effects(...))]` codegen to reject at
/// compile time an effect declared on an edge the lifecycle does not permit
/// (which would otherwise silently drop the effect). Not part of the public API.
#[doc(hidden)]
#[must_use]
pub const fn __transition_edge_declared(
    table: &[(&str, &str, ::core::option::Option<&str>)],
    from: &str,
    to: &str,
) -> bool {
    // Iterators/`for` are not permitted in a const fn, so index with `while`.
    #[allow(clippy::needless_range_loop)]
    let mut i = 0;
    while i < table.len() {
        let (f, t, _) = table[i];
        if __const_str_eq(f, from) && __const_str_eq(t, to) {
            return true;
        }
        i += 1;
    }
    false
}

/// Internal: byte-wise `&str` equality usable in a const context (where the
/// `PartialEq` `==` operator on `str` is not available). Not part of the
/// public API.
#[doc(hidden)]
#[must_use]
pub const fn __const_str_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    // Iterators/`for` are not permitted in a const fn, so index with `while`.
    #[allow(clippy::needless_range_loop)]
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

// ── Maud re-exports ────────────────────────────────────────────────

/// Rendered HTML fragment produced by the [`html!`] macro.
///
/// This is the standard return type for handlers that render HTML.
/// Re-exported from [Maud](https://maud.lambda.xyz).
///
/// # Examples
///
/// ```rust,no_run
/// use autumn_web::prelude::*;
///
/// #[get("/")]
/// async fn index() -> Html {
///     html! { h1 { "Welcome" } }
/// }
/// ```
///
/// A template escapes each value that it splices. To write HTML that is
/// already escaped, or that another tool made, name it as such. Only do this
/// for HTML that you trust:
///
/// ```rust
/// use autumn_web::{Html, html};
///
/// let trusted = String::from("<em>already escaped</em>");
/// let page = html! { p { (Html::from_already_escaped(trusted)) } };
/// assert_eq!(page.into_string(), "<p><em>already escaped</em></p>");
/// ```
#[cfg(feature = "maud")]
pub use maud::Html;

/// The old name of [`Html`], from before maud 0.28.
///
/// It is deprecated upstream. Use [`Html`].
#[cfg(feature = "maud")]
#[allow(deprecated)]
pub use maud::Markup;

/// Type-safe HTML templating macro.
///
/// Produces a [`Html`] value containing compiled HTML.
/// Re-exported from [Maud](https://maud.lambda.xyz). See the
/// [Maud book](https://maud.lambda.xyz) for full syntax reference.
///
/// # Examples
///
/// ```rust
/// use autumn_web::html;
///
/// let greeting = "world";
/// let page = html! {
///     h1 { "Hello, " (greeting) "!" }
/// };
/// ```
#[cfg(feature = "maud")]
pub use maud::html;

/// JSON request body extractor and response type.
///
/// When used as a handler parameter, deserializes the request body as JSON.
/// When returned from a handler, serializes the value as JSON with
/// `Content-Type: application/json`.
///
/// Wraps [Axum](https://docs.rs/axum)'s JSON extractor so parse failures use
/// Autumn's Problem Details error contract.
///
/// # Examples
///
/// ```rust,no_run
/// use autumn_web::prelude::*;
/// use serde::{Deserialize, Serialize};
///
/// #[derive(Deserialize)]
/// struct CreateItem { name: String }
///
/// #[derive(Serialize)]
/// struct Item { id: i64, name: String }
///
/// #[post("/items")]
/// async fn create(Json(input): Json<CreateItem>) -> Json<Item> {
///     Json(Item { id: 1, name: input.name })
/// }
/// ```
pub use crate::extract::Json;

/// CSV request body extractor and response type.
///
/// When used as a handler parameter, deserializes the request body as a CSV list of records.
/// When returned from a handler, serializes the value as CSV with
/// `Content-Type: text/csv; charset=utf-8`.
///
/// Requires the `csv` feature.
#[cfg(feature = "csv")]
pub use crate::extract::Csv;

/// Path extractor.
///
/// Extract typed path parameters from the URL.
///
/// Wraps [Axum](https://docs.rs/axum)'s path extractor so parse failures use
/// Autumn's Problem Details error contract.
///
/// # Examples
///
/// ```rust,no_run
/// use autumn_web::prelude::*;
///
/// #[get("/users/{id}")]
/// async fn get_user(Path(id): Path<i32>) -> String {
///     format!("User {id}")
/// }
/// ```
pub use crate::extract::Path;

/// Form data extractor.
pub use crate::extract::Form;

/// Query extractor.
pub use crate::extract::Query;

/// Resolved client IP address after trusted-proxy evaluation.
pub use crate::extract::ClientAddr;

/// Resolved external host after trusted-proxy evaluation.
pub use crate::extract::ClientHost;

/// Resolved external scheme (`"http"` / `"https"`) after trusted-proxy evaluation.
pub use crate::extract::ClientScheme;

/// State extractor.
/// Re-exported from [Axum](https://docs.rs/axum).
pub use axum::extract::State;

/// Re-exports of upstream crates used in macro-generated code.
///
/// These are public so that code generated by `autumn-macros` can reference
/// them as `autumn_web::reexports::axum`, etc. without requiring the user to
/// add those crates as direct dependencies.
///
/// **For advanced use cases only.** Prefer the types re-exported in
/// [`prelude`] or at the crate root. Reach into `reexports` when you
/// need direct access to the underlying framework types (e.g.,
/// `autumn_web::reexports::axum::Router` for custom middleware).
///
/// # Available crates
///
/// | Crate | Re-exported as | Use case |
/// |-------|---------------|----------|
/// | `axum` | `autumn_web::reexports::axum` | Custom routers, middleware, extractors |
/// | `diesel` | `autumn_web::reexports::diesel` | Raw Diesel queries, schema types |
/// | `http` | `autumn_web::reexports::http` | HTTP types (`StatusCode`, `Method`, headers) |
/// | `jiff` | `autumn_web::reexports::jiff` | Dates, times, zones (the common types are also in [`time`]) |
/// | `redis` | `autumn_web::reexports::redis` | Naming the `redis::Client` [`redis_tls::open_client`] returns (`redis` feature) |
/// | `serde_json` | `autumn_web::reexports::serde_json` | JSON values and conversion helpers |
/// | `tokio` | `autumn_web::reexports::tokio` | Async runtime, spawn, timers |
pub mod reexports {
    pub use axum;
    #[cfg(feature = "db")]
    pub use diesel;
    #[cfg(feature = "db")]
    pub use diesel_async;
    /// Re-exported because `embed_migrations!` — re-exported from
    /// [`crate::migrate`] — expands to unqualified `diesel_migrations::…`
    /// paths. A plugin shipping migrations through the stable
    /// [`AppBuilder::plugin_migrations`](crate::app::AppBuilder::plugin_migrations)
    /// seam (issue #1601) can bring this into scope instead of taking its own
    /// `diesel-migrations` dependency at a matching major.
    #[cfg(feature = "db")]
    pub use diesel_migrations;
    pub use http;
    pub use inventory;
    pub use jiff;
    #[cfg(feature = "mail")]
    pub use lettre;
    /// Re-exported because [`crate::redis_tls::open_client`] returns a
    /// `redis::Client`: without this, an app calling it cannot name the
    /// returned type without adding its own `redis` dependency at a
    /// compatible major.
    #[cfg(feature = "redis")]
    pub use redis;
    pub use rust_decimal;
    #[cfg(feature = "db")]
    pub use scoped_futures;
    pub use serde;
    pub use serde_json;
    pub use tokio;
    pub use tokio_util;
    pub use tracing;
    /// Re-exported so `#[model]`'s generated schema can name the GENUINE
    /// `uuid::Uuid` when checking a field's runtime type identity, instead of
    /// matching a hand-written path prefix that any crate named `uuid` would
    /// satisfy (issue #802).
    pub use uuid;
    pub use validator;
}

pub mod sim;
/// Shared application state passed to route handlers.
pub(crate) mod state;
#[cfg(feature = "system-tests")]
pub mod system_test;
#[allow(
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::field_reassign_with_default
)]
pub mod test;
/// Dependency-free HTML parser + CSS-selector matcher backing the structural
/// HTML assertions on [`test::TestResponse`].
mod test_html;
/// Saturating time/duration arithmetic shared by the request-path modules.
pub(crate) mod time_math;
pub use config::{Capability, ProcessRole, Role, RoleCapabilities, RoleName, RolePreset};
pub use state::AppState;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_fn_creates_builder() {
        let builder = app::app();
        let _builder = builder.routes(vec![]);
    }

    /// `PgFlagStore`, `PgExperimentStore` and `PgConfigStore` are a
    /// documented clone class (see each struct's doc) that advertises the
    /// same 1 s snapshot TTL. Nothing shares this constant, so a change to
    /// one that forgets its siblings would otherwise drift silently.
    #[cfg(all(
        feature = "postgres",
        feature = "feature-flags",
        feature = "experiments",
        feature = "runtime-config"
    ))]
    #[test]
    fn pg_store_cache_ttl_matches_across_clone_class_siblings() {
        assert_eq!(
            feature_flags::pg::PgFlagStore::DEFAULT_CACHE_TTL,
            experiments::pg::PgExperimentStore::DEFAULT_CACHE_TTL,
        );
        assert_eq!(
            feature_flags::pg::PgFlagStore::DEFAULT_CACHE_TTL,
            runtime_config::pg::PgConfigStore::DEFAULT_CACHE_TTL,
        );
    }
}
