//! Source scan for `#[edge]` route markers and `edge_routes![]` registrations
//! (issue #1790).
//!
//! `autumn build` and `autumn doctor` both need to know, *without compiling the
//! project*, whether it has any edge-eligible routes: the build needs it to
//! decide whether to emit an edge capsule at all, and doctor needs it to run its
//! `edge_target` / `edge_routes` preflights in a project whose dependencies may
//! not even be fetched yet. Compiling to find out would defeat the purpose of a
//! preflight, so — exactly like `autumn a11y verify`, `autumn i18n check`, and
//! `autumn lifecycle check` — this is a source scanner: it parses each `.rs`
//! file under `src/` with `syn` and inspects the attributes each function
//! carries, and it tokenizes the same file to find `edge_routes![...]`
//! invocations and the handler identifiers they register.
//!
//! It records, per marked function: its name, the file and line it is declared
//! at, and whether the *same* function also carries one of the auth/guard
//! attributes (`#[secured]`, `#[authorize]`, `#[step_up]`, `#[throttle]`) that
//! the `#[edge]` macro rejects — the edge capsule has no session or auth state,
//! so that combination is a compile error, and catching it here turns a failed
//! build into a doctor line.
//!
//! **Recognition limits.** Like its sibling scanners this is a best-effort
//! textual pass, not a name resolver:
//!
//! - `#[edge]` is recognized under a bare `#[edge]` / `#[edge(needs(kv))]` path
//!   and under any qualified path whose **last** segment is `edge` (so
//!   `#[autumn_web::edge]` and `#[macros::edge]` are recognized). An `use ...
//!   ::edge as e;` rename is **not** resolved, so `#[e]` is invisible to the
//!   scan.
//! - Guard attributes are matched the same way (last path segment), on the same
//!   function only. A guard applied by an enclosing module or a layer is not
//!   visible here — that is the macro's and the router's job, not this scan's.
//! - `edge_routes![...]` is recognized as the identifier `edge_routes` followed
//!   by `!` and a delimited group, anywhere in the file (item position, inside a
//!   function body, nested in another macro's group). A re-exported alias of the
//!   macro under a different name is not recognized. Each comma-separated entry
//!   keeps its full path text, so `edge_routes![handlers::greet]` registers
//!   `handlers::greet`. A qualifier that is a `use`-introduced alias
//!   (`use crate::handlers as h;` then `edge_routes![h::show]`) is matched
//!   literally as written (`h::show`), the same "not a name resolver"
//!   limit as the `#[edge]`-rename case above — this scan does not track
//!   `use` at all, so an alias reports as an extra false-positive
//!   "unregistered" warning rather than resolving to the real path (Codex
//!   review on #2739, round 18, P2). A `pub use crate::handlers::*;`
//!   glob re-export — `pub mod api { pub use crate::handlers::*; }`, say,
//!   making `handlers::show` also reachable as `api::show` — is the same
//!   limit in a different shape: `edge_routes![my_app::api::show]` compares
//!   `api` against `show`'s own recorded module path (`handlers`), not
//!   against every path a re-export might also make it reachable through,
//!   so it reports the same false-positive "unregistered" warning rather
//!   than resolving the re-export (Codex review on #2739, round 22, P2 —
//!   investigated, not applied: tracking arbitrary `pub use` re-exports
//!   (glob, selective, renamed, chained through several modules) is a
//!   name-resolution feature, not a textual scan, and any partial version
//!   risks the false-positive-credit direction this whole module exists to
//!   avoid for a pattern the "not a name resolver" limit already covers in
//!   spirit).
//!   A leading `self` or `super` in an entry is resolved
//!   against the *inline* module the invocation itself is written in
//!   (`self::show` inside `mod users { ... }` resolves to `users::show`)
//!   before matching; an out-of-line invocation site (inside a separate
//!   `mod x;` file) resolves `self`/`super` against that file's own
//!   location instead, the same way a function's module path is derived.
//! - A registration is matched against a function by name, plus the chain of
//!   modules the scan saw the function declared under: *inline* (`mod users {
//!   #[edge] fn show() {} }` gives `show` the path `users`), or derived from
//!   the declaring file's own location for an *out-of-line* `mod users;`
//!   (`src/users.rs` also gives `users`, following Rust's directory-mirrors-
//!   modules convention) — except under `src/bin/`, where each `<name>.rs`
//!   or `<name>/main.rs` is its own separate Cargo crate root, not a
//!   submodule of the app's library crate. A bare entry (`greet`, no `::`)
//!   matches a function with that name in any module — the old, lenient
//!   rule. A qualified entry (`users::show`, or `crate::users::show` /
//!   `my_crate::users::show` with the `crate::` / crate-name prefix stripped
//!   first) matches only a function whose own module path is exactly
//!   `users` — including a crate-root function (an empty module path),
//!   which only a `crate` or crate-name qualifier (or none) can match. A
//!   *relative* qualified entry (`v1::show` written inside `mod api { mod
//!   v1 { ... } } }`, meaning `api::v1::show` in real Rust) is not resolved
//!   — genuinely ambiguous without full symbol resolution — so it reports
//!   as unregistered, the documented safe direction. A bare or `crate`- (not
//!   crate-name-) qualified entry additionally never crosses a `src/bin/`
//!   crate boundary: it must be written in the same crate as the function it
//!   names, since real Rust never resolves a bare name or `crate::` into a
//!   different crate either — a `use` import that brings a library item into
//!   a capsule bin's scope by a bare name is invisible to this scan, so that
//!   pattern also reports as unregistered.
//! - Only free functions are scanned, including those declared in inline
//!   modules (`mod routes { ... }`) or out-of-line ones (`mod routes;`
//!   backed by `src/routes.rs` or `src/routes/mod.rs`). A function generated
//!   by another macro, or declared in a file the scan does not reach, is
//!   invisible. The file-derived module path is a location heuristic, not
//!   name resolution: it does not follow a `#[path = "..."]` attribute that
//!   points a module at a differently-named file, and nested out-of-line
//!   modules under an inline one are not stitched together.
//! - `#[cfg(...)]` is evaluated, but only a safe, narrow slice of it. The scan
//!   reads the crate's own `Cargo.toml`, follows `[features] default = [...]`
//!   plus any features the caller explicitly requested (`autumn build
//!   --features x` — see [`resolve_edge_scan_with_extra_file`]) through the
//!   feature graph in `[features]`, and builds the set of feature names this
//!   build turns on. It then checks each `#[cfg(...)]` on the same function
//!   as `#[edge]` (real Rust requires every one of them to hold, so several
//!   such attributes combine the same way), AND every *inline* `mod x { ... }`
//!   enclosing it — real Rust strips the whole module along with everything
//!   in it, so this scan does too, rather than only ever looking at a
//!   function's own attributes. An *out-of-line* `mod x;`'s own `#[cfg(...)]`
//!   is not seen this way: that module's file is scanned independently (see
//!   above), with no link back to the declaration that named it, so a
//!   handler under a disabled out-of-line module can still wrongly stay in
//!   the scan — the one shape of this problem left unsolved, since fixing it
//!   needs a real cross-file module tree this scanner does not build. A
//!   predicate built only from `feature = "x"` leaves combined with
//!   `not(...)`, `all(...)`, and `any(...)` is evaluated against that set,
//!   and the function (or module) is excluded only when such a predicate is
//!   definitely false. Any other predicate —
//!   `target_os`, `debug_assertions`, a feature implied by an optional
//!   dependency, or one this scan cannot parse — is treated as true, so the
//!   function stays in the scan. `autumn build` has no `--no-default-features`
//!   flag, so that case does not arise; workspace feature unification (a
//!   sibling crate elsewhere in the build turning on a feature this scan does
//!   not know about) is not considered.
//! - A file that does not parse is skipped silently (it will fail the build with
//!   a far better message than this scanner could produce).
//!
//! Every consequence of a miss is conservative: a missed marker means the edge
//! capsule step is skipped (the native build is unaffected), and a missed
//! registration means at most a warning that names the function.

use std::collections::BTreeSet;

mod attrs;
mod features;
mod registrations;
mod resolve;
mod sources;
mod target_cfg;

pub use self::attrs::meta_cfg_excludes;
pub use self::features::{
    DefaultFeatures, enabled_features_with_defaults, find_governing_workspace,
    implicit_feature_is_suppressed, resolver_v1_is_in_effect,
};
pub use self::resolve::resolve_edge_scan_with_extra_file;
#[cfg(test)]
use self::sources::scan_source;

/// Attribute names that cannot coexist with `#[edge]`: the edge capsule has no
/// session, no auth state, and no rate-limit store, and `#[intercept]` layers
/// are origin-only tower middleware that never run in the capsule, so the
/// `#[edge]` macro rejects each of these on the same handler.
pub const EDGE_GUARD_ATTRS: &[&str] = &["secured", "authorize", "step_up", "throttle", "intercept"];

/// Capabilities the edge host can mediate. `needs(...)` may name only these.
pub const EDGE_CAPABILITIES: &[&str] = &["kv", "identity"];

/// Route attributes for methods the edge lane does not serve.
const EDGE_WRITE_METHOD_ATTRS: &[&str] = &["post", "put", "delete", "patch"];

/// Attributes the `#[edge]` macro refuses for a reason other than the method.
const EDGE_REFUSED_ATTRS: &[&str] = &["static_get", "ws", "oauth2_callback", "agent_operable"];

/// Route attributes. Only a routed function has an edge companion, so only a
/// routed function has its extractors checked.
const ROUTE_ATTRS: &[&str] = &[
    "get",
    "post",
    "put",
    "delete",
    "patch",
    "static_get",
    "ws",
    "oauth2_callback",
];

/// Extractors that need a capability only the origin has, and that capability.
///
/// This is a denylist. Each name also fails the `EdgeHandler` allowlist at
/// compile time. A name the module defines itself (`type Request = ...`) is
/// skipped. A type alias in another module can still confuse the scan, so
/// doctor only warns. The compiler stops every real case.
const ORIGIN_ONLY_EXTRACTORS: &[(&str, &str)] = &[
    ("Db", "a database"),
    ("LazyDb", "a database"),
    ("BoundaryDb", "a database"),
    ("IdempotencyTx", "a database"),
    ("Session", "a session"),
    ("Flash", "a session"),
    ("CsrfToken", "a session"),
    ("CsrfTokenHeader", "a session"),
    ("CsrfFormField", "a session"),
    ("Consent", "a session"),
    ("Theme", "cookies"),
    ("Auth", "auth state"),
    ("ApiToken", "auth state"),
    ("RequestPrincipal", "auth state"),
    ("Clock", "the clock"),
    ("Rng", "randomness"),
    ("Mailer", "mail"),
    ("Extension", "app state"),
    ("State", "app state"),
    ("Form", "a request body"),
    ("Json", "a request body"),
    ("Valid", "a request body"),
    ("Csv", "a request body"),
    ("Multipart", "a request body"),
    ("Request", "the whole request"),
    ("McpInput", "MCP retry input"),
    // axum's own extractors. The edge passes only `Path`, `Query` and
    // `HeaderMap` from the request.
    ("Bytes", "a request body"),
    ("String", "a request body"),
    ("Body", "a request body"),
    ("RawForm", "a request body"),
    ("OriginalUri", "request data the edge does not pass"),
    ("MatchedPath", "request data the edge does not pass"),
    ("NestedPath", "request data the edge does not pass"),
    ("RawQuery", "request data the edge does not pass"),
    ("RawPathParams", "request data the edge does not pass"),
    ("Method", "request data the edge does not pass"),
    ("Uri", "request data the edge does not pass"),
    ("Version", "request data the edge does not pass"),
    ("Host", "request data the edge does not pass"),
    ("ConnectInfo", "the client connection"),
    ("TypedHeader", "a typed header (use `HeaderMap`)"),
    ("CookieJar", "cookies"),
    ("SignedCookieJar", "cookies"),
    ("PrivateCookieJar", "cookies"),
    ("WebSocketUpgrade", "a WebSocket"),
    // The rest of `autumn-web`'s own extractors. A guard test keeps this
    // list complete.
    ("ShardedDb", "a database"),
    ("ShardedReadDb", "a database"),
    ("Shards", "a database"),
    ("CrossShard", "a database"),
    ("Outbox", "a database"),
    ("Events", "app state"),
    ("Notifications", "app state"),
    ("Presence", "app state"),
    ("CollabHub", "app state"),
    ("Experiments", "app state"),
    ("Flags", "app state"),
    ("AutumnConfig", "app state"),
    ("Tenant", "app state"),
    ("Sla", "app state"),
    ("WebPush", "app state"),
    ("Client", "app state"),
    ("ShutdownToken", "app state"),
    ("Impersonation", "a session"),
    ("AuthorizedComment", "auth state"),
    ("SubmitToken", "a session"),
    ("SubmitFormField", "a session"),
    ("CspNonce", "origin middleware"),
    ("RequestInspector", "origin middleware"),
    ("CanaryRoute", "origin middleware"),
    ("SeoMeta", "origin middleware"),
    ("Locale", "origin middleware"),
    ("TimeZone", "origin middleware"),
    ("ClientAddr", "the client connection"),
    ("ClientHost", "the client connection"),
    ("ClientScheme", "the client connection"),
    ("ClientCert", "the client connection"),
    ("OptionalClientCert", "the client connection"),
    ("IrohPeer", "the client connection"),
    ("OptionalIrohPeer", "the client connection"),
    ("KeepTunnel", "the client connection"),
    ("CurrentPath", "request data the edge does not pass"),
    ("HxRequest", "request data the edge does not pass"),
    ("LastEventId", "request data the edge does not pass"),
    ("CursorRequest", "request data the edge does not pass"),
    ("PageRequest", "request data the edge does not pass"),
    ("ListQuery", "request data the edge does not pass"),
    ("Negotiate", "request data the edge does not pass"),
    ("SyncScope", "request data the edge does not pass"),
    ("ChangesetForm", "a request body"),
    ("NestedChangesetForm", "a request body"),
    ("SignedWebhook", "a request body"),
    ("TaskArgs", "a request body"),
];

/// One reason an `#[edge]` route needs something the edge cannot provide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EdgeUnsupported {
    /// `needs(name)` names a capability not in [`EDGE_CAPABILITIES`].
    Need(String),
    /// A write-method route attribute, such as `post`.
    Method(String),
    /// Another attribute the `#[edge]` macro refuses, such as `static_get`.
    Refused(String),
    /// A parameter whose extractor needs an origin-only capability.
    Extractor {
        /// The extractor's type name.
        name: String,
        /// What it needs.
        capability: &'static str,
        /// Written as a path (`autumn_web::Db`, `crate::origin::Db`), so a
        /// local type of the same name is not assumed.
        external: bool,
    },
    /// An `EdgeIdentity` parameter without `needs(identity)`.
    UndeclaredIdentity,
}

/// How to fix an [`EdgeUnsupported`] route. Shared by doctor and `autumn build`.
pub const EDGE_UNSUPPORTED_HINT: &str = "Remove #[edge] from the route, or use only what the \
     edge provides: GET, needs(kv) or needs(identity), and the Path, Query, HeaderMap, \
     EdgeCache, EdgeIdentity and EdgeAssets extractors. See docs/guide/edge.md.";

/// One line per route: `name @ file:line: reason; reason`.
#[must_use]
pub fn format_unsupported(functions: &[&EdgeFn]) -> String {
    functions
        .iter()
        .map(|f| {
            let reasons: Vec<String> = f.unsupported.iter().map(ToString::to_string).collect();
            format!("{}: {}", f.location(), reasons.join("; "))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

impl std::fmt::Display for EdgeUnsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Need(name) => write!(f, "needs({name}) is not an edge capability"),
            Self::Method(method) => {
                write!(
                    f,
                    "#[{method}] is a write method; the edge serves only GET and HEAD"
                )
            }
            Self::Refused(name) => write!(f, "#[{name}] cannot be an edge route"),
            Self::Extractor {
                name, capability, ..
            } => {
                write!(f, "takes `{name}`, which needs {capability}")
            }
            Self::UndeclaredIdentity => {
                write!(f, "takes `EdgeIdentity` without needs(identity)")
            }
        }
    }
}

/// One `#[edge]`-marked handler function found in the project's sources.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeFn {
    /// The function's name — also the identifier `edge_routes![]` registers it by.
    pub name: String,
    /// Path of the declaring file, relative to the scan root (`src/routes/home.rs`).
    pub file: String,
    /// 1-based line of the function's declaration.
    pub line: usize,
    /// Guard attributes carried by the same function, in source order
    /// (a subset of [`EDGE_GUARD_ATTRS`]).
    pub guards: Vec<String>,
    /// Capabilities the function needs that the edge cannot provide, in
    /// source order. Empty for a route the edge can serve.
    pub unsupported: Vec<EdgeUnsupported>,
    /// Names of the modules the function is declared under, outermost first
    /// (`mod a { mod b { ... } }` gives `["a", "b"]`; an out-of-line `mod a;`
    /// backed by `src/a.rs` gives the same, derived from the file's own
    /// location). Empty for a genuinely top-level function. Relative to
    /// [`Self::crate_root`], not necessarily to `src/` — see there.
    pub module_path: Vec<String>,
    /// Which Cargo crate this function's own module path is relative to:
    /// `""` for the app's library crate (anything under `src/` outside
    /// `src/bin/`), or `"bin:<name>"` for a `[[bin]]` target's own separate
    /// crate. Two functions can share an identical `module_path` (both
    /// crate roots, say) while genuinely belonging to different crates —
    /// the scan's own matching logic treats this as part of the match key
    /// precisely so a registration written in one crate can never silently
    /// credit a same-named function root in another (Codex review on #2739,
    /// round 7, P2).
    pub crate_root: String,
}

impl EdgeFn {
    /// `name @ file:line`, the form used in build warnings and doctor details.
    #[must_use]
    pub fn location(&self) -> String {
        format!("{} @ {}:{}", self.name, self.file, self.line)
    }
}

/// Result of scanning a project's sources for edge routes.
#[derive(Debug, Clone, Default)]
pub struct EdgeScan {
    /// Every `#[edge]`-marked function, in scan order (files sorted by path).
    pub functions: Vec<EdgeFn>,
    /// `(crate_root, path text)` for each `edge_routes![...]` entry: `crate_root`
    /// is the crate the invocation itself was written in (see
    /// [`EdgeFn::crate_root`]) and the text is the entry as written, with a
    /// leading `self`/`super` resolved against the invocation's own module.
    /// Nothing outside this module reads it directly, only through
    /// [`EdgeScan::unregistered`] and [`EdgeScan::registered_fns`].
    pub registered: BTreeSet<(String, String)>,
    /// Number of `edge_routes![...]` invocations seen (0 means the app never
    /// registers its marked handlers, so the capsule would serve nothing).
    pub registrations: usize,
    /// Number of `.rs` files read.
    pub files_scanned: usize,
    /// The scanned crate's own Rust library-crate identifier (hyphens
    /// converted to underscores, and a `[lib] name` override honored),
    /// when its manifest could be read and parsed. Lets a registration
    /// written as `my_crate::show` (Rust's own rule: a crate's name is also
    /// a valid path root to its own items, same as `crate::show`) match a
    /// function that would otherwise look like a reference to an unrelated
    /// `my_crate` module.
    pub crate_name: Option<String>,
}

impl EdgeScan {
    /// `true` when the project has no `#[edge]`-marked function at all.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.functions.is_empty()
    }

    /// Names of every marked function, in scan order.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.functions.iter().map(|f| f.name.as_str()).collect()
    }

    /// Marked functions that no `edge_routes![...]` invocation registers — they
    /// compile, but never reach the capsule's router.
    #[must_use]
    pub fn unregistered(&self) -> Vec<&EdgeFn> {
        self.functions
            .iter()
            .filter(|f| !is_registered(f, &self.registered, self.crate_name.as_deref()))
            .collect()
    }

    /// Marked functions that an `edge_routes![...]` invocation registers — the
    /// routes the capsule actually serves.
    #[must_use]
    pub fn registered_fns(&self) -> Vec<&EdgeFn> {
        self.functions
            .iter()
            .filter(|f| is_registered(f, &self.registered, self.crate_name.as_deref()))
            .collect()
    }

    /// Marked functions that also carry an auth/guard attribute — a combination
    /// the `#[edge]` macro rejects at compile time.
    #[must_use]
    pub fn guarded(&self) -> Vec<&EdgeFn> {
        self.functions
            .iter()
            .filter(|f| !f.guards.is_empty())
            .collect()
    }

    /// Marked functions that need a capability the edge cannot provide — a
    /// route the `#[edge]` macro or the `EdgeHandler` bound rejects.
    #[must_use]
    pub fn unsupported(&self) -> Vec<&EdgeFn> {
        self.functions
            .iter()
            .filter(|f| !f.unsupported.is_empty())
            .collect()
    }
}

/// `true` when some `edge_routes![...]` entry in `registered` names `f`.
///
/// An entry's last `::` segment must equal `f.name`. A bare entry (no `::`)
/// matches `f` regardless of module OR crate — the scanner's long-standing
/// lenient rule for unqualified names. A same-crate-only reading might look
/// more precise (a plain name in real Rust only ever resolves within the
/// crate it is written in, with no qualifier), but this scanner never tracks
/// `use` imports (see the module doc's "Recognition limits"), so a bare name
/// can equally well be an item a `use other_crate::x::*;` pulled in from
/// elsewhere — restricting the match to the entry's own recorded crate turned
/// that ordinary, valid pattern into a false "unregistered" scan, which
/// `run_edge_capsule_build` then treats as a hard, build-blocking error, not
/// a soft warning, when it is the invocation's only route (Codex review on
/// #2739, round 10, P2, partially reverting round 7's tightening). A
/// *qualified* entry is different: `crate::`/crate-name-qualified and plain
/// module-qualified entries below still require the same-crate match, since
/// their qualifier's own crate membership is unambiguous from how it is
/// written — crossing it really would be wrong, not merely unresolved.
/// A qualified entry matches only when its qualifier equals `f.module_path`
/// exactly, crate-root prefix stripped (see below). `f.module_path` is
/// always the scan's real answer, never a placeholder for "unknown":
/// [`crate_context_from_file`] derives it from the declaring file's own
/// location, so an empty path means the function is genuinely declared at
/// its crate's root (`src/lib.rs`, or `src/bin/<name>.rs`'s own separate
/// crate), not that the scan lost track of it. A qualified entry therefore
/// does not match a crate-root function unless the qualifier is empty too
/// (after the `crate` prefix is stripped) — the old rule of treating an
/// empty path as "match any qualifier" would let an unrelated same-named
/// function elsewhere silently satisfy a registration meant for the
/// crate-root one.
///
/// Exact equality, not a suffix match, is deliberate: with sibling modules
/// `mod a { mod x { #[edge] fn f() {} } }` and `mod b { mod x { #[edge] fn
/// f() {} } }`, a suffix match on `x::f` from anywhere would satisfy both,
/// silently muting the real warning for whichever one was not actually
/// registered. A relative reference such as `edge_routes![v1::greet]`,
/// written from inside an ancestor of the real `greet`'s module, is the
/// same trade-off in a different shape and is left unresolved by
/// [`registration_candidates`] for the same reason — see its own doc for
/// why trying it as a second candidate was reverted.
///
/// A leading `crate` segment in the qualifier is stripped first, and — since
/// `crate` never reaches outside the crate it is written in, unlike a bare
/// name — requires `f.crate_root` to equal the entry's own recorded crate.
/// A leading segment
/// equal to `crate_name` (the scanned crate's own Rust library-crate
/// identifier, when known — see [`rust_crate_name_from_manifest`]) is
/// stripped the same way, but targets the library crate specifically
/// (`f.crate_root` must be empty) regardless of which crate the entry
/// itself was written in — Rust's own rule that a crate's name is a valid
/// path root to its items from anywhere, including a `[[bin]]` target
/// referencing the library crate it links against. Without requiring
/// `f.crate_root` equality (or emptiness) at all, `edge_routes![crate::show]`
/// written inside `src/bin/edge-capsule.rs` and a same-named `show` at
/// `src/lib.rs`'s own root — two different crates, but the same empty
/// `module_path` — would be indistinguishable, silently crediting whichever
/// one this function happened to see first (Codex review on #2739, round 7,
/// P2).
///
/// The crate-name reading is applied unconditionally whenever the leading
/// segment matches, without checking whether the invocation's own crate
/// ALSO happens to declare a local module of that same name — real Rust
/// would resolve an unqualified `my_app::show` to such a local module
/// first (ordinary name shadowing takes priority over the extern-crate
/// reading), only reaching the library crate via the explicitly-anchored
/// `::my_app::show`. A project that names a local module identically to
/// its own package is the same "not a name resolver" limit as an
/// unresolved `use`-alias (see the module doc's "Recognition limits"): this
/// scanner doesn't track what else is in scope at the invocation site, so
/// it cannot tell the two readings apart, and deliberately does not guess
/// — guessing risks exactly the false-positive-credit direction this
/// function's own crate-root/crate-name checks exist to avoid, for a
/// pattern rare enough (and confusing enough as real code) that resolving
/// it isn't worth that risk (Codex review on #2739, round 20, P2).
///
/// The crate-name comparison strips a leading `r#` from the leading segment
/// before comparing it to `crate_name`. A package name that collides with a
/// Rust keyword (`name = "type"`) compiles to a crate identifier that is
/// only legal in path position spelled as a raw identifier
/// (`edge_routes![r#type::show]`); `proc_macro2::Ident::to_string()` keeps
/// that `r#` prefix verbatim (verified directly — it is not a hypothetical),
/// but `crate_name` itself comes from the manifest's own package-name text
/// via `rust_crate_name_from_manifest`, which never carries one. Comparing
/// the two spellings unnormalized always missed the library crate through
/// this branch (Codex review on #2739, round 22, P2).
///
/// The final module-path equality strips a leading `r#` from EVERY
/// remaining segment on both sides, for the same reason: a conventional
/// `mod r#type;` loads `src/type.rs` (verified directly — Rust's own
/// file-system convention strips the escape), so [`crate_context_from_file`]
/// derives module path `["type"]` for that file, while a registration
/// written as `edge_routes![my_app::r#type::show]` tokenizes its qualifier
/// with the `r#` intact. An INLINE `mod r#type { ... }`, by contrast, is
/// tracked via [`scan_items`]'s own `item_mod.ident.to_string()`, which
/// keeps the `r#` in `f.module_path` too — so which side (or both, or
/// neither) actually carries the prefix depends on how that module was
/// discovered, and stripping it from both makes the comparison correct
/// either way, since `r#foo` and `foo` never name different identifiers —
/// the escape is a purely syntactic affordance for using a keyword as a
/// name, not part of the name itself (Codex review on #2739, round 22, P2).
///
/// [`crate_context_from_file`]: self::sources::crate_context_from_file
/// [`registration_candidates`]: self::registrations::registration_candidates
/// [`rust_crate_name_from_manifest`]: self::features::rust_crate_name_from_manifest
/// [`scan_items`]: self::sources::scan_items
fn is_registered(
    f: &EdgeFn,
    registered: &BTreeSet<(String, String)>,
    crate_name: Option<&str>,
) -> bool {
    registered.iter().any(|(written_in, entry)| {
        let (qualifier, name) = entry.rsplit_once("::").unwrap_or(("", entry.as_str()));
        if name != f.name {
            return false;
        }
        if qualifier.is_empty() {
            return true;
        }
        let mut qualifier_segments = qualifier.split("::");
        match qualifier_segments.clone().next() {
            Some("crate") => {
                if *written_in != f.crate_root {
                    return false;
                }
                qualifier_segments.next();
            }
            Some(seg) if crate_name.is_some_and(|name| name == strip_raw_prefix(seg)) => {
                if !f.crate_root.is_empty() {
                    return false;
                }
                qualifier_segments.next();
            }
            _ => {
                if *written_in != f.crate_root {
                    return false;
                }
            }
        }
        qualifier_segments.map(strip_raw_prefix).eq(f
            .module_path
            .iter()
            .map(|segment| strip_raw_prefix(segment)))
    })
}

/// Strip a leading `r#` from a Rust path segment. `r#foo` and `foo` never
/// name different identifiers — the escape is a purely syntactic affordance
/// for using a keyword as a name, not part of the name itself — but
/// `syn`/`proc_macro2::Ident::to_string()` keeps it verbatim (verified
/// directly), while a file-system-derived module path
/// ([`crate_context_from_file`], [`module_path_from_segments`]) never
/// carries one (the file itself is never actually named with a literal
/// `r#` prefix). [`is_registered`] uses this to compare the two spellings
/// as equal (Codex review on #2739, round 22, P2).
///
/// [`crate_context_from_file`]: self::sources::crate_context_from_file
/// [`module_path_from_segments`]: self::sources::module_path_from_segments
fn strip_raw_prefix(segment: &str) -> &str {
    segment.strip_prefix("r#").unwrap_or(segment)
}

/// Scan a set of in-memory `(file, source)` pairs, given the set of feature
/// names enabled for this build — see [`enabled_features_from_manifest`] —
/// used to evaluate `#[cfg(...)]` on `#[edge]`-marked functions.
///
/// `#[cfg(test)]`: nothing outside a test build calls this. Production code
/// (`resolve_edge_scan_with_extra_file`) scans files straight from disk via
/// [`scan_source`]/[`scan_source_with_context`] instead of collecting them
/// into an in-memory list first, so it can special-case one file (a custom
/// `[lib] path`) without this helper's uniform per-file treatment getting in
/// the way (Codex review on #2739, round 20, P2).
#[cfg(test)]
fn scan_sources_with_features(
    sources: &[(&str, &str)],
    default_features: &BTreeSet<String>,
) -> EdgeScan {
    let mut scan = EdgeScan::default();
    for (file, src) in sources {
        scan_source(file, src, None, default_features, &mut scan);
        scan.files_scanned += 1;
    }
    scan
}

/// Scan a set of in-memory `(file, source)` pairs, treating every feature as
/// off (so a `#[cfg(feature = "...")]`-gated `#[edge]` function is excluded
/// unless a `not(...)` around it makes that resolve to true). Most unit tests
/// in this module — and in `build.rs`'s and `doctor/`'s own test modules —
/// drive this directly with inline source strings; a test that exercises
/// `#[cfg(...)]` evaluation against a specific feature set uses
/// [`scan_sources_with_features`] instead.
///
/// `#[cfg(test)]`: nothing outside a test build calls this — production code
/// goes through [`resolve_edge_scan_with_extra_file`], which needs the real
/// feature set.
#[cfg(test)]
#[must_use]
pub fn scan_sources(sources: &[(&str, &str)]) -> EdgeScan {
    scan_sources_with_features(sources, &BTreeSet::new())
}

#[cfg(test)]
mod tests;
