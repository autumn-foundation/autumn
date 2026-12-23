//! Route descriptor types used by macro-generated code.
//!
//! Each route macro ([`get`](crate::get), [`post`](crate::post), etc.)
//! generates a companion function that returns a [`Route`]. The
//! [`routes!`](crate::routes) macro collects these into a `Vec<Route>`
//! for the [`AppBuilder`](crate::app::AppBuilder).
//!
//! Users do not construct `Route` values directly -- they use the
//! proc macros and the `routes![]` collection macro.

use std::borrow::Cow;
use std::time::Duration;

use axum::routing::MethodRouter;
use http::Method;

use crate::openapi::ApiDoc;
use crate::seo::SeoRouteDefaults;
use crate::state::AppState;

/// Metadata attached to routes emitted by the `#[repository(api = ...)]` macro.
///
/// Lets the app builder validate, at startup, that every auto-mounted CRUD
/// endpoint is paired with a registered
/// [`Policy`](crate::authorization::Policy).
#[derive(Debug, Clone, Copy)]
pub struct RepositoryApiMeta {
    /// Stringified resource type name (e.g., `"Post"`). Used for
    /// log messages and to look up the registered policy via
    /// [`std::any::TypeId`] indirectly through the generated check
    /// function in [`Self::policy_check`].
    pub resource_type_name: &'static str,

    /// Path prefix mounted by this repository (e.g., `"/api/posts"`).
    pub api_path: &'static str,

    /// `true` when the macro form used `policy = SomePolicy`, so the
    /// auto-generated handlers enforce a record-level check before
    /// running. `false` when the macro form is just
    /// `#[repository(api = "...")]` — that form is rejected in
    /// `prod` profile builds unless
    /// `[security] allow_unauthorized_repository_api = true`.
    pub has_policy: bool,

    /// Type-erased registry probe emitted by the macro when
    /// `policy = ...` is set. Returns `true` if a [`Policy`](crate::authorization::Policy) is
    /// registered on the runtime
    /// [`PolicyRegistry`](crate::authorization::PolicyRegistry) for
    /// the resource type. Lets the app builder fail fast at
    /// startup when a developer wires `policy = X` on the
    /// `#[repository]` macro but forgets to call
    /// `.policy::<R, _>(X)` on the builder — without this check,
    /// every protected request would 500 with "no policy
    /// registered" instead of failing fast at boot. `None` when
    /// the macro form omits `policy = ...`.
    pub policy_check: Option<fn(&crate::authorization::PolicyRegistry) -> bool>,

    /// Type-erased registry probe emitted by the macro when
    /// `scope = ...` is set. Returns `true` if a [`Scope`](crate::authorization::Scope) is
    /// registered for the resource type. Companion to
    /// [`Self::policy_check`] for the scope-list code path: the
    /// generated `GET /<api>` handler resolves the scope from the
    /// registry on every request, so a missing
    /// `.scope::<R, _>(...)` registration would 500 every list
    /// call. The startup guard fails fast instead. `None` when
    /// the macro form omits `scope = ...`.
    pub scope_check: Option<fn(&crate::authorization::PolicyRegistry) -> bool>,
}

/// Declares how the app-level idempotency layer should replay cached responses
/// for this route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RouteIdempotency {
    /// Unknown/manual routes have no guaranteed generated replay consumer.
    /// Autumn stores the first successful mutation but fails closed on cache
    /// hits instead of directly replaying a stale success around any
    /// route-local authorization, tenant, audit, or similar layers.
    #[default]
    Direct,
    /// Autumn-generated routes install a replay consumer inside the route
    /// stack or generated guard body, allowing route-local middleware and
    /// guards to run before the cached response is returned.
    ///
    /// Manual layered routes can use this too, but they must place
    /// [`crate::idempotency::IdempotencyReplayLayer`] after those checks and
    /// before the mutating handler.
    ReplayThroughInner,
    /// The route opted out with `#[post("/x", idempotent = false)]`: the
    /// app-level layer is not mounted on it at all, so it neither stores nor
    /// replays, and the handler runs on every request.
    ///
    /// For a route that dedupes by its own key — a durable workflow route
    /// keyed by `Idempotency-Key` and the caller's scope, say — where a second
    /// cache in front of it would only answer before the route's own check
    /// runs.
    Off,
}

/// Per-route override for the global inbound request timeout
/// (`[server.timeouts] request_timeout_ms`).
///
/// Emitted by the route macros from the `timeout_ms = ...` / `timeout = "off"`
/// attributes and consulted by the timeout middleware (keyed by the matched
/// route template). The default, [`RouteTimeout::Inherit`], applies the global
/// deadline.
///
/// WebSocket routes also default to [`RouteTimeout::Inherit`]: the deadline
/// bounds a hung pre-upgrade handshake (async auth/setup) but never reaches the
/// established socket, whose future runs on a separate task via `on_upgrade`
/// and is unbounded by design. SSE and other streaming responses need no
/// override either — they are exempt *by construction*, because the deadline
/// only bounds production of the response head, never the body stream. The
/// [`RouteTimeout::Disabled`] variant is reached solely via `timeout = "off"`,
/// for routes that intentionally block *before* producing the head (long-poll).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RouteTimeout {
    /// Use the global `request_timeout_ms` deadline (or none if disabled).
    #[default]
    Inherit,
    /// Override the global deadline with a route-specific wall-clock budget,
    /// for known-slow endpoints (report exports, large uploads).
    ///
    /// The route macros refuse `timeout_ms = 0`. In a hand-built [`Route`], a
    /// zero duration expires each request before the handler runs. Use
    /// [`RouteTimeout::Disabled`] for no deadline.
    Override(Duration),
    /// Exempt this route from the global deadline entirely. Emitted by
    /// `timeout = "off"` for routes that intentionally block before producing
    /// the response head, such as long-poll handlers. (SSE/streaming bodies are
    /// already exempt by construction, and WebSocket handshakes inherit the
    /// deadline — neither uses this variant by default.)
    Disabled,
}

/// The name of a route group (#3544).
///
/// A `[roles.<name>] mount = [...]` list selects groups by name. A route gets
/// its group from, in order: `#[get("/x", group = "...")]` or
/// [`Route::in_group`], then [`AppBuilder::routes_in`](crate::app::AppBuilder::routes_in),
/// then the [`Plugin::route_group`](crate::plugin::Plugin::route_group) of the
/// plugin that adds it, then [`RouteGroup::DEFAULT`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RouteGroup(Cow<'static, str>);

impl RouteGroup {
    /// The name of [`RouteGroup::DEFAULT`].
    pub const DEFAULT_NAME: &'static str = "app";

    /// The group of an app route that names no group.
    pub const DEFAULT: Self = Self::from_static(Self::DEFAULT_NAME);

    /// A group with a static name. The route macros use it.
    #[must_use]
    pub const fn from_static(name: &'static str) -> Self {
        Self(Cow::Borrowed(name))
    }

    /// A group with the name `name`.
    #[must_use]
    pub fn new(name: impl Into<Cow<'static, str>>) -> Self {
        Self(name.into())
    }

    /// The group name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for RouteGroup {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl From<&'static str> for RouteGroup {
    fn from(name: &'static str) -> Self {
        Self::from_static(name)
    }
}

impl From<String> for RouteGroup {
    fn from(name: String) -> Self {
        Self(Cow::Owned(name))
    }
}

impl From<Cow<'static, str>> for RouteGroup {
    fn from(name: Cow<'static, str>) -> Self {
        Self(name)
    }
}

impl AsRef<str> for RouteGroup {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl std::fmt::Display for RouteGroup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A single route binding an HTTP method + path to an Axum handler.
///
/// Created by the `__autumn_route_info_{name}()` companion functions
/// that route macros ([`get`](crate::get), [`post`](crate::post), etc.)
/// generate. Users don't construct this directly -- they use the
/// attribute macros and the [`routes!`](crate::routes) macro.
///
/// # Examples
///
/// ```rust,no_run
/// use autumn_web::prelude::*;
///
/// #[get("/hello")]
/// async fn hello() -> &'static str { "hi" }
///
/// // `routes!` expands to a Vec<Route>:
/// let route_vec: Vec<autumn_web::Route> = routes![hello];
/// assert_eq!(route_vec.len(), 1);
/// ```
pub struct Route {
    /// HTTP method (`GET`, `POST`, `PUT`, `DELETE`, etc.).
    pub method: Method,

    /// URL path pattern (e.g., `"/users/{id}"`).
    pub path: &'static str,

    /// Axum [`MethodRouter`] that handles requests matching this route.
    pub handler: MethodRouter<AppState>,

    /// Handler function name, used for startup logging
    /// (e.g., `"hello"`, `"create_item"`).
    pub name: &'static str,

    /// `OpenAPI` metadata inferred from the handler's signature and any
    /// [`#[api_doc(...)]`](crate::api_doc) overrides. Consumed by
    /// `AppBuilder::openapi` when
    /// generating `/openapi.json`.
    pub api_doc: ApiDoc,

    /// API version of the route (e.g. "v1")
    pub api_version: Option<&'static str>,

    /// Whether this route opts out of sunset 410 response
    pub sunset_opt_out: bool,

    /// Repository auto-API metadata, populated by the
    /// `#[repository(api = ...)]` macro. `None` for hand-written
    /// route handlers.
    pub repository: Option<RepositoryApiMeta>,

    /// Idempotency replay behavior for this route.
    pub idempotency: RouteIdempotency,

    /// Per-route override for the global inbound request timeout.
    pub timeout: RouteTimeout,

    /// Admission-control class (issue #3068). Under overload, the server
    /// rejects `sheddable` routes first and `critical` routes last. Set it
    /// with `#[get("/x", criticality = "sheddable")]`.
    pub criticality: crate::admission::Criticality,

    /// SEO meta tag defaults declared via the route attribute's `seo(...)`
    /// argument (e.g. `#[get("/about", seo(title = "About"))]`).
    ///
    /// [`SeoRouteDefaults::EMPTY`] when the attribute omits `seo(...)`, which
    /// is also the [`Default`]. Non-empty defaults are attached to matching
    /// requests as an extension so the
    /// [`SeoMeta`](crate::seo::SeoMeta) extractor can hand handlers a
    /// pre-populated builder.
    pub seo: SeoRouteDefaults,

    /// The route group (#3544). `None`: the group of the code that registers
    /// the route. See [`RouteGroup`].
    pub group: Option<RouteGroup>,
}

impl Route {
    /// Put this route in `group`. This wins over
    /// [`AppBuilder::routes_in`](crate::app::AppBuilder::routes_in) and over
    /// the plugin group.
    ///
    /// # Panics
    ///
    /// Panics if `group` is blank.
    #[must_use]
    #[track_caller]
    pub fn in_group(mut self, group: impl Into<RouteGroup>) -> Self {
        let group = group.into();
        assert!(
            !group.as_str().trim().is_empty(),
            "the route group name must not be blank"
        );
        self.group = Some(group);
        self
    }

    /// The group this route is in: its own group, else
    /// [`RouteGroup::DEFAULT`].
    #[must_use]
    pub fn group_name(&self) -> &str {
        self.group
            .as_ref()
            .map_or(RouteGroup::DEFAULT_NAME, RouteGroup::as_str)
    }

    /// Opt this route in as an MCP tool, equivalent to tagging the handler
    /// with `#[api_doc(mcp)]`.
    ///
    /// This is the registration-time escape hatch for code that can't (or
    /// shouldn't) carry the attribute — most notably plugins, which can offer
    /// a fluent `expose_mcp()` switch and let the *host* decide at install
    /// time whether the plugin's routes become tools:
    ///
    /// ```rust,no_run
    /// use autumn_web::Route;
    /// use autumn_web::app::AppBuilder;
    /// use autumn_web::plugin::Plugin;
    /// use autumn_web::prelude::*;
    ///
    /// # #[get("/harvest/runs")]
    /// # async fn list_runs() -> Json<Vec<String>> { Json(vec![]) }
    /// pub struct HarvestPlugin {
    ///     expose_mcp: bool,
    /// }
    ///
    /// impl Plugin for HarvestPlugin {
    ///     fn build(self, app: AppBuilder) -> AppBuilder {
    ///         let mut rs = routes![list_runs];
    ///         if self.expose_mcp {
    ///             rs = rs.into_iter().map(Route::mcp).collect();
    ///         }
    ///         app.routes(rs)
    ///     }
    /// }
    /// ```
    ///
    /// Like the attribute form, an explicit opt-in exposes any verb (not just
    /// reads) and the usual eligibility rules still apply: the handler must
    /// return `Json<T>`, declare an empty-body status (204/205), or use
    /// [`mcp_stream()`](Self::mcp_stream) for an `Sse` handler — a schema-less
    /// route opted in with plain `mcp()` derives no tool. The flag is inert
    /// unless the host enables the `mcp` feature and calls `mount_mcp`.
    #[must_use]
    pub const fn mcp(mut self) -> Self {
        self.api_doc.mcp_tool = true;
        self
    }

    /// Exclude this route from MCP exposure, equivalent to
    /// `#[api_doc(mcp = false)]`.
    ///
    /// Exclusion always wins — even over the whole-API
    /// `expose_all_as_mcp()` hatch and a prior [`mcp()`](Self::mcp) call.
    #[must_use]
    pub const fn mcp_exclude(mut self) -> Self {
        self.api_doc.mcp_exclude = true;
        self
    }

    /// Opt this route in as a *streaming* MCP tool, equivalent to
    /// `#[api_doc(mcp, stream)]` on an [`Sse`](crate::sse::Sse) handler.
    ///
    /// Implies [`mcp()`](Self::mcp) — `stream` alone is never exposed — and
    /// exempts the route from the JSON-response eligibility gate, since an
    /// SSE handler has no JSON response schema by nature.
    #[must_use]
    pub const fn mcp_stream(mut self) -> Self {
        self.api_doc.mcp_tool = true;
        self.api_doc.mcp_stream = true;
        self
    }

    /// Opt this route in as an MCP *task* tool, equivalent to
    /// `#[api_doc(mcp, task)]`.
    ///
    /// Implies [`mcp()`](Self::mcp). A client that declares the MCP Tasks
    /// extension gets a task handle and polls `tasks/get` for the result.
    /// Other clients get a blocking result.
    #[must_use]
    pub const fn mcp_task(mut self) -> Self {
        self.api_doc.mcp_tool = true;
        self.api_doc.mcp_task = true;
        self
    }

    /// Opt this route in as a *core* MCP tool, equivalent to
    /// `#[api_doc(mcp, core)]`.
    ///
    /// Implies [`mcp()`](Self::mcp). A core tool carries
    /// `_meta["anthropic/alwaysLoad"]`, so a client that defers tools loads
    /// it first. In the progressive catalog, `tools/list` holds the core tools
    /// and the two meta-tools.
    #[must_use]
    pub const fn mcp_core(mut self) -> Self {
        self.api_doc.mcp_tool = true;
        self.api_doc.mcp_core = true;
        self
    }

    /// Make this route a `WebMCP` tool, equal to `#[api_doc(webmcp)]`.
    ///
    /// The eligibility rules of [`mcp()`](Self::mcp) apply. The page gets the
    /// tool only when the host enables the `webmcp` feature and calls
    /// `mount_webmcp`. The agent-authority manifest lists the route as a
    /// `WebMCP` tool in all cases, as it does for `mcp()`.
    #[must_use]
    pub const fn webmcp(mut self) -> Self {
        self.api_doc.webmcp_tool = true;
        self
    }

    /// Never make this route a `WebMCP` tool, equal to
    /// `#[api_doc(webmcp = false)]`. It wins over the hatch and over
    /// [`webmcp()`](Self::webmcp).
    #[must_use]
    pub const fn webmcp_exclude(mut self) -> Self {
        self.api_doc.webmcp_exclude = true;
        self
    }
}
