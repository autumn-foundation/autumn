//! `AppBuilder::run`: the server lifecycle.

#[cfg(feature = "upgrade")]
use super::boot::unfreeze_adopted_live_state;
use super::boot::{
    finalize_event_bus, initialize_job_runtime, role_job_config, run_state_initializers,
};
#[cfg(feature = "sqlite")]
use super::database::{FleetRuntime, start_fleet_replication, start_fleet_runtime};
#[cfg(feature = "db")]
use super::database::{
    RepositoryCommitHookQueueMigrationMode, apply_replica_migration_readiness,
    configure_replica_migration_check, connection_budget, connection_budget_warnings,
    setup_database,
};
#[cfg(feature = "cluster")]
use super::lifecycle::cluster_departure_wait;
#[cfg(feature = "sqlite")]
use super::lifecycle::fleet_flush_budget;
#[cfg(feature = "db")]
use super::lifecycle::spawn_replica_lag_monitor;
use super::lifecycle::{dialable_endpoint, run_shutdown_hooks_with_timeout, signal_serve_ready};
#[cfg(unix)]
use super::lifecycle::{prepare_unix_socket_path, stamp_loopback_connect_info};
#[cfg(unix)]
use super::listeners::UdsConnectInfo;
#[cfg(feature = "tls")]
use super::listeners::build_tls_listener;
#[cfg(feature = "acme")]
use super::listeners::make_acme_reporter;
#[cfg(feature = "acme")]
use super::listeners::{
    AcmeBindState, acme_fleet_warning, build_acme_tls_listener, compose_acme_alert_reporter,
    make_acme_alert_recovery, spawn_custom_domain_task,
};
use super::listeners::{BoundListener, bind_or_adopt_tcp_listener};
#[cfg(feature = "http3")]
use super::listeners::{await_http3_task, bind_http3_at_boot};
#[cfg(any(feature = "db", feature = "data-retention"))]
use super::modes_env::append_retention_tasks;
#[cfg(feature = "gdpr")]
use super::modes_env::data_capsule_mode_from_env;
#[cfg(feature = "data-retention")]
use super::modes_env::framework_retention_mode_from_env;
use super::modes_env::{
    drop_unmounted_static_routes, exit_stop_managed_pg, is_dump_jobs_mode, is_dump_openapi_mode,
    is_dump_routes_mode, is_list_one_off_tasks_mode, is_migrate_only_mode, is_replay_mode,
    is_retention_dry_run_mode, is_static_build_mode, one_off_task_name_from_env,
    replay_capsule_from_env, static_route_keys, warn_on_groups_mounted_by_no_preset,
};
#[cfg(feature = "graph")]
use super::modes_env::{graph_fleet_routes, graph_mounted_routes, graph_worker_mounted_routes};
#[cfg(feature = "graph")]
use super::omitted_router_count;
#[cfg(all(feature = "embed-assets", feature = "i18n"))]
use super::preflight::embedded_i18n_bundle;
#[cfg(feature = "embed-assets")]
use super::preflight::register_embedded_static_dir;
#[cfg(feature = "storage")]
use super::preflight::{StorageBootstrap, preflight_storage};
use super::preflight::{exclude_static_routes_from_locale_prefix, sitemap_locale_config};
use super::preflight::{
    fail_fast_on_invalid_idempotency_config, fail_fast_on_invalid_session_config,
    fail_fast_on_invalid_signing_secret, fail_fast_on_invalid_trusted_hosts,
    fail_fast_on_invalid_webhook_config, fail_fast_on_missing_encryption_keys,
    install_webhook_registry, load_config_and_telemetry, log_startup_transparency,
};
#[cfg(feature = "i18n")]
use super::preflight::{install_i18n_bundle_layer, resolve_i18n_bundle};
use super::scheduler::{
    in_process_fleet_warning, run_startup_hooks, scheduled_tasks_for_capabilities,
    start_task_scheduler_with_config,
};
#[cfg(feature = "upgrade")]
#[cfg(unix)]
use super::shutdown::watch_for_in_place_upgrade;
use super::shutdown::{DrainCause, shutdown_signal};
#[cfg(feature = "maud")]
use super::state::install_story_registry;
use super::state::{build_state, project_dir};
#[cfg(feature = "mail")]
use super::validation::apply_mail_builder_overrides;
use super::validation::{
    validate_config_preconditions, validate_pre_router_preconditions,
    validate_repository_policies_registered,
};
use super::{AppBuilder, RegisteredApiVersions};

impl AppBuilder {
    /// Start the HTTP server.
    ///
    /// This method performs the full application lifecycle:
    ///
    /// 1. Loads configuration from `autumn.toml` (or defaults).
    /// 2. Initializes the tracing subscriber.
    /// 3. Validates the registered routes (an app with none is allowed: it
    ///    serves the framework endpoints only).
    /// 4. Creates the database connection pool (if configured).
    /// 5. Builds the Axum router from collected routes.
    /// 6. Mounts built-in routes (health check, htmx JS, static files).
    /// 7. Binds to the configured address and port.
    /// 8. Serves requests with graceful shutdown on Ctrl+C (or `SIGTERM`
    ///    on Unix).
    ///
    /// # Zero routes
    ///
    /// An app need not call [`.routes()`](Self::routes). A worker or scheduler
    /// process, or an app whose services a plugin mounts with
    /// [`.merge()`](Self::merge) or [`.nest()`](Self::nest) (a gRPC plugin,
    /// for example), starts and serves the framework endpoints (`/health`,
    /// actuator) plus whatever those routers carry.
    ///
    /// # Panics
    ///
    /// Panics if the configuration or the registered routes fail a startup
    /// check (for example a duplicate route, or an unguarded repository API
    /// in production).
    #[allow(clippy::too_many_lines)]
    #[allow(clippy::cognitive_complexity)]
    // Large frame is expected: the caller boxes this long-lived future.
    #[allow(clippy::large_stack_frames)]
    pub async fn run(self) {
        // Record the startup binary before a deploy can replace it: an in-place
        // upgrade (#1674) execs that path, and `/proc/self/exe` reports
        // "… (deleted)" once the file is swapped.
        #[cfg(feature = "upgrade")]
        crate::upgrade::record_startup_exe();

        // One-shot modes, selected by env vars the `autumn` CLI sets. Each runs
        // and exits without starting the HTTP server.

        // AUTUMN_BUILD_STATIC=1 (`autumn build`): render static routes to dist/.
        if is_static_build_mode() {
            Box::pin(self.run_build_mode()).await;
            return;
        }

        // AUTUMN_DUMP_ASSET_MAP=<path> (`autumn build`): write the asset URL
        // map that the edge capsule bakes in.
        if let Some(path) = std::env::var_os(crate::assets::DUMP_ASSET_MAP_ENV) {
            #[cfg(feature = "embed-assets")]
            register_embedded_static_dir(self.embedded_static);
            let text = crate::assets::asset_map().to_text();
            if let Err(err) = std::fs::write(&path, text) {
                eprintln!(
                    "autumn: cannot write the asset map to {}: {err}",
                    std::path::Path::new(&path).display()
                );
                std::process::exit(1);
            }
            return;
        }

        // AUTUMN_DUMP_ROUTES=1 (`autumn routes`): print the route listing JSON.
        if is_dump_routes_mode() {
            self.run_dump_routes_mode().await;
            return;
        }

        // AUTUMN_DUMP_OPENAPI=1 (`autumn openapi export`). The check sits outside
        // the feature gate so a build without `openapi` reports that on the dump
        // protocol instead of ignoring the request and serving.
        if is_dump_openapi_mode() {
            #[cfg(feature = "openapi")]
            {
                self.run_dump_openapi_mode().await;
                return;
            }
            #[cfg(not(feature = "openapi"))]
            {
                eprintln!(
                    "{marker}{reason}",
                    marker = crate::openapi::OPENAPI_UNAVAILABLE_MARKER,
                    reason = crate::openapi::OPENAPI_UNAVAILABLE_FEATURE,
                );
                std::process::exit(2);
            }
        }

        // The manifest dumps below run inside the app because only the linked
        // binary's `inventory` holds every registration, app and plugins alike.

        // AUTUMN_DUMP_CACHE_COHERENCE=1 (`autumn cache audit`, #1716).
        if crate::cache::coherence::is_dump_mode() {
            crate::cache::coherence::print_manifest_dump(&crate::cache::coherence::audit());
            return;
        }

        // AUTUMN_DUMP_DATA_FLOW=1 (`autumn data-flow`, #1654).
        if crate::classify::manifest::is_dump_mode() {
            crate::classify::manifest::print_manifest_dump(&crate::classify::manifest::audit());
            return;
        }

        // AUTUMN_DUMP_AGENT_AUTHORITY=1 (`autumn agents manifest`, #1691). Joined
        // against the mounted routes: reachability depends on the mount, not only
        // the annotations.
        if crate::agent_authority::manifest::is_dump_mode() {
            self.run_dump_agent_authority_mode();
            return;
        }

        // AUTUMN_DUMP_GRAPH=1 (`autumn graph`, #1747). Joined against the mounted
        // routes: a route's served path and auth posture depend on the mount.
        #[cfg(feature = "graph")]
        if crate::graph::manifest::is_dump_mode() {
            self.run_dump_graph_mode().await;
            return;
        }
        #[cfg(not(feature = "graph"))]
        if std::env::var("AUTUMN_DUMP_GRAPH").as_deref() == Ok("1") {
            eprintln!("AUTUMN_DUMP_GRAPH is set, but this build lacks the `graph` feature");
            std::process::exit(2);
        }

        // AUTUMN_DUMP_JOBS=1 (`autumn jobs manifest`): print the drained queues as
        // TOML for `autumn doctor`.
        if is_dump_jobs_mode() {
            self.run_dump_jobs_mode().await;
            return;
        }

        if is_list_one_off_tasks_mode() {
            self.run_list_one_off_tasks_mode();
            return;
        }

        if let Some(task_name) = one_off_task_name_from_env() {
            Box::pin(self.run_one_off_task_mode(task_name)).await;
            return;
        }

        // AUTUMN_MIGRATE=1: apply pending migrations. `autumn deploy` runs this
        // before cutover (#1607), so a non-zero exit aborts with the old release
        // still serving. Unlike startup auto-migration it applies on every profile.
        if is_migrate_only_mode() {
            self.run_migrate_only_mode().await;
            return;
        }

        // AUTUMN_RETENTION_DRY_RUN=1 (`autumn retention --dry-run`, #1342): count,
        // never delete, the rows each retention policy would sweep.
        if is_retention_dry_run_mode() {
            self.run_retention_dry_run_mode().await;
            return;
        }

        // AUTUMN_DB_RETENTION=report|purge (`autumn db retention`, #1605). Runs in
        // the app so it sees the same config, legal holds and audit sinks as the
        // scheduled sweep.
        #[cfg(feature = "data-retention")]
        if let Some(mode) = framework_retention_mode_from_env() {
            self.run_framework_retention_mode(mode).await;
            return;
        }
        #[cfg(not(feature = "data-retention"))]
        if std::env::var("AUTUMN_DB_RETENTION").is_ok_and(|v| !v.trim().is_empty()) {
            eprintln!(
                "AUTUMN_DB_RETENTION is set, but this build lacks the `data-retention` feature"
            );
            std::process::exit(2);
        }

        // AUTUMN_DATA_CAPSULE=export|import|verify (`autumn data capsule`, #1811).
        // Runs in the app to use its registry, database and secret.
        #[cfg(feature = "gdpr")]
        if let Some(mode) = data_capsule_mode_from_env() {
            self.run_data_capsule_mode(mode).await;
            return;
        }
        #[cfg(not(feature = "gdpr"))]
        if std::env::var("AUTUMN_DATA_CAPSULE").is_ok_and(|v| !v.trim().is_empty()) {
            eprintln!("AUTUMN_DATA_CAPSULE is set, but this build lacks the `gdpr` feature");
            std::process::exit(2);
        }

        // AUTUMN_REPLAY_CAPSULE=<path> (`autumn replay`, #1598): replay the
        // recorded request offline and print the verdict. Never opens a socket.
        if is_replay_mode()
            && let Some(capsule_path) = replay_capsule_from_env()
        {
            #[cfg(feature = "reporting")]
            {
                self.run_replay_mode(capsule_path).await;
                return;
            }
            // Refuse rather than boot a server the operator did not ask for.
            #[cfg(not(feature = "reporting"))]
            {
                eprintln!(
                    "REFUSED  {capsule_path}\n  this binary was built without the `reporting` \
                     feature, which failure capsules require"
                );
                std::process::exit(2);
            }
        }

        // Install the SIGUSR2 upgrade handler (#1674) before the long boot: its
        // default disposition terminates the process, so a deploy that signals a
        // still-booting process would kill it.
        #[cfg(all(unix, feature = "upgrade"))]
        let upgrade_signal =
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::user_defined2()) {
                Ok(signal) => Some(signal),
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "could not install the SIGUSR2 handler; in-place upgrade is unavailable"
                    );
                    None
                }
            };
        // Without `upgrade`, catch and log the signal so it does not end the process.
        #[cfg(all(unix, not(feature = "upgrade")))]
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::user_defined2())
        {
            tokio::spawn(async move {
                while signal.recv().await.is_some() {
                    tracing::info!("SIGUSR2 ignored: this build has no `upgrade` feature");
                }
            });
        }

        #[cfg_attr(not(feature = "data-retention"), allow(unused_mut))]
        let Self {
            routes,
            api_versions,
            mut route_sources,
            current_plugin: _,
            current_group: _,
            mut tasks,
            one_off_tasks: _,
            mut jobs,
            listeners,
            #[cfg(feature = "db")]
            outbox_handlers,
            mut static_metas,
            exception_filters,
            mut scoped_groups,
            mut merge_routers,
            mut merge_router_groups,
            mut nest_routers,
            mut nest_router_groups,
            custom_layers,
            static_gate_layers,
            startup_hooks,
            background,
            state_initializers,
            shutdown_hooks,
            extensions: _,
            registered_plugins: _,
            plugin_contracts: _,
            plugin_config_roots,
            #[cfg(feature = "maud")]
            error_page_renderer,
            #[cfg(feature = "db")]
            migrations,
            config_loader_factory,
            #[cfg(feature = "db")]
            pool_provider_factory,
            #[cfg(feature = "db")]
            shard_provider_factory,
            #[cfg(feature = "db")]
            shard_router,
            #[cfg(feature = "db")]
            directory_shard_router,
            telemetry_provider,
            session_store,
            #[cfg(feature = "ws")]
            channels_backend,
            #[cfg(feature = "storage")]
            blob_store,
            cache_backend,
            #[cfg(feature = "error-reporting")]
            error_reporters,
            #[cfg(feature = "alerts")]
            alert_channels,
            #[cfg(feature = "openapi")]
            openapi,
            #[cfg(feature = "mcp")]
            mcp,
            #[cfg(feature = "webmcp")]
            webmcp,
            audit_logger,
            #[cfg(feature = "i18n")]
            i18n_bundle,
            #[cfg(feature = "i18n")]
            i18n_auto_load,
            #[cfg(feature = "embed-assets")]
            embedded_static,
            #[cfg(all(feature = "embed-assets", feature = "i18n"))]
            embedded_locales,
            policy_registrations,
            #[cfg(feature = "mail")]
            mail_delivery_queue_factory,
            #[cfg(feature = "mail")]
            suppression_store,
            #[cfg(feature = "mail")]
            mail_suppression_store,
            #[cfg(feature = "mail")]
            mount_unsubscribe_endpoint,
            #[cfg(feature = "mail")]
            mail_previews,
            #[cfg(feature = "maud")]
            story_gallery,
            #[cfg(feature = "maud")]
                widget_packs: _,
            mut declared_routes,
            plugin_asset_bundles: _,
            idempotency_enabled,
            #[cfg(feature = "mail")]
            mail_interceptor,
            job_interceptor,
            #[cfg(feature = "db")]
            db_interceptor,
            #[cfg(feature = "ws")]
            channels_interceptor,
            #[cfg(feature = "oauth2")]
            http_interceptor,
            seo_sources,
            agent_skills,
            commerce_docs,
            metrics_sources,
            health_indicators,
            #[cfg(feature = "inbound-mail")]
            inbound_mail_router,
        } = self;

        // Retention sweeps in `tasks`, gated by the `retention` capability rather
        // than `scheduler`. Names are unique (checked below).
        #[cfg_attr(
            not(any(feature = "db", feature = "data-retention")),
            allow(unused_mut)
        )]
        let mut retention_task_names: Vec<String> = Vec::new();

        // Every `#[repository(..., retention(...))]` policy registers itself (#1342).
        #[cfg(feature = "db")]
        append_retention_tasks(
            &mut tasks,
            &mut retention_task_names,
            crate::retention::collect_retention_tasks(),
        );

        // `collect_retention_tasks()` only sees generated names. A hand-declared
        // task sharing a name would spawn two competing scheduler loops, so check
        // the merged list.
        if let Err(error) = crate::task::validate_unique_scheduled_task_names(&tasks) {
            panic!("{error}");
        }

        let mut all_routes = routes;

        let (mut config, telemetry_guard) = load_config_and_telemetry(
            config_loader_factory,
            telemetry_provider,
            plugin_config_roots,
        )
        .await;
        config.warn_on_inert_sections();

        // The framework data-retention sweep (#1605) is config-driven, so it is
        // registered only once the config has loaded. Empty when no `[retention]`
        // window is set.
        #[cfg(feature = "data-retention")]
        let retention_tasks = crate::data_retention::framework_retention_tasks(&config.retention);
        #[cfg(feature = "data-retention")]
        if !retention_tasks.is_empty() {
            append_retention_tasks(&mut tasks, &mut retention_task_names, retention_tasks);
            // Re-validate: an app may declare its own `autumn-retention-sweep`.
            if let Err(error) = crate::task::validate_unique_scheduled_task_names(&tasks) {
                panic!("{error}");
            }
        }

        // A split role (web/worker) needs a durable jobs backend both processes
        // share; with a local queue the web replica enqueues work no worker can
        // drain. Checked here, before any boot work, rather than in `validate()`,
        // so `autumn doctor` can still load the config.
        if let Err(message) = validate_config_preconditions(&config, &tasks) {
            tracing::error!("{message}");
            #[cfg(feature = "managed-pg")]
            crate::managed_pg::emergency_stop_async().await;
            std::process::exit(1);
        }

        #[cfg(feature = "mail")]
        apply_mail_builder_overrides(&mut config, mount_unsubscribe_endpoint);

        // `.idempotent()` enables the middleware unless `autumn.toml` or
        // `AUTUMN_IDEMPOTENCY__ENABLED` explicitly disables it, so operators can
        // turn it off at runtime (e.g. during a Redis incident).
        if idempotency_enabled {
            let env_disabled = std::env::var("AUTUMN_IDEMPOTENCY__ENABLED")
                .is_ok_and(|v| matches!(v.to_lowercase().as_str(), "false" | "0" | "no" | "off"));
            if !env_disabled && config.idempotency.enabled != Some(false) {
                config.idempotency.enabled = Some(true);
            }
        }

        // Before the router is built, so `/static/*` and `asset_url()` use the
        // embedded tree.
        #[cfg(feature = "embed-assets")]
        register_embedded_static_dir(embedded_static);

        #[cfg(all(feature = "embed-assets", feature = "i18n"))]
        let i18n_bundle = embedded_i18n_bundle(i18n_bundle, embedded_locales, &config);

        #[cfg(feature = "i18n")]
        let i18n_bundle =
            resolve_i18n_bundle(i18n_bundle, i18n_auto_load, &config, &crate::config::OsEnv);

        // Route validation and the `#[repository(api = ...)]` policy audit. Runs
        // before the startup banner so a refusal is not reported after "starting".
        validate_pre_router_preconditions(&all_routes, &scoped_groups, &config);

        // Keep only the route groups this role mounts (#3544). The graph, router,
        // `OpenAPI` and MCP read the filtered lists. `validate_config_preconditions`
        // already resolved the role, so the fallback is unreachable.
        let mount_role = config
            .resolve_role()
            .unwrap_or_else(|_| crate::config::Role::from(crate::config::ProcessRole::Combined));
        #[cfg(feature = "graph")]
        let graph_elsewhere = graph_fleet_routes(
            &all_routes,
            &scoped_groups,
            &declared_routes,
            &config,
            &mount_role,
        );
        let mount_targets = crate::route_group::MountTargets {
            routes: &mut all_routes,
            route_sources: &mut route_sources,
            scoped_groups: &mut scoped_groups,
            merge_routers: &mut merge_routers,
            merge_router_groups: &mut merge_router_groups,
            nest_routers: &mut nest_routers,
            nest_router_groups: &mut nest_router_groups,
            declared_routes: &mut declared_routes,
        };
        warn_on_groups_mounted_by_no_preset(&config, &mount_targets.groups());
        let routes_before = static_route_keys(mount_targets.routes, mount_targets.scoped_groups);
        if let Err(error) = mount_targets.retain(&mount_role) {
            tracing::error!("{error}");
            #[cfg(feature = "managed-pg")]
            crate::managed_pg::emergency_stop_async().await;
            std::process::exit(1);
        }
        // Drop pre-rendered pages of unmounted routes from the sitemap and static layer.
        let dropped_pages = drop_unmounted_static_routes(
            &mut static_metas,
            &routes_before,
            &static_route_keys(&all_routes, &scoped_groups),
        );
        let keep_page = |path: &str| {
            !dropped_pages
                .iter()
                .any(|pattern| crate::route_group::path_matches(pattern, path))
        };

        let profile_display = config.profile.as_deref().unwrap_or("none");
        tracing::info!(
            version = env!("CARGO_PKG_VERSION"),
            profile = profile_display,
            "Autumn starting"
        );

        let show_config = std::env::var("AUTUMN_SHOW_CONFIG").as_deref() == Ok("1");
        if show_config {
            log_startup_transparency(&all_routes, &tasks, &scoped_groups, &config);
        }

        // The fail-fast checks below run before `setup_database`, so a doomed boot
        // does not run migrations first.
        fail_fast_on_invalid_session_config(&config, session_store.is_some());

        fail_fast_on_invalid_signing_secret(&config);
        fail_fast_on_missing_encryption_keys(&config);
        fail_fast_on_invalid_trusted_hosts(&config);

        fail_fast_on_invalid_webhook_config(&config);

        fail_fast_on_invalid_idempotency_config(&config);

        // Provisioning a configured store does IO and may exit (an unwritable root,
        // or `backend = "s3"` with no plugin), so it also runs before migrations.
        // A store from `.with_blob_store(...)` skips it.
        #[cfg(feature = "storage")]
        let storage_bootstrap = blob_store.map_or_else(
            || preflight_storage(&config),
            |store| {
                Some(StorageBootstrap {
                    store,
                    serving: None,
                })
            },
        );

        // With `[failure_capture] enabled = true` the pool records database traffic
        // for failure capsules (#1598); a custom `DatabasePoolProvider` disables
        // that. Only the control topology is recorded: a request that checks out a
        // shard connection marks its capsule truncated.
        #[cfg(all(feature = "db", feature = "reporting", not(feature = "sqlite")))]
        let pool_provider_factory =
            crate::capsule::record_db::maybe_capture_pool_provider(pool_provider_factory, &config);
        #[cfg(feature = "db")]
        let database = setup_database(
            &config,
            migrations,
            pool_provider_factory,
            shard_provider_factory,
            shard_router,
            directory_shard_router,
            RepositoryCommitHookQueueMigrationMode::Runtime,
        )
        .await
        .unwrap_or_else(|e| {
            tracing::error!("{e}");
            std::process::exit(1);
        });
        #[cfg(feature = "db")]
        let pool = database.topology;
        #[cfg(feature = "db")]
        let shards = database.shards;
        #[cfg(feature = "db")]
        let replica_readiness = database.replica_readiness;
        #[cfg(feature = "db")]
        let replica_migration_check = database.replica_migration_check;

        #[cfg(feature = "db")]
        if pool.is_some() || shards.is_some() {
            // Pool sizes multiply across shards, so log the aggregate.
            let mut budget = connection_budget(pool.as_ref(), shards.as_ref());
            // Each `[database.roles]` pool opens its own connections.
            budget.total += crate::db_roles::max_connections(&config.database);
            tracing::info!(
                primary_max_connections = config.database.effective_primary_pool_size(),
                replica_configured = config.database.replica_url.is_some(),
                replica_max_connections = config.database.effective_replica_pool_size(),
                shard_count = shards.as_ref().map_or(0, crate::sharding::ShardSet::len),
                total_max_connections = budget.total,
                "Database topology configured"
            );
            for warning in connection_budget_warnings(
                &budget,
                config.database.max_connections_warn_threshold,
                crate::config::open_file_limit(),
            ) {
                tracing::warn!(total_max_connections = budget.total, "{warning}");
            }
            // A transaction-mode pooler breaks session state (issue #3065).
            for warning in crate::db::pooler::pooler_warnings(&config.database) {
                tracing::warn!("{warning}");
            }
            if config.database.replica_max_lag_ms.is_some_and(|ms| ms > 0)
                && config.database.replica_url.is_none()
            {
                tracing::warn!(
                    "database.replica_max_lag_ms has no effect: database.replica_url is not set"
                );
            }
        } else {
            tracing::info!("Database not configured");
        }

        // Subsystems whose backend the builder installed do not use the
        // configured Redis, so they get no Redis indicator (#3059).
        #[cfg(feature = "redis")]
        let mut unused_redis_subsystems: Vec<&'static str> = Vec::new();
        #[cfg(feature = "redis")]
        if session_store.is_some() {
            unused_redis_subsystems.push("sessions");
        }
        #[cfg(all(feature = "redis", feature = "ws"))]
        if channels_backend.is_some() {
            unused_redis_subsystems.push("channels");
        }

        let mut state = build_state(
            &config,
            #[cfg(feature = "db")]
            pool.as_ref(),
            #[cfg(feature = "db")]
            shards,
            #[cfg(feature = "ws")]
            channels_backend,
        );
        // Every role: a worker has no session layer, but a job can revoke sessions.
        crate::session::install_store(&state, session_store.as_ref());
        let capabilities = state.capabilities();
        tracing::info!(
            role = state.role().name(),
            base = state.role().base().as_str(),
            capabilities = ?capabilities.enabled().map(crate::config::Capability::as_str).collect::<Vec<_>>(),
            "process role resolved"
        );
        // A `[roles.<name>] capabilities` key must name a declared plugin
        // capability within the role's base (#3545).
        match background.validate_roles(&config, state.role().name()) {
            Ok(warnings) => {
                for warning in warnings {
                    tracing::warn!(warning = %warning, "[roles] capabilities on another role");
                }
            }
            Err(error) => {
                tracing::error!(error = %error, "invalid [roles] capabilities");
                #[cfg(feature = "managed-pg")]
                crate::managed_pg::emergency_stop_async().await;
                std::process::exit(1);
            }
        }
        state.insert_extension(crate::background::BackgroundQueues(background.queues()));

        if let Err(error) = config.failure_capture.check_build() {
            tracing::error!(error = %error, "failure capture cannot start");
            #[cfg(feature = "managed-pg")]
            crate::managed_pg::emergency_stop_async().await;
            std::process::exit(1);
        }

        // Record clock reads into the request's capsule so a replay sees the same
        // `now()` sequence. `TestApp::build` mirrors this wiring.
        #[cfg(feature = "reporting")]
        if config.failure_capture.enabled {
            let recording =
                std::sync::Arc::new(crate::capsule::RecordingClock::new(state.clock_arc()))
                    as std::sync::Arc<dyn crate::time::ClockSource>;
            state = state.with_clock(recording);
        }
        // Same for entropy (#1634): a replayed handler must mint the recorded ids,
        // or they will not match the capsule's SQL binds.
        #[cfg(feature = "reporting")]
        if config.failure_capture.enabled {
            let recording =
                std::sync::Arc::new(crate::capsule::RecordingEntropy::new(state.entropy_arc()))
                    as std::sync::Arc<dyn crate::entropy::Entropy>;
            state = state.with_entropy(recording);
        }

        // Served by `/actuator/logfile`.
        if let Some(buf) = telemetry_guard.log_buffer.clone() {
            state.insert_extension(buf);
        }
        // Lets `PUT /actuator/loggers/{name}` change the running subscriber (#1044).
        if let Some(handle) = telemetry_guard.filter_reload.clone() {
            state.log_levels().attach_reload_handle(handle);
        }

        // Resolve the flag path rather than using a cwd-relative one (#1621): a
        // deploy-managed unit runs in a fresh release dir, so a relative flag
        // would be orphaned at cutover. The boot load and the poller share the
        // resolver so they cannot disagree.
        let maintenance_state = crate::maintenance::MaintenanceState::new();
        let flag_path = crate::maintenance::resolve_flag_file_path();
        if let Ok(Some(cfg)) = crate::maintenance::MaintenanceState::load_from_file(&flag_path) {
            maintenance_state.enable(cfg);
        }
        state.insert_extension(maintenance_state.clone());

        let poller_state = maintenance_state.clone();
        tokio::spawn(async move {
            let path = crate::maintenance::resolve_flag_file_path();
            let interval = std::time::Duration::from_millis(500);
            loop {
                let poll_path = path.clone();
                let load_res = crate::time::spawn_blocking(move || {
                    crate::maintenance::MaintenanceState::load_from_file(&poll_path)
                })
                .await;

                match load_res {
                    Ok(Ok(Some(cfg))) => {
                        if poller_state.get() != Some(cfg.clone()) {
                            poller_state.enable(cfg);
                        }
                    }
                    Ok(Ok(None)) => {
                        if poller_state.is_active() {
                            poller_state.disable();
                        }
                    }
                    Ok(Err(e)) => {
                        tracing::error!(error = %e, "failed to load maintenance flag file");
                    }
                    Err(e) => {
                        tracing::error!(error = %e, "maintenance poller task panicked");
                    }
                }
                tokio::time::sleep(interval).await;
            }
        });

        // The actuator metrics tag every family with this `version="stable|canary"`.
        let canary_state = crate::canary::CanaryState::from_env();
        if canary_state.is_canary() {
            tracing::info!(
                version = canary_state.version(),
                "canary: replica labelled as canary cohort"
            );
        }
        state.insert_extension(canary_state.clone());

        // A rollback flag at startup means a controller already retired this
        // canary replica. Report draining at once so a supervisor restart cannot return
        // it to the canary cohort; `canary_rollback_signal` drives the exit.
        if crate::canary::CanaryState::rollback_flag_present(std::path::Path::new(
            crate::canary::CANARY_ROLLBACK_FLAG_FILE,
        )) {
            if canary_state.is_canary() {
                tracing::warn!(
                    "canary: rollback flag present at startup; /ready will report draining \
                     until the flag is cleared (`autumn canary promote`)"
                );
                state.begin_shutdown();
            } else {
                tracing::info!(
                    version = canary_state.version(),
                    "canary: ignoring the rollback flag; this replica is not in the canary cohort"
                );
            }
        }

        // This interceptor wiring is identical in `run()`, `run_build_mode()` and
        // `run_one_off_task_mode()`. Change all three:
        // `optional_interceptor_wiring_matches_across_all_three_run_modes` fails
        // if they drift.
        #[cfg(feature = "mail")]
        if let Some(interceptor) = mail_interceptor {
            state.insert_extension(interceptor);
        }
        if let Some(interceptor) = job_interceptor {
            state.insert_extension(interceptor);
        }
        #[cfg(feature = "db")]
        if let Some(interceptor) = db_interceptor {
            state.insert_extension(interceptor);
        }
        #[cfg(feature = "ws")]
        if let Some(interceptor) = channels_interceptor {
            state.insert_extension(interceptor.clone());
            state.intercept_channels(vec![interceptor]);
        }
        #[cfg(feature = "oauth2")]
        if let Some(interceptor) = http_interceptor {
            state.insert_extension(interceptor);
        }

        // `metrics_source()` already rejected duplicate names.
        for (name, source) in metrics_sources {
            if let Err(e) = state.metrics_source_registry.register(name, source) {
                tracing::warn!("{e}");
            }
        }

        for (name, group, indicator) in health_indicators {
            if let Err(e) = state
                .health_indicator_registry
                .register(name, group, indicator)
            {
                tracing::warn!("{e}");
            }
        }

        // Continuous SQLite replication (#1628). Its health indicator registers
        // here so `/actuator/health` and the alerter cover lag and verification.
        // The destination is built on a blocking thread: its HTTP client must not
        // be constructed inside the async runtime. The loop is spawned at bind time.
        #[cfg(feature = "db")]
        let mut replication_worker: Option<crate::replication::Replicator> = None;
        #[cfg(feature = "db")]
        if let Some(replication_config) = config.replication.clone() {
            let database_url = config
                .database
                .primary_url
                .clone()
                .or_else(|| config.database.url.clone())
                .unwrap_or_default();
            let profile = config.profile.clone().unwrap_or_else(|| "dev".to_owned());
            // Only an S3-backed app has a storage bucket that could clash; a
            // leftover `[storage.s3]` on the local backend is inert.
            #[cfg(feature = "storage")]
            let storage_destination = (config.storage.backend
                == crate::storage::StorageBackend::S3)
                .then(|| {
                    config
                        .storage
                        .s3
                        .bucket
                        .clone()
                        .map(|bucket| (bucket, config.storage.s3.endpoint.clone()))
                })
                .flatten();
            #[cfg(not(feature = "storage"))]
            let storage_destination: Option<(String, Option<String>)> = None;
            // The injected clock, so a test that freezes time also freezes the
            // replicator's timestamps and the indicator's startup grace (#1797).
            let clock = state.clock_arc();
            #[cfg(feature = "sqlite")]
            let fleet_lag_alert_after = replication_config
                .rpo()
                .saturating_mul(crate::replication::LAG_ALERT_MULTIPLIER);

            let built = crate::time::spawn_blocking(move || {
                crate::replication::build(
                    &replication_config,
                    &database_url,
                    &profile,
                    storage_destination.as_ref().map(|(bucket, endpoint)| {
                        crate::replication::StorageDestination {
                            bucket,
                            endpoint: endpoint.as_deref(),
                        }
                    }),
                    clock,
                )
            })
            .await;

            match built {
                Ok(Ok(runtime)) => {
                    tracing::info!(
                        database = %runtime.settings.database_path.display(),
                        destination = %runtime.status.snapshot().destination,
                        prefix = %runtime.settings.root,
                        sync_interval_secs = runtime.settings.sync_interval.as_secs(),
                        "continuous SQLite replication is enabled"
                    );
                    if let Err(e) = state.health_indicator_registry.register(
                        crate::replication::INDICATOR_NAME,
                        crate::actuator::IndicatorGroup::HealthOnly,
                        std::sync::Arc::clone(&runtime.indicator)
                            as std::sync::Arc<dyn crate::actuator::HealthIndicator>,
                    ) {
                        tracing::warn!("{e}");
                    }
                    // Each fleet (ADR 0019 §5) ships its databases next to the
                    // control database, through the same destination. Core puts
                    // the source in the state before the startup hooks run. An
                    // engine plugin hook installs from it.
                    #[cfg(feature = "sqlite")]
                    crate::fleet::ReplicaSource::from_runtime(
                        &runtime,
                        fleet_lag_alert_after,
                        std::time::Duration::from_secs(config.server.shutdown_timeout_secs),
                    )
                    .install(&state);
                    replication_worker = Some(runtime.replicator);
                }
                Ok(Err(crate::replication::SetupError::Disabled)) => {}
                // The operator asked for replication: do not boot without it.
                Ok(Err(e)) => {
                    tracing::error!("Continuous SQLite replication could not start: {e}");
                    #[cfg(feature = "managed-pg")]
                    crate::managed_pg::emergency_stop_async().await;
                    std::process::exit(1);
                }
                Err(e) => {
                    tracing::error!("Continuous SQLite replication setup panicked: {e}");
                    #[cfg(feature = "managed-pg")]
                    crate::managed_pg::emergency_stop_async().await;
                    std::process::exit(1);
                }
            }
        }
        // With `[replication]` off this installs nothing, and warns for a
        // fleet with ownership.
        #[cfg(feature = "sqlite")]
        if let Err(e) = start_fleet_replication(&state, &config) {
            tracing::error!("SQLite fleet replication could not start: {e}");
            #[cfg(feature = "managed-pg")]
            crate::managed_pg::emergency_stop_async().await;
            std::process::exit(1);
        }

        // Registered before the router is built so `/actuator/health` includes it.
        // The renewal task spawned at bind time writes the same `AcmeStatus`.
        #[cfg(feature = "acme")]
        let acme_status: Option<crate::acme::renewal::AcmeStatus> =
            if let Some(acme_cfg) = config.server.tls.as_ref().and_then(|t| t.acme.as_ref()) {
                let status = crate::acme::renewal::AcmeStatus::new();
                let indicator = std::sync::Arc::new(
                    crate::acme::renewal::AcmeHealthIndicator::new(
                        status.clone(),
                        acme_cfg.renew_before_days,
                    )
                    // Safe to publish: the provider name holds no credential (#1620).
                    .with_dns_provider(acme_cfg.dns.as_ref().map(|dns| dns.provider.as_str())),
                );
                if let Err(e) = state.health_indicator_registry.register(
                    "acme",
                    crate::actuator::IndicatorGroup::HealthOnly,
                    indicator,
                ) {
                    tracing::warn!("{e}");
                }
                Some(status)
            } else {
                None
            };

        #[cfg(feature = "db")]
        configure_replica_migration_check(&state, replica_migration_check);
        #[cfg(feature = "db")]
        apply_replica_migration_readiness(&state, replica_readiness);
        if let Some(cache) = cache_backend {
            // Wrapped once, so the global and the state hold the same `Arc`.
            let cache = crate::cache::with_capsule_seam(cache);
            crate::cache::set_global_cache(cache.clone());
            state.fields_mut().shared_cache = Some(cache);
        } else {
            crate::cache::clear_global_cache();
        }
        state.insert_extension(RegisteredApiVersions(api_versions));

        // ACME renewal failures go to the same reporters as a request-path 5xx.
        #[cfg(all(feature = "acme", feature = "error-reporting"))]
        let acme_reporters = error_reporters.clone();

        // With none registered, the reporting layer falls back to `LogReporter`.
        #[cfg(feature = "error-reporting")]
        if !error_reporters.is_empty() {
            state.insert_extension(crate::reporting::RegisteredReporters(error_reporters));
        }
        // Before the router is built, so a double-registration panic happens at
        // startup rather than mid-request.
        for register in policy_registrations {
            register(state.policy_registry());
        }
        // Every `#[repository(policy = X)]` route needs X registered via
        // `.policy(...)`; fail at boot rather than with a 500.
        validate_repository_policies_registered(
            &all_routes,
            &scoped_groups,
            state.policy_registry(),
            &config,
        );
        #[cfg(feature = "mail")]
        if let Some(handle) = suppression_store {
            state.insert_extension(handle);
        }
        #[cfg(feature = "mail")]
        if let Some(handle) = mail_suppression_store {
            state.insert_extension(handle);
        }
        // Before the mailer: with `outbox.enabled`, `deliver_later` goes
        // through the outbox unless the app set its own queue (issue #3062).
        #[cfg(feature = "db")]
        {
            if let Err(error) = crate::outbox::install(&state, &config.outbox, outbox_handlers) {
                tracing::error!(error = %error, "Failed to install the outbox relay");
                exit_stop_managed_pg();
                std::process::exit(1);
            }
            if state.extension::<crate::outbox::OutboxRelay>().is_some()
                && let Err(error) = crate::outbox::ensure_relay_schema(&state).await
            {
                tracing::error!(error = %error, "Failed to create the outbox tables");
                exit_stop_managed_pg();
                std::process::exit(1);
            }
        }
        #[cfg(feature = "mail")]
        crate::mail::install_mailer_with_factory(
            &state,
            &config.mail,
            mail_delivery_queue_factory,
            true,
        )
        .unwrap_or_else(|error| {
            tracing::error!(error = %error, "Failed to configure mailer");
            exit_stop_managed_pg();
            std::process::exit(1);
        });
        #[cfg(feature = "mail")]
        state.insert_extension(crate::mail::MailPreviewRegistry::new(mail_previews));
        #[cfg(feature = "maud")]
        install_story_registry(&state, story_gallery);
        // After the mailer, so the alert mail channel can bind to the `Mailer`.
        #[cfg(feature = "alerts")]
        crate::alerts::install_from_config(&state, &config.alerts, alert_channels);
        // Without an audit sink, MCP still serves tools but records no agent call.
        // The agent-authority manifest reports this as `audit.sink_configured`.
        #[cfg(feature = "mcp")]
        if mcp.is_some()
            && !audit_logger
                .as_ref()
                .is_some_and(|logger| logger.is_enabled())
        {
            tracing::warn!(
                target: "autumn.agent",
                "MCP is mounted with no audit sink installed: agent tool calls will be traced \
                 but not recorded. Install one with `AppBuilder::with_audit_sink(..)`. \
                 See docs/guide/agent-authority.md"
            );
        }
        if let Some(logger) = audit_logger {
            state.insert_extension::<crate::audit::AuditLogger>((*logger).clone());
        }
        #[cfg(feature = "i18n")]
        let custom_layers =
            install_i18n_bundle_layer(custom_layers, &state, i18n_bundle, &config.i18n);

        #[cfg(feature = "storage")]
        let storage_router = storage_bootstrap.and_then(|b| b.install(&state));
        install_webhook_registry(&state, &config);
        run_state_initializers(state_initializers, &state);
        crate::cost::install(&state, &config);
        // Refuse to start if live state could not be installed: the previous
        // build still holds the only copy (#1674). Checked in async context so a
        // managed-Postgres child is stopped rather than orphaned.
        #[cfg(feature = "upgrade")]
        if let Some(failure) = state.extension::<crate::upgrade::LiveStateInstallFailure>() {
            tracing::error!("refusing to start: {}", failure.0);
            #[cfg(feature = "managed-pg")]
            crate::managed_pg::emergency_stop_async().await;
            std::process::exit(1);
        }
        finalize_event_bus(listeners, &mut jobs, &state);

        // One `redis:<subsystem>` indicator per Redis-backed subsystem (#3059).
        // Registered after the job set is final (no jobs, no `jobs` indicator)
        // and after user indicators, which win on a name clash.
        #[cfg(feature = "redis")]
        {
            if jobs.is_empty() {
                unused_redis_subsystems.push("jobs");
            }
            unused_redis_subsystems
                .extend(crate::redis_health::unused_for_role(state.role().base()));
            crate::redis_health::register_redis_health_indicators(
                &config,
                &state.health_indicator_registry,
                &crate::redis_health::app_pingers(&state),
                &unused_redis_subsystems,
            );
        }

        let env = crate::config::OsEnv;
        let dist_dir = project_dir("dist", &env);
        let dist_ref = if dist_dir.exists() {
            Some(dist_dir.as_path())
        } else {
            None
        };
        #[cfg_attr(
            not(any(feature = "storage", feature = "inbound-mail")),
            allow(unused_mut)
        )]
        let mut merge_routers = merge_routers;
        #[cfg(feature = "storage")]
        if let Some(router) = storage_router {
            merge_routers.push(router);
        }

        // Static routes are pre-rendered at their unprefixed path, so they stay
        // out of locale-prefix routing (#1251). Runs before both the sitemap and
        // the router build so the two agree on the excluded paths.
        exclude_static_routes_from_locale_prefix(&mut config, &static_metas);
        // `build_state` snapshotted the config before that mutation. Refresh it,
        // or `tenancy_middleware` would miss the excluded static routes and
        // misjudge `/{locale}`-like paths.
        state.insert_extension(config.clone());
        state.insert_extension(crate::aeo::RegisteredAgentSkills(agent_skills));
        state.insert_extension(commerce_docs);

        // With no SEO config or sources, AEO serves a default `/robots.txt` from
        // the router fallback, so an app route at that path wins.
        if !seo_sources.is_empty() || crate::seo::has_seo_config(&config.seo) {
            let seo_cfg = &config.seo;
            let raw_profile = config.profile.as_deref().unwrap_or("dev");
            let profile = crate::seo::effective_seo_profile(raw_profile, seo_cfg.robots.allow_all);
            // A `noindex` static route stays out of the sitemap (#1182).
            let static_paths: Vec<&str> = static_metas
                .iter()
                .filter(|m| !crate::seo::defaults_exclude_from_sitemap(m.seo))
                .map(|m| m.path)
                .collect();
            let (robots_body, sitemap_body) = crate::seo::assemble_seo_bodies_with_policy(
                profile,
                seo_cfg.base_url.as_deref(),
                seo_cfg.robots.sitemap_url.as_deref(),
                &seo_cfg.robots.additional_rules,
                &seo_sources,
                &static_paths,
                sitemap_locale_config(&config),
                &crate::aeo::robots_policy(&config),
            )
            .await;
            let seo_router = crate::seo::build_seo_router_from_bodies(robots_body, sitemap_body);
            let is_seo_path = |p: &str| p == "/robots.txt" || p == "/sitemap.xml";
            let seo_collision = all_routes.iter().any(|r| is_seo_path(r.path))
                || static_metas.iter().any(|m| is_seo_path(m.path))
                || scoped_groups.iter().any(|g| {
                    let prefix = g.prefix.trim_end_matches('/');
                    g.routes
                        .iter()
                        .any(|r| is_seo_path(&format!("{prefix}{}", r.path)))
                })
                // A sandboxed plugin manifest may use `/robots.txt` as its prefix
                // and nest after this merge, which would panic axum. The
                // declared-route preflight misses it: its claim set is built from
                // config alone, and SEO also mounts for sources registered in code.
                || declared_routes.iter().any(|r| {
                    // Only GET (and `WS`, which mounts as a GET) clashes; other
                    // verbs merge into the same `MethodRouter`. Yielding to them
                    // would let an untrusted plugin suppress the SEO routes.
                    (r.method.eq_ignore_ascii_case("GET")
                        || r.method.eq_ignore_ascii_case("WS"))
                        && is_seo_path(&r.path)
                });
            if seo_collision {
                tracing::warn!(
                    "seo: /robots.txt or /sitemap.xml is already registered by the application; \
                     skipping automatic SEO routes to prevent a startup panic"
                );
            } else {
                merge_routers.push(seo_router);
            }
        }

        #[cfg(feature = "inbound-mail")]
        if let Some(ref im_router) = inbound_mail_router {
            let mut registered_inbound: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            for (path, axum_router) in crate::inbound_mail::build_routes(im_router) {
                // Merging onto a path an app POST route already claims would panic
                // axum at startup. Warn and skip instead.
                if all_routes
                    .iter()
                    .any(|r| r.method == http::Method::POST && r.path == path)
                    || scoped_groups.iter().any(|g| {
                        g.routes.iter().any(|r| {
                            r.method == http::Method::POST
                                && crate::router::join_nested_path(&g.prefix, r.path)
                                    == path.as_str()
                        })
                    })
                    || nest_routers.iter().any(|(nest_path, _)| {
                        let p = nest_path.as_str();
                        path.as_str() == p
                            || path.starts_with(p)
                                && (p.ends_with('/') || path.as_bytes().get(p.len()) == Some(&b'/'))
                    })
                {
                    tracing::warn!(
                        path = %path,
                        "inbound_mail: skipping webhook route — a POST handler is \
                         already registered at this path by the application"
                    );
                    continue;
                }
                // Two inbound endpoints on one path would panic the same way.
                if !registered_inbound.insert(path.clone()) {
                    tracing::warn!(
                        path = %path,
                        "inbound_mail: skipping duplicate inbound webhook path"
                    );
                    continue;
                }
                // Provider-signed POSTs never carry a CSRF or CAPTCHA token.
                config.security.csrf.exempt_paths.push(path.clone());
                config.security.captcha_exempt_paths.push(path);
                merge_routers.push(axum_router);
            }
        }

        // Publish the architecture graph (#1747) before the router is built, so
        // `/actuator/graph` answers from the first request. The static-build and
        // replay paths publish their own; `graph_installed_before_every_router_build`
        // checks all three.
        //
        // A worker serves only the probe and actuator router, so its graph reports
        // the declared routes as `mounted: false` rather than describing endpoints
        // this process does not serve.
        #[cfg(feature = "graph")]
        let (graph_mounted, graph_opaque) = if capabilities.serves_http {
            (
                graph_mounted_routes(
                    &all_routes,
                    &scoped_groups,
                    &declared_routes,
                    &config,
                    #[cfg(feature = "openapi")]
                    openapi.as_ref(),
                ),
                omitted_router_count(
                    merge_routers.len(),
                    nest_routers.iter().map(|(prefix, _)| prefix.as_str()),
                    &declared_routes,
                ),
            )
        } else {
            (graph_worker_mounted_routes(&config), 0)
        };
        #[cfg(feature = "graph")]
        crate::graph::install(
            &state,
            crate::graph::manifest::audit_for_fleet(&graph_mounted, &graph_elsewhere, graph_opaque)
                .with_background_tasks(crate::background::graph_entries(&background, &config)),
        );

        let router_build = if capabilities.serves_http {
            crate::router::try_build_router_with_static_pages(
                all_routes,
                &config,
                state.clone(),
                dist_ref,
                crate::router::RouterContext {
                    exception_filters,
                    scoped_groups,
                    merge_routers,
                    nest_routers,
                    // Lets the duplicate-route preflight see inside opaque `nest`
                    // mounts and refuse a collision instead of panicking.
                    declared_routes,
                    custom_layers,
                    static_gate_layers,
                    #[cfg(feature = "maud")]
                    error_page_renderer,
                    session_store,
                    // `[openapi]` config can disable the endpoint even when
                    // `.openapi(...)` was called.
                    #[cfg(feature = "openapi")]
                    openapi: if config.openapi_runtime.enabled {
                        openapi
                    } else {
                        None
                    },
                    #[cfg(feature = "mcp")]
                    mcp,
                    #[cfg(feature = "webmcp")]
                    webmcp,
                },
                Some(&keep_page),
            )
        } else {
            crate::router::try_build_probe_only_router(&config, state.clone())
        };
        let router = router_build.unwrap_or_else(|error| {
            tracing::error!(error = %error, "Failed to build router");
            exit_stop_managed_pg();
            std::process::exit(1);
        });

        // An unusable `[push]` VAPID key fails the boot rather than disabling push:
        // otherwise the app records subscriptions and silently delivers nothing
        // (#1392). A build without the `push` feature refuses any `[push]` block.
        if let Err(e) = config.validate_push() {
            tracing::error!("Invalid [push] configuration: {e}");
            #[cfg(feature = "managed-pg")]
            crate::managed_pg::emergency_stop_async().await;
            std::process::exit(1);
        }

        // `[server.http3]` needs the `http3` feature, or UDP would stay closed and
        // `Alt-Svc` unsent with no sign of why.
        #[cfg(not(feature = "http3"))]
        if config.server.http3.enabled {
            tracing::error!(
                "[server.http3] enabled = true but this binary was built without the `http3` \
                 feature; rebuild with `--features http3`, or set enabled = false"
            );
            exit_stop_managed_pg();
            std::process::exit(1);
        }

        // Fail before binding if `[server.tls]` is set but the build lacks `tls`
        // (it would serve plain HTTP on a port expected to be HTTPS), or if TLS is
        // combined with a Unix socket (TLS terminates on `host:port`).
        if let Some(tls_cfg) = config.server.tls.as_ref() {
            if let Err(msg) = tls_cfg.validate() {
                tracing::error!("Invalid [server.tls] configuration: {msg}");
                #[cfg(feature = "managed-pg")]
                crate::managed_pg::emergency_stop_async().await;
                std::process::exit(1);
            }
            #[cfg(not(feature = "tls"))]
            {
                tracing::error!(
                    "[server.tls] is configured but this binary was built without the `tls` \
                     feature; rebuild with `--features tls`, or remove [server.tls] to serve \
                     plain HTTP"
                );
                #[cfg(feature = "managed-pg")]
                crate::managed_pg::emergency_stop_async().await;
                std::process::exit(1);
            }
            // Without `acme`, the section would be silently ignored.
            #[cfg(all(feature = "tls", not(feature = "acme")))]
            if tls_cfg.acme.is_some() {
                tracing::error!(
                    "[server.tls.acme] is configured but this binary was built without the \
                     `acme` feature; rebuild with `--features acme`, or configure a static \
                     cert_path/key_path instead"
                );
                #[cfg(feature = "managed-pg")]
                crate::managed_pg::emergency_stop_async().await;
                std::process::exit(1);
            }
            #[cfg(feature = "tls")]
            if config.server.unix_socket.is_some() {
                tracing::error!(
                    "[server.tls] cannot be combined with server.unix_socket; direct TLS \
                     terminates on host:port. Unset one of them"
                );
                #[cfg(feature = "managed-pg")]
                crate::managed_pg::emergency_stop_async().await;
                std::process::exit(1);
            }
        }

        // Root shutdown token for background tasks. Created before binding so the
        // TLS acceptor task can take a child token (#1603).
        let server_shutdown = tokio_util::sync::CancellationToken::new();

        #[cfg(feature = "tls")]
        let mut tls_reload_state: Option<crate::tls::CertReloader> = None;
        // mTLS trust-store reloader (#1640), so a CA rotation needs no restart.
        #[cfg(feature = "tls")]
        let mut client_trust_reload: Option<crate::tls::client_auth::ClientTrustReloader> = None;

        #[cfg(feature = "acme")]
        let mut acme_bind_state: Option<AcmeBindState> = None;

        // The TLS parts and TCP address an HTTP/3 listener binds from.
        #[cfg(feature = "http3")]
        let mut http3_tls_parts: Option<crate::tls::ServerTlsParts> = None;
        #[cfg(feature = "http3")]
        let mut http3_tcp_addr: Option<std::net::SocketAddr> = None;

        // The resolved address as the readiness protocol spells it
        // (`<transport> <address>`); the supervisor writes it to its address
        // discovery file. `bound_desc` is the human-facing log line.
        let bound_endpoint: String;
        let (bound_listener, bound_desc, unix_socket_cleanup): (
            BoundListener,
            String,
            Option<(std::path::PathBuf, u64, u64)>,
        ) = if let Some(socket_path) = config.server.unix_socket.as_deref() {
            let _ = socket_path;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;

                let path = std::path::Path::new(socket_path);
                if let Err(e) = prepare_unix_socket_path(path) {
                    tracing::error!(socket = %socket_path, "Failed to prepare unix socket: {e}");
                    // `setup_database` already started the managed Postgres child;
                    // `process::exit` skips `on_shutdown`, so stop it first.
                    #[cfg(feature = "managed-pg")]
                    crate::managed_pg::emergency_stop_async().await;
                    std::process::exit(1);
                }
                // Bind under an owner-only umask so the socket is `0600` from the
                // start: a later `chmod` cannot revoke a connection made in between.
                // `umask` is process-wide, so serialize save/bind/restore against
                // concurrent binds. The guard is released before the `.await` below.
                let bind_result = {
                    static UMASK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
                    let _umask_guard = UMASK_LOCK
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let prev_umask =
                        nix::sys::stat::umask(nix::sys::stat::Mode::from_bits_truncate(0o177));
                    let result = tokio::net::UnixListener::bind(path);
                    nix::sys::stat::umask(prev_umask);
                    result
                };
                let listener = match bind_result {
                    Ok(listener) => listener,
                    Err(e) => {
                        tracing::error!(socket = %socket_path, "Failed to bind unix socket: {e}");
                        #[cfg(feature = "managed-pg")]
                        crate::managed_pg::emergency_stop_async().await;
                        std::process::exit(1);
                    }
                };
                // Fail closed: if `0600` cannot be enforced, remove the socket and
                // refuse to serve.
                if let Err(e) =
                    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                {
                    tracing::error!(socket = %socket_path, "Failed to enforce owner-only permissions on unix socket: {e}");
                    let _ = std::fs::remove_file(path);
                    #[cfg(feature = "managed-pg")]
                    crate::managed_pg::emergency_stop_async().await;
                    std::process::exit(1);
                }
                // Lets shutdown skip unlinking a successor that rebound the path.
                let (dev, ino) = {
                    use std::os::unix::fs::MetadataExt;
                    std::fs::metadata(path).map_or((0, 0), |m| (m.dev(), m.ino()))
                };
                bound_endpoint = format!("unix {socket_path}");
                (
                    BoundListener::Unix(listener),
                    format!("unix:{socket_path}"),
                    Some((path.to_path_buf(), dev, ino)),
                )
            }
            #[cfg(not(unix))]
            {
                tracing::error!(
                    "server.unix_socket is only supported on Unix platforms; \
                     unset it or use server.host/server.port"
                );
                std::process::exit(1);
            }
        } else {
            // A TLS build cannot take over a plaintext listener: wrapping the
            // inherited socket in rustls would fail every HTTP client on the shared
            // queue. Refuse before binding, so the predecessor keeps serving.
            #[cfg(feature = "tls")]
            if config.server.tls.is_some() && crate::upgrade::handoff_requested() {
                tracing::error!(
                    "refusing to start: this build terminates TLS ([server.tls]) but was \
                     handed the previous build's plaintext listening socket. An in-place \
                     upgrade cannot change the transport — restart the process to apply it. \
                     The previous build keeps serving"
                );
                #[cfg(feature = "managed-pg")]
                crate::managed_pg::emergency_stop_async().await;
                std::process::exit(1);
            }
            let configured_addr = format!("{}:{}", config.server.host, config.server.port);
            let listener = bind_or_adopt_tcp_listener(&configured_addr).await;
            #[cfg(feature = "http3")]
            {
                http3_tcp_addr = listener.local_addr().ok();
            }
            // Report the actual address: an inherited socket (#1674) keeps its
            // port, and `server.port = 0` resolves to an ephemeral one.
            let addr = listener
                .local_addr()
                .map_or(configured_addr, |bound| bound.to_string());
            bound_endpoint = format!("tcp {}", dialable_endpoint(&addr));
            // With `[server.tls]`, wrap the TCP listener in a rustls acceptor.
            // Any cert/key problem fails the boot.
            #[cfg(feature = "tls")]
            {
                if let Some(tls_cfg) = config.server.tls.as_ref() {
                    // ACME: start from a stored cert, or a self-signed placeholder
                    // so the port binds now; the renewal task swaps in the real cert.
                    #[cfg(feature = "acme")]
                    if let Some(acme_cfg) = tls_cfg.acme.as_ref() {
                        let https_port = config.server.port;
                        match build_acme_tls_listener(
                            listener,
                            tls_cfg,
                            acme_cfg,
                            config.tenancy.base_domain.as_deref(),
                            &config.credentials,
                            https_port,
                            acme_status.clone(),
                            server_shutdown.child_token(),
                        )
                        .await
                        {
                            Ok((tls_listener, bind_state, parts)) => {
                                acme_bind_state = Some(bind_state);
                                #[cfg(feature = "http3")]
                                {
                                    http3_tls_parts = Some(parts);
                                }
                                #[cfg(not(feature = "http3"))]
                                let _ = parts;
                                (
                                    BoundListener::Tls(tls_listener),
                                    format!("https://{addr} (ACME)"),
                                    None,
                                )
                            }
                            Err(e) => {
                                tracing::error!(error = %e, "Failed to configure [server.tls.acme]");
                                #[cfg(feature = "managed-pg")]
                                crate::managed_pg::emergency_stop_async().await;
                                std::process::exit(1);
                            }
                        }
                    } else {
                        match build_tls_listener(listener, tls_cfg, server_shutdown.child_token()) {
                            Ok((tls_listener, reload, client_reload, parts)) => {
                                tls_reload_state = Some(reload);
                                client_trust_reload = client_reload;
                                #[cfg(feature = "http3")]
                                {
                                    http3_tls_parts = Some(parts);
                                }
                                #[cfg(not(feature = "http3"))]
                                let _ = parts;
                                (
                                    BoundListener::Tls(tls_listener),
                                    format!("https://{addr}"),
                                    None,
                                )
                            }
                            Err(e) => {
                                tracing::error!(error = %e, "Failed to configure [server.tls]");
                                #[cfg(feature = "managed-pg")]
                                crate::managed_pg::emergency_stop_async().await;
                                std::process::exit(1);
                            }
                        }
                    }
                    #[cfg(not(feature = "acme"))]
                    match build_tls_listener(listener, tls_cfg, server_shutdown.child_token()) {
                        Ok((tls_listener, reload, client_reload, parts)) => {
                            tls_reload_state = Some(reload);
                            client_trust_reload = client_reload;
                            #[cfg(feature = "http3")]
                            {
                                http3_tls_parts = Some(parts);
                            }
                            #[cfg(not(feature = "http3"))]
                            let _ = parts;
                            (
                                BoundListener::Tls(tls_listener),
                                format!("https://{addr}"),
                                None,
                            )
                        }
                        Err(e) => {
                            tracing::error!(error = %e, "Failed to configure [server.tls]");
                            #[cfg(feature = "managed-pg")]
                            crate::managed_pg::emergency_stop_async().await;
                            std::process::exit(1);
                        }
                    }
                } else {
                    (BoundListener::Tcp(listener), addr, None)
                }
            }
            #[cfg(not(feature = "tls"))]
            {
                (BoundListener::Tcp(listener), addr, None)
            }
        };

        // HTTP/3 binds now, beside the TLS listener, so a UDP problem fails the boot.
        #[cfg(feature = "http3")]
        let http3_bound = bind_http3_at_boot(&config, http3_tls_parts.take(), http3_tcp_addr)
            .unwrap_or_else(|e| {
                tracing::error!("Failed to start [server.http3]: {e}");
                exit_stop_managed_pg();
                std::process::exit(1);
            });

        let shutdown_timeout = config.server.shutdown_timeout_secs;
        if let Some(warning) = config.server.drain_window_warning() {
            tracing::warn!(
                shutdown_timeout_secs = shutdown_timeout,
                request_timeout_ms = config.server.timeouts.request_timeout_ms,
                "{warning}"
            );
        }
        let prestop_grace = config.server.prestop_grace_secs;

        // A preset `pin` and `workers` replace `jobs.pin` and `jobs.workers`.
        let role_jobs = role_job_config(state.role(), &config.jobs);
        if let Err(error) = initialize_job_runtime(
            jobs,
            &state,
            &server_shutdown,
            &role_jobs,
            capabilities.job_workers,
        ) {
            tracing::error!(error = %error, "job runtime initialization failed");
            // `process::exit` skips `on_shutdown`, so stop managed Postgres first.
            #[cfg(feature = "managed-pg")]
            crate::managed_pg::emergency_stop_async().await;
            std::process::exit(1);
        }

        // Embedded cluster control plane (#1762). Failing to start is fatal: a
        // node that never joins would serve a private view of a cluster-wide
        // counter.
        //
        // The token is not a child of `server_shutdown`: requests still drain after
        // that fires and may increment a cluster counter, which would be lost if
        // the push loop had already left. It is cancelled after the drain instead.
        // The iroh endpoint. It closes after the cluster departs: the
        // farewell travels on it.
        #[cfg(feature = "iroh")]
        let iroh_shutdown = tokio_util::sync::CancellationToken::new();
        #[cfg(feature = "iroh")]
        let iroh_bound = crate::iroh::start_from_config(&state, &config.iroh, &iroh_shutdown).await;
        #[cfg(feature = "iroh")]
        let iroh_node = match iroh_bound {
            Ok(node) => node,
            Err(error) => {
                tracing::error!(error = %error, "iroh endpoint failed to start");
                #[cfg(feature = "managed-pg")]
                crate::managed_pg::emergency_stop_async().await;
                std::process::exit(1);
            }
        };
        #[cfg(not(feature = "iroh"))]
        if let Err(error) = crate::config::IrohConfig::check_feature(
            config.iroh.enabled,
            crate::config::FeatureBuild::Absent,
        ) {
            tracing::error!(error = %error, "iroh endpoint failed to start");
            #[cfg(feature = "managed-pg")]
            crate::managed_pg::emergency_stop_async().await;
            std::process::exit(1);
        }

        #[cfg(feature = "cluster")]
        let cluster_shutdown = tokio_util::sync::CancellationToken::new();
        #[cfg(feature = "cluster")]
        let installed =
            crate::cluster::install_from_config(&state, &config.cluster, &cluster_shutdown);
        // Without the `cluster` feature, boot refuses `enabled = true`.
        #[cfg(not(feature = "cluster"))]
        let installed = crate::config::ClusterConfig::check_feature(
            config.cluster.enabled,
            crate::config::FeatureBuild::Absent,
        );
        if let Err(error) = installed {
            tracing::error!(error = %error, "cluster installation failed");
            #[cfg(feature = "managed-pg")]
            crate::managed_pg::emergency_stop_async().await;
            std::process::exit(1);
        }

        #[cfg(feature = "db")]
        {
            #[cfg(feature = "ws")]
            crate::repository_commit_hooks::set_global_channels(state.channels().clone());
        }

        // Draining after-commit hook rows is background work, so a `web` replica
        // (no `commit_hooks` capability) must not claim them. The worker is
        // Postgres-only and is not spawned under `sqlite`.
        #[cfg(all(feature = "db", not(feature = "sqlite")))]
        if capabilities.commit_hooks
            && let Some(pool) = state.pool().cloned()
        {
            #[cfg(feature = "ws")]
            {
                let channels = state.channels().clone();
                crate::repository_commit_hooks::start_repository_commit_hook_worker(
                    pool,
                    Some(channels),
                    server_shutdown.child_token(),
                );
            }
            #[cfg(not(feature = "ws"))]
            crate::repository_commit_hooks::start_repository_commit_hook_worker(
                pool,
                server_shutdown.child_token(),
            );
        }
        // Only a process with the `outbox_relay` capability sends messages (#3062).
        #[cfg(feature = "db")]
        if capabilities.outbox_relay {
            drop(crate::outbox::start_relay_worker(
                state.clone(),
                server_shutdown.child_token(),
            ));
        }
        // Repositories over a shard pool enqueue commit hooks into that shard's
        // queue table, so drain each shard too.
        #[cfg(all(feature = "db", not(feature = "sqlite")))]
        if capabilities.commit_hooks
            && let Some(shards) = state.shards()
        {
            for shard in shards.iter() {
                #[cfg(feature = "ws")]
                crate::repository_commit_hooks::start_repository_commit_hook_worker(
                    shard.primary_pool().clone(),
                    Some(state.channels().clone()),
                    server_shutdown.child_token(),
                );
                #[cfg(not(feature = "ws"))]
                crate::repository_commit_hooks::start_repository_commit_hook_worker(
                    shard.primary_pool().clone(),
                    server_shutdown.child_token(),
                );
            }
        }
        // Under `sqlite`, the SQLite commit-hook worker replaces the Postgres one.
        #[cfg(all(feature = "db", feature = "sqlite"))]
        if capabilities.commit_hooks
            && let Some(pool) = state.pool().cloned()
        {
            #[cfg(feature = "ws")]
            {
                let channels = state.channels().clone();
                crate::repository_commit_hooks::start_repository_commit_hook_worker(
                    pool,
                    Some(channels),
                    server_shutdown.child_token(),
                );
            }
            #[cfg(not(feature = "ws"))]
            crate::repository_commit_hooks::start_repository_commit_hook_worker(
                pool,
                server_shutdown.child_token(),
            );
        }
        // SQLite fleet (ADR 0019): a commit-hook worker per open database, the idle
        // sweeper and the pending-work sweeper (#3234). The idle sweeper's token is
        // cancelled only after the request drain, so each database's final close
        // and replication ship follow the last commit. The pending-work sweeper
        // stops with the listener and is awaited before that close.
        #[cfg(feature = "sqlite")]
        let fleet_shutdown = tokio_util::sync::CancellationToken::new();
        #[cfg(feature = "sqlite")]
        let mut fleet_maintenance = start_fleet_runtime(
            &state,
            fleet_shutdown.clone(),
            Some(server_shutdown.child_token()),
        )
        .await;

        // The replication loop runs on a dedicated OS thread: it lives for the
        // whole process doing blocking work, which would pin a thread in tokio's
        // blocking pool forever. It ships one final time on shutdown.
        //
        // As with the cluster token, this is not a child of `server_shutdown`:
        // draining requests still commit, so it is cancelled after the drain.
        #[cfg(feature = "db")]
        let replication_shutdown = tokio_util::sync::CancellationToken::new();
        // Signals that the final flush is done. A channel rather than a
        // `JoinHandle`: a blocking join cannot be cancelled, so a stuck upload
        // would outlive the shutdown budget. Dropping the receiver abandons the
        // thread instead.
        #[cfg(feature = "db")]
        let mut replication_done: Option<tokio::sync::oneshot::Receiver<()>> = None;
        #[cfg(feature = "db")]
        if let Some(replicator) = replication_worker.take() {
            let replication_shutdown = replication_shutdown.clone();
            let (finished, waiter) = tokio::sync::oneshot::channel();
            match std::thread::Builder::new()
                .name("autumn-sqlite-replication".to_owned())
                .spawn(move || {
                    replicator.run(&replication_shutdown);
                    // The receiver is gone if shutdown stopped waiting.
                    let _ = finished.send(());
                }) {
                Ok(_handle) => replication_done = Some(waiter),
                // The pool already disabled auto-checkpointing for the replicator,
                // so serving without it would grow the WAL until the disk fills.
                Err(e) => {
                    tracing::error!("Could not start the SQLite replication thread: {e}");
                    #[cfg(feature = "managed-pg")]
                    crate::managed_pg::emergency_stop_async().await;
                    std::process::exit(1);
                }
            }
        }

        // A replica that falls behind leaves read rotation without waiting for
        // `/ready` (#3065).
        #[cfg(feature = "db")]
        let _replica_lag_monitor = spawn_replica_lag_monitor(&state, server_shutdown.child_token());

        #[cfg(feature = "presence")]
        {
            let presence = state.presence().clone();
            let sweep_shutdown = server_shutdown.child_token();
            tokio::spawn(async move {
                let interval = std::time::Duration::from_secs(15);
                loop {
                    tokio::select! {
                        () = tokio::time::sleep(interval) => {
                            presence.sweep_expired();
                        }
                        () = sweep_shutdown.cancelled() => break,
                    }
                }
            });
        }

        // TLS certificate hot-reload: poll the cert/key mtimes and swap the served
        // certificate on change, so a renewal needs no restart. A failed reload
        // keeps serving the previous certificate.
        #[cfg(feature = "tls")]
        if let Some(reload) = tls_reload_state.take() {
            let reload_shutdown = server_shutdown.child_token();
            tokio::spawn(async move {
                reload.run(reload_shutdown).await;
            });
        }

        // mTLS trust-store hot reload (#1640): a CA rotation or new revocation
        // lands without a restart or dropping established connections.
        #[cfg(feature = "tls")]
        if let Some(reload) = client_trust_reload.take() {
            let reload_shutdown = server_shutdown.child_token();
            tokio::spawn(async move {
                reload.run(reload_shutdown).await;
            });
        }

        // ACME (#1608): the `:80` challenge/redirect listener and the renewal loop.
        // The loop runs on every replica (a `web` replica renews its own cert) and
        // leader-elects so only one replica orders per certificate.
        #[cfg(feature = "acme")]
        if let Some(bind_state) = acme_bind_state.take() {
            let AcmeBindState {
                mut renewal_task,
                tokens,
                http_challenge_port,
                https_port,
                dns01,
                custom_domains,
                client_trust_reload: acme_client_trust_reload,
            } = bind_state;
            // Read before `custom_domains` is moved into the spawn below.
            let custom_domains_enabled = custom_domains.is_some();
            // Spawned here: the `client_trust_reload` slot was already drained
            // above, so assigning to it would never run the reloader.
            #[cfg(feature = "tls")]
            if let Some(reload) = acme_client_trust_reload {
                let reload_shutdown = server_shutdown.child_token();
                tokio::spawn(async move {
                    reload.run(reload_shutdown).await;
                });
            }

            // Bound dual-stack so the CA can validate HTTP-01 over IPv4 and IPv6
            // (one `[::]` socket, or an IPv4/IPv6 pair where that is refused). A
            // bind error is fatal under HTTP-01. Under DNS-01 the listener is only
            // the HTTPS redirect, so it is a warning: a container without
            // CAP_NET_BIND_SERVICE must still boot (#1620), matching `autumn doctor`.
            let challenge_listeners =
                match crate::acme::challenge::bind_challenge_listeners(http_challenge_port).await {
                    Ok(listeners) => listeners,
                    // Only DNS-01 without custom domains can do without the
                    // listener: tenant certificates are always ordered over
                    // HTTP-01 (no DNS credential for a tenant's zone), so they
                    // would all fail into backoff.
                    Err(e) if dns01 && !custom_domains_enabled => {
                        tracing::warn!(
                            port = http_challenge_port,
                            error = %e,
                            "Could not bind the ACME challenge/redirect listener. DNS-01 issuance \
                             does not need it, so startup continues — but visitors who type \
                             http:// will not be redirected to HTTPS. Grant \
                             CAP_NET_BIND_SERVICE, or set [server.tls.acme] http_challenge_port \
                             to a port this process may bind"
                        );
                        Vec::new()
                    }
                    Err(e) => {
                        if dns01 {
                            tracing::error!(
                                port = http_challenge_port,
                                "Failed to bind the ACME HTTP-01 challenge listener: {e}. This \
                                 deployment issues its own certificate over DNS-01, which does \
                                 not need the listener — but [server.tls.acme.custom_domains] is \
                                 enabled, and a tenant's domain can only be validated over \
                                 HTTP-01. Grant CAP_NET_BIND_SERVICE, set [server.tls.acme] \
                                 http_challenge_port to a port a front-end forwards :80 to, or \
                                 disable custom domains"
                            );
                            #[cfg(feature = "managed-pg")]
                            crate::managed_pg::emergency_stop_async().await;
                            std::process::exit(1);
                        }
                        tracing::error!(
                            port = http_challenge_port,
                            "Failed to bind the ACME HTTP-01 challenge listener: {e}. Port \
                             {http_challenge_port} typically needs privilege (grant \
                             CAP_NET_BIND_SERVICE), or set [server.tls.acme] http_challenge_port \
                             to a port a front-end forwards :80 to"
                        );
                        #[cfg(feature = "managed-pg")]
                        crate::managed_pg::emergency_stop_async().await;
                        std::process::exit(1);
                    }
                };
            let challenge_router =
                crate::acme::challenge::challenge_router(tokens.clone(), https_port);
            for challenge_listener in challenge_listeners {
                let router = challenge_router.clone();
                let challenge_shutdown = server_shutdown.child_token();
                // A public listener: same `[server.http]` limits (issue #3065).
                let limits = crate::http_server::HttpLimits::from(&config.server.http);
                tokio::spawn(async move {
                    if let Err(e) = crate::http_server::serve(
                        challenge_listener,
                        router.into_make_service(),
                        limits,
                        async move {
                            challenge_shutdown.cancelled().await;
                        },
                    )
                    .await
                    {
                        tracing::error!(
                            error = %e,
                            "ACME challenge listener stopped with an error"
                        );
                    }
                });
            }

            // `leadership_degraded`: a distributed scheduler backend was configured
            // but could not be built, so this fell back to a per-process
            // coordinator. The renewal loop then refuses to order rather than let
            // every replica take a local lease and race the CA.
            let mut leadership_degraded = false;
            let coordinator =
                match crate::scheduler::coordinator_from_config(&config.scheduler, &state) {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::warn!(
                            error = %e,
                            "ACME renewal: falling back to an in-process coordinator"
                        );
                        leadership_degraded = config.scheduler.backend.is_fleet_distributed();
                        std::sync::Arc::new(crate::scheduler::InProcessSchedulerCoordinator::new(
                            config.scheduler.resolved_replica_id_for(state.role()),
                        ))
                    }
                };
            renewal_task.leadership_degraded = leadership_degraded;

            // A distributed scheduler backend means several processes serve this
            // app, which ACME is not safe across by default. See
            // `acme_fleet_warning` (#1620).
            if let Some(message) = acme_fleet_warning(config.scheduler.backend, dns01) {
                tracing::warn!(scheduler_backend = coordinator.backend(), "{message}");
            }

            #[cfg(feature = "error-reporting")]
            let reporter = make_acme_reporter(acme_reporters);
            #[cfg(not(feature = "error-reporting"))]
            let reporter = make_acme_reporter();
            // A failed renewal raises the `scheduled_task_failure` alert, not only
            // an error report. The renew-before window means it fires with weeks
            // of validity left (#1620).
            let reporter = compose_acme_alert_reporter(reporter, &state);
            renewal_task.recovery = Some(make_acme_alert_recovery(&state));
            let renewal_shutdown = server_shutdown.child_token();
            let renewal_coordinator = std::sync::Arc::clone(&coordinator);
            tokio::spawn(async move {
                renewal_task
                    .run(renewal_coordinator, reporter, renewal_shutdown)
                    .await;
            });

            // Tenant custom domains (#1635).
            if let Some(cd) = custom_domains {
                spawn_custom_domain_task(
                    cd,
                    tokens,
                    std::sync::Arc::clone(&coordinator),
                    leadership_degraded,
                    &state,
                    server_shutdown.child_token(),
                );
            }
        }

        tracing::info!(bound = %bound_desc, "Listening");

        let server_shutdown_wait = server_shutdown.clone();
        // Method override wraps the whole router so it runs before route matching:
        // `Router::layer` applies per method handler, and the `MethodRouter` would
        // return 405 first. `TrustedProxiesLayer` goes outermost because
        // `MethodOverrideLayer` reads `ResolvedClientIdentity` for its same-origin
        // check.
        let after_method = tower::Layer::layer(
            &crate::middleware::MethodOverrideLayer::new()
                .with_max_scan_bytes(config.security.upload.max_request_size_bytes),
            router,
        );
        let service = tower::Layer::layer(
            &crate::security::TrustedProxiesLayer::from_config(&config.security.trusted_proxies),
            after_method,
        );
        // Keep a duplicate of the listening socket so a `SIGUSR2` upgrade (#1674)
        // can hand it to a successor while this process keeps serving. Only a
        // plain TCP listener can be handed over.
        #[cfg(all(unix, feature = "upgrade"))]
        let mut handoff_socket: Option<crate::upgrade::HandoffSocket> = None;
        #[cfg(all(unix, feature = "upgrade"))]
        if let BoundListener::Tcp(listener) = &bound_listener {
            match crate::upgrade::HandoffSocket::from_listener(listener) {
                Ok(socket) => handoff_socket = Some(socket),
                Err(e) => tracing::warn!(
                    error = %e,
                    "could not duplicate the listening socket; in-place upgrade \
                     (SIGUSR2) will be refused for this process"
                ),
            }
        }

        // Build the accept-loop future per transport. The arms differ only in the
        // connect-info type. When it goes live depends on how the process started
        // (see below).
        let http_limits = crate::http_server::HttpLimits::from(&config.server.http);
        // The app over iroh: the same service, for iroh peers. The drain waits
        // for its requests too.
        #[cfg(feature = "iroh")]
        let iroh_app_task = crate::iroh::spawn_app(
            iroh_node.as_ref(),
            &config.iroh,
            service.clone(),
            &http_limits,
            std::time::Duration::from_secs(shutdown_timeout),
            server_shutdown_wait.clone(),
        );
        let server_future: std::pin::Pin<
            Box<dyn std::future::Future<Output = std::io::Result<()>> + Send + 'static>,
        > = match bound_listener {
            BoundListener::Tcp(listener) => {
                // The listener is wrapped (`StopAcceptingOnShutdown`), so the
                // connect info is `TcpPeer`; this re-stamps the
                // `ConnectInfo<SocketAddr>` everything below reads.
                let service = tower::Layer::layer(
                    &axum::middleware::from_fn(crate::accept_drain::stamp_tcp_peer),
                    service,
                );
                let make_service =
                    axum::ServiceExt::<axum::extract::Request>::into_make_service_with_connect_info::<
                        crate::accept_drain::TcpPeer,
                    >(service);
                Box::pin(async move {
                    crate::http_server::serve(
                        crate::accept_drain::StopAcceptingOnShutdown::new(
                            listener,
                            server_shutdown_wait.clone(),
                        ),
                        make_service,
                        http_limits,
                        crate::accept_drain::drain_signal(server_shutdown_wait),
                    )
                    .await
                })
            }
            #[cfg(unix)]
            BoundListener::Unix(listener) => {
                // UDS requests carry no TCP peer, so stamp a loopback identity
                // before `TrustedProxiesLayer` runs, as for a localhost TCP client.
                let service = tower::Layer::layer(
                    &axum::middleware::from_fn(stamp_loopback_connect_info),
                    service,
                );
                let make_service =
                    axum::ServiceExt::<axum::extract::Request>::into_make_service_with_connect_info::<
                        UdsConnectInfo,
                    >(service);
                Box::pin(async move {
                    crate::http_server::serve(
                        crate::accept_drain::StopAcceptingOnShutdown::new(
                            listener,
                            server_shutdown_wait.clone(),
                        ),
                        make_service,
                        http_limits,
                        crate::accept_drain::drain_signal(server_shutdown_wait),
                    )
                    .await
                })
            }
            // `TlsConnectInfo` carries the verified mTLS client identity (#1640)
            // with the peer address; `ClientIdentityLayer` re-stamps
            // `ConnectInfo<SocketAddr>` from it, so everything downstream behaves
            // as on plain TCP.
            #[cfg(feature = "tls")]
            BoundListener::Tls(mut listener) => {
                // The listener takes the `max_connections` slots before TCP
                // accept, so a connection counts during its TLS handshake too.
                let handoff = http_limits
                    .max_connections
                    .and_then(|max| listener.limit_connections(max));
                // h3 serves the same service, with the same serve-boundary layers.
                // TCP responses advertise it with `Alt-Svc`.
                #[cfg(feature = "http3")]
                let (http3_task, alt_svc) = match http3_bound {
                    Some((h3_listener, alt_svc)) => (
                        Some(h3_listener.serve(service.clone(), server_shutdown_wait.clone())),
                        Some(alt_svc),
                    ),
                    None => (None, None),
                };
                #[cfg(feature = "http3")]
                let service = tower::Layer::layer(&tower::util::option_layer(alt_svc), service);
                // The route-level mTLS requirement is not applied here but inside
                // the router, so the MCP dispatch clone traverses it too. Only the
                // identity plumbing belongs here: `ConnectInfo<TlsConnectInfo>`
                // exists nowhere else.
                let service =
                    tower::Layer::layer(&crate::tls::client_auth::ClientIdentityLayer, service);
                let make_service =
                    axum::ServiceExt::<axum::extract::Request>::into_make_service_with_connect_info::<
                        crate::tls::TlsConnectInfo,
                    >(service);
                Box::pin(async move {
                    #[cfg(feature = "http3")]
                    let http3_task = http3_task.map(tokio::spawn);
                    let tcp_result = crate::http_server::serve_with_handoff(
                        crate::accept_drain::StopAcceptingOnShutdown::new(
                            listener,
                            server_shutdown_wait.clone(),
                        ),
                        make_service,
                        http_limits,
                        handoff,
                        crate::accept_drain::drain_signal(server_shutdown_wait),
                    )
                    .await;
                    // The drain waits for h3 requests too.
                    #[cfg(feature = "http3")]
                    await_http3_task(http3_task).await;
                    tcp_result
                })
            }
        };

        // An upgrade successor shares its socket with a live predecessor, so it
        // defers accepting until the startup hooks succeed: any connection it won
        // earlier would get a startup-barrier 503 (#2368). A cold start accepts
        // at once so `/live` and `/startup` answer while the hooks run.
        let defer_accept_loop = crate::upgrade::handoff_requested();
        let mut pending_accept: Option<
            std::pin::Pin<
                Box<dyn std::future::Future<Output = std::io::Result<()>> + Send + 'static>,
            >,
        > = None;
        let mut server_task: Option<tokio::task::JoinHandle<std::io::Result<()>>> = None;
        if defer_accept_loop {
            pending_accept = Some(server_future);
        } else {
            server_task = Some(tokio::spawn(server_future));
        }

        // Cancelled once an upgrade successor has taken over the socket; the drain
        // then skips the load-balancer steps a real shutdown needs (#1674).
        let upgrade_cutover = tokio_util::sync::CancellationToken::new();
        let upgrade_cutover_wait = upgrade_cutover.clone();

        // On `SIGUSR2`, hand the socket and live state to a freshly execed build,
        // then cancel `upgrade_cutover` once it serves (#1674).
        #[cfg(all(unix, feature = "upgrade"))]
        {
            let upgrade_config = config.server.upgrade.clone();
            let upgrade_state = state.clone();
            let cutover = upgrade_cutover.clone();
            let socket = handoff_socket.take();
            // An ordinary drain ends the watcher, dropping the duplicate socket
            // (which would keep accepting into an unserved queue) and any handoff
            // in flight (killing the half-started successor).
            let watcher_shutdown = server_shutdown.child_token();
            tokio::spawn(async move {
                tokio::select! {
                    () = watch_for_in_place_upgrade(
                        &upgrade_config,
                        upgrade_signal,
                        socket,
                        upgrade_state,
                        cutover,
                    ) => {}
                    () = watcher_shutdown.cancelled() => {
                        tracing::debug!(
                            "shutting down: in-place upgrade is no longer available in this \
                             process"
                        );
                    }
                }
            });
        }

        let shutdown_state = state.clone();
        let shutdown_signal_token = server_shutdown.clone();
        let handler_shutdown = state.probes.shutdown_signal().clone();
        let shutdown_metrics = state.metrics.clone();

        // Set when the listener is cancelled (phase 5), so the hook budget counts
        // only drain time, not uptime.
        let drain_started_at: std::sync::Arc<std::sync::OnceLock<crate::time::MonotonicInstant>> =
            std::sync::Arc::new(std::sync::OnceLock::new());
        let drain_started_clone = std::sync::Arc::clone(&drain_started_at);
        // The same moment on the real clock: the fleet's final flush bounds
        // blocking I/O, which a frozen injected clock must not stall.
        let drain_started_real: std::sync::Arc<std::sync::OnceLock<std::time::Instant>> =
            std::sync::Arc::new(std::sync::OnceLock::new());
        let drain_started_real_clone = std::sync::Arc::clone(&drain_started_real);
        // The same clock `hook_budget` is computed from below.
        let drain_clock = state.clock_arc();
        let drain_clock_for_task = std::sync::Arc::clone(&drain_clock);

        // Notified just before `server_task` is awaited, after the startup hooks.
        // A SIGTERM during the hooks makes the watchdog wait for it, so the drain
        // deadline starts when the drain does.
        let drain_phase_notify = std::sync::Arc::new(tokio::sync::Notify::new());
        let drain_phase_notify_for_watchdog = std::sync::Arc::clone(&drain_phase_notify);
        // Lets the watchdog skip that wait when startup already finished.
        let server_entered_drain = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let server_entered_drain_for_watchdog = std::sync::Arc::clone(&server_entered_drain);

        // Shutdown task: the rolling-deploy lifecycle phases.
        //
        //   1. SIGTERM / Ctrl-C received
        //   2. /ready → 503  (probe flips before listener closes)
        //   3. prestop_grace elapses  (load-balancer deregistration window)
        //   4. WebSocket sessions receive close frame
        //   5. listener stops accepting; jobs/scheduler stop dequeuing (they share
        //      `server_shutdown`)
        //   6. in-flight requests drain within shutdown_timeout_secs; past the
        //      deadline the watchdog exits with code 1 and records
        //      autumn_shutdown_aborted_requests_total.
        //
        // The later phases (background tasks, fleet and replication flush, cluster
        // departure, on_shutdown hooks) run after `server_task` completes, within
        // what is left of the same budget.
        let shutdown_task = tokio::spawn(async move {
            // Phase 1: an OS signal, or an upgrade successor already serving on
            // this socket (#1674).
            let cause = shutdown_signal(upgrade_cutover_wait, canary_state).await;
            let upgrade_cutover = matches!(cause, DrainCause::UpgradeCutover);

            if upgrade_cutover {
                // Skip phases 2 and 3: the successor already accepts on the same
                // socket, so a 503 `/ready` would only make a live address look
                // unhealthy.
                tracing::info!(
                    phase = "upgrade_cutover",
                    shutdown_timeout_secs = shutdown_timeout,
                    "shutdown: successor is serving; draining without a readiness flip"
                );
            } else {
                tracing::info!(
                    phase = "signal_received",
                    prestop_grace_secs = prestop_grace,
                    shutdown_timeout_secs = shutdown_timeout,
                    "shutdown: graceful shutdown initiated"
                );

                // Phase 2: flip /ready → 503 strictly before the listener closes.
                shutdown_state.begin_shutdown();
                tracing::info!(phase = "ready_draining", "shutdown: /ready now 503");

                // Phase 3: prestop grace — wait for load balancers to deregister.
                if prestop_grace > 0 {
                    tokio::time::sleep(std::time::Duration::from_secs(prestop_grace)).await;
                }
            }
            tracing::info!(phase = "listener_stopping", "shutdown: stopping listener");

            // Phase 4: send WebSocket close frames and cancel the
            // `ShutdownToken` of running handlers.
            handler_shutdown.cancel();

            // Phase 5: stop the listener and job/scheduler dequeuing. Record the
            // drain start first, so the hook budget is right even mid-startup.
            let _ = drain_started_clone.set(drain_clock_for_task.monotonic());
            #[allow(
                clippy::disallowed_methods,
                reason = "real time: the fleet flush bounds blocking I/O"
            )]
            let _ = drain_started_real_clone.set(std::time::Instant::now());
            shutdown_signal_token.cancel();

            // Phase 6: drain watchdog. If the drain overruns the budget, record the
            // aborted count and exit non-zero before hooks run. The deadline starts
            // when the drain does, so a SIGTERM during startup hooks waits for the
            // drain phase first.
            if !server_entered_drain_for_watchdog.load(std::sync::atomic::Ordering::Acquire) {
                tracing::warn!(
                    phase = "signal_during_startup",
                    "shutdown: SIGTERM during startup hooks; waiting for drain phase \
                     to begin before enforcing the drain deadline"
                );
                // If the hooks never complete, the orchestrator's kill timeout is
                // the backstop.
                drain_phase_notify_for_watchdog.notified().await;
            }
            tokio::time::sleep(std::time::Duration::from_secs(shutdown_timeout)).await;
            // The drain may finish exactly at the deadline, before main aborts
            // this task.
            if shutdown_metrics.snapshot().http.requests_active == 0 {
                return;
            }
            let aborted = shutdown_metrics.snapshot().http.requests_active;
            shutdown_metrics.record_shutdown_aborted(aborted);
            tracing::error!(
                phase = "in_flight_drain",
                timeout_secs = shutdown_timeout,
                autumn_shutdown_aborted_requests_total = aborted,
                exit_code = 1,
                "shutdown: in_flight_drain phase exceeded deadline; terminating"
            );
            // `process::exit` skips `on_shutdown`; stop managed Postgres first.
            #[cfg(feature = "managed-pg")]
            crate::managed_pg::emergency_stop_async().await;
            std::process::exit(1);
        });

        if let Err(error) = run_startup_hooks(&startup_hooks, state.clone()).await {
            tracing::error!(error = %error, "startup hook failed");
            // An upgrade successor never spawned its accept loop; the predecessor
            // keeps serving (#2368).
            if let Some(task) = server_task.take() {
                task.abort();
            }
            server_shutdown.cancel();
            // `process::exit` skips `on_shutdown`; stop any managed Postgres.
            #[cfg(feature = "managed-pg")]
            crate::managed_pg::emergency_stop_async().await;
            std::process::exit(1);
        }

        // The hooks succeeded, so an upgrade successor's deferred accept loop can
        // go live (#2368).
        let server_task: tokio::task::JoinHandle<std::io::Result<()>> =
            match (server_task.take(), pending_accept.take()) {
                (Some(task), _) => task,
                (None, Some(future)) => tokio::spawn(future),
                (None, None) => {
                    unreachable!("accept-loop future consumed without spawning its task")
                }
            };

        // Started after the startup hooks, as the scheduler is (#3545).
        let mut background_runtime = None;
        if !state.probes().is_shutting_down() {
            background_runtime = Some(crate::background::start(
                &background,
                &state,
                &server_shutdown,
                &config,
            ));
            // `scheduler` gates app tasks and `retention` gates retention sweeps.
            // With no tasks, readiness below must still be signalled.
            let tasks =
                scheduled_tasks_for_capabilities(tasks, &retention_task_names, capabilities);
            if !tasks.is_empty() {
                if let Some(warning) =
                    in_process_fleet_warning(&config, &tasks, &crate::config::OsEnv)
                {
                    tracing::warn!("{warning}");
                }
                let res = start_task_scheduler_with_config(
                    tasks,
                    &state,
                    &server_shutdown,
                    &config.scheduler,
                );
                if let Err(err) = res {
                    tracing::error!(error = %err, "scheduled task runtime initialization failed");
                    server_shutdown.cancel();
                    server_task.abort();
                    // `process::exit` skips `on_shutdown`; stop any managed Postgres.
                    #[cfg(feature = "managed-pg")]
                    crate::managed_pg::emergency_stop_async().await;
                    std::process::exit(1);
                }
            }
            state.probes().mark_startup_complete();
            // Release a waiting predecessor (#1674), only once hooks are done, the
            // router is serving, and this build took over everything handed to it.
            #[cfg(all(unix, feature = "upgrade"))]
            {
                if let Err(reason) = crate::upgrade::verify_handover_complete() {
                    tracing::error!("{reason}");
                    // `process::exit` skips `on_shutdown`; stop any managed Postgres.
                    #[cfg(feature = "managed-pg")]
                    crate::managed_pg::emergency_stop_async().await;
                    std::process::exit(1);
                }
                // The adopted state stays frozen until readiness is published: if
                // the signal never reaches the predecessor, it times out and kills
                // this process, losing anything acknowledged meanwhile. Exiting
                // here ends its wait at once. The unfreeze runs under the handoff
                // lock.
                match crate::upgrade::publish_upgrade_readiness(|| {
                    unfreeze_adopted_live_state(&state);
                }) {
                    Ok(_) => {}
                    Err(error) => {
                        tracing::error!(
                            error = %error,
                            "refusing to start: this build took over but could not tell the \
                             previous build it is serving, so the handover cannot complete. \
                             The previous build keeps serving"
                        );
                        // `process::exit` skips `on_shutdown`; stop any managed Postgres.
                        #[cfg(feature = "managed-pg")]
                        crate::managed_pg::emergency_stop_async().await;
                        std::process::exit(1);
                    }
                }
            }
            signal_serve_ready(
                config
                    .server
                    .prestop_grace_secs
                    .saturating_add(config.server.shutdown_timeout_secs),
                &bound_endpoint,
            );
        }

        // Set both: the watchdog checks the flag when SIGTERM comes after startup,
        // and waits on the notify when it came during the hooks.
        server_entered_drain.store(true, std::sync::atomic::Ordering::Release);
        drain_phase_notify.notify_one();

        let server_result = server_task.await.unwrap_or_else(|e| {
            tracing::error!("Server task join error: {e}");
            // `process::exit` skips `on_shutdown`; stop managed Postgres first.
            exit_stop_managed_pg();
            std::process::exit(1);
        });
        // Inside the watchdog's deadline, as the TCP drain: an iroh request that
        // outlives `shutdown_timeout_secs` is counted as aborted.
        #[cfg(feature = "iroh")]
        if let Some(task) = iroh_app_task {
            let _ = task.await;
        }
        shutdown_task.abort();
        server_result.unwrap_or_else(|e| {
            tracing::error!("Server error: {e}");
            exit_stop_managed_pg();
            std::process::exit(1);
        });

        // Time spent since phase 5. Every phase after the drain shares the one
        // `shutdown_timeout_secs` budget.
        let elapsed_since_drain_start = || {
            drain_started_at
                .get()
                .map_or(std::time::Duration::ZERO, |started| {
                    drain_clock.monotonic().saturating_duration_since(*started)
                })
        };
        let shutdown_budget = std::time::Duration::from_secs(shutdown_timeout);

        // Phase 6 (background): wait for background tasks (#3545) before the fleet
        // and hooks close what they use. They get half of what is left, so a stuck
        // task cannot consume the later phases' budget.
        if let Some(runtime) = background_runtime.take()
            && runtime.len() > 0
        {
            let wait = crate::background::drain_budget(
                shutdown_budget.saturating_sub(elapsed_since_drain_start()),
            );
            let aborted = runtime.drain(wait).await;
            if aborted == 0 {
                tracing::info!("shutdown: background tasks stopped");
            }
        }

        // Phase 6a (fleet): close every open fleet database. Each close waits for
        // its connections, then runs the lifecycle hooks, where a fleet replicator
        // ships the last frames. Bounded by what the drain left of the budget.
        #[cfg(feature = "sqlite")]
        if let Some(FleetRuntime {
            maintenance,
            sweeper,
            ownership,
        }) = fleet_maintenance.take()
        {
            let flush_budget = || {
                let real_elapsed = drain_started_real
                    .get()
                    .map_or(std::time::Duration::ZERO, std::time::Instant::elapsed);
                fleet_flush_budget(shutdown_budget, elapsed_since_drain_start(), real_elapsed)
            };
            // The sweeper's last pass ends before its databases close.
            if let Some(sweeper) = sweeper {
                let abort = sweeper.abort_handle();
                if tokio::time::timeout(flush_budget(), sweeper).await.is_err() {
                    abort.abort();
                    tracing::warn!("shutdown: the fleet sweeper did not stop within the budget");
                }
            }
            let wait = flush_budget();
            // Fix the cutoff now. The maintenance task may wake late, and the
            // wait above counts from here.
            if let Some(replication) = state
                .shards()
                .and_then(|s| s.fleet())
                .and_then(|f| f.replication())
            {
                replication.set_shutdown_deadline_in(wait);
            }
            fleet_shutdown.cancel();
            if tokio::time::timeout(wait, maintenance).await.is_ok() {
                tracing::info!("shutdown: SQLite fleet databases closed");
                // Only after the close: the last frames ship under the epoch.
                if let Some(ownership) = ownership {
                    ownership.finish().await;
                }
            } else {
                tracing::warn!(
                    timeout_secs = wait.as_secs(),
                    "shutdown: SQLite fleet databases did not all close within the shutdown \
                     budget; a replicated fleet's last frames may not be offsite"
                );
                // Renewals stop, so the ranges lapse. No release: a database
                // may still be open.
                if let Some(ownership) = ownership {
                    drop(ownership.abandon());
                }
            }
        }

        #[cfg(feature = "db")]
        if let Some(waiter) = replication_done.take() {
            // Phase 6a: the replication loop's final flush. Requests have drained,
            // so this tick ships the last committed frames. Bounded by what the
            // drain left of the budget; overrunning it is logged, as RPO is at stake.
            replication_shutdown.cancel();
            let wait = shutdown_budget.saturating_sub(elapsed_since_drain_start());
            match tokio::time::timeout(wait, waiter).await {
                Ok(Ok(())) => {
                    tracing::info!("shutdown: SQLite replication flushed and stopped");
                }
                Ok(Err(_)) => tracing::error!(
                    "shutdown: the SQLite replication thread ended without finishing; the \
                     frames committed since the last successful tick may not be offsite"
                ),
                // The thread is abandoned; the process exits without it.
                Err(_) => tracing::warn!(
                    timeout_secs = wait.as_secs(),
                    "shutdown: SQLite replication did not finish its final flush within the \
                     shutdown budget; the last frames may not be offsite"
                ),
            }
        }

        // Phase 6b: the cluster departs only after the drain, so an increment
        // accepted during it still has a push loop to replicate it. The wait is
        // capped by what the drain left of the budget; a departure budgeted away
        // leaves peers to converge on the suspicion timeout.
        #[cfg(feature = "cluster")]
        if config.cluster.enabled {
            cluster_shutdown.cancel();
            let departure_wait =
                cluster_departure_wait(shutdown_budget, elapsed_since_drain_start());
            if !departure_wait.is_zero() {
                tokio::time::sleep(departure_wait).await;
            }
        }

        #[cfg(feature = "iroh")]
        if let Some(node) = iroh_node {
            iroh_shutdown.cancel();
            let _ = tokio::time::timeout(crate::iroh::CLOSE_BUDGET, node.close()).await;
        }

        // Phase 7: `on_shutdown` hooks get what remains of the budget. They run
        // LIFO, so app hooks run before the plugin hooks registered earlier.
        let hook_budget = shutdown_budget.saturating_sub(elapsed_since_drain_start());
        run_shutdown_hooks_with_timeout(&shutdown_hooks, hook_budget, hook_budget).await;
        // The managed-Postgres hook may have been budgeted away. Stopping again is
        // a no-op, and a foreground run has no CLI reaper to stop it.
        #[cfg(feature = "managed-pg")]
        crate::managed_pg::emergency_stop_async().await;

        // axum does not unlink the Unix socket. Only remove it if it is still the
        // one we bound: a successor that rebound the path has a different inode.
        #[cfg(unix)]
        if let Some((path, dev, ino)) = &unix_socket_cleanup {
            use std::os::unix::fs::MetadataExt;
            let still_ours =
                std::fs::metadata(path).is_ok_and(|m| m.dev() == *dev && m.ino() == *ino);
            if still_ours {
                let _ = std::fs::remove_file(path);
            }
        }
        #[cfg(not(unix))]
        let _ = &unix_socket_cleanup;

        tracing::info!(exit_code = 0, "shutdown: all phases completed cleanly");
    }
}
