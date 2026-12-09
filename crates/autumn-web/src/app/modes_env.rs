//! Run-mode switches read from the environment, and the graph and agent-authority surfaces.

#[cfg(feature = "db")]
use std::sync::Arc;

#[cfg(any(feature = "db", feature = "reporting"))]
use crate::config::AutumnConfig;
use crate::route::Route;

#[cfg(feature = "db")]
use super::PoolProviderFactory;
use super::ScopedGroup;
#[cfg(feature = "db")]
use super::ShardProviderFactory;
#[cfg(feature = "db")]
use super::database::{DirectoryListener, DirectoryRouting, resolve_shard_set};

pub fn is_static_build_mode() -> bool {
    std::env::var("AUTUMN_BUILD_STATIC").as_deref() == Ok("1")
}

/// Set to `1` by `autumn build` when the build has another output (an edge
/// capsule), so a static build with no static routes is not an error.
pub const BUILD_STATIC_ALLOW_EMPTY_ENV: &str = "AUTUMN_BUILD_STATIC_ALLOW_EMPTY";

/// Remove `dist/` from an earlier build. An edge-only build renders no pages,
/// so old ones must not ship with it. A missing `dist/` is not an error.
pub(super) fn clear_stale_static_output(dist_dir: &std::path::Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(dist_dir) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// The exit code of a static build that finds no static routes.
pub(super) const fn no_static_routes_exit_code(allow_empty: bool) -> i32 {
    if allow_empty { 0 } else { 1 }
}

/// Stop a managed Postgres child from a synchronous `process::exit` path in a
/// non-server entrypoint (static build, one-off task). Those modes don't run
/// `on_shutdown` before their failure exits, and `process::exit` skips `Drop`,
/// so a managed cluster started by `setup_database` would otherwise be orphaned
/// on the data dir/port.
///
/// These call sites run on a Tokio worker thread; the (blocking, own-runtime)
/// `emergency_stop` would panic if entered there, so run it on a fresh thread
/// with no ambient runtime. No-op unless the `managed-pg` feature is active.
// The body is empty without `managed-pg` (so it can't be `const` with it).
#[allow(clippy::missing_const_for_fn)]
pub(super) fn exit_stop_managed_pg() {
    #[cfg(feature = "managed-pg")]
    {
        let _ = std::thread::spawn(crate::managed_pg::emergency_stop).join();
    }
}

pub fn is_dump_routes_mode() -> bool {
    std::env::var("AUTUMN_DUMP_ROUTES").as_deref() == Ok("1")
}

/// Whether the process should dump the generated `OpenAPI` document and exit.
///
/// Set by `autumn openapi export`. Unlike the routes dump this is checked even
/// when the `openapi` feature is off, so the CLI gets an explicit "no spec here"
/// answer instead of a booted server.
pub fn is_dump_openapi_mode() -> bool {
    std::env::var("AUTUMN_DUMP_OPENAPI").as_deref() == Ok("1")
}

/// Whether the dump should also emit the declared plugin contracts
/// ([`PLUGIN_CONTRACT_MARKER`](crate::plugin_contract::PLUGIN_CONTRACT_MARKER)).
///
/// Set by `autumn plugin-check`, which needs the contracts to report
/// experimental-surface use. The plain `autumn routes` listing does not set it,
/// so its stderr is unchanged.
pub fn is_dump_plugin_contract_mode() -> bool {
    std::env::var("AUTUMN_DUMP_PLUGIN_CONTRACT").as_deref() == Ok("1")
}

/// Whether the dump should also emit the resolved security configuration
/// ([`SECURITY_CONFIG_MARKER`](crate::route_listing::SECURITY_CONFIG_MARKER)).
///
/// Set by `autumn routes audit` (which needs the CSRF / headers config to build
/// the `declared` manifest dimensions) but not by the plain `autumn routes`
/// listing, so that command's stderr stays free of the marker line.
pub fn is_dump_security_mode() -> bool {
    std::env::var("AUTUMN_DUMP_SECURITY").as_deref() == Ok("1")
}

pub fn is_dump_jobs_mode() -> bool {
    std::env::var("AUTUMN_DUMP_JOBS").as_deref() == Ok("1")
}

/// The `(name, mounted path)` of each top-level and scoped route. A static
/// route meta matches its route by this key (#3544).
pub(super) fn static_route_keys(
    routes: &[Route],
    scoped_groups: &[ScopedGroup],
) -> Vec<(String, String)> {
    routes
        .iter()
        .map(|r| (r.name.to_owned(), r.path.to_owned()))
        .chain(scoped_groups.iter().flat_map(|group| {
            group.routes.iter().map(|r| {
                (
                    r.name.to_owned(),
                    crate::router::join_nested_path(&group.prefix, r.path),
                )
            })
        }))
        .collect()
}

/// Drop the static route metas whose route the role mount removed (#3544).
/// Returns their path patterns, so the static layer drops their pages too.
///
/// `before` and `after` are the [`static_route_keys`] before and after the
/// filter. A meta with no route in `before` stays: no group owns it.
pub(super) fn drop_unmounted_static_routes(
    static_metas: &mut Vec<crate::static_gen::StaticRouteMeta>,
    before: &[(String, String)],
    after: &[(String, String)],
) -> Vec<&'static str> {
    let mut dropped = Vec::new();
    static_metas.retain(|meta| {
        let owned = |keys: &[(String, String)]| {
            keys.iter()
                .any(|(name, path)| name == meta.name && path == meta.path)
        };
        let removed = owned(before) && !owned(after);
        if removed {
            dropped.push(meta.path);
        }
        !removed
    });
    dropped
}

/// Log a warning for each route group that no `[roles.<name>]` preset mounts
/// (#3544).
pub(super) fn warn_on_groups_mounted_by_no_preset(
    config: &crate::config::AutumnConfig,
    groups: &std::collections::BTreeSet<String>,
) {
    for group in groups_to_warn_about(config, groups) {
        tracing::warn!(
            group = %group,
            "route group \"{group}\" is mounted by no [roles.<name>] preset; add it to a \
             mount list, or no process serves its routes"
        );
    }
}

/// The groups the boot warns about: none when no preset sets `mount`, else
/// the groups that no preset mounts.
pub(super) fn groups_to_warn_about(
    config: &crate::config::AutumnConfig,
    groups: &std::collections::BTreeSet<String>,
) -> Vec<String> {
    if !config.roles.values().any(|preset| preset.mount.is_some()) {
        return Vec::new();
    }
    let groups: Vec<String> = groups.iter().cloned().collect();
    crate::config::groups_mounted_by_no_preset(&config.roles, &groups)
}

#[cfg(feature = "graph")]
/// The graph census of a role and of its fleet (#3544).
pub struct GraphSurface {
    /// The routes this role serves, framework routes included.
    pub(crate) mounted: Vec<crate::graph::MountedRoute>,
    /// The routes that another declared role serves and this role does not.
    pub(crate) elsewhere: Vec<crate::graph::MountedRoute>,
    /// Raw routers the graph cannot enumerate.
    pub(crate) opaque: usize,
    /// The registered background tasks (#3545).
    pub(crate) background: Vec<crate::graph::manifest::BackgroundTaskEntry>,
}

#[cfg(feature = "graph")]
/// The routes another declared `[roles.<name>]` role mounts and `role` does
/// not (#3544). The graph lists them in `completeness.mounted_elsewhere`, not
/// as drift.
pub(super) fn graph_fleet_routes(
    routes: &[Route],
    scoped_groups: &[ScopedGroup],
    declared_routes: &[crate::route_listing::RouteInfo],
    config: &crate::config::AutumnConfig,
    role: &crate::config::Role,
) -> Vec<crate::graph::MountedRoute> {
    let elsewhere = |group: &str| {
        !role.mounts_group(group)
            && config
                .roles
                .values()
                .any(|preset| preset.mounts_group(group))
    };
    routes
        .iter()
        .filter(|route| elsewhere(route.group_name()))
        .map(|route| graph_route_summary(route, None))
        .chain(scoped_groups.iter().flat_map(|group| {
            group
                .routes
                .iter()
                .filter(|route| elsewhere(route.group_name()))
                .map(move |route| graph_route_summary(route, Some(&group.prefix)))
        }))
        .chain(
            declared_routes
                .iter()
                .filter(|route| route.group.as_deref().is_some_and(elsewhere))
                .map(graph_declared_route_summary),
        )
        .collect()
}

#[cfg(feature = "graph")]
/// The mounted-route table the architecture graph joins against (issue #1747).
///
/// Top-level routes carry their own path; a scoped group's children do not --
/// the group's prefix is applied at mount time -- so each child is summarised
/// with its group prefix.
pub(super) fn graph_mounted_routes(
    routes: &[Route],
    scoped_groups: &[ScopedGroup],
    declared_routes: &[crate::route_listing::RouteInfo],
    config: &crate::config::AutumnConfig,
    #[cfg(feature = "openapi")] openapi: Option<&crate::openapi::OpenApiConfig>,
) -> Vec<crate::graph::MountedRoute> {
    // The framework's own mounts (probes, actuator, htmx assets, docs UI) are
    // served too and must be named in `unmodelled_mounted_routes`. Built with
    // the helper `autumn routes` uses, so the two agree.
    let mut framework: Vec<crate::route_listing::RouteInfo> = Vec::new();
    crate::route_listing::append_framework_routes(&mut framework, config);
    // The router merges the `OpenAPI` routes only when the runtime gate is open.
    #[cfg(feature = "openapi")]
    if let Some(openapi) = openapi.filter(|_| config.openapi_runtime.enabled) {
        crate::route_listing::append_openapi_routes(&mut framework, openapi);
    }

    routes
        .iter()
        .map(|route| graph_route_summary(route, None))
        .chain(scoped_groups.iter().flat_map(|group| {
            group
                .routes
                .iter()
                .map(move |route| graph_route_summary(route, Some(&group.prefix)))
        }))
        .chain(declared_routes.iter().map(graph_declared_route_summary))
        // Framework endpoints are named only; their auth is not a declaration.
        .chain(framework.iter().map(|route| crate::graph::MountedRoute {
            auth_declared: false,
            ..graph_declared_route_summary(route)
        }))
        .collect()
}

#[cfg(feature = "graph")]
/// The census of a process that does not serve HTTP routes (a worker).
///
/// A worker builds `try_build_probe_only_router`: probes and actuator only.
pub(super) fn graph_worker_mounted_routes(
    config: &crate::config::AutumnConfig,
) -> Vec<crate::graph::MountedRoute> {
    let mut framework: Vec<crate::route_listing::RouteInfo> = Vec::new();
    crate::route_listing::append_probe_and_actuator_routes(&mut framework, config);
    // Framework endpoints are named only; their auth is not a declaration.
    framework
        .iter()
        .map(|route| crate::graph::MountedRoute {
            auth_declared: false,
            ..graph_declared_route_summary(route)
        })
        .collect()
}

#[cfg(feature = "graph")]
/// The architecture-graph view of a route declared through
/// `declare_plugin_routes` (issue #1747).
///
/// These are real served endpoints behind an otherwise opaque `nest` mount, and
/// declaring them is what stops `omitted_router_count` counting that nest as
/// unenumerable. Without them here the graph would report *neither* an opaque
/// router nor a mounted route for that surface — a hole that reads as complete
/// coverage. They carry no `#[route]` descriptor in this binary, so they land
/// in `unmodelled_mounted_routes`: named, which is the honest answer, rather
/// than silently absent.
pub(super) fn graph_declared_route_summary(
    route: &crate::route_listing::RouteInfo,
) -> crate::graph::MountedRoute {
    let mut roles = route.roles.clone();
    roles.sort();
    roles.dedup();
    let mut scopes = route.scopes.clone();
    scopes.sort();
    scopes.dedup();
    crate::graph::MountedRoute {
        method: route.method.clone(),
        path: route.path.clone(),
        handler: route.handler.clone(),
        module_path: route.module.clone().unwrap_or_default(),
        auth: crate::graph::RouteAuth {
            secured: route.classification == crate::route_listing::RouteClassification::Gated,
            roles,
            scopes,
            policy: route.policy,
            // `classification` already folds a repository's policy and scope
            // guard into `Gated`, so there is no separate repository scope here.
            repository_scope: false,
            public: route.classification == crate::route_listing::RouteClassification::Public,
        },
        // A `RouteInfo` carries no repository metadata: these are plugin and
        // framework mounts, which no `#[repository]` generated.
        repository_api: None,
        // Only a proven posture is a declaration. An unclassified route has
        // none, so it stays name-only. The caller clears this for framework
        // endpoints.
        auth_declared: matches!(
            route.classification,
            crate::route_listing::RouteClassification::Gated
                | crate::route_listing::RouteClassification::Public
        ),
    }
}

#[cfg(feature = "graph")]
/// The architecture-graph view of one mounted route (issue #1747).
///
/// The *mounted* path, not the declared one: a scoped group's children carry
/// only their child path on the `Route`, and recording `/items` for a route an
/// operator calls at `/api/v1/items` would make a scope rename invisible.
/// `join_nested_path` is the same helper the `OpenAPI` collector and the
/// agent-authority manifest use, so the three cannot disagree about where a
/// route lives.
///
/// The auth posture is read straight off the route's `ApiDoc` rather than
/// derived a second time here: `#[secured]`/`#[authorize]`/`#[public]` already
/// populate it, and a second derivation is a second thing to drift.
pub(super) fn graph_route_summary(
    route: &Route,
    scope_prefix: Option<&str>,
) -> crate::graph::MountedRoute {
    let mut roles: Vec<String> = route
        .api_doc
        .required_roles
        .iter()
        .map(|r| (*r).to_owned())
        .collect();
    roles.sort();
    roles.dedup();
    let mut scopes: Vec<String> = route
        .api_doc
        .required_scopes
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    scopes.sort();
    scopes.dedup();
    crate::graph::MountedRoute {
        method: route.method.to_string(),
        path: scope_prefix.map_or_else(
            || route.path.to_string(),
            |prefix| crate::router::join_nested_path(prefix, route.path),
        ),
        handler: route.name.to_owned(),
        module_path: route.api_doc.module_path.to_owned(),
        // A repository auto-API route registers its guard on the repository, not
        // the generated handler, so `ApiDoc` alone reports it unauthenticated.
        // Read the repository's policy and `scope_check` too, as
        // `route_listing::classify` does for `autumn routes audit`.
        auth: crate::graph::RouteAuth {
            secured: route.api_doc.secured,
            roles,
            scopes,
            policy: route.api_doc.has_policy
                || route
                    .repository
                    .as_ref()
                    .is_some_and(|meta| meta.has_policy),
            repository_scope: route
                .repository
                .as_ref()
                .is_some_and(|meta| meta.scope_check.is_some()),
            public: route.api_doc.public,
        },
        // Declared ownership, straight off the route the `#[repository(api =
        // "...")]` macro generated. Never re-derived from the served path.
        repository_api: route
            .repository
            .as_ref()
            .map(|meta| crate::graph::RepositoryApiOwner {
                api: meta.api_path.to_owned(),
                model: meta.resource_type_name.to_owned(),
            }),
        auth_declared: false,
    }
}

/// The whole-API hatches the agent-authority manifest reads.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct AgentExposure {
    /// `expose_all_as_mcp()` was called.
    pub(super) mcp_expose_all: bool,
    /// `expose_all_as_webmcp()` was called.
    pub(super) webmcp_expose_all: bool,
}

/// The slice of a [`Route`] the agent-authority manifest needs (#1691).
///
/// Built here rather than in `agent_authority::manifest` so that module needs
/// no dependency on the router, and unconditionally rather than behind the
/// `openapi` feature: which handlers an agent can reach is not an
/// documentation concern.
///
/// `expose_all` is the app's whole-API MCP hatch. It has to be threaded in:
/// deriving tool-ness from `#[api_doc(mcp)]` alone made every route
/// `expose_all_as_mcp()` swept up invisible to this document — in neither
/// `actions` nor `ungoverned_tools` — while the document's own `excluded`
/// section claimed they surfaced there (#1691 P2-6). The same call also
/// applies the JSON-out eligibility gate, so an HTML route someone tagged
/// `#[api_doc(mcp)]` is no longer reported as a tool it will never become.
pub(super) fn agent_authority_route_summary(
    route: &Route,
    scope_prefix: Option<&str>,
    exposure: AgentExposure,
) -> crate::agent_authority::manifest::RouteSummary {
    let method = route.method.to_string();
    // The path an agent calls, joined as the OpenAPI collector joins it.
    let path = scope_prefix.map_or_else(
        || route.path.to_string(),
        |prefix| crate::router::join_nested_path(prefix, route.path),
    );
    let input = crate::agent_authority::manifest::McpExposureInput {
        method: &method,
        hidden: route.api_doc.hidden,
        mcp_tool: route.api_doc.mcp_tool,
        mcp_exclude: route.api_doc.mcp_exclude,
        mcp_stream: route.api_doc.mcp_stream,
        has_response_schema: route.api_doc.response.is_some(),
        success_status: route.api_doc.success_status,
        expose_all: exposure.mcp_expose_all,
    };
    let exposed_by = crate::agent_authority::manifest::mcp_exposure(&input);
    let webmcp_exposed_by = crate::agent_authority::manifest::webmcp_exposure(
        &input,
        crate::agent_authority::manifest::WebMcpFlags {
            tool: route.api_doc.webmcp_tool,
            exclude: route.api_doc.webmcp_exclude,
            expose_all: exposure.webmcp_expose_all,
        },
    );
    crate::agent_authority::manifest::RouteSummary {
        method,
        path,
        handler: route.name,
        // The name an MCP client actually calls: `#[api_doc(operation_id =
        // "...")]` renames the tool without renaming the handler.
        operation_id: route.api_doc.operation_id,
        module_path: route.api_doc.module_path,
        mcp_tool: exposed_by.is_some(),
        exposed_by,
        duplicate_operation_id: false,
        webmcp_tool: webmcp_exposed_by.is_some(),
        webmcp_exposed_by,
        // Filled by the route macro from the handler's `#[agent_operable]`
        // marker, in either attribute order.
        agent_authority: route.api_doc.agent_authority,
    }
}

pub fn is_list_one_off_tasks_mode() -> bool {
    std::env::var("AUTUMN_LIST_TASKS").as_deref() == Ok("1")
}

/// Whether `AUTUMN_MIGRATE=1` requests the migrate-only one-shot: apply pending
/// embedded migrations and exit without starting the HTTP server. Set by
/// `autumn deploy`'s redeploy cutover (issue #1607) so migrations land before
/// traffic is flipped to the new release.
pub fn is_migrate_only_mode() -> bool {
    std::env::var("AUTUMN_MIGRATE").as_deref() == Ok("1")
}

#[cfg(feature = "data-retention")]
/// The `autumn db retention` one-shot mode requested by
/// `AUTUMN_DB_RETENTION`, if any (issue #1605).
///
/// `report` counts what is eligible and deletes nothing; `purge` enforces the
/// policy immediately. Any other value is rejected loudly rather than
/// defaulting to either — guessing wrong in one direction deletes data the
/// operator did not ask to delete.
pub fn framework_retention_mode_from_env() -> Option<FrameworkRetentionMode> {
    let raw = std::env::var(FRAMEWORK_RETENTION_ENV).ok()?;
    match raw.trim() {
        "" => None,
        "report" => Some(FrameworkRetentionMode::Report),
        "purge" => Some(FrameworkRetentionMode::Purge),
        other => {
            // Warn and boot normally: this var is read on every start, so a
            // stray value must not take a production app down. (An unknown
            // `AUTUMN_ROLE` does stop the boot (#3541): it would run the wrong work.)
            eprintln!(
                "Warning: {FRAMEWORK_RETENTION_ENV}={other:?} is not valid (expected \"report\" \
                 or \"purge\"), ignoring"
            );
            None
        }
    }
}

#[cfg(feature = "gdpr")]
/// The `autumn data capsule` one-shot mode (issue #1811).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataCapsuleMode {
    /// Write a capsule for one subject.
    Export,
    /// Verify, then import a capsule.
    Import,
    /// Verify a capsule only.
    Verify,
}

#[cfg(feature = "gdpr")]
impl DataCapsuleMode {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Export => "export",
            Self::Import => "import",
            Self::Verify => "verify",
        }
    }
}

#[cfg(feature = "gdpr")]
/// The env var `autumn data capsule` sets to select the one-shot mode.
pub const DATA_CAPSULE_ENV: &str = "AUTUMN_DATA_CAPSULE";
#[cfg(feature = "gdpr")]
/// The subject id of `autumn data capsule export`.
pub const DATA_CAPSULE_SUBJECT_ENV: &str = "AUTUMN_DATA_CAPSULE_SUBJECT";
#[cfg(feature = "gdpr")]
/// The capsule directory of `autumn data capsule`.
pub const DATA_CAPSULE_PATH_ENV: &str = "AUTUMN_DATA_CAPSULE_PATH";
#[cfg(feature = "gdpr")]
/// Line prefix of the JSON report, matched by `crates/autumn-cli/src/data_capsule.rs`.
pub const DATA_CAPSULE_JSON_PREFIX: &str = "AUTUMN_DATA_CAPSULE_REPORT=";

#[cfg(feature = "gdpr")]
/// The `autumn data capsule` mode requested by `AUTUMN_DATA_CAPSULE`, if any.
///
/// An unknown value gives a warning and a normal boot, the same as
/// `AUTUMN_DB_RETENTION`: a stray value must not stop a server.
pub fn data_capsule_mode_from_env() -> Option<DataCapsuleMode> {
    parse_data_capsule_mode(&std::env::var(DATA_CAPSULE_ENV).ok()?)
}

#[cfg(feature = "gdpr")]
pub(super) fn parse_data_capsule_mode(raw: &str) -> Option<DataCapsuleMode> {
    match raw.trim() {
        "" => None,
        "export" => Some(DataCapsuleMode::Export),
        "import" => Some(DataCapsuleMode::Import),
        "verify" => Some(DataCapsuleMode::Verify),
        other => {
            eprintln!(
                "Warning: {DATA_CAPSULE_ENV}={other:?} is not valid (expected \"export\", \
                 \"import\" or \"verify\"), ignoring"
            );
            None
        }
    }
}

#[cfg(feature = "gdpr")]
/// The JSON report line of `autumn data capsule`.
pub(super) fn data_capsule_report_line(
    mode: DataCapsuleMode,
    result: &Result<serde_json::Value, crate::gdpr::portability::DataCapsuleError>,
) -> String {
    let body = match result {
        Ok(report) => serde_json::json!({"ok": true, "mode": mode.as_str(), "report": report}),
        Err(error) => {
            serde_json::json!({"ok": false, "mode": mode.as_str(), "error": error.to_string()})
        }
    };
    format!("{DATA_CAPSULE_JSON_PREFIX}{body}")
}

#[cfg(feature = "gdpr")]
/// Print the report line and exit: `0` on success, else `1`.
pub(super) fn emit_data_capsule_report(
    mode: DataCapsuleMode,
    result: &Result<serde_json::Value, crate::gdpr::portability::DataCapsuleError>,
) -> ! {
    println!("{}", data_capsule_report_line(mode, result));
    if let Err(error) = result {
        eprintln!("autumn data capsule {}: {error}", mode.as_str());
    }
    std::process::exit(i32::from(result.is_err()));
}

#[cfg(feature = "gdpr")]
/// The database state that verify gives to the state initializers.
///
/// Verify runs no migration. It builds the pools as export and import do,
/// with the app's `with_pool_provider` and `with_shard_provider` when it has
/// them, so an initializer sees the same `pool()` and `shards()`, for example
/// to build its own `CapsuleService`. The built-in pools are lazy: they
/// connect, and a `SQLite` pool creates its file, only at the first checkout,
/// which verify never makes. A provider that fails gives no state: verify then
/// falls back to the signer of the configuration.
#[cfg(feature = "db")]
pub(super) async fn verify_database_parts(
    config: &AutumnConfig,
    pool_provider: Option<PoolProviderFactory>,
    shard_provider: Option<ShardProviderFactory>,
    shard_router: Option<Arc<dyn crate::sharding::ShardRouter>>,
    directory_shard_router: bool,
) -> (
    Option<crate::db::DatabaseTopology>,
    Option<crate::sharding::ShardSet>,
) {
    let topology = match pool_provider {
        Some(factory) => factory(config.database.clone()).await,
        None => crate::db::create_topology(&config.database),
    }
    .ok()
    .flatten();
    let directory_routing =
        DirectoryRouting::resolve(shard_router.as_ref(), directory_shard_router, config);
    // No invalidation listener: verify opens no connection of its own.
    let shards = resolve_shard_set(
        config,
        shard_router,
        shard_provider,
        directory_routing,
        DirectoryListener::Skip,
        topology.as_ref(),
    )
    .await
    .ok()
    .flatten();
    (topology, shards)
}

#[cfg(feature = "data-retention")]
/// The env var `autumn db retention` sets to select the one-shot mode.
pub const FRAMEWORK_RETENTION_ENV: &str = "AUTUMN_DB_RETENTION";

#[cfg(feature = "data-retention")]
/// Why an on-demand purge must stop, if it must. `force_env` is the value of
/// [`FRAMEWORK_RETENTION_FORCE_ENV`]. Report mode is never refused.
pub(super) fn framework_purge_refusal(
    mode: FrameworkRetentionMode,
    profile: Option<&str>,
    force_env: Option<&str>,
) -> Option<String> {
    if mode != FrameworkRetentionMode::Purge {
        return None;
    }
    crate::data_retention::purge_refusal(profile, force_env == Some("1"))
}

#[cfg(feature = "data-retention")]
/// Set to `1` by `autumn db retention --force`.
pub const FRAMEWORK_RETENTION_FORCE_ENV: &str = "AUTUMN_DB_RETENTION_FORCE";

#[cfg(feature = "data-retention")]
/// The env var `autumn db retention --dataset <key>` sets to narrow the run.
pub const FRAMEWORK_RETENTION_DATASET_ENV: &str = "AUTUMN_DB_RETENTION_DATASET";

#[cfg(feature = "data-retention")]
/// Line prefix framing the framework retention report on stdout, matched
/// verbatim by `crates/autumn-cli/src/db/retention.rs`.
pub const FRAMEWORK_RETENTION_JSON_PREFIX: &str = "AUTUMN_DB_RETENTION_REPORT=";

#[cfg(feature = "data-retention")]
/// What `autumn db retention` asked the app to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameworkRetentionMode {
    /// Count what is eligible; delete nothing.
    Report,
    /// Enforce the policy now.
    Purge,
}

#[cfg(feature = "data-retention")]
/// The `--dataset` filter, if one was passed. Blank is treated as absent so a
/// wrapping script exporting an empty value cannot turn into a not-found
/// error.
pub fn framework_retention_dataset_from_env() -> Option<String> {
    std::env::var(FRAMEWORK_RETENTION_DATASET_ENV)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// Whether `AUTUMN_RETENTION_DRY_RUN=1` requests the retention dry-run
/// one-shot: count (never delete) what every declared `retention(...)`
/// policy would sweep and exit. Set by `autumn retention --dry-run`
/// (issue #1342).
pub fn is_retention_dry_run_mode() -> bool {
    std::env::var("AUTUMN_RETENTION_DRY_RUN").as_deref() == Ok("1")
}

/// Line prefix framing the retention dry-run's machine-readable JSON report
/// on stdout, matched verbatim by `crates/autumn-cli/src/retention.rs`.
///
/// Regression (#1342 review round 14): the dry-run one-shot's stdout is not
/// otherwise guaranteed to contain nothing but the JSON report — the default
/// `dev` profile initializes a stdout-backed tracing formatter, and Diesel's
/// `MigrationHarness` writes pending-migration progress directly to stdout
/// (`HarnessWithOutput::write_to_stdout`), both of which run before the
/// report line prints whenever anything is pending. Parsing the *entire*
/// captured stdout as one JSON blob (the original approach) then fails on
/// any of that incidental output. Framing the report as the one line
/// starting with this prefix lets the CLI find it regardless of what else
/// landed on stdout, without having to redirect every one-shot's logging or
/// Diesel's hardcoded migration-progress writer — both shared with other
/// boot paths (e.g. `autumn migrate`) that want stdout output.
pub(super) const RETENTION_DRY_RUN_JSON_PREFIX: &str = "AUTUMN_RETENTION_DRY_RUN_REPORT=";

/// `AUTUMN_RETENTION_MODEL=<name>` narrows the dry-run report to one model's
/// policy. Set by `autumn retention --dry-run --model <name>`.
#[cfg(feature = "db")]
pub(super) fn retention_dry_run_model_filter_from_env() -> Option<String> {
    std::env::var("AUTUMN_RETENTION_MODEL")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// Combines `descriptors`' generated task names with `tasks` (hand-declared
/// via `tasks![...]`) and checks the merged set for a collision — the same
/// merge-then-validate step real boot performs (`tasks.extend(...)` followed
/// by `validate_unique_scheduled_task_names`, in `AppBuilder::build`) before
/// ever spawning a scheduler loop.
///
/// A free function (rather than inlined into `run_retention_dry_run_mode`)
/// so the collision case is unit-testable against synthetic descriptors and
/// tasks without booting an `AppBuilder` or touching the process-global
/// `inventory` registry (#1342 review round 18).
#[cfg(feature = "db")]
pub(super) fn merge_and_validate_task_names(
    descriptors: &[&crate::retention::RetentionSweepDescriptor],
    tasks: Vec<crate::task::TaskInfo>,
) -> Result<(), String> {
    let mut merged: Vec<crate::task::TaskInfo> = descriptors
        .iter()
        .map(|descriptor| (descriptor.task_info)())
        .collect();
    merged.extend(tasks);
    crate::task::validate_unique_scheduled_task_names(&merged)
}

/// Whether `AUTUMN_REPLAY_CAPSULE=<path>` requests the capsule-replay one-shot:
/// rebuild the app offline, replay the recorded request, print the verdict and
/// exit without starting the HTTP server. Set by `autumn replay` (issue #1598).
pub fn is_replay_mode() -> bool {
    replay_capsule_from_env().is_some()
}

/// The capsule path `AUTUMN_REPLAY_CAPSULE` names, if it names one.
pub(super) fn replay_capsule_from_env() -> Option<String> {
    std::env::var("AUTUMN_REPLAY_CAPSULE")
        .ok()
        .as_deref()
        .and_then(normalize_replay_capsule)
}

/// Trim a raw `AUTUMN_REPLAY_CAPSULE` value; a blank one selects no mode.
pub(super) fn normalize_replay_capsule(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Force the configuration knobs a replay must not honour (F15).
///
/// A capsule is replayed on a laptop or in CI, where the recording app's Redis,
/// object storage and mail transport are not reachable — and where reaching
/// them would be a side effect of *diagnosing* a failure, not part of it. Every
/// other setting stays the application's own, because status codes, CSRF,
/// locale routing and error rendering all depend on them.
#[cfg(feature = "reporting")]
pub(super) fn force_offline_replay_config(config: &mut AutumnConfig) {
    // Capturing the replay would write a capsule of a capsule, and arming
    // capture would point the connection-checkout marker at the stub pool.
    config.failure_capture.enabled = false;
    // Sessions in process memory: no Redis is dialled, and the
    // memory-in-production warning is noise for a one-shot replay.
    config.session.backend = crate::session::SessionBackend::Memory;
    config.session.allow_memory_in_production = true;
    // The Redis channels backend connects to the live fan-out as soon as the
    // state is built.
    config.channels.backend = crate::config::ChannelBackend::InProcess;
    // The request path writes to these stores (rate-limit buckets, idempotency
    // keys, submit tokens, webhook replay keys). Against the live Redis a replay
    // would change production state, and an unreachable one would produce a 429
    // or 503 the recorded run never saw.
    config.security.rate_limit.backend = crate::security::config::RateLimitBackend::Memory;
    config.idempotency.backend = crate::config::IdempotencyBackend::Memory;
    config.idempotency.allow_memory_in_production = true;
    // Submit tokens inherit the idempotency backend when unset, so the
    // in-memory store is pinned explicitly rather than left to that inheritance.
    config.security.submit_token.backend = Some(crate::config::IdempotencyBackend::Memory);
    config.security.webhooks.replay.backend = crate::webhook::WebhookReplayBackend::Memory;
    config.security.webhooks.replay.allow_memory_in_production = true;
    // A `#[cached]` handler would otherwise read — and populate — the
    // application's shared cache.
    config.cache.backend = crate::config::CacheBackend::Memory;
    // An enqueued job would otherwise land on the real queue for a live worker.
    // Replay starts no job runtime, so this local queue is never drained.
    "local".clone_into(&mut config.jobs.backend);
    // The timeout layer runs on real timers, so a debugger breakpoint would cancel
    // the handler and report a false mismatch. A per-route `#[timeout(...)]` is in
    // the route table and still applies.
    config.server.timeouts.request_timeout_ms = None;
    // A shadow mirror has its own client and is not a handler effect.
    config.shadow.enabled = false;
}

/// The database topology a replay runs against: an in-process pool answering
/// from the capsule's recorded wire traffic, or none when the capsule recorded
/// no database work at all.
#[cfg(all(feature = "reporting", feature = "db", not(feature = "sqlite")))]
pub(super) fn replay_database_topology(
    capsule: &crate::capsule::Capsule,
    divergences: &std::sync::Arc<crate::capsule::DivergenceLog>,
    capsule_path: &std::path::Path,
) -> Option<crate::db::DatabaseTopology> {
    // "No queries" is not "no database": code that checks `state.pool()` or
    // replica availability must see the pool the recorded app had, or it takes a
    // branch it never took. A capsule without `db_roles` falls back to the tape alone.
    if capsule.db.is_none() && capsule.db_roles.is_empty() {
        return None;
    }
    let pool = crate::capsule::pool_from_capsule(capsule, std::sync::Arc::clone(divergences))
        .unwrap_or_else(|error| {
            std::process::exit(crate::capsule::print_refusal(
                &format!("the capsule's database tape could not be served: {error}"),
                capsule_path,
            ))
        });
    // Replica-recorded tapes get their own stub pool, so a write-then-read
    // request claims each tape from the role it was recorded on.
    let replica =
        crate::capsule::replica_pool_from_capsule(capsule, std::sync::Arc::clone(divergences))
            .unwrap_or_else(|error| {
                std::process::exit(crate::capsule::print_refusal(
                    &format!("the capsule's replica tape could not be served: {error}"),
                    capsule_path,
                ))
            });
    Some(crate::db::DatabaseTopology::from_pools(pool, replica))
}

/// `SQLite` builds have no wire capture and no wire replay (F18), so a capsule
/// carrying a database tape — which is `PostgreSQL` protocol traffic — cannot be
/// replayed by this binary.
#[cfg(all(feature = "reporting", feature = "db", feature = "sqlite"))]
pub(super) fn replay_database_topology(
    capsule: &crate::capsule::Capsule,
    _divergences: &std::sync::Arc<crate::capsule::DivergenceLog>,
    capsule_path: &std::path::Path,
) -> Option<crate::db::DatabaseTopology> {
    if capsule.db.is_some() {
        std::process::exit(crate::capsule::print_refusal(
            "the capsule carries a PostgreSQL database tape, but this binary was built with the \
             `sqlite` backend, which has neither wire capture nor wire replay. Replay it with a \
             PostgreSQL build of the application.",
            capsule_path,
        ));
    }
    None
}

pub(super) fn one_off_task_name_from_env() -> Option<String> {
    std::env::var("AUTUMN_RUN_TASK")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

pub(super) fn one_off_task_args_from_env() -> Result<Vec<String>, String> {
    match std::env::var("AUTUMN_TASK_ARGS_JSON") {
        Ok(raw) if !raw.trim().is_empty() => serde_json::from_str(&raw)
            .map_err(|error| format!("AUTUMN_TASK_ARGS_JSON must be a JSON string array: {error}")),
        _ => Ok(Vec::new()),
    }
}

pub(super) fn print_available_one_off_tasks(tasks: &[crate::task::OneOffTaskInfo]) {
    let listing = crate::task::list_one_off_tasks(tasks);
    if listing.is_empty() {
        eprintln!("No one-off tasks are registered. Add .one_off_tasks(one_off_tasks![...]).");
        return;
    }

    eprintln!("Available tasks:");
    for task in listing {
        if task.description.is_empty() {
            eprintln!("  {}", task.name);
        } else {
            eprintln!("  {:<24} {}", task.name, task.description);
        }
    }
}

/// Append `retention_tasks` to `tasks`, and record each name in
/// `retention_task_names` for [`scheduled_tasks_for_capabilities`].
#[cfg_attr(not(any(feature = "db", feature = "data-retention")), allow(dead_code))]
pub(super) fn append_retention_tasks(
    tasks: &mut Vec<crate::task::TaskInfo>,
    retention_task_names: &mut Vec<String>,
    retention_tasks: Vec<crate::task::TaskInfo>,
) {
    retention_task_names.extend(retention_tasks.iter().map(|task| task.name.clone()));
    tasks.extend(retention_tasks);
}
