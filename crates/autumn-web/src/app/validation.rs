//! Startup validation of exports, repository APIs and policies.

use crate::config::AutumnConfig;
use crate::route::Route;

#[cfg(feature = "openapi")]
use crate::state::AppState;

#[cfg(feature = "openapi")]
use super::ApiVersion;
use super::ScopedGroup;
use super::database::{collect_unguarded_repository_writes, format_unguarded_repository_listing};

/// Fold `.mount_unsubscribe_endpoint()` into the loaded config.
///
/// The builder flag lives outside the config, so a config that leaves the
/// endpoint disabled still mounts it when the app asked for it. That mount
/// claims `/_autumn/unsubscribe`, which the `OpenAPI` and MCP collision checks
/// must see — an export that ran them against the unmodified config approved a
/// mount that startup rejects.
///
/// Shared because it was already copied at two `run_*` sites before the export
/// became the third.
#[cfg(feature = "mail")]
pub(super) const fn apply_mail_builder_overrides(
    config: &mut AutumnConfig,
    mount_unsubscribe_endpoint: bool,
) {
    if mount_unsubscribe_endpoint {
        config.mail.mount_unsubscribe_endpoint = true;
    }
}

/// Run the serving path's whole preflight for a no-boot export.
///
/// Split out of `run_dump_openapi_mode` for length once it reached nine checks.
/// Every one of them calls the router's (or `run()`'s) own function rather than
/// re-deriving its rule: a second copy would drift, and a preflight that
/// disagreed with the router about what it rejects — in EITHER direction — would
/// be worse than none.
///
/// `mcp_mount_path` is `None` when MCP is not configured, and unused when the
/// `mcp` feature is off.
/// Everything [`export_preflight`] needs, borrowed from the builder.
///
/// A context struct rather than nine parameters, following `RouterContext` —
/// which exists for the same reason on the serving side.
#[cfg(feature = "openapi")]
pub(super) struct ExportPreflight<'a> {
    pub(super) routes: &'a [Route],
    pub(super) scoped_groups: &'a [ScopedGroup],
    pub(super) api_versions: &'a [ApiVersion],
    pub(super) openapi_config: &'a crate::openapi::OpenApiConfig,
    pub(super) merge_routers: &'a [axum::Router<AppState>],
    pub(super) nest_routers: &'a [(String, axum::Router<AppState>)],
    pub(super) declared_routes: &'a [crate::route_listing::RouteInfo],
    pub(super) config: &'a AutumnConfig,
    /// `None` when MCP is not configured; unused when the `mcp` feature is off.
    pub(super) mcp_mount_path: Option<&'a str>,
}

#[cfg(feature = "openapi")]
pub(super) fn export_preflight(ctx: &ExportPreflight<'_>) -> Result<(), String> {
    let &ExportPreflight {
        routes,
        scoped_groups,
        api_versions,
        openapi_config,
        merge_routers,
        nest_routers,
        declared_routes,
        config,
        mcp_mount_path,
    } = ctx;

    // The pre-router checks (no routes, an unguarded repository API) run in the caller, as in
    // `run()`.

    // The checks below describe the application router, which a non-HTTP role never builds, so
    // they would reject a deployment that starts fine. The document is still exported.
    if config.resolve_role().is_ok_and(|role| !role.serves_http()) {
        return Ok(());
    }

    // What the router sees for OpenAPI, shared by every mount-sensitive check below.
    let mounted_openapi = config.openapi_runtime.enabled.then_some(openapi_config);

    let registered_versions: std::collections::HashSet<&str> =
        api_versions.iter().map(|av| av.version.as_str()).collect();
    let preflight = crate::router::reject_unregistered_api_versions(
        routes,
        scoped_groups,
        &registered_versions,
    )
    .and_then(|()| {
        crate::router::reject_duplicate_user_routes(
            routes,
            scoped_groups,
            merge_routers,
            nest_routers,
            declared_routes,
            config,
        )
    })
    .and_then(|()| {
        // When the `[openapi]` gate is off the endpoint is not mounted, so an app route may
        // own `/openapi.json`. The gate governs serving; the document is still exported.
        mounted_openapi.map_or(Ok(()), crate::router::validate_openapi_mount_paths)
    })
    .and_then(|()| {
        crate::router::reject_openapi_path_collisions(
            mounted_openapi,
            routes,
            scoped_groups,
            merge_routers,
            nest_routers,
            config,
        )
    })
    .and_then(|()| {
        // The plugin-route half of the router's mount check, with the same values `run()` passes.
        crate::router::reject_declared_routes_on_context_mounts(
            declared_routes,
            mounted_openapi,
            mcp_mount_path,
        )
    });

    // `build_router_pre_state` rejects a malformed or colliding MCP path at startup, so the
    // export must too, through the router's own functions.
    #[cfg(feature = "mcp")]
    let preflight = preflight.and_then(|()| {
        let Some(path) = mcp_mount_path else {
            return Ok(());
        };
        crate::router::validate_mcp_mount_path(path).and_then(|()| {
            // The gated value: an unmounted OpenAPI endpoint claims no paths.
            crate::router::reject_mcp_path_collisions(
                path,
                routes,
                scoped_groups,
                config,
                mounted_openapi,
                merge_routers,
                nest_routers,
            )
        })
    });

    preflight.map_err(|error| error.to_string())
}

/// Append every framework-owned scheduled task to the declared list.
///
/// Two sources, both of which `run()` merges before validating names: the
/// `#[repository(..., retention(...))]` sweeps collected from `inventory`, and
/// the config-driven `[retention]` sweep. A no-boot export that validated only
/// the DECLARED list would miss the collision this check most often catches —
/// between a hand-declared `#[scheduled]` fn and one of these generated names.
///
/// `run()` performs these same two merges inline, at two different points in its
/// prologue — the repository sweeps before the config load, the framework one
/// after — so it cannot call this without a reordering. What is shared is the
/// RULE: each merge here is a single call to the same
/// `collect_retention_tasks` / `framework_retention_task` the serving path
/// calls, so only the sequencing is restated, not the logic.
#[cfg(feature = "openapi")]
pub(super) fn merge_framework_scheduled_tasks(
    mut tasks: Vec<crate::task::TaskInfo>,
    config: &AutumnConfig,
) -> Vec<crate::task::TaskInfo> {
    #[cfg(feature = "db")]
    tasks.extend(crate::retention::collect_retention_tasks());
    #[cfg(feature = "data-retention")]
    tasks.extend(crate::data_retention::framework_retention_tasks(
        &config.retention,
    ));
    tasks
}

/// Every CONFIG-only precondition the serving path enforces before it boots.
///
/// Sibling of [`validate_pre_router_preconditions`], which covers the
/// route-shaped ones. Both are things `run()` does that
/// `build_router_pre_state` does not, so an export that mirrored the router
/// faithfully still approved a spec for an app that refuses to start (issue
/// #802):
///
/// * a `role` that names no built-in role and no `[roles.<name>]` preset;
/// * a `web`/`worker` process role on a non-durable jobs backend — the web
///   replica would enqueue into an in-memory queue no worker can drain;
/// * a `web`/`worker` process role on the `sqlite` jobs backend with an
///   in-memory database, which no other process can open;
/// * a duplicate `#[scheduled]` task name, which spawns two loops competing for
///   one coordination lock.
///
/// A named role is checked on its base.
///
/// `tasks` must ALREADY be the fully merged list — hand-declared entries plus
/// the `#[repository(..., retention(...))]` sweeps plus the framework's
/// `[retention]` sweep — because that is the list whose names actually collide.
/// Merging here instead double-counts against the caller's own merge: `run()`
/// pushes the framework sweep before reaching this, so synthesising it again
/// reported its fixed `autumn-retention-sweep` name as a duplicate and refused
/// to start every app with a `[retention]` window. Build the list once, with
/// [`merge_framework_scheduled_tasks`].
///
/// Returns the message to report; the caller decides how to fail, because the
/// serving path also has a database pool to stop on the way out and the export
/// has none.
pub(super) fn validate_config_preconditions(
    config: &AutumnConfig,
    tasks: &[crate::task::TaskInfo],
) -> Result<(), String> {
    let role = config
        .resolve_role()
        .map_err(|err| format!("role: {err}"))?;
    // The checks read the base of a named role (#3543). A `combined` preset
    // that runs no job workers counts as `web`: it enqueues and does not drain.
    let base = role.guard_base();
    let role_label = if role.is_preset() {
        format!("{} (base {})", role.name(), role.base().as_str())
    } else {
        role.name().to_owned()
    };
    if crate::config::split_role_requires_durable_backend(base, &config.jobs.backend) {
        return Err(format!(
            "process role '{role_label}' requires a durable jobs backend: backend '{backend}' is \
             not a recognized durable backend and falls through to the in-process 'local' \
             runtime, which cannot be shared across a split web/worker topology. Set \
             jobs.backend = \"postgres\" or \"redis\", or run the combined role.",
            backend = config.jobs.backend,
        ));
    }

    // A split role shares the sqlite queue only through a file: an in-memory database is private
    // to each process (#1907).
    if crate::config::split_role_requires_file_backed_sqlite(
        base,
        &config.jobs.backend,
        config.database.effective_primary_url(),
    ) {
        return Err(format!(
            "process role '{role_label}' with jobs.backend = \"sqlite\" requires a FILE-backed \
             database: an in-memory SQLite target is private to each process, so the web \
             replica would enqueue into a queue no worker process can see. Point database.url \
             at a sqlite:// file, or run the combined role."
        ));
    }

    crate::task::validate_unique_task_names(tasks.iter().map(|task| task.name.as_str()))?;

    Ok(())
}

/// Every route/config precondition the serving path enforces BEFORE it hands
/// off to [`crate::router::build::build_router_pre_state`].
///
/// That function's own six rules are already shared with the no-boot dump modes
/// (issue #802). These are the ones `run()` performed itself, inline and in two
/// separate places, so the export preflight did not have them: an app with a
/// mutating `#[repository(api = ...)]` carrying no paired `policy` could not
/// start yet exported a document `--check` would approve. Collecting them here means a rule added to the serving path is in
/// the exporter by construction rather than by remembering — which is what the
/// one-at-a-time additions of the last three rounds kept failing to be.
///
/// `validate_repository_api_policies` exits the process itself when it is
/// fatal, exactly as it does at startup, so an export refuses on the same
/// condition a boot would.
pub(super) fn validate_pre_router_preconditions(
    routes: &[Route],
    scoped_groups: &[ScopedGroup],
    config: &AutumnConfig,
) {
    // No route count is checked. An app may register no `.routes()` handlers on
    // purpose: a worker, a scheduler, or a plugin that mounts its services with
    // `.merge()`/`.nest()` (gRPC). It still serves the framework endpoints.
    validate_repository_api_policies(routes, scoped_groups, config);
}

pub(super) fn validate_repository_api_policies(
    routes: &[Route],
    scoped_groups: &[ScopedGroup],
    config: &AutumnConfig,
) {
    let profile = config.profile.as_deref().unwrap_or("default");
    let strict =
        is_production_profile(profile) && !config.security.allow_unauthorized_repository_api;

    let offenders = collect_unguarded_repository_writes(routes, scoped_groups);
    if offenders.is_empty() {
        return;
    }

    let listing = format_unguarded_repository_listing(&offenders);

    if strict {
        tracing::error!(
            "refusing to start: the following #[repository(api = ...)] mutating endpoints have no paired `policy = ...` argument:\n{listing}\n\
             Add `policy = SomePolicy` to each, or set `[security] allow_unauthorized_repository_api = true` to opt out explicitly."
        );
        std::process::exit(1);
    }
    tracing::warn!(
        "the following #[repository(api = ...)] mutating endpoints have no paired `policy = ...` argument; \
         auto-generated POST/PUT/PATCH/DELETE handlers will accept writes from any authenticated user:\n{listing}\n\
         This will become a startup-time error in `prod` profile builds."
    );
}

/// Refuse to start when a `#[repository(policy = X)]`-annotated
/// route exists but the corresponding `.policy::<R, _>(X)`
/// registration was never actually applied to the live
/// [`PolicyRegistry`](crate::authorization::PolicyRegistry).
///
/// `validate_repository_api_policies` runs *before* the registry is
/// populated and only checks the macro-set `has_policy` flag. This
/// runs *after* registrations are applied and walks the same routes,
/// invoking the macro-emitted `policy_check` probe to confirm the
/// policy is really there. Without this, forgetting the
/// `.policy::<R, _>(...)` builder call would compile, boot, and
/// then 500 on every protected request.
/// `(resource_type_name, api_path)` pair identifying a repository
/// route that's missing its required runtime registration.
pub(super) type MissingRepositoryRegistration = (String, String);

/// Pure offender-collection logic for
/// [`validate_repository_policies_registered`].
///
/// Walks the same routes + scoped groups and invokes the macro-
/// emitted `policy_check` / `scope_check` probes against the live
/// registry, returning `(missing_policies, missing_scopes)` deduped
/// per `(type, path)` pair. Pure so the listing logic can be unit-
/// tested without going through the actual `tracing::error!` +
/// `std::process::exit(1)` strict path.
pub(super) fn collect_unregistered_repository_handlers(
    routes: &[Route],
    scoped_groups: &[ScopedGroup],
    registry: &crate::authorization::PolicyRegistry,
) -> (
    Vec<MissingRepositoryRegistration>,
    Vec<MissingRepositoryRegistration>,
) {
    let mut missing_policies: Vec<(String, String)> = Vec::new();
    let mut missing_scopes: Vec<(String, String)> = Vec::new();
    let mut seen_policies: std::collections::HashSet<(&'static str, &'static str)> =
        std::collections::HashSet::new();
    let mut seen_scopes: std::collections::HashSet<(&'static str, &'static str)> =
        std::collections::HashSet::new();
    let mut record_route = |route: &Route| {
        if let Some(meta) = route.repository {
            if let Some(check) = meta.policy_check
                && !check(registry)
                && seen_policies.insert((meta.resource_type_name, meta.api_path))
            {
                missing_policies
                    .push((meta.resource_type_name.to_owned(), meta.api_path.to_owned()));
            }
            if let Some(check) = meta.scope_check
                && !check(registry)
                && seen_scopes.insert((meta.resource_type_name, meta.api_path))
            {
                missing_scopes.push((meta.resource_type_name.to_owned(), meta.api_path.to_owned()));
            }
        }
    };
    for route in routes {
        record_route(route);
    }
    for group in scoped_groups {
        for route in &group.routes {
            record_route(route);
        }
    }
    (missing_policies, missing_scopes)
}

/// Format a `(type, path)` listing for missing-policy startup
/// errors. Pure so the format string can be unit-tested.
pub(super) fn format_missing_policy_listing(missing: &[(String, String)]) -> String {
    use std::fmt::Write;
    let mut s = String::new();
    let mut first = true;
    for (name, path) in missing {
        if !first {
            s.push('\n');
        }
        first = false;
        let _ = write!(
            s,
            "  - #[repository({name}, api = \"{path}\", policy = ...)]: call `.policy::<{name}, _>(...)` on the app builder"
        );
    }
    s
}

/// Format a `(type, path)` listing for missing-scope startup
/// errors. Pure so the format string can be unit-tested.
pub(super) fn format_missing_scope_listing(missing: &[(String, String)]) -> String {
    use std::fmt::Write;
    let mut s = String::new();
    let mut first = true;
    for (name, path) in missing {
        if !first {
            s.push('\n');
        }
        first = false;
        let _ = write!(
            s,
            "  - #[repository({name}, api = \"{path}\", scope = ...)]: call `.scope::<{name}, _>(...)` on the app builder"
        );
    }
    s
}

#[allow(clippy::cognitive_complexity)]
/// Takes the `PolicyRegistry` rather than the whole `AppState` — which is all
/// `collect_unregistered_repository_handlers` ever needed — so the no-boot
/// export can run this rule too, against a throwaway registry the deferred
/// registrations are replayed onto. Requiring `AppState` would have meant
/// building state, which is exactly what an export advertised as opening no
/// database must not do (issue #802).
pub(super) fn validate_repository_policies_registered(
    routes: &[Route],
    scoped_groups: &[ScopedGroup],
    registry: &crate::authorization::PolicyRegistry,
    config: &AutumnConfig,
) {
    let profile = config.profile.as_deref().unwrap_or("default");
    let strict = is_production_profile(profile);

    let (missing_policies, missing_scopes) =
        collect_unregistered_repository_handlers(routes, scoped_groups, registry);

    if missing_policies.is_empty() && missing_scopes.is_empty() {
        return;
    }

    if !missing_policies.is_empty() {
        let listing = format_missing_policy_listing(&missing_policies);

        if strict {
            tracing::error!(
                "refusing to start: the following #[repository] routes declare a `policy = ...` argument, but no policy is registered for the resource type. Without registration, every protected request would fail at runtime with `500 no policy registered`:\n{listing}"
            );
        } else {
            tracing::warn!(
                "the following #[repository] routes declare `policy = ...` but no matching `.policy::<R, _>(...)` registration is on the app builder. Protected requests will 500 at runtime:\n{listing}\n\
                 This will become a startup-time error in `prod` profile builds."
            );
        }
    }

    if !missing_scopes.is_empty() {
        let listing = format_missing_scope_listing(&missing_scopes);

        if strict {
            tracing::error!(
                "refusing to start: the following #[repository] routes declare a `scope = ...` argument, but no scope is registered for the resource type. Without registration, every list request would fail at runtime with `500 missing scope registration`:\n{listing}"
            );
        } else {
            tracing::warn!(
                "the following #[repository] routes declare `scope = ...` but no matching `.scope::<R, _>(...)` registration is on the app builder. List requests will 500 at runtime:\n{listing}\n\
                 This will become a startup-time error in `prod` profile builds."
            );
        }
    }

    if strict {
        std::process::exit(1);
    }
}

pub(super) const fn is_mutating_method(method: &http::Method) -> bool {
    matches!(
        *method,
        http::Method::POST | http::Method::PUT | http::Method::PATCH | http::Method::DELETE
    )
}

/// Returns `true` for the framework's accepted production profile
/// names. Mirrors the `prod | production` matching used elsewhere
/// (`app.rs::run_build_mode`, `migrate.rs::should_auto_apply`,
/// etc.) so the repository startup guards don't silently weaken in
/// deployments that pick the long-form alias.
pub(super) fn is_production_profile(profile: &str) -> bool {
    matches!(profile, "prod" | "production")
}
