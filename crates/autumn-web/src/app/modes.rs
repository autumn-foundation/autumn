//! One-shot run modes: static build, dumps, exports, migrate-only, retention, data capsule, one-off tasks and replay.

#[cfg(feature = "db")]
use std::sync::Arc;

use tracing::Instrument as _;

use crate::state::AppState;

use super::boot::{
    dump_jobs_manifest, finalize_event_bus, initialize_job_runtime, run_state_initializers,
};
#[cfg(feature = "db")]
use super::database::apply_pending_or_exit;
#[cfg(feature = "db")]
use super::database::{
    RepositoryCommitHookQueueMigrationMode, apply_replica_migration_readiness,
    configure_replica_migration_check, control_is_only_database, control_sets, control_takes,
    migration_sets_for_disambiguation, migrations_with_repository_framework_migrations,
    setup_database, shard_sets,
};
#[cfg(feature = "sqlite")]
use super::database::{
    apply_pending_sqlite_or_exit, migrate_fleet_or_exit, sqlite_sharding_unsupported_guard,
    start_fleet_runtime,
};
use super::lifecycle::run_shutdown_hooks;
#[cfg(feature = "acme")]
use super::listeners::install_custom_domain_retention_pruner;
#[cfg(feature = "reporting")]
use super::modes_env::force_offline_replay_config;
#[cfg(all(feature = "reporting", feature = "db"))]
use super::modes_env::replay_database_topology;
#[cfg(feature = "db")]
#[cfg(feature = "gdpr")]
use super::modes_env::verify_database_parts;
use super::modes_env::{
    AgentExposure, BUILD_STATIC_ALLOW_EMPTY_ENV, RETENTION_DRY_RUN_JSON_PREFIX,
    agent_authority_route_summary, clear_stale_static_output, exit_stop_managed_pg,
    is_dump_plugin_contract_mode, is_dump_security_mode, no_static_routes_exit_code,
    one_off_task_args_from_env, print_available_one_off_tasks,
};
#[cfg(feature = "gdpr")]
use super::modes_env::{
    DATA_CAPSULE_PATH_ENV, DATA_CAPSULE_SUBJECT_ENV, DataCapsuleMode, emit_data_capsule_report,
};
#[cfg(feature = "data-retention")]
use super::modes_env::{
    FRAMEWORK_RETENTION_FORCE_ENV, FRAMEWORK_RETENTION_JSON_PREFIX, FrameworkRetentionMode,
    framework_purge_refusal, framework_retention_dataset_from_env,
};
#[cfg(feature = "graph")]
use super::modes_env::{
    GraphSurface, graph_fleet_routes, graph_mounted_routes, graph_worker_mounted_routes,
};
#[cfg(feature = "db")]
use super::modes_env::{merge_and_validate_task_names, retention_dry_run_model_filter_from_env};
#[cfg(all(feature = "embed-assets", feature = "i18n"))]
use super::preflight::embedded_i18n_bundle;
#[cfg(feature = "openapi")]
use super::preflight::load_config_only;
#[cfg(feature = "embed-assets")]
use super::preflight::register_embedded_static_dir;
#[cfg(feature = "graph")]
use super::preflight::try_load_config;
#[cfg(feature = "storage")]
use super::preflight::{StorageBootstrap, preflight_storage};
use super::preflight::{exclude_static_routes_from_locale_prefix, sitemap_locale_config};
use super::preflight::{
    fail_fast_on_invalid_session_config, fail_fast_on_invalid_signing_secret,
    fail_fast_on_invalid_trusted_hosts, fail_fast_on_missing_encryption_keys,
    install_webhook_registry, load_config_and_telemetry,
};
#[cfg(feature = "i18n")]
use super::preflight::{install_i18n_bundle_layer, resolve_i18n_bundle};
use super::scheduler::run_startup_hooks;
#[cfg(feature = "maud")]
use super::state::install_story_registry;
use super::state::{build_state, project_dir};
#[cfg(feature = "mail")]
use super::validation::apply_mail_builder_overrides;
#[cfg(feature = "openapi")]
use super::validation::{ExportPreflight, export_preflight, merge_framework_scheduled_tasks};
#[cfg(feature = "openapi")]
use super::validation::{
    validate_config_preconditions, validate_pre_router_preconditions,
    validate_repository_policies_registered,
};
use super::{AppBuilder, RegisteredApiVersions, omitted_router_count};

impl AppBuilder {
    /// Render all registered static routes to `dist/` and exit.
    ///
    /// Triggered when `AUTUMN_BUILD_STATIC=1` is set (by `autumn build`).
    /// Builds the Axum router, renders each static route through it, and
    /// writes HTML + manifest to the `dist/` directory.
    #[allow(clippy::too_many_lines)]
    pub(super) async fn run_build_mode(self) {
        let Self {
            routes,
            api_versions,
            route_sources: _,
            current_plugin: _,
            current_group: _,
            tasks: _,
            one_off_tasks: _,
            jobs: _,
            listeners,
            #[cfg(feature = "db")]
                outbox_handlers: _,
            static_metas,
            exception_filters: _,
            scoped_groups,
            merge_routers: _,
            merge_router_groups: _,
            nest_routers: _,
            nest_router_groups: _,
            custom_layers,
            static_gate_layers: _,
            startup_hooks: _,
            background,
            state_initializers,
            shutdown_hooks: _,
            extensions: _,
            registered_plugins: _,
            plugin_contracts: _,
            plugin_config_roots,
            #[cfg(feature = "maud")]
                error_page_renderer: _,
            #[cfg(feature = "db")]
                migrations: _,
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
                alert_channels: _,
            #[cfg(feature = "openapi")]
            openapi,
            #[cfg(feature = "mcp")]
                mcp: _,
            #[cfg(feature = "webmcp")]
                webmcp: _,
            audit_logger: _,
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
            declared_routes: _,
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
                inbound_mail_router: _,
        } = self;

        let _ = &api_versions;
        let _ = &metrics_sources;
        let _ = &health_indicators;
        let all_routes = routes;

        let (mut config, telemetry_guard) = load_config_and_telemetry(
            config_loader_factory,
            telemetry_provider,
            plugin_config_roots,
        )
        .await;

        #[cfg(feature = "mail")]
        apply_mail_builder_overrides(&mut config, mount_unsubscribe_endpoint);
        if idempotency_enabled {
            let env_disabled = std::env::var("AUTUMN_IDEMPOTENCY__ENABLED")
                .is_ok_and(|v| matches!(v.to_lowercase().as_str(), "false" | "0" | "no" | "off"));
            // The builder default yields to an explicit `enabled = false` in the
            // env var or the config file.
            if !env_disabled && config.idempotency.enabled != Some(false) {
                config.idempotency.enabled = Some(true);
            }
        }

        // Register the embedded `static/` tree before the router is built, so
        // `/static/*` and `asset_url()` resolve against the embedded manifest.
        // Embedded locales win over disk auto-loading when no bundle was given.
        #[cfg(feature = "embed-assets")]
        register_embedded_static_dir(embedded_static);

        #[cfg(all(feature = "embed-assets", feature = "i18n"))]
        let i18n_bundle = embedded_i18n_bundle(i18n_bundle, embedded_locales, &config);

        #[cfg(feature = "i18n")]
        let i18n_bundle =
            resolve_i18n_bundle(i18n_bundle, i18n_auto_load, &config, &crate::config::OsEnv);

        // Snapshot the docs before `all_routes` moves into the router. Scoped groups
        // get their prefixed paths so dist/openapi.json matches the runtime spec.
        #[cfg(feature = "openapi")]
        let api_docs_snapshot: Vec<crate::openapi::ApiDoc> = {
            let mut docs: Vec<crate::openapi::ApiDoc> = all_routes
                .iter()
                .map(|r| {
                    let mut doc = r.api_doc.clone();
                    doc.api_version = r.api_version;
                    doc.sunset_opt_out = r.sunset_opt_out;
                    doc
                })
                .collect();
            for group in &scoped_groups {
                // Same normalization as the runtime OpenAPI builder: `join_nested_path`
                // handles trailing slashes, and prefix path params join the operation's.
                let prefix_params = crate::router::extract_path_params(&group.prefix);
                for route in &group.routes {
                    let mut doc = route.api_doc.clone();
                    doc.api_version = route.api_version;
                    doc.sunset_opt_out = route.sunset_opt_out;
                    let full = crate::router::join_nested_path(&group.prefix, route.api_doc.path);
                    doc.path = Box::leak(full.into_boxed_str());
                    if !prefix_params.is_empty() {
                        let mut merged: Vec<&'static str> = prefix_params
                            .iter()
                            .map(|p| &*Box::leak(p.clone().into_boxed_str()))
                            .collect();
                        merged.extend_from_slice(doc.path_params);
                        doc.path_params = Box::leak(merged.into_boxed_slice());
                    }
                    docs.push(doc);
                }
            }
            docs
        };

        if static_metas.is_empty() {
            let allow_empty = std::env::var(BUILD_STATIC_ALLOW_EMPTY_ENV).as_deref() == Ok("1");
            if allow_empty {
                let dist_dir = project_dir("dist", &crate::config::OsEnv);
                if let Err(error) = clear_stale_static_output(&dist_dir) {
                    eprintln!("Failed to remove stale {}: {error}", dist_dir.display());
                    std::process::exit(1);
                }
                eprintln!("No static routes registered. Nothing to render.");
            } else {
                eprintln!("No static routes registered. Nothing to build.");
                eprintln!("Hint: use .static_routes(static_routes![...]) on your AppBuilder.");
            }
            std::process::exit(no_static_routes_exit_code(allow_empty));
        }

        // Same checks as `run()`, so a static build fails before it runs migrations.
        fail_fast_on_invalid_session_config(&config, session_store.is_some());
        fail_fast_on_invalid_signing_secret(&config);
        fail_fast_on_missing_encryption_keys(&config);
        fail_fast_on_invalid_trusted_hosts(&config);

        // Static routes can read presigned URLs from `BlobStoreState` while
        // pre-rendering, so preflight storage as `run()` does. A store from
        // `.with_blob_store()` skips the config-driven setup.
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

        #[cfg(feature = "db")]
        let database = setup_database(
            &config,
            vec![],
            pool_provider_factory,
            shard_provider_factory,
            shard_router,
            directory_shard_router,
            RepositoryCommitHookQueueMigrationMode::StaticBuild,
        )
        .await
        .unwrap_or_else(|e| {
            eprintln!("{e}");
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

        let mut state = build_state(
            &config,
            #[cfg(feature = "db")]
            pool.as_ref(),
            #[cfg(feature = "db")]
            shards,
            #[cfg(feature = "ws")]
            channels_backend,
        );
        if let Some(buf) = telemetry_guard.log_buffer.clone() {
            state.insert_extension(buf);
        }
        // Lets `PUT /actuator/loggers/{name}` change the running subscriber,
        // not just an in-memory map (#1044).
        if let Some(handle) = telemetry_guard.filter_reload.clone() {
            state.log_levels().attach_reload_handle(handle);
        }
        state.insert_extension(RegisteredApiVersions(api_versions.clone()));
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
        #[cfg(feature = "error-reporting")]
        if !error_reporters.is_empty() {
            state.insert_extension(crate::reporting::RegisteredReporters(error_reporters));
        }
        #[cfg(feature = "mail")]
        if let Some(handle) = suppression_store {
            state.insert_extension(handle);
        }
        #[cfg(feature = "mail")]
        if let Some(handle) = mail_suppression_store {
            state.insert_extension(handle);
        }
        // A static build never calls `deliver_later`. `false` skips the durable guard
        // and the queue factory, which may open Redis connections unavailable here.
        // The Mailer is still installed so static routes can `send` immediately.
        #[cfg(feature = "mail")]
        crate::mail::install_mailer_with_factory(
            &state,
            &config.mail,
            mail_delivery_queue_factory,
            false,
        )
        .unwrap_or_else(|error| {
            eprintln!("Failed to configure mailer: {error}");
            exit_stop_managed_pg();
            std::process::exit(1);
        });
        #[cfg(feature = "mail")]
        state.insert_extension(crate::mail::MailPreviewRegistry::new(mail_previews));
        #[cfg(feature = "maud")]
        install_story_registry(&state, story_gallery);
        // `build_state` starts probes pending, and build mode has no startup phase
        // to clear them, so swap in the default, already-started state.
        state.fields_mut().probes = crate::probe::ProbeState::default();
        state.apply_health_config(&config.health);

        // As in `run()`: static routes can carry `#[authorize]` checks or
        // `#[repository(policy, scope)]` endpoints, which fail the build with
        // "no policy/scope registered" if these are not applied.
        for register in policy_registrations {
            register(state.policy_registry());
        }

        #[cfg(feature = "i18n")]
        let custom_layers =
            install_i18n_bundle_layer(custom_layers, &state, i18n_bundle, &config.i18n);

        // Render through the pre-layer router, as ISR regeneration does (#2405), so
        // the recorded Content-Type and body are the handler's own. The serve path
        // applies the drained layers at request time; recording post-layer output
        // would apply them twice, and ISR's type guard would refuse to regenerate a
        // route behind a Content-Type-rewriting layer. The drained set is dropped:
        // this process exits after rendering.
        let (custom_layers, _drained) =
            crate::router::partition_custom_layers_for_static_render(custom_layers);

        // Keep the serving router so static generation reaches the same
        // `/_blobs/...` routes as the server.
        #[cfg(feature = "storage")]
        let storage_router = storage_bootstrap.and_then(|b| b.install(&state));
        install_webhook_registry(&state, &config);
        run_state_initializers(state_initializers, &state);
        crate::cost::install(&state, &config);
        // No job runtime here, so only sync listeners are registered. Dropping the
        // durable ones makes publishing their event a no-op instead of a
        // "job runtime not initialized" error.
        let sync_listeners: Vec<_> = listeners
            .into_iter()
            .filter(|listener| listener.mode == crate::events::DispatchMode::Sync)
            .collect();
        finalize_event_bus(sync_listeners, &mut Vec::new(), &state);

        #[cfg_attr(not(feature = "storage"), allow(unused_mut))]
        let mut merge_routers: Vec<axum::Router<AppState>> = Vec::new();
        #[cfg(feature = "storage")]
        if let Some(router) = storage_router {
            merge_routers.push(router);
        }
        // Static routes are pre-rendered at their unprefixed path, so they stay
        // out of locale-prefix routing (#1251).
        exclude_static_routes_from_locale_prefix(&mut config, &static_metas);
        // `build_state` snapshotted the config before that mutation; refresh it so
        // `tenancy_middleware` sees the excluded static routes.
        state.insert_extension(config.clone());
        state.insert_extension(crate::aeo::RegisteredAgentSkills(agent_skills));
        state.insert_extension(commerce_docs);
        // The build writes `dist/openapi.json` at the site root, whatever path the
        // runtime serves it on, and writes no Swagger UI. The agent documents list it.
        #[cfg(feature = "openapi")]
        let static_openapi = openapi
            .clone()
            .map(|api| api.openapi_json_path("/openapi.json").swagger_ui_path(None));
        // The router below always mounts the spec, so the census sees the runtime
        // gate open.
        #[cfg(all(feature = "openapi", feature = "graph"))]
        let census_config = {
            let mut census = config.clone();
            census.openapi_runtime.enabled = true;
            census
        };
        #[cfg(all(not(feature = "openapi"), feature = "graph"))]
        let census_config = config.clone();
        // Published before the router is built so `/actuator/graph` answers from the
        // first request (#1747).
        #[cfg(feature = "graph")]
        crate::graph::install(
            &state,
            crate::graph::manifest::audit(
                &graph_mounted_routes(
                    &all_routes,
                    &scoped_groups,
                    &[],
                    &census_config,
                    #[cfg(feature = "openapi")]
                    static_openapi.as_ref(),
                ),
                // The router below has no nest mounts or declared plugin routes, so
                // the merge count is the whole opaque surface.
                omitted_router_count(merge_routers.len(), std::iter::empty::<&str>(), &[]),
            )
            .with_background_tasks(crate::background::graph_entries(&background, &config)),
        );
        #[cfg(not(feature = "graph"))]
        let _ = &background;
        // The router build installs the AEO site in the state's shared
        // extensions; the agent documents below read its home `Link`s.
        let aeo_state = state.clone();
        let router = crate::router::try_build_router_inner(
            all_routes,
            &config,
            state,
            crate::router::RouterContext {
                exception_filters: Vec::new(),
                scoped_groups,
                merge_routers,
                nest_routers: Vec::new(),
                declared_routes: Vec::new(),
                custom_layers,
                static_gate_layers: Vec::new(),
                #[cfg(feature = "maud")]
                error_page_renderer: None,
                // Honors `with_session_store(...)`: an app that swaps in a store to
                // avoid Redis at build time must not fall back to the config backend.
                session_store,
                #[cfg(feature = "openapi")]
                openapi: static_openapi,
                #[cfg(feature = "mcp")]
                mcp: None,
                #[cfg(feature = "webmcp")]
                webmcp: None,
            },
        )
        .unwrap_or_else(|error| {
            eprintln!("Failed to build router: {error}");
            exit_stop_managed_pg();
            std::process::exit(1);
        });

        let env = crate::config::OsEnv;
        let dist_dir = project_dir("dist", &env);

        eprintln!("Building {} static route(s)...", static_metas.len());

        match crate::static_gen::render_static_routes(router.clone(), &static_metas, &dist_dir)
            .await
        {
            Ok(()) => {
                eprintln!(
                    "\n  \u{2713} Static build complete \u{2192} {}",
                    dist_dir.display()
                );
            }
            Err(e) => {
                eprintln!("\n  \u{2717} Static build failed: {e}");
                exit_stop_managed_pg();
                std::process::exit(1);
            }
        }

        // Agent documents (llms.txt, skills, ARD, ...). Their URLs are
        // absolute, so they need `[seo] base_url`.
        if config.aeo.enabled {
            let home_links = aeo_state
                .extension::<crate::aeo::AeoSite>()
                .map(|site| site.negotiate.home_links.clone())
                .unwrap_or_default();
            match crate::aeo::write_static_documents(
                router,
                config.seo.base_url.as_deref(),
                &home_links,
                &dist_dir,
            )
            .await
            {
                Ok(paths) => {
                    for path in paths {
                        eprintln!("  \u{2713} AEO: {path} written");
                    }
                    if config.seo.base_url.is_none() {
                        eprintln!(
                            "  \u{2139} AEO: set [seo] base_url to write the agent documents"
                        );
                    }
                }
                Err(e) => eprintln!("  \u{26A0} Failed to write the agent documents: {e}"),
            }
        }

        #[cfg(feature = "openapi")]
        if let Some(mut openapi_config) = openapi {
            openapi_config.api_versions = api_versions;
            let openapi_config =
                openapi_config.session_cookie_name(config.session.cookie_name.clone());
            let docs: Vec<&crate::openapi::ApiDoc> = api_docs_snapshot.iter().collect();
            let spec = crate::openapi::generate_spec(&openapi_config, &docs);
            let written = crate::openapi::write_openapi_spec_to_dist(&spec, &dist_dir)
                .and_then(|()| crate::aeo::commerce::write_mpp_spec(&spec, &config, &dist_dir));
            match written {
                Ok(()) => {
                    eprintln!(
                        "  \u{2713} OpenAPI spec written \u{2192} {}/openapi.json",
                        dist_dir.display()
                    );
                }
                Err(e) => {
                    eprintln!("  \u{26A0} Failed to write OpenAPI spec: {e}");
                }
            }
        }

        // robots.txt and sitemap.xml are written when SEO is configured, dynamic
        // sources exist, or AEO is on. A file a custom `#[static_get]` route already
        // rendered is never overwritten.
        if !seo_sources.is_empty() || crate::seo::has_seo_config(&config.seo) || config.aeo.enabled
        {
            let seo_cfg = &config.seo;
            let raw_profile = config.profile.as_deref().unwrap_or("dev");
            // With AEO alone the file is AEO's: classify profiles as the server's
            // AEO `robots.txt` does, so a custom production profile does not ship
            // `Disallow: /`.
            let aeo_only = seo_sources.is_empty() && !crate::seo::has_seo_config(seo_cfg);
            let profile = if aeo_only {
                crate::aeo::robots_profile(&config)
            } else {
                crate::seo::effective_seo_profile(raw_profile, seo_cfg.robots.allow_all)
            };
            // A `seo(robots = "noindex")` route stays out of sitemap.xml (#1182).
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
            let robots_path = dist_dir.join("robots.txt");
            let sitemap_path = dist_dir.join("sitemap.xml");
            if robots_path.exists() {
                eprintln!(
                    "  \u{2713} SEO: robots.txt already present (custom static route), skipping"
                );
            } else {
                match tokio::fs::write(&robots_path, robots_body).await {
                    Ok(()) => eprintln!(
                        "  \u{2713} SEO: robots.txt written \u{2192} {}",
                        robots_path.display()
                    ),
                    Err(e) => eprintln!("  \u{26A0} Failed to write robots.txt: {e}"),
                }
            }
            if sitemap_path.exists() {
                eprintln!(
                    "  \u{2713} SEO: sitemap.xml already present (custom static route), skipping"
                );
            } else {
                match tokio::fs::write(&sitemap_path, sitemap_body).await {
                    Ok(()) => eprintln!(
                        "  \u{2713} SEO: sitemap.xml written \u{2192} {}",
                        sitemap_path.display()
                    ),
                    Err(e) => eprintln!("  \u{26A0} Failed to write sitemap.xml: {e}"),
                }
            }
        }

        // Build mode discards `on_shutdown` hooks, so stop the managed Postgres that
        // `setup_database` may have started, or a successful build leaks it.
        #[cfg(feature = "managed-pg")]
        crate::managed_pg::emergency_stop_async().await;
    }

    #[cfg(feature = "graph")]
    /// Dump the application's architecture graph as JSON and exit.
    ///
    /// Triggered when `AUTUMN_DUMP_GRAPH=1` is set (by `autumn graph`).
    /// Does not connect to a database or bind a TCP port.
    pub(super) async fn run_dump_graph_mode(self) {
        let surface = self.dump_graph_surface().await;
        crate::graph::manifest::print_manifest_dump(
            &crate::graph::manifest::audit_for_fleet(
                &surface.mounted,
                &surface.elsewhere,
                surface.opaque,
            )
            .with_background_tasks(surface.background),
        );
    }

    #[cfg(feature = "graph")]
    /// The served surface the graph dump joins against.
    ///
    /// The framework's mounts depend on configuration, so this reads the app's
    /// own config through the builder's loader and plugin roots, as normal
    /// startup does. It starts no telemetry and opens no database. A config
    /// that fails to load falls back to defaults, so the graph still dumps.
    /// A worker role gets the worker census, as at runtime. A role with
    /// `mount` gets only its route groups (#3544).
    pub(super) async fn dump_graph_surface(mut self) -> GraphSurface {
        let config = match try_load_config(
            self.config_loader_factory.take(),
            std::mem::take(&mut self.plugin_config_roots),
        )
        .await
        {
            Ok(config) => config,
            Err(error) => {
                // Stdout carries the graph, so the warning goes to stderr.
                eprintln!("warning: config failed to load, graph uses defaults: {error}");
                crate::config::AutumnConfig::default()
            }
        };
        let role = config
            .resolve_role()
            .unwrap_or_else(|_| crate::config::Role::from(crate::config::ProcessRole::Combined));
        // Doctor and the graph do not boot, so warn here on a bad
        // `[roles] capabilities` key (#3545). Stdout carries the graph.
        match self.background.validate_roles(&config, role.name()) {
            Ok(warnings) => {
                for warning in warnings {
                    eprintln!("warning: {warning}");
                }
            }
            Err(error) => eprintln!("warning: the boot of this role fails: {error}"),
        }
        let background = crate::background::graph_entries(&self.background, &config);
        let elsewhere = graph_fleet_routes(
            &self.routes,
            &self.scoped_groups,
            &self.declared_routes,
            &config,
            &role,
        );
        if !role.serves_http() {
            return GraphSurface {
                mounted: graph_worker_mounted_routes(&config),
                elsewhere,
                opaque: 0,
                background,
            };
        }
        if let Err(error) = self.retain_mounted_groups(&role) {
            eprintln!("\u{2717} Cannot dump the graph for an app that cannot start: {error}");
            std::process::exit(1);
        }
        let opaque = self.graph_opaque_router_count();
        let mounted = graph_mounted_routes(
            &self.routes,
            &self.scoped_groups,
            &self.declared_routes,
            &config,
            #[cfg(feature = "openapi")]
            self.openapi.as_ref(),
        );
        GraphSurface {
            mounted,
            elsewhere,
            opaque,
            background,
        }
    }

    #[cfg(feature = "graph")]
    /// Raw `merge`/`nest` routers whose endpoints the graph cannot enumerate.
    ///
    /// The same count `autumn routes audit` hard-fails its coverage gate on
    /// (`omitted_router_count`), so the graph and the route audit cannot
    /// disagree about how much of the served surface is opaque.
    fn graph_opaque_router_count(&self) -> usize {
        omitted_router_count(
            self.merge_routers.len(),
            self.nest_routers.iter().map(|(prefix, _)| prefix.as_str()),
            &self.declared_routes,
        )
    }

    /// Dump the agent-authority manifest as one marker-prefixed JSON line and
    /// exit.
    ///
    /// Triggered when `AUTUMN_DUMP_AGENT_AUTHORITY=1` is set (by `autumn agents
    /// manifest`). Takes `&self` rather than consuming the builder: it reads
    /// the route table and the audit-sink status and touches nothing else, so
    /// there is no database to open and no port to bind.
    pub(super) fn run_dump_agent_authority_mode(&self) {
        // Whether agent invocations are recorded anywhere is a property of the
        // deployment, not of any grant, so it belongs in the document (#1691).
        let audit_sink_configured = self
            .audit_logger
            .as_ref()
            .is_some_and(|logger| logger.is_enabled());
        // Without the whole-API MCP hatch, every route `expose_all_as_mcp()`
        // exposes would be missing from the document.
        #[cfg(feature = "mcp")]
        let expose_all = self.mcp.as_ref().is_some_and(|rt| rt.expose_all);
        #[cfg(not(feature = "mcp"))]
        let expose_all = false;
        // A WebMCP tool runs in the user's own session, so the document lists
        // it apart from the `/mcp` tools.
        #[cfg(feature = "webmcp")]
        let webmcp_expose_all = self.webmcp.is_some_and(|rt| rt.expose_all);
        #[cfg(not(feature = "webmcp"))]
        let webmcp_expose_all = false;
        let exposure = AgentExposure {
            mcp_expose_all: expose_all,
            webmcp_expose_all,
        };
        // A scoped group's prefix is applied at mount time, so its children's
        // `Route` paths lack it. Passing them through would record `/items` for
        // a tool called at `/api/v1/items`, and a scope rename would show no drift.
        let mut routes: Vec<crate::agent_authority::manifest::RouteSummary> = self
            .routes
            .iter()
            .map(|route| agent_authority_route_summary(route, None, exposure))
            .chain(self.scoped_groups.iter().flat_map(|group| {
                group.routes.iter().map(move |route| {
                    agent_authority_route_summary(route, Some(&group.prefix), exposure)
                })
            }))
            .collect();
        // The projector keeps the first route per tool name; so does this.
        crate::agent_authority::manifest::dedupe_mcp_tool_names(&mut routes);
        crate::agent_authority::manifest::print_manifest_dump(
            &crate::agent_authority::manifest::build(&routes, audit_sink_configured),
        );
    }

    /// Dump the application's route listing as JSON and exit.
    ///
    /// Triggered when `AUTUMN_DUMP_ROUTES=1` is set (by `autumn routes`).
    /// Exits with code 0 on success, code 1 on JSON serialization failure.
    /// Does not connect to a database or bind a TCP port.
    #[allow(clippy::too_many_lines)]
    pub(super) async fn run_dump_routes_mode(self) {
        let Self {
            routes,
            api_versions,
            route_sources,
            scoped_groups,
            merge_routers,
            nest_routers,
            declared_routes,
            config_loader_factory,
            telemetry_provider,
            #[cfg(feature = "openapi")]
            openapi,
            plugin_config_roots,
            plugin_contracts,
            ..
        } = self;

        let registered_versions: std::collections::HashSet<&str> =
            api_versions.iter().map(|av| av.version.as_str()).collect();

        for route in &routes {
            if let Some(ver) = route
                .api_version
                .filter(|ver| !registered_versions.contains(*ver))
            {
                eprintln!(
                    "Failed to build router: route '{}' uses unregistered API version '{}'",
                    route.name, ver
                );
                std::process::exit(1);
            }
        }

        for group in &scoped_groups {
            for route in &group.routes {
                if let Some(ver) = route
                    .api_version
                    .filter(|ver| !registered_versions.contains(*ver))
                {
                    eprintln!(
                        "Failed to build router: route '{}' uses unregistered API version '{}'",
                        route.name, ver
                    );
                    std::process::exit(1);
                }
            }
        }

        // Raw `.merge()`/`.nest()` routers cannot be enumerated, so they are
        // omitted from the listing and hard-fail `autumn routes audit`: their
        // auth posture cannot be proven. A `.nest()` whose endpoints were declared
        // through `declare_plugin_routes` is in `declared_routes` and does not count.
        let hidden = omitted_router_count(
            merge_routers.len(),
            nest_routers.iter().map(|(prefix, _)| prefix.as_str()),
            &declared_routes,
        );
        if hidden > 0 {
            eprintln!(
                "[autumn routes] warning: {hidden} raw router(s) added via \
                 .merge()/.nest() are not enumerable and are omitted from this listing"
            );
            // Read by `autumn routes audit` to hard-fail its coverage gate.
            eprintln!(
                "{marker}{hidden}",
                marker = crate::route_listing::OMITTED_ROUTES_MARKER
            );
        }

        let (config, _telemetry_guard) = load_config_and_telemetry(
            config_loader_factory,
            telemetry_provider,
            plugin_config_roots,
        )
        .await;

        // The resolved security config (CSRF, security headers) for the audit
        // manifest. Only `autumn routes audit` asks for it, and it goes to stderr
        // so the routes JSON on stdout stays byte-compatible.
        if is_dump_security_mode() {
            let security = crate::route_listing::SecurityDump::from_config(&config);
            match serde_json::to_string(&security) {
                Ok(json) => eprintln!(
                    "{marker}{json}",
                    marker = crate::route_listing::SECURITY_CONFIG_MARKER
                ),
                Err(e) => eprintln!("Failed to serialize security config: {e}"),
            }
        }

        // Emitted even when empty: `autumn plugin-check` tells "declares no
        // contracts" from "predates the marker" by whether the line is present.
        if is_dump_plugin_contract_mode() {
            match serde_json::to_string(&plugin_contracts) {
                Ok(json) => eprintln!(
                    "{marker}{json}",
                    marker = crate::plugin_contract::PLUGIN_CONTRACT_MARKER
                ),
                Err(e) => eprintln!("Failed to serialize plugin contracts: {e}"),
            }
        }

        let mut infos = match crate::route_listing::collect_route_infos(
            &routes,
            &route_sources,
            &scoped_groups,
            &api_versions,
        ) {
            Ok(infos) => infos,
            Err(e) => {
                eprintln!("Failed to build router: {e}");
                std::process::exit(1);
            }
        };
        infos.extend(declared_routes);
        crate::route_listing::append_framework_routes(&mut infos, &config);
        #[cfg(feature = "openapi")]
        if let Some(ref oa) = openapi {
            crate::route_listing::append_openapi_routes(&mut infos, oa);
        }
        crate::route_listing::sort_route_infos(&mut infos);

        let json = serde_json::to_string_pretty(&infos).unwrap_or_else(|e| {
            eprintln!("Failed to serialize route listing: {e}");
            std::process::exit(1);
        });
        println!("{json}");
        std::process::exit(0);
    }

    /// Dump the generated `OpenAPI` document as JSON and exit.
    ///
    /// Triggered when `AUTUMN_DUMP_OPENAPI=1` is set (by
    /// `autumn openapi export`). Does not connect to a database or bind a TCP
    /// port.
    ///
    /// The document is built through the exact same pair the `/openapi.json`
    /// route uses — [`crate::router::collect_openapi_docs`] then the spec
    /// generator — so an exported spec and a served one cannot drift. Config is
    /// loaded the same way a normal boot loads it, because the session cookie
    /// name feeds the `SessionAuth` security scheme.
    ///
    /// Like the served route this evaluates deprecation/sunset state against
    /// the current instant ([`crate::openapi::generate_spec`] passes the
    /// ambient wall clock), so an export is reproducible except across a declared
    /// deprecation or sunset date — which is a real contract change a `--check`
    /// diff should surface, not noise to suppress.
    ///
    /// Exits 0 on success, 1 on serialization failure, and 2 when the app has
    /// no spec to emit (reported on the
    /// [`OPENAPI_UNAVAILABLE_MARKER`](crate::openapi::OPENAPI_UNAVAILABLE_MARKER)
    /// protocol).
    #[cfg(feature = "openapi")]
    pub(super) async fn run_dump_openapi_mode(self) {
        match self.openapi_export().await {
            Ok(json) => {
                println!("{json}");
                std::process::exit(0);
            }
            Err((code, message)) => {
                eprintln!("{message}");
                std::process::exit(code);
            }
        }
    }

    /// The `OpenAPI` document [`run_dump_openapi_mode`](Self::run_dump_openapi_mode)
    /// prints, or the exit code and message it stops with.
    #[cfg(feature = "openapi")]
    #[allow(
        clippy::too_many_lines,
        reason = "the export runs the serving path's checks in its order; splitting it hides the order"
    )]
    pub(super) async fn openapi_export(self) -> Result<String, (i32, String)> {
        let Self {
            mut routes,
            mut route_sources,
            mut scoped_groups,
            api_versions,
            openapi,
            config_loader_factory,
            plugin_config_roots,
            mut merge_routers,
            mut merge_router_groups,
            mut nest_routers,
            mut nest_router_groups,
            mut declared_routes,
            #[cfg(feature = "mcp")]
            mcp,
            #[cfg(feature = "mail")]
            mount_unsubscribe_endpoint,
            policy_registrations,
            tasks,
            ..
        } = self;

        let Some(openapi_config) = openapi else {
            return Err((
                2,
                format!(
                    "{marker}{reason}",
                    marker = crate::openapi::OPENAPI_UNAVAILABLE_MARKER,
                    reason = crate::openapi::OPENAPI_UNAVAILABLE_UNCONFIGURED,
                ),
            ));
        };

        // Config only: `TelemetryProvider::init` can reach a collector or read
        // production credentials, and telemetry cannot affect the document, so
        // an export advertised as touching nothing must not run it.
        #[cfg_attr(
            not(feature = "mail"),
            expect(unused_mut, reason = "only `mail` mutates it")
        )]
        let mut config = load_config_only(config_loader_factory, plugin_config_roots).await;

        // Must precede the collision checks, as on the serving path: it decides
        // whether `/_autumn/unsubscribe` is claimed.
        #[cfg(feature = "mail")]
        apply_mail_builder_overrides(&mut config, mount_unsubscribe_endpoint);

        // Run the serving path's own checks, in its order, before emitting
        // anything. Skipping one lets `--check` pass for an app that cannot
        // start, and `generate_spec` keys operations by (path, method), so a
        // duplicate silently drops the earlier one. Each check calls the
        // router's own function, so the rules cannot drift.
        let tasks = merge_framework_scheduled_tasks(tasks, &config);
        if let Err(message) = validate_config_preconditions(&config, &tasks) {
            return Err((
                1,
                format!("\u{2717} Cannot export a spec for an app that cannot start: {message}"),
            ));
        }

        validate_pre_router_preconditions(&routes, &scoped_groups, &config);

        // The document of a role lists only the route groups it mounts
        // (#3544), as the served `/openapi.json` does.
        if let Ok(role) = config.resolve_role() {
            let retained = crate::route_group::MountTargets {
                routes: &mut routes,
                route_sources: &mut route_sources,
                scoped_groups: &mut scoped_groups,
                merge_routers: &mut merge_routers,
                merge_router_groups: &mut merge_router_groups,
                nest_routers: &mut nest_routers,
                nest_router_groups: &mut nest_router_groups,
                declared_routes: &mut declared_routes,
            }
            .retain(&role);
            if let Err(error) = retained {
                return Err((
                    1,
                    format!("\u{2717} Cannot export a spec for an app that cannot start: {error}"),
                ));
            }
        }

        // `.policy::<R, _>(...)` / `.scope::<R, _>(...)` are deferred closures the
        // serving path replays before checking that every
        // `#[repository(policy = X)]` route has an X registered. A throwaway
        // registry is enough: the check only reads it, and a real `AppState`
        // would open the database.
        let export_registry = crate::authorization::PolicyRegistry::default();
        for register in policy_registrations {
            register(&export_registry);
        }
        validate_repository_policies_registered(&routes, &scoped_groups, &export_registry, &config);

        let mcp_mount_path: Option<&str> = {
            #[cfg(feature = "mcp")]
            {
                mcp.as_ref().map(|rt| rt.mount_path.as_str())
            }
            #[cfg(not(feature = "mcp"))]
            {
                None
            }
        };
        if let Err(error) = export_preflight(&ExportPreflight {
            routes: &routes,
            scoped_groups: &scoped_groups,
            api_versions: &api_versions,
            openapi_config: &openapi_config,
            merge_routers: &merge_routers,
            nest_routers: &nest_routers,
            declared_routes: &declared_routes,
            config: &config,
            mcp_mount_path,
        }) {
            return Err((
                1,
                format!("\u{2717} Cannot export a spec for a router that cannot be built: {error}"),
            ));
        }

        let mut openapi_config = openapi_config;
        openapi_config.api_versions = api_versions;
        let openapi_config = openapi_config.session_cookie_name(config.session.cookie_name.clone());

        let docs = crate::router::collect_openapi_docs(&routes, &scoped_groups);
        let refs: Vec<&crate::openapi::ApiDoc> = docs.iter().collect();
        let spec = crate::openapi::generate_spec(&openapi_config, &refs);

        crate::aeo::commerce::spec_json_with_mpp(&spec, &config)
            .map_err(|e| (1, format!("Failed to serialize OpenAPI spec: {e}")))
    }

    /// Dump the effective drained-queue manifest as TOML and exit.
    ///
    /// Triggered when `AUTUMN_DUMP_JOBS=1` is set (by `autumn jobs manifest`).
    /// Emits a single top-level `queues = [...]` array — the configured
    /// `[jobs.queues]` set unioned with every `#[job(queue = "…")]`-declared
    /// queue, ordered highest priority first exactly as the runtime drains — so a
    /// topology-aware `autumn doctor` consumes the ground-truth set the app runs
    /// with. Does not connect to a database or bind a TCP port. Always exits 0.
    pub(super) async fn run_dump_jobs_mode(self) {
        let Self {
            jobs,
            listeners,
            background,
            config_loader_factory,
            telemetry_provider,
            plugin_config_roots,
            ..
        } = self;

        let (config, _telemetry_guard) = load_config_and_telemetry(
            config_loader_factory,
            telemetry_provider,
            plugin_config_roots,
        )
        .await;

        // Includes the synthesized durable-listener jobs, as at boot, and the
        // `default` queue they land on.
        let manifest =
            dump_jobs_manifest(&config.jobs.queues, jobs, listeners, &background.queues());
        print!("{manifest}");
        std::process::exit(0);
    }

    /// Dump registered one-off tasks as JSON and exit.
    ///
    /// Triggered by `AUTUMN_LIST_TASKS=1` from `autumn task --list`.
    pub(super) fn run_list_one_off_tasks_mode(self) {
        let Self { one_off_tasks, .. } = self;

        if let Err(error) = crate::task::validate_unique_one_off_task_names(&one_off_tasks) {
            eprintln!("Invalid task registration: {error}");
            std::process::exit(1);
        }

        let listing = crate::task::list_one_off_tasks(&one_off_tasks);
        let json = serde_json::to_string_pretty(&listing).unwrap_or_else(|error| {
            eprintln!("Failed to serialize task listing: {error}");
            std::process::exit(1);
        });
        println!("{json}");
        std::process::exit(0);
    }

    /// Apply pending embedded migrations and exit (the `AUTUMN_MIGRATE=1`
    /// one-shot), WITHOUT starting the HTTP server or binding a port.
    ///
    /// Reuses the exact applier the startup auto-migration path uses
    /// ([`run_pending_locked`](crate::migrate::run_pending_locked), the public
    /// wrapper over the same locked engine `auto_migrate` drives) and the same
    /// framework-migration fold ([`migrations_with_repository_framework_migrations`]),
    /// so the applied set matches a normal boot. Unlike that path it applies
    /// regardless of profile — the deploy invokes it explicitly — and it targets
    /// the writable primary(ies) only (control primary + each shard primary),
    /// exactly like `autumn migrate` / the deploy DB preflight; replicas are never
    /// migration targets. The framework-internal directory / shard-map guard
    /// tables are deliberately NOT applied here: the app applies them
    /// unconditionally at startup, so the candidate's own boot creates them.
    ///
    /// Exits 0 after applying (printing a redacted count — never a URL or secret)
    /// and 1 on the first failure, so a failed migration aborts the deploy before
    /// cutover with the old release still serving (AC-3).
    #[cfg(feature = "db")]
    #[allow(clippy::too_many_lines)]
    pub(super) async fn run_migrate_only_mode(self) {
        let Self {
            migrations,
            config_loader_factory,
            telemetry_provider,
            plugin_config_roots,
            ..
        } = self;

        // Loaded as a normal boot loads it, so env/profile resolution is identical.
        let (config, _telemetry_guard) = load_config_and_telemetry(
            config_loader_factory,
            telemetry_provider,
            plugin_config_roots,
        )
        .await;

        // The same fold as `setup_database`, so the applied set matches a boot.
        let migrations = Arc::new(migrations_with_repository_framework_migrations(
            migrations,
            crate::repository_commit_hooks::has_repository_commit_hook_descriptors(),
            crate::version_history::has_versioned_repository_descriptors(),
            crate::derivation::has_derivation_descriptors(),
            RepositoryCommitHookQueueMigrationMode::Runtime,
        ));
        #[cfg(feature = "sqlite")]
        let fleet_migrations = Arc::clone(&migrations);

        // Writable targets only: the control primary, then each shard primary.
        let control_url = config.database.effective_primary_url().map(str::to_owned);
        let lock_policy = crate::migrate::MigrationLockPolicy::from_config(&config.database);
        let shard_targets: Vec<(String, String)> = config
            .database
            .shards
            .iter()
            .map(|shard| (format!("shard:{}", shard.name), shard.primary_url.clone()))
            .collect();

        if migrations.is_empty() || (control_url.is_none() && shard_targets.is_empty()) {
            eprintln!(
                "autumn migrate: no database configured or no migrations registered — nothing to apply"
            );
            std::process::exit(0);
        }

        // Sharding is Postgres-only (#1614): a `sqlite:` control target with
        // shards, or any `sqlite:` shard, fails here with the same guard boot uses.
        #[cfg(feature = "sqlite")]
        {
            let sqlite_guard_shard_urls: Vec<&str> =
                shard_targets.iter().map(|(_, url)| url.as_str()).collect();
            if let Err(e) = sqlite_sharding_unsupported_guard(
                control_url.as_deref(),
                !shard_targets.is_empty(),
                &sqlite_guard_shard_urls,
            ) {
                eprintln!("autumn migrate: {e}");
                // `process::exit` skips `on_shutdown`/`Drop`; stop any managed
                // Postgres child first, mirroring `apply_pending_or_exit`.
                #[cfg(feature = "managed-pg")]
                crate::managed_pg::emergency_stop();
                std::process::exit(1);
            }
        }

        if let Some(conflict) = crate::migrate::schema_registration_conflict(&migrations) {
            eprintln!("autumn migrate: {conflict}");
            std::process::exit(1);
        }

        // Computed on the final set (after the fold), as `run_startup_migrations`
        // does, so a version collision resolves the same way on both paths
        // instead of one migration silently never applying. One map per side:
        // control-only and shard-only sets never share a database.
        let only_database = control_is_only_database(&config);
        let disambiguation_sets = migration_sets_for_disambiguation(
            &migrations,
            config.database.has_shards(),
            control_takes(only_database),
        );
        let disambiguated = crate::migrate::compute_migration_disambiguation(&disambiguation_sets);
        let shard_disambiguated =
            crate::migrate::compute_migration_disambiguation(&migration_sets_for_disambiguation(
                &migrations,
                config.database.has_shards(),
                crate::migrate::MigrationScope::reaches_shards,
            ));
        #[cfg(feature = "sqlite")]
        let sqlite_history_sets = crate::migrate::sqlite_collision_pairs(&disambiguation_sets);

        // The diesel harness and the advisory-lock poll block, so apply off the
        // Tokio worker threads. Each target's failure exits non-zero from inside.
        let applied_total = crate::time::spawn_blocking(move || {
            let mut total = 0_usize;
            if let Some(url) = &control_url {
                // SQLite is single-writer, so it applies with no advisory lock
                // (#1614). Sharding was rejected above, so it is unsharded here.
                #[cfg(feature = "sqlite")]
                let is_sqlite_control = crate::config::DatabaseBackend::detect(url)
                    == Some(crate::config::DatabaseBackend::Sqlite);
                #[cfg(not(feature = "sqlite"))]
                let is_sqlite_control = false;
                if is_sqlite_control {
                    // SQLite has no schemas. Refuse before anything writes.
                    #[cfg(feature = "sqlite")]
                    if let Some(schema) =
                        control_sets(&migrations, only_database).find_map(|(_, s)| s)
                    {
                        eprintln!(
                            "autumn migrate: a migration set targets the Postgres schema \
                             `{schema}`, but the database is SQLite, which has no schemas"
                        );
                        std::process::exit(1);
                    }
                    // A migration already applied under a version the map now
                    // substitutes has its record moved, so it does not run twice.
                    #[cfg(feature = "sqlite")]
                    if let Err(error) = crate::migrate::adopt_sqlite_collision_history(
                        url,
                        &sqlite_history_sets,
                        &disambiguated,
                    ) {
                        eprintln!(
                            "autumn migrate: could not move an already-applied migration's \
                             version record (target control): {error}"
                        );
                        std::process::exit(1);
                    }
                    #[cfg(feature = "sqlite")]
                    for (mig, _) in control_sets(&migrations, only_database) {
                        total += apply_pending_sqlite_or_exit(
                            url,
                            crate::migrate::DisambiguatedMigrations::new(mig, &disambiguated),
                            "control",
                        );
                    }
                } else {
                    for (mig, schema) in control_sets(&migrations, only_database) {
                        total += apply_pending_or_exit(
                            url,
                            crate::migrate::SchemaMigrations::new(
                                crate::migrate::DisambiguatedMigrations::new(mig, &disambiguated),
                                schema,
                            ),
                            "control",
                            lock_policy,
                        );
                    }
                }
            }
            // Shards hold tenant data, not the control-plane schema, so they skip
            // the control framework set. Every shard here is Postgres.
            for (label, url) in &shard_targets {
                for (mig, schema) in shard_sets(&migrations) {
                    total += apply_pending_or_exit(
                        url,
                        crate::migrate::SchemaMigrations::new(
                            crate::migrate::DisambiguatedMigrations::new(mig, &shard_disambiguated),
                            schema,
                        ),
                        label,
                        lock_policy,
                    );
                }
            }
            total
        })
        .await
        .unwrap_or_else(|error| {
            eprintln!("autumn migrate: migration task panicked: {error}");
            std::process::exit(1);
        });

        // A SQLite fleet (ADR 0019): every tenant / slot database on disk gets
        // the same non-control sets, so a boot that does not auto-apply finds
        // them current instead of refusing them.
        #[cfg(feature = "sqlite")]
        let applied_total = applied_total + migrate_fleet_or_exit(&config, fleet_migrations).await;

        eprintln!(
            "autumn migrate: applied {applied_total} pending migration(s); database is up to date"
        );
        std::process::exit(0);
    }

    /// The `AUTUMN_MIGRATE=1` one-shot on a build compiled WITHOUT database
    /// support: there is nothing to migrate, so report and exit 0 (never starting
    /// the server) so a DB-free app's deploy still runs the step harmlessly.
    #[cfg(not(feature = "db"))]
    #[allow(clippy::unused_async)]
    pub(super) async fn run_migrate_only_mode(self) {
        eprintln!("autumn migrate: this build has no database support — nothing to migrate");
        std::process::exit(0);
    }

    /// Count (never delete) the rows every registered
    /// `#[repository(..., retention(...))]` policy would sweep right now,
    /// print the report as JSON, and exit.
    ///
    /// Triggered by `AUTUMN_RETENTION_DRY_RUN=1` from `autumn retention
    /// --dry-run` (issue #1342). Boots just enough context to query the
    /// database — no HTTP listener, no job/mail/i18n machinery — mirroring
    /// `run_migrate_only_mode`'s minimal footprint.
    #[cfg(feature = "db")]
    pub(super) async fn run_retention_dry_run_mode(self) {
        let Self {
            tasks,
            migrations,
            config_loader_factory,
            telemetry_provider,
            plugin_config_roots,
            pool_provider_factory,
            shard_provider_factory,
            shard_router,
            directory_shard_router,
            #[cfg(feature = "ws")]
            channels_backend,
            ..
        } = self;

        let model_filter = retention_dry_run_model_filter_from_env();
        // Resolved before connecting: the descriptor set is compile-time, so no
        // policies, or a `--model` that names nothing, answers without a database.
        let descriptors =
            match crate::retention::resolve_retention_descriptors(model_filter.as_deref()) {
                Ok(descriptors) => descriptors,
                Err(error) => {
                    eprintln!("retention dry-run: {error}");
                    std::process::exit(1);
                }
            };

        // Boot panics when a generated retention task name collides with a
        // hand-declared `tasks![...]` entry, so the dry run must fail on it too.
        // Checked against every descriptor, not just the `--model` selection:
        // boot has no filter.
        if let Err(error) =
            merge_and_validate_task_names(&crate::retention::all_retention_descriptors(), tasks)
        {
            eprintln!("retention dry-run: {error}");
            std::process::exit(1);
        }

        if descriptors.is_empty() {
            println!("{RETENTION_DRY_RUN_JSON_PREFIX}[]");
            std::process::exit(0);
        }

        let (config, _telemetry_guard) = load_config_and_telemetry(
            config_loader_factory,
            telemetry_provider,
            plugin_config_roots,
        )
        .await;

        // A `match`, so the error arm can `.await` the managed-Postgres stop:
        // the postmaster may already be up when `setup_database` fails.
        let database = match setup_database(
            &config,
            migrations,
            pool_provider_factory,
            shard_provider_factory,
            shard_router,
            directory_shard_router,
            RepositoryCommitHookQueueMigrationMode::Runtime,
        )
        .await
        {
            Ok(database) => database,
            Err(error) => {
                eprintln!("{error}");
                #[cfg(feature = "managed-pg")]
                crate::managed_pg::emergency_stop_async().await;
                std::process::exit(1);
            }
        };

        let state = build_state(
            &config,
            database.topology.as_ref(),
            database.shards,
            #[cfg(feature = "ws")]
            channels_backend,
        );

        // `process::exit` skips `on_shutdown`, so stop a managed postmaster before
        // every exit, or it keeps running with its data directory locked.
        match crate::retention::run_retention_dry_run(&state, model_filter.as_deref()).await {
            Ok(reports) => match serde_json::to_string(&reports) {
                Ok(json) => {
                    println!("{RETENTION_DRY_RUN_JSON_PREFIX}{json}");
                    #[cfg(feature = "managed-pg")]
                    crate::managed_pg::emergency_stop_async().await;
                    std::process::exit(0);
                }
                Err(error) => {
                    eprintln!("retention dry-run: failed to serialize report: {error}");
                    #[cfg(feature = "managed-pg")]
                    crate::managed_pg::emergency_stop_async().await;
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("retention dry-run: {error}");
                #[cfg(feature = "managed-pg")]
                crate::managed_pg::emergency_stop_async().await;
                std::process::exit(1);
            }
        }
    }

    #[cfg(feature = "data-retention")]
    /// Report or enforce the unified `[retention]` policy over every
    /// framework-owned dataset, print the report as JSON, and exit
    /// (issue #1605).
    ///
    /// Triggered by `AUTUMN_DB_RETENTION=report|purge` from `autumn db
    /// retention`. Boots just enough context to answer honestly — the
    /// resolved config, the database, and the app's own state initializers,
    /// which is what installs the [`crate::gdpr::GdprRegistry`] a legal hold
    /// lives in and the [`crate::audit::AuditLogger`] the sweep records
    /// through — but no HTTP listener and no job/scheduler machinery.
    ///
    /// Running inside the app rather than from the standalone CLI is what
    /// makes the report trustworthy: it calls the *same*
    /// [`crate::data_retention::run_retention`] the scheduled sweep calls, so
    /// what the CLI prints and what the app enforces cannot drift.
    #[allow(clippy::too_many_lines)]
    pub(super) async fn run_framework_retention_mode(self, mode: FrameworkRetentionMode) {
        let Self {
            state_initializers,
            audit_logger,
            config_loader_factory,
            telemetry_provider,
            plugin_config_roots,
            #[cfg(feature = "db")]
            migrations,
            #[cfg(feature = "db")]
            pool_provider_factory,
            #[cfg(feature = "db")]
            shard_provider_factory,
            #[cfg(feature = "db")]
            shard_router,
            #[cfg(feature = "db")]
            directory_shard_router,
            #[cfg(feature = "ws")]
            channels_backend,
            ..
        } = self;

        let dataset_filter = framework_retention_dataset_from_env();
        // Reject a mistyped `--dataset` before opening a connection: the
        // registry is compile-time, so this needs no database at all.
        if let Some(filter) = dataset_filter.as_deref()
            && crate::data_retention::RetentionDataset::from_key(filter).is_none()
        {
            let known: Vec<&str> = crate::data_retention::RETENTION_DATASETS
                .iter()
                .map(|dataset| dataset.key())
                .collect();
            eprintln!(
                "autumn db retention: unknown dataset {filter:?}; known datasets: {}",
                known.join(", ")
            );
            std::process::exit(1);
        }

        let (config, _telemetry_guard) = load_config_and_telemetry(
            config_loader_factory,
            telemetry_provider,
            plugin_config_roots,
        )
        .await;

        // The CLI guard only knows the profile name it passes down. Check the
        // profile this app resolved, next to the deletion.
        if let Some(refusal) = framework_purge_refusal(
            mode,
            config.profile.as_deref(),
            std::env::var(FRAMEWORK_RETENTION_FORCE_ENV).ok().as_deref(),
        ) {
            eprintln!("autumn db retention: {refusal}");
            std::process::exit(1);
        }

        #[cfg(feature = "db")]
        let database = match setup_database(
            &config,
            migrations,
            pool_provider_factory,
            shard_provider_factory,
            shard_router,
            directory_shard_router,
            RepositoryCommitHookQueueMigrationMode::Runtime,
        )
        .await
        {
            Ok(database) => database,
            Err(error) => {
                eprintln!("{error}");
                #[cfg(feature = "managed-pg")]
                crate::managed_pg::emergency_stop_async().await;
                std::process::exit(1);
            }
        };

        let state = build_state(
            &config,
            #[cfg(feature = "db")]
            database.topology.as_ref(),
            #[cfg(feature = "db")]
            database.shards,
            #[cfg(feature = "ws")]
            channels_backend,
        );
        // `with_audit_sink` installs its logger here, not via a state
        // initializer. Without it a purge has no audit record and
        // `--dataset audit_archives` is a silent no-op.
        if let Some(logger) = audit_logger {
            state.insert_extension::<crate::audit::AuditLogger>((*logger).clone());
        }
        // The `custom_domains` dataset needs the pruner the TLS bind path installs,
        // which never runs here (#2652). It carries no ACME issuer: pruning touches
        // only the registry and the certificate store, so no CA is contacted.
        #[cfg(feature = "acme")]
        install_custom_domain_retention_pruner(
            config.server.tls.as_ref().and_then(|tls| tls.acme.as_ref()),
            config.tenancy.base_domain.as_deref(),
            &state,
            mode != FrameworkRetentionMode::Report,
        )
        .await;
        // The initializers install the GDPR registry legal holds live in; without
        // them the report would show a sweep the running app refuses.
        run_state_initializers(state_initializers, &state);

        let options = crate::data_retention::RetentionRunOptions {
            dry_run: mode == FrameworkRetentionMode::Report,
            dataset: dataset_filter.as_deref(),
        };
        // `process::exit` skips `on_shutdown`: stop a managed postmaster first.
        match crate::data_retention::run_retention(&state, &options).await {
            Ok(reports) => match serde_json::to_string(&reports) {
                Ok(json) => {
                    println!("{FRAMEWORK_RETENTION_JSON_PREFIX}{json}");
                    #[cfg(feature = "managed-pg")]
                    crate::managed_pg::emergency_stop_async().await;
                    // A failed dataset is reported in its row; exit non-zero so a
                    // scripted purge does not look successful.
                    let exit_code = i32::from(reports.iter().any(|r| r.error.is_some()));
                    std::process::exit(exit_code);
                }
                Err(error) => {
                    eprintln!("autumn db retention: failed to serialize report: {error}");
                    #[cfg(feature = "managed-pg")]
                    crate::managed_pg::emergency_stop_async().await;
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("autumn db retention: {error}");
                #[cfg(feature = "managed-pg")]
                crate::managed_pg::emergency_stop_async().await;
                std::process::exit(1);
            }
        }
    }

    #[cfg(feature = "gdpr")]
    /// Run `AUTUMN_DATA_CAPSULE=export|import|verify` and exit (issue #1811).
    ///
    /// All modes boot the app's state initializers, which install the
    /// [`crate::gdpr::GdprRegistry`] and any `CapsuleService`. Export and
    /// import also use the database and the blob store. Verify uses only the
    /// signer: it runs no migration, and its built-in pools never connect. It
    /// still builds the pools as the other modes do, with the app's own pool
    /// provider, so an initializer can install its `CapsuleService`.
    #[allow(clippy::too_many_lines)]
    pub(super) async fn run_data_capsule_mode(self, mode: DataCapsuleMode) {
        let Self {
            state_initializers,
            config_loader_factory,
            telemetry_provider,
            plugin_config_roots,
            #[cfg(feature = "db")]
            migrations,
            #[cfg(feature = "db")]
            pool_provider_factory,
            #[cfg(feature = "db")]
            shard_provider_factory,
            #[cfg(feature = "db")]
            shard_router,
            #[cfg(feature = "db")]
            directory_shard_router,
            #[cfg(feature = "ws")]
            channels_backend,
            #[cfg(feature = "storage")]
            blob_store,
            ..
        } = self;

        let Some(path) = std::env::var_os(DATA_CAPSULE_PATH_ENV)
            .filter(|p| !p.is_empty())
            .map(std::path::PathBuf::from)
        else {
            eprintln!("autumn data capsule: {DATA_CAPSULE_PATH_ENV} is not set");
            std::process::exit(1);
        };
        let subject = std::env::var(DATA_CAPSULE_SUBJECT_ENV).unwrap_or_default();
        if mode == DataCapsuleMode::Export && subject.is_empty() {
            eprintln!("autumn data capsule export: {DATA_CAPSULE_SUBJECT_ENV} is not set");
            std::process::exit(1);
        }

        let (config, _telemetry_guard) = load_config_and_telemetry(
            config_loader_factory,
            telemetry_provider,
            plugin_config_roots,
        )
        .await;
        // A capsule holds personal data: use the same secret rules as a server.
        fail_fast_on_invalid_signing_secret(&config);

        // Verify runs no migration. It keeps the pools and the blob store, so
        // an initializer that builds a service from them still works.
        #[cfg(feature = "db")]
        let verify = mode == DataCapsuleMode::Verify;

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

        #[cfg(feature = "db")]
        let (topology, shards) = if verify {
            verify_database_parts(
                &config,
                pool_provider_factory,
                shard_provider_factory,
                shard_router,
                directory_shard_router,
            )
            .await
        } else {
            match setup_database(
                &config,
                migrations,
                pool_provider_factory,
                shard_provider_factory,
                shard_router,
                directory_shard_router,
                RepositoryCommitHookQueueMigrationMode::Runtime,
            )
            .await
            {
                Ok(database) => (database.topology, database.shards),
                Err(error) => {
                    eprintln!("{error}");
                    #[cfg(feature = "managed-pg")]
                    crate::managed_pg::emergency_stop_async().await;
                    std::process::exit(1);
                }
            }
        };

        let state = build_state(
            &config,
            #[cfg(feature = "db")]
            topology.as_ref(),
            #[cfg(feature = "db")]
            shards,
            #[cfg(feature = "ws")]
            channels_backend,
        );
        #[cfg(feature = "storage")]
        if let Some(bootstrap) = storage_bootstrap {
            let _ = bootstrap.install(&state);
        }
        run_state_initializers(state_initializers, &state);

        let result = match mode {
            // Verify needs only the signer. An installed `CapsuleService` can
            // bring its own, so it runs after the state initializers too.
            DataCapsuleMode::Verify => {
                crate::gdpr::portability::CapsuleService::signer_for_state(&state)
                    .and_then(|signer| crate::gdpr::portability::verify_dir(&path, &signer))
                    .map(|report| serde_json::json!(report))
            }
            DataCapsuleMode::Export | DataCapsuleMode::Import => {
                match crate::gdpr::portability::CapsuleService::from_state(&state) {
                    Ok(service) if mode == DataCapsuleMode::Export => service
                        .export_to(&subject, &path)
                        .await
                        .map(|report| serde_json::json!(report)),
                    Ok(service) => service
                        .import_from(&path)
                        .await
                        .map(|summary| serde_json::json!(summary)),
                    Err(error) => Err(error),
                }
            }
        };
        // `process::exit` skips `on_shutdown`: stop a managed postmaster first.
        #[cfg(feature = "managed-pg")]
        crate::managed_pg::emergency_stop_async().await;
        emit_data_capsule_report(mode, &result);
    }

    /// The `AUTUMN_RETENTION_DRY_RUN=1` one-shot on a build compiled WITHOUT
    /// database support: there is nothing to sweep, so report and exit 0
    /// (never starting the server).
    ///
    /// Still prints `[]` to stdout (framed by
    /// [`RETENTION_DRY_RUN_JSON_PREFIX`]) — `autumn retention --dry-run`
    /// always looks for that framed report line, so silently printing
    /// nothing here would surface as a parse failure instead of the
    /// intended "no policies" result.
    #[cfg(not(feature = "db"))]
    #[allow(clippy::unused_async)]
    pub(super) async fn run_retention_dry_run_mode(self) {
        eprintln!(
            "autumn retention --dry-run: this build has no database support — nothing to report"
        );
        println!("{RETENTION_DRY_RUN_JSON_PREFIX}[]");
        std::process::exit(0);
    }

    /// Run a registered one-off task with full application context and exit.
    ///
    /// Triggered by `AUTUMN_RUN_TASK=<name>` from `autumn task <name>`.
    #[allow(clippy::too_many_lines)]
    #[allow(clippy::cognitive_complexity)]
    pub(super) async fn run_one_off_task_mode(self, requested_name: String) {
        let Self {
            one_off_tasks,
            mut jobs,
            listeners,
            #[cfg(feature = "db")]
            outbox_handlers,
            #[cfg(feature = "i18n")]
            custom_layers,
            #[cfg(not(feature = "i18n"))]
                custom_layers: _,
            startup_hooks,
            state_initializers,
            shutdown_hooks,
            config_loader_factory,
            #[cfg(feature = "db")]
            migrations,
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
            cache_backend,
            #[cfg(feature = "mail")]
            mail_delivery_queue_factory,
            #[cfg(feature = "mail")]
            suppression_store,
            #[cfg(feature = "mail")]
            mail_suppression_store,
            #[cfg(feature = "mail")]
                mount_unsubscribe_endpoint: _,
            #[cfg(feature = "mail")]
            mail_interceptor,
            job_interceptor,
            #[cfg(feature = "db")]
            db_interceptor,
            #[cfg(feature = "ws")]
            channels_interceptor,
            #[cfg(feature = "oauth2")]
            http_interceptor,
            plugin_config_roots,
            ..
        } = self;

        if let Err(error) = crate::task::validate_unique_one_off_task_names(&one_off_tasks) {
            eprintln!("Invalid task registration: {error}");
            std::process::exit(1);
        }

        let Some((task_name, task_handler)) = one_off_tasks
            .iter()
            .find(|task| task.name == requested_name)
            .map(|task| (task.name.clone(), task.handler))
        else {
            eprintln!("No one-off task named '{requested_name}' is registered.");
            print_available_one_off_tasks(&one_off_tasks);
            std::process::exit(1);
        };

        let args = one_off_task_args_from_env().unwrap_or_else(|error| {
            eprintln!("Invalid task args: {error}");
            std::process::exit(1);
        });

        let (config, telemetry_guard) = load_config_and_telemetry(
            config_loader_factory,
            telemetry_provider,
            plugin_config_roots,
        )
        .await;

        // Before the router is built, so `/static/*` serves from the binary and
        // `asset_url()` resolves against the embedded manifest. Embedded locales
        // win over disk auto-loading when no explicit bundle was given.
        #[cfg(feature = "embed-assets")]
        register_embedded_static_dir(embedded_static);

        #[cfg(all(feature = "embed-assets", feature = "i18n"))]
        let i18n_bundle = embedded_i18n_bundle(i18n_bundle, embedded_locales, &config);

        #[cfg(feature = "i18n")]
        let i18n_bundle =
            resolve_i18n_bundle(i18n_bundle, i18n_auto_load, &config, &crate::config::OsEnv);

        fail_fast_on_invalid_session_config(&config, session_store.is_some());
        fail_fast_on_invalid_signing_secret(&config);
        fail_fast_on_missing_encryption_keys(&config);
        fail_fast_on_invalid_trusted_hosts(&config);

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
        .unwrap_or_else(|error| {
            eprintln!("{error}");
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

        let mut state = build_state(
            &config,
            #[cfg(feature = "db")]
            pool.as_ref(),
            #[cfg(feature = "db")]
            shards,
            #[cfg(feature = "ws")]
            channels_backend,
        );
        if let Some(buf) = telemetry_guard.log_buffer.clone() {
            state.insert_extension(buf);
        }
        // So `PUT /actuator/loggers/{name}` changes the running subscriber,
        // not just an in-memory map (#1044).
        if let Some(handle) = telemetry_guard.filter_reload.clone() {
            state.log_levels().attach_reload_handle(handle);
        }
        // This interceptor-wiring block is identical in `run()`, `run_build_mode()`
        // and `run_one_off_task_mode()`. Change all three:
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

        for register in policy_registrations {
            register(state.policy_registry());
        }

        #[cfg(feature = "mail")]
        if let Some(handle) = suppression_store {
            state.insert_extension(handle);
        }
        #[cfg(feature = "mail")]
        if let Some(handle) = mail_suppression_store {
            state.insert_extension(handle);
        }
        // A one-off task writes to the outbox; the server relay sends it.
        #[cfg(feature = "db")]
        {
            if let Err(error) = crate::outbox::install(&state, &config.outbox, outbox_handlers) {
                eprintln!("Failed to install the outbox relay: {error}");
                exit_stop_managed_pg();
                std::process::exit(1);
            }
            if state.extension::<crate::outbox::OutboxRelay>().is_some()
                && let Err(error) = crate::outbox::ensure_relay_schema(&state).await
            {
                eprintln!("Failed to create the outbox tables: {error}");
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
            eprintln!("Failed to configure mailer: {error}");
            exit_stop_managed_pg();
            std::process::exit(1);
        });

        if let Some(logger) = audit_logger {
            state.insert_extension::<crate::audit::AuditLogger>((*logger).clone());
        }

        #[cfg(feature = "i18n")]
        let _custom_layers =
            install_i18n_bundle_layer(custom_layers, &state, i18n_bundle, &config.i18n);

        #[cfg(feature = "storage")]
        let _storage_router = storage_bootstrap.and_then(|bootstrap| bootstrap.install(&state));
        run_state_initializers(state_initializers, &state);
        crate::cost::install(&state, &config);
        finalize_event_bus(listeners, &mut jobs, &state);

        let task_shutdown = tokio_util::sync::CancellationToken::new();
        if let Err(error) = initialize_job_runtime(jobs, &state, &task_shutdown, &config.jobs, true)
        {
            eprintln!("job runtime initialization failed: {error}");
            #[cfg(feature = "managed-pg")]
            crate::managed_pg::emergency_stop_async().await;
            std::process::exit(1);
        }

        #[cfg(feature = "db")]
        {
            #[cfg(feature = "ws")]
            crate::repository_commit_hooks::set_global_channels(state.channels().clone());
        }

        // Postgres-only durable commit-hook worker: under `sqlite` the runtime
        // pool is a SQLite pool it cannot drive.
        #[cfg(all(feature = "db", not(feature = "sqlite")))]
        if let Some(pool) = state.pool().cloned() {
            #[cfg(feature = "ws")]
            {
                let channels = state.channels().clone();
                crate::repository_commit_hooks::start_repository_commit_hook_worker(
                    pool,
                    Some(channels),
                    task_shutdown.child_token(),
                );
            }
            #[cfg(not(feature = "ws"))]
            crate::repository_commit_hooks::start_repository_commit_hook_worker(
                pool,
                task_shutdown.child_token(),
            );
        }
        // Repositories built over a shard pool (`with_pool`) enqueue durable
        // commit hooks into that shard's queue table; drain each one too.
        #[cfg(all(feature = "db", not(feature = "sqlite")))]
        if let Some(shards) = state.shards() {
            for shard in shards.iter() {
                #[cfg(feature = "ws")]
                crate::repository_commit_hooks::start_repository_commit_hook_worker(
                    shard.primary_pool().clone(),
                    Some(state.channels().clone()),
                    task_shutdown.child_token(),
                );
                #[cfg(not(feature = "ws"))]
                crate::repository_commit_hooks::start_repository_commit_hook_worker(
                    shard.primary_pool().clone(),
                    task_shutdown.child_token(),
                );
            }
        }
        // SQLite durable commit-hook worker (#1996).
        #[cfg(all(feature = "db", feature = "sqlite"))]
        if let Some(pool) = state.pool().cloned() {
            #[cfg(feature = "ws")]
            {
                let channels = state.channels().clone();
                crate::repository_commit_hooks::start_repository_commit_hook_worker(
                    pool,
                    Some(channels),
                    task_shutdown.child_token(),
                );
            }
            #[cfg(not(feature = "ws"))]
            crate::repository_commit_hooks::start_repository_commit_hook_worker(
                pool,
                task_shutdown.child_token(),
            );
        }
        #[cfg(feature = "sqlite")]
        let fleet_maintenance =
            start_fleet_runtime(&state, task_shutdown.child_token(), None).await;

        if let Err(error) = run_startup_hooks(&startup_hooks, state.clone()).await {
            eprintln!("startup hook failed: {error}");
            task_shutdown.cancel();
            #[cfg(feature = "managed-pg")]
            crate::managed_pg::emergency_stop_async().await;
            std::process::exit(1);
        }
        state.probes().mark_startup_complete();

        tracing::info!(task = %task_name, "Running one-off task");
        let span = tracing::info_span!("one_off_task", task = %task_name);
        #[cfg(feature = "oauth2")]
        let result = {
            use crate::interceptor::{ACTIVE_HTTP_INTERCEPTORS, HttpInterceptor};
            let interceptors: Vec<std::sync::Arc<dyn HttpInterceptor>> = state
                .extension::<std::sync::Arc<dyn HttpInterceptor>>()
                .map(|interceptor_arc| vec![(*interceptor_arc).clone()])
                .unwrap_or_default();
            ACTIVE_HTTP_INTERCEPTORS
                .scope(
                    interceptors,
                    (task_handler)(state.clone(), args).instrument(span),
                )
                .await
        };
        #[cfg(not(feature = "oauth2"))]
        let result = (task_handler)(state.clone(), args).instrument(span).await;

        task_shutdown.cancel();
        // Close the fleet databases the task opened (and ship their last
        // frames when the fleet replicates) before the process exits.
        #[cfg(feature = "sqlite")]
        if let Some(runtime) = fleet_maintenance {
            let _ = runtime.maintenance.await;
            if let Some(ownership) = runtime.ownership {
                ownership.finish().await;
            }
        }
        run_shutdown_hooks(&shutdown_hooks).await;
        // A `pg.stop()` hook that errored or timed out keeps the handle for a
        // retry, but the process exits next, so retry here (a no-op once stopped)
        // rather than orphan the postmaster.
        #[cfg(feature = "managed-pg")]
        crate::managed_pg::emergency_stop_async().await;

        match result {
            Ok(()) => {
                tracing::info!(task = %task_name, "One-off task completed");
            }
            Err(error) => {
                tracing::error!(task = %task_name, error = %error, "One-off task failed");
                eprintln!("Task '{task_name}' failed: {error}");
                for cause in error.source_chain() {
                    eprintln!("Caused by: {cause}");
                }
                std::process::exit(1);
            }
        }
    }

    /// Replay a recorded failure capsule against this application and exit with
    /// the verdict (issue #1598).
    ///
    /// Triggered by `AUTUMN_REPLAY_CAPSULE=<path>`, which `autumn replay` sets.
    /// The capsule supplies the request, every clock reading and every database
    /// answer, so this path must not reach anything outside it. Exits `0` when
    /// the recorded failure reproduced, `1` when it did not (a different
    /// outcome, code that left the recorded database tape, or code that
    /// reached the recorded outcome without asking for all of it), `2` when the
    /// capsule was refused and nothing ran at all — which includes any capsule
    /// marked truncated, such as one whose request used an unrecorded
    /// `[[database.shards]]` connection.
    ///
    /// # Deltas from [`run`](Self::run)
    ///
    /// **Kept**, because a replay against a stripped-down app is not a replay:
    /// the app's own configuration, the route table and scoped groups, merged
    /// and nested routers, custom Tower layers, the exception-filter chain, the
    /// error-page renderer, the i18n bundle, the custom session store, policy
    /// and scope registrations, state initializers, the DB interceptor, and the
    /// real router builder ([`try_build_router_inner`](crate::router::try_build_router_inner)).
    /// Kept app code is *not* fail-closed: a state initializer that dials an
    /// external service itself (a feature-flag SDK with its own HTTP stack)
    /// still dials it here — the offline guarantees below cover the
    /// framework's seams, and the guide's "Limitations" section says so.
    ///
    /// **Dropped** (F15 — a replay is offline by construction):
    ///
    /// * `setup_database` is never called: no pool is dialled and no migration
    ///   runs. The pool is
    ///   [`pool_from_capsule`](crate::capsule::pool_from_capsule), which answers
    ///   from the capsule's recorded wire traffic over an in-process pipe.
    /// * Capture is never armed — `[failure_capture]` is forced off, so no
    ///   [`CaptureLayer`](crate::capsule::CaptureLayer) is installed, no
    ///   request carries a capture scope, and the replay neither points the
    ///   checkout marker at the stub pool nor writes a capsule of itself.
    /// * The session store is forced to memory and the process cache is
    ///   cleared, so no Redis or external cache is dialled. A store installed
    ///   with [`with_session_store`](Self::with_session_store) is **dropped**
    ///   rather than forwarded: it outranks the config in `apply_session_layer`,
    ///   so passing it through would let a replay reach — and write to — the
    ///   application's real session backend.
    /// * Channels are forced in-process and a backend installed with
    ///   [`with_channels_backend`](Self::with_channels_backend) is **dropped**,
    ///   for the same reason as the session store: the Redis backend spawns a
    ///   publisher and a listener against the application's live fan-out as
    ///   soon as the state is built.
    /// * A config loader installed with
    ///   [`with_config_loader`](Self::with_config_loader) is **dropped**:
    ///   the documented implementations call AWS Secrets Manager, Vault,
    ///   Consul, or an HTTP endpoint, and an offline replay must neither
    ///   contact production infrastructure nor abort because it is
    ///   unreachable. Configuration loads from local files and the
    ///   environment; the secrets a loader fetches feed subsystems replay
    ///   forces off or serves from the capsule.
    /// * The global request timeout is cleared. A replay's inputs all come from
    ///   the capsule, but the timeout layer runs on real tokio timers, so a
    ///   breakpoint held in a debugger would otherwise cancel the handler and
    ///   report a mismatch that never happened. (A per-route
    ///   `#[timeout(...)]` override lives in the route table and still applies.)
    /// * Outbound HTTP is blocked wholesale
    ///   (`http_client::block_outbound_for_replay`). The state carries the
    ///   application's real `reqwest` client, and a capsule records no HTTP
    ///   responses — so a handler that calls a third party gets a clear error
    ///   naming the block, which surfaces as a mismatch rather than as a
    ///   request to a live service.
    /// * No job runtime, no scheduler, no startup/shutdown hooks, and only
    ///   *sync* event listeners (a durable listener needs the job runtime).
    /// * A replay mailer, whose sends are served from the capsule and never
    ///   delivered (`mail::install_replay_mailer`).
    /// * No storage preflight, no fail-fast configuration gates: a machine
    ///   replaying a production capsule generally has none of that configured,
    ///   and none of it is on the recorded path. A handler that extracts one of
    ///   those subsystems is reported as a mismatch rather than killing the
    ///   replay.
    /// * No port is bound.
    #[cfg(feature = "reporting")]
    #[allow(clippy::too_many_lines)]
    pub(super) async fn run_replay_mode(self, capsule_path: String) {
        let Self {
            mut routes,
            api_versions,
            listeners,
            exception_filters,
            mut scoped_groups,
            mut merge_routers,
            mut merge_router_groups,
            mut nest_routers,
            mut nest_router_groups,
            // A nested router is opaque, so these declarations are the only way
            // the collision preflight sees inside a plugin's mount. Without them
            // replay reaches the axum mount panic instead of a refusal.
            mut declared_routes,
            custom_layers,
            state_initializers,
            config_loader_factory,
            telemetry_provider,
            // A job capsule calls the recorded job's handler directly, once, with
            // no job runtime (#1634). The `JobInterceptor` is part of how the
            // recorded run executed, so it is kept too.
            jobs,
            job_interceptor,
            // Dropped: a custom store outranks `config.session.backend`, so
            // forwarding it would let a replay reach the live session backend.
            // With none, the memory backend `force_offline_replay_config` sets applies.
            session_store: _replay_ignores_custom_session_store,
            policy_registrations,
            #[cfg(feature = "db")]
            db_interceptor,
            // Dropped for the same reason: a custom backend outranks
            // `config.channels` and would reach the live Redis fan-out.
            #[cfg(feature = "ws")]
                channels_backend: _replay_ignores_custom_channels_backend,
            #[cfg(feature = "i18n")]
            i18n_bundle,
            #[cfg(feature = "i18n")]
            i18n_auto_load,
            #[cfg(feature = "maud")]
            error_page_renderer,
            #[cfg(feature = "embed-assets")]
            embedded_static,
            #[cfg(all(feature = "embed-assets", feature = "i18n"))]
            embedded_locales,
            plugin_config_roots,
            agent_skills,
            commerce_docs,
            // Read only for whether it is set: calling it could reach a live
            // queue. The replay mailer gets a refusing queue in its place.
            #[cfg(feature = "mail")]
            mail_delivery_queue_factory,
            // Read only for whether it is set: replay builds no cache backend.
            cache_backend,
            ..
        } = self;
        #[cfg(feature = "mail")]
        let builder_mail_queue = mail_delivery_queue_factory.is_some();

        // Nothing outside the capsule may be reached from here on: the rebuilt
        // router carries the app's real outbound HTTP client.
        #[cfg(feature = "http-client")]
        crate::http_client::block_outbound_for_replay();
        // Egress outside the HTTP client (`capsule::guard_egress`), in every
        // build.
        crate::capsule::boundary::block_egress_for_replay();
        // A cache call with no tape (a state initializer) must not reach a
        // live backend either.
        crate::cache::block_backends_for_replay();

        let path = std::path::PathBuf::from(&capsule_path);
        let capsule = match crate::capsule::load_capsule(&path) {
            Ok(capsule) => capsule,
            Err(error) => {
                std::process::exit(crate::capsule::print_refusal(&error.to_string(), &path))
            }
        };
        if let Some(reason) = crate::capsule::refusal_reason(&capsule) {
            std::process::exit(crate::capsule::print_refusal(&reason, &path));
        }

        // The telemetry provider is replaced with a logging-only one: a replay
        // must not flush spans to a live collector or abort when it is unreachable.
        let _replay_ignores_custom_telemetry_provider = telemetry_provider;
        // A custom config loader calls live services (Secrets Manager, Vault,
        // Consul, HTTP), so config comes from local files and the environment.
        // What replay reads (routes, middleware, profile) lives there anyway.
        let _replay_ignores_custom_config_loader = config_loader_factory;
        let (mut config, telemetry_guard) = load_config_and_telemetry(
            None,
            Some(Box::new(crate::telemetry::ReplayTelemetryProvider)),
            plugin_config_roots,
        )
        .await;
        force_offline_replay_config(&mut config);

        // A capsule from another app with the same route shape can "pass" here
        // meaninglessly. Service names drift, so this warns instead of refusing.
        if let Some(recorded_app) = capsule.app.name.as_deref() {
            let this_app = config.telemetry.service_name.as_str();
            if recorded_app != this_app {
                tracing::warn!(
                    recorded_app,
                    this_app,
                    "the capsule was recorded by a different application; a verdict against \
                     this one may be meaningless"
                );
                eprintln!(
                    "warning: capsule was recorded by application {recorded_app:?}, but this \
                     build is {this_app:?} — if this is not a renamed service, the verdict \
                     below compares apples to oranges"
                );
            }
        }

        #[cfg(feature = "embed-assets")]
        register_embedded_static_dir(embedded_static);
        #[cfg(all(feature = "embed-assets", feature = "i18n"))]
        let i18n_bundle = embedded_i18n_bundle(i18n_bundle, embedded_locales, &config);
        #[cfg(feature = "i18n")]
        let i18n_bundle =
            resolve_i18n_bundle(i18n_bundle, i18n_auto_load, &config, &crate::config::OsEnv);

        // One log, shared: the stub connections write into it while the router
        // runs, and the verdict reads it once the router is done.
        let divergences = std::sync::Arc::new(crate::capsule::DivergenceLog::new());
        #[cfg(feature = "db")]
        let topology = replay_database_topology(&capsule, &divergences, &path);

        let mut state = build_state(
            &config,
            #[cfg(feature = "db")]
            topology.as_ref(),
            #[cfg(feature = "db")]
            None,
            #[cfg(feature = "ws")]
            None,
        );

        // Clock, entropy and effects are inputs too: serve what the capture
        // recorded, in order (#1598, #1634).
        let fixtures = crate::capsule::ReplayFixtures::from_capsule(&capsule);
        state = state.with_clock(fixtures.clock());
        state = state.with_entropy(fixtures.entropy());
        if let Some(buf) = telemetry_guard.log_buffer.clone() {
            state.insert_extension(buf);
        }
        // No startup barrier is applied on this path (`try_build_router_inner`
        // does not add one), and a replayed request should meet the app as a
        // warm process, not one still starting.
        state.fields_mut().probes = crate::probe::ProbeState::default();
        state.apply_health_config(&config.health);
        state.insert_extension(RegisteredApiVersions(api_versions));
        // The AEO documents must replay as captured.
        state.insert_extension(crate::aeo::RegisteredAgentSkills(agent_skills));
        state.insert_extension(commerce_docs);
        #[cfg(feature = "db")]
        if let Some(interceptor) = db_interceptor {
            state.insert_extension(interceptor);
        }
        // Stands in for the builder's backend, which replay does not build, in
        // both the global cache and the state, as `with_cache_backend` does.
        state.fields_mut().shared_cache =
            crate::cache::install_replay_cache(cache_backend.is_some());

        for register in policy_registrations {
            register(state.policy_registry());
        }

        #[cfg(feature = "i18n")]
        let custom_layers =
            install_i18n_bundle_layer(custom_layers, &state, i18n_bundle, &config.i18n);

        install_webhook_registry(&state, &config);
        // Production's `outbox::install` gives `deliver_later` a queue when
        // `outbox.enabled` and the app has a database. Replay runs no relay,
        // so the replay mailer stands in for that queue too.
        #[cfg(all(feature = "mail", feature = "db"))]
        let builder_mail_queue =
            builder_mail_queue || crate::outbox::installs_mail_queue(&state, &config.outbox);
        // Before the initializers, as production installs its mailer, so an
        // initializer that reads the `Mailer` sees the same configuration.
        #[cfg(feature = "mail")]
        crate::mail::install_replay_mailer(&state, &config.mail, builder_mail_queue);
        run_state_initializers(state_initializers, &state);
        // Again after the initializers, to replace a live `Mailer` one of them
        // installed, and before the router state is cloned, so a job replay
        // gets it too (#2351).
        #[cfg(feature = "mail")]
        crate::mail::install_replay_mailer(&state, &config.mail, builder_mail_queue);
        // After the initializers: stands in for a cache only a startup hook
        // installed, which replay does not run.
        crate::cache::install_late_replay_cache(&state, &capsule.effects);
        crate::cost::install(&state, &config);
        // Durable listeners need the job runtime this path never starts, so —
        // as in static builds — only sync listeners are registered, and a
        // durable side effect is a clean no-op.
        let sync_listeners: Vec<_> = listeners
            .into_iter()
            .filter(|listener| listener.mode == crate::events::DispatchMode::Sync)
            .collect();
        finalize_event_bus(sync_listeners, &mut Vec::new(), &state);
        // Refresh the config snapshot `build_state` took, as `run()` does.
        state.insert_extension(config.clone());

        // Only the route groups the recorded role mounts (#3544), as `run()`
        // does. Two groups can own one path, so unfiltered lists can fail the
        // duplicate-route check.
        if let Ok(role) = config.resolve_role() {
            let retained = crate::route_group::MountTargets {
                routes: &mut routes,
                route_sources: &mut Vec::new(),
                scoped_groups: &mut scoped_groups,
                merge_routers: &mut merge_routers,
                merge_router_groups: &mut merge_router_groups,
                nest_routers: &mut nest_routers,
                nest_router_groups: &mut nest_router_groups,
                declared_routes: &mut declared_routes,
            }
            .retain(&role);
            if let Err(error) = retained {
                std::process::exit(crate::capsule::print_refusal(
                    &format!("the application's router could not be rebuilt: {error}"),
                    &path,
                ));
            }
        }

        // Cloned before the builder consumes it, so a job capsule can dispatch
        // its handler against the same rebuilt state the router serves from.
        let router_state = state.clone();
        // See the matching call in `run()`: the graph is published before the
        // router is built so `/actuator/graph` answers from the first request.
        #[cfg(feature = "graph")]
        crate::graph::install(
            &state,
            crate::graph::manifest::audit(
                &graph_mounted_routes(
                    &routes,
                    &scoped_groups,
                    &declared_routes,
                    &config,
                    // The replay router mounts no `OpenAPI` routes.
                    #[cfg(feature = "openapi")]
                    None,
                ),
                omitted_router_count(
                    merge_routers.len(),
                    nest_routers.iter().map(|(prefix, _)| prefix.as_str()),
                    &declared_routes,
                ),
            ),
        );
        let router = crate::router::try_build_router_inner(
            routes,
            &config,
            state,
            crate::router::RouterContext {
                exception_filters,
                scoped_groups,
                merge_routers,
                nest_routers,
                declared_routes,
                custom_layers,
                static_gate_layers: Vec::new(),
                #[cfg(feature = "maud")]
                error_page_renderer,
                session_store: None,
                #[cfg(feature = "openapi")]
                openapi: None,
                #[cfg(feature = "mcp")]
                mcp: None,
                #[cfg(feature = "webmcp")]
                webmcp: None,
            },
        )
        .unwrap_or_else(|error| {
            std::process::exit(crate::capsule::print_refusal(
                &format!("the application's router could not be rebuilt: {error}"),
                &path,
            ))
        });

        // A job capsule has no request to drive: dispatch the recorded job's
        // handler instead, with the same clock, entropy and effect tape.
        let outcome = if let Some(job) = capsule.job.as_ref() {
            let Some(info) = jobs.iter().find(|info| info.name == job.name) else {
                std::process::exit(crate::capsule::print_refusal(
                    &format!(
                        "the capsule records a failure in job {:?}, which this build does not \
                         register; replay it against the build that ran it, or add the job to \
                         `AppBuilder::jobs()`",
                        job.name
                    ),
                    &path,
                ));
            };
            let handler = info.handler;
            let job_state = router_state.clone();
            if let Some(interceptor) = job_interceptor {
                job_state.insert_extension(interceptor);
            }
            let job_name = job.name.clone();
            let dispatch: crate::capsule::JobDispatch = Box::new(move |payload| {
                Box::pin(async move {
                    crate::job::run_handler_with_interceptor(&job_name, handler, job_state, payload)
                        .await
                })
            });
            crate::capsule::execute_job(dispatch, &capsule, divergences, &fixtures).await
        } else {
            crate::capsule::execute(router, &capsule, divergences, &fixtures).await
        };
        std::process::exit(crate::capsule::print_verdict(&outcome, &path));
    }
}
