#[cfg(feature = "maud")]
mod a11y;
mod access_log;
#[cfg(feature = "acme")]
mod acme_dns01;
#[cfg(feature = "acme")]
mod acme_end_to_end;
#[cfg(feature = "acme")]
mod acme_fake_ca;
#[cfg(feature = "acme-pebble")]
mod acme_pebble;
mod acting_as_integration;
#[cfg(feature = "maud")]
mod aeo;
mod after_commit_integration;
#[cfg(feature = "mcp")]
mod agent_authority;
mod alerts;
#[cfg(all(feature = "db", feature = "postgres"))]
mod api_token_verify_profile;
mod api_versioning_integration;
#[cfg(feature = "openapi")]
mod api_versioning_openapi;
mod api_versioning_unit;
mod app_builder;
mod app_metrics_facade;
#[cfg(feature = "db")]
mod auth_lockout_race;
mod authorization_integration;
mod auto_broadcast;
mod background_tasks;
mod bot_protection_pipeline;
mod boundary_hooks_integration;
#[cfg(feature = "ws")]
mod broadcast_recorder;
#[cfg(feature = "db")]
mod bulk_delete_commit_hooks_profile;
#[cfg(all(feature = "db", feature = "cache-moka"))]
mod cache_coherence;
#[cfg(all(feature = "db", feature = "cache-moka", feature = "test-support"))]
mod cache_invalidation_after_commit;
#[cfg(feature = "cache-moka")]
mod cache_stampede;
#[cfg(feature = "cache-moka")]
mod cached_impl_scope;
#[cfg(all(feature = "db", feature = "cache-moka"))]
mod cached_tenant_scope;
mod canary_rollback_cohort;
mod chaos_cache_jitter_proptest;
#[cfg(feature = "ws")]
mod chaos_channels;
#[cfg(feature = "ws")]
mod chaos_channels_concurrent_loom;
#[cfg(feature = "ws")]
mod chaos_channels_loom;
#[cfg(feature = "ws")]
mod chaos_channels_proptest;
#[cfg(feature = "ws")]
mod chaos_channels_subscribe_loom;
mod chaos_circuit_breaker_panic;
mod chaos_job_client_loom;
mod chaos_job_tracking_store_loom;
mod chaos_metrics_compute_percentiles_proptest;
mod chaos_metrics_leak;
mod chaos_metrics_leak_loom;
mod chaos_metrics_loom;
mod chaos_rate_limit_fuzz;
mod chaos_rate_limit_loom;
mod chaos_session_loom;
mod chaos_state_loom;
#[cfg(all(
    feature = "test-support",
    feature = "postgres",
    not(feature = "sqlite")
))]
mod checkout_session_timeout;
mod circuit_breaker_integration;
mod clock_integration;
#[cfg(feature = "cluster")]
mod cluster_two_node;
#[cfg(all(feature = "db", feature = "collab"))]
mod collab_model;
#[cfg(all(feature = "collab", feature = "offline-sync"))]
mod collab_offline_merge;
#[cfg(all(feature = "collab", feature = "presence"))]
mod collab_session;
#[cfg(all(feature = "collab", feature = "presence"))]
mod collab_tenant_scope;
#[cfg(feature = "db")]
mod commentable;
mod commit_hook_drain;
mod compile_fail;
mod compile_gate_features;
mod compression_middleware;
#[cfg(feature = "db")]
mod confidential_model;
#[cfg(feature = "db")]
mod confidential_red_team;
mod confidential_sealing;
#[cfg(feature = "db")]
mod confidential_threat_model;
mod config_deprecation;
mod config_runtime_drift;
#[cfg(feature = "constela")]
mod constela;
mod cost_deferral_durable;
mod cost_metering;
#[cfg(all(feature = "db", feature = "test-support"))]
mod counter_bulk_delete_profile;
#[cfg(all(feature = "db", feature = "test-support"))]
mod counter_bulk_save_profile;
#[cfg(feature = "db")]
mod cursor_page_profile;
#[cfg(feature = "acme")]
mod custom_domain_issuance;
mod custom_domains;
mod custom_layer;
mod data_capsule;
#[cfg(feature = "db")]
mod data_capsule_pg;
#[cfg(feature = "db")]
mod data_classification;
#[cfg(feature = "db")]
mod db_cancelled_tx_release;
mod db_telemetry_tests;
mod devtools;
#[cfg(feature = "db")]
mod directory_shard_router;
#[cfg(feature = "db")]
mod distributed_lock;
mod download;
mod duplicate_route_detection;
mod edge_conformance_ci_coverage;
#[cfg(all(feature = "ledger-profile", not(feature = "sqlite")))]
mod ledger_capsule_profile;
// The origin-side half of the edge capsule (#1790). `cache-moka` supplies the
// concrete `Cache` the `CacheEdgeKv` adapter is proven against; the wasm half
// of the parity claim lives in the example crate's conformance suite, which
// needs the `wasm32-wasip1` target and must never be swept in here.
#[cfg(all(feature = "edge", feature = "cache-moka"))]
mod edge_native;
#[cfg(all(feature = "embed-assets", feature = "i18n"))]
mod embed_assets_integration;
#[cfg(feature = "db")]
mod encryption_columns;
#[cfg(feature = "db")]
mod encryption_repository;
#[cfg(feature = "error-reporting")]
mod error_reporting;
mod error_validation_details;
#[cfg(feature = "db")]
mod event_wire_contract;
mod events_integration;
#[cfg(feature = "db")]
mod experiments_assign_connection_profile;
#[cfg(feature = "db")]
mod experiments_pg_integration;
#[cfg(feature = "db")]
mod export_csv_list_count_profile;
mod extractors;
mod factory_fake;
mod factory_integration;
#[cfg(feature = "reporting")]
mod failure_capsule_capture;
#[cfg(all(
    feature = "reporting",
    feature = "db",
    feature = "test-support",
    not(feature = "sqlite")
))]
mod failure_capsule_db;
#[cfg(all(feature = "reporting", feature = "http-client", feature = "cache-moka"))]
mod failure_capsule_effects;
#[cfg(all(
    feature = "reporting",
    feature = "db",
    feature = "test-support",
    not(feature = "sqlite")
))]
mod failure_capsule_end_to_end;
#[cfg(all(
    feature = "reporting",
    feature = "db",
    feature = "test-support",
    not(feature = "sqlite")
))]
mod failure_capsule_overhead;
#[cfg(all(feature = "reporting", feature = "db", not(feature = "sqlite")))]
mod failure_capsule_replay;
#[cfg(all(feature = "reporting", feature = "http-client", feature = "cache-moka"))]
mod failure_capsule_url_userinfo;
mod fake_generators;
mod fault_injection;
mod feature_flags_integration;
mod feed;
mod fleet_failover_guide;
mod fleet_generations_cost_guide;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
mod fleet_ownership_pg;
mod fleet_slot_guide;
#[cfg(feature = "maud")]
mod form_field_options;
mod form_for_derive;
mod form_native_inputs;
#[cfg(feature = "maud")]
mod form_otp_password;
#[cfg(feature = "widgets-search")]
mod form_search_widgets;
mod form_select;
#[cfg(all(feature = "maud", feature = "cache-moka"))]
mod fragment_cache_integration;
mod framework_retention;
#[cfg(feature = "db")]
mod framework_retention_pg;
mod graceful_shutdown_contract;
mod graph_crate_version;
mod guide_fences;
mod guide_text;
mod health_indicator_integration;
mod hooks_lifecycle;
#[cfg(feature = "htmx")]
mod htmx_serving;
mod http_latency_histogram;
#[cfg(feature = "i18n")]
mod i18n_integration;
#[cfg(feature = "db")]
mod idempotency_db_request_profile;
#[cfg(feature = "db")]
mod idempotency_db_store;
mod idempotency_middleware;
#[cfg(feature = "redis")]
mod idempotency_redis_current_thread;
mod idempotency_tenant_scope;
mod idempotency_token_principal;
mod impersonation;
#[cfg(feature = "db")]
mod impersonation_versioned_db;
#[cfg(feature = "db")]
mod import_bad_rows_profile;
#[cfg(feature = "inbound-mail")]
mod inbound_mail_integration;
mod ingress_named_futures;
mod inline_broadcast_prefetch;
mod inspector_integration;
mod isr_coordination;
mod job_lease_heartbeat;
mod job_recorder_integration;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
mod job_retry_jitter_pg;
#[cfg(feature = "redis")]
mod job_retry_jitter_redis;
mod job_tenant_scope;
mod job_tracking_route;
mod job_tracking_settle_ack;
mod job_tracking_stores_integration;
#[cfg(any(feature = "redis", all(feature = "db", not(feature = "sqlite"))))]
mod job_unique_window_limits;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
mod lease_lock;
#[cfg(feature = "db")]
mod list_rows_snapshot;
#[cfg(all(feature = "ws", feature = "maud", feature = "htmx", feature = "db"))]
mod live_broadcast;
mod live_state;
mod load_shed;
#[cfg(feature = "db")]
mod m2m_set_links_profile;
#[cfg(feature = "mail")]
mod mail;
#[cfg(feature = "mail")]
mod mail_css_inline;
#[cfg(feature = "mail")]
mod mail_layout;
#[cfg(feature = "mail")]
mod mail_macro;
#[cfg(feature = "mail")]
mod mail_recorder_integration;
#[cfg(feature = "mail")]
mod mail_suppression;
#[cfg(feature = "mail")]
mod mail_unsubscribe;
#[cfg(feature = "maud")]
mod maud_render;
#[cfg(feature = "mcp")]
mod mcp_endpoint;
#[cfg(feature = "mcp")]
mod mcp_input_required;
#[cfg(feature = "mcp")]
mod mcp_modern;
#[cfg(feature = "mcp")]
mod mcp_plugin;
#[cfg(feature = "mcp")]
mod mcp_progressive;
#[cfg(all(feature = "db", feature = "mcp"))]
mod mcp_repository;
#[cfg(feature = "mcp")]
mod mcp_schema_derive;
#[cfg(feature = "mcp")]
mod mcp_secured_guard;
#[cfg(feature = "mcp")]
mod mcp_step_up_guard;
#[cfg(feature = "mcp")]
mod mcp_streaming;
#[cfg(feature = "mcp")]
mod mcp_structured_query;
#[cfg(feature = "mcp")]
mod mcp_tasks;
#[cfg(feature = "mcp")]
mod mcp_throttle_guard;
mod middleware_introspection;
mod middleware_pipeline;
mod middleware_stack_depth;
mod middleware_stack_order;
#[cfg(feature = "db")]
mod migrate_checksum_proptest;
// Reads migrate.rs and ci.yml as text; needs no feature.
mod migration_lock_timeout_ci_coverage;
#[cfg(feature = "db")]
mod model_counter_cache;
#[cfg(feature = "db")]
mod model_derivation;
#[cfg(feature = "db")]
mod model_field_attrs;
#[cfg(all(feature = "postgres", not(feature = "sqlite")))]
mod model_insert_prepared;
#[cfg(feature = "db")]
mod model_votable;
#[cfg(feature = "db")]
mod money_ledger_post_perf;
#[cfg(feature = "db")]
mod money_ledger_postgres;
mod named_roles;
#[cfg(feature = "maud")]
mod negotiate;
#[cfg(all(feature = "db", feature = "test-support"))]
mod nested_form_atomic_save;
#[cfg(feature = "maud")]
mod nested_form_order_example;
mod notifications;
mod nul_byte_input;
#[cfg(feature = "i18n")]
mod nul_message_i18n;
#[cfg(feature = "offline-sync")]
mod offline_sync_conformance;
#[cfg(feature = "offline-sync")]
mod offline_sync_engine;
#[cfg(feature = "offline-sync")]
mod offline_sync_gc_tombstones_batching_perf;
#[cfg(feature = "offline-sync")]
mod offline_sync_pg;
#[cfg(feature = "offline-sync")]
mod offline_sync_push_batching_perf;
#[cfg(feature = "offline-sync")]
mod offline_sync_store;
mod one_handler_type;
#[cfg(feature = "openapi")]
mod openapi;
#[cfg(all(feature = "db", feature = "openapi"))]
mod openapi_direction;
#[cfg(feature = "openapi")]
mod openapi_export;
mod optimistic_lock_guide;
#[cfg(feature = "db")]
mod typed_tenant_id_model;
// The `jwt` and `push` feature-off paths (default-on features).
mod optional_jwt_and_push;
#[cfg(all(feature = "db", feature = "test-support", not(feature = "sqlite")))]
mod outbox_claim_profile;
#[cfg(feature = "db")]
mod outbox_pg;
mod pagination;
mod pagination_cursor_proptest;
#[cfg(feature = "db")]
mod patch_round_trip;
mod path_helpers;
mod payload_version_integration;
#[cfg(feature = "pdf")]
mod pdf;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
mod pg_job_statement_cache;
#[cfg(feature = "db")]
mod pg_tls;
mod plugin_assets;
mod plugin_contract;
#[cfg(feature = "db")]
mod position_move_profile;
#[cfg(feature = "db")]
mod position_repository_integration;
#[cfg(feature = "db")]
mod preload_scoping;
mod problem_details;
#[cfg(feature = "redis")]
mod process_role_worker_gating;
#[cfg(feature = "maud")]
mod profile_conditional_surfaces;
mod repl_off_by_default;
#[cfg(feature = "repl")]
mod repl_registration;
#[cfg(feature = "db")]
mod repository_column_order;
// The capability-sandboxed plugin lane (#1609). Gated on `plugin-sandbox` (the
// runtime) and `test-support` (the shared WAT escape corpus), neither of which
// the Docker sweep's feature set enables — so the ignored timing benchmark in
// here is never picked up by that bare `--ignored` run.
#[cfg(all(feature = "plugin-sandbox", feature = "test-support"))]
mod plugin_sandbox;
// The grown capability vocabulary (#1632): the adversarial corpus for KV,
// outbound HTTP, DB, jobs, render hooks, quotas and the audit surface.
#[cfg(all(feature = "plugin-sandbox", feature = "test-support"))]
mod plugin_sandbox_capabilities;
#[cfg(feature = "push")]
mod push_end_to_end;
#[cfg(feature = "push")]
mod push_router;
#[cfg(all(feature = "db", feature = "push"))]
mod push_send_many_subscription_lookup_profile;
mod query_count_asserts;
mod query_structured;
#[cfg(feature = "redis")]
mod queue_dedicated_capacity;
mod queue_pinning;
mod range;
mod rate_limit_pipeline;
mod rate_limit_principal;
#[cfg(feature = "redis")]
mod rate_limit_redis_integration;
mod rate_limit_tenant_scope;
mod raw_router_escape_hatch;
#[cfg(feature = "db")]
mod read_your_writes_routing;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
mod ready_db_ping;
// A Postgres schema and a role per boundary. Docker.
#[cfg(all(feature = "db", not(feature = "sqlite")))]
mod boundary_roles_pg;
#[cfg(all(
    feature = "test-support",
    feature = "postgres",
    not(feature = "sqlite")
))]
mod role_statement_timeout;
mod route_groups;
// `test-support` exposes the monitor-step hook the test drives; the Docker
// sweep enables it, so the test still runs there.
#[cfg(all(feature = "db", feature = "test-support", not(feature = "sqlite")))]
mod replica_lag_pg;
// Redis `PING` health indicator (#3059).
#[cfg(feature = "redis")]
mod redis_health_indicator;
// ci.yml names the `--lib` Redis job-admin Docker tests by prefix filter; this
// fails when one of them stops matching (#1186). No feature gate: it only reads
// job.rs and ci.yml as text.
mod redis_job_admin_ci_coverage;
// ci.yml names the `--lib` Postgres relative-delay Docker tests by full test
// path; this fails if either is renamed (#2111 follow-up). No feature gate:
// it only reads job.rs and ci.yml as text.
mod pg_relative_delay_ci_coverage;
// ci.yml names the `--lib` Postgres claim Docker tests by full path. This
// module fails if a test gets a new name (#3182). It has no feature gate,
// because it reads job.rs and ci.yml as text.
mod pg_claim_ci_coverage;
// The Ledger capture covers only connections established after it installs,
// and nothing can run before `main` under `unsafe_code = "forbid"`. libtest
// starts tests in name order, and `__` sorts before every module here, so
// this test installs the capture before any other test connects. It is
// `#[ignore]`d so the `--ignored` Docker sweep runs it. It also fails when
// AUTUMN_LEDGER_CAPTURE_DIR is set and the capture did not turn on.
#[cfg(feature = "ledger-capture")]
#[test]
#[ignore = "installs the Ledger capture for the Docker sweep"]
fn __ledger_capture_installs_first() {
    autumn_web::ledger_capture::install();
    if std::env::var_os(autumn_web::ledger_capture::CAPTURE_DIR_ENV).is_some() {
        assert!(
            autumn_web::ledger_capture::enabled(),
            "AUTUMN_LEDGER_CAPTURE_DIR is set, but the capture could not open its output file"
        );
    }
}
// ci.yml runs the Bolt and Ledger profile gates (docs/perf/README.md). Reads
// ci.yml as text, so no feature gate.
mod perf_profile_gates_ci_coverage;
// Postgres tier of the bitemporal, tamper-evident record ledger (issue #1699).
// The Docker-free golden test lives in `tests/sqlite_ledger.rs`; this proves the
// Postgres fork (jsonb snapshot cast, Timestamptz binds, COALESCE unique index).
#[cfg(feature = "db")]
mod ledger_postgres;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
mod version_history_indexes_pg;
// Ledger findings/fix harness for the generated `ledger_as_of`/`ledger_diff`
// read path: profiles the unbounded full-chain read against a deep,
// production-shaped chain and (after the fix) the bounded replacement.
#[cfg(feature = "db")]
mod db_prelude;
#[cfg(feature = "db")]
mod ledger_as_of_deep_chain_profile;
#[cfg(feature = "db")]
mod repository_audit_actor;
#[cfg(feature = "db")]
mod repository_authorization;
#[cfg(feature = "db")]
mod repository_bulk_delete_commit_hooks;
#[cfg(feature = "db")]
mod repository_bulk_operations;
#[cfg(feature = "db")]
mod repository_commit_hooks_claim_ack_profile;
#[cfg(feature = "db")]
mod repository_cursor_page;
#[cfg(feature = "db")]
mod repository_dependent_destroy;
#[cfg(feature = "db")]
mod repository_dependent_ordering;
#[cfg(feature = "db")]
mod repository_empty_update;
#[cfg(feature = "db")]
mod repository_hooked_update_row_lock;
#[cfg(feature = "db")]
mod repository_nul_field;
// Ledger findings/fix harness for the `dependent(..., on_delete = destroy)`
// cascade's per-row loop: profiles a leaf child's reload-then-delete N+1 and
// (after the fix) the batched `dependent_delete_all` replacement.
#[cfg(feature = "http3")]
mod http3_serving;
#[cfg(feature = "tls")]
mod mtls_support;
#[cfg(feature = "db")]
mod repository_dependent_destroy_leaf_batch_profile;
#[cfg(feature = "db")]
mod repository_find_in_batches;
#[cfg(feature = "db")]
mod repository_find_or_create_by;
#[cfg(feature = "db")]
mod repository_from_shard;
#[cfg(feature = "db")]
mod repository_grouped_aggregates;
#[cfg(all(feature = "db", feature = "openapi"))]
mod repository_openapi;
#[cfg(feature = "db")]
mod repository_replica_routing;
#[cfg(feature = "db")]
mod repository_save_many_skip_invalid;
#[cfg(feature = "db")]
mod repository_scope_meta;
#[cfg(feature = "db")]
mod repository_scoped_query;
#[cfg(feature = "db")]
mod repository_search;
#[cfg(feature = "db")]
mod repository_upsert_many_advisory_lock_batching_profile;
#[cfg(feature = "http-client")]
mod request_id_propagation;
mod request_timeout;
#[cfg(feature = "db")]
mod retention;
#[cfg(all(feature = "markdown", feature = "maud"))]
mod rich_text;
mod route_macro;
mod routes_macro;
mod scheduled_coordination;
#[cfg(all(feature = "db", not(feature = "sqlite")))]
mod scheduled_coordination_pg;
mod schema_drift_guard;
mod scoped_tokens;
mod scoped_transaction_outcomes;
#[cfg(feature = "db")]
mod search_index_definition;
#[cfg(feature = "db")]
mod secret_digests;
mod secured_route;
mod security;
mod seo;
mod server_http_limits;
mod server_timing;
#[cfg(feature = "http-client")]
mod shadow_mirror;
#[cfg(feature = "db")]
mod shard_across_tenants_no_shard_set;
#[cfg(feature = "db")]
mod shard_local_jobs;
#[cfg(feature = "db")]
mod shard_map_guard;
#[cfg(feature = "db")]
mod sharding_across_tenants;
mod sharding_commit_hooks;
#[cfg(feature = "db")]
mod sharding_integration;
mod signed_webhooks;
mod sim_adaptive_admission;
mod sim_admission_criticality;
mod sim_advance_to;
mod sim_ambient_clock;
mod sim_ambient_modules;
mod sim_chaos_clock_skew_monotonic;
mod sim_circuit_breaker_slow_calls;
#[cfg(feature = "http-client")]
mod sim_client_throttle;
mod sim_clock_drain;
#[cfg(feature = "collab")]
mod sim_collab_convergence;
mod sim_cost_deferral;
mod sim_crash_at;
#[cfg(feature = "http-client")]
mod sim_deadline;
mod sim_default_entropy;
mod sim_delayed_enqueue;
mod sim_deterministic_ids;
mod sim_drain_stall;
mod sim_fault_plan;
mod sim_fault_plan_pg;
mod sim_idempotency_in_flight_ttl;
mod sim_interleave;
mod sim_job_clock;
mod sim_liveness_watchdog;
mod sim_llm_stub;
mod sim_monotonic_clock;
#[cfg(feature = "http-client")]
mod sim_net;
mod sim_rate_limit_clock;
#[cfg(feature = "http-client")]
mod sim_retry_budget;
mod sim_retry_storm;
#[cfg(feature = "http-client")]
mod sim_retry_storm_http;
mod sim_scheduled_ticks;
#[cfg(feature = "sla")]
mod sim_sla;
#[cfg(feature = "sla")]
mod sim_sla_replicas;
mod sim_strict_wall_clock;
mod sim_tenant_isolation;
mod sim_test_smoke;
mod sim_testapp_jobs;
#[cfg(feature = "sla")]
mod sla_obligation_macro;
#[cfg(feature = "db")]
mod soft_delete_cascade_batch;
#[cfg(all(feature = "db", feature = "test-support"))]
mod soft_delete_cascade_profile;
mod sqlite_ci_coverage;
mod sqlite_postgres_free;
#[cfg(feature = "db")]
mod sqlite_replicated_through;
#[cfg(feature = "db")]
mod sqlite_replication;
#[cfg(all(feature = "db", feature = "http-client"))]
mod sqlite_replication_s3;
#[cfg(feature = "db")]
mod sqlite_replication_wal;
#[cfg(feature = "ws")]
mod sse_replay;
mod static_serving;
mod step_up_route;
#[cfg(feature = "storage")]
mod storage_local_integration;
#[cfg(feature = "maud")]
mod stories;
#[cfg(all(feature = "system-tests", feature = "maud", feature = "htmx"))]
mod stories_browser;
#[cfg(feature = "system-tests")]
mod system_test_api;
#[cfg(feature = "db")]
mod table_boundaries;
#[cfg(feature = "db")]
mod tenancy;
mod tenancy_header_trust;
mod tenancy_unit;
mod tenant_bulkhead;
mod tenant_cell_quota;
mod tenant_cell_unit;
#[cfg(feature = "db")]
mod tenant_db_bulkhead;
mod test_app_integration;
mod test_db_integration;
// Per-test databases cloned from a migrated template. Docker.
mod test_db_isolated;
mod test_db_reset_table;
// `TestDb` pool connections outlive the test runtime that opened them. Docker.
#[cfg(feature = "db")]
mod testdb_cross_runtime;
mod throttle_route;
mod time_zone_integration;
#[cfg(feature = "tls")]
mod tls_alpn;
#[cfg(feature = "tls")]
mod tls_app_surface;
#[cfg(feature = "tls")]
mod tls_client_auth;
#[cfg(feature = "tls")]
mod tls_serving;
#[cfg(feature = "tls")]
mod tls_support;
mod transactional_test_integration;
#[cfg(all(feature = "db", feature = "i18n"))]
mod translatable_model;
#[cfg(feature = "i18n")]
mod translatable_request;
mod tx_isolation_retry_integration;
mod tx_local_timeouts;
#[cfg(feature = "db")]
mod validate_merged_model;
#[cfg(feature = "db")]
mod validate_on_insert;
#[cfg(feature = "db")]
mod validate_on_update_blind;
mod validate_patch_option_ip;
mod webhook_outbound;
#[cfg(feature = "db")]
mod webhook_outbound_dispatch_fanout_profile;
#[cfg(feature = "webmcp")]
mod webmcp;
#[cfg(all(feature = "system-tests", feature = "webmcp"))]
mod webmcp_browser;
#[cfg(feature = "webmcp")]
mod webmcp_shim;
#[cfg(feature = "maud")]
mod widget_css_coverage;
#[cfg(feature = "maud")]
mod widget_features;
#[cfg(all(
    feature = "system-tests",
    feature = "maud",
    feature = "htmx",
    feature = "plugin-conformance"
))]
mod widget_pack_browser;
#[cfg(feature = "maud")]
mod widgets_accordion;
#[cfg(feature = "maud")]
mod widgets_alert;
#[cfg(feature = "maud")]
mod widgets_avatar;
#[cfg(feature = "maud")]
mod widgets_badge;
#[cfg(feature = "widgets-charts")]
mod widgets_charts;
#[cfg(all(feature = "system-tests", feature = "maud", feature = "storage"))]
mod widgets_direct_upload_browser;
#[cfg(feature = "maud")]
mod widgets_drawer;
#[cfg(all(feature = "system-tests", feature = "maud"))]
mod widgets_drawer_browser;
#[cfg(feature = "widgets-social")]
mod widgets_infinite_feed;
#[cfg(all(feature = "system-tests", feature = "widgets-search"))]
mod widgets_keyboard_browser;
mod widgets_modal;
#[cfg(all(feature = "system-tests", feature = "maud"))]
mod widgets_popover_browser;
#[cfg(feature = "widgets-social")]
mod widgets_reaction_controls;
mod widgets_tabs;
#[cfg(feature = "maud")]
mod widgets_theme_toggle;
#[cfg(feature = "maud")]
mod widgets_toast;
#[cfg(all(feature = "system-tests", feature = "maud"))]
mod widgets_toast_browser;
#[cfg(feature = "maud")]
mod widgets_tooltip;
#[cfg(all(feature = "system-tests", feature = "maud"))]
mod widgets_tooltip_browser;
#[cfg(feature = "ws")]
mod ws_integration;
#[cfg(feature = "ws")]
mod ws_realtime_limits;
