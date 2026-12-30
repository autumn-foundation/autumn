#![allow(
    unused_imports,
    reason = "these imports stand in for the `use super::*` glob of one file; a feature set that compiles a test out leaves its import unused"
)]

use super::boot::{
    dump_jobs_manifest, finalize_event_bus, initialize_job_runtime, role_job_config,
    run_state_initializers,
};
#[cfg(all(feature = "db", not(feature = "postgres")))]
use super::database::apply_pending_or_exit;
use super::database::run_startup_migrations;
#[cfg(feature = "sqlite")]
use super::database::sqlite_sharding_unsupported_guard;
#[cfg(feature = "db")]
use super::database::{
    DERIVATION_MIGRATION, DirectoryRouting, FrameworkTables,
    REPOSITORY_COMMIT_HOOK_QUEUE_MIGRATION, RepositoryCommitHookQueueMigrationMode,
    VERSION_HISTORY_MIGRATION, apply_replica_migration_readiness,
    check_shard_replica_migration_parity, configure_replica_migration_check,
    control_is_only_database, control_sets, control_takes, directory_migration_is_required,
    migration_sets_for_disambiguation, migrations_with_repository_framework_migrations,
    setup_database, shard_map_migration_is_required, shard_sets,
};
#[cfg(feature = "cluster")]
use super::lifecycle::cluster_departure_wait;
#[cfg(feature = "sqlite")]
use super::lifecycle::fleet_flush_budget;
use super::lifecycle::{
    SHUTDOWN_SIGNAL_CAPABILITY_LINE, dialable_endpoint, run_shutdown_hooks,
    run_shutdown_hooks_with_timeout, serve_ready_advertises_shutdown_signal, serve_ready_payload,
};
#[cfg(feature = "tls")]
use super::listeners::build_tls_listener;
#[cfg(feature = "acme")]
use super::listeners::{acme_fleet_warning, register_custom_domain_health};
#[cfg(feature = "http3")]
use super::listeners::{await_http3_task, bind_http3_at_boot, bind_http3_listener};
#[cfg(feature = "reporting")]
use super::modes_env::force_offline_replay_config;
use super::modes_env::{
    BUILD_STATIC_ALLOW_EMPTY_ENV, append_retention_tasks, clear_stale_static_output,
    drop_unmounted_static_routes, groups_to_warn_about, is_dump_jobs_mode, is_migrate_only_mode,
    is_replay_mode, is_retention_dry_run_mode, is_static_build_mode, no_static_routes_exit_code,
    replay_capsule_from_env, static_route_keys,
};
#[cfg(feature = "graph")]
use super::modes_env::{
    GraphSurface, graph_declared_route_summary, graph_mounted_routes, graph_worker_mounted_routes,
};
#[cfg(feature = "db")]
use super::modes_env::{merge_and_validate_task_names, retention_dry_run_model_filter_from_env};
use super::preflight::exclude_static_routes_from_locale_prefix;
#[cfg(feature = "storage")]
use super::preflight::{StorageBootstrap, preflight_storage};
#[cfg(feature = "i18n")]
use super::preflight::{install_i18n_bundle_layer, resolve_i18n_bundle};
use super::preflight::{load_config_and_telemetry, log_startup_transparency, try_load_config};
use super::scheduler::{
    CostGate, CronTick, cron_occurrence_is_overdue, cron_occurrence_window,
    cron_sleep_duration_until, cron_time_zone, execute_cron_task, execute_fixed_delay_task,
    execute_task_result, format_next_task_run_after, in_process_fleet_warning,
    next_cron_occurrence_after, parse_cron_expression, run_startup_hooks,
    scheduled_tasks_for_capabilities, start_task_scheduler, start_task_scheduler_with_config,
};
use super::shutdown::{
    SHUTDOWN_SIGNAL_FILE_ENV, canary_rollback_signal, external_shutdown_path_from,
    external_shutdown_signal,
};
#[cfg(feature = "maud")]
use super::state::install_story_registry;
use super::state::{
    build_state, format_config_summary, format_middleware_list, format_route_lines,
    format_task_lines, mask_database_url, project_dir,
};
use super::validation::validate_config_preconditions;
#[cfg(feature = "openapi")]
use super::validation::{ExportPreflight, export_preflight};

/// The production source of the `app` module: `app.rs` and each of its
/// section files, in the order the code would have in one file. The source
/// checks below read this text.
fn app_source() -> String {
    [
        include_str!("../app.rs"),
        include_str!("builder.rs"),
        include_str!("builder_runtime.rs"),
        include_str!("run.rs"),
        include_str!("modes.rs"),
        include_str!("modes_env.rs"),
        include_str!("scheduler.rs"),
        include_str!("boot.rs"),
        include_str!("listeners.rs"),
        include_str!("lifecycle.rs"),
        include_str!("preflight.rs"),
        include_str!("database.rs"),
        include_str!("validation.rs"),
        include_str!("state.rs"),
        include_str!("shutdown.rs"),
    ]
    .concat()
}

/// Health reads the same limiter the task spends from.
#[cfg(feature = "acme")]
#[tokio::test]
async fn custom_domain_health_reports_the_limiter_the_task_spends() {
    let state = AppState::for_test();
    let registry = std::sync::Arc::new(crate::custom_domain::CustomDomainRegistry::new(
        std::sync::Arc::new(crate::custom_domain::MemoryCustomDomainStore::new()),
        10,
    ));
    let config = crate::config::CustomDomainsConfig::default();
    let limiter = super::register_custom_domain_health(&state, &registry, &config);
    let now = crate::custom_domain::now_unix();
    limiter.record_attempt("a.example.test", now);

    let results = state.health_indicator_registry.run_all().await;
    let health = results
        .iter()
        .find(|r| r.name == "custom_domains")
        .expect("the custom_domains indicator is registered");
    assert_eq!(health.output.details["issuance_budget"]["global_used"], 1);
    assert_eq!(
        health.output.details["issuance_budget"]["global_limit"],
        config.issuance_global_per_hour
    );
}

/// `mcp_catalog` and `mcp_instructions` set the MCP runtime. Each one
/// mounts the endpoint at `/mcp`, and a later `mount_mcp` keeps both.
#[cfg(feature = "mcp")]
#[test]
fn mcp_catalog_and_instructions_set_the_runtime() {
    use crate::mcp::McpCatalog;

    let builder = super::app()
        .mcp_catalog(McpCatalog::Progressive)
        .mcp_instructions("Todo tools.");
    let rt = builder.mcp.as_ref().expect("an MCP runtime");
    assert_eq!(rt.mount_path, "/mcp");
    assert_eq!(rt.catalog, McpCatalog::Progressive);
    assert_eq!(rt.instructions.as_deref(), Some("Todo tools."));

    let builder = builder.mount_mcp("/agent");
    let rt = builder.mcp.as_ref().expect("an MCP runtime");
    assert_eq!(rt.mount_path, "/agent");
    assert_eq!(rt.catalog, McpCatalog::Progressive);
    assert_eq!(rt.instructions.as_deref(), Some("Todo tools."));

    let rt = super::app().mcp_instructions("x").mcp.expect("a runtime");
    assert_eq!(rt.catalog, McpCatalog::Full, "the default catalog is full");
}

/// Issue #2347: `on_session_rotation` puts one hook on the shared registry
/// when the state initializers run.
#[test]
fn on_session_rotation_registers_hooks_on_the_state() {
    let builder = super::app()
        .on_session_rotation(|_| async { Ok(()) })
        .on_session_rotation(|_| async { Ok(()) });
    let state = crate::state::AppState::test_default();
    assert!(state.session_rotation_hooks().is_empty());

    super::run_state_initializers(builder.state_initializers, &state);

    assert_eq!(state.session_rotation_hooks().len(), 2);
}

/// Regression (#1620): DNS-01 must not silence the multi-replica warning.
///
/// DNS-01 retires the HTTP-01 token-map hazard — the CA never connects to
/// this host — but it does not distribute certificates. A Postgres-backed
/// (i.e. multi-replica) fleet still has every non-leader replica serving the
/// self-signed placeholder off its own empty on-disk store, so it must still
/// warn, naming the certificate store rather than tokens.
#[cfg(feature = "acme")]
#[test]
fn acme_fleet_warning_covers_the_certificate_store_under_dns01() {
    use crate::config::SchedulerBackend;

    // Single-replica: silent under either challenge type.
    assert!(super::acme_fleet_warning(SchedulerBackend::InProcess, false).is_none());
    assert!(super::acme_fleet_warning(SchedulerBackend::InProcess, true).is_none());

    // Multi-replica HTTP-01: both hazards named.
    let http01 = super::acme_fleet_warning(SchedulerBackend::Postgres, false)
        .expect("a distributed backend under HTTP-01 must warn");
    assert!(
        http01.contains("token"),
        "HTTP-01 warning must name the token store: {http01}"
    );

    // Multi-replica DNS-01: still warns, about the certificate store.
    let dns01 = super::acme_fleet_warning(SchedulerBackend::Postgres, true).expect(
        "a distributed backend under DNS-01 must still warn: DNS-01 proves domain \
                     control but does not share the certificate store",
    );
    assert!(
        dns01.contains("certificate store"),
        "DNS-01 warning must name the certificate store as the hazard: {dns01}"
    );
    assert!(
        dns01.contains("cache_dir"),
        "DNS-01 warning must name the config key an operator would change: {dns01}"
    );
    // …and must not repeat the HTTP-01 diagnosis, which does not apply.
    assert!(
        !dns01.contains("token") && !dns01.contains("404"),
        "DNS-01 warning must not blame the HTTP-01 token map: {dns01}"
    );
}

/// Issue #1907: `scheduler.backend = "sqlite"` coordinates processes on one
/// host, so it carries the HTTP-01 token hazard but not the certificate
/// store one — every process reads the same `cache_dir`.
#[cfg(feature = "acme")]
#[test]
fn acme_fleet_warning_for_sqlite_names_only_the_token_hazard() {
    use crate::config::SchedulerBackend;

    let http01 = super::acme_fleet_warning(SchedulerBackend::Sqlite, false)
        .expect("multi-process HTTP-01 must warn about the per-process token store");
    assert!(
        http01.contains("token"),
        "the warning must name the token store: {http01}"
    );
    assert!(
        !http01.contains("Run ACME on a single host"),
        "a single-host deployment must not be told to move to a single host: {http01}"
    );
    assert!(
        http01.contains("cache_dir"),
        "the warning must say the certificate store is already shared: {http01}"
    );

    // DNS-01 needs no :80 challenge, and the store is already shared, so
    // there is nothing left to warn about.
    assert!(
        super::acme_fleet_warning(SchedulerBackend::Sqlite, true).is_none(),
        "DNS-01 on one host clears both hazards"
    );
}

/// A clock near the end of representable time must not kill the scheduler.
///
/// `format_next_task_run_after` runs at the top of every fixed-delay loop.
/// While `now` came from real time its sum with an ordinary delay could not
/// overflow, but an injected clock is unbounded, and `Timestamp + delay`
/// panics rather than wrapping — so a `FixedClock` near `Timestamp::MAX` would
/// take the task down before its first run, over a string for a log line.
#[test]
fn next_task_run_saturates_instead_of_panicking_at_the_end_of_time() {
    let max = crate::time::Timestamp::MAX;

    // An ordinary delay that would carry `now` past the representable end.
    let rendered = super::format_next_task_run_after(max, std::time::Duration::from_secs(60));
    assert_eq!(
        rendered,
        crate::time::compat::rfc3339(max),
        "a fixed delay past the end of time must clamp, not panic"
    );

    // A delay too large for `SignedDuration` at all renders as the far
    // future, not as `now` — the latter would read as "this task runs
    // immediately".
    let absurd = super::format_next_task_run_after(
        crate::time::Timestamp::UNIX_EPOCH,
        std::time::Duration::from_secs(u64::MAX),
    );
    assert_eq!(absurd, crate::time::compat::rfc3339(max));

    // The ordinary case is unchanged, in the established `+00:00` form.
    assert_eq!(
        super::format_next_task_run_after(
            crate::time::Timestamp::UNIX_EPOCH,
            std::time::Duration::from_secs(60)
        ),
        "1970-01-01T00:01:00+00:00"
    );
}

use super::*;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use std::sync::atomic::{AtomicUsize, Ordering};
use tower::ServiceExt;

// ── omitted-router accounting for `autumn routes audit` ──────────────────

// #1974: a plugin declares a top-level config section from `build()`, so
// `server.strict_config` treats that root as known. An undeclared root stays unknown.
#[test]
fn plugin_declares_config_section_via_build() {
    struct DummyMediaPlugin;
    impl crate::plugin::Plugin for DummyMediaPlugin {
        fn build(self, app: AppBuilder) -> AppBuilder {
            app.config_section("media")
        }
    }

    let builder = app().plugin(DummyMediaPlugin);
    assert!(
        builder.has_config_section("media"),
        "a plugin's build() must declare its [media] config section"
    );
    assert!(
        !builder.has_config_section("definitely_not_a_root"),
        "only explicitly-declared roots are registered — the seam is fail-closed"
    );
}

/// Compute the omitted-router count for a builder using the same inputs
/// `run_dump_routes_mode` feeds `omitted_router_count`: the merge count, the
/// nest prefixes, and the declared routes that prove nest coverage.
fn omitted_for(builder: &AppBuilder) -> usize {
    omitted_router_count(
        builder.merge_routers.len(),
        builder
            .nest_routers
            .iter()
            .map(|(prefix, _)| prefix.as_str()),
        &builder.declared_routes,
    )
}

/// Regression (#1604): the DOCUMENTED plugin pattern —
/// `app.nest(prefix, router).declare_plugin_routes(routes)`, which the
/// first-party `AdminPlugin` uses — declares route metadata whose paths fall
/// under the nest prefix. That coverage makes the nested raw router
/// enumerable, so it must NOT be counted among the opaque, omitted routers
/// that hard-fail the audit gate. Before the fix, prefix coverage was
/// ignored and the mere presence of the nested raw router pushed
/// `hidden > 0`, false-failing the audit even though every admin route was
/// declared and classified.
#[test]
fn documented_nest_then_declare_is_not_counted_as_omitted() {
    let raw =
        axum::Router::<AppState>::new().route("/ping", axum::routing::get(|| async { "pong" }));
    let declared = vec![crate::route_listing::RouteInfo {
        method: "GET".to_owned(),
        path: "/admin/ping".to_owned(),
        handler: "admin::ping".to_owned(),
        ..Default::default()
    }];

    let builder = app().nest("/admin", raw).declare_plugin_routes(declared);

    assert_eq!(builder.nest_routers.len(), 1);
    assert_eq!(builder.declared_routes.len(), 1);

    // `/admin/ping` falls under the `/admin` prefix, so the nest is covered.
    assert_eq!(
        omitted_for(&builder),
        0,
        "a nest whose endpoints are declared is enumerable and must not count as omitted",
    );
}

/// The soundness guarantee must survive: a raw router mounted via bare
/// `nest()` or `merge()` without covering declarations is unenumerable and
/// must still count as omitted so `autumn routes audit` fails closed.
#[test]
fn undeclared_nest_and_merge_still_count_as_omitted() {
    let raw_nest =
        axum::Router::<AppState>::new().route("/x", axum::routing::get(|| async { "x" }));
    let raw_merge =
        axum::Router::<AppState>::new().route("/y", axum::routing::get(|| async { "y" }));

    let builder = app().nest("/v2", raw_nest).merge(raw_merge);

    assert_eq!(builder.nest_routers.len(), 1);
    assert_eq!(builder.merge_routers.len(), 1);
    assert!(builder.declared_routes.is_empty());

    assert_eq!(
        omitted_for(&builder),
        2,
        "an undeclared nest and a merge are both opaque and must be reported",
    );
}

/// An undeclared `merge()` is rootless — it cannot be prefix-matched — so it
/// stays omitted even when unrelated declared routes exist. Guards against a
/// declaration for one mount silently covering an unrelated raw `merge()`.
#[test]
fn declared_routes_do_not_cover_a_rootless_merge() {
    let raw_merge =
        axum::Router::<AppState>::new().route("/y", axum::routing::get(|| async { "y" }));

    let builder =
        app()
            .merge(raw_merge)
            .declare_plugin_routes(vec![crate::route_listing::RouteInfo {
                method: "GET".to_owned(),
                path: "/admin/ok".to_owned(),
                handler: "admin::ok".to_owned(),
                ..Default::default()
            }]);

    assert_eq!(
        omitted_for(&builder),
        1,
        "a merge has no prefix to match declarations against and must always count",
    );
}

/// A declared nest alongside an *undeclared* nest: only the undeclared one
/// is omitted. Prefix-matching must cover the `/admin` mount (a declared
/// route falls under it) without spilling onto the unrelated `/raw` mount
/// (no declared route falls under it).
#[test]
fn mixed_declared_and_undeclared_nests_count_only_the_undeclared() {
    let declared_raw =
        axum::Router::<AppState>::new().route("/ok", axum::routing::get(|| async { "ok" }));
    let undeclared_raw =
        axum::Router::<AppState>::new().route("/opaque", axum::routing::get(|| async { "opaque" }));

    let builder = app()
        .nest("/admin", declared_raw)
        .declare_plugin_routes(vec![crate::route_listing::RouteInfo {
            method: "GET".to_owned(),
            path: "/admin/ok".to_owned(),
            handler: "admin::ok".to_owned(),
            ..Default::default()
        }])
        .nest("/raw", undeclared_raw);

    assert_eq!(builder.nest_routers.len(), 2);
    assert_eq!(builder.declared_routes.len(), 1);
    assert_eq!(
        omitted_for(&builder),
        1,
        "only the bare nest() is omitted; the declared mount is covered",
    );
}

/// A declared route whose path merely *shares a leading substring* with a
/// nest prefix (`/administrators` vs `/admin`) must NOT cover the nest:
/// prefix-matching honours path-segment boundaries, so this bare nest still
/// counts as omitted and the audit fails closed.
#[test]
fn prefix_match_respects_path_segment_boundaries() {
    let raw = axum::Router::<AppState>::new().route("/x", axum::routing::get(|| async { "x" }));

    let builder =
        app()
            .nest("/admin", raw)
            .declare_plugin_routes(vec![crate::route_listing::RouteInfo {
                method: "GET".to_owned(),
                path: "/administrators".to_owned(),
                handler: "other::index".to_owned(),
                ..Default::default()
            }]);

    assert_eq!(
        omitted_for(&builder),
        1,
        "`/administrators` is not under the `/admin` nest prefix; the nest stays omitted",
    );
}

#[test]
fn is_dump_jobs_mode_only_true_for_exactly_one() {
    // `autumn jobs manifest` sets AUTUMN_DUMP_JOBS=1.
    temp_env::with_var("AUTUMN_DUMP_JOBS", Some("1"), || {
        assert!(is_dump_jobs_mode(), "`1` must select the jobs-dump path");
    });
    temp_env::with_var("AUTUMN_DUMP_JOBS", Some("0"), || {
        assert!(!is_dump_jobs_mode(), "`0` must not select the dump path");
    });
    temp_env::with_var("AUTUMN_DUMP_JOBS", Some("true"), || {
        assert!(
            !is_dump_jobs_mode(),
            "only the literal `1` enables the mode"
        );
    });
    temp_env::with_var("AUTUMN_DUMP_JOBS", None::<&str>, || {
        assert!(!is_dump_jobs_mode(), "unset must not select the dump path");
    });
}

#[test]
fn is_retention_dry_run_mode_only_true_for_exactly_one() {
    // `autumn retention --dry-run` sets AUTUMN_RETENTION_DRY_RUN=1 (#1342).
    temp_env::with_var("AUTUMN_RETENTION_DRY_RUN", Some("1"), || {
        assert!(
            is_retention_dry_run_mode(),
            "`1` must select the retention dry-run path"
        );
    });
    temp_env::with_var("AUTUMN_RETENTION_DRY_RUN", Some("0"), || {
        assert!(
            !is_retention_dry_run_mode(),
            "`0` must not select the dry-run path"
        );
    });
    temp_env::with_var("AUTUMN_RETENTION_DRY_RUN", Some("true"), || {
        assert!(
            !is_retention_dry_run_mode(),
            "only the literal `1` enables the mode"
        );
    });
    temp_env::with_var("AUTUMN_RETENTION_DRY_RUN", None::<&str>, || {
        assert!(
            !is_retention_dry_run_mode(),
            "unset must not select the dry-run path"
        );
    });
}

#[cfg(feature = "db")]
#[test]
fn retention_dry_run_model_filter_from_env_trims_and_ignores_blank() {
    temp_env::with_var("AUTUMN_RETENTION_MODEL", Some("  Widget  "), || {
        assert_eq!(
            retention_dry_run_model_filter_from_env().as_deref(),
            Some("Widget")
        );
    });
    temp_env::with_var("AUTUMN_RETENTION_MODEL", Some(""), || {
        assert_eq!(retention_dry_run_model_filter_from_env(), None);
    });
    temp_env::with_var("AUTUMN_RETENTION_MODEL", None::<&str>, || {
        assert_eq!(retention_dry_run_model_filter_from_env(), None);
    });
}

#[cfg(feature = "db")]
#[test]
fn merge_and_validate_task_names_rejects_collision_with_hand_declared_task() {
    // `resolve_retention_descriptors` checks collisions only among generated names.
    // Real boot also merges hand-declared `tasks![...]` and panics on a collision,
    // so a dry run must check the merged set or it reports success for a broken app.
    fn dry_run_stub(
        _state: AppState,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = crate::AutumnResult<crate::retention::RetentionSweepReport>,
                > + Send,
        >,
    > {
        Box::pin(async {
            Ok(crate::retention::RetentionSweepReport {
                model: "Widget".to_string(),
                table: "widgets".to_string(),
                rows_swept: 0,
                duration_ms: 0,
                dry_run: true,
            })
        })
    }
    fn task_info_stub() -> crate::task::TaskInfo {
        crate::task::TaskInfo {
            name: "retention-sweep-widgets".to_string(),
            schedule: crate::task::Schedule::FixedDelay(std::time::Duration::from_secs(3600)),
            coordination: crate::task::TaskCoordination::Fleet,
            handler: |_state| Box::pin(async { Ok(()) }),
        }
    }
    let descriptor = crate::retention::RetentionSweepDescriptor {
        model_name: "Widget",
        table_name: "widgets",
        task_info: task_info_stub,
        dry_run: dry_run_stub,
    };
    let hand_declared_collision = crate::task::TaskInfo {
        name: "retention-sweep-widgets".to_string(),
        schedule: crate::task::Schedule::FixedDelay(std::time::Duration::from_secs(60)),
        coordination: crate::task::TaskCoordination::PerReplica,
        handler: |_state| Box::pin(async { Ok(()) }),
    };

    let error = merge_and_validate_task_names(&[&descriptor], vec![hand_declared_collision])
        .expect_err("a hand-declared task colliding with a generated task name must error");

    assert!(
        error.contains("retention-sweep-widgets"),
        "the error must name the colliding task: {error}"
    );
}

#[cfg(feature = "db")]
#[test]
fn merge_and_validate_task_names_accepts_distinct_names() {
    fn dry_run_stub(
        _state: AppState,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = crate::AutumnResult<crate::retention::RetentionSweepReport>,
                > + Send,
        >,
    > {
        Box::pin(async {
            Ok(crate::retention::RetentionSweepReport {
                model: "Widget".to_string(),
                table: "widgets".to_string(),
                rows_swept: 0,
                duration_ms: 0,
                dry_run: true,
            })
        })
    }
    fn task_info_stub() -> crate::task::TaskInfo {
        crate::task::TaskInfo {
            name: "retention-sweep-widgets".to_string(),
            schedule: crate::task::Schedule::FixedDelay(std::time::Duration::from_secs(3600)),
            coordination: crate::task::TaskCoordination::Fleet,
            handler: |_state| Box::pin(async { Ok(()) }),
        }
    }
    let descriptor = crate::retention::RetentionSweepDescriptor {
        model_name: "Widget",
        table_name: "widgets",
        task_info: task_info_stub,
        dry_run: dry_run_stub,
    };
    let unrelated_task = crate::task::TaskInfo {
        name: "nightly-report".to_string(),
        schedule: crate::task::Schedule::FixedDelay(std::time::Duration::from_secs(60)),
        coordination: crate::task::TaskCoordination::PerReplica,
        handler: |_state| Box::pin(async { Ok(()) }),
    };

    assert!(merge_and_validate_task_names(&[&descriptor], vec![unrelated_task]).is_ok());
}

#[test]
fn retention_dry_run_one_shot_dispatches_before_server_start() {
    // The dry run is dispatched before the `let Self {` destructure that starts
    // serving, so it never binds a port (#1342).
    let source = app_source().replace("\r\n", "\n");
    let run_start = source.find("pub async fn run(self)").expect("run() exists");
    let run_end = source
        .find("async fn run_build_mode(self)")
        .expect("build mode follows run()");
    let run_body = &source[run_start..run_end];

    let dispatch = run_body
        .find("if is_retention_dry_run_mode() {")
        .expect("run() dispatches the retention dry-run one-shot");
    let server_start = run_body
        .find("let Self {")
        .expect("run() destructures self to start the server");
    assert!(
        dispatch < server_start,
        "AUTUMN_RETENTION_DRY_RUN must be handled before the server-start path"
    );
    let dry_run_branch = &run_body[dispatch..server_start];
    assert!(
        dry_run_branch.contains("self.run_retention_dry_run_mode().await;")
            && dry_run_branch.contains("return;"),
        "the retention dry-run one-shot must run then return before server start"
    );
}

#[test]
fn dump_jobs_manifest_includes_synthesized_durable_listener_default_queue() {
    // #1802: `finalize_event_bus` gives each durable listener a `default`-queue job,
    // so the app drains `default` even when `[jobs.queues]` omits it. The manifest
    // must list it, or `autumn doctor` would accept a fleet where no tier drains it.
    fn listener_handler(
        _state: AppState,
        _payload: serde_json::Value,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'static>,
    > {
        Box::pin(async move { Ok(()) })
    }
    let durable = crate::events::ListenerInfo {
        event_name: "UserSignedUp",
        listener_name: "app::send_welcome_email".to_string(),
        mode: crate::events::DispatchMode::Durable,
        job_name: Some("__event_listener::send_welcome_email".to_string()),
        max_attempts: 4,
        initial_backoff_ms: 250,
        handler: listener_handler,
    };
    let cfg = crate::config::JobQueuesConfig::strict_list(["critical"]);

    let manifest = dump_jobs_manifest(&cfg, Vec::new(), vec![durable], &[]);
    assert_eq!(manifest, "queues = [\"critical\", \"default\"]\n");
}

/// The queues of background tasks (#3545) go into the manifest, so the
/// `autumn doctor` coverage check includes them.
#[test]
fn dump_jobs_manifest_includes_background_task_queues() {
    let cfg = crate::config::JobQueuesConfig::strict_list(["critical"]);
    let builder = app().background(
        crate::background::BackgroundTask::new(
            "sync.drain",
            crate::background::PluginCapability::new("sync.worker", crate::Capability::JobWorkers),
            |_state, _shutdown| async { Ok(()) },
        )
        .queues(["sync", "critical"]),
    );
    let manifest = dump_jobs_manifest(&cfg, Vec::new(), Vec::new(), &builder.background.queues());
    assert_eq!(manifest, "queues = [\"critical\", \"sync\"]\n");
}

/// A plugin declares its job queue with `.jobs(...)`. The manifest lists
/// it, and a pin on it keeps it in the drain plan.
#[test]
fn plugin_job_queues_reach_the_manifest_and_the_pin() {
    fn noop(
        _state: AppState,
        _payload: serde_json::Value,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send + 'static>,
    > {
        Box::pin(async { Ok(()) })
    }
    struct QueuePlugin;
    impl crate::plugin::Plugin for QueuePlugin {
        fn build(self, app: AppBuilder) -> AppBuilder {
            app.jobs(vec![crate::job::JobInfo {
                version: 1,
                name: "plugin_encode".to_owned(),
                max_attempts: 1,
                initial_backoff_ms: 1,
                queue: "media".to_owned(),
                uniqueness: None,
                concurrency: None,
                handler: noop,
                timeout: None,
            }])
        }
    }
    let builder = app().plugin(QueuePlugin);
    let cfg = crate::config::JobQueuesConfig::strict_list(["critical"]);
    let manifest = dump_jobs_manifest(&cfg, builder.jobs.clone(), Vec::new(), &[]);
    assert_eq!(manifest, "queues = [\"critical\", \"media\"]\n");

    let declared: Vec<String> = builder.jobs.iter().map(|job| job.queue.clone()).collect();
    let (mut schedule, _) = crate::job::QueueSchedule::effective(&cfg, &declared);
    let uncovered = schedule.retain_pinned(&["media".to_owned()]);
    assert_eq!(schedule.names(), ["media"]);
    assert_eq!(uncovered, ["critical"]);
}

#[cfg(feature = "db")]
const APP_TEST_MIGRATIONS: crate::migrate::EmbeddedMigrations =
    diesel_migrations::embed_migrations!("test_migrations");

/// Shared no-op `MailDeliveryQueue` used by builder tests so the trait
/// impl body is defined once and exercised by at least one test.
#[cfg(feature = "mail")]
struct MailTestNoopQueue;

#[cfg(feature = "mail")]
impl crate::mail::MailDeliveryQueue for MailTestNoopQueue {
    fn enqueue<'a>(
        &'a self,
        _mail: crate::mail::Mail,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<(), crate::mail::MailError>> + Send + 'a>,
    > {
        Box::pin(async { Ok(()) })
    }
}

#[cfg(feature = "mail")]
fn test_mail() -> crate::mail::Mail {
    crate::mail::Mail::builder()
        .to("test@example.com")
        .subject("hi")
        .text("hello")
        .build()
        .expect("test mail should build")
}

/// Helper to build a test router with default config and no database.
pub fn test_router(routes: Vec<Route>) -> axum::Router {
    let config = AutumnConfig::default();
    let state = crate::state::AppState::from_inner(crate::state::AppStateInner {
        health_detailed: true,
        ..crate::state::AppStateInner::test_default_fields()
    });
    crate::router::build_router(routes, &config, state)
}

// ── Serve readiness payload (#1639) ────────────────────────────────────
//
// The supervisor reads the drain budget and the bound address from this file.
// The address lets `autumn serve --daemon` write a discovery file on a platform
// with no Unix socket to name in advance.

#[test]
fn a_wildcard_bind_is_published_as_a_dialable_loopback_address() {
    // Production binds `0.0.0.0` by default. Publishing that would hand a thin
    // client an address nothing can dial after a start that reported success.
    assert_eq!(dialable_endpoint("0.0.0.0:3000"), "127.0.0.1:3000");
    assert_eq!(dialable_endpoint("[::]:3000"), "[::1]:3000");
}

#[test]
fn a_specific_bind_is_published_exactly_as_bound() {
    // Rewriting a specific bind would advertise an interface the app is not on.
    assert_eq!(dialable_endpoint("192.168.1.10:3000"), "192.168.1.10:3000");
    assert_eq!(dialable_endpoint("127.0.0.1:8080"), "127.0.0.1:8080");
    assert_eq!(dialable_endpoint("[::1]:8080"), "[::1]:8080");
}

#[test]
fn the_resolved_port_survives_the_rewrite() {
    // `port = 0` resolves in the kernel, so the supervisor cannot know the port itself.
    assert_eq!(dialable_endpoint("0.0.0.0:49152"), "127.0.0.1:49152");
}

#[test]
fn an_unparseable_address_is_published_unchanged() {
    // Better to publish what was bound than to invent something.
    assert_eq!(dialable_endpoint("not-an-address"), "not-an-address");
}

#[test]
fn serve_ready_payload_leads_with_the_drain_budget() {
    // Line one stays a bare integer so a supervisor that predates the
    // address line still reads the budget it always read.
    let payload = serve_ready_payload(35, "tcp 127.0.0.1:3000");
    assert_eq!(payload.lines().next(), Some("35"));
}

#[test]
fn serve_ready_payload_carries_the_bound_endpoint_on_line_two() {
    let payload = serve_ready_payload(35, "tcp 127.0.0.1:3000");
    assert_eq!(payload.lines().nth(1), Some("tcp 127.0.0.1:3000"));
}

#[test]
fn serve_ready_payload_survives_a_socket_path_containing_spaces() {
    // A Unix socket under a directory with a space is legal, so the format
    // has to split on the FIRST separator only, never on every one.
    let payload = serve_ready_payload(1, "unix /home/a b/serve.sock");
    let line = payload.lines().nth(1).expect("endpoint line");
    assert_eq!(line.split_once(' '), Some(("unix", "/home/a b/serve.sock")));
}

#[test]
fn serve_ready_payload_never_emits_a_bare_newline_for_an_unknown_endpoint() {
    // An empty endpoint must not leave a blank line a reader could mistake
    // for an address. The capability line fills line two.
    let payload = serve_ready_payload(7, "");
    assert!(payload.lines().all(|l| !l.trim().is_empty()), "{payload:?}");
    assert_eq!(
        payload.lines().nth(1),
        Some(SHUTDOWN_SIGNAL_CAPABILITY_LINE)
    );
}

#[test]
fn serve_ready_payload_advertises_the_shutdown_signal_capability() {
    for endpoint in ["tcp 127.0.0.1:3000", ""] {
        let payload = serve_ready_payload(35, endpoint);
        assert!(
            serve_ready_advertises_shutdown_signal(&payload),
            "{payload:?}"
        );
    }
}

#[test]
fn the_capability_line_never_displaces_the_endpoint_line() {
    let payload = serve_ready_payload(35, "tcp 127.0.0.1:3000");
    assert_eq!(payload.lines().nth(1), Some("tcp 127.0.0.1:3000"));
}

#[test]
fn a_budget_only_ready_file_does_not_advertise_the_capability() {
    // An app that predates the signal protocol still wrote this much.
    for old in ["35", "35\n", "35\ntcp 127.0.0.1:3000", ""] {
        assert!(!serve_ready_advertises_shutdown_signal(old), "{old:?}");
    }
}

#[test]
fn an_unrelated_capability_is_not_the_shutdown_signal() {
    assert!(!serve_ready_advertises_shutdown_signal(
        "35\ncapability other"
    ));
}

// ── Cooperative external shutdown (#1616) ──────────────────────────────
//
// Windows has no SIGTERM, and `TerminateProcess` skips `on_shutdown` hooks, which
// orphaned a managed Postgres child on every `autumn dev` reload. An opt-in,
// env-named flag file drains the app through the same graceful path a signal takes.

#[test]
fn external_shutdown_path_is_none_when_the_env_var_is_absent() {
    assert_eq!(external_shutdown_path_from(None), None);
}

#[test]
fn external_shutdown_path_ignores_an_empty_env_value() {
    // An empty value is what an unset-but-exported variable looks like. It
    // must not resolve to the current directory, where any stray file would
    // drain the app.
    assert_eq!(
        external_shutdown_path_from(Some(std::ffi::OsStr::new(""))),
        None
    );
    assert_eq!(
        external_shutdown_path_from(Some(std::ffi::OsStr::new("   "))),
        None
    );
}

#[test]
fn external_shutdown_path_trims_surrounding_whitespace() {
    // A path with a leading space never matches the file the parent writes, so on
    // Windows every reload would silently stall the full budget and hard-kill.
    assert_eq!(
        external_shutdown_path_from(Some(std::ffi::OsStr::new("  /tmp/autumn-stop  "))),
        Some(std::path::PathBuf::from("/tmp/autumn-stop"))
    );
}

#[tokio::test]
async fn external_shutdown_signal_ignores_a_directory_at_the_path() {
    // `metadata()` succeeds on a directory. If existence alone were the
    // test, pointing the variable at a directory would drain the app on
    // every boot — bind, drain, exit 0 — which under a supervisor is a
    // restart loop that reports success on every iteration.
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("not-a-signal");
    std::fs::create_dir(&path).unwrap();

    let resolved = tokio::time::timeout(
        std::time::Duration::from_millis(400),
        external_shutdown_signal(Some(path)),
    )
    .await;
    assert!(resolved.is_err(), "a directory must not count as a signal");
}

#[test]
fn external_shutdown_path_uses_the_env_value_verbatim() {
    assert_eq!(
        external_shutdown_path_from(Some(std::ffi::OsStr::new("/tmp/autumn-stop"))),
        Some(std::path::PathBuf::from("/tmp/autumn-stop"))
    );
}

#[tokio::test]
async fn external_shutdown_signal_never_resolves_without_a_path() {
    // Not configured must mean "never drains" — not "drains immediately",
    // which would take down every app that does not opt in.
    let pending = tokio::time::timeout(
        std::time::Duration::from_millis(300),
        external_shutdown_signal(None),
    )
    .await;
    assert!(
        pending.is_err(),
        "an unconfigured signal must never resolve"
    );
}

#[tokio::test]
async fn external_shutdown_signal_resolves_when_the_file_appears() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("dev-shutdown.signal");

    let writer_path = path.clone();
    let writer = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        std::fs::write(&writer_path, b"stop").unwrap();
    });

    let signalled = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        external_shutdown_signal(Some(path)),
    )
    .await;
    assert!(signalled.is_ok(), "writing the file must drain the app");
    writer.await.unwrap();
}

#[tokio::test]
async fn external_shutdown_signal_resolves_immediately_when_present_at_boot() {
    // `autumn dev` removes a stale file before spawning, but a crashed
    // parent can leave one behind; resolving immediately is the safe
    // direction — the app exits gracefully rather than ignoring a stop.
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("dev-shutdown.signal");
    std::fs::write(&path, b"stop").unwrap();

    let signalled = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        external_shutdown_signal(Some(path)),
    )
    .await;
    assert!(
        signalled.is_ok(),
        "a file present at boot must drain the app"
    );
}

#[test]
fn external_shutdown_env_var_is_the_name_the_cli_writes() {
    // `autumn-cli` mirrors this constant; a rename on either side silently breaks
    // the dev loop.
    assert_eq!(SHUTDOWN_SIGNAL_FILE_ENV, "AUTUMN_SHUTDOWN_SIGNAL_FILE");
}

#[tokio::test]
async fn canary_rollback_signal_resolves_when_flag_newly_written() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("canary-rollback.json");

    let writer_path = path.clone();
    let writer = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        crate::canary::CanaryState::write_rollback_flag(
            &writer_path,
            &crate::canary::RollbackSignal::default(),
        )
        .unwrap();
    });

    let signalled = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        canary_rollback_signal(
            &crate::canary::CanaryState::new(crate::canary::CANARY),
            &path,
        ),
    )
    .await;
    assert!(signalled.is_ok(), "rollback signal should resolve");
    writer.await.unwrap();
}

#[tokio::test]
async fn canary_rollback_signal_resolves_immediately_when_flag_present_at_boot() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("canary-rollback.json");
    // A rollback flag is sticky across restarts: present at boot must trigger
    // again so a supervisor restart cannot rejoin a rolled-back replica.
    crate::canary::CanaryState::write_rollback_flag(
        &path,
        &crate::canary::RollbackSignal::default(),
    )
    .unwrap();

    let signalled = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        canary_rollback_signal(
            &crate::canary::CanaryState::new(crate::canary::CANARY),
            &path,
        ),
    )
    .await;
    assert!(
        signalled.is_ok(),
        "a flag present at boot must trigger rollback (sticky across restarts)"
    );
}

#[tokio::test(start_paused = true)]
async fn canary_rollback_signal_never_resolves_outside_the_canary_cohort() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("canary-rollback.json");
    crate::canary::CanaryState::write_rollback_flag(
        &path,
        &crate::canary::RollbackSignal::default(),
    )
    .unwrap();

    for label in [crate::canary::STABLE, "v2"] {
        let signalled = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            canary_rollback_signal(&crate::canary::CanaryState::new(label), &path),
        )
        .await;
        assert!(signalled.is_err(), "a {label} replica must ignore the flag");
    }
}

// Postgres only: SQLite refuses a distinct `replica_url` at config validation and at
// topology build. Gated rather than rewritten, so no test asserts a refused config.
#[cfg(not(feature = "sqlite"))]
#[cfg(feature = "db")]
#[test]
fn build_state_applies_replica_fallback_policy_to_read_routing() {
    let mut config = AutumnConfig::default();
    config.database.primary_url = Some("postgres://localhost/primary".to_owned());
    config.database.primary_pool_size = Some(5);
    config.database.replica_url = Some("postgres://localhost/replica".to_owned());
    config.database.replica_pool_size = Some(2);
    config.database.replica_fallback = crate::config::ReplicaFallback::Primary;
    let topology = crate::db::create_topology(&config.database)
        .expect("topology should build")
        .expect("database should be configured");

    let state = build_state(
        &config,
        Some(&topology),
        None,
        #[cfg(feature = "ws")]
        None,
    );
    state
        .probes()
        .mark_replica_unready("replica migrations lag primary");

    assert_eq!(state.read_pool().expect("read pool").status().max_size, 5);
}

#[test]
fn build_state_exposes_resolved_process_role() {
    use crate::config::ProcessRole;

    // The default is the combined role: HTTP and workers in one process.
    let mut config = AutumnConfig::default();
    let state = build_state(
        &config,
        #[cfg(feature = "db")]
        None,
        #[cfg(feature = "db")]
        None,
        #[cfg(feature = "ws")]
        None,
    );
    assert_eq!(state.role().base(), ProcessRole::Combined);
    assert_eq!(state.role().name(), "combined");
    assert_eq!(state.capabilities(), ProcessRole::Combined.capabilities());

    // `state.role()` goes through the same resolution that gates the job runtime.
    config.role = ProcessRole::Worker.into();
    let state = build_state(
        &config,
        #[cfg(feature = "db")]
        None,
        #[cfg(feature = "db")]
        None,
        #[cfg(feature = "ws")]
        None,
    );
    assert_eq!(state.role().base(), ProcessRole::Worker);
    assert_eq!(
        state.capabilities(),
        config.resolve_role().expect("worker").capabilities()
    );
    assert!(state.capabilities().job_workers);
    assert!(!state.capabilities().serves_http);
}

/// A config with `[roles.<name>]` presets and the given role and jobs backend.
fn named_role_config_3543(role: &str, backend: &str) -> AutumnConfig {
    let toml = format!(
        "role = \"{role}\"\n[jobs]\nbackend = \"{backend}\"\n\
             [roles.critical]\nbase = \"worker\"\npin = [\"critical\"]\nscheduler = false\n\
             [roles.api]\nbase = \"web\"\n\
             [roles.marketing]\nbase = \"combined\"\n"
    );
    toml::from_str(&toml).expect("named role config")
}

#[test]
fn build_state_exposes_named_role() {
    let config = named_role_config_3543("critical", "postgres");
    let state = build_state(
        &config,
        #[cfg(feature = "db")]
        None,
        #[cfg(feature = "db")]
        None,
        #[cfg(feature = "ws")]
        None,
    );
    assert_eq!(state.role().name(), "critical");
    assert_eq!(state.role().base(), crate::config::ProcessRole::Worker);
    assert!(state.capabilities().job_workers);
    assert!(!state.capabilities().scheduler);
    assert!(!state.capabilities().serves_http);
}

/// The durable-backend guard reads the base of a named role.
#[test]
fn durable_backend_guard_fires_for_named_split_roles_on_local() {
    for role in ["critical", "api"] {
        let config = named_role_config_3543(role, "local");
        let err = validate_config_preconditions(&config, &[])
            .expect_err("a named web/worker role on local must not boot");
        assert!(err.contains(role), "{role}: {err}");
        assert!(err.contains("durable jobs backend"), "{role}: {err}");
        for backend in ["postgres", "redis", "sqlite"] {
            let config = named_role_config_3543(role, backend);
            validate_config_preconditions(&config, &[])
                .unwrap_or_else(|err| panic!("{role} on {backend}: {err}"));
        }
    }
    // A combined base enqueues and drains in one process.
    let config = named_role_config_3543("marketing", "local");
    validate_config_preconditions(&config, &[]).expect("combined base on local");
}

/// A `combined` preset with no job workers counts as split: it enqueues
/// into a queue that it does not drain.
#[test]
fn durable_backend_guard_fires_for_a_non_draining_combined_preset() {
    for body in ["job_workers = false", "pin = []"] {
        let toml = format!(
            "role = \"api\"\n[jobs]\nbackend = \"local\"\n[roles.api]\nbase = \"combined\"\n{body}\n"
        );
        let config: AutumnConfig = toml::from_str(&toml).expect("config");
        let err = validate_config_preconditions(&config, &[]).expect_err(body);
        assert!(err.contains("api (base combined)"), "{body}: {err}");
    }
}

/// The job runtime gets the preset `pin` and `workers`.
#[test]
fn role_job_config_applies_the_preset() {
    let config = named_role_config_3543("critical", "postgres");
    let role = config.resolve_role().expect("critical");
    let mut jobs = config.jobs;
    jobs.pin = vec!["bulk".to_owned()];
    assert_eq!(
        role_job_config(&role, &jobs).pin,
        vec!["critical".to_owned()]
    );
    let builtin = crate::config::Role::from(crate::config::ProcessRole::Worker);
    assert_eq!(
        role_job_config(&builtin, &jobs).pin,
        vec!["bulk".to_owned()]
    );

    // The server boot passes that config to the job runtime.
    let source = app_source().replace("\r\n", "\n");
    let boot = "let role_jobs = role_job_config(state.role(), &config.jobs);\n        \
                    if let Err(error) = initialize_job_runtime(\n            jobs,\n            \
                    &state,\n            &server_shutdown,\n            &role_jobs,";
    assert!(
        source.contains(boot),
        "the server boot must pass the preset job config"
    );
}

/// The file-backed `SQLite` guard reads the base of a named role.
#[test]
fn file_backed_sqlite_guard_fires_for_named_split_roles() {
    for role in ["critical", "api"] {
        let mut config = named_role_config_3543(role, "sqlite");
        config.database.url = Some("sqlite::memory:".to_owned());
        let err = validate_config_preconditions(&config, &[])
            .expect_err("an in-memory SQLite split role must not boot");
        assert!(err.contains(role), "{role}: {err}");
        assert!(err.contains("FILE-backed"), "{role}: {err}");
    }
    let mut config = named_role_config_3543("marketing", "sqlite");
    config.database.url = Some("sqlite::memory:".to_owned());
    validate_config_preconditions(&config, &[]).expect("combined base");
}

/// An undeclared role stops the boot, as an unknown built-in does.
#[test]
fn undeclared_named_role_fails_preconditions() {
    let config = named_role_config_3543("critcal", "postgres");
    let err = validate_config_preconditions(&config, &[]).expect_err("typo");
    assert!(err.contains("critcal"), "{err}");
}

// Postgres only: SQLite refuses a distinct `replica_url` at config validation and at
// topology build. Gated rather than rewritten, so no test asserts a refused config.
#[cfg(not(feature = "sqlite"))]
#[cfg(feature = "db")]
#[tokio::test]
async fn custom_pool_provider_preserves_configured_replica_topology() {
    struct PassthroughPoolProvider;

    impl crate::db::DatabasePoolProvider for PassthroughPoolProvider {
        async fn create_pool(
            &self,
            config: &crate::config::DatabaseConfig,
        ) -> Result<
            Option<diesel_async::pooled_connection::deadpool::Pool<crate::db::RuntimeConnection>>,
            crate::db::PoolError,
        > {
            crate::db::create_pool(config)
        }
    }

    let mut config = AutumnConfig::default();
    config.database.primary_url = Some("postgres://localhost/primary".to_owned());
    config.database.primary_pool_size = Some(5);
    config.database.replica_url = Some("postgres://localhost/replica".to_owned());
    config.database.replica_pool_size = Some(2);
    config.database.replica_fallback = crate::config::ReplicaFallback::FailReadiness;
    let AppBuilder {
        pool_provider_factory,
        ..
    } = app().with_pool_provider(PassthroughPoolProvider);

    let database = setup_database(
        &config,
        Vec::new(),
        pool_provider_factory,
        None,
        None,
        false,
        RepositoryCommitHookQueueMigrationMode::Runtime,
    )
    .await
    .expect("custom provider should build database topology");
    let topology = database.topology.expect("database should be configured");

    assert_eq!(topology.primary().status().max_size, 5);
    assert_eq!(
        topology
            .replica()
            .expect("custom provider should create replica pool")
            .status()
            .max_size,
        2
    );

    let state = build_state(
        &config,
        Some(&topology),
        None,
        #[cfg(feature = "ws")]
        None,
    );
    state
        .probes()
        .mark_replica_connection_unready("replica connection failed");

    assert!(state.read_pool().is_none());
    let (status, _) = crate::probe::readiness_response(&state).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

// A handler that holds a control connection needs a second one for the directory
// lookup, so a pool of one is refused at boot.
#[cfg(not(feature = "sqlite"))]
#[tokio::test]
async fn directory_routing_needs_two_control_connections() {
    use super::database::{DirectoryListener, resolve_shard_set};

    let resolve = async |pool_size| {
        let mut config = AutumnConfig::default();
        config.database.primary_url = Some(crate::test_urls::primary("control"));
        config.database.pool_size = pool_size;
        config.database.shards = vec![crate::config::ShardConfig {
            name: "shard0".to_owned(),
            primary_url: crate::test_urls::primary("shard0"),
            ..Default::default()
        }];
        let topology = crate::db::create_topology(&config.database)
            .expect("lazy pools build")
            .expect("a URL is set");
        resolve_shard_set(
            &config,
            None,
            None,
            DirectoryRouting::Enabled,
            DirectoryListener::Skip,
            Some(&topology),
        )
        .await
        .map(|set| set.expect("one shard is configured").iter().count())
    };

    let error = resolve(1).await.expect_err("one connection can deadlock");
    assert!(error.contains("at least 2"), "{error}");
    assert_eq!(resolve(2).await, Ok(1));
}

// A custom provider can build a SQLite pool without the built-in factories, so
// `setup_database` enforces the `statement_timeout` guard at dispatch. It runs only for
// an established pool: `Ok(None)` is the supported no-database mode and must still boot.
// `setup_database` and the guard are crate-private, so only a unit test reaches them.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn custom_pool_provider_with_established_sqlite_pool_fails_closed_on_statement_timeout() {
    struct RealSqlitePoolProvider;

    impl crate::db::DatabasePoolProvider for RealSqlitePoolProvider {
        async fn create_pool(
            &self,
            config: &crate::config::DatabaseConfig,
        ) -> Result<
            Option<diesel_async::pooled_connection::deadpool::Pool<crate::db::RuntimeConnection>>,
            crate::db::PoolError,
        > {
            // Drop the timeout so the built-in `create_pool` guard does not fire here:
            // the provider returns a live pool that ignores it, which dispatch must catch.
            let mut relaxed = config.clone();
            relaxed.statement_timeout = None;
            crate::db::create_pool(&relaxed)
        }
    }

    let mut config = AutumnConfig::default();
    config.database.primary_url = Some("sqlite::memory:".to_owned());
    config.database.statement_timeout = Some(std::time::Duration::from_secs(30));
    let AppBuilder {
        pool_provider_factory,
        shard_provider_factory,
        ..
    } = app().with_pool_provider(RealSqlitePoolProvider);

    let Err(err) = setup_database(
        &config,
        Vec::new(),
        pool_provider_factory,
        shard_provider_factory,
        None,
        false,
        RepositoryCommitHookQueueMigrationMode::Runtime,
    )
    .await
    else {
        panic!("sqlite + statement_timeout must fail closed once the provider establishes a pool");
    };
    assert!(
        err.contains("database.statement_timeout") && err.contains("SQLite"),
        "dispatch guard error must name the config key and SQLite, got: {err}"
    );
}

// No-database mode (`Ok(None)`) boots with a nonzero `statement_timeout`: there is no
// statement to bound.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn custom_pool_provider_no_database_mode_boots_with_statement_timeout() {
    struct NoDatabaseProvider;

    impl crate::db::DatabasePoolProvider for NoDatabaseProvider {
        async fn create_pool(
            &self,
            _config: &crate::config::DatabaseConfig,
        ) -> Result<
            Option<diesel_async::pooled_connection::deadpool::Pool<crate::db::RuntimeConnection>>,
            crate::db::PoolError,
        > {
            Ok(None)
        }
    }

    let mut config = AutumnConfig::default();
    // The provider's `Ok(None)` wins over a configured URL.
    config.database.primary_url = Some("sqlite::memory:".to_owned());
    config.database.statement_timeout = Some(std::time::Duration::from_secs(30));
    let AppBuilder {
        pool_provider_factory,
        shard_provider_factory,
        ..
    } = app().with_pool_provider(NoDatabaseProvider);

    let bootstrap = setup_database(
        &config,
        Vec::new(),
        pool_provider_factory,
        shard_provider_factory,
        None,
        false,
        RepositoryCommitHookQueueMigrationMode::Runtime,
    )
    .await
    .expect("no-database provider must boot even with a nonzero statement_timeout");
    assert!(
        bootstrap.topology.is_none(),
        "no-database mode must yield no control topology"
    );
    assert!(
        bootstrap.shards.is_none(),
        "no-database mode must yield no shard set"
    );
}

// Only the two Postgres-only shard tests use this fixture.
#[cfg(all(feature = "db", not(feature = "sqlite")))]
fn sharded_test_config() -> AutumnConfig {
    let mut config = AutumnConfig::default();
    config.database.primary_url = Some("postgres://localhost/control".to_owned());
    config.database.shards = vec![
        crate::config::ShardConfig {
            name: "shard0".to_owned(),
            primary_url: "postgres://localhost/shard0".to_owned(),
            slots: Some(vec![crate::config::SlotSpec::Range("0-8191".to_owned())]),
            replica_url: None,
            primary_pool_size: Some(3),
            replica_pool_size: None,
            replica_fallback: None,
        },
        crate::config::ShardConfig {
            name: "shard1".to_owned(),
            primary_url: "postgres://localhost/shard1".to_owned(),
            slots: Some(vec![crate::config::SlotSpec::Range(
                "8192-16383".to_owned(),
            )]),
            replica_url: Some("postgres://localhost/shard1_ro".to_owned()),
            primary_pool_size: None,
            replica_pool_size: Some(2),
            replica_fallback: None,
        },
    ];
    config
}

// Postgres only: SQLite refuses a distinct `replica_url` at config validation and at
// topology build. Gated rather than rewritten, so no test asserts a refused config.
#[cfg(not(feature = "sqlite"))]
#[cfg(feature = "db")]
#[tokio::test]
async fn setup_database_builds_shard_set_from_config() {
    let config = sharded_test_config();

    let database = setup_database(
        &config,
        Vec::new(),
        None,
        None,
        None,
        false,
        RepositoryCommitHookQueueMigrationMode::Runtime,
    )
    .await
    .expect("sharded config should bootstrap");

    assert!(database.topology.is_some(), "control role configured");
    let shards = database.shards.expect("shards configured");
    assert_eq!(shards.len(), 2);
    assert_eq!(
        shards
            .by_name("shard0")
            .expect("shard0")
            .primary_pool()
            .status()
            .max_size,
        3
    );
    assert_eq!(
        shards
            .by_name("shard1")
            .expect("shard1")
            .replica_pool()
            .expect("shard1 replica")
            .status()
            .max_size,
        2
    );

    let state = build_state(
        &config,
        database.topology.as_ref(),
        Some(shards),
        #[cfg(feature = "ws")]
        None,
    );
    let state_shards = state.shards().expect("state should expose shards");
    assert_eq!(state_shards.len(), 2);
    let routed = state_shards.route("tenant-1").await.expect("route");
    assert!(["shard0", "shard1"].contains(&routed.name()));
}

// Postgres only: SQLite refuses a distinct `replica_url` at config validation and at
// topology build. Gated rather than rewritten, so no test asserts a refused config.
#[cfg(not(feature = "sqlite"))]
#[cfg(feature = "db")]
#[tokio::test]
async fn custom_pool_provider_builds_shard_topologies() {
    struct CountingProvider(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    impl crate::db::DatabasePoolProvider for CountingProvider {
        async fn create_pool(
            &self,
            config: &crate::config::DatabaseConfig,
        ) -> Result<
            Option<diesel_async::pooled_connection::deadpool::Pool<crate::db::RuntimeConnection>>,
            crate::db::PoolError,
        > {
            crate::db::create_pool(config)
        }

        async fn create_shard_topology(
            &self,
            shard: &crate::config::ShardConfig,
            defaults: &crate::config::DatabaseConfig,
        ) -> Result<crate::db::DatabaseTopology, crate::db::PoolError> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            crate::db::create_shard_topology(shard, defaults)
        }
    }

    let config = sharded_test_config();
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let AppBuilder {
        pool_provider_factory,
        shard_provider_factory,
        ..
    } = app().with_pool_provider(CountingProvider(calls.clone()));

    let database = setup_database(
        &config,
        Vec::new(),
        pool_provider_factory,
        shard_provider_factory,
        None,
        false,
        RepositoryCommitHookQueueMigrationMode::Runtime,
    )
    .await
    .expect("provider should build shard topologies");

    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert_eq!(database.shards.expect("shards").len(), 2);
}

#[cfg(feature = "db")]
#[test]
fn repository_commit_hook_worker_starts_after_job_runtime_initialization() {
    let source = app_source().replace("\r\n", "\n");
    let server_init = "initialize_job_runtime(
            jobs,
            &state,
            &server_shutdown,";
    let server_worker = "start_repository_commit_hook_worker(\n                pool,\n                server_shutdown.child_token(),\n            );";
    let task_init = "initialize_job_runtime(jobs, &state, &task_shutdown, &config.jobs, true)";
    let task_worker = "start_repository_commit_hook_worker(\n                pool,\n                task_shutdown.child_token(),\n            );";

    assert!(
        source
            .find(server_init)
            .expect("normal server path should initialize jobs")
            < source
                .find(server_worker)
                .expect("normal server path should start repository hook worker"),
        "normal server startup must initialize jobs before repository commit hooks can enqueue them"
    );
    assert!(
        source
            .find(task_init)
            .expect("task runner path should initialize jobs")
            < source
                .find(task_worker)
                .expect("task runner path should start repository hook worker"),
        "task runner startup must initialize jobs before repository commit hooks can enqueue them"
    );
}

#[cfg(feature = "db")]
#[test]
fn repository_commit_hook_workers_are_gated_on_worker_role() {
    // A web replica must not claim or run hook rows. The primary-pool and
    // shard workers both read the `commit_hooks` capability.
    let source = app_source().replace("\r\n", "\n");
    let primary_gate =
        "if capabilities.commit_hooks\n            && let Some(pool) = state.pool().cloned()";
    let shard_gate =
        "if capabilities.commit_hooks\n            && let Some(shards) = state.shards()";
    assert_eq!(
        source.matches(primary_gate).count(),
        2,
        "the Postgres and SQLite primary-pool hook workers must read capabilities.commit_hooks"
    );
    assert!(
        source.contains(shard_gate),
        "shard commit-hook workers must read capabilities.commit_hooks"
    );
}

/// The legacy all-in-one predicate. Built at run time so that this test
/// does not match itself.
fn legacy_worker_predicate() -> String {
    ["runs", "_workers"].concat()
}

/// Each line of `source` that names the legacy predicate, as
/// `(line number, trimmed line)`.
fn legacy_worker_predicate_lines(source: &str) -> Vec<(usize, String)> {
    let legacy = legacy_worker_predicate();
    source
        .lines()
        .enumerate()
        .filter(|(_, line)| line.contains(legacy.as_str()))
        .map(|(index, line)| (index + 1, line.trim().to_owned()))
        .collect()
}

/// Issue #3542: each subsystem names its own capability. A new gate on the
/// legacy predicate fails here. Use a field of `RoleCapabilities`.
#[test]
fn app_rs_has_no_gate_on_the_legacy_worker_predicate() {
    let hits = legacy_worker_predicate_lines(&app_source());
    assert!(
        hits.is_empty(),
        "app.rs must not read `{}`. Gate on a `RoleCapabilities` field \
             (`state.capabilities().<field>`) instead. Found: {hits:?}",
        legacy_worker_predicate()
    );
}

/// The guard above finds a gate in each form a new one can take.
#[test]
fn legacy_worker_predicate_guard_finds_an_injected_gate() {
    let legacy = legacy_worker_predicate();
    let source = format!(
        "fn boot() {{\n    if role.{legacy}() {{}}\n    let on = \
             state.role().{legacy}();\n    let f = ProcessRole::{legacy};\n}}\n"
    );
    let hits = legacy_worker_predicate_lines(&source);
    assert_eq!(
        hits.iter().map(|(line, _)| *line).collect::<Vec<_>>(),
        [2, 3, 4]
    );
    assert!(legacy_worker_predicate_lines("if caps.job_workers {}").is_empty());
}

/// Issue #3542: each background subsystem reads its own field. Each gate
/// is joined from two parts at run time, so it does not match this test.
/// The restore check gate is in the fleet replication installer.
#[test]
fn each_background_subsystem_reads_its_own_capability() {
    let source = app_source().replace("\r\n", "\n");
    let installer = include_str!("../fleet/replication.rs").replace("\r\n", "\n");
    let gates: [(&str, [&str; 2], usize); 6] = [
        (
            "job workers",
            ["capabilities.", "job_workers,\n        ) {"],
            1,
        ),
        ("outbox relay", ["if capabilities.", "outbox_relay {"], 1),
        (
            "scheduler and retention",
            [
                "scheduled_tasks_for_capabilities(",
                "tasks, &retention_task_names, capabilities)",
            ],
            1,
        ),
        (
            "repository retention names",
            [
                "append_retention_tasks(\n            &mut tasks,\n            &mut ",
                "retention_task_names,\n            crate::retention::collect_retention_tasks(),",
            ],
            1,
        ),
        (
            "framework retention names",
            [
                "append_retention_tasks(&mut tasks, &mut ",
                "retention_task_names, retention_tasks);",
            ],
            1,
        ),
        (
            "fleet sweeper relay",
            ["relay: state.capabilities().", "fleet_relay,"],
            1,
        ),
    ];
    for (subsystem, [head, tail], expected) in gates {
        let gate = [head, tail].concat();
        assert_eq!(
            source.matches(gate.as_str()).count(),
            expected,
            "the {subsystem} gate must read its own capability: `{gate}`"
        );
    }
    let restore_check = ["if state.capabilities().", "restore_check {"].concat();
    assert_eq!(
        installer.matches(restore_check.as_str()).count(),
        1,
        "the restore check gate must read its own capability: `{restore_check}`"
    );
}

// The boot records the name of each framework retention sweep, so the
// `retention` capability gates it.
#[cfg(feature = "data-retention")]
#[test]
fn append_retention_tasks_records_each_framework_sweep() {
    let config = crate::config::RetentionConfig {
        job_history: Some("90d".to_owned()),
        audit_archives: Some("400d".to_owned()),
        ..Default::default()
    };
    let sweeps = crate::data_retention::framework_retention_tasks(&config);
    assert_eq!(sweeps.len(), 2);

    let mut tasks = vec![named_task("nightly-report")];
    let mut names = Vec::new();
    super::append_retention_tasks(&mut tasks, &mut names, sweeps);
    assert_eq!(
        names,
        [
            crate::data_retention::RETENTION_SWEEP_TASK_NAME,
            crate::data_retention::RETENTION_ARCHIVE_TASK_NAME,
        ]
    );
    assert_eq!(task_names(&tasks)[1..], names);

    let mut scheduler_only = crate::config::ProcessRole::Worker.capabilities();
    scheduler_only.retention = false;
    let kept = super::scheduled_tasks_for_capabilities(tasks, &names, scheduler_only);
    assert_eq!(task_names(&kept), ["nightly-report"]);
}

fn named_task(name: &str) -> crate::task::TaskInfo {
    crate::task::TaskInfo {
        name: name.to_owned(),
        schedule: crate::task::Schedule::FixedDelay(std::time::Duration::from_secs(60)),
        coordination: crate::task::TaskCoordination::Fleet,
        handler: |_| Box::pin(async { Ok(()) }),
    }
}

fn task_names(tasks: &[crate::task::TaskInfo]) -> Vec<&str> {
    tasks.iter().map(|task| task.name.as_str()).collect()
}

fn mixed_tasks() -> Vec<crate::task::TaskInfo> {
    vec![
        named_task("nightly-report"),
        named_task("retention-sweep-posts"),
        named_task("autumn-retention-sweep"),
        named_task("cache-warm"),
    ]
}

fn retention_names() -> Vec<String> {
    vec![
        "retention-sweep-posts".to_owned(),
        "autumn-retention-sweep".to_owned(),
    ]
}

#[test]
fn scheduled_tasks_for_built_in_roles_match_the_legacy_gate() {
    use crate::config::ProcessRole;
    for role in [ProcessRole::Combined, ProcessRole::Worker] {
        let caps = role.capabilities();
        let kept = super::scheduled_tasks_for_capabilities(mixed_tasks(), &retention_names(), caps);
        assert_eq!(
            task_names(&kept),
            task_names(&mixed_tasks()),
            "role {} keeps every task, in order",
            role.as_str()
        );
    }
    let kept = super::scheduled_tasks_for_capabilities(
        mixed_tasks(),
        &retention_names(),
        ProcessRole::Web.capabilities(),
    );
    assert!(kept.is_empty(), "the web role runs no scheduled task");
}

#[test]
fn scheduled_tasks_split_retention_from_the_scheduler() {
    let mut scheduler_only = crate::config::ProcessRole::Combined.capabilities();
    scheduler_only.retention = false;
    let kept =
        super::scheduled_tasks_for_capabilities(mixed_tasks(), &retention_names(), scheduler_only);
    assert_eq!(task_names(&kept), ["nightly-report", "cache-warm"]);

    let mut retention_only = crate::config::ProcessRole::Combined.capabilities();
    retention_only.scheduler = false;
    let kept =
        super::scheduled_tasks_for_capabilities(mixed_tasks(), &retention_names(), retention_only);
    assert_eq!(
        task_names(&kept),
        ["retention-sweep-posts", "autumn-retention-sweep"]
    );
}

#[test]
fn scheduled_tasks_without_retention_names_treat_every_task_as_scheduled() {
    let mut scheduler_only = crate::config::ProcessRole::Worker.capabilities();
    scheduler_only.retention = false;
    let kept = super::scheduled_tasks_for_capabilities(mixed_tasks(), &[], scheduler_only);
    assert_eq!(task_names(&kept), task_names(&mixed_tasks()));
}

/// `key_exchange = "post_quantum_only"` reaches the listener: a classical
/// client is refused, and a hybrid client gets `X25519MLKEM768`.
#[cfg(feature = "tls")]
#[tokio::test]
async fn a_post_quantum_only_listener_refuses_a_classical_client() {
    use crate::tls_provider::test_support::{handshake_group, test_client};
    use rustls::crypto::aws_lc_rs::kx_group;
    async fn listen(
        key_exchange: crate::config::KeyExchange,
    ) -> std::sync::Arc<rustls::ServerConfig> {
        let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/tls");
        let cfg = crate::config::TlsConfig {
            cert_path: Some(fixtures.join("localhost.cert.pem")),
            key_path: Some(fixtures.join("localhost.key.pem")),
            key_exchange,
            ..crate::config::TlsConfig::empty_for_env()
        };
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (_, _, _, parts) =
            build_tls_listener(tcp, &cfg, tokio_util::sync::CancellationToken::new())
                .expect("listener builds");
        parts.tcp_config().expect("config builds")
    }
    let classical = std::sync::Arc::new(rustls::crypto::CryptoProvider {
        kx_groups: vec![kx_group::X25519, kx_group::SECP256R1],
        ..rustls::crypto::aws_lc_rs::default_provider()
    });

    let strict = listen(crate::config::KeyExchange::PostQuantumOnly).await;
    let refused = handshake_group(test_client(classical.clone(), &[]), strict.clone());
    assert!(refused.is_err(), "{refused:?}");
    let group = handshake_group(test_client(crate::tls::crypto_provider(), &[]), strict)
        .expect("a hybrid client connects");
    assert_eq!(group, rustls::NamedGroup::X25519MLKEM768);

    let hybrid = listen(crate::config::KeyExchange::Hybrid).await;
    let group = handshake_group(test_client(classical, &[]), hybrid)
        .expect("the default keeps classical clients");
    assert_eq!(group, rustls::NamedGroup::X25519);
}

#[cfg(feature = "http3")]
fn http3_test_parts() -> crate::tls::ServerTlsParts {
    let provider = crate::tls::crypto_provider();
    let key = crate::tls::certified_key_from_pem(
        include_bytes!("../../tests/fixtures/tls/localhost.cert.pem"),
        include_bytes!("../../tests/fixtures/tls/localhost.key.pem"),
        &provider,
    )
    .expect("fixture pair loads");
    crate::tls::ServerTlsParts {
        provider,
        resolver: std::sync::Arc::new(crate::tls::ReloadableCertResolver::new(key)),
        client_verifier: None,
    }
}

#[cfg(feature = "http3")]
fn http3_test_config(port: Option<u16>) -> AutumnConfig {
    let mut config: AutumnConfig = toml::from_str(
        "[server.tls]\ncert_path = \"c.pem\"\nkey_path = \"k.pem\"\n\
             [server.http3]\nenabled = true\nalt_svc_max_age = 60\n",
    )
    .expect("config parses");
    config.server.http3.port = port;
    config
}

/// Without `[server.http3].port`, the UDP port is the TCP port, and
/// `Alt-Svc` names the port that was bound.
#[cfg(feature = "http3")]
#[tokio::test]
async fn http3_binds_the_tcp_port_and_advertises_it() {
    let tcp = std::net::TcpListener::bind("127.0.0.1:0").expect("bind TCP");
    let tcp_addr = tcp.local_addr().expect("TCP addr");
    let (listener, alt_svc) =
        bind_http3_listener(&http3_test_config(None), tcp_addr, &http3_test_parts())
            .expect("h3 binds beside TCP");
    let udp = listener.local_addr().expect("UDP addr");
    assert_eq!(udp.ip(), tcp_addr.ip());
    assert_eq!(
        udp.port(),
        tcp_addr.port(),
        "UDP shares the TCP port number"
    );
    let advertised = format!("{alt_svc:?}");
    assert!(
        advertised.contains(&format!("h3=\\\":{}\\\"; ma=60", udp.port())),
        "{advertised}"
    );
}

/// h3 binds only when it is enabled and a TLS listener is bound on TCP.
#[cfg(feature = "http3")]
#[tokio::test]
async fn http3_binds_at_boot_only_when_enabled_with_tls() {
    let tcp = std::net::TcpListener::bind("127.0.0.1:0").expect("bind TCP");
    let addr = tcp.local_addr().expect("TCP addr");
    let mut off = http3_test_config(None);
    off.server.http3.enabled = false;
    assert!(
        bind_http3_at_boot(&off, Some(http3_test_parts()), Some(addr))
            .expect("no error")
            .is_none(),
        "h3 off binds nothing"
    );
    let on = http3_test_config(None);
    assert!(
        bind_http3_at_boot(&on, None, Some(addr))
            .expect("no error")
            .is_none(),
        "no TLS listener, no h3"
    );
    assert!(
        bind_http3_at_boot(&on, Some(http3_test_parts()), None)
            .expect("no error")
            .is_none(),
        "no TCP address, no h3"
    );
    assert!(
        bind_http3_at_boot(&on, Some(http3_test_parts()), Some(addr))
            .expect("binds")
            .is_some()
    );
}

/// The drain waits for the h3 task whatever way it ends, and never panics.
#[cfg(feature = "http3")]
#[tokio::test]
async fn the_drain_waits_for_the_http3_task_however_it_ends() {
    await_http3_task(None).await;
    await_http3_task(Some(tokio::spawn(async { Ok(()) }))).await;
    await_http3_task(Some(tokio::spawn(async {
        Err(std::io::Error::other("listener failed"))
    })))
    .await;
    let panicked = tokio::spawn(async {
        panic!("listener task panicked");
        #[allow(unreachable_code)]
        Ok(())
    });
    await_http3_task(Some(panicked)).await;
}

/// h3 requests get `server.shutdown_timeout_secs` to finish on shutdown, as
/// TCP requests do.
#[cfg(feature = "http3")]
#[tokio::test]
async fn http3_drain_grace_is_the_shutdown_timeout() {
    let mut config = http3_test_config(None);
    config.server.shutdown_timeout_secs = 17;
    let tcp = std::net::TcpListener::bind("127.0.0.1:0").expect("bind TCP");
    let (listener, _) = bind_http3_listener(
        &config,
        tcp.local_addr().expect("TCP addr"),
        &http3_test_parts(),
    )
    .expect("h3 binds");
    assert_eq!(
        listener.settings().drain_grace,
        std::time::Duration::from_secs(17)
    );
}

/// `[server.http3].port` replaces the TCP port, and `Alt-Svc` follows it.
#[cfg(feature = "http3")]
#[tokio::test]
async fn http3_binds_the_configured_port() {
    let probe = std::net::UdpSocket::bind("127.0.0.1:0").expect("probe a free UDP port");
    let port = probe.local_addr().expect("probe addr").port();
    drop(probe);
    let tcp_addr: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
    let (listener, alt_svc) = bind_http3_listener(
        &http3_test_config(Some(port)),
        tcp_addr,
        &http3_test_parts(),
    )
    .expect("h3 binds the configured port");
    assert_eq!(listener.local_addr().expect("UDP addr").port(), port);
    assert!(format!("{alt_svc:?}").contains(&format!(":{port}")));
}

/// A UDP port that is taken fails the boot with a message that names it.
#[cfg(feature = "http3")]
#[tokio::test]
async fn http3_bind_failure_names_the_address() {
    let taken = std::net::UdpSocket::bind("127.0.0.1:0").expect("hold a UDP port");
    let port = taken.local_addr().expect("held addr").port();
    let tcp_addr: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
    let err = bind_http3_listener(
        &http3_test_config(Some(port)),
        tcp_addr,
        &http3_test_parts(),
    )
    .expect_err("the port is taken");
    assert!(err.contains(&port.to_string()), "{err}");
}

/// h3 must serve the serve-boundary service (`TrustedProxiesLayer` around
/// `MethodOverrideLayer`), not the bare router. Without it, `_method=PUT`
/// breaks and forwarded headers are not resolved over h3. `Alt-Svc` must go
/// on the TCP service only, after the h3 clone.
#[test]
fn http3_serves_the_serve_boundary_service_and_tcp_advertises_it() {
    let source = app_source().replace("\r\n", "\n");
    let server_start = source
        .find("pub async fn run(self)")
        .expect("normal server path should exist");
    let build_mode_start = source
        .find("async fn run_build_mode(self)")
        .expect("static build path should follow server path");
    let server_source = &source[server_start..build_mode_start];
    let boundary = server_source
        .find(
            "&crate::security::TrustedProxiesLayer::from_config(&config.security.trusted_proxies),",
        )
        .expect("the serve boundary wraps the router in TrustedProxiesLayer");
    let h3_serve = server_source
        .find("h3_listener.serve(service.clone(), server_shutdown_wait.clone())")
        .expect("h3 serves a clone of the serve-boundary service");
    let alt_svc = server_source
        .find("tower::Layer::layer(&tower::util::option_layer(alt_svc), service)")
        .expect("the TCP service gets the Alt-Svc layer");
    assert!(boundary < h3_serve, "h3 must clone the layered service");
    assert!(h3_serve < alt_svc, "Alt-Svc goes on TCP after the h3 clone");
    let joined = server_source
        .find("await_http3_task(http3_task).await;")
        .expect("the server task waits for the h3 task");
    let drained = server_source
        .find("let server_result = server_task.await")
        .expect("the drain awaits the server task");
    assert!(joined < drained, "the drain includes h3 requests");
}

/// The replication loop's final flush must be *triggered* after the drain.
///
/// Cancelling the token only *wakes* the replication thread; the tick that
/// ships the last committed frames runs immediately after it. So waiting
/// for the thread is not enough on its own — if the token fires at phase 5,
/// with `server_shutdown`, that final tick happens while requests are still
/// draining, and a request that commits during the drain is never
/// replicated even though the wait below succeeds and logs that replication
/// flushed. The token must therefore be independent of `server_shutdown`
/// and cancelled only once the drain has finished.
///
/// The wait must also not be a blocking join: a blocked join cannot be
/// cancelled, so a stuck upload would hold the process open past the
/// shutdown budget that is supposed to bound it.
///
/// Source-order test in the house style, because the ordering is a property
/// of this function and nothing smaller: an app-level boot test would need a
/// `SQLite` runtime pool, which only exists in the `sqlite` lane.
#[cfg(feature = "db")]
#[test]
fn the_replication_final_flush_is_waited_for_after_the_drain() {
    let source = app_source().replace("\r\n", "\n");
    let server_start = source
        .find("pub async fn run(self)")
        .expect("normal server path should exist");
    // End at the next fn so the search cannot match this test's own quoted strings.
    let build_mode_start = source
        .find("async fn run_build_mode(self)")
        .expect("static build path should follow server path");
    let server_source = &source[server_start..build_mode_start];

    let spawn = server_source
        .find("Ok(_handle) => replication_done = Some(waiter),")
        .expect("the replication thread's completion signal must be kept, not dropped");
    let drain = server_source
        .find("let server_result = server_task.await")
        .expect("the normal server path should await the drain");
    let wait = server_source
        .find("if let Some(waiter) = replication_done.take()")
        .expect("shutdown must wait for the replication thread");
    let cancel = server_source
        .find("replication_shutdown.cancel();")
        .expect("shutdown must cancel the replication token explicitly");

    assert!(
        spawn < drain && drain < wait && drain < cancel,
        "the final flush must be triggered AND awaited AFTER the request drain \
             (spawn={spawn}, drain={drain}, wait={wait}, cancel={cancel})"
    );
    // The token that releases the final tick must not fire when the listener closes.
    assert!(
        server_source
            .contains("let replication_shutdown = tokio_util::sync::CancellationToken::new();"),
        "the replication token must be independent of `server_shutdown`, not a child of it"
    );
    assert!(
        !server_source[..wait].contains("let replication_shutdown = server_shutdown"),
        "the replication token must not be derived from `server_shutdown`"
    );
    // A blocking join cannot be abandoned when the budget runs out.
    assert!(
        !server_source[wait..].contains("spawn_blocking"),
        "the bounded wait must not block on a join it cannot cancel"
    );
}

/// The cluster must outlive the in-flight request drain.
///
/// `server_shutdown` fires at phase 5, when the listener stops accepting —
/// requests keep draining after it for up to `shutdown_timeout_secs`, and a
/// request served in that window can still increment a cluster counter. If
/// the cluster's loops were children of that token they would already have
/// departed, so the increment would land in a document with nothing left to
/// replicate it and die with the process: a write accepted and silently
/// thrown away. Source-order test in the house style, because the ordering
/// is a property of this function and nothing smaller.
#[cfg(feature = "cluster")]
#[test]
fn cluster_departs_after_the_request_drain() {
    let source = app_source().replace("\r\n", "\n");
    let server_start = source
        .find("pub async fn run(self)")
        .expect("normal server path should exist");
    // End at the next fn so the search cannot match this test's own quoted strings.
    let build_mode_start = source
        .find("async fn run_build_mode(self)")
        .expect("static build path should follow server path");
    let server_source = &source[server_start..build_mode_start];

    let install = server_source
        .find("crate::cluster::install_from_config(&state, &config.cluster, &cluster_shutdown)")
        .expect("the cluster must be installed on its own token, not on server_shutdown");
    let drain = server_source
        .find("let server_result = server_task.await")
        .expect("the normal server path should await the drain");
    let depart = server_source
        .find("cluster_shutdown.cancel();")
        .expect("the cluster token should be cancelled explicitly");

    assert!(
        install < drain && drain < depart,
        "the cluster must be installed before the drain and cancelled only \
             after it completes, so an increment accepted while requests drain \
             still has a push loop to replicate it"
    );
    assert!(
        !server_source.contains("&config.cluster, &server_shutdown"),
        "the cluster must not ride server_shutdown: that token fires when \
             the listener closes, with the request drain still ahead of it"
    );
}

/// The fleet's final flush bounds blocking I/O, so it spends the larger of
/// the injected-clock and the real elapsed time. A fixed or unadvanced
/// clock reads zero while a real drain runs, and must not hand the flush
/// a fresh full budget.
#[cfg(feature = "sqlite")]
#[test]
fn the_fleet_flush_budget_counts_real_time_a_pinned_clock_misses() {
    use std::time::Duration;

    let budget = Duration::from_secs(30);
    // A pinned injected clock: only the real reading shows the drain.
    assert_eq!(
        fleet_flush_budget(budget, Duration::ZERO, Duration::from_secs(25)),
        Duration::from_secs(5)
    );
    // A simulated clock that ran ahead of real time wins instead.
    assert_eq!(
        fleet_flush_budget(budget, Duration::from_secs(20), Duration::from_secs(1)),
        Duration::from_secs(10)
    );
    // Nothing is left once either reading spent the budget.
    assert_eq!(
        fleet_flush_budget(budget, Duration::ZERO, budget),
        Duration::ZERO
    );
}

/// …and it must depart *inside* the shutdown budget, not after it.
///
/// Drain, departure and `on_shutdown` hooks share one
/// `shutdown_timeout_secs`: a supervisor that times the process out at that
/// deadline `SIGKILL`s whatever is still running. An unconditional
/// `LEAVE_BUDGET` sleep between the drain and the hooks would make the
/// worst case `shutdown_timeout_secs + LEAVE_BUDGET`, so the wait is
/// clamped to the budget the drain left over.
#[cfg(feature = "cluster")]
#[test]
fn the_cluster_departure_wait_fits_inside_the_shutdown_budget() {
    use std::time::Duration;

    let budget = Duration::from_secs(30);

    // A fast drain: the departure gets its whole budget…
    let quick = Duration::from_secs(1);
    assert_eq!(
        cluster_departure_wait(budget, quick),
        crate::cluster::LEAVE_BUDGET,
        "a drain that finished early must leave room for the full departure"
    );

    // …but never more than the node itself will spend on it.
    assert!(
        cluster_departure_wait(budget, Duration::ZERO) <= crate::cluster::LEAVE_BUDGET,
        "waiting longer than LEAVE_BUDGET would idle past the node's own bound"
    );

    // A drain that ran to the deadline gets no departure at all: the peer
    // converges on the suspicion timeout instead.
    assert_eq!(
        cluster_departure_wait(budget, budget),
        Duration::ZERO,
        "a drain that consumed the budget must not buy extra shutdown time"
    );
    assert_eq!(
        cluster_departure_wait(budget, budget.saturating_add(Duration::from_secs(5))),
        Duration::ZERO,
        "an overrun drain must saturate, not wrap into a fresh wait"
    );

    // Drain, departure and hooks share one budget. `hook_budget` is measured after
    // the departure wait, so departure plus hooks must fit in what the drain left.
    for elapsed_ms in [0_u64, 250, 29_800, 29_999, 30_000, 45_000] {
        let drained = Duration::from_millis(elapsed_ms);
        let departure = cluster_departure_wait(budget, drained);
        let hooks = budget.saturating_sub(drained.saturating_add(departure));
        let left_by_the_drain = budget.saturating_sub(drained);
        assert!(
            departure.saturating_add(hooks) <= left_by_the_drain,
            "after a {drained:?} drain only {left_by_the_drain:?} of the \
                 {budget:?} budget is left, but the departure ({departure:?}) \
                 and hooks ({hooks:?}) would spend more"
        );
    }
}

/// `run()` checks `[roles] capabilities` before the job runtime, starts
/// background tasks after the startup hooks, and drains them after the
/// request drain and before the fleet close and the `on_shutdown` hooks
/// (#3545).
#[test]
fn run_places_and_drains_background_tasks_in_order() {
    let source = app_source().replace("\r\n", "\n");
    let server_start = source
        .find("pub async fn run(self)")
        .expect("normal server path should exist");
    let build_mode_start = source
        .find("async fn run_build_mode(self)")
        .expect("static build path should follow server path");
    let run = &source[server_start..build_mode_start];
    let at = |needle: &str| {
        run.find(needle)
            .unwrap_or_else(|| panic!("run() must contain {needle:?}"))
    };
    let validate = at("background.validate_roles(&config, state.role().name())");
    let job_runtime = at("initialize_job_runtime(");
    let hooks = at("run_startup_hooks(&startup_hooks, state.clone())");
    let start = at("crate::background::start(");
    let scheduler = at("start_task_scheduler_with_config(");
    let request_drain = at("server_task.await");
    let drain = at("runtime.drain(wait)");
    assert!(run.contains("crate::background::drain_budget("));
    let shutdown_hooks = at("run_shutdown_hooks_with_timeout(");
    assert!(
        validate < job_runtime
            && hooks < start
            && start < scheduler
            && request_drain < drain
            && drain < shutdown_hooks,
        "validate={validate} job_runtime={job_runtime} hooks={hooks} start={start} \
             scheduler={scheduler} request_drain={request_drain} drain={drain} \
             shutdown_hooks={shutdown_hooks}"
    );
    assert!(drain < at("fleet_shutdown.cancel();"));
    // The tasks get a child of the server shutdown token.
    assert!(
        run.contains("&background,\n                &state,\n                &server_shutdown,")
    );
}

/// The accept loop must go live only after the startup hooks succeed —
/// but only for an in-place-upgrade successor.
///
/// During an in-place upgrade (#1674) the successor adopts the
/// predecessor's listening socket up front, so both processes are
/// accepting on the same socket and the kernel hands new connections to
/// either — and every connection the successor wins before it can serve is
/// answered by the startup barrier with a 503 while the predecessor is
/// right there, healthy. Spawning the accept loop only once
/// `run_startup_hooks` has returned `Ok` keeps the predecessor serving for
/// the whole window, so a slow or failing successor can no longer 503 real
/// users (#2368).
///
/// The deferral must NOT apply to a cold start: nothing accepts until the
/// loop is polled, so holding it back would leave `/live` and `/startup`
/// unreachable behind the startup barrier for the whole hook window, and a
/// hook that outlasts a probe threshold would read as a dead pod. Source-
/// order test in the house style: the ordering is a property of this
/// function, and a two-process upgrade test with fd handoff cannot run in
/// CI.
#[test]
fn accept_loop_defers_only_for_upgrade_successor() {
    let source = app_source().replace("\r\n", "\n");
    let server_start = source
        .find("pub async fn run(self)")
        .expect("normal server path should exist");
    // End at the next fn so the search cannot match this test's own quoted strings.
    let build_mode_start = source
        .find("async fn run_build_mode(self)")
        .expect("static build path should follow server path");
    let server_source = &source[server_start..build_mode_start];

    let bound = server_source
        .find("let server_future:")
        .expect("the accept-loop future must be built from the bound listener");
    // The deferral is gated on this process being an upgrade successor —
    // the one shape where the socket is shared with a live predecessor.
    let gate = server_source
        .find("let defer_accept_loop = crate::upgrade::handoff_requested();")
        .expect("the deferral must be gated on the upgrade handoff");
    let cold_spawn = server_source
        .find("server_task = Some(tokio::spawn(server_future));")
        .expect("a cold start must spawn the accept loop up front, as before");
    let hooks = server_source
        .find("run_startup_hooks(&startup_hooks, state.clone())")
        .expect("startup hooks must run on the normal server path");
    let deferred_spawn = server_source
        .find("tokio::spawn(future)")
        .expect("an upgrade successor must spawn its deferred accept loop after the hooks");

    assert!(
        bound < gate && gate < cold_spawn && cold_spawn < hooks && hooks < deferred_spawn,
        "ordering must be: bound listener -> deferral gate -> cold-start spawn \
             -> startup hooks -> successor's deferred spawn \
             (bound={bound}, gate={gate}, cold_spawn={cold_spawn}, hooks={hooks}, \
             deferred_spawn={deferred_spawn})"
    );
    // A cold start that already spawned must still abort its loop when a
    // hook fails; a successor has nothing to abort.
    assert!(
        server_source.contains("if let Some(task) = server_task.take()"),
        "the hook-failure path must abort the cold-start accept loop"
    );
    assert!(
        !server_source.contains("let server_task = match bound_listener"),
        "the accept loop must not be spawned from the bound-listener match"
    );
    assert!(
        !server_source.contains("let server_task = tokio::spawn(server_future);"),
        "the accept loop must not be unconditionally deferred past the hooks"
    );
}

#[test]
fn state_initializers_run_before_job_runtime_initialization() {
    let source = app_source().replace("\r\n", "\n");
    let server_start = source
        .find("pub async fn run(self)")
        .expect("normal server path should exist");
    let build_mode_start = source
        .find("async fn run_build_mode(self)")
        .expect("static build path should follow server path");
    let task_start = source
        .find("async fn run_one_off_task_mode(self, requested_name: String)")
        .expect("task runner path should exist");
    let server_source = &source[server_start..build_mode_start];
    let task_source = &source[task_start..];
    let server_init = "initialize_job_runtime(
            jobs,
            &state,
            &server_shutdown,";
    let task_init = "initialize_job_runtime(jobs, &state, &task_shutdown, &config.jobs, true)";
    let server_initializer = server_source
        .find("run_state_initializers(state_initializers, &state);")
        .expect("normal server path should run state initializers");
    let task_initializer = task_source
        .find("run_state_initializers(state_initializers, &state);")
        .expect("task runner path should run state initializers");
    let server_job = server_source
        .find(server_init)
        .expect("normal server path should initialize jobs");
    let task_job = task_source
        .find(task_init)
        .expect("task runner path should initialize jobs");

    assert!(
        server_initializer < server_job,
        "normal server startup must install state-initialized resources before job workers start"
    );
    assert!(
        task_initializer < task_job,
        "task runner startup must install state-initialized resources before job workers start"
    );
}

#[test]
fn optional_interceptor_wiring_matches_across_all_three_run_modes() {
    // The interceptor block (mail/job/db/channels+presence+collab/http) must stay
    // byte-for-byte identical across the three run modes. A divergent copy once left
    // one-off-task interceptors silently inert (#862).
    let source = app_source().replace("\r\n", "\n");
    let start_marker =
        "#[cfg(feature = \"mail\")]\n        if let Some(interceptor) = mail_interceptor {";
    let end_marker = "if let Some(interceptor) = http_interceptor {\n            \
                           state.insert_extension(interceptor);\n        }\n";

    let run_start = source.find("pub async fn run(self)").expect("run() exists");
    let build_start = source
        .find("async fn run_build_mode(self)")
        .expect("run_build_mode() follows run()");
    let task_start = source
        .find("async fn run_one_off_task_mode(self, requested_name: String)")
        .expect("run_one_off_task_mode() follows run_build_mode()");

    let extract = |region: &str| -> String {
        let s = region
            .find(start_marker)
            .expect("the interceptor-wiring block starts with the mail arm");
        let e = region[s..]
            .find(end_marker)
            .map(|offset| s + offset + end_marker.len())
            .expect("the interceptor-wiring block ends with the http arm");
        region[s..e].to_owned()
    };

    let run_block = extract(&source[run_start..build_start]);
    let build_block = extract(&source[build_start..task_start]);
    // `run_one_off_task_mode` is the last fn in this `impl AppBuilder`;
    // a generous bound stands in for hunting down the next `fn`.
    let task_block = extract(&source[task_start..(task_start + 20_000).min(source.len())]);

    assert_eq!(
        run_block, build_block,
        "run() and run_build_mode() must wire the five optional interceptors identically"
    );
    assert_eq!(
        run_block, task_block,
        "run() and run_one_off_task_mode() must wire the five optional interceptors \
             identically (this exact drift shipped once, fixed by #862's \"wire interceptors \
             into one-off task mode\")"
    );
}

#[test]
fn flag_service_preloads_before_later_state_initializers() {
    // Every mode runs state initializers in order, before job workers,
    // startup hooks and routing. So a preload here covers them all.
    let store = Arc::new(PreloadProbe::default());
    let seen = Arc::new(std::sync::atomic::AtomicUsize::new(usize::MAX));
    let (seen_in, probe) = (Arc::clone(&seen), Arc::clone(&store));
    let builder = app()
        .with_flag_store(Arc::clone(&store))
        .state_initializer(move |_| {
            let preloads = probe.preloads.load(std::sync::atomic::Ordering::SeqCst);
            seen_in.store(preloads, std::sync::atomic::Ordering::SeqCst);
        });
    run_state_initializers(builder.state_initializers, &AppState::for_test());
    assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn experiment_store_preloads_before_later_state_initializers() {
    let store = Arc::new(crate::experiments::ProbeStore::default());
    let seen = Arc::new(std::sync::atomic::AtomicUsize::new(usize::MAX));
    let (seen_in, probe) = (Arc::clone(&seen), Arc::clone(&store));
    let builder = app()
        .with_experiment_store(Arc::clone(&store))
        .state_initializer(move |_| {
            let preloads = probe.preloads.load(std::sync::atomic::Ordering::SeqCst);
            seen_in.store(preloads, std::sync::atomic::Ordering::SeqCst);
        });
    run_state_initializers(builder.state_initializers, &AppState::for_test());
    assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn experiment_store_with_sink_preloads_too() {
    let store = Arc::new(crate::experiments::ProbeStore::default());
    let builder = app().with_experiment_store_and_sink(
        Arc::clone(&store),
        Arc::new(crate::experiments::NoOpExposureSink),
    );
    run_state_initializers(builder.state_initializers, &AppState::for_test());
    assert_eq!(store.preloads.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn static_builds_run_state_initializers_before_router_build() {
    let source = app_source().replace("\r\n", "\n");
    let build_mode_start = source
        .find("async fn run_build_mode(self)")
        .expect("static build path should exist");
    let dump_mode_start = source
        .find("async fn run_dump_routes_mode(self)")
        .expect("route dump path should follow static build path");
    let build_mode_source = &source[build_mode_start..dump_mode_start];
    let state_initializer = build_mode_source
        .find("run_state_initializers(state_initializers, &state);")
        .expect("static build path should run state initializers");
    let router_build = build_mode_source
        .find("let router = crate::router::try_build_router_inner(")
        .expect("static build path should build a router");

    assert!(
        state_initializer < router_build,
        "static builds must install state-initialized resources before rendering routes"
    );
}

/// A worker and a one-off task have no session layer, but both can revoke
/// sessions. So both modes install the custom store themselves (#3970).
#[test]
fn custom_session_store_is_installed_without_a_session_layer() {
    let source = app_source().replace("\r\n", "\n");
    for start in [
        "pub async fn run(self)",
        "async fn run_one_off_task_mode(self, requested_name: String)",
    ] {
        let at = source.find(start).expect("the run mode exists");
        let body = &source[at..];
        let build = body.find("let mut state = build_state(").expect("state");
        let install = body
            .find("crate::session::install_store(&state, session_store.as_ref());")
            .expect("the run mode installs the store");
        let jobs = body.find("initialize_job_runtime(").expect("jobs");
        assert!(build < install && install < jobs, "{start}");
    }
}

#[test]
fn graph_installed_before_every_router_build() {
    // `/actuator/graph` answers from the graph published before a router build
    // (#1747); a path that skips the install answers 503 forever. Checked on source
    // because the serving path ends in `serve()` and cannot be driven from a unit test.
    let whole = app_source().replace("\r\n", "\n");
    // Only the non-test source: this test names both strings itself.
    let source = whole
        .split_once("\n#[cfg(test)]\nmod tests {")
        .map_or(whole.as_str(), |(before, _)| before)
        .to_owned();
    let builds: Vec<usize> = source
        .match_indices("crate::router::try_build_router")
        .map(|(i, _)| i)
        // Keep only call sites: a builder variant name followed by `(`.
        .filter(|i| source[*i..].starts_with("crate::router::try_build_router"))
        .filter(|i| {
            let tail = &source[*i..*i + 80];
            tail.contains("_inner(")
                || tail.contains("_with_static_inner(")
                || tail.contains("_with_static_pages(")
        })
        .collect();
    assert!(
        builds.len() >= 3,
        "expected the serving, static-build and replay router builds: {}",
        builds.len()
    );
    let installs: Vec<usize> = source
        .match_indices("crate::graph::install(")
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        installs.len(),
        3,
        "every path that builds an application router must publish the graph \
             it is about to serve"
    );
    for install in &installs {
        assert!(
            builds.iter().any(|build| build > install),
            "an install with no router build after it is dead code"
        );
    }
    for build in &builds {
        // A probe-only router (worker role) serves the actuator too, but it
        // is built inside the same `run()` block the serving install covers.
        assert!(
            installs.iter().any(|install| install < build),
            "a router built with no graph published before it answers 503 at \
                 /actuator/graph"
        );
    }
}

// ── Architecture-graph census (#2520) ──────────────────────────────────

fn census_paths(mounted: &[crate::graph::MountedRoute]) -> Vec<&str> {
    mounted.iter().map(|m| m.path.as_str()).collect()
}

/// The router merges the `OpenAPI` routes when the feature is on and the
/// runtime gate is open, so the census must name them (#2520 item 1).
#[cfg(feature = "openapi")]
#[test]
fn graph_census_names_openapi_routes_when_enabled() {
    let config = AutumnConfig::default();
    let openapi =
        crate::openapi::OpenApiConfig::new("Demo", "1.0.0").openapi_json_path("/spec.json");
    let mounted = graph_mounted_routes(&[], &[], &[], &config, Some(&openapi));
    assert!(
        census_paths(&mounted).contains(&"/spec.json"),
        "{:?}",
        census_paths(&mounted)
    );
}

#[cfg(feature = "openapi")]
#[test]
fn graph_census_omits_openapi_routes_when_runtime_disabled() {
    let mut config = AutumnConfig::default();
    config.openapi_runtime.enabled = false;
    let openapi =
        crate::openapi::OpenApiConfig::new("Demo", "1.0.0").openapi_json_path("/spec.json");
    let mounted = graph_mounted_routes(&[], &[], &[], &config, Some(&openapi));
    assert!(
        !census_paths(&mounted).contains(&"/spec.json"),
        "{:?}",
        census_paths(&mounted)
    );
}

/// `health.enabled = false` mounts no probe, so the census lists none
/// (#2520 item 12).
#[test]
fn graph_census_lists_no_probe_when_health_is_off() {
    let mut config = AutumnConfig::default();
    config.health.enabled = false;
    let mounted = graph_mounted_routes(
        &[],
        &[],
        &[],
        &config,
        #[cfg(feature = "openapi")]
        None,
    );
    let paths = census_paths(&mounted);
    for probe in [
        &config.health.path,
        &config.health.live_path,
        &config.health.ready_path,
        &config.health.startup_path,
    ] {
        assert!(!paths.contains(&probe.as_str()), "{probe} in {paths:?}");
    }
}

/// A worker mounts the probes and the actuator, nothing else (#2520 item 2).
#[test]
fn graph_worker_census_is_probes_and_actuator_only() {
    let mut config = AutumnConfig::default();
    config.role = crate::config::ProcessRole::Worker.into();
    config.actuator.sensitive = true;
    let mounted = graph_worker_mounted_routes(&config);
    let paths = census_paths(&mounted);
    assert!(
        paths.contains(&config.health.live_path.as_str()),
        "{paths:?}"
    );
    assert!(
        paths.iter().any(|p| p.ends_with("/graph")),
        "the actuator graph endpoint is served: {paths:?}"
    );
    assert!(!paths.contains(&"/static/{*path}"), "{paths:?}");
    assert!(
        !paths.iter().any(|p| p.starts_with("/static/")),
        "no asset routes on a worker: {paths:?}"
    );
    assert!(
        mounted.iter().all(|route| !route.auth_declared),
        "framework endpoints are not declared plugin mounts"
    );
}

/// Only a proven posture is a declaration. An unclassified plugin route
/// stays name-only, so the graph never claims `auth none` for it.
#[test]
fn graph_declared_summary_declares_auth_only_when_classified() {
    use crate::route_listing::{RouteClassification, RouteInfo};
    let summary = |classification| {
        let mut info = RouteInfo::framework_get("/plugin/ping".to_owned(), "ping");
        info.classification = classification;
        graph_declared_route_summary(&info).auth_declared
    };
    assert!(summary(RouteClassification::Gated));
    assert!(summary(RouteClassification::Public));
    assert!(!summary(RouteClassification::Unclassified));
}

#[derive(Clone)]
struct CensusLoader(Result<AutumnConfig, String>);

impl crate::config::ConfigLoader for CensusLoader {
    async fn load(&self) -> Result<AutumnConfig, crate::config::ConfigError> {
        self.0
            .clone()
            .map_err(crate::config::ConfigError::Validation)
    }
}

/// The dump reads config through the builder's loader and picks the worker
/// census for a worker role (#2520 items 4 and 6).
#[tokio::test]
#[allow(
    clippy::await_holding_lock,
    reason = "the guard spans the config load, which resets the global metric limits"
)]
async fn dump_graph_surface_uses_builder_loader_and_worker_role() {
    // `try_load_config` resets the process-global metric limits. See
    // `metrics::LIMITS_TEST_LOCK`.
    let _limits_lock = crate::metrics::LIMITS_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut config = AutumnConfig::default();
    config.role = crate::config::ProcessRole::Worker.into();
    config.health.live_path = "/custom-live".to_owned();
    let builder = app().with_config_loader(CensusLoader(Ok(config)));
    let surface = builder.dump_graph_surface().await;
    let paths = census_paths(&surface.mounted);
    assert!(paths.contains(&"/custom-live"), "{paths:?}");
    assert!(!paths.contains(&"/static/{*path}"), "{paths:?}");
    assert_eq!(surface.opaque, 0);
}

#[tokio::test]
#[allow(
    clippy::await_holding_lock,
    reason = "the guard spans the config load, which resets the global metric limits"
)]
async fn dump_graph_surface_lists_background_tasks_with_their_roles() {
    // `try_load_config` resets the process-global metric limits. See
    // `metrics::LIMITS_TEST_LOCK`.
    let _limits_lock = crate::metrics::LIMITS_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let config: AutumnConfig =
        toml::from_str("[roles.cron]\nbase = \"worker\"\nmaintenance = false\n")
            .expect("config parses");
    let builder = app()
        .with_config_loader(CensusLoader(Ok(config)))
        .background_task(
            "media.room_reaper",
            crate::Capability::Maintenance,
            |_state, _shutdown| async { Ok(()) },
        );
    let surface = builder.dump_graph_surface().await;
    let graph = crate::graph::manifest::audit_for_fleet(
        &surface.mounted,
        &surface.elsewhere,
        surface.opaque,
    )
    .with_background_tasks(surface.background);
    let node = graph
        .node("background_task:media.room_reaper")
        .expect("a background_task node");
    assert_eq!(node.kind, crate::graph::NodeKind::BackgroundTask);
    assert_eq!(node.module, "app");
    assert!(
        node.location
            .starts_with("crates/autumn-web/src/app/tests.rs:"),
        "{}",
        node.location
    );
    let facts = node.background.as_ref().expect("background facts");
    assert_eq!(facts.capability, "maintenance");
    assert_eq!(facts.roles, ["combined", "worker"]);
    assert_eq!(graph.completeness.background_tasks, 1);
    assert!(
        graph
            .summary()
            .contains("media.room_reaper (maintenance; runs on combined, worker)"),
        "{}",
        graph.summary()
    );
    let json: serde_json::Value = serde_json::from_str(&graph.to_json()).expect("json");
    let nodes = json["nodes"].as_array().expect("nodes");
    assert!(
        nodes.iter().any(|n| n["kind"] == "background_task"
            && n["background"]["roles"] == serde_json::json!(["combined", "worker"])),
        "{json}"
    );
}

#[tokio::test]
#[allow(
    clippy::await_holding_lock,
    reason = "the guard spans the config load, which resets the global metric limits"
)]
async fn dump_graph_surface_falls_back_to_defaults_when_loader_fails() {
    // `try_load_config` resets the process-global metric limits. See
    // `metrics::LIMITS_TEST_LOCK`.
    let _limits_lock = crate::metrics::LIMITS_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let builder = app().with_config_loader(CensusLoader(Err("boom".to_owned())));
    let surface = builder.dump_graph_surface().await;
    assert!(
        census_paths(&surface.mounted).contains(&"/static/{*path}"),
        "{:?}",
        census_paths(&surface.mounted)
    );
}

/// The boot's config load refuses jwt tenancy in a build that cannot
/// verify the token, whichever loader supplied the config.
#[tokio::test]
#[allow(
    clippy::await_holding_lock,
    reason = "the guard spans the config load, which resets the global metric limits"
)]
async fn boot_config_load_checks_the_jwt_tenancy_source() {
    // `try_load_config` resets the process-global metric limits. See
    // `metrics::LIMITS_TEST_LOCK`.
    let _limits_lock = crate::metrics::LIMITS_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut config = AutumnConfig::default();
    config.tenancy.enabled = true;
    "jwt".clone_into(&mut config.tenancy.source);
    let builder = app().with_config_loader(CensusLoader(Ok(config)));
    let result = try_load_config(builder.config_loader_factory, BTreeSet::new()).await;
    if cfg!(feature = "jwt") {
        assert!(result.is_ok(), "jwt build: {:?}", result.err());
    } else {
        let message = result
            .expect_err("jwt tenancy must stop the boot")
            .to_string();
        assert!(message.contains("--features jwt"), "{message}");
    }
}

const FLEET_3544: &str = r#"
[jobs]
backend = "postgres"

[roles.marketing]
base = "web"
mount = ["marketing"]

[roles.service]
base = "web"
mount = ["service"]
"#;

fn fleet_builder_3544(role: &str) -> AppBuilder {
    let config: AutumnConfig =
        toml::from_str(&format!("role = \"{role}\"\n{FLEET_3544}")).expect("fleet parses");
    app()
        .with_config_loader(CensusLoader(Ok(config)))
        .routes(vec![
            test_get_route("/landing", "landing").in_group("marketing"),
        ])
        .routes_in("service", vec![test_get_route("/desk", "desk")])
        .routes(vec![test_get_route("/orphan", "orphan")])
}

/// The graph census of a role lists only the groups it mounts. A route
/// that another declared role mounts is in the fleet census (#3544).
#[cfg(feature = "graph")]
#[tokio::test]
#[allow(
    clippy::await_holding_lock,
    reason = "the guard spans the config load, which resets the global metric limits"
)]
async fn dump_graph_surface_follows_the_role_mount() {
    let _limits_lock = crate::metrics::LIMITS_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let surface = fleet_builder_3544("marketing").dump_graph_surface().await;
    let mounted = census_paths(&surface.mounted);
    assert!(mounted.contains(&"/landing"), "{mounted:?}");
    assert!(!mounted.contains(&"/desk"), "{mounted:?}");
    assert!(!mounted.contains(&"/orphan"), "{mounted:?}");
    // Framework routes stay on every role.
    assert!(mounted.contains(&"/live"), "{mounted:?}");
    let elsewhere = census_paths(&surface.elsewhere);
    assert!(elsewhere.contains(&"/desk"), "{elsewhere:?}");
    assert!(!elsewhere.contains(&"/orphan"), "{elsewhere:?}");
}

/// `autumn openapi export` writes the document of the role (#3544).
#[cfg(feature = "openapi")]
#[tokio::test]
#[allow(
    clippy::await_holding_lock,
    reason = "the guard spans the config load, which resets the global metric limits"
)]
async fn openapi_export_follows_the_role_mount() {
    let _limits_lock = crate::metrics::LIMITS_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let export = |role: &'static str| async move {
        let json = fleet_builder_3544(role)
            .openapi(crate::openapi::OpenApiConfig::new("Fleet", "1.0.0"))
            .openapi_export()
            .await
            .expect("the document exports");
        serde_json::from_str::<serde_json::Value>(&json).expect("json")
    };
    let marketing = export("marketing").await;
    assert!(marketing["paths"]["/landing"].is_object(), "{marketing}");
    assert!(marketing["paths"]["/desk"].is_null(), "{marketing}");
    assert!(marketing["paths"]["/orphan"].is_null(), "{marketing}");
    let full = export("combined").await;
    for path in ["/landing", "/desk", "/orphan"] {
        assert!(full["paths"][path].is_object(), "{path}: {full}");
    }
}

/// `autumn openapi export` exports a document for an app with no
/// `.routes()` handlers, whose only service is a merged router.
#[cfg(feature = "openapi")]
#[tokio::test]
#[allow(
    clippy::await_holding_lock,
    reason = "the guard spans the config load, which resets the global metric limits"
)]
async fn openapi_export_accepts_zero_routes() {
    let _limits_lock = crate::metrics::LIMITS_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let grpc = axum::Router::<AppState>::new().route(
        "/grpc.health.v1.Health/Check",
        axum::routing::post(|| async { "serving" }),
    );
    let json = app()
        .with_config_loader(CensusLoader(Ok(AutumnConfig::default())))
        .merge(grpc)
        .openapi(crate::openapi::OpenApiConfig::new("Grpc", "1.0.0"))
        .openapi_export()
        .await
        .expect("an app with no routes exports");
    let doc: serde_json::Value = serde_json::from_str(&json).expect("json");
    assert_eq!(doc["info"]["title"], "Grpc", "{doc}");
}

/// The framework rows of a narrow role equal those of a full role. This
/// pins the shared list: the mount filter never removes one.
#[cfg(feature = "graph")]
#[tokio::test]
#[allow(
    clippy::await_holding_lock,
    reason = "the guard spans the config load, which resets the global metric limits"
)]
async fn framework_routes_are_shared_by_every_role() {
    let _limits_lock = crate::metrics::LIMITS_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let framework = |surface: &GraphSurface| -> Vec<(String, String)> {
        let mut rows: Vec<(String, String)> = surface
            .mounted
            .iter()
            .filter(|m| !["landing", "desk", "orphan"].contains(&m.handler.as_str()))
            .map(|m| (m.method.clone(), m.path.clone()))
            .collect();
        rows.sort();
        rows
    };
    let full = fleet_builder_3544("combined").dump_graph_surface().await;
    let narrow = fleet_builder_3544("marketing").dump_graph_surface().await;
    assert_eq!(framework(&narrow), framework(&full));
    let shared = framework(&narrow);
    for (method, path) in [
        ("GET", "/live"),
        ("GET", "/ready"),
        ("GET", "/startup"),
        ("GET", "/health"),
        ("GET", "/actuator/health"),
        ("GET", "/actuator/info"),
        ("GET", "/static/{*path}"),
    ] {
        assert!(
            shared.contains(&(method.to_owned(), path.to_owned())),
            "{method} {path} missing from {shared:?}"
        );
    }
}

#[test]
fn retain_mounted_groups_filters_routes_scopes_and_raw_routers() {
    let role = toml::from_str::<AutumnConfig>(&format!("role = \"marketing\"\n{FLEET_3544}"))
        .expect("parses")
        .resolve_role()
        .expect("resolves");
    let mut builder = app()
        .routes(vec![
            test_get_route("/landing", "landing").in_group("marketing"),
        ])
        .routes_in("service", vec![test_get_route("/desk", "desk")])
        .scoped(
            "/m",
            tower::layer::util::Identity::new(),
            vec![test_get_route("/promo", "promo").in_group("marketing")],
        )
        .scoped(
            "/s",
            tower::layer::util::Identity::new(),
            vec![test_get_route("/ticket", "ticket")],
        )
        .merge(axum::Router::new())
        .nest("/app-only", axum::Router::new());
    builder
        .retain_mounted_groups(&role)
        .expect("marketing is a group");
    let names: Vec<&str> = builder.routes.iter().map(|r| r.name).collect();
    assert_eq!(names, vec!["landing"]);
    assert_eq!(builder.route_sources.len(), 1);
    assert_eq!(builder.scoped_groups.len(), 1);
    assert_eq!(builder.scoped_groups[0].prefix, "/m");
    assert!(builder.merge_routers.is_empty(), "app merge dropped");
    assert!(builder.nest_routers.is_empty(), "app nest dropped");
}

#[test]
fn the_boot_warns_only_about_groups_no_preset_mounts() {
    let groups: std::collections::BTreeSet<String> =
        ["app", "marketing", "service"].map(str::to_owned).into();
    let narrow: AutumnConfig =
        toml::from_str(&format!("role = \"marketing\"\n{FLEET_3544}")).expect("parses");
    assert_eq!(
        groups_to_warn_about(&narrow, &groups),
        vec!["app".to_owned()]
    );
    // No preset sets `mount`: nothing to warn about.
    let plain: AutumnConfig = toml::from_str("[roles.api]\nbase = \"web\"\n").expect("parses");
    assert!(groups_to_warn_about(&plain, &groups).is_empty());
}

/// A pre-rendered page of an unmounted route leaves the static metas, so
/// the sitemap and the static layer drop it (#3544).
#[test]
fn drop_unmounted_static_routes_keeps_mounted_and_unowned_pages() {
    let meta = |name: &'static str, path: &'static str| crate::static_gen::StaticRouteMeta {
        path,
        name,
        revalidate: None,
        params_fn: None,
        seo: crate::seo::SeoRouteDefaults::EMPTY,
        content_type: None,
    };
    let mut metas = vec![
        meta("landing", "/"),
        meta("about", "/about"),
        meta("posts", "/posts/{slug}"),
        meta("promo", "/m/promo"),
        meta("unowned", "/legal"),
    ];
    let scoped = |routes: Vec<Route>| ScopedGroup {
        prefix: "/m".to_owned(),
        routes,
        source: crate::route_listing::RouteSource::User,
        layer_guarded: false,
        apply_layer: Box::new(|router| router),
    };
    let before = static_route_keys(
        &[
            test_get_route("/", "landing"),
            test_get_route("/about", "about"),
            test_get_route("/posts/{slug}", "posts"),
        ],
        &[scoped(vec![test_get_route("/promo", "promo")])],
    );
    let after = static_route_keys(&[test_get_route("/", "landing")], &[]);
    let dropped = drop_unmounted_static_routes(&mut metas, &before, &after);
    assert_eq!(dropped, vec!["/about", "/posts/{slug}", "/m/promo"]);
    let kept: Vec<&str> = metas.iter().map(|m| m.path).collect();
    assert_eq!(kept, vec!["/", "/legal"]);
}

#[test]
fn retain_mounted_groups_rejects_an_unknown_group() {
    let role = toml::from_str::<AutumnConfig>(
        "role = \"typo\"\n[roles.typo]\nbase = \"web\"\nmount = [\"markting\"]\n",
    )
    .expect("parses")
    .resolve_role()
    .expect("resolves");
    let mut builder = app().routes(vec![
        test_get_route("/landing", "landing").in_group("marketing"),
    ]);
    let err = builder
        .retain_mounted_groups(&role)
        .expect_err("no route is in group markting");
    let text = err.to_string();
    assert!(
        text.contains("markting") && text.contains("marketing"),
        "{text}"
    );
}

/// Plugin assets stay mounted on every role: a narrow role still serves
/// the CSS and JS its pages load.
#[test]
fn plugin_assets_are_shared() {
    static ASSETS: crate::assets::PluginAssets =
        crate::assets::PluginAssets::from_files("sharedassets3544", &[("x.css", b"")]);
    let role = toml::from_str::<AutumnConfig>(&format!("role = \"marketing\"\n{FLEET_3544}"))
        .expect("parses")
        .resolve_role()
        .expect("resolves");
    let mut builder = app()
        .routes(vec![
            test_get_route("/landing", "landing").in_group("marketing"),
        ])
        .plugin_assets(&ASSETS);
    let nests = builder.nest_routers.len();
    assert!(nests > 0, "plugin_assets nests a router");
    builder.retain_mounted_groups(&role).expect("ok");
    assert_eq!(builder.nest_routers.len(), nests);
}

/// Every path that feeds the graph, the `OpenAPI` document or the router
/// applies the role mount first.
#[test]
fn every_route_consumer_applies_the_role_mount() {
    let source = app_source().replace("\r\n", "\n");
    for (start, end) in [
        ("pub async fn run(self)", "async fn run_build_mode(self)"),
        (
            "async fn dump_graph_surface(mut self)",
            "fn graph_opaque_router_count(&self)",
        ),
        (
            "async fn run_dump_openapi_mode(self)",
            "/// Dump the effective drained-queue manifest",
        ),
        (
            "async fn run_replay_mode(self, capsule_path: String)",
            "// A job capsule has no request to drive",
        ),
    ] {
        let from = source.find(start).expect(start);
        let to = from + source[from..].find(end).expect(end);
        let body = &source[from..to];
        assert!(
            body.contains("retain_mounted_groups") || body.contains("route_group::MountTargets {"),
            "{start} does not apply the role mount"
        );
    }
}

/// Boot and the `AUTUMN_MIGRATE=1` one-shot make one control decision:
/// both read [`control_is_only_database`], give it to the control
/// collision map, and give it to every control apply loop. A one-database
/// app then gets every scope on both paths, Postgres and `SQLite`.
#[test]
fn boot_and_the_one_shot_share_the_one_database_rule() {
    let source = app_source().replace("\r\n", "\n");
    for (start, end) in [
        (
            "async fn run_migrate_only_mode(self)",
            "async fn run_one_off_task_mode(self, requested_name: String)",
        ),
        (
            "async fn run_startup_migrations(",
            "async fn check_shard_replica_migration_parity(",
        ),
    ] {
        let from = source.find(start).expect(start);
        let to = from + source[from..].find(end).expect(end);
        let body = &source[from..to];
        assert!(
            body.contains("let only_database = control_is_only_database("),
            "{start}: reads the one-database rule"
        );
        assert!(
            body.contains("control_takes(only_database)"),
            "{start}: the control collision map reads the rule"
        );
        let loops = body.matches("control_sets(").count();
        assert!(loops > 0, "{start}: applies the control sets");
        assert_eq!(
            loops,
            body.matches("control_sets(&migrations, only_database)")
                .count(),
            "{start}: each control apply loop reads the rule"
        );
    }
}

#[test]
fn migrate_only_one_shot_applies_and_exits_without_serving() {
    // `run()` ends in `process::exit`, so this checks the dispatch and the exit
    // contract on source. The live apply is covered by `run_pending_locked`'s DB tests.
    let source = app_source().replace("\r\n", "\n");
    let run_start = source.find("pub async fn run(self)").expect("run() exists");
    let run_end = source
        .find("async fn run_build_mode(self)")
        .expect("build mode follows run()");
    let run_body = &source[run_start..run_end];

    // Dispatched before the `let Self {` destructure that starts serving, so a
    // migrate run never binds a port.
    let dispatch = run_body
        .find("if is_migrate_only_mode() {")
        .expect("run() dispatches the migrate one-shot");
    let server_start = run_body
        .find("let Self {")
        .expect("run() destructures self to start the server");
    assert!(
        dispatch < server_start,
        "AUTUMN_MIGRATE must be handled before the server-start path"
    );
    let migrate_branch = &run_body[dispatch..server_start];
    assert!(
        migrate_branch.contains("self.run_migrate_only_mode().await;")
            && migrate_branch.contains("return;"),
        "the migrate one-shot must run then return before server start"
    );

    let handler_start = source
        .find("async fn run_migrate_only_mode(self)")
        .expect("migrate handler exists");
    let handler_end = source
        .find("async fn run_one_off_task_mode(self, requested_name: String)")
        .expect("one-off task handler follows the migrate handler");
    let handler = &source[handler_start..handler_end];
    assert!(
        handler.contains("apply_pending_or_exit"),
        "the migrate handler applies pending migrations per target"
    );
    assert!(
        handler.contains("std::process::exit(0)"),
        "the migrate handler exits after applying"
    );

    // #1614: the same SQLite sharding guard as normal boot runs before the migration
    // loop, so a sharded `sqlite:` target gets the actionable error rather than a
    // generic `PgConnection` failure.
    let guard_call = handler
        .find("sqlite_sharding_unsupported_guard(")
        .expect("migrate handler applies the SQLite sharding guard");
    let first_apply = handler
        .find("apply_pending_or_exit")
        .expect("migrate handler applies per target");
    assert!(
        guard_call < first_apply,
        "the SQLite guard must run BEFORE the migration loop / apply_pending_or_exit"
    );
    assert!(
        !handler.contains("initialize_job_runtime") && !handler.contains("try_build_router_inner"),
        "the migrate one-shot must not start the server"
    );

    // The applier reuses the engine `auto_migrate` drives, and exits non-zero on
    // failure so a bad migration aborts before cutover.
    let helper_start = source
        .find("fn apply_pending_or_exit(")
        .expect("apply_pending_or_exit exists");
    let helper_end = source[helper_start..]
        .find("\n}\n")
        .map_or(source.len(), |end| helper_start + end);
    let helper = &source[helper_start..helper_end];
    assert!(
        helper.contains("crate::migrate::run_pending_locked_with_policy("),
        "must reuse the shared locked applier, not duplicate migration logic"
    );
    assert!(
        helper.contains("std::process::exit(1)"),
        "a failed migration must exit non-zero (abort before cutover)"
    );
}

/// The replay handler's source, between its signature and the next
/// top-level item after the `AppBuilder` impl block.
#[cfg(feature = "reporting")]
fn replay_mode_source(source: &str) -> &str {
    let start = source
        .find("async fn run_replay_mode(self, capsule_path: String)")
        .expect("replay handler exists");
    let end = source
        .find("fn is_static_build_mode()")
        .expect("the mode predicates follow the AppBuilder impl block");
    source
        .get(start..end)
        .expect("the replay handler precedes the mode predicates")
}

#[cfg(feature = "reporting")]
#[test]
fn replay_one_shot_runs_before_server_start() {
    // `autumn replay` sets `AUTUMN_REPLAY_CAPSULE=<path>`. The handler ends in
    // `process::exit`, so the dispatch and the offline contract are checked on source;
    // `failure_capsule_end_to_end` covers the behaviour.
    let source = app_source().replace("\r\n", "\n");
    let run_start = source.find("pub async fn run(self)").expect("run() exists");
    let run_end = source
        .find("async fn run_build_mode(self)")
        .expect("build mode follows run()");
    let run_body = source
        .get(run_start..run_end)
        .expect("run() precedes build mode");

    let dispatch = run_body
        .find("if is_replay_mode()")
        .expect("run() dispatches the replay one-shot");
    let server_start = run_body
        .find("let Self {")
        .expect("run() destructures self to start the server");
    assert!(
        dispatch < server_start,
        "AUTUMN_REPLAY_CAPSULE must be handled before the server-start path"
    );
    let replay_branch = run_body
        .get(dispatch..server_start)
        .expect("the dispatch precedes server start");
    assert!(
        replay_branch.contains("self.run_replay_mode(capsule_path).await;")
            && replay_branch.contains("return;"),
        "the replay one-shot must run then return before server start"
    );

    let handler = replay_mode_source(&source);
    assert!(
        handler.contains("std::process::exit("),
        "the replay handler exits with the verdict's code"
    );
    assert!(
        !handler.contains("axum::serve") && !handler.contains("http_server::serve"),
        "the replay one-shot must never start the server"
    );

    // A replay against a stripped-down router would not be a replay: it rebuilds the
    // serving path's router, state initializers and policy registrations.
    assert!(
        handler.contains("crate::capsule::load_capsule(")
            && handler.contains("crate::capsule::execute(")
            && handler.contains("crate::capsule::print_verdict("),
        "the replay handler loads the capsule, executes it and prints a verdict"
    );
    assert!(
        handler.contains("crate::router::try_build_router_inner(")
            && handler.contains("run_state_initializers(state_initializers, &state);")
            && handler.contains("register(state.policy_registry());"),
        "the replay handler must rebuild the app's real router and state"
    );

    // Replay is offline, and must not arm capture against the stub pool.
    assert!(
        !handler.contains("setup_database(")
            && !handler.contains("initialize_job_runtime")
            && !handler.contains("start_task_scheduler")
            && !handler.contains("preflight_storage("),
        "replay must not run migrations, job workers or storage preflight"
    );
    assert!(
        handler.contains("force_offline_replay_config(&mut config);"),
        "the replay handler must force the offline configuration knobs"
    );

    let forcer_start = source
        .find("fn force_offline_replay_config(")
        .expect("the offline-knob helper exists");
    let forcer = source
        .get(forcer_start..forcer_start.saturating_add(2_000))
        .unwrap_or_default();
    assert!(
        forcer.contains("SessionBackend::Memory"),
        "replay must force the in-memory session store (no Redis)"
    );
    assert!(
        forcer.contains("failure_capture.enabled = false"),
        "replay must not capture a capsule of the replay itself"
    );
}

/// A replay must not reach anything the capsule does not contain. Three
/// live-service escapes are closed here, in the same structural style as
/// the session store below: the outbound HTTP client (a handler that calls
/// a third party would otherwise call the *real* one), the channels backend
/// (whose Redis form spawns a publisher and a listener against the
/// application's live fan-out as soon as the state is built), and the
/// request timeout (real tokio timers, so a debugger breakpoint would
/// cancel the handler and print a mismatch that never happened).
#[cfg(feature = "reporting")]
#[test]
fn replay_reaches_nothing_outside_the_capsule() {
    let source = app_source().replace("\r\n", "\n");
    let handler = replay_mode_source(&source);

    assert!(
        handler.contains("crate::http_client::block_outbound_for_replay();"),
        "the replay handler must block outbound HTTP before rebuilding the app"
    );
    assert!(
        handler.contains("crate::capsule::boundary::block_egress_for_replay();"),
        "the replay handler must block egress outside the HTTP client in every build"
    );
    assert!(
        handler.contains("crate::cache::block_backends_for_replay();"),
        "the replay handler must keep every cache backend offline"
    );
    assert!(
        handler.contains("channels_backend: _replay_ignores_custom_channels_backend,"),
        "the replay handler must drop a custom channels backend, which outranks the \
             forced in-process one"
    );
    assert!(
        !handler.contains("            channels_backend,\n"),
        "the replay handler must not forward the builder's channels backend"
    );

    let forcer_start = source
        .find("fn force_offline_replay_config(")
        .expect("the offline-knob helper exists");
    // Wide enough for the whole helper; widen it as the helper grows.
    let forcer = source
        .get(forcer_start..forcer_start.saturating_add(6_000))
        .unwrap_or_default();
    assert!(
        forcer.contains("config.channels.backend = crate::config::ChannelBackend::InProcess;"),
        "replay must force the in-process channels backend (no Redis fan-out)"
    );
    assert!(
        forcer.contains("config.server.timeouts.request_timeout_ms = None;"),
        "replay must clear the wall-clock request deadline"
    );
    // #2351: a shadow mirror has its own client and is not a handler effect.
    assert!(
        forcer.contains("config.shadow.enabled = false;"),
        "replay must not mirror traffic to a shadow target"
    );
}

/// #2351 item 7: a replayed mail-sending route reaches the mail seam. The
/// replay installs a mailer whose sends are served from the tape.
#[cfg(all(feature = "reporting", feature = "mail"))]
#[test]
fn replay_installs_a_tape_backed_mailer() {
    let source = app_source().replace("\r\n", "\n");
    let handler = replay_mode_source(&source);
    let install = "crate::mail::install_replay_mailer(&state, &config.mail, builder_mail_queue);";
    assert!(
        handler.contains(install),
        "the replay handler must install the tape-backed mailer"
    );
    // Production installs the mailer before the state initializers, so an initializer
    // can read it. Replay does too, and again after them, to replace a live one an
    // initializer installed.
    let initializers = handler
        .find("run_state_initializers(state_initializers, &state);")
        .expect("the replay handler runs the state initializers");
    let first = handler.find(install).expect("installed");
    let last = handler.rfind(install).expect("installed");
    assert!(first < initializers, "installed before the initializers");
    assert!(last > initializers, "and again after them");
    // With `outbox.enabled`, production's mailer has the outbox's queue. Replay counts
    // it before the first install.
    #[cfg(feature = "db")]
    {
        let outbox = handler
            .find("crate::outbox::installs_mail_queue(&state, &config.outbox)")
            .expect("the replay handler counts the outbox's mail queue");
        assert!(outbox < first, "counted before the mailer is installed");
    }
}

/// Codex review on #3222: replay installs a builder's cache before the
/// state initializers, and a startup hook's cache after them, as
/// production did.
#[cfg(feature = "reporting")]
#[test]
fn replay_installs_each_cache_where_production_did() {
    let source = app_source().replace("\r\n", "\n");
    let handler = replay_mode_source(&source);
    let initializers = handler
        .find("run_state_initializers(state_initializers, &state);")
        .expect("the replay handler runs the state initializers");
    let builder = handler
        .find("crate::cache::install_replay_cache(cache_backend.is_some())")
        .expect("installs a builder's cache");
    let late = handler
        .find("crate::cache::install_late_replay_cache(&state, &capsule.effects)")
        .expect("installs a startup hook's cache");
    assert!(builder < initializers && late > initializers);
}

/// The knobs the helper forces, checked on a real configuration rather than
/// on its source: everything a replay must not honour, in one place.
#[cfg(feature = "reporting")]
#[test]
fn the_offline_replay_config_reaches_no_live_service() {
    let mut config = AutumnConfig::default();
    config.failure_capture.enabled = true;
    config.session.backend = crate::session::SessionBackend::Redis;
    config.channels.backend = crate::config::ChannelBackend::Redis;
    config.server.timeouts.request_timeout_ms = Some(30_000);
    // Every other config-driven store the request path can reach, as production sets it.
    config.security.rate_limit.backend = crate::security::config::RateLimitBackend::Redis;
    config.idempotency.backend = crate::config::IdempotencyBackend::Redis;
    config.security.submit_token.backend = Some(crate::config::IdempotencyBackend::Redis);
    config.security.webhooks.replay.backend = crate::webhook::WebhookReplayBackend::Redis;
    config.cache.backend = crate::config::CacheBackend::Redis;
    config.jobs.backend = "redis".to_owned();

    force_offline_replay_config(&mut config);

    assert!(
        !config.failure_capture.enabled,
        "a replay must not capture a capsule of itself"
    );
    assert_eq!(
        config.session.backend,
        crate::session::SessionBackend::Memory
    );
    assert!(config.session.allow_memory_in_production);
    assert_eq!(
        config.channels.backend,
        crate::config::ChannelBackend::InProcess,
        "a replayed app must not dial the application's Redis fan-out"
    );
    assert_eq!(
        config.server.timeouts.request_timeout_ms, None,
        "a deterministic offline replay has no wall-clock deadline — and a \
             breakpoint held in a debugger must not cancel the handler"
    );
    // A replayed request writes to each middleware store, so leaving one on the
    // deployment's Redis would make diagnosing a failure mutate live state.
    assert_eq!(
        config.security.rate_limit.backend,
        crate::security::config::RateLimitBackend::Memory,
        "a replay must not consume the deployment's shared rate-limit budget"
    );
    assert_eq!(
        config.idempotency.backend,
        crate::config::IdempotencyBackend::Memory,
        "a replay must not take an idempotency key or its in-flight lock"
    );
    assert!(config.idempotency.allow_memory_in_production);
    assert_eq!(
        config.security.submit_token.backend,
        Some(crate::config::IdempotencyBackend::Memory),
        "submit tokens inherit the idempotency backend when unset, so a replay \
             must pin them explicitly rather than rely on that inheritance"
    );
    assert_eq!(
        config.security.webhooks.replay.backend,
        crate::webhook::WebhookReplayBackend::Memory,
        "a replay must not insert or delete webhook replay-protection keys"
    );
    assert!(config.security.webhooks.replay.allow_memory_in_production);
    assert_eq!(
        config.cache.backend,
        crate::config::CacheBackend::Memory,
        "a `#[cached]` handler must not read or populate the shared cache"
    );
    assert_eq!(
        config.jobs.backend, "local",
        "a job enqueued during a replay must not reach a queue a live worker drains"
    );
}

/// Forcing `session.backend = memory` is not enough on its own: a store
/// installed with `with_session_store(...)` *outranks* the config in
/// `apply_session_layer`, so passing it through would let a replay dial —
/// and mutate — the application's live Redis or database session backend,
/// or 503 when that backend is unreachable. The replay router must be built
/// with no custom store so the forced memory backend is what applies.
#[cfg(feature = "reporting")]
#[test]
fn replay_never_uses_the_applications_custom_session_store() {
    let source = app_source().replace("\r\n", "\n");
    let handler = replay_mode_source(&source);

    assert!(
        handler.contains("session_store: None,"),
        "the replay router context must be built with no custom session store"
    );
    assert!(
        !handler.contains("            session_store,"),
        "the replay handler must not forward the builder's session store; \
             a custom store outranks the forced memory backend"
    );
}

#[cfg(feature = "reporting")]
#[test]
fn replay_never_invokes_a_custom_config_loader() {
    // A Windows checkout (`core.autocrlf`) has CRLF line endings, which the
    // `\n`-embedding pattern below would never match.
    let source = app_source().replace("\r\n", "\n");
    let handler = replay_mode_source(&source);

    assert!(
        handler.contains("_replay_ignores_custom_config_loader = config_loader_factory"),
        "the replay handler must drop the builder's config loader — the documented \
             implementations call live services (Secrets Manager, Vault, Consul, HTTP)"
    );
    assert!(
        handler.contains("load_config_and_telemetry(\n            None,"),
        "replay must load configuration through the default local path, never a \
             custom loader"
    );
}

#[cfg(feature = "reporting")]
#[test]
fn replay_mode_reads_capsule_env_var() {
    temp_env::with_var(
        "AUTUMN_REPLAY_CAPSULE",
        Some("tmp/capsules/abc.json"),
        || {
            assert!(is_replay_mode(), "a capsule path selects the replay path");
            assert_eq!(
                replay_capsule_from_env().as_deref(),
                Some("tmp/capsules/abc.json")
            );
        },
    );
    temp_env::with_var("AUTUMN_REPLAY_CAPSULE", Some("  spaced.json  "), || {
        assert_eq!(
            replay_capsule_from_env().as_deref(),
            Some("spaced.json"),
            "a shell-quoted path must be trimmed"
        );
    });
    temp_env::with_var("AUTUMN_REPLAY_CAPSULE", Some("   "), || {
        assert!(
            !is_replay_mode(),
            "a blank value must fall through to the normal boot path"
        );
    });
    temp_env::with_var("AUTUMN_REPLAY_CAPSULE", None::<&str>, || {
        assert!(!is_replay_mode(), "unset must not select the replay path");
    });
}

#[cfg(feature = "db")]
#[test]
fn hooked_repository_apps_include_hook_queue_framework_migration() {
    let migrations = migrations_with_repository_framework_migrations(
        vec![(
            "app",
            APP_TEST_MIGRATIONS,
            crate::migrate::MigrationScope::Everywhere,
            None,
        )],
        FrameworkTables {
            hook_queue: true,
            version_history: false,
            derivations: false,
        },
        RepositoryCommitHookQueueMigrationMode::Runtime,
    );
    let names = migration_names(&migrations);

    assert!(
        names
            .iter()
            .any(|name| name == REPOSITORY_COMMIT_HOOK_QUEUE_MIGRATION),
        "hooked repository apps must auto-register the durable hook queue migration"
    );
    assert!(
        names.iter().all(|name| !name.contains("api_tokens")),
        "hooked repository apps must not auto-register unrelated framework migrations: {names:?}"
    );
}

#[cfg(feature = "db")]
#[test]
fn runtime_hooked_apps_include_hook_queue_framework_migration_without_app_migrations() {
    let migrations = migrations_with_repository_framework_migrations(
        Vec::new(),
        FrameworkTables {
            hook_queue: true,
            version_history: false,
            derivations: false,
        },
        RepositoryCommitHookQueueMigrationMode::Runtime,
    );
    let names = migration_names(&migrations);

    assert!(
        names
            .iter()
            .any(|name| name == REPOSITORY_COMMIT_HOOK_QUEUE_MIGRATION),
        "runtime hooked repository apps must install the durable hook queue even when app migrations are managed elsewhere"
    );
}

#[cfg(feature = "db")]
#[test]
fn versioned_repository_apps_include_version_history_framework_migration() {
    let migrations = migrations_with_repository_framework_migrations(
        vec![(
            "app",
            APP_TEST_MIGRATIONS,
            crate::migrate::MigrationScope::Everywhere,
            None,
        )],
        FrameworkTables {
            hook_queue: false,
            version_history: true,
            derivations: false,
        },
        RepositoryCommitHookQueueMigrationMode::Runtime,
    );
    let names = migration_names(&migrations);

    assert!(
        names.iter().any(|name| name == VERSION_HISTORY_MIGRATION),
        "versioned repository apps must auto-register the version-history migration"
    );
    assert!(
        names
            .iter()
            .all(|name| !name.contains("repository_commit_hook_queue")),
        "versioned-only repository apps must not auto-register the durable hook queue: {names:?}"
    );
}

#[cfg(feature = "db")]
#[test]
fn runtime_versioned_apps_include_version_history_framework_migration_without_app_migrations() {
    let migrations = migrations_with_repository_framework_migrations(
        Vec::new(),
        FrameworkTables {
            hook_queue: false,
            version_history: true,
            derivations: false,
        },
        RepositoryCommitHookQueueMigrationMode::Runtime,
    );
    let names = migration_names(&migrations);

    assert!(
        names.iter().any(|name| name == VERSION_HISTORY_MIGRATION),
        "runtime versioned repository apps must install version history even when app migrations are managed elsewhere"
    );
}

#[cfg(feature = "db")]
#[test]
fn static_builds_do_not_auto_add_hook_queue_when_no_migrations_registered() {
    let migrations = migrations_with_repository_framework_migrations(
        Vec::new(),
        FrameworkTables {
            hook_queue: true,
            version_history: true,
            derivations: true,
        },
        RepositoryCommitHookQueueMigrationMode::StaticBuild,
    );

    assert!(
        migrations.is_empty(),
        "static/export builds that pass no migrations must not mutate the database"
    );
}

#[cfg(feature = "db")]
#[test]
fn directory_migration_required_only_at_runtime_with_shards_and_routing() {
    use RepositoryCommitHookQueueMigrationMode::{Runtime, StaticBuild};

    // Routing on, shards present, runtime boot.
    assert!(directory_migration_is_required(
        DirectoryRouting::Enabled,
        true,
        Runtime
    ));

    // A static build never creates the table, even with routing and shards.
    assert!(!directory_migration_is_required(
        DirectoryRouting::Enabled,
        true,
        StaticBuild
    ));

    // Routing off, or no shards.
    assert!(!directory_migration_is_required(
        DirectoryRouting::Disabled,
        true,
        Runtime
    ));
    assert!(!directory_migration_is_required(
        DirectoryRouting::Enabled,
        false,
        Runtime
    ));
}

#[test]
fn shard_map_migration_required_only_at_runtime_with_shards() {
    use RepositoryCommitHookQueueMigrationMode::{Runtime, StaticBuild};

    // Shards present, runtime boot.
    assert!(shard_map_migration_is_required(true, Runtime));

    // A static build never creates the table.
    assert!(!shard_map_migration_is_required(true, StaticBuild));

    // No shards.
    assert!(!shard_map_migration_is_required(false, Runtime));
}

#[cfg(feature = "db")]
#[test]
fn unhooked_apps_do_not_auto_add_hook_queue_framework_migration() {
    let migrations = migrations_with_repository_framework_migrations(
        Vec::new(),
        FrameworkTables {
            hook_queue: false,
            version_history: false,
            derivations: false,
        },
        RepositoryCommitHookQueueMigrationMode::Runtime,
    );

    assert!(
        migrations.is_empty(),
        "unhooked apps should not get durable hook queue migrations for free"
    );
}

#[cfg(feature = "db")]
#[test]
fn apps_with_a_derivation_include_the_derivation_state_migration() {
    let migrations = migrations_with_repository_framework_migrations(
        vec![(
            "app",
            APP_TEST_MIGRATIONS,
            crate::migrate::MigrationScope::Everywhere,
            None,
        )],
        FrameworkTables {
            hook_queue: false,
            version_history: false,
            derivations: true,
        },
        RepositoryCommitHookQueueMigrationMode::Runtime,
    );
    let names = migration_names(&migrations);

    assert!(
        names.iter().any(|name| name == DERIVATION_MIGRATION),
        "an app that declares a `#[derivation]` must auto-register its \
             backfill state table: {names:?}"
    );
    assert!(
        names.iter().all(|name| !name.contains("version_history")),
        "a derivation alone must not drag in unrelated framework tables: {names:?}"
    );
}

#[cfg(feature = "db")]
#[test]
fn apps_without_a_derivation_do_not_get_the_state_table() {
    // The whole feature is gated on a linked descriptor, so an app that
    // declares none pays for none of it, not even an empty table.
    let migrations = migrations_with_repository_framework_migrations(
        vec![(
            "app",
            APP_TEST_MIGRATIONS,
            crate::migrate::MigrationScope::Everywhere,
            None,
        )],
        FrameworkTables {
            hook_queue: false,
            version_history: false,
            derivations: false,
        },
        RepositoryCommitHookQueueMigrationMode::Runtime,
    );
    assert!(
        !migration_names(&migrations)
            .iter()
            .any(|name| name == DERIVATION_MIGRATION)
    );
}

#[cfg(feature = "db")]
fn migration_names_where(
    migrations: &[crate::migrate::RegisteredMigrations],
    keep: impl Fn(crate::migrate::MigrationScope) -> bool,
) -> Vec<String> {
    use diesel::migration::{Migration, MigrationSource as _};
    use diesel::pg::Pg;

    migrations
        .iter()
        .filter(|(_, _, scope, _)| keep(*scope))
        .flat_map(|(_, source, _, _)| {
            let migrations: Vec<Box<dyn Migration<Pg>>> = source.migrations().unwrap();
            migrations
        })
        .map(|migration| migration.name().to_string())
        .collect()
}

#[cfg(feature = "db")]
fn migration_names(migrations: &[crate::migrate::RegisteredMigrations]) -> Vec<String> {
    use diesel::migration::{Migration, MigrationSource as _};
    use diesel::pg::Pg;

    migrations
        .iter()
        .flat_map(|(_, source, _, _)| {
            let migrations: Vec<Box<dyn Migration<Pg>>> = source.migrations().unwrap();
            migrations
        })
        .map(|migration| migration.name().to_string())
        .collect()
}

#[cfg(feature = "db")]
#[test]
fn control_framework_filter_skips_control_but_keeps_shard_required_sets() {
    // The full control set is skipped on shards...
    assert!(crate::migrate::is_control_framework_set(
        &crate::migrate::FRAMEWORK_MIGRATIONS
    ));
    // ...but the standalone shard-required sets are kept, even though the control
    // set duplicates their migrations.
    assert!(!crate::migrate::is_control_framework_set(
        &crate::version_history::VERSION_HISTORY_MIGRATIONS
    ));
    assert!(!crate::migrate::is_control_framework_set(
        &crate::repository_commit_hooks::REPOSITORY_COMMIT_HOOK_MIGRATIONS
    ));
    assert!(!crate::migrate::is_control_framework_set(
        &crate::derivation::DERIVATION_MIGRATIONS
    ));
}

#[cfg(feature = "db")]
#[test]
fn sharded_app_with_full_framework_still_gets_shard_required_sets() {
    use diesel::migration::{Migration, MigrationSource as _};
    use diesel::pg::Pg;

    // The control set contains the hook-queue and version-history migrations but is
    // stripped from shards, so the standalone sets must still be appended for shards.
    let migrations = migrations_with_repository_framework_migrations(
        vec![(
            "app",
            crate::migrate::FRAMEWORK_MIGRATIONS,
            crate::migrate::MigrationScope::Everywhere,
            None,
        )],
        FrameworkTables {
            hook_queue: true,
            version_history: true,
            derivations: true,
        },
        RepositoryCommitHookQueueMigrationMode::Runtime,
    );

    // What the shard apply loop runs: every set except the control framework set.
    let shard_names: Vec<String> = migrations
        .iter()
        .filter(|(_, set, _, _)| !crate::migrate::is_control_framework_set(set))
        .flat_map(|(_, set, _, _)| {
            let ms: Vec<Box<dyn Migration<Pg>>> = set.migrations().unwrap_or_default();
            ms.into_iter()
                .map(|m| m.name().to_string())
                .collect::<Vec<_>>()
        })
        .collect();

    assert!(
        shard_names
            .iter()
            .any(|name| name == REPOSITORY_COMMIT_HOOK_QUEUE_MIGRATION),
        "shards must receive the commit-hook queue migration even when the full \
             control framework set is also registered: {shard_names:?}"
    );
    assert!(
        shard_names
            .iter()
            .any(|name| name == VERSION_HISTORY_MIGRATION),
        "shards must receive the version-history migration even when the full \
             control framework set is also registered: {shard_names:?}"
    );
    assert!(
        shard_names.iter().any(|name| name == DERIVATION_MIGRATION),
        "shards maintain derivations too, so they need the state table: \
             {shard_names:?}"
    );
}

#[cfg(feature = "db")]
#[test]
fn migrations_in_schema_records_the_schema() {
    const SET: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("tests/fixtures/plugin_migrations_ok");
    let builder = app()
        .migrations_in_schema("marketing", SET)
        .plugin_migrations_in_schema("test-plugin", "admin", SET)
        .migrations(SET);
    let got: Vec<_> = builder.migrations.iter().map(|m| (m.0, m.2, m.3)).collect();
    let everywhere = crate::migrate::MigrationScope::Everywhere;
    assert_eq!(
        got,
        [
            ("app", everywhere, Some("marketing")),
            ("test-plugin", everywhere, Some("admin")),
            ("app", everywhere, None),
        ]
    );
    let control: Vec<_> = control_sets(&builder.migrations, false)
        .map(|(_, s)| s)
        .collect();
    assert_eq!(control, [Some("marketing"), Some("admin"), None]);
}

#[cfg(feature = "db")]
#[test]
fn plugin_migrations_registers_alongside_app_migrations() {
    const APP_MIGRATIONS: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("../../examples/todo-app/migrations");
    const PLUGIN_MIGRATIONS: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("tests/fixtures/plugin_migrations_ok");

    let builder = app()
        .migrations(APP_MIGRATIONS)
        .plugin_migrations("test-plugin", PLUGIN_MIGRATIONS);

    let names = migration_names(&builder.migrations);
    assert!(
        names.iter().any(|n| n == "00000000000000_create_todos"),
        "app-registered migrations must still be applied: {names:?}"
    );
    assert!(
        names.iter().any(|n| n == "20260101000000_create_gizmos"),
        "plugin-registered migrations must be applied too: {names:?}"
    );
}

#[cfg(feature = "db")]
#[test]
fn migrations_for_records_the_scope_of_each_set() {
    use crate::migrate::MigrationScope;
    const CONTROL: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("tests/fixtures/scope_control_migrations");
    const SHARDS: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("tests/fixtures/scope_shard_migrations");
    const EVERYWHERE: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("tests/fixtures/plugin_migrations_ok");

    let builder = app()
        .migrations(EVERYWHERE)
        .migrations_for(MigrationScope::Control, CONTROL)
        .migrations_for(MigrationScope::Shards, SHARDS);

    let scopes: Vec<MigrationScope> = builder.migrations.iter().map(|m| m.2).collect();
    assert_eq!(
        scopes,
        [
            MigrationScope::Everywhere,
            MigrationScope::Control,
            MigrationScope::Shards
        ]
    );
    let control = migration_names_where(&builder.migrations, MigrationScope::reaches_control);
    let shards = migration_names_where(&builder.migrations, MigrationScope::reaches_shards);
    assert!(control.contains(&"20261101000000_create_scope_control_rows".to_owned()));
    assert!(!control.contains(&"20261101000001_create_scope_shard_rows".to_owned()));
    assert!(shards.contains(&"20261101000001_create_scope_shard_rows".to_owned()));
    assert!(!shards.contains(&"20261101000000_create_scope_control_rows".to_owned()));
    for names in [&control, &shards] {
        assert!(names.contains(&"20260101000000_create_gizmos".to_owned()));
    }
}

/// A control-only set and a shard-only set that share a version never
/// share a database: neither side renames the other's migration.
#[cfg(feature = "db")]
#[test]
fn scoped_sets_get_one_collision_map_per_side() {
    use crate::migrate::{MigrationScope, compute_migration_disambiguation};
    const CONTROL: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("tests/fixtures/scope_control_collide_migrations");
    const SHARDS: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("tests/fixtures/scope_shard_migrations");

    let scoped = vec![
        ("app", CONTROL, MigrationScope::Control, None),
        ("app", SHARDS, MigrationScope::Shards, Some("tenant")),
    ];
    for side in [
        MigrationScope::reaches_control,
        MigrationScope::reaches_shards,
    ] {
        let sets = migration_sets_for_disambiguation(&scoped, false, side);
        assert_eq!(sets.len(), 1);
        assert!(compute_migration_disambiguation(&sets).is_empty());
    }
    let control: Vec<_> = control_sets(&scoped, false).collect();
    let shards: Vec<_> = shard_sets(&scoped).collect();
    assert!(std::ptr::eq(control[0].0, std::ptr::from_ref(&scoped[0].1)) && control.len() == 1);
    assert!(std::ptr::eq(shards[0].0, std::ptr::from_ref(&scoped[1].1)) && shards.len() == 1);
    assert_eq!((control[0].1, shards[0].1), (None, Some("tenant")));

    // Unscoped, the same two sets collide.
    let everywhere = vec![
        ("app", CONTROL, MigrationScope::Everywhere, None),
        ("app", SHARDS, MigrationScope::Everywhere, None),
    ];
    let sets =
        migration_sets_for_disambiguation(&everywhere, false, MigrationScope::reaches_control);
    assert_eq!(compute_migration_disambiguation(&sets).len(), 1);
}

/// A plugin can scope its set. The set keeps the plugin's name.
#[cfg(feature = "db")]
#[test]
fn plugin_migrations_for_records_its_name_and_scope() {
    use crate::migrate::MigrationScope;
    const CONTROL: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("tests/fixtures/scope_control_migrations");
    const SHARDS: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("tests/fixtures/scope_shard_migrations");

    let builder = app()
        .plugin_migrations_for("harvest", MigrationScope::Control, CONTROL)
        .plugin_migrations_for("harvest", MigrationScope::Shards, SHARDS);

    let registered: Vec<(&str, MigrationScope)> = builder
        .migrations
        .iter()
        .map(|(name, _, scope, _)| (*name, *scope))
        .collect();
    assert_eq!(
        registered,
        [
            ("harvest", MigrationScope::Control),
            ("harvest", MigrationScope::Shards)
        ]
    );
}

/// With no shard and no fleet, the control database is the only
/// database. It takes every scope, and its collision map reads every set.
#[cfg(feature = "db")]
#[test]
fn the_only_database_takes_every_scope() {
    use crate::migrate::{MigrationScope, compute_migration_disambiguation};
    const CONTROL: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("tests/fixtures/scope_control_collide_migrations");
    const SHARDS: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("tests/fixtures/scope_shard_migrations");

    let scoped = vec![
        ("app", CONTROL, MigrationScope::Control, None),
        ("app", SHARDS, MigrationScope::Shards, None),
    ];
    let mut config = AutumnConfig::default();
    assert!(control_is_only_database(&config));
    assert_eq!(control_sets(&scoped, true).count(), 2);
    let sets = migration_sets_for_disambiguation(&scoped, false, control_takes(true));
    assert_eq!(sets.len(), 2);
    assert_eq!(
        compute_migration_disambiguation(&sets).len(),
        1,
        "the two sets share one database, so their shared version gets a substitute"
    );

    config.database.fleet = Some(crate::config::DatabaseFleetConfig {
        mode: crate::fleet_layout::FleetMode::Tenant,
        root: "fleet".to_owned(),
        path: None,
        max_open: 4,
        max_resident_bytes: 0,
        pool_size: 1,
        create_on_demand: None,
        idle_close_secs: 0,
        restore_missing: false,
        ownership: None,
        replica_retention_after_delete: std::time::Duration::ZERO,
        restore_check_sample: 0,
        replication_workers: 4,
        replica_key: None,
        min_residency: std::time::Duration::from_secs(2),
        max_open_policy: crate::config::FleetMaxOpenPolicy::Soft,
        mmap_size: 0,
        cache_size_kib: 0,
    });
    assert!(!control_is_only_database(&config));
    assert_eq!(control_sets(&scoped, false).count(), 1);
    let sets = migration_sets_for_disambiguation(&scoped, false, control_takes(false));
    assert_eq!(sets.len(), 1);
}

/// The framework control set applies as `Control` in each registered
/// scope, so it never reaches a shard. Other sets keep their scope.
#[cfg(feature = "db")]
#[test]
fn the_framework_set_applies_as_control() {
    use crate::migrate::{MigrationScope, applied_scope};
    const SHARDS: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("tests/fixtures/scope_shard_migrations");

    assert_eq!(
        applied_scope(
            &crate::migrate::FRAMEWORK_MIGRATIONS,
            MigrationScope::Everywhere
        ),
        MigrationScope::Control
    );
    assert_eq!(
        applied_scope(
            &crate::migrate::FRAMEWORK_MIGRATIONS,
            MigrationScope::Control
        ),
        MigrationScope::Control
    );
    assert_eq!(
        applied_scope(
            &crate::migrate::FRAMEWORK_MIGRATIONS,
            MigrationScope::Shards
        ),
        MigrationScope::Control,
        "registered for the shards, the control-plane set still stays off them"
    );
    for scope in [
        MigrationScope::Everywhere,
        MigrationScope::Control,
        MigrationScope::Shards,
    ] {
        assert_eq!(applied_scope(&SHARDS, scope), scope);
    }
    assert_eq!(
        applied_scope(
            &crate::version_history::VERSION_HISTORY_MIGRATIONS,
            MigrationScope::Everywhere
        ),
        MigrationScope::Everywhere,
        "a shard-required framework set still reaches the shards"
    );
}

#[cfg(feature = "db")]
#[test]
fn plugin_migrations_registration_never_panics_on_version_collision() {
    // An app and a plugin migration share the placeholder version `00000000000000`
    // with different content. Registration must succeed: the collision is resolved at
    // apply time, and rejecting it here would block the plugin until someone renamed
    // a migration in a dependency they may not control.
    const APP_MIGRATIONS: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("../../examples/todo-app/migrations");
    const COLLIDING_PLUGIN_MIGRATIONS: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("tests/fixtures/plugin_migrations_collision");

    let builder = app()
        .migrations(APP_MIGRATIONS)
        .plugin_migrations("test-plugin", COLLIDING_PLUGIN_MIGRATIONS);

    let names = migration_names(&builder.migrations);
    assert!(
        names.iter().any(|n| n == "00000000000000_create_todos"),
        "the app's own colliding migration must still be registered: {names:?}"
    );
    assert!(
        names.iter().any(|n| n == "00000000000000_create_gadgets"),
        "the plugin's colliding migration must still be registered: {names:?}"
    );
}

#[cfg(feature = "db")]
#[test]
fn plugin_migrations_does_not_panic_on_identical_resubmission() {
    // The same set twice (two plugins sharing a migrations bundle) is harmless
    // duplication, not a collision.
    const PLUGIN_MIGRATIONS: crate::migrate::EmbeddedMigrations =
        diesel_migrations::embed_migrations!("tests/fixtures/plugin_migrations_ok");

    let _ = app()
        .plugin_migrations("plugin-a", PLUGIN_MIGRATIONS)
        .plugin_migrations("plugin-b", PLUGIN_MIGRATIONS);
}

// Postgres only: SQLite refuses a distinct `replica_url` at config validation and at
// topology build. Gated rather than rewritten, so no test asserts a refused config.
#[cfg(not(feature = "sqlite"))]
#[cfg(feature = "db")]
#[test]
fn configure_replica_migration_check_stores_recheck_urls() {
    let mut config = AutumnConfig::default();
    config.database.primary_url = Some("postgres://localhost/primary".to_owned());
    config.database.replica_url = Some("postgres://localhost/replica".to_owned());
    let topology = crate::db::create_topology(&config.database)
        .expect("topology should build")
        .expect("database should be configured");

    let state = build_state(
        &config,
        Some(&topology),
        None,
        #[cfg(feature = "ws")]
        None,
    );

    assert!(
        state.probes().replica_migration_check().is_none(),
        "build_state should not enable migration checks without registered migrations"
    );

    configure_replica_migration_check(
        &state,
        Some((
            "postgres://localhost/primary".to_owned(),
            "postgres://localhost/replica".to_owned(),
        )),
    );

    let check = state
        .probes()
        .replica_migration_check()
        .expect("replica migration check should be configured");

    assert_eq!(check.primary_url, "postgres://localhost/primary");
    assert_eq!(check.replica_url, "postgres://localhost/replica");
}

// Postgres only: SQLite refuses a distinct `replica_url` at config validation and at
// topology build. Gated rather than rewritten, so no test asserts a refused config.
#[cfg(not(feature = "sqlite"))]
#[cfg(feature = "db")]
#[tokio::test]
async fn replica_migration_readiness_marks_ready_endpoint_degraded() {
    let mut config = AutumnConfig::default();
    config.database.primary_url = Some("postgres://localhost/primary".to_owned());
    config.database.primary_pool_size = Some(5);
    config.database.replica_url = Some("postgres://localhost/replica".to_owned());
    config.database.replica_pool_size = Some(2);
    config.database.replica_fallback = crate::config::ReplicaFallback::FailReadiness;
    let topology = crate::db::create_topology(&config.database)
        .expect("topology should build")
        .expect("database should be configured");
    let state = build_state(
        &config,
        Some(&topology),
        None,
        #[cfg(feature = "ws")]
        None,
    );

    apply_replica_migration_readiness(
        &state,
        Some(crate::migrate::ReplicaMigrationReadiness::Stale {
            primary_latest: Some("00000000000002".to_owned()),
            replica_latest: Some("00000000000001".to_owned()),
        }),
    );

    let (status, _) = crate::probe::readiness_response(&state).await;

    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

#[cfg(feature = "db")]
#[tokio::test]
async fn blocking_replica_migration_readiness_reports_unknown_connection_errors() {
    let readiness = crate::migrate::check_replica_migration_readiness_blocking(
        "not-a-primary-url".to_owned(),
        "not-a-replica-url".to_owned(),
    )
    .await;

    assert!(matches!(
        readiness,
        crate::migrate::ReplicaMigrationReadiness::Unknown(_)
    ));
}

#[cfg(feature = "ws")]
#[test]
fn with_channels_backend_overrides_config_driven_backend_selection() {
    let builder = app().with_channels_backend(crate::channels::LocalChannelsBackend::new(4));
    let AppBuilder {
        channels_backend, ..
    } = builder;
    assert!(channels_backend.is_some());

    let mut config = AutumnConfig::default();
    config.channels.backend = crate::config::ChannelBackend::Redis;
    config.channels.redis.url = None;

    let state = build_state(
        &config,
        #[cfg(feature = "db")]
        None,
        #[cfg(feature = "db")]
        None,
        #[cfg(feature = "ws")]
        channels_backend,
    );
    let mut rx = state.channels().subscribe("override");

    state
        .broadcast()
        .publish("override", "ok")
        .expect("custom local backend should publish");

    assert_eq!(rx.try_recv().expect("message should arrive").as_str(), "ok");
}

/// Helper to create a simple GET route for testing.
pub fn test_get_route(path: &'static str, name: &'static str) -> Route {
    Route {
        method: http::Method::GET,
        path,
        handler: axum::routing::get(|| async { "ok" }),
        name,
        api_doc: crate::openapi::ApiDoc {
            method: "GET",
            path,
            operation_id: name,
            success_status: 200,
            ..Default::default()
        },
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

#[cfg(feature = "i18n")]
fn test_i18n_bundle(key: &str, value: &str) -> Arc<crate::i18n::Bundle> {
    let mut messages = std::collections::HashMap::new();
    let mut en = std::collections::HashMap::new();
    en.insert(key.to_owned(), value.to_owned());
    messages.insert("en".to_owned(), en);
    Arc::new(crate::i18n::Bundle::from_messages(
        messages,
        &crate::i18n::I18nConfig::default(),
    ))
}

#[cfg(feature = "i18n")]
#[test]
fn i18n_auto_defers_loading_until_runtime_config_is_available() {
    let builder = app().i18n_auto();

    assert!(builder.i18n_bundle.is_none());
    assert!(builder.i18n_auto_load);
}

// ── exclude_static_routes_from_locale_prefix (#1251) ──────────────────
//
// Pre-rendering requests each `#[static_get]` path unprefixed and rejects a non-2xx.
// Without the exclusion, `locale_prefix_enabled` would turn that into a 308 and break
// `autumn build` for every app with a static route.

#[cfg(feature = "i18n")]
fn static_meta(path: &'static str) -> crate::static_gen::StaticRouteMeta {
    crate::static_gen::StaticRouteMeta {
        path,
        name: "test_static_route",
        revalidate: None,
        params_fn: None,
        seo: crate::seo::SeoRouteDefaults::EMPTY,
        content_type: None,
    }
}

#[cfg(feature = "i18n")]
#[test]
fn static_routes_are_excluded_when_locale_prefix_is_enabled() {
    let mut config = AutumnConfig::default();
    config.i18n.locale_prefix_enabled = true;
    let metas = vec![static_meta("/about"), static_meta("/pricing")];

    exclude_static_routes_from_locale_prefix(&mut config, &metas);

    assert_eq!(
        config.i18n.locale_prefix_exclude_exact,
        vec!["/about".to_owned(), "/pricing".to_owned()],
        "static routes must be tracked as EXACT exclusions, not prefix \
             exclusions — see the sibling `static_route_exclusion_does_not_leak_into_a_dynamic_sibling` test"
    );
    assert!(
        config.i18n.locale_prefix_exclude.is_empty(),
        "must not write static route paths into the prefix-matched exclude list"
    );
}

#[cfg(feature = "i18n")]
#[test]
fn static_route_exclusion_is_a_noop_when_locale_prefix_is_disabled() {
    let mut config = AutumnConfig::default();
    assert!(!config.i18n.locale_prefix_enabled);
    let metas = vec![static_meta("/about")];

    exclude_static_routes_from_locale_prefix(&mut config, &metas);

    assert!(
        config.i18n.locale_prefix_exclude_exact.is_empty(),
        "must not touch the exact-exclude list when the feature is off"
    );
}

#[cfg(feature = "i18n")]
#[test]
fn static_route_exclusion_preserves_existing_exclude_entries() {
    let mut config = AutumnConfig::default();
    config.i18n.locale_prefix_enabled = true;
    config.i18n.locale_prefix_exclude = vec!["/api".to_owned()];
    config.i18n.locale_prefix_exclude_exact = vec!["/contact".to_owned()];
    let metas = vec![static_meta("/about")];

    exclude_static_routes_from_locale_prefix(&mut config, &metas);

    assert_eq!(
        config.i18n.locale_prefix_exclude,
        vec!["/api".to_owned()],
        "must not touch the user-configured prefix-exclude list"
    );
    assert_eq!(
        config.i18n.locale_prefix_exclude_exact,
        vec!["/contact".to_owned(), "/about".to_owned()]
    );
}

#[cfg(feature = "i18n")]
#[test]
fn static_route_exclusion_preserves_a_root_static_route_path_verbatim() {
    let mut config = AutumnConfig::default();
    config.i18n.locale_prefix_enabled = true;
    let metas = vec![static_meta("/")];

    exclude_static_routes_from_locale_prefix(&mut config, &metas);

    assert_eq!(
        config.i18n.locale_prefix_exclude_exact,
        vec!["/".to_owned()]
    );
}

/// Codex review (P1): `AppState` caches an `AutumnConfig` snapshot
/// (`build_state` clones it in before `exclude_static_routes_from_locale_prefix`
/// runs) — `run()`/`run_build_mode()` must re-`insert_extension` the
/// mutated config afterward, or `tenancy_middleware` (which reads config
/// via `state.extension::<AutumnConfig>()`) would keep seeing the stale,
/// pre-exclusion copy and could misjudge whether a `/{locale}`-look-alike
/// path was ever actually locale-prefixed.
#[cfg(feature = "i18n")]
#[test]
fn appstate_config_extension_reflects_static_route_exclusions_after_refresh() {
    let mut config = AutumnConfig::default();
    config.i18n.locale_prefix_enabled = true;
    let state = crate::state::AppState::for_test();
    // `build_state`'s snapshot, taken before the exclusion.
    state.insert_extension(config.clone());

    let metas = vec![static_meta("/about")];
    exclude_static_routes_from_locale_prefix(&mut config, &metas);
    // Re-insert so the snapshot matches the config the router was built with.
    state.insert_extension(config.clone());

    let stored = state
        .extension::<AutumnConfig>()
        .expect("config extension must be installed");
    assert_eq!(
        stored.i18n.locale_prefix_exclude_exact,
        vec!["/about".to_owned()],
        "AppState's config snapshot must reflect the static-route exclusion, \
             not the stale pre-mutation copy"
    );
}

#[cfg(feature = "i18n")]
#[derive(Clone)]
struct StaticConfigLoader {
    config: AutumnConfig,
}

#[cfg(feature = "i18n")]
impl crate::config::ConfigLoader for StaticConfigLoader {
    async fn load(&self) -> Result<AutumnConfig, crate::config::ConfigError> {
        Ok(self.config.clone())
    }
}

#[cfg(feature = "i18n")]
struct NoopTelemetryProvider;

#[cfg(feature = "i18n")]
impl crate::telemetry::TelemetryProvider for NoopTelemetryProvider {
    fn init(
        &self,
        _log: &crate::config::LogConfig,
        _telemetry: &crate::config::TelemetryConfig,
        _profile: Option<&str>,
    ) -> Result<crate::telemetry::TelemetryGuard, crate::telemetry::TelemetryInitError> {
        Ok(crate::telemetry::TelemetryGuard::disabled())
    }
}

#[cfg(feature = "i18n")]
#[tokio::test]
#[allow(
    clippy::await_holding_lock,
    reason = "the guard must span the `load_config_and_telemetry` await — that \
                  await is what mutates the limits, so dropping the lock before it \
                  would serialize nothing. Same shape, and the same reason, as \
                  `config_runtime_drift_actuator_prefix_is_mounted`'s circuit-breaker \
                  guard: the contending holders are sibling libtest threads, not \
                  tasks on this runtime, so blocking here cannot starve the future \
                  that would release it."
)]
async fn i18n_auto_uses_config_loader_output_for_bundle_dir() {
    // `load_config_and_telemetry` resets the process-global metric limits. Hold the
    // metrics tests' lock so this cannot land inside a test that raised a cap.
    // See `metrics::LIMITS_TEST_LOCK`.
    let _limits_lock = crate::metrics::LIMITS_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    let project = tempfile::tempdir().expect("project dir");
    let i18n_dir = project.path().join("custom-i18n");
    std::fs::create_dir_all(&i18n_dir).expect("i18n dir");
    std::fs::write(i18n_dir.join("en.ftl"), "nav.home = Loader Home\n").expect("bundle");

    let mut config = AutumnConfig::default();
    config.i18n.dir = "custom-i18n".to_owned();
    let builder = app()
        .with_config_loader(StaticConfigLoader { config })
        .with_telemetry_provider(NoopTelemetryProvider)
        .i18n_auto();
    let AppBuilder {
        config_loader_factory,
        telemetry_provider,
        i18n_bundle,
        i18n_auto_load,
        plugin_config_roots,
        ..
    } = builder;

    let (loaded_config, _guard) = load_config_and_telemetry(
        config_loader_factory,
        telemetry_provider,
        plugin_config_roots,
    )
    .await;
    let env = crate::config::MockEnv::new().with(
        "AUTUMN_MANIFEST_DIR",
        project.path().to_str().expect("utf-8 path"),
    );
    let bundle = resolve_i18n_bundle(i18n_bundle, i18n_auto_load, &loaded_config, &env)
        .expect("bundle loaded from configured dir");

    assert_eq!(bundle.translate("en", "nav.home", &[]), "Loader Home");
}

/// #1384: `locale_prefix_enabled` is supported WITHOUT `.i18n()` /
/// `.i18n_auto()` — the router builds its `/{locale}` nests straight from
/// `I18nConfig` — so no `Bundle` exists in that shape. Column decoding
/// still needs the app's default locale: without it a `default_locale =
/// "fr"` app attributes every legacy plain-text value to the last-resort
/// `"en"`, so a `/fr/...` request renders upgraded content as empty and a
/// later write can persist it under the wrong locale.
#[cfg(feature = "i18n")]
#[test]
fn locale_defaults_are_installed_even_with_no_bundle() {
    let mut config = AutumnConfig::default();
    config.i18n.default_locale = "fr".to_owned();
    config.i18n.supported_locales = vec!["fr".to_owned(), "en".to_owned()];
    let state = AppState::for_test();

    let layers = install_i18n_bundle_layer(Vec::new(), &state, None, &config.i18n);

    assert!(
        layers.is_empty(),
        "no bundle means no Extension and no ambient layer registration"
    );
    assert_eq!(
        &*crate::i18n::default_locale_snapshot(),
        "fr",
        "the configured default must reach column decoding without a bundle"
    );
    // A legacy plain-text column is attributed to `fr`, so a `/fr/...` request
    // resolves it instead of rendering empty.
    let legacy = crate::i18n::Translated::decode_column(
        "Bonjour le monde",
        &crate::i18n::default_locale_snapshot(),
    );
    assert_eq!(legacy.get("fr"), Some("Bonjour le monde"));

    // Restore the framework default for the rest of this binary.
    crate::i18n::install_locale_defaults("en", vec!["en".to_owned()]);
}

/// #1384: drive the REAL wiring — `install_i18n_bundle_layer` +
/// `try_build_router_inner` — and assert both the ambient locale and a
/// `Translated` field resolve for a handler that takes NO locale argument.
///
/// This pins the layer-ORDERING invariant the feature rests on: the bundle
/// `Extension` must be registered first (outermost) so the ambient layer,
/// registered second, can read it while negotiating. Swap the two pushes
/// and the layer negotiates against an empty supported-list, pins every
/// request to the default locale, and this test goes red — where a
/// hand-built router stack would not notice.
#[cfg(feature = "i18n")]
#[tokio::test]
async fn ambient_locale_layer_resolves_translatable_content_through_the_real_stack() {
    use tower::ServiceExt as _;

    async fn show() -> String {
        let title =
            crate::i18n::Translated::from_pairs([("en", "Hello world"), ("es", "Hola mundo")]);
        // No `Locale` parameter anywhere in this signature.
        format!(
            "{}|{}",
            title,
            crate::i18n::ambient_locale().unwrap_or_default()
        )
    }

    let mut config = AutumnConfig::default();
    config.i18n.supported_locales = vec!["en".to_owned(), "es".to_owned()];
    let bundle = Arc::new(crate::i18n::Bundle::from_messages(
        std::collections::HashMap::new(),
        &config.i18n,
    ));
    let state = AppState::for_test();
    let custom_layers = install_i18n_bundle_layer(Vec::new(), &state, Some(bundle), &config.i18n);

    let router = crate::router::try_build_router_inner(
        vec![Route {
            method: http::Method::GET,
            path: "/show",
            handler: axum::routing::get(show),
            name: "show",
            api_doc: crate::openapi::ApiDoc {
                method: "GET",
                path: "/show",
                operation_id: "show",
                success_status: 200,
                ..Default::default()
            },
            repository: None,
            idempotency: crate::route::RouteIdempotency::Direct,
            timeout: crate::route::RouteTimeout::Inherit,
            criticality: crate::admission::Criticality::Default,
            seo: crate::seo::SeoRouteDefaults::EMPTY,
            api_version: None,
            sunset_opt_out: false,
            group: None,
        }],
        &config,
        state,
        crate::router::RouterContext {
            exception_filters: Vec::new(),
            scoped_groups: Vec::new(),
            merge_routers: Vec::new(),
            nest_routers: Vec::new(),
            declared_routes: Vec::new(),
            custom_layers,
            static_gate_layers: Vec::new(),
            #[cfg(feature = "maud")]
            error_page_renderer: None,
            session_store: None,
            #[cfg(feature = "openapi")]
            openapi: None,
            #[cfg(feature = "mcp")]
            mcp: None,
            #[cfg(feature = "webmcp")]
            webmcp: None,
        },
    )
    .expect("router builds");

    for (accept_language, expected) in [
        ("es", "Hola mundo|es"),
        // Untranslated: falls back through the configured chain to `en`.
        ("fr", "Hello world|en"),
    ] {
        let request = axum::http::Request::builder()
            .uri("/show")
            .header(http::header::ACCEPT_LANGUAGE, accept_language)
            .body(axum::body::Body::empty())
            .expect("request");
        let response = router.clone().oneshot(request).await.expect("response");
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .expect("body");
        assert_eq!(
            String::from_utf8(bytes.to_vec()).expect("utf-8"),
            expected,
            "Accept-Language: {accept_language}"
        );
    }
}

// ── The origin never leaks the edge fallthrough sentinel (#2244) ──────
//
// `EdgeCacheUnavailable` sets the fallthrough sentinel header so the edge runtime
// falls through to the origin. The same extractor runs at the origin, so an app that
// never calls `with_edge_kv` hits this 500 there, and a real client must not see
// the internal header.
#[cfg(feature = "edge")]
#[tokio::test]
async fn an_uninjected_edge_seam_never_leaks_the_fallthrough_sentinel_to_a_real_client() {
    async fn note(_cache: autumn_edge::EdgeCache) -> &'static str {
        "never reached: extraction fails first"
    }

    // `with_edge_kv` is never called.
    let custom_layers = app().custom_layers;

    let router = crate::router::try_build_router_inner(
        vec![Route {
            method: http::Method::GET,
            path: "/edge/note",
            handler: axum::routing::get(note),
            name: "note",
            api_doc: crate::openapi::ApiDoc {
                method: "GET",
                path: "/edge/note",
                operation_id: "note",
                success_status: 200,
                ..Default::default()
            },
            repository: None,
            idempotency: crate::route::RouteIdempotency::Direct,
            timeout: crate::route::RouteTimeout::Inherit,
            criticality: crate::admission::Criticality::Default,
            seo: crate::seo::SeoRouteDefaults::EMPTY,
            api_version: None,
            sunset_opt_out: false,
            group: None,
        }],
        &AutumnConfig::default(),
        AppState::for_test(),
        crate::router::RouterContext {
            exception_filters: Vec::new(),
            scoped_groups: Vec::new(),
            merge_routers: Vec::new(),
            nest_routers: Vec::new(),
            declared_routes: Vec::new(),
            custom_layers,
            static_gate_layers: Vec::new(),
            #[cfg(feature = "maud")]
            error_page_renderer: None,
            session_store: None,
            #[cfg(feature = "openapi")]
            openapi: None,
            #[cfg(feature = "mcp")]
            mcp: None,
            #[cfg(feature = "webmcp")]
            webmcp: None,
        },
    )
    .expect("router builds");

    let request = axum::http::Request::builder()
        .uri("/edge/note")
        .body(axum::body::Body::empty())
        .expect("request");
    let response = router.oneshot(request).await.expect("response");

    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(
        !response
            .headers()
            .contains_key(autumn_edge::FALLTHROUGH_SENTINEL),
        "the origin must strip the internal fallthrough sentinel: {:?}",
        response.headers()
    );

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let body = String::from_utf8_lossy(&body);
    assert!(
        body.contains("with_edge_kv"),
        "the actionable message must survive: {body}"
    );
}

/// `app()` registers the sentinel-strip layer through the ordinary
/// `AppBuilder::layer` path, which the idempotency machinery otherwise
/// treats as "opaque" (forcing fail-closed replay) for any custom layer
/// it does not specifically recognize — see
/// `router::is_idempotency_transparent_app_layer`. Without that
/// recognition, every app built with the `edge` feature on would force
/// fail-closed idempotency, whether or not it ever calls `with_edge_kv`.
/// This pins the real registration's `type_name` against the substring
/// that recognizer matches on, so the two sides cannot drift apart.
#[cfg(feature = "edge")]
#[test]
fn the_sentinel_strip_layer_is_recognized_as_idempotency_transparent() {
    let registration = &app().custom_layers[0];
    assert_eq!(
        registration.type_id,
        std::any::TypeId::of::<StripEdgeFallthroughSentinelLayer>(),
        "the real registration's type_id no longer matches what \
             router::is_idempotency_transparent_app_layer looks for"
    );
}

/// `get_layer_types()` documents "only user-installed layers", but the
/// sentinel-strip layer above shares its underlying storage
/// (`custom_layers`) with real `AppBuilder::layer` calls so the
/// router-build step applies both the same way. Without filtering it
/// back out, a plugin (or a test like
/// `middleware_introspection::get_layer_types_returns_registration_order`)
/// asserting an exact layer list sees this internal registration leak in
/// as an unexpected leading entry (Codex review on #2739, round 6, P1).
#[cfg(feature = "edge")]
#[test]
fn get_layer_types_excludes_the_framework_owned_sentinel_strip_layer() {
    #[derive(Clone, Copy)]
    struct UserLayer;
    impl<S> tower::Layer<S> for UserLayer {
        type Service = S;
        fn layer(&self, inner: S) -> S {
            inner
        }
    }

    let builder = app().layer(UserLayer);
    assert_eq!(
        builder.get_layer_types(),
        vec![std::any::TypeId::of::<UserLayer>()],
        "the framework's own sentinel-strip registration must not appear \
             in the user-facing layer list"
    );
}

/// The header-stripping behavior itself, independent of the router-level
/// idempotency classification test above.
#[cfg(feature = "edge")]
#[tokio::test]
async fn the_sentinel_strip_service_removes_the_header_and_keeps_the_body() {
    use axum::response::IntoResponse as _;
    use tower::{Layer as _, Service as _, ServiceExt as _};

    let inner = tower::service_fn(|_req: axum::extract::Request| async move {
        Ok::<_, std::convert::Infallible>(
            (
                [(autumn_edge::FALLTHROUGH_SENTINEL, "missing_capability")],
                "actionable message",
            )
                .into_response(),
        )
    });
    let mut service = StripEdgeFallthroughSentinelLayer.layer(inner);
    let request = axum::extract::Request::builder()
        .uri("/")
        .body(axum::body::Body::empty())
        .expect("request");
    let response: axum::response::Response = service
        .ready()
        .await
        .expect("ready")
        .call(request)
        .await
        .expect("infallible");

    assert!(
        !response
            .headers()
            .contains_key(autumn_edge::FALLTHROUGH_SENTINEL)
    );
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    assert_eq!(body, b"actionable message".as_slice());
}

#[cfg(feature = "i18n")]
#[tokio::test]
async fn i18n_bundle_layer_is_applied_to_static_route_rendering() {
    async fn localized(locale: crate::i18n::Locale) -> String {
        locale.t("nav.home")
    }

    let config = AutumnConfig::default();
    let state = AppState::for_test();
    let custom_layers = install_i18n_bundle_layer(
        Vec::new(),
        &state,
        Some(test_i18n_bundle("nav.home", "Home")),
        &config.i18n,
    );
    let router = crate::router::try_build_router_inner(
        vec![Route {
            method: http::Method::GET,
            path: "/about",
            handler: axum::routing::get(localized),
            name: "localized",
            api_doc: crate::openapi::ApiDoc {
                method: "GET",
                path: "/about",
                operation_id: "localized",
                success_status: 200,
                ..Default::default()
            },
            repository: None,
            idempotency: crate::route::RouteIdempotency::Direct,
            timeout: crate::route::RouteTimeout::Inherit,
            criticality: crate::admission::Criticality::Default,
            seo: crate::seo::SeoRouteDefaults::EMPTY,
            api_version: None,
            sunset_opt_out: false,
            group: None,
        }],
        &config,
        state,
        crate::router::RouterContext {
            exception_filters: Vec::new(),
            scoped_groups: Vec::new(),
            merge_routers: Vec::new(),
            nest_routers: Vec::new(),
            declared_routes: Vec::new(),
            custom_layers,
            static_gate_layers: Vec::new(),
            #[cfg(feature = "maud")]
            error_page_renderer: None,
            session_store: None,
            #[cfg(feature = "openapi")]
            openapi: None,
            #[cfg(feature = "mcp")]
            mcp: None,
            #[cfg(feature = "webmcp")]
            webmcp: None,
        },
    )
    .expect("router builds");
    let tmp = tempfile::tempdir().expect("dist parent");
    let dist = tmp.path().join("dist");

    crate::static_gen::render_static_routes(
        router,
        &[crate::static_gen::StaticRouteMeta {
            path: "/about",
            name: "localized",
            revalidate: None,
            params_fn: None,
            seo: crate::seo::SeoRouteDefaults::EMPTY,
            content_type: None,
        }],
        &dist,
    )
    .await
    .expect("static render succeeds");

    let html = std::fs::read_to_string(dist.join("about/index.html")).expect("rendered html");
    assert_eq!(html, "Home");
}

// ── `#[static_get]` × multi-tenancy fails closed ───────────────────────
//
// `autumn build` and ISR send a bare synthetic request (path only: no `Host`, tenant
// header, session or `Authorization`). Every tenancy `source` rejects a request that
// lacks its signal instead of resolving a default tenant, and the non-2xx fails the
// render, so no tenant's response lands in the `dist/` file every tenant shares.
// Checked per source, so one that starts failing open is caught.
#[tokio::test]
async fn static_get_route_reading_tenant_fails_closed_for_every_tenancy_source() {
    async fn tenant_page(tenant: crate::tenancy::Tenant) -> String {
        tenant.0.into_string()
    }

    for source in ["header", "subdomain", "session", "jwt"] {
        let mut config = AutumnConfig::default();
        config.tenancy.enabled = true;
        config.tenancy.source = source.to_owned();
        config.tenancy.header_trust = Some(crate::config::TenantHeaderTrust::AnyClient);
        // A public path skips `tenancy_middleware`, so the request reaches the handler
        // and this exercises the `Tenant` extractor's own fallback. (`#[public]` would
        // not do: it only marks the route for the audit.)
        config.tenancy.public_paths = vec!["/storefront".to_owned()];

        let state = AppState::for_test();
        state.insert_extension(config.clone());

        let router = crate::router::try_build_router_inner(
            vec![Route {
                method: http::Method::GET,
                path: "/storefront",
                handler: axum::routing::get(tenant_page),
                name: "tenant_page",
                api_doc: crate::openapi::ApiDoc {
                    method: "GET",
                    path: "/storefront",
                    operation_id: "tenant_page",
                    success_status: 200,
                    ..Default::default()
                },
                repository: None,
                idempotency: crate::route::RouteIdempotency::Direct,
                timeout: crate::route::RouteTimeout::Inherit,
                criticality: crate::admission::Criticality::Default,
                seo: crate::seo::SeoRouteDefaults::EMPTY,
                api_version: None,
                sunset_opt_out: false,
                group: None,
            }],
            &config,
            state,
            crate::router::RouterContext {
                exception_filters: Vec::new(),
                scoped_groups: Vec::new(),
                merge_routers: Vec::new(),
                nest_routers: Vec::new(),
                declared_routes: Vec::new(),
                custom_layers: Vec::new(),
                static_gate_layers: Vec::new(),
                #[cfg(feature = "maud")]
                error_page_renderer: None,
                session_store: None,
                #[cfg(feature = "openapi")]
                openapi: None,
                #[cfg(feature = "mcp")]
                mcp: None,
                #[cfg(feature = "webmcp")]
                webmcp: None,
            },
        )
        .unwrap_or_else(|e| panic!("tenancy source {source:?}: router builds: {e}"));

        let tmp = tempfile::tempdir().expect("dist parent");
        let dist = tmp.path().join("dist");

        let result = crate::static_gen::render_static_routes(
            router,
            &[crate::static_gen::StaticRouteMeta {
                path: "/storefront",
                name: "tenant_page",
                revalidate: None,
                params_fn: None,
                seo: crate::seo::SeoRouteDefaults::EMPTY,
                content_type: None,
            }],
            &dist,
        )
        .await;

        assert!(
            result.is_err(),
            "tenancy source {source:?}: a #[static_get] route reading `Tenant` must fail \
                 the build rather than silently bake a default/missing tenant's response into \
                 a dist/ file every tenant's requests would then share"
        );
        assert!(
            !dist.join("storefront/index.html").exists(),
            "tenancy source {source:?}: no file must be written when tenant resolution fails"
        );
    }
}

// ── A failed rebuild leaves an existing static file in place ───────────
//
// `render_static_routes` stages into `dist.staging` and swaps it in only once every
// route rendered; ISR's `regenerate_page` returns before writing on a non-2xx. A
// failing render keeps serving the old file (stale-while-revalidate).
//
// Known limitation: a tenant-mismatched file (built with a different `[tenancy]`
// config than the one serving) is never detected or expired; only a log line shows it.
#[tokio::test]
async fn failed_rebuild_leaves_preexisting_static_file_untouched() {
    async fn tenant_page(tenant: crate::tenancy::Tenant) -> String {
        tenant.0.into_string()
    }

    let mut config = AutumnConfig::default();
    config.tenancy.enabled = true;
    config.tenancy.source = "header".to_owned();
    config.tenancy.header_trust = Some(crate::config::TenantHeaderTrust::AnyClient);
    config.tenancy.public_paths = vec!["/storefront".to_owned()];

    let state = AppState::for_test();
    state.insert_extension(config.clone());

    let router = crate::router::try_build_router_inner(
        vec![Route {
            method: http::Method::GET,
            path: "/storefront",
            handler: axum::routing::get(tenant_page),
            name: "tenant_page",
            api_doc: crate::openapi::ApiDoc {
                method: "GET",
                path: "/storefront",
                operation_id: "tenant_page",
                success_status: 200,
                ..Default::default()
            },
            repository: None,
            idempotency: crate::route::RouteIdempotency::Direct,
            timeout: crate::route::RouteTimeout::Inherit,
            criticality: crate::admission::Criticality::Default,
            seo: crate::seo::SeoRouteDefaults::EMPTY,
            api_version: None,
            sunset_opt_out: false,
            group: None,
        }],
        &config,
        state,
        crate::router::RouterContext {
            exception_filters: Vec::new(),
            scoped_groups: Vec::new(),
            merge_routers: Vec::new(),
            nest_routers: Vec::new(),
            declared_routes: Vec::new(),
            custom_layers: Vec::new(),
            static_gate_layers: Vec::new(),
            #[cfg(feature = "maud")]
            error_page_renderer: None,
            session_store: None,
            #[cfg(feature = "openapi")]
            openapi: None,
            #[cfg(feature = "mcp")]
            mcp: None,
            #[cfg(feature = "webmcp")]
            webmcp: None,
        },
    )
    .expect("router builds");

    let tmp = tempfile::tempdir().expect("dist parent");
    let dist = tmp.path().join("dist");

    // Seed `dist/` as if an earlier successful build had captured tenant A's response.
    std::fs::create_dir_all(dist.join("storefront")).expect("mkdir storefront");
    let sentinel = "tenant-a-sentinel-warden-2026-09-04";
    std::fs::write(dist.join("storefront/index.html"), sentinel).expect("seed stale file");
    let mut seed_routes = std::collections::HashMap::new();
    seed_routes.insert(
        "/storefront".to_owned(),
        crate::static_gen::ManifestEntry::new("storefront/index.html".to_owned()),
    );
    let manifest = crate::static_gen::StaticManifest::new(seed_routes);
    std::fs::write(
        dist.join("manifest.json"),
        serde_json::to_string(&manifest).expect("serialize manifest"),
    )
    .expect("write manifest");

    let result = crate::static_gen::render_static_routes(
        router,
        &[crate::static_gen::StaticRouteMeta {
            path: "/storefront",
            name: "tenant_page",
            revalidate: None,
            params_fn: None,
            seo: crate::seo::SeoRouteDefaults::EMPTY,
            content_type: None,
        }],
        &dist,
    )
    .await;

    assert!(
        result.is_err(),
        "the rebuild must still fail closed (tenant resolution rejects the headerless \
             synthetic request), same as the fresh-dist case above"
    );

    let surviving = std::fs::read_to_string(dist.join("storefront/index.html"))
        .expect("the pre-existing file must still be present after a failed rebuild");
    assert_eq!(
        surviving, sentinel,
        "a failed rebuild must not silently alter or remove a pre-existing static file. \
             This is Autumn's documented stale-while-revalidate/atomic-swap design working as \
             intended, but it also means a tenant-mismatched file that reached dist/ by some \
             other means (an operational build/serve config mismatch, not a code path in this \
             framework) is served indefinitely with no automatic invalidation — see \
             docs/security/2026-09-04-static-gen-tenancy-fails-closed/README.md"
    );
}

#[test]
fn app_builder_routes_adds_routes() {
    let builder = app();
    assert_eq!(builder.routes.len(), 0);

    let builder = builder.routes(vec![test_get_route("/1", "route1")]);
    assert_eq!(builder.routes.len(), 1);

    let builder = builder.routes(vec![
        test_get_route("/2", "route2"),
        test_get_route("/3", "route3"),
    ]);
    assert_eq!(builder.routes.len(), 3);

    assert_eq!(builder.routes[0].path, "/1");
    assert_eq!(builder.routes[1].path, "/2");
    assert_eq!(builder.routes[2].path, "/3");
}

#[test]
fn app_builder_extensions_store_and_update_typed_values() {
    let builder = app()
        .with_extension::<String>("haunted".into())
        .update_extension::<String, _, _>(String::new, |value| value.push_str(" harvest"));

    let value = builder
        .extension::<String>()
        .expect("string extension should be present");
    assert_eq!(value, "haunted harvest");
}

#[cfg(feature = "mail")]
#[tokio::test]
async fn app_builder_with_mail_delivery_queue_stores_queue_for_install() {
    let builder = app().with_mail_delivery_queue(MailTestNoopQueue);
    let factory = builder
        .mail_delivery_queue_factory
        .expect("with_mail_delivery_queue should store a factory on the builder");

    let state = AppState::for_test();
    let queue = factory(&state).expect("trivial factory should produce the queue");
    assert!(Arc::strong_count(&queue) >= 1);
    queue
        .enqueue(test_mail())
        .await
        .expect("noop queue should always succeed");
}

#[cfg(feature = "mail")]
#[test]
fn app_builder_with_mail_delivery_queue_factory_runs_with_app_state() {
    let observed_profile: Arc<std::sync::Mutex<Option<String>>> =
        Arc::new(std::sync::Mutex::new(None));
    let captured = Arc::clone(&observed_profile);
    let builder = app().with_mail_delivery_queue_factory(move |state| {
        *captured.lock().expect("lock") = Some(state.profile().to_owned());
        Ok::<_, crate::AutumnError>(MailTestNoopQueue)
    });

    let factory = builder
        .mail_delivery_queue_factory
        .expect("factory should be stored on the builder");
    let state = AppState::for_test().with_profile("dev");
    let _queue = factory(&state).expect("factory should succeed");

    assert_eq!(
        observed_profile.lock().expect("lock").as_deref(),
        Some("dev"),
        "factory must run with the live AppState"
    );
}

#[cfg(feature = "mail")]
#[test]
fn app_builder_with_mail_delivery_queue_factory_propagates_errors() {
    let builder = app().with_mail_delivery_queue_factory(|_state| {
        Err::<MailTestNoopQueue, _>(crate::AutumnError::service_unavailable_msg("factory boom"))
    });

    let factory = builder
        .mail_delivery_queue_factory
        .expect("factory present");
    let state = AppState::for_test();
    match factory(&state) {
        Ok(_) => panic!("factory should have errored"),
        Err(err) => assert!(err.to_string().contains("factory boom")),
    }
}

#[tokio::test]
async fn startup_and_shutdown_hooks_run_in_expected_order() {
    let events = Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));
    let startup_events = Arc::clone(&events);
    let shutdown_a = Arc::clone(&events);
    let shutdown_b = Arc::clone(&events);
    let builder = app()
        .on_startup(move |_state| {
            let startup_events = Arc::clone(&startup_events);
            async move {
                startup_events
                    .lock()
                    .expect("events lock poisoned")
                    .push("start");
                Ok(())
            }
        })
        .on_shutdown(move || {
            let shutdown_a = Arc::clone(&shutdown_a);
            async move {
                shutdown_a
                    .lock()
                    .expect("events lock poisoned")
                    .push("stop-a");
            }
        })
        .on_shutdown(move || {
            let shutdown_b = Arc::clone(&shutdown_b);
            async move {
                shutdown_b
                    .lock()
                    .expect("events lock poisoned")
                    .push("stop-b");
            }
        });

    run_startup_hooks(&builder.startup_hooks, AppState::for_test())
        .await
        .expect("startup hooks should succeed");
    run_shutdown_hooks(&builder.shutdown_hooks).await;

    let recorded_events = events.lock().expect("events lock poisoned").clone();
    assert_eq!(recorded_events, vec!["start", "stop-b", "stop-a"]);
}

/// Counts `preload` calls. `fail` makes `preload` return an error.
#[derive(Default)]
struct PreloadProbe {
    inner: crate::feature_flags::InMemoryFlagStore,
    preloads: std::sync::atomic::AtomicUsize,
    fail: bool,
}

impl crate::feature_flags::FlagStore for PreloadProbe {
    fn get(
        &self,
        key: &str,
    ) -> Result<Option<crate::feature_flags::FlagConfig>, crate::feature_flags::FlagStoreError>
    {
        self.inner.get(key)
    }
    fn list(
        &self,
    ) -> Result<Vec<crate::feature_flags::FlagConfig>, crate::feature_flags::FlagStoreError> {
        self.inner.list()
    }
    fn enable(
        &self,
        key: &str,
        actor: Option<&str>,
    ) -> Result<(), crate::feature_flags::FlagStoreError> {
        self.inner.enable(key, actor)
    }
    fn disable(
        &self,
        key: &str,
        actor: Option<&str>,
    ) -> Result<(), crate::feature_flags::FlagStoreError> {
        self.inner.disable(key, actor)
    }
    fn set_rollout(
        &self,
        key: &str,
        pct: u8,
        actor: Option<&str>,
    ) -> Result<(), crate::feature_flags::FlagStoreError> {
        self.inner.set_rollout(key, pct, actor)
    }
    fn allow_actor(
        &self,
        key: &str,
        actor_id: &str,
        actor: Option<&str>,
    ) -> Result<(), crate::feature_flags::FlagStoreError> {
        self.inner.allow_actor(key, actor_id, actor)
    }
    fn add_group(
        &self,
        key: &str,
        group: &str,
        actor: Option<&str>,
    ) -> Result<(), crate::feature_flags::FlagStoreError> {
        self.inner.add_group(key, group, actor)
    }
    fn history(
        &self,
        key: &str,
        limit: usize,
    ) -> Result<Vec<crate::feature_flags::FlagChangeRecord>, crate::feature_flags::FlagStoreError>
    {
        self.inner.history(key, limit)
    }
    fn preload(&self) -> Result<(), crate::feature_flags::FlagStoreError> {
        self.preloads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.fail {
            return Err(crate::feature_flags::FlagStoreError::Backend(
                "brownout".to_owned(),
            ));
        }
        Ok(())
    }
}

#[tokio::test]
async fn with_flag_store_preloads_the_store_at_startup() {
    for fail in [false, true] {
        let store = Arc::new(PreloadProbe {
            fail,
            ..PreloadProbe::default()
        });
        let builder = app().with_flag_store(Arc::clone(&store));
        let state = AppState::for_test();
        run_state_initializers(builder.state_initializers, &state);

        // The state initializer preloaded; a failure only warns.
        assert_eq!(
            store.preloads.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "fail = {fail}"
        );
    }
}

#[test]
fn with_flag_service_keeps_declared_defaults() {
    let service = crate::feature_flags::FeatureFlagService::new(Arc::new(
        crate::feature_flags::InMemoryFlagStore::new(),
    ))
    .with_default("checkout_v2", true);
    let builder = app().with_flag_service(service);
    let state = AppState::for_test();
    run_state_initializers(builder.state_initializers, &state);

    let installed = state
        .extension::<crate::feature_flags::FeatureFlagService>()
        .expect("service registered");
    assert!(installed.is_enabled("checkout_v2", None));
    assert!(
        builder.startup_hooks.is_empty(),
        "the state initializer preloads flags; no startup hook does"
    );
}

fn startup_noop_job_handler(
    _state: AppState,
    _payload: serde_json::Value,
) -> Pin<Box<dyn Future<Output = crate::AutumnResult<()>> + Send + 'static>> {
    Box::pin(async move { Ok(()) })
}

#[tokio::test]
async fn startup_hooks_can_enqueue_jobs_after_runtime_init() {
    let _guard = crate::job::global_job_runtime_test_lock().lock().await;
    crate::job::clear_global_job_client();

    let builder = app()
        .jobs(vec![crate::job::JobInfo {
            version: 1,
            name: "startup-seed".to_string(),
            max_attempts: 1,
            initial_backoff_ms: 1,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: None,
            handler: startup_noop_job_handler,
            timeout: None,
        }])
        .on_startup(|_state| async {
            crate::job::enqueue("startup-seed", serde_json::json!({ "kind": "warmup" })).await
        });

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();

    initialize_job_runtime(
        builder.jobs.clone(),
        &state,
        &shutdown,
        &crate::config::JobConfig::default(),
        true,
    )
    .expect("job runtime should initialize before startup hooks");

    run_startup_hooks(&builder.startup_hooks, state.clone())
        .await
        .expect("startup hook should be able to enqueue jobs");

    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            let snapshot = state.job_registry().snapshot();
            let status = snapshot
                .get("startup-seed")
                .expect("job should be registered before startup hooks run");
            if status.total_successes == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("startup-enqueued job should complete");

    shutdown.cancel();
    crate::job::clear_global_job_client();
}

#[tokio::test]
async fn initialize_job_runtime_propagates_redis_init_errors() {
    let _guard = crate::job::global_job_runtime_test_lock().lock().await;
    crate::job::clear_global_job_client();

    let state = AppState::for_test().with_profile("dev");
    let shutdown = tokio_util::sync::CancellationToken::new();
    let config = crate::config::JobConfig {
        backend: "redis".to_string(),
        ..Default::default()
    };

    let error = initialize_job_runtime(
        vec![crate::job::JobInfo {
            version: 1,
            name: "startup-seed".to_string(),
            max_attempts: 1,
            initial_backoff_ms: 1,
            queue: "default".to_string(),
            uniqueness: None,
            concurrency: None,
            handler: startup_noop_job_handler,
            timeout: None,
        }],
        &state,
        &shutdown,
        &config,
        true,
    )
    .expect_err("redis init errors should abort startup");

    #[cfg(feature = "redis")]
    assert!(
        error
            .to_string()
            .contains("jobs.backend=redis requires jobs.redis.url"),
        "unexpected error: {error}"
    );

    #[cfg(not(feature = "redis"))]
    assert!(
        error
            .to_string()
            .contains("jobs.backend=redis requested but redis feature is disabled"),
        "unexpected error: {error}"
    );
}

#[tokio::test]
async fn startup_hook_errors_propagate() {
    let builder = app().on_startup(|_state| async {
        Err(crate::AutumnError::service_unavailable_msg(
            "startup ritual failed",
        ))
    });

    let error = run_startup_hooks(&builder.startup_hooks, AppState::for_test())
        .await
        .expect_err("startup hook should fail");
    assert!(error.to_string().contains("startup ritual failed"));
}

#[tokio::test]
async fn build_router_mounts_user_routes() {
    let router = test_router(vec![test_get_route("/test", "test_handler")]);

    let response = router
        .oneshot(Request::builder().uri("/test").body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(&body[..], b"ok");
}

#[tokio::test]
async fn build_router_mounts_health_check_at_default_path() {
    let router = test_router(vec![test_get_route("/dummy", "dummy")]);

    let response = router
        .oneshot(
            Request::builder()
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["status"], "ok");
}

#[tokio::test]
async fn build_router_mounts_health_check_at_custom_path() {
    let mut config = AutumnConfig::default();
    config.health.path = "/healthz".to_owned();
    let router = test_router_with_config(vec![test_get_route("/dummy", "dummy")], &config);

    let response = router
        .oneshot(
            Request::builder()
                .uri("/healthz")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn build_router_adds_request_id_header() {
    let router = test_router(vec![test_get_route("/test", "test")]);

    let response = router
        .oneshot(Request::builder().uri("/test").body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert!(response.headers().contains_key("x-request-id"));
}

#[tokio::test]
async fn build_router_unknown_route_returns_404() {
    let router = test_router(vec![test_get_route("/exists", "exists")]);

    let response = router
        .oneshot(Request::builder().uri("/nope").body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn build_router_multiple_routes() {
    let router = test_router(vec![test_get_route("/a", "a"), test_get_route("/b", "b")]);

    let resp_a = router
        .clone()
        .oneshot(Request::builder().uri("/a").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp_a.status(), StatusCode::OK);

    let resp_b = router
        .oneshot(Request::builder().uri("/b").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp_b.status(), StatusCode::OK);
}

#[tokio::test]
async fn build_router_post_route() {
    let post_routes = vec![Route {
        method: http::Method::POST,
        path: "/submit",
        handler: axum::routing::post(|| async { "posted" }),
        name: "submit",
        api_doc: crate::openapi::ApiDoc {
            method: "POST",
            path: "/submit",
            operation_id: "submit",
            success_status: 200,
            ..Default::default()
        },
        repository: None,
        idempotency: crate::route::RouteIdempotency::Direct,
        timeout: crate::route::RouteTimeout::Inherit,
        criticality: crate::admission::Criticality::Default,
        seo: crate::seo::SeoRouteDefaults::EMPTY,
        api_version: None,
        sunset_opt_out: false,
        group: None,
    }];
    let router = test_router(post_routes);

    let response = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/submit")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn build_router_merges_methods_on_same_path() {
    let route_list = vec![
        Route {
            method: http::Method::GET,
            path: "/admin",
            handler: axum::routing::get(|| async { "list" }),
            name: "admin_list",
            api_doc: crate::openapi::ApiDoc {
                method: "GET",
                path: "/admin",
                operation_id: "admin_list",
                success_status: 200,
                ..Default::default()
            },
            repository: None,
            idempotency: crate::route::RouteIdempotency::Direct,
            timeout: crate::route::RouteTimeout::Inherit,
            criticality: crate::admission::Criticality::Default,
            seo: crate::seo::SeoRouteDefaults::EMPTY,
            api_version: None,
            sunset_opt_out: false,
            group: None,
        },
        Route {
            method: http::Method::POST,
            path: "/admin",
            handler: axum::routing::post(|| async { "created" }),
            name: "create",
            api_doc: crate::openapi::ApiDoc {
                method: "POST",
                path: "/admin",
                operation_id: "create",
                success_status: 200,
                ..Default::default()
            },
            repository: None,
            idempotency: crate::route::RouteIdempotency::Direct,
            timeout: crate::route::RouteTimeout::Inherit,
            criticality: crate::admission::Criticality::Default,
            seo: crate::seo::SeoRouteDefaults::EMPTY,
            api_version: None,
            sunset_opt_out: false,
            group: None,
        },
    ];
    let config = AutumnConfig::default();
    let router = crate::router::build_router(route_list, &config, AppState::for_test());

    let resp = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/admin")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(&body[..], b"list");

    // The second method on the same path is routed, not a 405.
    let resp = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(&body[..], b"created");
}

/// Through the full router, so the global `AssetCacheControlLayer` (which
/// re-stamps `Cache-Control` on every successful `/static/` response) is
/// in play: the plain htmx path revalidates and the hashed one, which
/// that layer must recognise as fingerprinted, stays `immutable`.
#[cfg(feature = "htmx")]
#[tokio::test]
async fn htmx_is_served_at_plain_and_fingerprinted_paths_with_matching_cache_policy() {
    let router = test_router(vec![test_get_route("/dummy", "dummy")]);
    let get = |uri: String| {
        let router = router.clone();
        async move {
            router
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap()
        }
    };

    let plain = get(crate::htmx::HTMX_JS_PATH.to_owned()).await;
    assert_eq!(plain.status(), StatusCode::OK);
    let content_type = plain.headers()["content-type"].to_str().unwrap();
    assert!(
        content_type.contains("javascript"),
        "Expected JavaScript, got {content_type}"
    );
    let cache_control = plain.headers()["cache-control"].to_str().unwrap();
    assert_eq!(cache_control, "public, max-age=0, must-revalidate");
    assert!(plain.headers().contains_key("etag"));
    let body = axum::body::to_bytes(plain.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(&body[..], crate::htmx::HTMX_JS);

    let hashed_url = crate::assets::asset_url("js/htmx.min.js");
    assert_ne!(hashed_url, crate::htmx::HTMX_JS_PATH);
    let hashed = get(hashed_url).await;
    assert_eq!(hashed.status(), StatusCode::OK);
    assert_eq!(
        hashed.headers()["cache-control"].to_str().unwrap(),
        "public, max-age=31536000, immutable"
    );
    let body = axum::body::to_bytes(hashed.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(&body[..], crate::htmx::HTMX_JS);
}

#[cfg(feature = "htmx")]
#[tokio::test]
async fn htmx_csrf_helper_is_csp_compatible_javascript() {
    let router = test_router(vec![test_get_route("/dummy", "dummy")]);

    let response = router
        .oneshot(
            Request::builder()
                .uri(crate::htmx::HTMX_CSRF_JS_PATH)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("text/javascript; charset=utf-8")
    );

    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let js = std::str::from_utf8(&body).expect("csrf helper should be valid utf-8");

    assert!(js.contains("htmx:configRequest"));
    assert!(js.contains("X-CSRF-Token"));
    assert!(!js.contains("<script"));
}

#[cfg(feature = "htmx")]
#[tokio::test]
async fn build_router_serves_htmx_js() {
    let router = test_router(vec![test_get_route("/dummy", "dummy")]);

    let response = router
        .oneshot(
            Request::builder()
                .uri(crate::htmx::HTMX_JS_PATH)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let ct = response
        .headers()
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(ct.contains("javascript"));
}

#[cfg(feature = "htmx")]
#[tokio::test]
async fn build_router_serves_htmx_csrf_js() {
    let router = test_router(vec![test_get_route("/dummy", "dummy")]);

    let response = router
        .oneshot(
            Request::builder()
                .uri(crate::htmx::HTMX_CSRF_JS_PATH)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let csp = response
        .headers()
        .get("content-security-policy")
        .expect("framework JS should still receive security headers")
        .to_str()
        .unwrap();
    assert!(csp.contains("script-src 'self'"), "csp = {csp}");
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let js = std::str::from_utf8(&body).expect("csrf helper should be valid utf-8");
    assert!(js.contains("htmx:configRequest"));
    assert!(js.contains("X-CSRF-Token"));
}

#[tokio::test]
async fn build_router_serves_default_favicon_without_404() {
    let router = test_router(vec![test_get_route("/dummy", "dummy")]);

    let response = router
        .oneshot(
            Request::builder()
                .uri(crate::router::DEFAULT_FAVICON_PATH)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert!(
        response.headers().contains_key("content-security-policy"),
        "framework fallback responses should still receive security headers"
    );
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(body.is_empty());
}

#[tokio::test]
async fn build_router_does_not_override_user_favicon_route() {
    let router = test_router(vec![test_get_route(
        crate::router::DEFAULT_FAVICON_PATH,
        "favicon",
    )]);

    let response = router
        .oneshot(
            Request::builder()
                .uri(crate::router::DEFAULT_FAVICON_PATH)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(&body[..], b"ok");
}

#[tokio::test]
async fn build_router_serves_static_files_for_unmatched_paths() {
    use std::collections::HashMap;

    let tmp = tempfile::tempdir().expect("tempdir");
    let dist = tmp.path().join("dist");
    std::fs::create_dir_all(dist.join("docs")).expect("mkdir");
    std::fs::write(dist.join("docs/index.html"), "<h1>Static Docs</h1>").expect("write");

    let manifest = crate::static_gen::StaticManifest::new(HashMap::from([(
        "/docs".to_owned(),
        crate::static_gen::ManifestEntry::new("docs/index.html".to_owned()),
    )]))
    .with_generated_at("2026-03-27T00:00:00Z");
    let json = serde_json::to_string(&manifest).expect("serialize");
    std::fs::write(dist.join("manifest.json"), json).expect("write manifest");

    // No dynamic route for /docs — only a static file.
    let config = AutumnConfig::default();
    let state = crate::state::AppState::from_inner(crate::state::AppStateInner {
        health_detailed: true,
        ..crate::state::AppStateInner::test_default_fields()
    });
    let router = crate::router::build_router_with_static(
        vec![test_get_route("/other", "other_page")],
        &config,
        state,
        Some(dist.as_path()),
    );

    // The manifest lookup normalizes the trailing slash.
    let response = router
        .oneshot(
            Request::builder()
                .uri("/docs/")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let csp = response
        .headers()
        .get("content-security-policy")
        .expect("static-first HTML should still receive security headers")
        .to_str()
        .unwrap();
    assert!(csp.contains("script-src 'self'"), "csp = {csp}");
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(std::str::from_utf8(&body).unwrap(), "<h1>Static Docs</h1>");
}

/// #1832 through the composed `build_router_with_static` stack rather than
/// the router tests' narrower helper: the manifest's recorded type must
/// survive the security-headers layer and arrive alongside
/// `X-Content-Type-Options: nosniff` — which is precisely why it has to be
/// right. `/feed` is extensionless and stored as `feed/index.html`, so both
/// legacy clues say `text/html`; only the recorded value makes it RSS.
#[tokio::test]
async fn build_router_serves_recorded_content_type_with_nosniff() {
    use std::collections::HashMap;

    let tmp = tempfile::tempdir().expect("tempdir");
    let dist = tmp.path().join("dist");
    std::fs::create_dir_all(dist.join("feed")).expect("mkdir");
    std::fs::write(dist.join("feed/index.html"), "<rss/>").expect("write");

    let manifest = crate::static_gen::StaticManifest::new(HashMap::from([(
        "/feed".to_owned(),
        crate::static_gen::ManifestEntry::new("feed/index.html".to_owned())
            .with_content_type(Some("application/rss+xml".to_owned())),
    )]));
    std::fs::write(
        dist.join("manifest.json"),
        serde_json::to_string(&manifest).expect("serialize"),
    )
    .expect("write manifest");

    let config = AutumnConfig::default();
    let router = crate::router::build_router_with_static(
        Vec::new(),
        &config,
        AppState::for_test(),
        Some(dist.as_path()),
    );

    let response = router
        .oneshot(Request::builder().uri("/feed").body(Body::empty()).unwrap())
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/rss+xml"),
        "the recorded type must survive the full composed stack"
    );
    assert_eq!(
        response
            .headers()
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff"),
        "nosniff is why the recorded type has to be correct: the browser \
             will not second-guess it"
    );
}

/// An edge-only build has no static pages. Old ones in `dist/` must not
/// ship with it.
#[test]
fn an_empty_static_build_clears_stale_output() {
    let tmp = tempfile::tempdir().expect("temp dir");
    let dist = tmp.path().join("dist");
    std::fs::create_dir_all(dist.join("about")).expect("mkdir");
    std::fs::write(dist.join("about/index.html"), "stale").expect("write");

    clear_stale_static_output(&dist).expect("clears");
    assert!(!dist.exists(), "stale dist/ must be gone");

    clear_stale_static_output(&dist).expect("a missing dist/ is fine");
}

#[test]
fn no_static_routes_fails_the_static_build_unless_empty_is_allowed() {
    assert_eq!(no_static_routes_exit_code(false), 1);
    assert_eq!(no_static_routes_exit_code(true), 0);
    assert_eq!(
        BUILD_STATIC_ALLOW_EMPTY_ENV,
        "AUTUMN_BUILD_STATIC_ALLOW_EMPTY"
    );
}

#[tokio::test]
async fn build_mode_static_rendering_bypasses_startup_barrier() {
    // Boxed: the future holds the whole `AutumnConfig`, past clippy's
    // `large_futures` limit.
    Box::pin(temp_env::async_with_vars(
        [("AUTUMN_BUILD_STATIC", Some("1"))],
        async {
            let config = AutumnConfig::default();
            let state = AppState::for_test().with_startup_complete(false);
            let router = crate::router::build_router(
                vec![Route {
                    method: http::Method::GET,
                    path: "/about",
                    handler: axum::routing::get(|| async { "About Page Content" }),
                    name: "about",
                    api_doc: crate::openapi::ApiDoc {
                        method: "GET",
                        path: "/about",
                        operation_id: "about",
                        success_status: 200,
                        ..Default::default()
                    },
                    repository: None,
                    idempotency: crate::route::RouteIdempotency::Direct,
                    timeout: crate::route::RouteTimeout::Inherit,
                    criticality: crate::admission::Criticality::Default,
                    seo: crate::seo::SeoRouteDefaults::EMPTY,
                    api_version: None,
                    sunset_opt_out: false,
                    group: None,
                }],
                &config,
                state,
            );
            let tmp = tempfile::tempdir().unwrap();
            let dist = tmp.path().join("dist");

            let result = crate::static_gen::render_static_routes(
                router,
                &[crate::static_gen::StaticRouteMeta {
                    path: "/about",
                    name: "about",
                    revalidate: None,
                    params_fn: None,
                    seo: crate::seo::SeoRouteDefaults::EMPTY,
                    content_type: None,
                }],
                &dist,
            )
            .await;

            assert!(result.is_ok(), "build failed: {:?}", result.err());
            let html = std::fs::read_to_string(dist.join("about/index.html")).unwrap();
            assert_eq!(html, "About Page Content");
        },
    ))
    .await;
}

#[tokio::test]
async fn build_router_injects_live_reload_script_when_enabled() {
    let reload_file = tempfile::NamedTempFile::new().expect("reload state file");
    std::fs::write(reload_file.path(), r#"{"version":0,"kind":"full"}"#).expect("write");
    temp_env::async_with_vars(
        [
            ("AUTUMN_DEV_RELOAD", Some("1")),
            (
                "AUTUMN_DEV_RELOAD_STATE",
                Some(reload_file.path().to_str().expect("utf-8 path")),
            ),
        ],
        async {
            let router = test_router(vec![Route {
                method: http::Method::GET,
                path: "/page",
                handler: axum::routing::get(|| async {
                    axum::response::Html("<html><body><main>ok</main></body></html>")
                }),
                name: "page",
                api_doc: crate::openapi::ApiDoc {
                    method: "GET",
                    path: "/page",
                    operation_id: "page",
                    success_status: 200,
                    ..Default::default()
                },
                repository: None,
                idempotency: crate::route::RouteIdempotency::Direct,
                timeout: crate::route::RouteTimeout::Inherit,
                criticality: crate::admission::Criticality::Default,
                seo: crate::seo::SeoRouteDefaults::EMPTY,
                api_version: None,
                sunset_opt_out: false,
                group: None,
            }]);

            let response = router
                .oneshot(Request::builder().uri("/page").body(Body::empty()).unwrap())
                .await
                .unwrap();

            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let html = std::str::from_utf8(&body).expect("utf-8");
            assert!(html.contains("/__autumn/live-reload"));
        },
    )
    .await;
}

#[tokio::test]
async fn build_router_mounts_dev_reload_script_endpoint_when_enabled() {
    // The injected `<script src="/__autumn/live-reload.js">` works under the default
    // CSP (`script-src 'self'`) only if the framework serves the JS at that path.
    let reload_file = tempfile::NamedTempFile::new().expect("reload state file");
    std::fs::write(reload_file.path(), r#"{"version":0,"kind":"full"}"#).expect("write");
    temp_env::async_with_vars(
        [
            ("AUTUMN_DEV_RELOAD", Some("1")),
            (
                "AUTUMN_DEV_RELOAD_STATE",
                Some(reload_file.path().to_str().expect("utf-8 path")),
            ),
        ],
        async {
            let router = test_router(vec![test_get_route("/dummy", "dummy")]);

            let response = router
                .oneshot(
                    Request::builder()
                        .uri("/__autumn/live-reload.js")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();

            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok()),
                Some("application/javascript; charset=utf-8")
            );
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let js = std::str::from_utf8(&body).expect("utf-8");
            assert!(js.contains("fetch("), "js body: {js}");
        },
    )
    .await;
}

#[tokio::test]
async fn build_router_mounts_dev_reload_endpoint_when_enabled() {
    let reload_file = tempfile::NamedTempFile::new().expect("reload state file");
    std::fs::write(reload_file.path(), r#"{"version":7,"kind":"css"}"#).expect("write");
    temp_env::async_with_vars(
        [
            ("AUTUMN_DEV_RELOAD", Some("1")),
            (
                "AUTUMN_DEV_RELOAD_STATE",
                Some(reload_file.path().to_str().expect("utf-8 path")),
            ),
        ],
        async {
            let router = test_router(vec![test_get_route("/dummy", "dummy")]);

            let response = router
                .oneshot(
                    Request::builder()
                        .uri("/__autumn/live-reload")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();

            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response.headers().get("cache-control").unwrap(),
                "no-store, no-cache, must-revalidate"
            );
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            assert_eq!(&body[..], br#"{"version":7,"kind":"css"}"#);
        },
    )
    .await;
}

#[tokio::test]
async fn build_router_disables_cache_for_static_assets_in_dev_reload_mode() {
    let project = tempfile::tempdir().expect("project dir");
    let static_dir = project.path().join("static");
    std::fs::create_dir_all(&static_dir).expect("mkdir");
    std::fs::write(static_dir.join("demo.txt"), "hello").expect("write static file");
    let reload_file = tempfile::NamedTempFile::new().expect("reload state file");
    std::fs::write(reload_file.path(), r#"{"version":0,"kind":"full"}"#).expect("write");
    temp_env::async_with_vars(
        [
            (
                "AUTUMN_MANIFEST_DIR",
                Some(project.path().to_str().expect("utf-8 path")),
            ),
            ("AUTUMN_DEV_RELOAD", Some("1")),
            (
                "AUTUMN_DEV_RELOAD_STATE",
                Some(reload_file.path().to_str().expect("utf-8 path")),
            ),
        ],
        async {
            let router = test_router(vec![test_get_route("/dummy", "dummy")]);

            let response = router
                .oneshot(
                    Request::builder()
                        .uri("/static/demo.txt")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();

            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response.headers().get("cache-control").unwrap(),
                "no-store, no-cache, must-revalidate"
            );
        },
    )
    .await;
}

#[test]
fn app_builder_accepts_static_routes() {
    use crate::static_gen::StaticRouteMeta;
    let metas = vec![StaticRouteMeta {
        path: "/about",
        name: "about",
        revalidate: None,
        params_fn: None,
        seo: crate::seo::SeoRouteDefaults::EMPTY,
        content_type: None,
    }];
    let builder = app().static_routes(metas);
    assert_eq!(builder.static_metas.len(), 1);
}

#[test]
fn project_dir_defaults_to_subdir() {
    // Without AUTUMN_MANIFEST_DIR the subdir stays relative to the cwd.
    let env = crate::config::MockEnv::new();
    let dir = super::project_dir("dist", &env);
    assert_eq!(dir, std::path::PathBuf::from("dist"));
}

/// Helper to build a test router with custom config.
pub fn test_router_with_config(routes: Vec<Route>, config: &AutumnConfig) -> axum::Router {
    let state = crate::state::AppState::from_inner(crate::state::AppStateInner {
        health_detailed: true,
        ..crate::state::AppStateInner::test_default_fields()
    });
    crate::router::build_router(routes, config, state)
}

#[tokio::test]
async fn cors_wildcard_allows_any_origin() {
    let mut config = AutumnConfig::default();
    config.cors.allowed_origins = vec!["*".to_owned()];
    let router = test_router_with_config(vec![test_get_route("/test", "test")], &config);

    let response = router
        .oneshot(
            Request::builder()
                .uri("/test")
                .header("Origin", "https://example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("access-control-allow-origin")
            .unwrap(),
        "*"
    );
}

#[tokio::test]
async fn cors_specific_origin_reflected() {
    let mut config = AutumnConfig::default();
    config.cors.allowed_origins = vec!["https://example.com".to_owned()];
    let router = test_router_with_config(vec![test_get_route("/test", "test")], &config);

    let response = router
        .oneshot(
            Request::builder()
                .uri("/test")
                .header("Origin", "https://example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get("access-control-allow-origin")
            .unwrap(),
        "https://example.com"
    );
}

#[tokio::test]
async fn cors_disabled_when_no_origins() {
    let config = AutumnConfig::default();
    assert!(config.cors.allowed_origins.is_empty());
    let router = test_router_with_config(vec![test_get_route("/test", "test")], &config);

    let response = router
        .oneshot(
            Request::builder()
                .uri("/test")
                .header("Origin", "https://example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response
            .headers()
            .get("access-control-allow-origin")
            .is_none()
    );
}

#[tokio::test]
async fn cors_preflight_returns_204() {
    let mut config = AutumnConfig::default();
    config.cors.allowed_origins = vec!["https://example.com".to_owned()];
    let router = test_router_with_config(vec![test_get_route("/test", "test")], &config);

    let response = router
        .oneshot(
            Request::builder()
                .method("OPTIONS")
                .uri("/test")
                .header("Origin", "https://example.com")
                .header("Access-Control-Request-Method", "GET")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response
            .headers()
            .contains_key("access-control-allow-methods")
    );
}

#[tokio::test]
async fn build_router_with_static_skips_without_manifest() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dist = tmp.path().join("dist");
    std::fs::create_dir_all(&dist).expect("mkdir");

    let config = AutumnConfig::default();
    let state = crate::state::AppState::from_inner(crate::state::AppStateInner {
        health_detailed: true,
        ..crate::state::AppStateInner::test_default_fields()
    });
    let router = crate::router::build_router_with_static(
        vec![test_get_route("/test", "test")],
        &config,
        state,
        Some(dist.as_path()),
    );

    let response = router
        .oneshot(Request::builder().uri("/test").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

#[tokio::test]
async fn build_router_with_static_none_dist() {
    let config = AutumnConfig::default();
    let state = crate::state::AppState::from_inner(crate::state::AppStateInner {
        health_detailed: true,
        ..crate::state::AppStateInner::test_default_fields()
    });
    let router = crate::router::build_router_with_static(
        vec![test_get_route("/test", "test")],
        &config,
        state,
        None,
    );

    let response = router
        .oneshot(Request::builder().uri("/test").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
}

// ── Startup transparency helper tests ─────────────────────────

#[test]
fn format_route_lines_lists_user_routes() {
    let routes = vec![
        test_get_route("/", "index"),
        test_get_route("/users/{id}", "get_user"),
    ];
    let config = AutumnConfig::default();
    let output = format_route_lines(&routes, &[], &config);
    assert!(output.contains("-> index"));
    assert!(output.contains("/ GET"));
    assert!(output.contains("/users/{id}"));
    assert!(output.contains("-> get_user"));
}

#[test]
fn config_runtime_drift_format_route_lines_uses_actuator_prefix() {
    let mut config = AutumnConfig::default();
    config.actuator.prefix = "/ops".to_owned();
    let output = format_route_lines(&[], &[], &config);
    assert!(output.contains("-> health"));
    assert!(output.contains("/ops/*"));
}

#[test]
fn format_task_lines_none_when_empty() {
    assert!(format_task_lines(&[]).is_none());
}

#[test]
fn format_task_lines_fixed_delay() {
    let tasks = vec![crate::task::TaskInfo {
        name: "cleanup".into(),
        schedule: crate::task::Schedule::FixedDelay(std::time::Duration::from_secs(300)),
        coordination: crate::task::TaskCoordination::Fleet,
        handler: |_| Box::pin(async { Ok(()) }),
    }];
    let output = format_task_lines(&tasks).unwrap();
    assert!(output.contains("cleanup (every 300s)"));
}

#[test]
fn format_task_lines_cron() {
    let tasks = vec![crate::task::TaskInfo {
        name: "nightly".into(),
        schedule: crate::task::Schedule::Cron {
            expression: "0 0 * * *".into(),
            timezone: None,
        },
        coordination: crate::task::TaskCoordination::Fleet,
        handler: |_| Box::pin(async { Ok(()) }),
    }];
    let output = format_task_lines(&tasks).unwrap();
    assert!(output.contains("nightly (cron 0 0 * * *)"));
}

#[test]
fn format_middleware_list_default() {
    let config = AutumnConfig::default();
    let output = format_middleware_list(&config);
    assert!(output.contains("RequestId"));
    assert!(output.contains("SecurityHeaders"));
    assert!(output.contains("Session (in-memory)"));
    assert!(output.contains("Metrics"));
    assert!(!output.contains("CORS"));
    assert!(!output.contains("CSRF"));
}

#[test]
fn format_middleware_list_with_cors_and_csrf() {
    let config = AutumnConfig {
        cors: crate::config::CorsConfig {
            allowed_origins: vec!["https://example.com".into()],
            ..crate::config::CorsConfig::default()
        },
        security: crate::security::config::SecurityConfig {
            csrf: crate::security::config::CsrfConfig {
                enabled: true,
                ..crate::security::config::CsrfConfig::default()
            },
            ..crate::security::config::SecurityConfig::default()
        },
        ..AutumnConfig::default()
    };
    let output = format_middleware_list(&config);
    assert!(output.contains("CORS"));
    assert!(output.contains("CSRF"));
}

#[test]
fn mask_database_url_with_password() {
    let masked = mask_database_url("postgres://user:secret@localhost:5432/mydb", 10);
    assert!(masked.contains("****"));
    assert!(!masked.contains("secret"));
    assert!(masked.contains("postgres://user:****@localhost:5432/mydb"));
    assert!(masked.contains("pool_size=10"));
}

#[test]
fn mask_database_url_without_password() {
    let masked = mask_database_url("postgres://localhost/mydb", 5);
    assert!(!masked.contains("****"));
    assert!(masked.contains("postgres://localhost/mydb"));
    assert!(masked.contains("pool_size=5"));
}

#[test]
fn mask_database_url_edge_cases() {
    // Percent-encoded password.
    let masked2 = mask_database_url("postgres://user:p%40ssw%3Ard%21@localhost:5432/mydb", 10);
    assert!(masked2.contains("****"));
    assert!(!masked2.contains("p%40ssw%3Ard%21"));
    assert!(masked2.contains("postgres://user:****@localhost:5432/mydb"));

    // Password with no user.
    let masked3 = mask_database_url("postgres://:secret@localhost:5432/mydb", 10);
    assert!(masked3.contains("****"));
    assert!(!masked3.contains("secret"));
    assert!(masked3.contains("postgres://:****@localhost:5432/mydb"));
}
// A SQLite operator reads their path back from the boot summary and a Postgres operator
// keeps the TLS settings they debug with; only the parts that carry a secret are masked.
#[test]
fn mask_database_url_keeps_the_diagnostic_parts_of_a_target() {
    let sqlite = mask_database_url("sqlite:///var/lib/app.db", 1);
    assert!(sqlite.contains("sqlite:///var/lib/app.db"), "{sqlite}");

    let read_only = mask_database_url("sqlite://file:app.db?mode=ro", 1);
    assert!(read_only.contains("mode=ro"), "{read_only}");

    let pg = mask_database_url("postgres://app@db/app?sslmode=verify-full", 10);
    assert!(pg.contains("sslmode=verify-full"), "{pg}");

    let secret = mask_database_url("postgres://app@db/app?sslpassword=hunter2", 10);
    assert!(!secret.contains("hunter2"), "{secret}");
}

#[test]
fn mask_database_url_invalid_url_fallback() {
    let masked = mask_database_url("this is completely invalid as a URL with supersecret", 10);
    assert!(masked.contains("****"));
    assert!(!masked.contains("supersecret"));
    assert!(masked.contains("pool_size=10"));
}

#[test]
fn format_config_summary_defaults() {
    let config = AutumnConfig::default();
    let output = format_config_summary(&config);
    assert!(output.contains("profile:    none"));
    assert!(output.contains("server:     127.0.0.1:3000"));
    assert!(output.contains("database:   not configured"));
    assert!(output.contains("log_level:"));
    assert!(output.contains("telemetry:  disabled"));
    assert!(output.contains("health:     /health"));
}

#[test]
fn format_config_summary_with_db() {
    let config = AutumnConfig {
        database: crate::config::DatabaseConfig {
            url: Some("postgres://user:pass@host/db".into()),
            pool_size: 20,
            ..crate::config::DatabaseConfig::default()
        },
        ..AutumnConfig::default()
    };
    let output = format_config_summary(&config);
    assert!(output.contains("user:****@host/db"));
    assert!(output.contains("pool_size=20"));
    assert!(!output.contains("pass"));
}

#[test]
fn format_config_summary_with_profile() {
    let config = AutumnConfig {
        profile: Some("prod".into()),
        ..AutumnConfig::default()
    };
    let output = format_config_summary(&config);
    assert!(output.contains("profile:    prod"));
}

#[test]
fn format_config_summary_with_telemetry() {
    let config = AutumnConfig {
        telemetry: crate::config::TelemetryConfig {
            enabled: true,
            service_name: "orders-api".into(),
            otlp_endpoint: Some("http://otel-collector:4317".into()),
            ..crate::config::TelemetryConfig::default()
        },
        ..AutumnConfig::default()
    };
    let output = format_config_summary(&config);
    assert!(output.contains("telemetry:  Grpc -> http://otel-collector:4317"));
}

#[test]
fn log_startup_transparency_runs_without_panic() {
    // No subscriber is installed, so this only checks that logging does not panic.
    let routes = vec![test_get_route("/", "index")];
    let tasks = vec![crate::task::TaskInfo {
        name: "cleanup".into(),
        schedule: crate::task::Schedule::FixedDelay(std::time::Duration::from_secs(60)),
        coordination: crate::task::TaskCoordination::Fleet,
        handler: |_| Box::pin(async { Ok(()) }),
    }];
    let config = AutumnConfig::default();
    log_startup_transparency(&routes, &tasks, &[], &config);
}

#[test]
fn log_startup_transparency_no_tasks() {
    let routes = vec![test_get_route("/health", "check")];
    let config = AutumnConfig::default();
    log_startup_transparency(&routes, &[], &[], &config);
}

#[cfg(feature = "ws")]
#[tokio::test]
async fn start_task_scheduler_broadcasts_events() {
    let state = crate::state::AppState::from_inner(crate::state::AppStateInner {
        health_detailed: true,
        ..crate::state::AppStateInner::test_default_fields()
    });

    let mut rx = state.channels().subscribe("sys:tasks");

    let task = crate::task::TaskInfo {
        name: "test_broadcaster".into(),
        schedule: crate::task::Schedule::FixedDelay(std::time::Duration::from_millis(1)),
        coordination: crate::task::TaskCoordination::Fleet,
        handler: |_| Box::pin(async { Ok(()) }),
    };

    let state_clone = state.clone();
    tokio::spawn(async move {
        super::start_task_scheduler(
            vec![task],
            &state_clone,
            &tokio_util::sync::CancellationToken::new(),
        );
    });

    let msg1 = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
        .await
        .expect("timeout waiting for start event")
        .expect("channel closed");
    let json1: serde_json::Value = serde_json::from_str(msg1.as_str()).unwrap();
    assert_eq!(json1["event"], "started");
    assert_eq!(json1["task"], "test_broadcaster");

    let msg2 = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
        .await
        .expect("timeout waiting for success event")
        .expect("channel closed");
    let json2: serde_json::Value = serde_json::from_str(msg2.as_str()).unwrap();
    assert_eq!(json2["event"], "success");
    assert_eq!(json2["task"], "test_broadcaster");
    assert!(json2.get("duration_ms").is_some());
}

#[cfg(feature = "ws")]
#[tokio::test]
async fn start_task_scheduler_broadcasts_failure_events() {
    let state = crate::state::AppState::from_inner(crate::state::AppStateInner {
        health_detailed: true,
        ..crate::state::AppStateInner::test_default_fields()
    });

    let mut rx = state.channels().subscribe("sys:tasks");

    let task = crate::task::TaskInfo {
        name: "test_failing_task".into(),
        schedule: crate::task::Schedule::FixedDelay(std::time::Duration::from_millis(1)),
        coordination: crate::task::TaskCoordination::Fleet,
        handler: |_| Box::pin(async { Err(crate::AutumnError::bad_request_msg("forced error")) }),
    };

    let state_clone = state.clone();
    tokio::spawn(async move {
        super::start_task_scheduler(
            vec![task],
            &state_clone,
            &tokio_util::sync::CancellationToken::new(),
        );
    });

    // Skip the "started" event.
    let _ = rx.recv().await.unwrap();

    let msg2 = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
        .await
        .expect("timeout waiting for failure event")
        .expect("channel closed");
    let json2: serde_json::Value = serde_json::from_str(msg2.as_str()).unwrap();
    assert_eq!(json2["event"], "failure");
    assert_eq!(json2["task"], "test_failing_task");
    assert_eq!(json2["error"], "forced error");
}

#[tokio::test]
async fn execute_task_result_ok_returns_duration() {
    let state = AppState::for_test();
    let handler: crate::task::TaskHandler = |_| Box::pin(async { Ok(()) });
    let start = state.monotonic();
    let result =
        super::execute_task_result(&state, handler, start, "test_task", "fixed_delay", false).await;
    assert!(result.is_ok(), "expected Ok from successful handler");
    assert!(result.unwrap() < u64::MAX);
}

#[tokio::test]
async fn execute_task_result_err_returns_duration_and_message() {
    let state = AppState::for_test();
    let handler: crate::task::TaskHandler =
        |_| Box::pin(async { Err(crate::AutumnError::bad_request_msg("test error")) });
    let start = state.monotonic();
    let result =
        super::execute_task_result(&state, handler, start, "test_task", "fixed_delay", false).await;
    assert!(result.is_err(), "expected Err from failing handler");
    let (duration_ms, msg) = result.unwrap_err();
    assert!(duration_ms < u64::MAX);
    assert!(msg.contains("test error"));
}

fn instantly_panicking_scheduled_handler(
    _state: AppState,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send>> {
    panic!("panic before scheduled future")
}

#[tokio::test]
async fn execute_task_result_reports_immediate_handler_panics() {
    let state = AppState::for_test();
    let start = state.monotonic();
    let result = super::execute_task_result(
        &state,
        instantly_panicking_scheduled_handler,
        start,
        "test_task",
        "fixed_delay",
        false,
    )
    .await;

    let (duration_ms, msg) = result.expect_err("expected Err from panicking handler");
    assert!(duration_ms < u64::MAX);
    assert!(msg.contains("scheduled task handler panicked: panic before scheduled future"));
}

/// A tick whose handler panics before it returns its future is metered
/// too (issue #1720).
#[tokio::test]
async fn execute_task_result_meters_an_immediate_handler_panic() {
    let state = AppState::for_test();
    let accountant = crate::cost::CostAccountant::new(10);
    state.insert_extension(accountant.clone());
    let start = state.monotonic();
    let result = super::execute_task_result(
        &state,
        instantly_panicking_scheduled_handler,
        start,
        "test_task",
        "fixed_delay",
        false,
    )
    .await;

    assert!(result.is_err());
    assert_eq!(accountant.snapshot().tasks.total.runs, 1);
}

#[tokio::test]
async fn execute_fixed_delay_task_does_not_timeout_in_process_runs() {
    let state = AppState::for_test();
    state.task_registry.register_scheduled(
        "slow_task",
        "every 1s",
        crate::task::TaskCoordination::Fleet,
        "in_process",
        "replica-a",
    );
    let handler: crate::task::TaskHandler = |_| {
        Box::pin(async {
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            Ok(())
        })
    };
    let coordinator = std::sync::Arc::new(crate::scheduler::InProcessSchedulerCoordinator::new(
        "replica-a",
    ));

    super::execute_fixed_delay_task(
        "slow_task".to_owned(),
        state.clone(),
        handler,
        std::time::Duration::from_secs(1),
        crate::task::TaskCoordination::Fleet,
        coordinator,
        std::time::Duration::from_millis(10),
        tokio_util::sync::CancellationToken::new(),
    )
    .await;

    let snapshot = state.task_registry.snapshot();
    let status = &snapshot["slow_task"];
    assert_eq!(status.status, "idle");
    assert_eq!(status.last_result.as_deref(), Some("ok"));
    assert_eq!(status.total_runs, 1);
    assert_eq!(status.total_failures, 0);
    assert!(status.last_error.is_none());
}

static SKIPPED_LEASE_HANDLER_CALLS: AtomicUsize = AtomicUsize::new(0);

struct DenyingSchedulerCoordinator;

impl crate::scheduler::SchedulerCoordinator for DenyingSchedulerCoordinator {
    fn backend(&self) -> &'static str {
        "postgres"
    }

    fn replica_id(&self) -> &'static str {
        "replica-a"
    }

    fn try_acquire<'a>(
        &'a self,
        _task_name: &'a str,
        _tick_key: &'a str,
        _coordination: crate::task::TaskCoordination,
    ) -> crate::scheduler::SchedulerFuture<
        'a,
        crate::AutumnResult<Option<crate::scheduler::SchedulerLease>>,
    > {
        Box::pin(async { Ok(None) })
    }
}

struct GrantingSchedulerCoordinator {
    backend: &'static str,
    tick_keys: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    release_count: Option<std::sync::Arc<AtomicUsize>>,
}

impl crate::scheduler::SchedulerCoordinator for GrantingSchedulerCoordinator {
    fn backend(&self) -> &'static str {
        self.backend
    }

    fn replica_id(&self) -> &'static str {
        "replica-a"
    }

    fn try_acquire<'a>(
        &'a self,
        _task_name: &'a str,
        tick_key: &'a str,
        _coordination: crate::task::TaskCoordination,
    ) -> crate::scheduler::SchedulerFuture<
        'a,
        crate::AutumnResult<Option<crate::scheduler::SchedulerLease>>,
    > {
        Box::pin(async move {
            self.tick_keys.lock().unwrap().push(tick_key.to_owned());
            let lease = self.release_count.as_ref().map_or_else(
                || crate::scheduler::SchedulerLease::local(self.backend, "replica-a"),
                |release_count| {
                    crate::scheduler::SchedulerLease::tracked(
                        self.backend,
                        "replica-a",
                        std::sync::Arc::clone(release_count),
                    )
                },
            );
            Ok(Some(lease))
        })
    }
}

fn counted_scheduled_handler(
    _state: AppState,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::AutumnResult<()>> + Send>> {
    Box::pin(async {
        SKIPPED_LEASE_HANDLER_CALLS.fetch_add(1, Ordering::SeqCst);
        Ok(())
    })
}

#[tokio::test]
async fn execute_fixed_delay_task_skips_handler_when_lease_is_not_acquired() {
    SKIPPED_LEASE_HANDLER_CALLS.store(0, Ordering::SeqCst);
    let state = AppState::for_test();
    state.task_registry.register_scheduled(
        "claimed_elsewhere",
        "every 1s",
        crate::task::TaskCoordination::Fleet,
        "postgres",
        "replica-a",
    );
    let coordinator = std::sync::Arc::new(DenyingSchedulerCoordinator);

    super::execute_fixed_delay_task(
        "claimed_elsewhere".to_owned(),
        state.clone(),
        counted_scheduled_handler,
        std::time::Duration::from_secs(1),
        crate::task::TaskCoordination::Fleet,
        coordinator,
        std::time::Duration::from_secs(1),
        tokio_util::sync::CancellationToken::new(),
    )
    .await;

    let snapshot = state.task_registry.snapshot();
    let status = &snapshot["claimed_elsewhere"];
    assert_eq!(SKIPPED_LEASE_HANDLER_CALLS.load(Ordering::SeqCst), 0);
    assert_eq!(status.total_runs, 0);
    assert!(status.current_leader.is_none());
    assert!(status.last_tick.is_none());
}

/// A `SQLite` lease and a Postgres tick row expire, so a deferred tick takes
/// them only after the wait. An in-process lease does not expire, so the
/// tick holds it while it waits (#1720).
#[tokio::test(start_paused = true)]
async fn deferred_tick_takes_an_expiring_lease_only_after_the_wait() {
    for (backend, acquired_while_high) in [("sqlite", 0), ("postgres", 0), ("in_process", 1)] {
        let name = format!("cost_lease_order_{backend}");
        crate::cost::mark_deferrable(crate::cost::WorkKind::Task, &name);
        let state = cron_test_state();
        let signal = crate::cost::CostSignal::new(Some(1.0));
        signal.set(5.0);
        state.insert_extension(signal.clone());
        let tick_keys = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let coordinator = std::sync::Arc::new(GrantingSchedulerCoordinator {
            backend,
            tick_keys: std::sync::Arc::clone(&tick_keys),
            release_count: None,
        });
        let handler: crate::task::TaskHandler = |_| Box::pin(async { Ok(()) });
        let run = tokio::spawn(super::execute_cron_task(
            name,
            state,
            handler,
            crate::task::TaskCoordination::Fleet,
            coordinator,
            std::time::Duration::from_secs(30),
            super::CronTick {
                unix_secs: 1_700_000_000,
                window: std::time::Duration::from_secs(60),
            },
            super::CostGate {
                shutdown: tokio_util::sync::CancellationToken::new(),
                waiting: None,
                waited: std::sync::atomic::AtomicBool::new(false),
            },
        ));

        tokio::time::sleep(std::time::Duration::from_secs(90)).await;
        assert_eq!(
            tick_keys.lock().unwrap().len(),
            acquired_while_high,
            "{backend}"
        );

        signal.set(0.5);
        run.await.expect("the tick ends");
        assert_eq!(tick_keys.lock().unwrap().len(), 1, "{backend}");
    }
}

/// A `SQLite` coordinator that raises the cost signal during its first
/// lease attempt, and records the key and the fold flag of each attempt.
struct RisingSignal {
    signal: crate::cost::CostSignal,
    acquired: std::sync::Arc<AtomicUsize>,
    /// The key and the fold flag at each lease attempt.
    seen: std::sync::Arc<std::sync::Mutex<Vec<(String, bool)>>>,
    flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl crate::scheduler::SchedulerCoordinator for RisingSignal {
    fn backend(&self) -> &'static str {
        "sqlite"
    }

    fn replica_id(&self) -> &'static str {
        "replica-a"
    }

    fn try_acquire<'a>(
        &'a self,
        _task_name: &'a str,
        tick_key: &'a str,
        _coordination: crate::task::TaskCoordination,
    ) -> crate::scheduler::SchedulerFuture<
        'a,
        crate::AutumnResult<Option<crate::scheduler::SchedulerLease>>,
    > {
        Box::pin(async move {
            self.seen
                .lock()
                .unwrap()
                .push((tick_key.to_owned(), self.flag.load(Ordering::SeqCst)));
            if self.acquired.fetch_add(1, Ordering::SeqCst) == 0 {
                self.signal.set(5.0);
            }
            Ok(Some(crate::scheduler::SchedulerLease::local(
                "sqlite",
                "replica-a",
            )))
        })
    }
}

/// A `SQLite` lease attempt that the signal outruns: the signal rises while
/// the tick takes its lease. The tick gives the lease back, waits, and runs
/// only after the signal falls (#1720).
#[tokio::test(start_paused = true)]
async fn deferred_tick_gives_back_a_sqlite_lease_when_the_signal_rises() {
    static RAN: AtomicUsize = AtomicUsize::new(0);
    static SEEN_RETRY_TICK: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    let name = "cost_sqlite_rising_signal".to_owned();
    crate::cost::mark_deferrable(crate::cost::WorkKind::Task, &name);
    let state = cron_test_state();
    let signal = crate::cost::CostSignal::new(Some(1.0));
    state.insert_extension(signal.clone());
    let acquired = std::sync::Arc::new(AtomicUsize::new(0));
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    // The cron loop reserves the fold flag before it spawns the tick.
    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let coordinator = std::sync::Arc::new(RisingSignal {
        signal: signal.clone(),
        acquired: std::sync::Arc::clone(&acquired),
        seen: std::sync::Arc::clone(&seen),
        flag: std::sync::Arc::clone(&flag),
    });
    let handler: crate::task::TaskHandler = |_| {
        Box::pin(async {
            RAN.fetch_add(1, Ordering::SeqCst);
            *SEEN_RETRY_TICK.lock().unwrap() =
                crate::scheduler::current_tick().map(|tick| tick.tick_key().to_owned());
            Ok(())
        })
    };
    let run = tokio::spawn(super::execute_cron_task(
        name,
        state,
        handler,
        crate::task::TaskCoordination::Fleet,
        coordinator,
        std::time::Duration::from_secs(30),
        super::CronTick {
            unix_secs: 1_700_000_000,
            window: std::time::Duration::from_secs(60),
        },
        super::CostGate {
            shutdown: tokio_util::sync::CancellationToken::new(),
            waiting: Some(std::sync::Arc::clone(&flag)),
            waited: std::sync::atomic::AtomicBool::new(false),
        },
    ));

    tokio::time::sleep(std::time::Duration::from_secs(90)).await;
    assert_eq!(
        RAN.load(Ordering::SeqCst),
        0,
        "no run while the signal is high"
    );

    signal.set(0.5);
    run.await.expect("the tick ends");
    assert_eq!(RAN.load(Ordering::SeqCst), 1);
    assert_eq!(
        acquired.load(Ordering::SeqCst),
        2,
        "the lease is taken again"
    );
    let seen = seen.lock().unwrap().clone();
    assert_eq!(
        seen[0].0, "cost_sqlite_rising_signal:1700000000",
        "{seen:?}"
    );
    assert_eq!(
        seen[1].0, seen[0].0,
        "every replica resumes against the one tick key: {seen:?}"
    );
    assert!(
        seen.iter().all(|(_, reserved)| *reserved),
        "later ticks stay folded while a lease attempt is in flight: {seen:?}"
    );
    assert!(
        !flag.load(Ordering::SeqCst),
        "the tick clears the reservation"
    );
    assert_eq!(
        SEEN_RETRY_TICK.lock().unwrap().as_deref(),
        Some("cost_sqlite_rising_signal:1700000000"),
        "the task sees the scheduled tick, not the retry key"
    );
}

/// A cron tick that does not get its lease clears the cost-gate flag, or
/// every later tick would fold into a wait that never happens (#1720).
#[tokio::test]
async fn execute_cron_task_clears_the_cost_flag_when_the_lease_is_taken() {
    let state = cron_test_state();
    let waiting = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let handler: crate::task::TaskHandler = |_| Box::pin(async { Ok(()) });

    super::execute_cron_task(
        "cron_lease_taken".to_owned(),
        state,
        handler,
        crate::task::TaskCoordination::Fleet,
        std::sync::Arc::new(DenyingSchedulerCoordinator),
        std::time::Duration::from_secs(30),
        super::CronTick {
            unix_secs: 1_700_000_000,
            window: std::time::Duration::from_secs(60),
        },
        super::CostGate {
            shutdown: tokio_util::sync::CancellationToken::new(),
            waiting: Some(std::sync::Arc::clone(&waiting)),
            waited: std::sync::atomic::AtomicBool::new(false),
        },
    )
    .await;

    assert!(!waiting.load(Ordering::SeqCst), "later ticks run again");
}

#[tokio::test]
async fn execute_fixed_delay_task_records_distributed_lease_ttl_timeout() {
    let state = AppState::for_test();
    state.task_registry.register_scheduled(
        "slow_distributed_task",
        "every 1s",
        crate::task::TaskCoordination::Fleet,
        "postgres",
        "replica-a",
    );
    let handler: crate::task::TaskHandler = |_| {
        Box::pin(async {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            Ok(())
        })
    };
    let coordinator = std::sync::Arc::new(GrantingSchedulerCoordinator {
        backend: "postgres",
        tick_keys: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        release_count: None,
    });

    super::execute_fixed_delay_task(
        "slow_distributed_task".to_owned(),
        state.clone(),
        handler,
        std::time::Duration::from_secs(1),
        crate::task::TaskCoordination::Fleet,
        coordinator,
        std::time::Duration::from_millis(10),
        tokio_util::sync::CancellationToken::new(),
    )
    .await;

    let snapshot = state.task_registry.snapshot();
    let status = &snapshot["slow_distributed_task"];
    assert_eq!(status.status, "idle");
    assert_eq!(status.last_result.as_deref(), Some("failed"));
    assert_eq!(status.total_runs, 1);
    assert_eq!(status.total_failures, 1);
    assert!(
        status
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("lease TTL"))
    );
}

static SEEN_TICK: std::sync::Mutex<Option<crate::scheduler::ScheduledTick>> =
    std::sync::Mutex::new(None);

/// Grants every tick with fencing token 99.
struct FencingSchedulerCoordinator;

impl crate::scheduler::SchedulerCoordinator for FencingSchedulerCoordinator {
    fn backend(&self) -> &'static str {
        "postgres"
    }

    fn replica_id(&self) -> &'static str {
        "replica-a"
    }

    fn try_acquire<'a>(
        &'a self,
        _task_name: &'a str,
        _tick_key: &'a str,
        _coordination: crate::task::TaskCoordination,
    ) -> crate::scheduler::SchedulerFuture<
        'a,
        crate::AutumnResult<Option<crate::scheduler::SchedulerLease>>,
    > {
        Box::pin(async {
            Ok(Some(
                crate::scheduler::SchedulerLease::local("postgres", "replica-a")
                    .with_fencing_token(99),
            ))
        })
    }
}

/// Records the period that `try_acquire_for_period` gets.
struct PeriodRecordingCoordinator {
    period: std::sync::Mutex<Option<std::time::Duration>>,
}

impl crate::scheduler::SchedulerCoordinator for PeriodRecordingCoordinator {
    fn backend(&self) -> &'static str {
        "postgres"
    }

    fn replica_id(&self) -> &'static str {
        "replica-a"
    }

    fn try_acquire<'a>(
        &'a self,
        _task_name: &'a str,
        _tick_key: &'a str,
        _coordination: crate::task::TaskCoordination,
    ) -> crate::scheduler::SchedulerFuture<
        'a,
        crate::AutumnResult<Option<crate::scheduler::SchedulerLease>>,
    > {
        Box::pin(async { Ok(None) })
    }

    fn try_acquire_for_period<'a>(
        &'a self,
        _task_name: &'a str,
        _tick_key: &'a str,
        _coordination: crate::task::TaskCoordination,
        period: std::time::Duration,
    ) -> crate::scheduler::SchedulerFuture<
        'a,
        crate::AutumnResult<Option<crate::scheduler::SchedulerLease>>,
    > {
        *self.period.lock().unwrap() = Some(period);
        Box::pin(async { Ok(None) })
    }
}

#[tokio::test]
async fn fixed_delay_task_claims_its_tick_for_the_delay() {
    let coordinator = std::sync::Arc::new(PeriodRecordingCoordinator {
        period: std::sync::Mutex::new(None),
    });
    let handler: crate::task::TaskHandler = |_| Box::pin(async { Ok(()) });

    super::execute_fixed_delay_task(
        "hourly_task".to_owned(),
        AppState::for_test(),
        handler,
        std::time::Duration::from_secs(3_600),
        crate::task::TaskCoordination::Fleet,
        std::sync::Arc::clone(&coordinator) as _,
        std::time::Duration::from_secs(300),
        tokio_util::sync::CancellationToken::new(),
    )
    .await;

    assert_eq!(
        *coordinator.period.lock().unwrap(),
        Some(std::time::Duration::from_secs(3_600))
    );
}

fn fleet_task_info(coordination: crate::task::TaskCoordination) -> crate::task::TaskInfo {
    crate::task::TaskInfo {
        name: "nightly".to_owned(),
        schedule: crate::task::Schedule::FixedDelay(std::time::Duration::from_secs(60)),
        coordination,
        handler: |_| Box::pin(async { Ok(()) }),
    }
}

// Issue #3052: the boot warning reads its hints through the env seam.
#[test]
fn in_process_fleet_warning_names_the_hint_and_the_fix() {
    let config = AutumnConfig::default();
    let tasks = [fleet_task_info(crate::task::TaskCoordination::Fleet)];
    let env = crate::config::MockEnv::new().with("AUTUMN_REPLICAS", "3");

    let warning = super::in_process_fleet_warning(&config, &tasks, &env)
        .expect("three replicas on in_process must warn");
    assert!(
        warning.contains("AUTUMN_REPLICAS is more than 1"),
        "{warning}"
    );
    assert!(warning.contains("scheduler.backend = \""), "{warning}");

    let k8s = crate::config::MockEnv::new().with("KUBERNETES_SERVICE_HOST", "10.0.0.1");
    assert!(super::in_process_fleet_warning(&config, &tasks, &k8s).is_some());
}

#[test]
fn in_process_fleet_warning_is_silent_without_a_hint_or_a_fleet_task() {
    let config = AutumnConfig::default();
    let fleet = [fleet_task_info(crate::task::TaskCoordination::Fleet)];
    let local = [fleet_task_info(crate::task::TaskCoordination::PerReplica)];
    let crowd = crate::config::MockEnv::new().with("AUTUMN_REPLICAS", "5");

    assert!(
        super::in_process_fleet_warning(&config, &fleet, &crate::config::MockEnv::new()).is_none(),
        "no hint"
    );
    assert!(
        super::in_process_fleet_warning(&config, &local, &crowd).is_none(),
        "per-replica tasks run on every replica by design"
    );

    let mut coordinated = AutumnConfig::default();
    coordinated.scheduler.backend = crate::config::SchedulerBackend::Postgres;
    assert!(super::in_process_fleet_warning(&coordinated, &fleet, &crowd).is_none());
}

#[tokio::test]
async fn scheduled_handler_sees_its_tick_and_fencing_token() {
    let state = cron_test_state();
    state.task_registry.register_scheduled(
        "cron_fence_task",
        "cron 0 * * * * *",
        crate::task::TaskCoordination::Fleet,
        "postgres",
        "replica-a",
    );
    let handler: crate::task::TaskHandler = |_| {
        Box::pin(async {
            *SEEN_TICK.lock().unwrap() = crate::scheduler::current_tick();
            Ok(())
        })
    };

    super::execute_cron_task(
        "cron_fence_task".to_owned(),
        state,
        handler,
        crate::task::TaskCoordination::Fleet,
        std::sync::Arc::new(FencingSchedulerCoordinator),
        std::time::Duration::from_secs(5),
        super::CronTick {
            unix_secs: 1_700_000_000,
            window: std::time::Duration::from_secs(60),
        },
        super::CostGate {
            shutdown: tokio_util::sync::CancellationToken::new(),
            waiting: None,
            waited: std::sync::atomic::AtomicBool::new(false),
        },
    )
    .await;

    let seen = SEEN_TICK
        .lock()
        .unwrap()
        .take()
        .expect("handler saw a tick");
    assert_eq!(seen.tick_key(), "cron_fence_task:1700000000");
    assert_eq!(seen.fencing_token(), Some(99));
}

#[tokio::test]
async fn execute_cron_task_uses_scheduled_occurrence_for_tick_key() {
    let state = AppState::for_test();
    state.task_registry.register_scheduled(
        "cron_review_task",
        "cron */10 * * * * *",
        crate::task::TaskCoordination::Fleet,
        "postgres",
        "replica-a",
    );
    let tick_keys = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let coordinator = std::sync::Arc::new(GrantingSchedulerCoordinator {
        backend: "postgres",
        tick_keys: std::sync::Arc::clone(&tick_keys),
        release_count: None,
    });
    let handler: crate::task::TaskHandler = |_| Box::pin(async { Ok(()) });
    let scheduled_unix_secs = 1_700_000_000;

    super::execute_cron_task(
        "cron_review_task".to_owned(),
        state.clone(),
        handler,
        crate::task::TaskCoordination::Fleet,
        coordinator,
        std::time::Duration::from_secs(30),
        super::CronTick {
            unix_secs: scheduled_unix_secs,
            window: std::time::Duration::from_secs(10),
        },
        super::CostGate {
            shutdown: tokio_util::sync::CancellationToken::new(),
            waiting: None,
            waited: std::sync::atomic::AtomicBool::new(false),
        },
    )
    .await;

    assert_eq!(
        tick_keys.lock().unwrap().as_slice(),
        ["cron_review_task:1700000000"]
    );
}

/// A test state whose clock is one second into the cron occurrence at
/// `1_700_000_000`, so the window check lets the occurrence run.
fn cron_test_state() -> AppState {
    AppState::for_test().with_clock(std::sync::Arc::new(crate::time::FixedClock::at(
        crate::time::Timestamp::from_second(1_700_000_001).expect("a valid timestamp"),
    )))
}

/// #3071: a cost wait, or a slow claim, can outlast the tick row.
/// Another replica can have run the occurrence, and the prune can have
/// deleted its row. An occurrence past its window does not run.
#[tokio::test]
async fn execute_cron_task_skips_an_occurrence_past_its_window() {
    static RUNS: AtomicUsize = AtomicUsize::new(0);

    async fn claims(scheduled_unix_secs: u64, waited: bool) -> Vec<String> {
        let state = AppState::for_test();
        state.task_registry.register_scheduled(
            "late_cron_task",
            "cron */10 * * * * *",
            crate::task::TaskCoordination::Fleet,
            "postgres",
            "replica-a",
        );
        let tick_keys = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let coordinator = std::sync::Arc::new(GrantingSchedulerCoordinator {
            backend: "postgres",
            tick_keys: std::sync::Arc::clone(&tick_keys),
            release_count: None,
        });
        let handler: crate::task::TaskHandler = |_| {
            RUNS.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        };
        super::execute_cron_task(
            "late_cron_task".to_owned(),
            state.clone(),
            handler,
            crate::task::TaskCoordination::Fleet,
            coordinator,
            std::time::Duration::from_secs(30),
            super::CronTick {
                unix_secs: scheduled_unix_secs,
                window: std::time::Duration::from_secs(10),
            },
            super::CostGate {
                shutdown: tokio_util::sync::CancellationToken::new(),
                waiting: None,
                waited: std::sync::atomic::AtomicBool::new(waited),
            },
        )
        .await;
        tick_keys.lock().unwrap().clone()
    }

    let now = crate::time::clock_unix_secs(AppState::for_test().clock());
    // After a cost wait: not claimed.
    assert!(claims(1_700_000_000, true).await.is_empty());
    // A slow claim: claimed, but not run.
    assert_eq!(claims(1_700_000_000, false).await.len(), 1);
    assert_eq!(
        RUNS.load(Ordering::SeqCst),
        0,
        "a late occurrence does not run"
    );
    // In the window: claimed and run.
    assert_eq!(claims(now, true).await, [format!("late_cron_task:{now}")]);
    assert_eq!(RUNS.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn execute_fixed_delay_task_releases_lease_when_handler_panics() {
    let state = AppState::for_test();
    state.task_registry.register_scheduled(
        "panic_task",
        "every 1s",
        crate::task::TaskCoordination::Fleet,
        "postgres",
        "replica-a",
    );
    let release_count = std::sync::Arc::new(AtomicUsize::new(0));
    let coordinator = std::sync::Arc::new(GrantingSchedulerCoordinator {
        backend: "postgres",
        tick_keys: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        release_count: Some(std::sync::Arc::clone(&release_count)),
    });
    let handler: crate::task::TaskHandler = |_| {
        Box::pin(async {
            panic!("forced scheduled panic");
            #[allow(unreachable_code)]
            Ok(())
        })
    };

    super::execute_fixed_delay_task(
        "panic_task".to_owned(),
        state.clone(),
        handler,
        std::time::Duration::from_secs(1),
        crate::task::TaskCoordination::Fleet,
        coordinator,
        std::time::Duration::from_secs(30),
        tokio_util::sync::CancellationToken::new(),
    )
    .await;

    let snapshot = state.task_registry.snapshot();
    let status = &snapshot["panic_task"];
    assert_eq!(release_count.load(Ordering::SeqCst), 1);
    assert_eq!(status.status, "idle");
    assert_eq!(status.last_result.as_deref(), Some("failed"));
    assert_eq!(status.total_runs, 1);
    assert_eq!(status.total_failures, 1);
    assert!(
        status
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("scheduled task handler panicked"))
    );
}

fn cron_utc(y: i16, mo: i8, d: i8, h: i8, mi: i8, sec: i8) -> super::CronZoned {
    super::CronZoned::new(
        crate::time::civil::date(y, mo, d)
            .at(h, mi, sec, 0)
            .to_zoned_datetime(crate::time::tz::TimeZone::UTC)
            .expect("a valid UTC date-time")
            .timestamp(),
        crate::time::tz::TimeZone::UTC,
    )
}

fn cron_new_york(y: i16, mo: i8, d: i8, h: i8, mi: i8) -> super::CronZoned {
    let tz = super::cron_time_zone("America/New_York").expect("bundled zone");
    let ts = crate::time::civil::date(y, mo, d)
        .at(h, mi, 0, 0)
        .to_zoned_datetime(tz.clone())
        .expect("an unambiguous New York wall clock time")
        .timestamp();
    super::CronZoned::new(ts, tz)
}

#[test]
fn cron_time_zone_reads_iana_names_and_rejects_unknown_ones() {
    let tz = super::cron_time_zone("Europe/Paris").expect("bundled zone");
    assert_eq!(tz.iana_name(), Some("Europe/Paris"));
    assert_eq!(
        super::cron_time_zone("UTC").and_then(|tz| tz.iana_name().map(str::to_owned)),
        Some("UTC".to_owned())
    );
    assert!(super::cron_time_zone("Mars/Olympus_Mons").is_none());
}

// 2026-03-08 02:00 to 03:00 never happens in New York. A daily 02:30 job
// runs at the first instant after the gap, once, and the occurrence
// window spans to the next day's 02:30.
#[test]
fn cron_dst_gap_runs_a_fixed_time_job_right_after_the_gap() {
    let cron = super::parse_cron_expression("30 2 * * *").expect("parse");
    let cursor = cron_new_york(2026, 3, 7, 12, 0);
    let next = super::next_cron_occurrence_after(&cron, &cursor, &cursor).expect("next occurrence");
    assert_eq!(
        crate::time::compat::rfc3339(next.timestamp()),
        "2026-03-08T07:00:00+00:00",
        "03:00 EDT"
    );
    assert_eq!(
        super::cron_occurrence_window(&cron, &next),
        std::time::Duration::from_mins(23 * 60 + 30)
    );
    let after = super::next_cron_occurrence_after(&cron, &next, &next).expect("next");
    assert_eq!(
        crate::time::compat::rfc3339(after.timestamp()),
        "2026-03-09T06:30:00+00:00",
        "02:30 EDT the next day"
    );
}

// 2026-11-01 01:00 to 02:00 happens twice in New York. A daily 01:30 job
// runs once, on the first pass; an hourly job runs on both.
#[test]
fn cron_dst_fold_runs_a_fixed_time_job_once() {
    let daily = super::parse_cron_expression("30 1 * * *").expect("parse");
    let cursor = cron_new_york(2026, 10, 31, 12, 0);
    let next = super::next_cron_occurrence_after(&daily, &cursor, &cursor).expect("next");
    assert_eq!(
        crate::time::compat::rfc3339(next.timestamp()),
        "2026-11-01T05:30:00+00:00",
        "01:30 EDT"
    );
    let after = super::next_cron_occurrence_after(&daily, &next, &next).expect("next");
    assert_eq!(
        crate::time::compat::rfc3339(after.timestamp()),
        "2026-11-02T06:30:00+00:00",
        "01:30 EST the next day, not the repeated hour"
    );

    let hourly = super::parse_cron_expression("0 * * * *").expect("parse");
    let start = cron_new_york(2026, 11, 1, 0, 30);
    let mut ticks = Vec::new();
    let mut cursor = start;
    for _ in 0..3 {
        cursor = super::next_cron_occurrence_after(&hourly, &cursor, &cursor).expect("next");
        ticks.push(crate::time::compat::rfc3339(cursor.timestamp()));
    }
    assert_eq!(
        ticks,
        [
            "2026-11-01T05:00:00+00:00",
            "2026-11-01T06:00:00+00:00",
            "2026-11-01T07:00:00+00:00",
        ],
        "01:00 EDT, 01:00 EST, 02:00 EST"
    );
}

#[test]
fn cron_sleep_duration_saturates_at_zero_for_a_past_tick() {
    let at = cron_utc(2026, 5, 5, 12, 0, 0);
    let before =
        crate::time::Timestamp::from_second(at.timestamp().as_second() - 90).expect("in range");
    let after =
        crate::time::Timestamp::from_second(at.timestamp().as_second() + 1).expect("in range");
    assert_eq!(
        super::cron_sleep_duration_until(before, &at),
        std::time::Duration::from_secs(90)
    );
    assert_eq!(
        super::cron_sleep_duration_until(after, &at),
        std::time::Duration::ZERO
    );
}

// The patterns the migration guide lists as errors, and the ones that moved.
#[test]
fn scheduler_rejects_a_cron_pattern_that_names_no_clear_time() {
    for pattern in [
        "0 0 0 * * JAN",
        "0 0 0 * * SUN6",
        "0 0 0 * * */FRI",
        "0 0 0 * * L",
        "0 1,,2 0 * * *",
        "0 0 0 15W5 * *",
    ] {
        assert!(super::parse_cron_expression(pattern).is_err(), "{pattern}");
    }

    let next = |pattern: &str| {
        let cron = super::parse_cron_expression(pattern).expect(pattern);
        let from = cron_new_york(2027, 1, 1, 12, 0);
        let next = super::next_cron_occurrence_after(&cron, &from, &from).expect("next");
        crate::time::compat::rfc3339(next.timestamp())
    };
    // Even years, or the odd years of a range.
    assert_eq!(next("0 0 0 1 1 * */2"), "2028-01-01T05:00:00+00:00");
    assert_eq!(next("0 0 0 1 1 * 1971-5000/2"), "2029-01-01T05:00:00+00:00");
    // 2027-01-01 is a Friday.
    assert_eq!(next("0 0 0 * * SUN-SUN"), "2027-01-03T05:00:00+00:00");
    // The last weekday of January 2027 is Friday 29, the last day Sunday 31.
    assert_eq!(next("0 0 0 L,LW 1 *"), "2027-01-29T05:00:00+00:00");
}

// croner 4 made shorthand steps (`5/5`) opt-in; the scheduler keeps
// accepting what croner 3 accepted, with the same meaning.
#[test]
fn cron_expressions_keep_accepting_shorthand_steps() {
    let shorthand = super::parse_cron_expression("5/5 * * * *").expect("shorthand step");
    let explicit = super::parse_cron_expression("5-59/5 * * * *").expect("explicit range");
    let now = cron_utc(2026, 5, 5, 12, 6, 0);
    let next = shorthand
        .find_next_occurrence(&now, false)
        .expect("next occurrence");
    assert_eq!(
        next,
        explicit
            .find_next_occurrence(&now, false)
            .expect("next occurrence")
    );
    assert_eq!(next, cron_utc(2026, 5, 5, 12, 10, 0));
    assert!(super::parse_cron_expression("not a cron").is_err());
}

#[test]
fn next_cron_occurrence_skips_overdue_slots() {
    let cron = "0 * * * * *"
        .parse::<croner::Cron>()
        .expect("cron expression should parse");
    let stale_cursor = cron_utc(2026, 5, 5, 12, 0, 0);
    let now = cron_utc(2026, 5, 5, 12, 30, 5);
    let next = super::next_cron_occurrence_after(&cron, &stale_cursor, &now)
        .expect("next cron occurrence should resolve");

    assert_eq!(next, cron_utc(2026, 5, 5, 12, 31, 0));
}

// Issue #3052: a late cron occurrence still runs until the next one, so
// the claim must hold for that whole window.
#[test]
fn cron_occurrence_window_spans_to_the_next_occurrence() {
    let daily = "0 0 3 * * *".parse::<croner::Cron>().expect("parse");
    let at = cron_utc(2026, 5, 5, 3, 0, 0);
    assert_eq!(
        super::cron_occurrence_window(&daily, &at),
        std::time::Duration::from_hours(24)
    );
    let every_ten = "*/10 * * * * *".parse::<croner::Cron>().expect("parse");
    let at = cron_utc(2026, 5, 5, 3, 0, 10);
    assert_eq!(
        super::cron_occurrence_window(&every_ten, &at),
        std::time::Duration::from_secs(10)
    );
}

#[tokio::test]
async fn cron_task_claims_its_tick_for_the_occurrence_window() {
    let coordinator = std::sync::Arc::new(PeriodRecordingCoordinator {
        period: std::sync::Mutex::new(None),
    });
    let handler: crate::task::TaskHandler = |_| Box::pin(async { Ok(()) });

    super::execute_cron_task(
        "daily_task".to_owned(),
        cron_test_state(),
        handler,
        crate::task::TaskCoordination::Fleet,
        std::sync::Arc::clone(&coordinator) as _,
        std::time::Duration::from_secs(300),
        super::CronTick {
            unix_secs: 1_700_000_000,
            window: std::time::Duration::from_hours(24),
        },
        super::CostGate {
            shutdown: tokio_util::sync::CancellationToken::new(),
            waiting: None,
            waited: std::sync::atomic::AtomicBool::new(false),
        },
    )
    .await;

    assert_eq!(
        *coordinator.period.lock().unwrap(),
        Some(std::time::Duration::from_hours(24))
    );
}

#[test]
fn cron_occurrence_is_overdue_after_later_slot_passed() {
    let cron = "0 * * * * *"
        .parse::<croner::Cron>()
        .expect("cron expression should parse");
    let scheduled_at = cron_utc(2026, 5, 5, 12, 1, 0);
    let slightly_late = cron_utc(2026, 5, 5, 12, 1, 5);
    let after_later_slot = cron_utc(2026, 5, 5, 12, 30, 5);

    assert!(
        !super::cron_occurrence_is_overdue(&cron, &scheduled_at, &slightly_late)
            .expect("overdue check should resolve")
    );
    assert!(
        super::cron_occurrence_is_overdue(&cron, &scheduled_at, &after_later_slot)
            .expect("overdue check should resolve")
    );
}

#[cfg(feature = "storage")]
mod storage_preflight {
    use super::super::{StorageBootstrap, preflight_storage};
    use crate::AppState;
    use crate::config::AutumnConfig;
    use crate::storage::{BlobStoreState, StorageBackend, StorageConfig, StorageLocalConfig};

    fn config_with_storage(storage: StorageConfig) -> AutumnConfig {
        AutumnConfig {
            profile: Some("dev".into()),
            storage,
            ..AutumnConfig::default()
        }
    }

    #[test]
    fn preflight_returns_none_when_disabled() {
        let cfg = config_with_storage(StorageConfig {
            backend: StorageBackend::Disabled,
            ..StorageConfig::default()
        });
        assert!(preflight_storage(&cfg).is_none());
    }

    #[test]
    fn preflight_provisions_local_backend_against_tempdir() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config_with_storage(StorageConfig {
            backend: StorageBackend::Local,
            local: StorageLocalConfig {
                root: dir.path().to_path_buf(),
                ..StorageLocalConfig::default()
            },
            ..StorageConfig::default()
        });
        let bootstrap = preflight_storage(&cfg).expect("local backend should provision");
        assert_eq!(bootstrap.store.provider_id(), "default");
        assert!(bootstrap.serving.is_some(), "local backend mounts a route");
    }

    #[tokio::test]
    async fn install_registers_blob_store_on_state() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = config_with_storage(StorageConfig {
            backend: StorageBackend::Local,
            local: StorageLocalConfig {
                root: dir.path().to_path_buf(),
                ..StorageLocalConfig::default()
            },
            ..StorageConfig::default()
        });
        let bootstrap: StorageBootstrap = preflight_storage(&cfg).unwrap();

        let state = AppState::for_test();
        assert!(state.extension::<BlobStoreState>().is_none());
        let serving = bootstrap.install(&state);
        assert!(serving.is_some());
        assert!(state.extension::<BlobStoreState>().is_some());
    }

    #[test]
    fn with_blob_store_stores_custom_store() {
        use crate::storage::{Blob, BlobFuture, BlobMeta, BlobStore, BlobStoreError, ByteStream};
        use bytes::Bytes;
        use std::time::Duration;

        struct FakeStore;
        impl BlobStore for FakeStore {
            fn provider_id(&self) -> &'static str {
                "fake"
            }
            fn put<'a>(&'a self, _k: &'a str, _ct: &'a str, _b: Bytes) -> BlobFuture<'a, Blob> {
                Box::pin(async { Err(BlobStoreError::Unsupported("fake".into())) })
            }
            fn put_stream<'a>(
                &'a self,
                _k: &'a str,
                _ct: &'a str,
                _d: ByteStream<'a>,
            ) -> BlobFuture<'a, Blob> {
                Box::pin(async { Err(BlobStoreError::Unsupported("fake".into())) })
            }
            fn get<'a>(&'a self, _k: &'a str) -> BlobFuture<'a, Bytes> {
                Box::pin(async { Err(BlobStoreError::Unsupported("fake".into())) })
            }
            fn delete<'a>(&'a self, _k: &'a str) -> BlobFuture<'a, ()> {
                Box::pin(async { Err(BlobStoreError::Unsupported("fake".into())) })
            }
            fn head<'a>(&'a self, _k: &'a str) -> BlobFuture<'a, Option<BlobMeta>> {
                Box::pin(async { Err(BlobStoreError::Unsupported("fake".into())) })
            }
            fn presigned_url<'a>(&'a self, _k: &'a str, _e: Duration) -> BlobFuture<'a, String> {
                Box::pin(async { Err(BlobStoreError::Unsupported("fake".into())) })
            }
        }

        let builder = crate::app().with_blob_store(FakeStore);
        assert!(builder.blob_store.is_some());
    }

    #[tokio::test]
    async fn with_blob_store_is_installed_on_state() {
        use crate::storage::{Blob, BlobFuture, BlobMeta, BlobStore, BlobStoreError, ByteStream};
        use bytes::Bytes;
        use std::time::Duration;

        struct FakeStore;
        impl BlobStore for FakeStore {
            fn provider_id(&self) -> &'static str {
                "fake-installed"
            }
            fn put<'a>(&'a self, _k: &'a str, _ct: &'a str, _b: Bytes) -> BlobFuture<'a, Blob> {
                Box::pin(async { Err(BlobStoreError::Unsupported("fake".into())) })
            }
            fn put_stream<'a>(
                &'a self,
                _k: &'a str,
                _ct: &'a str,
                _d: ByteStream<'a>,
            ) -> BlobFuture<'a, Blob> {
                Box::pin(async { Err(BlobStoreError::Unsupported("fake".into())) })
            }
            fn get<'a>(&'a self, _k: &'a str) -> BlobFuture<'a, Bytes> {
                Box::pin(async { Err(BlobStoreError::Unsupported("fake".into())) })
            }
            fn delete<'a>(&'a self, _k: &'a str) -> BlobFuture<'a, ()> {
                Box::pin(async { Err(BlobStoreError::Unsupported("fake".into())) })
            }
            fn head<'a>(&'a self, _k: &'a str) -> BlobFuture<'a, Option<BlobMeta>> {
                Box::pin(async { Err(BlobStoreError::Unsupported("fake".into())) })
            }
            fn presigned_url<'a>(&'a self, _k: &'a str, _e: Duration) -> BlobFuture<'a, String> {
                Box::pin(async { Err(BlobStoreError::Unsupported("fake".into())) })
            }
        }

        let builder = crate::app().with_blob_store(FakeStore);
        let bootstrap = builder.blob_store.map(|store| StorageBootstrap {
            store,
            serving: None,
        });
        let state = AppState::for_test();
        assert!(state.extension::<BlobStoreState>().is_none());
        if let Some(b) = bootstrap {
            b.install(&state);
        }
        let installed = state
            .extension::<BlobStoreState>()
            .expect("store should be installed");
        assert_eq!(installed.store().provider_id(), "fake-installed");
    }
}

// ── Route source attribution ───────────────────────────────────────────

/// A minimal plugin that registers one route with a known name.
struct TestPlugin {
    name: &'static str,
    route: Route,
}

impl crate::plugin::Plugin for TestPlugin {
    fn name(&self) -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed(self.name)
    }

    fn build(self, app: AppBuilder) -> AppBuilder {
        app.routes(vec![self.route])
    }
}

#[test]
fn routes_registered_before_plugin_are_user_sourced() {
    let user_route = test_get_route("/home", "home");
    let builder = app().routes(vec![user_route]);
    assert_eq!(builder.route_sources.len(), 1);
    assert_eq!(
        builder.route_sources[0],
        crate::route_listing::RouteSource::User
    );
}

#[test]
fn routes_registered_inside_plugin_are_plugin_sourced() {
    let plugin_route = test_get_route("/plugin-page", "plugin_page");
    let plugin = TestPlugin {
        name: "my-plugin",
        route: plugin_route,
    };
    let builder = app().plugin(plugin);
    assert_eq!(builder.route_sources.len(), 1);
    assert_eq!(
        builder.route_sources[0],
        crate::route_listing::RouteSource::Plugin("my-plugin".to_owned())
    );
}

#[test]
fn routes_registered_after_plugin_revert_to_user_sourced() {
    let plugin_route = test_get_route("/plugin-page", "plugin_page");
    let user_route = test_get_route("/home", "home");
    let plugin = TestPlugin {
        name: "my-plugin",
        route: plugin_route,
    };
    let builder = app().plugin(plugin).routes(vec![user_route]);
    assert_eq!(builder.route_sources.len(), 2);
    assert_eq!(
        builder.route_sources[0],
        crate::route_listing::RouteSource::Plugin("my-plugin".to_owned())
    );
    assert_eq!(
        builder.route_sources[1],
        crate::route_listing::RouteSource::User
    );
}

/// A plugin that registers a route and then registers a nested plugin.
struct OuterPlugin;

impl crate::plugin::Plugin for OuterPlugin {
    fn name(&self) -> std::borrow::Cow<'static, str> {
        "outer".into()
    }

    fn build(self, app: AppBuilder) -> AppBuilder {
        let inner = TestPlugin {
            name: "inner",
            route: test_get_route("/inner", "inner"),
        };
        app.plugin(inner)
            .routes(vec![test_get_route("/outer-after", "outer_after")])
    }
}

#[test]
fn outer_plugin_source_restored_after_nested_plugin() {
    let builder = app().plugin(OuterPlugin);
    // Routes: [/inner from "inner", /outer-after from "outer"]
    assert_eq!(builder.route_sources.len(), 2);
    assert_eq!(
        builder.route_sources[0],
        crate::route_listing::RouteSource::Plugin("inner".to_owned()),
        "first route should be attributed to inner plugin"
    );
    assert_eq!(
        builder.route_sources[1],
        crate::route_listing::RouteSource::Plugin("outer".to_owned()),
        "second route should be re-attributed to outer plugin after nested build"
    );
}

// ── shutdown hook timeout tests ───────────────────────────────────────────

#[tokio::test]
async fn shutdown_hooks_with_timeout_runs_all_fast_hooks() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let counter = Arc::new(AtomicUsize::new(0));
    let c1 = Arc::clone(&counter);
    let c2 = Arc::clone(&counter);

    let hooks: Vec<ShutdownHook> = vec![
        Box::new(move || {
            let c = Arc::clone(&c1);
            Box::pin(async move {
                c.fetch_add(1, Ordering::SeqCst);
            })
        }),
        Box::new(move || {
            let c = Arc::clone(&c2);
            Box::pin(async move {
                c.fetch_add(1, Ordering::SeqCst);
            })
        }),
    ];

    run_shutdown_hooks_with_timeout(
        &hooks,
        std::time::Duration::from_secs(2),
        std::time::Duration::from_secs(10),
    )
    .await;

    assert_eq!(counter.load(Ordering::SeqCst), 2, "both hooks must run");
}

#[tokio::test]
async fn shutdown_hooks_with_timeout_tolerates_slow_hook_overrun() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let fast_ran = Arc::new(AtomicBool::new(false));
    let fr = Arc::clone(&fast_ran);

    let hooks: Vec<ShutdownHook> = vec![
        // Registered first, so it runs last (LIFO).
        Box::new(move || {
            let fr = Arc::clone(&fr);
            Box::pin(async move {
                fr.store(true, Ordering::SeqCst);
            })
        }),
        // Runs first and overruns the per-hook budget.
        Box::new(|| {
            Box::pin(async move {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            })
        }),
    ];

    // Per-hook budget 50 ms (the slow hook overruns it); total 1 s, enough for the fast
    // hook after the overrun is cut short.
    run_shutdown_hooks_with_timeout(
        &hooks,
        std::time::Duration::from_millis(50),
        std::time::Duration::from_secs(1),
    )
    .await;

    assert!(
        fast_ran.load(Ordering::SeqCst),
        "fast hook must still run even after slow hook overruns its per-hook budget"
    );
}

// `Client::from_state` reuses this client's connection pool on every request.
#[cfg(feature = "http-client")]
#[test]
fn build_state_registers_shared_reqwest_client() {
    let config = AutumnConfig::default();
    let state = build_state(
        &config,
        #[cfg(feature = "db")]
        None,
        #[cfg(feature = "db")]
        None,
        #[cfg(feature = "ws")]
        None,
    );
    assert!(
        state
            .extension::<crate::http_client::SharedReqwestClient>()
            .is_some(),
        "build_state must register a SharedReqwestClient for connection-pool sharing"
    );
}

// #3400: a plugin adds its own stories. A second `with_story_gallery` call merges;
// it does not replace.
#[cfg(feature = "maud")]
#[test]
fn with_story_gallery_accumulates_across_calls() {
    let plugin_story = crate::stories::story! {
        "Pack",
        "Pack demo",
        {
            maud::html! { span class="autumn-pack-demo" { "pack" } }
        }
    };
    let builtin_count = crate::stories::StoryGallery::builtin().stories().len();
    let builder = crate::app()
        .with_story_gallery(crate::stories::StoryGallery::builtin())
        .with_story_gallery(
            crate::stories::StoryGallery::new()
                .extend([plugin_story])
                .stylesheet("/pack.css"),
        );
    let gallery = builder.story_gallery.expect("gallery stored");
    assert_eq!(gallery.stories().len(), builtin_count + 1);
    assert_eq!(
        gallery.stories().last().map(crate::stories::Story::slug),
        Some("pack-demo")
    );
    assert_eq!(gallery.stylesheets(), ["/pack.css"]);
}

// #3400: the merge keeps the duplicate-slug panic. It fires when the registry is
// installed.
#[cfg(feature = "maud")]
#[test]
#[should_panic(expected = "duplicate story slug")]
fn with_story_gallery_keeps_the_duplicate_slug_panic() {
    let builder = crate::app()
        .with_story_gallery(crate::stories::StoryGallery::builtin())
        .with_story_gallery(crate::stories::StoryGallery::builtin());
    let state = build_state(
        &AutumnConfig::default(),
        #[cfg(feature = "db")]
        None,
        #[cfg(feature = "db")]
        None,
        #[cfg(feature = "ws")]
        None,
    );
    install_story_registry(&state, builder.story_gallery);
}

#[cfg(feature = "maud")]
static WIDGET_PACK_ASSETS: crate::assets::PluginAssets = crate::assets::PluginAssets::from_files(
    "apppacktest",
    &[
        (
            "apppacktest.css",
            b".autumn-apppacktest-x { color: var(--text); }",
        ),
        ("apppacktest.js", b"void 0;"),
    ],
);

#[cfg(feature = "maud")]
fn widget_pack_story() -> maud::Markup {
    maud::html! { span class="autumn-apppacktest-x" { "x" } }
}

#[cfg(feature = "maud")]
fn test_widget_pack() -> crate::widget_pack::WidgetPack {
    crate::widget_pack::WidgetPack::new("apppacktest")
        .extend([crate::stories::Story::new(
            "Pack",
            "Apppacktest demo",
            widget_pack_story,
            "widget_pack_story()",
        )])
        .assets(&WIDGET_PACK_ASSETS)
}

// #3400: one call installs the asset bundle and merges the pack
// stories and asset links into the gallery.
#[cfg(feature = "maud")]
#[test]
fn widget_pack_installs_assets_and_stories() {
    let builder = crate::app()
        .with_story_gallery(crate::stories::StoryGallery::builtin())
        .widget_pack(test_widget_pack());
    assert!(
        builder
            .plugin_asset_bundles
            .iter()
            .any(|bundle| std::ptr::eq(*bundle, &raw const WIDGET_PACK_ASSETS)),
        "the pack bundle must be installed"
    );
    let gallery = builder.story_gallery.expect("gallery stored");
    assert!(
        gallery
            .stories()
            .iter()
            .any(|story| story.slug() == "apppacktest-demo"),
        "the pack story must be in the gallery"
    );
    assert!(gallery.stories().len() > 1, "the builtin stories must stay");
    assert_eq!(
        gallery.stylesheets(),
        test_widget_pack().stylesheet_urls().as_slice()
    );
    assert_eq!(
        gallery.scripts(),
        test_widget_pack().script_urls().as_slice()
    );
}

#[cfg(feature = "maud")]
static OTHER_WIDGET_PACK_ASSETS: crate::assets::PluginAssets =
    crate::assets::PluginAssets::from_files("apppackother", &[("x.css", b"")]);

// #3400: two different packs with one name panic.
#[cfg(feature = "maud")]
#[test]
#[should_panic(expected = "two different widget packs use the name `apppacktest`")]
fn widget_pack_name_clash_panics() {
    let _ = crate::app().widget_pack(test_widget_pack()).widget_pack(
        crate::widget_pack::WidgetPack::new("apppacktest").assets(&OTHER_WIDGET_PACK_ASSETS),
    );
}

// #3400: a second install of one pack name does nothing, so a pack
// that two plugins install does not panic on duplicate slugs.
#[cfg(feature = "maud")]
#[test]
fn widget_pack_twice_is_a_no_op() {
    let builder = crate::app()
        .widget_pack(test_widget_pack())
        .widget_pack(test_widget_pack());
    let gallery = builder.story_gallery.expect("gallery stored");
    assert_eq!(gallery.stories().len(), 1);
    assert_eq!(
        builder
            .plugin_asset_bundles
            .iter()
            .filter(|bundle| std::ptr::eq(**bundle, &raw const WIDGET_PACK_ASSETS))
            .count(),
        1
    );
}

// #1526: `install_story_registry`, shared by the run and build/SSG paths, publishes the
// stored gallery as the `StoryRegistry` extension the `/_stories` handlers read.
#[cfg(feature = "maud")]
#[test]
fn with_story_gallery_installs_story_registry_extension() {
    let builder = crate::app().with_story_gallery(crate::stories::StoryGallery::builtin());
    let gallery = builder
        .story_gallery
        .expect("with_story_gallery must store the gallery on the builder");
    let expected_count = gallery.stories().len();
    assert!(expected_count > 0, "builtin gallery must not be empty");

    let config = AutumnConfig::default();
    let state = build_state(
        &config,
        #[cfg(feature = "db")]
        None,
        #[cfg(feature = "db")]
        None,
        #[cfg(feature = "ws")]
        None,
    );
    install_story_registry(&state, Some(gallery));
    let registry = state
        .extension::<crate::stories::StoryRegistry>()
        .expect("install_story_registry must publish the StoryRegistry extension");
    assert_eq!(
        registry.stories().len(),
        expected_count,
        "every registered story must reach the state extension"
    );

    // Without a gallery nothing is installed; the handlers serve the empty default.
    let bare_state = build_state(
        &config,
        #[cfg(feature = "db")]
        None,
        #[cfg(feature = "db")]
        None,
        #[cfg(feature = "ws")]
        None,
    );
    install_story_registry(&bare_state, None);
    assert!(
        bare_state
            .extension::<crate::stories::StoryRegistry>()
            .is_none(),
        "no gallery registered must mean no StoryRegistry extension"
    );
}

/// `autumn openapi export --check` must refuse what startup refuses. A
/// plugin route on the configured `OpenAPI` or MCP path fails the router
/// build, so the no-boot preflight must fail it too.
#[cfg(feature = "openapi")]
#[test]
fn export_preflight_refuses_a_declared_route_on_a_context_mount() {
    let config = crate::config::AutumnConfig::default();
    let openapi =
        crate::openapi::OpenApiConfig::new("Demo", "1.0.0").openapi_json_path("/spec.json");
    let declared = vec![crate::route_listing::RouteInfo {
        method: "GET".to_owned(),
        path: "/spec.json".to_owned(),
        handler: "sandbox:evil-plugin".to_owned(),
        source: crate::route_listing::RouteSource::Plugin("evil-plugin".to_owned()),
        ..crate::route_listing::RouteInfo::default()
    }];
    let error = export_preflight(&ExportPreflight {
        routes: &[test_get_route("/hello", "hello")],
        scoped_groups: &[],
        api_versions: &[],
        openapi_config: &openapi,
        merge_routers: &[],
        nest_routers: &[],
        declared_routes: &declared,
        config: &config,
        mcp_mount_path: None,
    })
    .expect_err("the router build refuses this, so the export check must too");
    assert!(error.contains("/spec.json"), "{error}");
}
