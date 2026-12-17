//! Route listing types and collection logic for `autumn routes`.
//!
//! Collects route metadata from an [`AppBuilder`](crate::app::AppBuilder) into
//! serializable [`RouteInfo`] values that the CLI can consume without booting
//! the full HTTP server.

// autumn-determinism-gate: production code in this module must read time and
// mint identifiers through the framework's injected seams (ClockSource /
// Entropy), never `Instant::now()` / `Timestamp::now()` / `SystemTime::now()` /
// `Uuid::new_v4()` directly. See CONTRIBUTING.md "Determinism seam gate"
// (issue #1797). Justify exceptions with
// #[allow(clippy::disallowed_methods, reason = "…")] at the narrowest scope.
#![cfg_attr(not(test), deny(clippy::disallowed_methods))]

use serde::{Deserialize, Serialize};

use crate::capacity::{POOL_DB, ResourceShape};

use crate::app::ScopedGroup;
use crate::route::Route;

/// Machine-readable stderr marker for omitted (unenumerable) raw routers.
///
/// Emitted by the `AUTUMN_DUMP_ROUTES` dump when raw routers registered via
/// [`AppBuilder::merge`](crate::app::AppBuilder::merge) /
/// [`AppBuilder::nest`](crate::app::AppBuilder::nest) are omitted from the JSON
/// route listing (they are opaque and cannot be enumerated). The decimal count
/// of omitted routers follows the marker on the same line.
///
/// This is a process-boundary protocol: `autumn routes audit` runs the built
/// binary as a child, scans its stderr for this marker, and hard-fails the
/// coverage gate when the count is non-zero — omitted routes can carry unproven
/// auth posture, so a manifest that silently drops them would defeat the gate.
pub const OMITTED_ROUTES_MARKER: &str = "[autumn:omitted-routes] ";

/// Machine-readable stderr marker carrying the resolved security configuration
/// (CSRF + headers) for the `declared` manifest dimensions built by
/// `autumn routes audit`.
///
/// Emitted by the `AUTUMN_DUMP_ROUTES` dump only when `AUTUMN_DUMP_SECURITY=1`
/// is *also* set — which `autumn routes audit` sets, but the plain
/// `autumn routes` listing does not. A single compact JSON [`SecurityDump`]
/// follows the marker on the same line. Kept off stdout so the routes-only JSON
/// parse path (`autumn routes`, and older audit builds) stays byte-compatible.
pub const SECURITY_CONFIG_MARKER: &str = "[autumn:security-config] ";

/// Resolved CSRF configuration carried across the dump boundary for the
/// `declared` CSRF manifest dimension.
///
/// Mirrors the runtime-relevant subset of
/// [`CsrfConfig`](crate::security::config::CsrfConfig): the enable flag plus the
/// two inputs to the runtime safe/exempt predicate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CsrfDump {
    /// Whether CSRF enforcement is enabled.
    pub enabled: bool,
    /// Methods that never require a CSRF token (sorted).
    pub safe_methods: Vec<String>,
    /// Path prefixes exempt from CSRF validation (sorted).
    pub exempt_paths: Vec<String>,
}

/// Resolved security-headers configuration carried across the dump boundary for
/// the `declared` security-headers manifest dimension.
///
/// Every string is the *effective* declared value — in particular
/// `content_security_policy` is the resolved template
/// ([`default_content_security_policy`](crate::security::config::default_content_security_policy)
/// when unset), not an unresolved sentinel. When per-request CSP nonce injection
/// is active it is the nonce-aware template (with a stable `AUTUMN_CSP_NONCE`
/// placeholder), matching what responses actually send.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct HeadersDump {
    /// `X-Frame-Options` value (empty = header not emitted).
    pub x_frame_options: String,
    /// Whether `X-Content-Type-Options: nosniff` is sent.
    pub x_content_type_options: bool,
    /// Whether `X-XSS-Protection: 1; mode=block` is sent.
    pub xss_protection: bool,
    /// Resolved `Content-Security-Policy` value (empty = header not emitted).
    pub content_security_policy: String,
    /// `Referrer-Policy` value (empty = header not emitted).
    pub referrer_policy: String,
    /// `Permissions-Policy` value (empty = header not emitted).
    pub permissions_policy: String,
    /// Whether `Strict-Transport-Security` (HSTS) is sent.
    pub strict_transport_security: bool,
    /// HSTS `max-age` in seconds.
    pub hsts_max_age_secs: u64,
    /// Whether HSTS includes subdomains.
    pub hsts_include_subdomains: bool,
    /// Whether per-request CSP nonce injection is enabled.
    pub csp_nonce: bool,
}

/// Resolved mTLS client-auth configuration carried across the dump boundary for
/// the `declared` mTLS manifest dimension (issue #1640).
///
/// Mirrors the runtime-relevant subset of
/// [`ClientAuthConfig`](crate::config::ClientAuthConfig): the listener mode plus
/// the route prefixes that demand a certificate. The trust-store *paths* are
/// deliberately absent — rotating a bundle is not a posture change, and a path
/// in the manifest would make every filesystem-layout change a finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientAuthDump {
    /// Listener requirement level: `off`, `optional`, or `required`.
    pub mode: String,
    /// Route prefixes that demand a verified client certificate (sorted).
    pub required_paths: Vec<String>,
}

/// Resolved security configuration snapshot emitted after
/// [`SECURITY_CONFIG_MARKER`] for the manifest's `declared` dimensions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityDump {
    /// CSRF configuration.
    pub csrf: CsrfDump,
    /// Security-headers configuration.
    pub headers: HeadersDump,
    /// mTLS client-certificate configuration (issue #1640). Defaults to `off`
    /// with no required paths, so a dump from a build without
    /// `[server.tls.client_auth]` reads as "no route requires mTLS".
    #[serde(default = "ClientAuthDump::off")]
    pub client_auth: ClientAuthDump,
}

impl ClientAuthDump {
    /// The dump for a deployment with no client-certificate verification.
    #[must_use]
    pub fn off() -> Self {
        Self {
            mode: crate::config::ClientAuthMode::Off.as_str().to_owned(),
            required_paths: Vec::new(),
        }
    }
}

impl SecurityDump {
    /// Snapshot the security-relevant configuration for the manifest dump.
    ///
    /// Every emitted list is sorted so the serialized snapshot is
    /// byte-deterministic across runs, regardless of config source ordering.
    #[must_use]
    pub fn from_config(config: &crate::config::AutumnConfig) -> Self {
        let csrf = &config.security.csrf;
        let headers = &config.security.headers;

        let mut safe_methods = csrf.safe_methods.clone();
        safe_methods.sort();
        safe_methods.dedup();
        let mut exempt_paths = csrf.exempt_paths.clone();
        // Runtime also exempts webhook endpoints, the one-click unsubscribe endpoint and the
        // outbox inbox from CSRF. Fold them in, under the same predicates, so the manifest
        // matches runtime.
        for endpoint in &config.security.webhooks.endpoints {
            exempt_paths.push(endpoint.path.clone());
        }
        #[cfg(feature = "mail")]
        if config.mail.should_mount_unsubscribe_endpoint() {
            exempt_paths.push(crate::mail::UNSUBSCRIBE_PATH.to_owned());
        }
        #[cfg(feature = "db")]
        if config.outbox.serves_inbox() {
            exempt_paths.push(crate::outbox::INBOX_PATH.to_owned());
        }
        exempt_paths.sort();
        exempt_paths.dedup();

        Self {
            csrf: CsrfDump {
                enabled: csrf.enabled,
                safe_methods,
                exempt_paths,
            },
            headers: HeadersDump {
                x_frame_options: headers.x_frame_options.clone(),
                x_content_type_options: headers.x_content_type_options,
                xss_protection: headers.xss_protection,
                content_security_policy: crate::security::headers::resolved_content_security_policy(
                    headers,
                ),
                referrer_policy: headers.referrer_policy.clone(),
                permissions_policy: headers.permissions_policy.clone(),
                strict_transport_security: headers.strict_transport_security,
                hsts_max_age_secs: headers.hsts_max_age_secs,
                hsts_include_subdomains: headers.hsts_include_subdomains,
                csp_nonce: headers.csp_nonce.enabled,
            },
            client_auth: config
                .server
                .tls
                .as_ref()
                .and_then(|tls| tls.client_auth.as_ref())
                .map_or_else(ClientAuthDump::off, |ca| {
                    let mut required_paths = ca.required_paths.clone();
                    required_paths.sort();
                    required_paths.dedup();
                    ClientAuthDump {
                        mode: ca.mode.as_str().to_owned(),
                        required_paths,
                    }
                }),
        }
    }
}

/// Where a route was registered: by the user application, by a named plugin,
/// or by the framework itself (probes, actuator, htmx assets, dev reload).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum RouteSource {
    /// Registered directly by the user application.
    #[default]
    User,
    /// Registered by a named autumn plugin (e.g. `"admin"` for autumn-admin-plugin).
    Plugin(String),
    /// Registered by the framework (probes, actuator, htmx assets, dev reload).
    Framework,
}

/// Security posture of a route.
///
/// Derived at build time from the handler's macro-expanded
/// [`ApiDoc`](crate::openapi::ApiDoc) and its [`RouteSource`]. Emitted alongside
/// every route in the `autumn routes audit` manifest so route authentication
/// coverage can be gated in CI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RouteClassification {
    /// Owned by the framework (probes, actuator, htmx assets, docs). Exempt
    /// from the audit gate — these are pre-attributed and never require an
    /// explicit `#[secured]`/`#[public]` declaration.
    Framework,
    /// Guarded by authentication (`#[secured]`) and/or dynamic policy
    /// authorization (`#[authorize]`).
    Gated,
    /// Explicitly declared unauthenticated via `#[public]`.
    Public,
    /// No security posture could be proven for this route. This is the state
    /// the audit gate fails on.
    #[default]
    Unclassified,
}

impl RouteClassification {
    /// Stable lowercase tag used in serialized manifests.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Framework => "framework",
            Self::Gated => "gated",
            Self::Public => "public",
            Self::Unclassified => "unclassified",
        }
    }
}

impl std::fmt::Display for RouteClassification {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for RouteClassification {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for RouteClassification {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Ok(match s.as_str() {
            "framework" => Self::Framework,
            "gated" => Self::Gated,
            "public" => Self::Public,
            _ => Self::Unclassified,
        })
    }
}

impl std::fmt::Display for RouteSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::User => write!(f, "user"),
            Self::Plugin(name) => write!(f, "plugin:{name}"),
            Self::Framework => write!(f, "framework"),
        }
    }
}

impl Serialize for RouteSource {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl RouteSource {
    /// Reads the dump form that [`Display`](std::fmt::Display) writes:
    /// `framework` and `plugin:<name>`. Any other string is `User`.
    #[must_use]
    pub fn from_wire(s: &str) -> Self {
        if s == "framework" {
            Self::Framework
        } else if let Some(name) = s.strip_prefix("plugin:") {
            Self::Plugin(name.to_owned())
        } else {
            Self::User
        }
    }
}

impl<'de> Deserialize<'de> for RouteSource {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Ok(Self::from_wire(&s))
    }
}

/// One record-level authorization binding declared by `#[authorize]`.
///
/// Wire twin of [`AuthorizeBinding`](crate::openapi::AuthorizeBinding): the
/// same `("action", resource = Type)` pair in owned form, so it round-trips
/// through the routes-dump JSON. (The `*Info` suffix follows [`RouteInfo`].)
///
/// [`Self::resource`] is the identifier exactly as written at the use site,
/// not a resolved path, and never the `impl Policy<_>` that serves the check:
/// that binding is established from the `PolicyRegistry` at boot
/// (`AppBuilder::policy::<R, _>(...)`) and is not knowable at build time.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AuthorizeBindingInfo {
    /// Action verb passed to the policy check — the first `#[authorize]`
    /// argument, recorded verbatim.
    pub action: String,
    /// Resource type identifier exactly as written in `resource = Type`.
    pub resource: String,
}

/// One `Valid<T>` input of a route and the level it declares.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputInfo {
    /// The input type, as written in the handler.
    pub name: String,
    /// The level, in `#[input(submit = …)]` syntax (`public`, `secured`, …).
    pub submit: String,
    /// The reason of an `unchecked` level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl From<&crate::input::InputDoc> for InputInfo {
    fn from(doc: &crate::input::InputDoc) -> Self {
        Self {
            name: doc.type_name.to_owned(),
            submit: doc.submit.to_string(),
            reason: doc.submit.unchecked_reason().map(str::to_owned),
        }
    }
}

/// Metadata for a single mounted route, suitable for display and JSON export.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RouteInfo {
    /// HTTP method (`GET`, `POST`, `PUT`, `DELETE`, `PATCH`, `WS`, etc.).
    pub method: String,
    /// Full mounted URL path (e.g. `/api/posts/{id}`), reflecting the
    /// final URL after any scope prefix is applied.
    pub path: String,
    /// Handler function name (e.g. `"posts::show"`).
    pub handler: String,
    /// Registration origin: user application, a named plugin, or the framework.
    pub source: RouteSource,
    /// Active middleware on this route (compact labels, e.g. `"secured"`, `"cached(60s)"`).
    pub middleware: Vec<String>,
    /// API version of the route (e.g. "v1")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_version: Option<String>,
    /// Status of the version ("active", "deprecated", "sunset")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Whether this route opts out of sunset 410 Gone response
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sunset_opt_out: Option<bool>,
    /// Build-time security classification derived from the handler's auth
    /// posture and registration source. Consumed by `autumn routes audit`.
    #[serde(default)]
    pub classification: RouteClassification,
    /// Roles required by `#[secured("role")]`, carried for `Gated` routes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    /// Scopes required by `#[secured(scopes = [...])]`, carried for `Gated` routes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    /// Whether the route is guarded by dynamic policy authorization
    /// (`#[authorize]`), carried for `Gated` routes.
    #[serde(default, skip_serializing_if = "is_false")]
    pub policy: bool,
    /// The route is `Gated` only because its group uses
    /// `AppBuilder::scoped_guarded`. The guard is declared, not proven.
    #[serde(default, skip_serializing_if = "is_false")]
    pub layer_guarded: bool,
    /// Module path of the handler (from `module_path!()`), used to name a
    /// route in audit diagnostics. `None` for routes without a known module.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    /// `file:line` source location of the handler (from `file!()`/`line!()`),
    /// used to point an audit diagnostic straight at the offending handler.
    /// `None` for routes without a known location.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// Record-level authorization bindings proven from the handler's
    /// `#[authorize]` attributes — one `(action, resource)` entry per binding,
    /// sorted and deduplicated. Empty for routes that declare none.
    ///
    /// This is the provable *subset* of [`Self::policy`], never a replacement
    /// for it: that boolean is also `true` for a hand-written `__check_policy`
    /// call in the body and for a `policy = ...` repository auto-API, neither
    /// of which carries a binding a macro can recover. A route with
    /// `policy: true` and no bindings is therefore normal, not a defect.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authorize_bindings: Vec<AuthorizeBindingInfo>,
    /// Name of the authority grant proved for this handler by
    /// `#[agent_operable(grant = ...)]` (issue #1691), so `autumn routes` shows
    /// which endpoints an agent may drive and under what envelope.
    ///
    /// `None` means the handler declares no grant. For a *mutating*
    /// MCP-exposed route that is the "ungoverned tool" case the authority
    /// manifest reports; for everything else it simply means the endpoint is
    /// not agent-operable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_grant: Option<String>,
    /// Statically derived resource character of the route — the capacity
    /// contract's per-route shape (issue #1733). Computed from [`Self::pools`]
    /// by [`ResourceShape::from_pools`], so the classification rule lives in
    /// exactly one place.
    #[serde(default)]
    pub resource_shape: ResourceShape,
    /// Pool tags this route provably touches, sorted and deduplicated.
    ///
    /// A **provable subset**, never a complete accounting: it is read off the
    /// handler's declared extractors at macro-expansion time, so a pool
    /// reached through an application-held `State` value is invisible here and
    /// the route reads as compute-bound. A route with no pools is therefore
    /// normal, not a defect — the same "provable" caveat the security
    /// dimensions of the routes manifest carry.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pools: Vec<String>,
    /// The route group (#3544). A `[roles.<name>] mount` list selects routes
    /// by group. `None` for a framework route or a plugin asset: every role
    /// that serves HTTP serves it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// The `Valid<T>` inputs of the route and their submit levels.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<InputInfo>,
}

/// The inputs of a route, in parameter order.
fn inputs_of(api_doc: &crate::openapi::ApiDoc) -> Vec<InputInfo> {
    api_doc.inputs.iter().map(InputInfo::from).collect()
}

/// `skip_serializing_if` helper: elide `false` booleans from JSON output.
#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(b: &bool) -> bool {
    !*b
}

impl RouteInfo {
    /// Construct a framework-owned `GET` route entry. Framework routes are
    /// pre-classified and exempt from the audit gate.
    pub(crate) fn framework_get(path: String, handler: &str) -> Self {
        Self::framework_route("GET", path, handler)
    }

    /// Construct a framework-owned route entry for an arbitrary HTTP method.
    /// Framework routes are pre-classified and exempt from the audit gate.
    fn framework_route(method: &str, path: String, handler: &str) -> Self {
        Self {
            method: method.to_owned(),
            path,
            handler: handler.to_owned(),
            source: RouteSource::Framework,
            classification: RouteClassification::Framework,
            ..Self::default()
        }
    }
}

/// Classify a route in a scoped group. Only an app route with no other
/// classification takes the group's declared layer guard.
fn classify_in_group(
    group: &ScopedGroup,
    route: &Route,
) -> (RouteClassification, Vec<String>, Vec<String>, bool, bool) {
    let (mut classification, roles, scopes, policy) =
        classify(&group.source, &route.api_doc, route.repository.as_ref());
    // A plugin cannot vouch for its own routes.
    let layer_guarded = group.layer_guarded
        && group.source == RouteSource::User
        && classification == RouteClassification::Unclassified;
    if layer_guarded {
        classification = RouteClassification::Gated;
    }
    (classification, roles, scopes, policy, layer_guarded)
}

/// Derive a route's security classification (and carried posture) from its
/// registration source and macro-expanded [`ApiDoc`](crate::openapi::ApiDoc).
///
/// Precedence: framework routes are always [`RouteClassification::Framework`];
/// otherwise a route guarded by `#[secured]` or `#[authorize]` is
/// [`RouteClassification::Gated`] (carrying its roles/scopes/policy); an
/// explicit `#[public]` is [`RouteClassification::Public`]; anything left is
/// [`RouteClassification::Unclassified`].
///
/// Repository auto-API routes (`#[repository(api = ..., policy = ...)]`) carry
/// their record-level authorization guard on the route's
/// [`RepositoryApiMeta`](crate::route::RepositoryApiMeta), *not* on the
/// handler's [`ApiDoc`](crate::openapi::ApiDoc): the generated CRUD handlers
/// build their `ApiDoc` with `..Default::default()` and never set
/// `secured`/`has_policy`. So a `policy = ...` repository must be classified
/// from `repository.has_policy` — otherwise a policy-protected CRUD endpoint
/// would fail the audit gate as `Unclassified` despite enforcing authorization.
fn classify(
    source: &RouteSource,
    api_doc: &crate::openapi::ApiDoc,
    repository: Option<&crate::route::RepositoryApiMeta>,
) -> (RouteClassification, Vec<String>, Vec<String>, bool) {
    if matches!(source, RouteSource::Framework) {
        return (
            RouteClassification::Framework,
            Vec::new(),
            Vec::new(),
            false,
        );
    }
    let repo_has_policy = repository.is_some_and(|r| r.has_policy);
    // A repository auto-API with `scope = ...` enforces it at runtime but sets neither
    // `ApiDoc` nor `has_policy`, so a scope guard counts as gated. The meta records no
    // scope name, so nothing goes into `scopes`.
    let repo_has_scope = repository.is_some_and(|r| r.scope_check.is_some());
    if api_doc.secured || api_doc.has_policy || repo_has_policy || repo_has_scope {
        let roles = api_doc
            .required_roles
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        let scopes = api_doc
            .required_scopes
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        return (
            RouteClassification::Gated,
            roles,
            scopes,
            api_doc.has_policy || repo_has_policy,
        );
    }
    if api_doc.public {
        return (RouteClassification::Public, Vec::new(), Vec::new(), false);
    }
    (
        RouteClassification::Unclassified,
        Vec::new(),
        Vec::new(),
        false,
    )
}

/// The handler's module path, when the route macros captured one.
fn module_of(api_doc: &crate::openapi::ApiDoc) -> Option<String> {
    (!api_doc.module_path.is_empty()).then(|| api_doc.module_path.to_owned())
}

/// The handler's `file:line` source location, when the route macros captured
/// one (`ApiDoc::source_file`/`ApiDoc::source_line`, from `file!()`/`line!()`
/// at the handler's definition site). `None` for routes constructed without
/// the route macros, so an audit diagnostic can point straight at the
/// offending handler instead of only naming its module.
fn source_location_of(api_doc: &crate::openapi::ApiDoc) -> Option<String> {
    (!api_doc.source_file.is_empty())
        .then(|| format!("{}:{}", api_doc.source_file, api_doc.source_line))
}

/// The route's `#[authorize]` bindings, canonicalized for the wire.
///
/// Framework routes are pre-classified and carry no handler metadata, so —
/// like [`classify`], which short-circuits before it reads the `ApiDoc` at all
/// — they never report a binding.
///
/// The list is sorted by `(action, resource)` and then deduplicated. That
/// diverges deliberately from `roles`/`scopes`, which preserve `#[secured]`
/// attribute source order: the audit's falsifiability claim over these
/// bindings is a *set* claim ("removing an `#[authorize]` removes exactly that
/// binding"), so a stable set serves it better than a stable sequence, and the
/// manifest diff stays byte-deterministic — the same contract
/// [`SecurityDump::from_config`] holds every list it emits to. Sorting must run
/// *first*: [`Vec::dedup`] only collapses adjacent duplicates, so two equal
/// bindings written apart in the source would otherwise both survive.
fn authorize_bindings_of(
    source: &RouteSource,
    api_doc: &crate::openapi::ApiDoc,
) -> Vec<AuthorizeBindingInfo> {
    if matches!(source, RouteSource::Framework) {
        return Vec::new();
    }
    let mut bindings: Vec<AuthorizeBindingInfo> = api_doc
        .authorize_bindings
        .iter()
        .map(|binding| AuthorizeBindingInfo {
            action: binding.action.to_owned(),
            resource: binding.resource.to_owned(),
        })
        .collect();
    bindings.sort();
    bindings.dedup();
    bindings
}

/// Name of the authority grant proved for a handler by `#[agent_operable]`.
///
/// Read straight off [`crate::openapi::ApiDoc::agent_authority`], so the grant
/// shown by `autumn routes` disappears exactly when the attribute does.
fn agent_grant_of(api_doc: &crate::openapi::ApiDoc) -> Option<String> {
    api_doc
        .agent_authority
        .map(|authority| authority.grant.name.to_owned())
}

/// Helper type alias representing version name, status string, and sunset opt-out flag.
type RouteVersionInfo = (Option<String>, Option<String>, Option<bool>);

/// Pool tags proven for one route, sorted and deduplicated.
///
/// Repository auto-API routes are database-backed *by construction*: the
/// generated CRUD handlers own their pool checkout internally, so no extractor
/// appears in a signature the route macro could read. Adding the database tag
/// here keeps the contract honest about the routes an app never wrote by hand.
fn pools_of(
    api_doc: &crate::openapi::ApiDoc,
    repository: Option<&crate::route::RepositoryApiMeta>,
) -> Vec<String> {
    let mut pools: Vec<String> = api_doc.pools.iter().map(|p| (*p).to_owned()).collect();
    if repository.is_some() && !pools.iter().any(|p| p == POOL_DB) {
        pools.push(POOL_DB.to_owned());
    }
    pools.sort();
    pools.dedup();
    pools
}

/// Collect [`RouteInfo`] entries from user routes and scoped groups.
///
/// `route_sources` is a parallel slice to `routes`; each element is the
/// [`RouteSource`] for the corresponding route. If the slice is shorter than
/// `routes`, remaining routes are attributed to [`RouteSource::User`].
///
/// Does not include framework-internal routes (probes, actuator, htmx).
/// Call `append_framework_routes` with a loaded config to add those.
///
/// # Errors
///
/// Returns `RouterBuildError::UnregisteredApiVersion` if a route's version is not registered.
#[allow(
    clippy::too_many_lines,
    reason = "one field initialiser per `RouteInfo` field, for top-level and scoped routes"
)]
pub fn collect_route_infos(
    routes: &[Route],
    route_sources: &[RouteSource],
    scoped_groups: &[ScopedGroup],
    api_versions: &[crate::app::ApiVersion],
) -> Result<Vec<RouteInfo>, crate::router::RouterBuildError> {
    let mut infos = Vec::with_capacity(routes.len());
    let now = crate::time::ambient_now();

    let resolve_status = |route_name: &str,
                          api_version: Option<&str>,
                          sunset_opt_out: bool|
     -> Result<RouteVersionInfo, crate::router::RouterBuildError> {
        let Some(ver) = api_version else {
            return Ok((None, None, None));
        };
        api_versions
            .iter()
            .find(|av| av.version == ver)
            .map_or_else(
                || {
                    Err(crate::router::RouterBuildError::UnregisteredApiVersion {
                        route_name: route_name.to_string(),
                        version: ver.to_string(),
                    })
                },
                |av| {
                    let is_sunset = av.sunset_at.is_some_and(|s| now >= s);
                    let is_dep = av.deprecated_at.is_some_and(|d| now >= d);
                    let status = if is_sunset {
                        "sunset"
                    } else if is_dep {
                        "deprecated"
                    } else {
                        "active"
                    };
                    Ok((
                        Some(ver.to_string()),
                        Some(status.to_string()),
                        Some(sunset_opt_out),
                    ))
                },
            )
    };

    for (i, route) in routes.iter().enumerate() {
        let source = route_sources.get(i).cloned().unwrap_or(RouteSource::User);
        let (api_version, status, sunset_opt_out) =
            resolve_status(route.name, route.api_version, route.sunset_opt_out)?;
        let (classification, roles, scopes, policy) =
            classify(&source, &route.api_doc, route.repository.as_ref());
        let authorize_bindings = authorize_bindings_of(&source, &route.api_doc);
        let pools = pools_of(&route.api_doc, route.repository.as_ref());
        infos.push(RouteInfo {
            method: route.method.to_string(),
            path: route.path.to_owned(),
            handler: route.name.to_owned(),
            source,
            middleware: Vec::new(),
            api_version,
            status,
            sunset_opt_out,
            classification,
            roles,
            scopes,
            policy,
            layer_guarded: false,
            module: module_of(&route.api_doc),
            location: source_location_of(&route.api_doc),
            authorize_bindings,
            agent_grant: agent_grant_of(&route.api_doc),
            resource_shape: ResourceShape::from_pools(&pools),
            pools,
            group: Some(route.group_name().to_owned()),
            inputs: inputs_of(&route.api_doc),
        });
    }

    for group in scoped_groups {
        for route in &group.routes {
            let full_path = join_scope_path(&group.prefix, route.path);
            let (api_version, status, sunset_opt_out) =
                resolve_status(route.name, route.api_version, route.sunset_opt_out)?;
            let (classification, roles, scopes, policy, layer_guarded) =
                classify_in_group(group, route);
            let pools = pools_of(&route.api_doc, route.repository.as_ref());
            infos.push(RouteInfo {
                method: route.method.to_string(),
                path: full_path,
                handler: route.name.to_owned(),
                source: group.source.clone(),
                middleware: Vec::new(),
                api_version,
                status,
                sunset_opt_out,
                classification,
                roles,
                scopes,
                policy,
                layer_guarded,
                module: module_of(&route.api_doc),
                location: source_location_of(&route.api_doc),
                authorize_bindings: authorize_bindings_of(&group.source, &route.api_doc),
                agent_grant: agent_grant_of(&route.api_doc),
                resource_shape: ResourceShape::from_pools(&pools),
                pools,
                group: Some(route.group_name().to_owned()),
                inputs: inputs_of(&route.api_doc),
            });
        }
    }

    Ok(infos)
}

/// Append the routes a worker replica serves: the probes and the actuator.
///
/// This matches `router::try_build_probe_only_router`. It adds no htmx asset,
/// docs UI, static route or dev route.
pub(crate) fn append_probe_and_actuator_routes(
    infos: &mut Vec<RouteInfo>,
    config: &crate::config::AutumnConfig,
) {
    // List a probe only where `mount_probe_endpoints` mounts it: never when
    // `health.enabled = false`, and never on a path a user `GET` (or `WS`)
    // owns (#1971). A second entry for one route corrupts the posture
    // manifest (#2472).
    let mut probe_paths: std::collections::HashSet<String> = infos
        .iter()
        .filter(|i| i.method == "GET" || i.method == "WS")
        .map(|i| i.path.clone())
        .collect();
    if config.health.enabled {
        for (path, name) in [
            (config.health.live_path.as_str(), "live"),
            (config.health.ready_path.as_str(), "ready"),
            (config.health.startup_path.as_str(), "startup"),
            (config.health.path.as_str(), "health"),
        ] {
            if probe_paths.insert(path.to_owned()) {
                infos.push(RouteInfo::framework_get(path.to_owned(), name));
            }
        }
    }

    // Mutating actuator routes are listed with their real method, not a phantom GET.
    let mutating_routes = crate::actuator::actuator_mutating_routes(
        &config.actuator.prefix,
        config.actuator.sensitive,
    );
    // `actuator_endpoint_paths` also seeds the startup-barrier allow-list, so it holds paths
    // mounted with a mutating method (`/webhooks/replay` is a POST). Skip those here.
    let mutating_paths: std::collections::HashSet<&str> = mutating_routes
        .iter()
        .map(|(_, path)| path.as_str())
        .collect();

    for path in crate::actuator::actuator_endpoint_paths(
        &config.actuator.prefix,
        crate::actuator::ActuatorExposure::of(&config.actuator),
    ) {
        if mutating_paths.contains(path.as_str()) {
            continue;
        }
        infos.push(RouteInfo::framework_get(path, "actuator"));
    }

    for (route_method, route_path) in &mutating_routes {
        infos.push(RouteInfo::framework_route(
            route_method,
            route_path.clone(),
            "actuator",
        ));
    }
}

/// Append framework-internal routes (probes, actuator, assets, dev routes).
///
/// Paths are taken from `config` so custom probe/actuator prefix settings
/// are reflected accurately. Dev routes follow the process environment.
pub(crate) fn append_framework_routes(
    infos: &mut Vec<RouteInfo>,
    config: &crate::config::AutumnConfig,
) {
    append_framework_routes_with_env(infos, config, &crate::config::OsEnv);
}

/// [`append_framework_routes`] with an explicit environment for the dev gate.
#[allow(clippy::too_many_lines)]
pub(crate) fn append_framework_routes_with_env(
    infos: &mut Vec<RouteInfo>,
    config: &crate::config::AutumnConfig,
    env: &dyn crate::config::Env,
) {
    // Each route is listed under the same feature gate and config predicate as its router
    // mount, so the manifest matches what runtime serves.
    append_probe_and_actuator_routes(infos, config);

    for asset in crate::framework_scripts::framework_scripts() {
        let handler = match asset.plain_url() {
            autumn_ui::scripts::HTMX_JS_PATH => "htmx",
            autumn_ui::scripts::HTMX_CSRF_JS_PATH => "htmx_csrf",
            autumn_ui::scripts::IDIOMORPH_JS_PATH => "idiomorph",
            autumn_ui::scripts::HTMX_SSE_JS_PATH => "htmx_sse",
            autumn_ui::scripts::THEME_JS_PATH => "autumn_theme",
            autumn_ui::scripts::CSRF_JS_PATH => "autumn_csrf",
            #[cfg(feature = "webmcp")]
            crate::webmcp::SHIM_PATH => "webmcp",
            _ => "autumn_widgets",
        };
        infos.push(RouteInfo::framework_get(
            asset.plain_url().to_owned(),
            handler,
        ));
        infos.push(RouteInfo::framework_get(asset.url().to_owned(), handler));
    }

    #[cfg(feature = "flash")]
    infos.push(RouteInfo::framework_get(
        crate::flash::FLASH_CSS_PATH.to_owned(),
        "flash_css",
    ));
    #[cfg(feature = "maud")]
    infos.push(RouteInfo::framework_get(
        crate::ui::WIDGETS_CSS_PATH.to_owned(),
        "widgets_css",
    ));

    append_dev_reload_routes_with_env(infos, env);

    #[cfg(feature = "mail")]
    if config
        .mail
        .preview_routes_enabled(config.profile.as_deref())
    {
        for (path, handler) in [
            (crate::mail::MAIL_PREVIEW_PATH, "mail_preview"),
            (
                "/_autumn/mail/messages/{message_id}",
                "mail_preview_message",
            ),
            (
                "/_autumn/mail/previews/{mailer}/{method}",
                "mail_preview_template",
            ),
        ] {
            infos.push(RouteInfo::framework_get(path.to_owned(), handler));
        }
    }

    // The RFC 8058 one-click unsubscribe endpoint is mounted as GET and POST. Without the
    // POST, `build_csrf_dimension` would under-report this CSRF-exempt mutating route.
    #[cfg(feature = "mail")]
    if config.mail.should_mount_unsubscribe_endpoint() {
        for http_method in ["GET", "POST"] {
            infos.push(RouteInfo::framework_route(
                http_method,
                crate::mail::UNSUBSCRIBE_PATH.to_owned(),
                "unsubscribe",
            ));
        }
    }

    #[cfg(feature = "db")]
    if config.outbox.serves_inbox() {
        infos.push(RouteInfo::framework_route(
            "POST",
            crate::outbox::INBOX_PATH.to_owned(),
            "outbox_inbox",
        ));
    }

    #[cfg(feature = "maud")]
    if config.stories.enabled {
        // The routes come from the gallery's own list, so the listing matches the mount
        // and the path reservation (#3408).
        for (path, handler) in crate::stories::routes() {
            infos.push(RouteInfo::framework_get(path.to_owned(), handler));
        }
    }

    if crate::config::profile_is_dev(config.profile.as_deref()) {
        let inspector_path = &config.dev.inspector_path;
        let inspector_detail_path = format!("{inspector_path}/requests/{{id}}");
        for (path, handler) in [
            (inspector_path.as_str(), "inspector_index"),
            (inspector_detail_path.as_str(), "inspector_detail"),
        ] {
            infos.push(RouteInfo::framework_get(path.to_owned(), handler));
        }
    }

    if crate::devtools::is_mounted(config) {
        for (path, handler) in crate::devtools::endpoint_paths()
            .into_iter()
            .zip(crate::devtools::ENDPOINT_HANDLERS)
        {
            infos.push(RouteInfo::framework_get(path, handler));
        }
    }

    if config.security.csrf.enabled {
        infos.push(RouteInfo::framework_get(
            crate::security::csrf_route::CSRF_PATH.to_owned(),
            "csrf_token",
        ));
    }

    #[cfg(feature = "job-tracking")]
    if config.jobs.tracking.route_enabled {
        infos.push(RouteInfo::framework_get(
            crate::job_tracking::JOB_STATUS_ROUTE_PATH.to_owned(),
            "job_status",
        ));
    }

    infos.push(RouteInfo::framework_get(
        "/static/{*path}".to_owned(),
        "static_files",
    ));
}

/// Append `OpenAPI` documentation routes (`/openapi.json`, `/swagger-ui`).
///
/// Only compiled when the `openapi` feature is enabled.
#[cfg(feature = "openapi")]
pub(crate) fn append_openapi_routes(
    infos: &mut Vec<RouteInfo>,
    openapi: &crate::openapi::OpenApiConfig,
) {
    infos.push(RouteInfo::framework_get(
        openapi.openapi_json_path.clone(),
        "openapi_json",
    ));
    if let Some(ui_path) = &openapi.swagger_ui_path {
        infos.push(RouteInfo::framework_get(ui_path.clone(), "swagger_ui"));
        for asset in crate::openapi::swagger_ui_asset_paths(ui_path) {
            infos.push(RouteInfo::framework_get(asset, "swagger_ui_asset"));
        }
    }
}

/// Append dev live-reload routes (`/__autumn/live-reload`, `/__autumn/live-reload.js`).
///
/// Routes are only appended when the dev server sets the live-reload
/// variables, the same gate the router uses.
fn append_dev_reload_routes_with_env(infos: &mut Vec<RouteInfo>, env: &dyn crate::config::Env) {
    if crate::middleware::dev::is_enabled_with_env(env) {
        for (path, handler) in [
            (crate::middleware::dev::LIVE_RELOAD_PATH, "dev_live_reload"),
            (
                crate::middleware::dev::LIVE_RELOAD_SCRIPT_PATH,
                "dev_live_reload_js",
            ),
        ] {
            infos.push(RouteInfo::framework_get(path.to_owned(), handler));
        }
    }
}

/// Stable-sort route infos: primary key is path (lexicographic), secondary
/// key is HTTP method (lexicographic). This makes output diff-friendly.
pub(crate) fn sort_route_infos(infos: &mut [RouteInfo]) {
    infos.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.method.cmp(&b.method)));
}

/// Join a scope prefix with a child route path, mirroring axum's nest
/// normalization: `/api` + `/` → `/api`, `/api` + `/posts` → `/api/posts`.
fn join_scope_path(prefix: &str, path: &str) -> String {
    let prefix = prefix.trim_end_matches('/');
    if path == "/" || path.is_empty() {
        if prefix.is_empty() {
            "/".to_owned()
        } else {
            prefix.to_owned()
        }
    } else if path.starts_with('/') {
        format!("{prefix}{path}")
    } else {
        format!("{prefix}/{path}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AutumnConfig;
    use axum::routing::get;
    use http::Method;

    fn dummy_api_doc() -> crate::openapi::ApiDoc {
        crate::openapi::ApiDoc {
            method: "GET",
            path: "/dummy",
            operation_id: "dummy",
            success_status: 200,
            ..Default::default()
        }
    }

    fn make_route(method: Method, path: &'static str, name: &'static str) -> Route {
        make_route_with(method, path, name, dummy_api_doc())
    }

    /// Shorthand for an expected wire-side `#[authorize]` binding.
    fn binding(action: &str, resource: &str) -> AuthorizeBindingInfo {
        AuthorizeBindingInfo {
            action: action.to_owned(),
            resource: resource.to_owned(),
        }
    }

    /// Build a [`RepositoryApiMeta`](crate::route::RepositoryApiMeta) with the
    /// given `has_policy`, mirroring what the `#[repository]` macro emits for a
    /// `policy = ...` (or bare) auto-API.
    fn repo_meta(has_policy: bool) -> crate::route::RepositoryApiMeta {
        crate::route::RepositoryApiMeta {
            resource_type_name: "Post",
            api_path: "/api/posts",
            has_policy,
            policy_check: None,
            scope_check: None,
        }
    }

    /// Build a [`RepositoryApiMeta`](crate::route::RepositoryApiMeta) for a
    /// `scope = ...` (but no `policy = ...`) auto-API: `has_policy` stays
    /// `false`, but the list handler carries a `scope_check` probe.
    fn repo_meta_scope_only() -> crate::route::RepositoryApiMeta {
        fn probe(_: &crate::authorization::PolicyRegistry) -> bool {
            true
        }
        crate::route::RepositoryApiMeta {
            resource_type_name: "Post",
            api_path: "/api/posts",
            has_policy: false,
            policy_check: None,
            scope_check: Some(probe),
        }
    }

    fn make_repo_route(
        method: Method,
        path: &'static str,
        name: &'static str,
        repository: Option<crate::route::RepositoryApiMeta>,
    ) -> Route {
        let mut route = make_route_with(method, path, name, dummy_api_doc());
        route.repository = repository;
        route
    }

    fn make_route_with(
        method: Method,
        path: &'static str,
        name: &'static str,
        api_doc: crate::openapi::ApiDoc,
    ) -> Route {
        async fn handler() -> &'static str {
            "ok"
        }
        Route {
            method,
            path,
            handler: get(handler),
            name,
            api_doc,
            repository: None,
            idempotency: crate::route::RouteIdempotency::Direct,
            timeout: crate::route::RouteTimeout::Inherit,
            criticality: crate::admission::Criticality::Default,
            seo: crate::seo::SeoRouteDefaults::EMPTY,
            api_version: None,
            sunset_opt_out: false,
            group: None,
        }
    }

    // ── collect_route_infos ────────────────────────────────────────────────

    #[test]
    fn collect_route_infos_empty_produces_empty() {
        let infos = collect_route_infos(&[], &[], &[], &[]).unwrap();
        assert!(infos.is_empty());
    }

    #[test]
    fn collect_route_infos_single_user_route() {
        let routes = vec![make_route(Method::GET, "/posts", "list_posts")];
        let sources = vec![RouteSource::User];
        let infos = collect_route_infos(&routes, &sources, &[], &[]).unwrap();
        assert_eq!(infos.len(), 1);
        assert_eq!(infos[0].method, "GET");
        assert_eq!(infos[0].path, "/posts");
        assert_eq!(infos[0].handler, "list_posts");
        assert_eq!(infos[0].source, RouteSource::User);
        assert!(infos[0].middleware.is_empty());
    }

    /// The listing carries the route group (#3544): `app` by default, the
    /// route's own group otherwise, in a scoped group too.
    #[test]
    fn collect_route_infos_sets_the_route_group() {
        let routes = vec![
            make_route(Method::GET, "/posts", "list_posts"),
            make_route(Method::GET, "/landing", "landing").in_group("marketing"),
        ];
        let scoped = vec![ScopedGroup {
            prefix: "/m".to_owned(),
            routes: vec![make_route(Method::GET, "/promo", "promo").in_group("marketing")],
            source: RouteSource::User,
            layer_guarded: false,
            apply_layer: Box::new(|router| router),
        }];
        let infos = collect_route_infos(&routes, &[], &scoped, &[]).unwrap();
        let groups: Vec<Option<&str>> = infos.iter().map(|i| i.group.as_deref()).collect();
        assert_eq!(
            groups,
            vec![Some("app"), Some("marketing"), Some("marketing")]
        );
    }

    #[test]
    fn collect_route_infos_multiple_methods_same_path() {
        let routes = vec![
            make_route(Method::GET, "/posts", "list_posts"),
            make_route(Method::POST, "/posts", "create_post"),
        ];
        let sources = vec![RouteSource::User, RouteSource::User];
        let infos = collect_route_infos(&routes, &sources, &[], &[]).unwrap();
        assert_eq!(infos.len(), 2);
    }

    /// Acceptance criterion for issue #605: `autumn routes` /
    /// `/actuator/routes` must keep reporting the declared effective
    /// method (`PUT`, `PATCH`, `DELETE`) even though HTML browser
    /// submissions transport those mutations as `POST` with a hidden
    /// `_method` override.
    ///
    /// Route metadata is collected at registration time from
    /// `Route::method`, never from any per-request rewrite, so the
    /// listing stays semantically honest regardless of how clients
    /// reach the route.
    #[test]
    fn collect_route_infos_reports_declared_method_for_overridable_routes() {
        let routes = vec![
            make_route(Method::PUT, "/posts/{id}", "update_post"),
            make_route(Method::PATCH, "/posts/{id}", "patch_post"),
            make_route(Method::DELETE, "/posts/{id}", "delete_post"),
        ];
        let sources = vec![RouteSource::User; 3];
        let infos = collect_route_infos(&routes, &sources, &[], &[]).unwrap();
        let methods: Vec<&str> = infos.iter().map(|i| i.method.as_str()).collect();
        assert_eq!(methods, vec!["PUT", "PATCH", "DELETE"]);
        assert!(infos.iter().all(|i| i.method != "POST"), "{infos:?}");
    }

    #[test]
    fn collect_route_infos_scoped_group_prepends_prefix() {
        let group = ScopedGroup {
            prefix: "/api".to_owned(),
            routes: vec![make_route(Method::GET, "/posts", "api_list_posts")],
            source: RouteSource::User,
            layer_guarded: false,
            apply_layer: Box::new(|r| r),
        };
        let infos = collect_route_infos(&[], &[], &[group], &[]).unwrap();
        assert_eq!(infos.len(), 1);
        assert_eq!(infos[0].path, "/api/posts");
        assert_eq!(infos[0].handler, "api_list_posts");
    }

    #[test]
    fn collect_route_infos_scoped_root_child() {
        let group = ScopedGroup {
            prefix: "/api".to_owned(),
            routes: vec![make_route(Method::GET, "/", "api_root")],
            source: RouteSource::User,
            layer_guarded: false,
            apply_layer: Box::new(|r| r),
        };
        let infos = collect_route_infos(&[], &[], &[group], &[]).unwrap();
        assert_eq!(infos.len(), 1);
        assert_eq!(infos[0].path, "/api");
    }

    #[test]
    fn collect_route_infos_marks_user_source() {
        let routes = vec![make_route(Method::POST, "/items", "create_item")];
        let sources = vec![RouteSource::User];
        let infos = collect_route_infos(&routes, &sources, &[], &[]).unwrap();
        assert_eq!(infos[0].source, RouteSource::User);
    }

    #[test]
    fn collect_route_infos_plugin_source_from_parallel_slice() {
        let routes = vec![make_route(Method::GET, "/admin", "admin_index")];
        let sources = vec![RouteSource::Plugin("admin".to_owned())];
        let infos = collect_route_infos(&routes, &sources, &[], &[]).unwrap();
        assert_eq!(infos[0].source, RouteSource::Plugin("admin".to_owned()));
    }

    #[test]
    fn collect_route_infos_plugin_source_on_scoped_group() {
        let group = ScopedGroup {
            prefix: "/admin".to_owned(),
            routes: vec![make_route(Method::GET, "/users", "admin_users")],
            source: RouteSource::Plugin("admin".to_owned()),
            layer_guarded: false,
            apply_layer: Box::new(|r| r),
        };
        let infos = collect_route_infos(&[], &[], &[group], &[]).unwrap();
        assert_eq!(infos[0].source, RouteSource::Plugin("admin".to_owned()));
        assert_eq!(infos[0].path, "/admin/users");
    }

    #[test]
    fn collect_route_infos_missing_source_defaults_to_user() {
        let routes = vec![make_route(Method::GET, "/x", "x")];
        let infos = collect_route_infos(&routes, &[], &[], &[]).unwrap();
        assert_eq!(infos[0].source, RouteSource::User);
    }

    // ── classification (#1604) ──────────────────────────────────────────────

    #[test]
    fn classify_framework_source_is_framework() {
        let (c, roles, scopes, policy) = classify(&RouteSource::Framework, &dummy_api_doc(), None);
        assert_eq!(c, RouteClassification::Framework);
        assert!(roles.is_empty() && scopes.is_empty() && !policy);
    }

    #[test]
    fn classify_secured_is_gated_and_carries_posture() {
        let api_doc = crate::openapi::ApiDoc {
            secured: true,
            required_roles: &["admin"],
            required_scopes: &["posts:write"],
            ..dummy_api_doc()
        };
        let (c, roles, scopes, policy) = classify(&RouteSource::User, &api_doc, None);
        assert_eq!(c, RouteClassification::Gated);
        assert_eq!(roles, vec!["admin"]);
        assert_eq!(scopes, vec!["posts:write"]);
        assert!(!policy);
    }

    #[test]
    fn classify_policy_is_gated_and_carries_policy_flag() {
        let api_doc = crate::openapi::ApiDoc {
            has_policy: true,
            ..dummy_api_doc()
        };
        let (c, _roles, _scopes, policy) = classify(&RouteSource::User, &api_doc, None);
        assert_eq!(c, RouteClassification::Gated);
        assert!(policy);
    }

    #[test]
    fn classify_public_is_public() {
        let api_doc = crate::openapi::ApiDoc {
            public: true,
            ..dummy_api_doc()
        };
        let (c, _, _, _) = classify(&RouteSource::User, &api_doc, None);
        assert_eq!(c, RouteClassification::Public);
    }

    #[test]
    fn classify_unannotated_is_unclassified() {
        let (c, _, _, _) = classify(&RouteSource::User, &dummy_api_doc(), None);
        assert_eq!(c, RouteClassification::Unclassified);
    }

    /// A repository CRUD route generated by `#[repository(api = ..., policy =
    /// ...)]` carries its record-level authorization guard on
    /// [`RepositoryApiMeta::has_policy`](crate::route::RepositoryApiMeta),
    /// while its handler `ApiDoc` is left at defaults (never `secured`/
    /// `has_policy`). Such a route must classify `Gated` — not
    /// `Unclassified` — so the audit gate does not flag a policy-protected
    /// endpoint as unauthenticated. (#1604)
    #[test]
    fn classify_repository_policy_is_gated() {
        let repo = repo_meta(true);
        let (c, roles, scopes, policy) =
            classify(&RouteSource::User, &dummy_api_doc(), Some(&repo));
        assert_eq!(c, RouteClassification::Gated);
        assert!(
            policy,
            "repository has_policy must surface as policy = true"
        );
        assert!(roles.is_empty() && scopes.is_empty());
    }

    /// A repository auto-API declared with `scope = ...` (but no `policy =
    /// ...`) enforces the registered scope on its generated list handler,
    /// recorded as `RepositoryApiMeta::scope_check = Some(..)` while
    /// `has_policy` stays `false`. Such a route must classify `Gated` — not
    /// `Unclassified` — so the audit gate does not flag a scope-protected list
    /// endpoint as unauthenticated. No scope *name* is recorded on the meta, so
    /// `scopes` stays empty and `policy` stays `false` (a scope is not a
    /// policy). (#1604)
    #[test]
    fn classify_repository_scope_only_is_gated() {
        let repo = repo_meta_scope_only();
        let (c, roles, scopes, policy) =
            classify(&RouteSource::User, &dummy_api_doc(), Some(&repo));
        assert_eq!(c, RouteClassification::Gated);
        assert!(
            !policy,
            "a repository scope guard is not a policy: policy must stay false"
        );
        assert!(
            roles.is_empty() && scopes.is_empty(),
            "no scope name is recorded on the meta, so scopes stays empty"
        );
    }

    /// A repository route without a policy (`#[repository(api = ...)]`, no
    /// `policy = ...`) has `has_policy == false` and stays `Unclassified`:
    /// that unauthenticated CRUD form is exactly what the audit gate should
    /// keep flagging. (#1604)
    #[test]
    fn classify_repository_without_policy_is_unclassified() {
        let repo = repo_meta(false);
        let (c, _, _, policy) = classify(&RouteSource::User, &dummy_api_doc(), Some(&repo));
        assert_eq!(c, RouteClassification::Unclassified);
        assert!(!policy);
    }

    /// Keystone falsifiability check (#1604) at the library level: an
    /// unannotated mutating handler classifies as `Unclassified` (the audit
    /// gate's failure state), and adding *either* a `#[secured]` guard or a
    /// `#[public]` marker flips it to a passing classification.
    #[test]
    fn unclassified_route_turns_green_when_guarded_or_public() {
        // Red: no auth posture declared.
        let route = make_route_with(Method::POST, "/widgets", "create_widget", dummy_api_doc());
        let infos = collect_route_infos(&[route], &[RouteSource::User], &[], &[]).unwrap();
        assert_eq!(infos[0].classification, RouteClassification::Unclassified);

        // Green via #[secured]: carries the declared role.
        let secured_doc = crate::openapi::ApiDoc {
            secured: true,
            required_roles: &["admin"],
            ..dummy_api_doc()
        };
        let route = make_route_with(Method::POST, "/widgets", "create_widget", secured_doc);
        let infos = collect_route_infos(&[route], &[RouteSource::User], &[], &[]).unwrap();
        assert_eq!(infos[0].classification, RouteClassification::Gated);
        assert_eq!(infos[0].roles, vec!["admin"]);

        // Green via #[public].
        let public_doc = crate::openapi::ApiDoc {
            public: true,
            ..dummy_api_doc()
        };
        let route = make_route_with(Method::POST, "/widgets", "create_widget", public_doc);
        let infos = collect_route_infos(&[route], &[RouteSource::User], &[], &[]).unwrap();
        assert_eq!(infos[0].classification, RouteClassification::Public);
    }

    /// Each route lists its inputs with their levels, in both route paths.
    #[test]
    fn inputs_reach_the_route_listing() {
        use crate::input::{InputDoc, SubmitLevel};
        const INPUTS: &[InputDoc] = &[
            InputDoc {
                type_name: "UpdateUserRole",
                submit: SubmitLevel::Secured { roles: &["admin"] },
            },
            InputDoc {
                type_name: "Ingest",
                submit: SubmitLevel::Unchecked {
                    reason: "a layer checks the token",
                },
            },
        ];
        let doc = || crate::openapi::ApiDoc {
            inputs: INPUTS,
            ..dummy_api_doc()
        };
        let route = make_route_with(Method::POST, "/a", "a", doc());
        let grouped = make_route_with(Method::POST, "/b", "b", doc());
        let infos = collect_route_infos(
            &[route],
            &[RouteSource::User],
            &[group_of(false, vec![grouped])],
            &[],
        )
        .unwrap();
        for info in &infos {
            assert_eq!(
                info.inputs,
                vec![
                    InputInfo {
                        name: "UpdateUserRole".to_owned(),
                        submit: r#"secured("admin")"#.to_owned(),
                        reason: None,
                    },
                    InputInfo {
                        name: "Ingest".to_owned(),
                        submit: "unchecked".to_owned(),
                        reason: Some("a layer checks the token".to_owned()),
                    },
                ]
            );
        }
        let json = serde_json::to_value(&infos[0]).unwrap();
        assert_eq!(json["inputs"][1]["reason"], "a layer checks the token");
        assert!(json["inputs"][0].get("reason").is_none());

        // A route with no input keeps its old JSON shape.
        let bare = make_route(Method::GET, "/c", "c");
        let infos = collect_route_infos(&[bare], &[RouteSource::User], &[], &[]).unwrap();
        let json = serde_json::to_value(&infos[0]).unwrap();
        assert!(json.get("inputs").is_none(), "{json}");
    }

    /// Group helper for the layer-guard tests (#2468).
    fn group_of(layer_guarded: bool, routes: Vec<Route>) -> ScopedGroup {
        ScopedGroup {
            prefix: "/api".to_owned(),
            routes,
            source: RouteSource::User,
            layer_guarded,
            apply_layer: Box::new(|r| r),
        }
    }

    /// An unclassified route in a layer-guarded group is `Gated` and flagged
    /// as declared. The macros cannot see the layer.
    #[test]
    fn layer_guarded_group_gates_an_unclassified_route() {
        let route = make_route_with(Method::GET, "/todos", "list", dummy_api_doc());
        let infos = collect_route_infos(&[], &[], &[group_of(true, vec![route])], &[]).unwrap();
        assert_eq!(infos[0].classification, RouteClassification::Gated);
        assert!(infos[0].layer_guarded);
        assert!(infos[0].roles.is_empty() && !infos[0].policy);
    }

    /// Without the declaration, the same route still fails the audit.
    #[test]
    fn plain_scoped_group_stays_unclassified() {
        let route = make_route_with(Method::GET, "/todos", "list", dummy_api_doc());
        let infos = collect_route_infos(&[], &[], &[group_of(false, vec![route])], &[]).unwrap();
        assert_eq!(infos[0].classification, RouteClassification::Unclassified);
        assert!(!infos[0].layer_guarded);
    }

    /// An explicit `#[public]` wins over the group. The manifest must not hide it.
    #[test]
    fn layer_guard_does_not_override_public() {
        let doc = crate::openapi::ApiDoc {
            public: true,
            ..dummy_api_doc()
        };
        let route = make_route_with(Method::GET, "/todos", "list", doc);
        let infos = collect_route_infos(&[], &[], &[group_of(true, vec![route])], &[]).unwrap();
        assert_eq!(infos[0].classification, RouteClassification::Public);
        assert!(!infos[0].layer_guarded);
    }

    /// A plugin cannot declare a guard for its own routes.
    #[test]
    fn layer_guard_is_ignored_for_plugin_groups() {
        let route = make_route_with(Method::GET, "/todos", "list", dummy_api_doc());
        let mut group = group_of(true, vec![route]);
        group.source = RouteSource::Plugin("x".to_owned());
        let infos = collect_route_infos(&[], &[], &[group], &[]).unwrap();
        assert_eq!(infos[0].classification, RouteClassification::Unclassified);
        assert!(!infos[0].layer_guarded);
    }

    /// The wire contract with `autumn routes audit`: `true` is sent, `false` is not.
    #[test]
    fn layer_guarded_serialises_only_when_true() {
        let route = make_route_with(Method::GET, "/todos", "list", dummy_api_doc());
        let mut infos = collect_route_infos(&[], &[], &[group_of(true, vec![route])], &[]).unwrap();
        let json = serde_json::to_string(&infos[0]).unwrap();
        assert!(json.contains(r#""layer_guarded":true"#), "{json}");
        infos[0].layer_guarded = false;
        let json = serde_json::to_string(&infos[0]).unwrap();
        assert!(!json.contains("layer_guarded"), "{json}");
    }

    /// A handler guard is proven. It keeps its stronger claim.
    #[test]
    fn layer_guard_does_not_weaken_a_handler_guard() {
        let doc = crate::openapi::ApiDoc {
            secured: true,
            required_roles: &["admin"],
            ..dummy_api_doc()
        };
        let route = make_route_with(Method::GET, "/todos", "list", doc);
        let infos = collect_route_infos(&[], &[], &[group_of(true, vec![route])], &[]).unwrap();
        assert_eq!(infos[0].classification, RouteClassification::Gated);
        assert_eq!(infos[0].roles, vec!["admin"]);
        assert!(!infos[0].layer_guarded);
    }

    /// End-to-end through `collect_route_infos`: a policy-protected repository
    /// CRUD route classifies `Gated` (carrying `policy = true`) rather than
    /// `Unclassified`, so it does not fail the audit gate. A bare repository
    /// route (no policy) stays `Unclassified`. (#1604)
    #[test]
    fn collect_repository_policy_route_is_gated() {
        let route = make_repo_route(
            Method::POST,
            "/api/posts",
            "posts_create",
            Some(repo_meta(true)),
        );
        let infos = collect_route_infos(&[route], &[RouteSource::User], &[], &[]).unwrap();
        assert_eq!(infos[0].classification, RouteClassification::Gated);
        assert!(infos[0].policy);

        let bare = make_repo_route(
            Method::POST,
            "/api/posts",
            "posts_create",
            Some(repo_meta(false)),
        );
        let infos = collect_route_infos(&[bare], &[RouteSource::User], &[], &[]).unwrap();
        assert_eq!(infos[0].classification, RouteClassification::Unclassified);
        assert!(!infos[0].policy);
    }

    #[test]
    fn collect_carries_handler_module_when_present() {
        let api_doc = crate::openapi::ApiDoc {
            public: true,
            module_path: "myapp::widgets",
            ..dummy_api_doc()
        };
        let route = make_route_with(Method::GET, "/widgets", "list_widgets", api_doc);
        let infos = collect_route_infos(&[route], &[RouteSource::User], &[], &[]).unwrap();
        assert_eq!(infos[0].module.as_deref(), Some("myapp::widgets"));
    }

    // ── #[authorize] bindings (#1627) ──────────────────────────────────────

    /// The wire list is a *set* of bindings, not a transcript of the source:
    /// unlike `roles`/`scopes` (which keep `#[secured]` attribute order), it is
    /// sorted by `(action, resource)` and deduplicated so the manifest diff is
    /// byte-deterministic and the audit's "removing an `#[authorize]` removes
    /// exactly that binding" claim is order-independent.
    #[test]
    fn authorize_bindings_are_sorted_and_deduped() {
        let api_doc = crate::openapi::ApiDoc {
            has_policy: true,
            authorize_bindings: &[
                crate::openapi::AuthorizeBinding {
                    action: "update",
                    resource: "Note",
                },
                crate::openapi::AuthorizeBinding {
                    action: "delete",
                    resource: "Note",
                },
                crate::openapi::AuthorizeBinding {
                    action: "update",
                    resource: "Note",
                },
                crate::openapi::AuthorizeBinding {
                    action: "update",
                    resource: "Comment",
                },
            ],
            ..dummy_api_doc()
        };

        let bindings = authorize_bindings_of(&RouteSource::User, &api_doc);

        assert_eq!(
            bindings,
            vec![
                binding("delete", "Note"),
                binding("update", "Comment"),
                binding("update", "Note"),
            ],
            "bindings must be sorted by (action, resource) and deduplicated"
        );
    }

    /// `Vec::dedup` only collapses *adjacent* equal elements, so a helper that
    /// deduped before sorting would leave the duplicate pair in place. Pin the
    /// order of the two operations with duplicates that are separated in the
    /// source.
    #[test]
    fn authorize_bindings_dedup_runs_after_sorting() {
        let api_doc = crate::openapi::ApiDoc {
            authorize_bindings: &[
                crate::openapi::AuthorizeBinding {
                    action: "show",
                    resource: "Note",
                },
                crate::openapi::AuthorizeBinding {
                    action: "delete",
                    resource: "Note",
                },
                crate::openapi::AuthorizeBinding {
                    action: "show",
                    resource: "Note",
                },
            ],
            ..dummy_api_doc()
        };

        assert_eq!(
            authorize_bindings_of(&RouteSource::User, &api_doc),
            vec![binding("delete", "Note"), binding("show", "Note")],
        );
    }

    /// Framework routes are pre-classified and carry no handler metadata, so
    /// they never report a binding — mirroring `classify`, which short-circuits
    /// on [`RouteSource::Framework`] before reading the `ApiDoc` at all.
    #[test]
    fn framework_routes_carry_no_authorize_bindings() {
        let api_doc = crate::openapi::ApiDoc {
            has_policy: true,
            authorize_bindings: &[crate::openapi::AuthorizeBinding {
                action: "update",
                resource: "Note",
            }],
            ..dummy_api_doc()
        };

        assert!(
            authorize_bindings_of(&RouteSource::Framework, &api_doc).is_empty(),
            "a framework route must never report an #[authorize] binding"
        );
    }

    /// End-to-end through `collect_route_infos`: the bindings recorded by the
    /// route macros reach the `RouteInfo` the dump serializes.
    #[test]
    fn collect_carries_authorize_bindings() {
        let api_doc = crate::openapi::ApiDoc {
            has_policy: true,
            authorize_bindings: &[crate::openapi::AuthorizeBinding {
                action: "update",
                resource: "Note",
            }],
            ..dummy_api_doc()
        };
        let route = make_route_with(Method::POST, "/notes/{id}", "update_note", api_doc);
        let infos = collect_route_infos(&[route], &[RouteSource::User], &[], &[]).unwrap();

        assert_eq!(infos[0].authorize_bindings, vec![binding("update", "Note")]);
        assert!(infos[0].policy, "a bound route is still policy-guarded");
    }

    // ── `agent_grant` (#1691) ───────────────────────────────────────────

    /// One hand-built authority, standing in for what `#[agent_operable]`
    /// emits. `autumn routes` only ever reads the grant's *name* off it.
    fn refund_authority() -> &'static crate::agent_authority::AgentAuthority {
        static GRANT: crate::agent_authority::Grant = crate::agent_authority::Grant {
            name: "RefundDrafter",
            writes: &["Refund"],
            unbounded_writes: &[],
            tenant_scope: crate::agent_authority::TenantScope::Scoped,
            outbound: &[],
            webhooks: &[],
            jobs: &[],
            rate: None,
            spend: None,
            reversibility: crate::agent_authority::Reversibility::Compensable,
            location: "crates/autumn-web/src/route_listing.rs",
        };
        static AUTHORITY: crate::agent_authority::AgentAuthority =
            crate::agent_authority::AgentAuthority {
                action: "draft_refund",
                module_path: "autumn_web::route_listing::tests",
                location: "crates/autumn-web/src/route_listing.rs",
                grant: &GRANT,
                effects: &[],
                asserted_effect_free_sites: 0,
                asserted_effect_free: &[],
            };
        &AUTHORITY
    }

    #[test]
    fn collect_carries_the_agent_grant_name() {
        let api_doc = crate::openapi::ApiDoc {
            agent_authority: Some(refund_authority()),
            ..dummy_api_doc()
        };
        let route = make_route_with(Method::POST, "/api/refunds", "draft_refund", api_doc);
        let infos = collect_route_infos(&[route], &[RouteSource::User], &[], &[]).unwrap();

        assert_eq!(infos[0].agent_grant.as_deref(), Some("RefundDrafter"));
    }

    #[test]
    fn collect_leaves_an_ungoverned_route_without_a_grant() {
        // The authority manifest keys `ungoverned_tools` off `None`; a made-up grant would
        // hide the gap.
        let route = make_route_with(Method::POST, "/api/notes", "write_note", dummy_api_doc());
        let infos = collect_route_infos(&[route], &[RouteSource::User], &[], &[]).unwrap();

        assert_eq!(infos[0].agent_grant, None);
    }

    #[test]
    fn route_info_elides_an_absent_agent_grant() {
        // Elided when absent, like the other optional fields, so existing dump entries stay
        // byte-stable for older consumers.
        let info = RouteInfo {
            method: "POST".to_owned(),
            path: "/api/notes".to_owned(),
            handler: "write_note".to_owned(),
            ..Default::default()
        };
        let value = serde_json::to_value(&info).unwrap();
        assert!(
            value.get("agent_grant").is_none(),
            "an absent grant must not be serialized: {value}"
        );

        let governed = RouteInfo {
            agent_grant: Some("RefundDrafter".to_owned()),
            ..info
        };
        let value = serde_json::to_value(&governed).unwrap();
        assert_eq!(value["agent_grant"], "RefundDrafter");
        let decoded: RouteInfo = serde_json::from_value(value).unwrap();
        assert_eq!(decoded.agent_grant.as_deref(), Some("RefundDrafter"));
    }

    /// Field 15 follows the field 9-14 convention: elided when empty, so the
    /// first fourteen keys of every existing dump entry stay byte-stable and an
    /// *old* consumer sees the JSON it already knows.
    #[test]
    fn route_info_elides_empty_authorize_bindings() {
        let info = RouteInfo {
            method: "GET".to_owned(),
            path: "/health".to_owned(),
            handler: "health".to_owned(),
            ..Default::default()
        };
        let value = serde_json::to_value(&info).unwrap();
        assert!(
            value.get("authorize_bindings").is_none(),
            "an empty binding list must not be serialized: {value}"
        );

        let bound = RouteInfo {
            authorize_bindings: vec![binding("update", "Note")],
            ..info
        };
        let value = serde_json::to_value(&bound).unwrap();
        assert_eq!(
            value["authorize_bindings"],
            serde_json::json!([{ "action": "update", "resource": "Note" }]),
        );
        let decoded: RouteInfo = serde_json::from_value(value).unwrap();
        assert_eq!(decoded.authorize_bindings, vec![binding("update", "Note")]);
    }

    /// The other half of the compatibility contract: `#[serde(default)]` lets a
    /// *new* consumer read a dump produced before the field existed, rather
    /// than failing the whole parse on a missing key.
    #[test]
    fn route_info_deserializes_old_dump_without_bindings() {
        let old = serde_json::json!({
            "method": "POST",
            "path": "/notes/{id}",
            "handler": "update_note",
            "source": "user",
            "middleware": [],
            "classification": "gated",
            "policy": true,
        });

        let decoded: RouteInfo = serde_json::from_value(old).unwrap();
        assert!(
            decoded.authorize_bindings.is_empty(),
            "a dump without the key must decode to an empty list"
        );
        assert!(decoded.policy, "the pre-existing keys must still decode");
    }

    #[test]
    fn framework_get_helper_is_exempt() {
        let info = RouteInfo::framework_get("/actuator/health".to_owned(), "actuator");
        assert_eq!(info.classification, RouteClassification::Framework);
        assert_eq!(info.source, RouteSource::Framework);
        assert_eq!(info.method, "GET");
    }

    #[test]
    fn route_classification_serializes_to_lowercase_tag() {
        assert_eq!(
            serde_json::to_string(&RouteClassification::Gated).unwrap(),
            "\"gated\""
        );
        assert_eq!(
            serde_json::to_string(&RouteClassification::Unclassified).unwrap(),
            "\"unclassified\""
        );
        let decoded: RouteClassification = serde_json::from_str("\"public\"").unwrap();
        assert_eq!(decoded, RouteClassification::Public);
    }

    // ── sort_route_infos ───────────────────────────────────────────────────

    #[test]
    fn sort_route_infos_by_path_then_method() {
        let mut infos = vec![
            RouteInfo {
                method: "POST".to_owned(),
                path: "/posts".to_owned(),
                handler: "create".to_owned(),
                source: RouteSource::User,
                middleware: vec![],
                api_version: None,
                status: None,
                sunset_opt_out: None,
                ..Default::default()
            },
            RouteInfo {
                method: "GET".to_owned(),
                path: "/posts".to_owned(),
                handler: "list".to_owned(),
                source: RouteSource::User,
                middleware: vec![],
                api_version: None,
                status: None,
                sunset_opt_out: None,
                ..Default::default()
            },
            RouteInfo {
                method: "GET".to_owned(),
                path: "/about".to_owned(),
                handler: "about".to_owned(),
                source: RouteSource::User,
                middleware: vec![],
                api_version: None,
                status: None,
                sunset_opt_out: None,
                ..Default::default()
            },
        ];
        sort_route_infos(&mut infos);
        assert_eq!(infos[0].path, "/about");
        assert_eq!(infos[1].path, "/posts");
        assert_eq!(infos[1].method, "GET");
        assert_eq!(infos[2].path, "/posts");
        assert_eq!(infos[2].method, "POST");
    }

    #[test]
    fn sort_route_infos_stable_on_equal() {
        let mut infos = vec![
            RouteInfo {
                method: "GET".to_owned(),
                path: "/z".to_owned(),
                handler: "z".to_owned(),
                source: RouteSource::User,
                middleware: vec![],
                api_version: None,
                status: None,
                sunset_opt_out: None,
                ..Default::default()
            },
            RouteInfo {
                method: "GET".to_owned(),
                path: "/a".to_owned(),
                handler: "a".to_owned(),
                source: RouteSource::User,
                middleware: vec![],
                api_version: None,
                status: None,
                sunset_opt_out: None,
                ..Default::default()
            },
        ];
        sort_route_infos(&mut infos);
        assert_eq!(infos[0].path, "/a");
        assert_eq!(infos[1].path, "/z");
    }

    // ── RouteSource serialization ──────────────────────────────────────────

    #[test]
    fn route_source_user_serializes_to_string() {
        let s = serde_json::to_string(&RouteSource::User).unwrap();
        assert_eq!(s, "\"user\"");
    }

    #[test]
    fn route_source_framework_serializes_to_string() {
        let s = serde_json::to_string(&RouteSource::Framework).unwrap();
        assert_eq!(s, "\"framework\"");
    }

    #[test]
    fn route_source_plugin_serializes_with_name() {
        let s = serde_json::to_string(&RouteSource::Plugin("admin".to_owned())).unwrap();
        assert_eq!(s, "\"plugin:admin\"");
    }

    #[test]
    fn route_source_roundtrips_user() {
        let original = RouteSource::User;
        let json = serde_json::to_string(&original).unwrap();
        let decoded: RouteSource = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, original);
    }

    #[test]
    fn route_source_roundtrips_plugin() {
        let original = RouteSource::Plugin("harvest".to_owned());
        let json = serde_json::to_string(&original).unwrap();
        let decoded: RouteSource = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, original);
    }

    #[test]
    fn route_source_roundtrips_framework() {
        let original = RouteSource::Framework;
        let json = serde_json::to_string(&original).unwrap();
        let decoded: RouteSource = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, original);
    }

    /// `from_wire` reads the dump form, the same as `Deserialize` (#2828).
    #[test]
    fn route_source_from_wire_reads_the_dump_form() {
        for source in [
            RouteSource::User,
            RouteSource::Framework,
            RouteSource::Plugin("admin".to_owned()),
            RouteSource::Plugin(String::new()),
        ] {
            assert_eq!(RouteSource::from_wire(&source.to_string()), source);
        }
        assert_eq!(RouteSource::from_wire("something-else"), RouteSource::User);
    }

    // ── append_framework_routes ────────────────────────────────────────────

    #[test]
    fn append_framework_routes_includes_probe_paths() {
        let config = AutumnConfig::default();
        let mut infos = Vec::new();
        append_framework_routes(&mut infos, &config);
        let paths: Vec<&str> = infos.iter().map(|i| i.path.as_str()).collect();
        assert!(
            paths.contains(&config.health.path.as_str()),
            "health path missing: {paths:?}"
        );
        assert!(
            paths.contains(&config.health.live_path.as_str()),
            "live path missing: {paths:?}"
        );
        assert!(
            paths.contains(&config.health.ready_path.as_str()),
            "ready path missing: {paths:?}"
        );
        assert!(
            paths.contains(&config.health.startup_path.as_str()),
            "startup path missing: {paths:?}"
        );
    }

    /// A user `GET` on a probe path wins, and the router does not mount the
    /// probe (#1971). So the listing must not list it either: two entries for
    /// one route make the posture manifest corrupt (#2472).
    #[test]
    fn append_framework_routes_skips_a_probe_a_user_route_owns() {
        let config = AutumnConfig::default();
        let mut infos = vec![RouteInfo {
            method: "GET".to_owned(),
            path: config.health.path.clone(),
            handler: "my_health".to_owned(),
            source: RouteSource::User,
            ..RouteInfo::default()
        }];
        append_framework_routes(&mut infos, &config);
        let at_health: Vec<&RouteInfo> = infos
            .iter()
            .filter(|i| i.method == "GET" && i.path == config.health.path)
            .collect();
        assert_eq!(at_health.len(), 1, "{at_health:?}");
        assert_eq!(at_health[0].handler, "my_health");
        assert!(
            infos.iter().any(|i| i.path == config.health.live_path),
            "the other probes stay listed"
        );
    }

    /// `health.enabled = false` mounts no probe, so none is listed.
    #[test]
    fn append_framework_routes_lists_no_probe_when_health_is_off() {
        let mut config = AutumnConfig::default();
        config.health.enabled = false;
        let mut infos = Vec::new();
        append_framework_routes(&mut infos, &config);
        for probe in [
            &config.health.path,
            &config.health.live_path,
            &config.health.ready_path,
            &config.health.startup_path,
        ] {
            assert!(
                !infos.iter().any(|i| &i.path == probe),
                "{probe} is not mounted, so it must not be listed"
            );
        }
    }

    #[test]
    fn append_framework_routes_marks_framework_source() {
        let config = AutumnConfig::default();
        let mut infos = Vec::new();
        append_framework_routes(&mut infos, &config);
        for info in &infos {
            assert_eq!(
                info.source,
                RouteSource::Framework,
                "expected Framework source for {}: {:?}",
                info.path,
                info.source
            );
        }
    }

    #[test]
    fn append_framework_routes_custom_health_path() {
        let mut config = AutumnConfig::default();
        config.health.path = "/ping".to_owned();
        let mut infos = Vec::new();
        append_framework_routes(&mut infos, &config);
        let paths: Vec<&str> = infos.iter().map(|i| i.path.as_str()).collect();
        assert!(
            paths.contains(&"/ping"),
            "custom health path missing: {paths:?}"
        );
    }

    /// Codex P2 (issue #1627): mutating actuator routes must be enumerated with
    /// their real HTTP method so the `csrf` posture dimension can see them.
    /// `PUT {prefix}/loggers/{name}` is mounted at runtime when
    /// `actuator.sensitive = true` but was previously absent from the listing.
    #[test]
    fn append_framework_routes_includes_mutating_actuator_routes() {
        let mut config = AutumnConfig::default();
        config.actuator.sensitive = true;
        let prefix = config.actuator.prefix.clone();
        let mut infos = Vec::new();
        append_framework_routes(&mut infos, &config);

        let loggers_path = format!("{prefix}/loggers/{{name}}");
        assert!(
            infos.iter().any(|i| i.method == "PUT"
                && i.path == loggers_path
                && i.classification == RouteClassification::Framework),
            "expected PUT {loggers_path} framework route: {infos:?}"
        );

        let replay_path = format!("{prefix}/webhooks/replay");
        assert!(
            !infos
                .iter()
                .any(|i| i.method == "GET" && i.path == replay_path),
            "phantom GET {replay_path} must not be listed: {infos:?}"
        );
    }

    /// Companion to the above, guarded on `http-client`: the DLQ replay endpoint
    /// is mounted as `POST` and must be enumerated as such.
    #[cfg(feature = "http-client")]
    #[test]
    fn append_framework_routes_includes_webhook_replay_post() {
        let mut config = AutumnConfig::default();
        config.actuator.sensitive = true;
        let prefix = config.actuator.prefix.clone();
        let mut infos = Vec::new();
        append_framework_routes(&mut infos, &config);

        let replay_path = format!("{prefix}/webhooks/replay");
        assert!(
            infos.iter().any(|i| i.method == "POST"
                && i.path == replay_path
                && i.classification == RouteClassification::Framework),
            "expected POST {replay_path} framework route: {infos:?}"
        );
        let dlq_path = format!("{prefix}/webhooks/dlq");
        assert!(
            infos
                .iter()
                .any(|i| i.method == "GET" && i.path == dlq_path),
            "expected GET {dlq_path} framework route: {infos:?}"
        );
    }

    /// Regression guard (#1627): `/webhooks/replay` must stay in the runtime
    /// path set (`actuator_endpoint_paths`) that seeds the startup-barrier
    /// allow-list, while the GET-only route listing must NOT emit a phantom
    /// GET for it (only the real `POST`). A prior fix dropped the path from
    /// `actuator_endpoint_paths` entirely to kill the phantom GET, which also
    /// silently removed it from the barrier bypass set — this asserts both
    /// halves are decoupled: complete runtime set, clean listing.
    #[cfg(feature = "http-client")]
    #[test]
    fn webhook_replay_in_runtime_set_but_not_a_phantom_get_listing() {
        let mut config = AutumnConfig::default();
        config.actuator.sensitive = true;
        let prefix = config.actuator.prefix.clone();
        let replay_path = format!("{prefix}/webhooks/replay");

        let runtime_paths = crate::actuator::actuator_endpoint_paths(
            &prefix,
            crate::actuator::ActuatorExposure::of(&config.actuator),
        );
        assert!(
            runtime_paths.contains(&replay_path),
            "runtime actuator_endpoint_paths must contain {replay_path} so the \
             startup barrier bypasses the POST: {runtime_paths:?}"
        );

        let mut infos = Vec::new();
        append_framework_routes(&mut infos, &config);
        assert!(
            !infos
                .iter()
                .any(|i| i.method == "GET" && i.path == replay_path),
            "listing must not contain a phantom GET {replay_path}: {infos:?}"
        );
        assert!(
            infos
                .iter()
                .any(|i| i.method == "POST" && i.path == replay_path),
            "listing must contain POST {replay_path}: {infos:?}"
        );
    }

    /// The CSRF token route is listed when CSRF is on, the same gate as its
    /// mount, and the two scripts edge pages load are listed by name.
    #[test]
    fn framework_routes_include_the_csrf_token_route_when_csrf_is_on() {
        let path = crate::security::csrf_route::CSRF_PATH;
        let mut config = AutumnConfig::default();
        let mut infos = Vec::new();
        append_framework_routes(&mut infos, &config);
        assert!(!infos.iter().any(|i| i.path == path), "{infos:?}");
        for (script, name) in [
            (autumn_ui::scripts::THEME_JS_PATH, "autumn_theme"),
            (autumn_ui::scripts::CSRF_JS_PATH, "autumn_csrf"),
        ] {
            assert!(
                infos.iter().any(|i| i.path == script && i.handler == name),
                "{script}: {infos:?}"
            );
        }

        config.security.csrf.enabled = true;
        let mut infos = Vec::new();
        append_framework_routes(&mut infos, &config);
        assert!(
            infos.iter().any(|i| i.method == "GET"
                && i.path == path
                && i.handler == "csrf_token"
                && i.classification == RouteClassification::Framework),
            "{infos:?}"
        );
    }

    /// #1627: the tracked-job status endpoint (`GET /_autumn/jobs/{token}`) is
    /// mounted by default and must be enumerated; disabling
    /// `jobs.tracking.route_enabled` (the same gate as the router mount) drops
    /// both the mount and the listing.
    #[test]
    fn framework_routes_include_job_status_when_enabled() {
        let mut config = AutumnConfig::default();
        assert!(
            config.jobs.tracking.route_enabled,
            "job status route should default to enabled"
        );
        let mut infos = Vec::new();
        append_framework_routes(&mut infos, &config);
        assert!(
            infos.iter().any(|i| i.method == "GET"
                && i.path == crate::job_tracking::JOB_STATUS_ROUTE_PATH
                && i.classification == RouteClassification::Framework),
            "expected GET {} framework route when enabled: {infos:?}",
            crate::job_tracking::JOB_STATUS_ROUTE_PATH
        );

        config.jobs.tracking.route_enabled = false;
        let mut infos = Vec::new();
        append_framework_routes(&mut infos, &config);
        assert!(
            !infos
                .iter()
                .any(|i| i.path == crate::job_tracking::JOB_STATUS_ROUTE_PATH),
            "job status route must be absent when disabled: {infos:?}"
        );
    }

    /// T18 (AC5, issue #1526): `autumn routes` introspection lists the story
    /// gallery endpoints exactly when the resolved config enables them.
    #[cfg(feature = "maud")]
    #[test]
    fn framework_routes_include_stories_when_enabled() {
        let mut config = AutumnConfig::default();
        config.stories.enabled = true;
        let mut infos = Vec::new();
        append_framework_routes(&mut infos, &config);
        let paths: Vec<&str> = infos.iter().map(|i| i.path.as_str()).collect();
        assert!(
            paths.contains(&crate::stories::STORIES_PATH),
            "enabled stories must list the index route: {paths:?}"
        );
        assert!(
            paths.contains(&"/_stories/{slug}"),
            "enabled stories must list the detail route: {paths:?}"
        );
        assert!(
            paths.contains(&"/_stories/{slug}/page"),
            "enabled stories must list the fixture page route: {paths:?}"
        );
        // The demo backends must be listed too, or route-dump consumers cannot see them and
        // the OpenAPI/MCP collision preflight cannot reserve them.
        for (demo_path, _) in crate::stories::demo_routes() {
            assert!(
                paths.contains(&demo_path),
                "enabled stories must list the demo route {demo_path}: {paths:?}"
            );
        }

        let default_config = AutumnConfig::default();
        let mut infos = Vec::new();
        append_framework_routes(&mut infos, &default_config);
        let paths: Vec<&str> = infos.iter().map(|i| i.path.as_str()).collect();
        assert!(
            !paths.contains(&"/_stories"),
            "disabled stories must not be listed: {paths:?}"
        );
        assert!(
            !paths.contains(&"/_stories/{slug}"),
            "disabled stories must not list the detail route: {paths:?}"
        );
    }

    /// Codex P2 (issue #1627): when the RFC 8058 one-click unsubscribe endpoint
    /// is mounted, runtime merges `unsubscribe_router()` — a GET and a POST at
    /// `UNSUBSCRIBE_PATH` — and exempts the path from CSRF. `append_framework_routes`
    /// must list both methods (matching the same `should_mount_unsubscribe_endpoint()`
    /// predicate the exempt fold uses) so the csrf posture dimension can see the
    /// mutating POST. When the endpoint is not mounted, neither route is listed.
    #[cfg(feature = "mail")]
    #[test]
    fn append_framework_routes_includes_mounted_unsubscribe_routes() {
        let mut config = AutumnConfig::default();
        config.mail.mount_unsubscribe_endpoint = true;
        config.mail.unsubscribe_base_url = Some("https://example.com".to_owned());
        assert!(
            config.mail.should_mount_unsubscribe_endpoint(),
            "test precondition: unsubscribe endpoint must be mounted"
        );
        let mut infos = Vec::new();
        append_framework_routes(&mut infos, &config);

        assert!(
            infos.iter().any(|i| i.method == "POST"
                && i.path == crate::mail::UNSUBSCRIBE_PATH
                && i.classification == RouteClassification::Framework),
            "expected POST {} framework route: {infos:?}",
            crate::mail::UNSUBSCRIBE_PATH
        );
        assert!(
            infos.iter().any(|i| i.method == "GET"
                && i.path == crate::mail::UNSUBSCRIBE_PATH
                && i.classification == RouteClassification::Framework),
            "expected GET {} framework route: {infos:?}",
            crate::mail::UNSUBSCRIBE_PATH
        );

        let plain = AutumnConfig::default();
        assert!(!plain.mail.should_mount_unsubscribe_endpoint());
        let mut infos = Vec::new();
        append_framework_routes(&mut infos, &plain);
        assert!(
            !infos
                .iter()
                .any(|i| i.path == crate::mail::UNSUBSCRIBE_PATH),
            "unmounted unsubscribe path must not be listed: {infos:?}"
        );
    }

    // ── join_scope_path ────────────────────────────────────────────────────

    #[test]
    fn join_scope_path_normal() {
        assert_eq!(join_scope_path("/api", "/posts"), "/api/posts");
    }

    #[test]
    fn join_scope_path_root_child() {
        assert_eq!(join_scope_path("/api", "/"), "/api");
    }

    #[test]
    fn join_scope_path_empty_child() {
        assert_eq!(join_scope_path("/api", ""), "/api");
    }

    #[test]
    fn join_scope_path_trailing_slash_on_prefix() {
        assert_eq!(join_scope_path("/api/", "/posts"), "/api/posts");
    }

    #[test]
    fn join_scope_path_empty_prefix() {
        assert_eq!(join_scope_path("", "/posts"), "/posts");
    }

    #[test]
    fn join_scope_path_root_prefix_root_child() {
        assert_eq!(join_scope_path("", "/"), "/");
    }

    // ── RouteInfo JSON roundtrip ───────────────────────────────────────────

    #[test]
    fn route_info_roundtrips_json() {
        let info = RouteInfo {
            method: "GET".to_owned(),
            path: "/posts/{id}".to_owned(),
            handler: "posts::show".to_owned(),
            source: RouteSource::User,
            middleware: vec!["secured".to_owned()],
            api_version: None,
            status: None,
            sunset_opt_out: None,
            ..Default::default()
        };
        let json = serde_json::to_string(&info).unwrap();
        let decoded: RouteInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.method, "GET");
        assert_eq!(decoded.path, "/posts/{id}");
        assert_eq!(decoded.handler, "posts::show");
        assert_eq!(decoded.source, RouteSource::User);
        assert_eq!(decoded.middleware, vec!["secured"]);
    }

    // ── append_openapi_routes ──────────────────────────────────────────────

    #[cfg(feature = "openapi")]
    #[test]
    fn append_openapi_routes_adds_json_and_ui_paths() {
        let config = crate::openapi::OpenApiConfig::new("Test", "1.0.0");
        let mut infos = Vec::new();
        append_openapi_routes(&mut infos, &config);
        let paths: Vec<&str> = infos.iter().map(|i| i.path.as_str()).collect();
        assert!(
            paths.contains(&"/openapi.json"),
            "openapi json path missing: {paths:?}"
        );
        assert!(
            paths.contains(&"/swagger-ui"),
            "swagger ui path missing: {paths:?}"
        );
        for asset in crate::openapi::swagger_ui_asset_paths("/swagger-ui") {
            assert!(
                paths.contains(&asset.as_str()),
                "swagger ui asset missing: {asset} in {paths:?}"
            );
        }
        for info in &infos {
            assert_eq!(info.source, RouteSource::Framework);
            assert_eq!(info.method, "GET");
        }
    }

    #[cfg(feature = "openapi")]
    #[test]
    fn append_openapi_routes_custom_paths() {
        let config = crate::openapi::OpenApiConfig::new("Test", "1.0.0")
            .openapi_json_path("/docs/openapi.json")
            .swagger_ui_path(Some("/docs/ui".to_owned()));
        let mut infos = Vec::new();
        append_openapi_routes(&mut infos, &config);
        let paths: Vec<&str> = infos.iter().map(|i| i.path.as_str()).collect();
        assert!(paths.contains(&"/docs/openapi.json"));
        assert!(paths.contains(&"/docs/ui"));
    }

    #[cfg(feature = "openapi")]
    #[test]
    fn append_openapi_routes_no_swagger_ui_when_none() {
        let config = crate::openapi::OpenApiConfig::new("Test", "1.0.0").swagger_ui_path(None);
        let mut infos = Vec::new();
        append_openapi_routes(&mut infos, &config);
        // Only the JSON endpoint; no swagger-ui entry.
        assert_eq!(infos.len(), 1);
        assert_eq!(infos[0].path, "/openapi.json");
    }

    // ── append_framework_routes static ────────────────────────────────────

    #[test]
    fn append_framework_routes_includes_static_catch_all() {
        let config = AutumnConfig::default();
        let mut infos = Vec::new();
        append_framework_routes(&mut infos, &config);
        let static_route = infos.iter().find(|r| r.path == "/static/{*path}");
        assert!(
            static_route.is_some(),
            "framework routes should include /static/{{*path}}"
        );
        let r = static_route.unwrap();
        assert_eq!(r.method, "GET");
        assert_eq!(r.handler, "static_files");
        assert_eq!(r.source, RouteSource::Framework);
    }

    // ── append_dev_reload_routes ───────────────────────────────────────────

    #[test]
    fn append_dev_reload_routes_empty_when_dev_disabled() {
        let env = crate::config::MockEnv::new();
        let mut infos = Vec::new();
        append_dev_reload_routes_with_env(&mut infos, &env);
        assert!(infos.is_empty(), "expected no dev routes without dev env");
    }

    fn dev_env() -> crate::config::MockEnv {
        crate::config::MockEnv::new()
            .with("AUTUMN_DEV_RELOAD", "1")
            .with("AUTUMN_DEV_RELOAD_STATE", "state.json")
    }

    /// Framework routes list the dev live-reload paths under the router's
    /// gate, so `autumn routes` and the graph both see them (#2520 item 7).
    #[test]
    fn append_framework_routes_lists_dev_reload_when_dev_env_is_set() {
        let config = AutumnConfig::default();
        let mut infos = Vec::new();
        append_framework_routes_with_env(&mut infos, &config, &dev_env());
        for path in [
            crate::middleware::dev::LIVE_RELOAD_PATH,
            crate::middleware::dev::LIVE_RELOAD_SCRIPT_PATH,
        ] {
            assert_eq!(infos.iter().filter(|i| i.path == path).count(), 1, "{path}");
        }
        let mut quiet = Vec::new();
        append_framework_routes_with_env(&mut quiet, &config, &crate::config::MockEnv::new());
        assert!(
            !quiet
                .iter()
                .any(|i| i.path == crate::middleware::dev::LIVE_RELOAD_PATH)
        );
    }

    #[cfg(feature = "flash")]
    #[test]
    fn append_framework_routes_lists_flash_css() {
        let mut infos = Vec::new();
        append_framework_routes(&mut infos, &AutumnConfig::default());
        assert_eq!(
            infos
                .iter()
                .filter(|i| i.path == crate::flash::FLASH_CSS_PATH)
                .count(),
            1
        );
    }

    #[cfg(feature = "maud")]
    #[test]
    fn append_framework_routes_lists_widgets_css() {
        let mut infos = Vec::new();
        append_framework_routes(&mut infos, &AutumnConfig::default());
        assert_eq!(
            infos
                .iter()
                .filter(|i| i.path == crate::ui::WIDGETS_CSS_PATH)
                .count(),
            1
        );
    }

    /// The widget runtime script comes from `framework_scripts`; it must be
    /// listed once, not once there and once as a separate asset entry.
    #[cfg(feature = "htmx")]
    #[test]
    fn append_framework_routes_lists_widgets_js_once() {
        let mut infos = Vec::new();
        append_framework_routes(&mut infos, &AutumnConfig::default());
        assert_eq!(
            infos
                .iter()
                .filter(|i| i.path == crate::htmx::AUTUMN_WIDGETS_JS_PATH)
                .count(),
            1
        );
    }

    /// A worker mounts the probes and the actuator only (#2520 item 2).
    #[test]
    fn append_probe_and_actuator_routes_lists_only_those() {
        let config = AutumnConfig::default();
        let mut infos = Vec::new();
        append_probe_and_actuator_routes(&mut infos, &config);
        let paths: Vec<&str> = infos.iter().map(|i| i.path.as_str()).collect();
        assert!(paths.contains(&config.health.path.as_str()), "{paths:?}");
        assert!(
            paths.iter().any(|p| p.starts_with(&config.actuator.prefix)),
            "{paths:?}"
        );
        assert!(
            infos.iter().all(|i| !i.path.starts_with("/static/")),
            "no asset or static routes: {paths:?}"
        );
        assert!(!paths.contains(&"/static/{*path}"), "{paths:?}");
    }

    // ── SecurityDump::from_config (declared-vs-runtime honesty) ─────────────

    /// Finding A: when CSP nonce injection is enabled and the CSP is the
    /// framework default, runtime emits the nonce-aware template (not the raw
    /// default), so the dumped CSP must be that template with the stable
    /// `AUTUMN_CSP_NONCE` placeholder — never the raw default.
    #[test]
    fn security_dump_reports_nonce_aware_csp_when_nonce_enabled() {
        let mut config = AutumnConfig::default();
        // Default CSP is left in place; only the nonce flag flips.
        config.security.headers.csp_nonce.enabled = true;

        let dump = SecurityDump::from_config(&config);
        let csp = &dump.headers.content_security_policy;
        assert!(
            csp.contains("'nonce-AUTUMN_CSP_NONCE'"),
            "nonce-enabled default CSP must report the nonce-aware template: {csp}"
        );
        assert_eq!(
            *csp,
            crate::security::headers::resolved_content_security_policy(&config.security.headers),
            "dump must mirror the runtime CSP resolution verbatim"
        );

        let mut plain = AutumnConfig::default();
        plain.security.headers.csp_nonce.enabled = false;
        let plain_dump = SecurityDump::from_config(&plain);
        assert!(
            !plain_dump
                .headers
                .content_security_policy
                .contains("AUTUMN_CSP_NONCE"),
            "nonce-disabled CSP must not carry the placeholder"
        );
    }

    /// Finding B: runtime's `apply_csrf_middleware` exempts every configured
    /// webhook endpoint path, so the dumped `csrf.exempt_paths` must include
    /// them even when they are not duplicated in `security.csrf.exempt_paths`.
    #[test]
    fn security_dump_exempts_configured_webhook_paths() {
        let mut config = AutumnConfig::default();
        config.security.webhooks.endpoints = vec![crate::webhook::WebhookEndpointConfig {
            path: "/webhooks/stripe".to_owned(),
            ..Default::default()
        }];

        let dump = SecurityDump::from_config(&config);
        assert!(
            dump.csrf
                .exempt_paths
                .iter()
                .any(|p| p == "/webhooks/stripe"),
            "configured webhook path must be a CSRF exempt path: {:?}",
            dump.csrf.exempt_paths
        );
        // Determinism: sorted and deduped.
        let mut sorted = dump.csrf.exempt_paths.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(
            dump.csrf.exempt_paths, sorted,
            "exempt_paths must stay sorted and deduped"
        );
    }

    /// Runtime's `apply_csrf_middleware` exempts the framework-owned RFC 8058
    /// one-click unsubscribe endpoint when the app opts in with a base URL, so
    /// the dumped `csrf.exempt_paths` must include `UNSUBSCRIBE_PATH` for that
    /// configuration and a mutating route there must read as CSRF-unenforced.
    #[cfg(feature = "mail")]
    #[test]
    fn security_dump_exempts_mounted_unsubscribe_path() {
        let mut config = AutumnConfig::default();
        config.mail.mount_unsubscribe_endpoint = true;
        config.mail.unsubscribe_base_url = Some("https://example.com".to_owned());
        assert!(
            config.mail.should_mount_unsubscribe_endpoint(),
            "test precondition: unsubscribe endpoint must be mounted"
        );

        let dump = SecurityDump::from_config(&config);
        assert!(
            dump.csrf
                .exempt_paths
                .iter()
                .any(|p| p == crate::mail::UNSUBSCRIBE_PATH),
            "mounted unsubscribe path must be a CSRF exempt path: {:?}",
            dump.csrf.exempt_paths
        );

        let mut plain = AutumnConfig::default();
        plain.mail.mount_unsubscribe_endpoint = false;
        let plain_dump = SecurityDump::from_config(&plain);
        assert!(
            !plain_dump
                .csrf
                .exempt_paths
                .iter()
                .any(|p| p == crate::mail::UNSUBSCRIBE_PATH),
            "unmounted unsubscribe path must not be exempt: {:?}",
            plain_dump.csrf.exempt_paths
        );
    }

    /// The outbox inbox endpoint is listed and CSRF-exempt only when the app
    /// serves it.
    #[cfg(feature = "db")]
    #[test]
    fn outbox_inbox_route_is_listed_and_exempt_when_served() {
        let mut config = AutumnConfig::default();
        config.outbox.enabled = true;
        config.outbox.inbox.enabled = true;
        let mut infos = Vec::new();
        append_framework_routes(&mut infos, &config);
        assert!(
            infos.iter().any(|i| i.method == "POST"
                && i.path == crate::outbox::INBOX_PATH
                && i.classification == RouteClassification::Framework),
            "{infos:?}"
        );
        let dump = SecurityDump::from_config(&config);
        assert!(
            dump.csrf
                .exempt_paths
                .iter()
                .any(|p| p == crate::outbox::INBOX_PATH)
        );

        config.outbox.inbox.enabled = false;
        let mut infos = Vec::new();
        append_framework_routes(&mut infos, &config);
        assert!(!infos.iter().any(|i| i.path == crate::outbox::INBOX_PATH));
        let dump = SecurityDump::from_config(&config);
        assert!(
            !dump
                .csrf
                .exempt_paths
                .iter()
                .any(|p| p == crate::outbox::INBOX_PATH)
        );
    }

    // ── capacity contract: per-route resource shape (#1733) ──────────────

    #[test]
    fn a_route_declaring_a_database_pool_is_db_bound() {
        let mut api_doc = dummy_api_doc();
        api_doc.pools = &["db"];
        let route = make_route_with(Method::GET, "/posts", "index", api_doc);

        let infos = collect_route_infos(&[route], &[RouteSource::User], &[], &[])
            .expect("route listing should collect");

        assert_eq!(
            infos[0].resource_shape,
            crate::capacity::ResourceShape::DbBound
        );
        assert_eq!(infos[0].pools, vec!["db".to_owned()]);
    }

    #[test]
    fn a_route_declaring_only_non_database_pools_is_io_bound() {
        let mut api_doc = dummy_api_doc();
        api_doc.pools = &["mail"];
        let route = make_route_with(Method::POST, "/invite", "invite", api_doc);

        let infos = collect_route_infos(&[route], &[RouteSource::User], &[], &[])
            .expect("route listing should collect");

        assert_eq!(
            infos[0].resource_shape,
            crate::capacity::ResourceShape::IoBound
        );
    }

    #[test]
    fn a_route_proving_no_pool_is_compute_bound() {
        let route = make_route(Method::GET, "/about", "about");

        let infos = collect_route_infos(&[route], &[RouteSource::User], &[], &[])
            .expect("route listing should collect");

        assert_eq!(
            infos[0].resource_shape,
            crate::capacity::ResourceShape::ComputeBound
        );
        assert!(infos[0].pools.is_empty());
    }

    #[test]
    fn a_repository_auto_api_route_is_db_bound_without_a_declared_extractor() {
        // Generated CRUD handlers check out the pool internally, so no extractor shows it.
        let route = make_repo_route(Method::GET, "/api/posts", "list", Some(repo_meta(true)));

        let infos = collect_route_infos(&[route], &[RouteSource::User], &[], &[])
            .expect("route listing should collect");

        assert_eq!(
            infos[0].resource_shape,
            crate::capacity::ResourceShape::DbBound
        );
        assert_eq!(infos[0].pools, vec!["db".to_owned()]);
    }
}
