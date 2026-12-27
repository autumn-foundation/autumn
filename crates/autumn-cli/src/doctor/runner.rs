//! The `doctor` entry point.

use autumn_web::config::{ProcessRole, Role};

#[cfg(feature = "tls")]
use super::acme_checks::acme_online_probe_domains;
use super::acme_checks::{
    acme_online_reachability_hosts, check_acme_ca_root_impl, check_acme_config_impl,
    check_acme_stored_cert_impl, check_tls_mode_impl, resolve_acme_ca_root_data,
    resolve_acme_doctor_config, resolve_acme_stored_cert_data, should_run_static_tls_check,
};
#[cfg(feature = "tls")]
use super::acme_preflight::check_acme_dns_credential_impl;
#[cfg(feature = "tls")]
use super::acme_preflight::check_acme_dns_propagation_impl;
use super::acme_preflight::{
    acme_covers_tenant_subdomains, check_acme_dns_for_challenge, check_acme_ports_for_challenge,
    check_acme_tenancy_domain_impl, probe_port,
};
#[cfg(feature = "tls")]
use super::acme_preflight::{resolve_acme_dns_credential, resolve_challenge_dns_visibility};
use super::alert_sources::{
    native_alert_transport_configured, resolve_alert_custom_channel, resolve_alert_destination,
    resolve_alert_enabled, resolve_alert_error_rate_threshold, resolve_alert_transports,
    resolve_compression_enabled, resolve_is_production, tailwind_enabled,
};
use super::alerts_mail::{
    check_alert_destination_impl, check_alert_error_rate_threshold_impl,
    check_alert_transports_impl, check_mail_unsubscribe_config_impl, check_oauth2_provider_impl,
};
use super::client_auth::check_client_auth_impl;
use super::config_checks::{
    check_deprecated_keys_impl, check_proxy_conflict_impl, check_rate_limit_key_strategy_impl,
    check_signing_secret_impl, check_tls_impl, check_trusted_hosts_impl,
};
use super::config_values::{active_profile, check_config_values, declared_profiles};
#[cfg(feature = "tls")]
use super::custom_domains::CustomDomainOwnershipProbe;
#[cfg(feature = "tls")]
use super::custom_domains::check_custom_domain_txt_impl;
#[cfg(feature = "tls")]
use super::custom_domains::resolve_custom_domain_txt;
use super::custom_domains::{
    CustomDomainProbe, MAX_CUSTOM_DOMAIN_PROBES, check_custom_domain_dns_impl,
    check_custom_domain_http01_impl, check_custom_domains_config_impl, probe_port_every_address,
    read_custom_domain_registry, resolve_custom_domain_dns, resolve_dns_points_here,
};
use super::db_checks::{check_database_roles, check_table_boundaries};
use super::edge::{
    check_edge_capabilities_impl, check_edge_routes_impl, check_edge_target_impl,
    edge_manifest_is_virtual_workspace_root, edge_virtual_workspace_warn, resolve_edge_capsule_bin,
};
use super::http3_iroh::{
    check_http3_impl, check_iroh_impl, resolve_http3_doctor_data, resolve_iroh_doctor_data,
};
use super::local_checks::{
    check_pg_client_tools, check_pg_client_tools_sqlite, check_port_bindable, check_rust_toolchain,
    check_stale_artifacts, check_tailwind_binary, check_toml_content, check_version_compat,
    find_all_profile_files, read_autumn_web_version, read_msrv, tcp_reachable,
};
use super::mail_sources::{
    detect_list_unsubscribe_usage, mail_transport_requires_from, resolve_effective_mail_transport,
    resolve_mail_from, resolve_mail_unsubscribe, resolve_oauth2_providers,
    resolve_unsubscribe_token_ttl_days, unsubscribe_dest_toml_type_invalid,
    unsubscribe_ttl_toml_type_invalid,
};
use super::media::{
    deploy_preflight_result, deploy_profile_config_load_check, media_doctor_tasks,
    media_ssh_target, resolve_deploy_doctor_config,
};
use super::ops_checks::{
    check_compression_impl, check_dotenv_impl, check_maintenance_mode, check_offsite_backup_impl,
    resolve_dotenv_state, resolve_offsite_backup_data,
};
use super::platform::{
    check_daemon_service_impl, check_platform_support_impl, resolve_daemon_service_report,
};
use super::plugins_deps::{
    applied_migration_versions, check_dependencies_impl, check_plugin_residue_impl,
    resolve_plugin_wirings,
};
use super::report::{
    compute_summary, exit_code, format_check_line, format_summary_line, to_json_output,
};
use super::role_sources::{
    check_manifest_roles, check_route_group_mounts, read_manifest_role_files,
    resolve_database_topology_from_sources, resolve_declared_queues,
    resolve_fleet_topology_with_pin, resolve_process_role_and_backend, resolve_queues_and_pin,
};
use super::runtime_sources::{
    resolve_active_profiles, resolve_auth_extractor_mounted, resolve_client_auth_doctor_data,
    resolve_deploy_db_backed_runtime, resolve_deploy_previous_signing_secrets,
    resolve_deploy_signing_secret, resolve_deprecations, resolve_optional_signing_secret,
    resolve_proxy_conflict_data, resolve_rate_limit_key_strategy, resolve_static_tls_presence,
    resolve_tls_doctor_data, resolve_tls_paths, resolve_trusted_hosts,
};
use super::source_scans::{
    check_gdpr_export_registration_impl, check_model_private_columns_impl,
    check_system_test_browser, resolve_gdpr_unregistered_tables,
    resolve_unprivate_sensitive_columns,
};
use super::toml_sources::get_merged_toml_table_runtime;
use super::topology::{
    check_database_backend_consistency, check_database_topology_contract, check_db_connectivity,
    check_db_role_connectivity, check_pending_migrations, check_pending_migrations_sqlite,
    check_process_role, check_queue_coverage_topology, check_replica_migrations,
    check_shard_config_resolvable, resolve_server_port, sqlite_primary_target_is_bootable,
};
use super::types::{CheckResult, CheckStatus, DoctorOptions};

// ─── Main entry point ─────────────────────────────────────────────────────────

/// Remedy printed when `[deploy] host` / `[deploy] hosts` are spelled in a way the
/// shared validator refuses (both keys set, a blank entry, a duplicate), or when
/// a host is not a valid SSH value.
///
/// A named constant so a unit test can pin its exact text: it is a `hint` field on
/// `CheckResult`, so it is emitted verbatim into `autumn doctor --json` as well as
/// the terminal, and a dropped `\` continuation would ship a run of spaces
/// mid-sentence on a machine-readable surface (issue #1621).
pub(super) const DEPLOY_HOST_SPELLING_HINT: &str = "Fix the [deploy] host spelling in autumn.toml — \
     set one of `host` (one server), `hosts` (a fleet) or `[[deploy.groups]]` (a role per \
     host group), never two, and use a plain SSH host (see `autumn deploy check`)";

/// Remedy printed on the SSH-reachability row when the host spelling itself is
/// broken, so there is no list to probe. See [`DEPLOY_HOST_SPELLING_HINT`].
pub(super) const DEPLOY_HOST_SPELLING_REACHABILITY_HINT: &str = "Fix the [deploy] host spelling in autumn.toml before probing reachability (see \
     `autumn deploy check`)";

/// Run all doctor checks and report results.
///
/// Checks are organised in two phases:
/// 1. **Config phase** (serial, fast) — file/env reads to decide which checks
///    to run and what data to pass them.
/// 2. **Check phase** (parallel) — every applicable check is spawned on its own
///    thread so that slow operations (TCP connect, subprocess calls) overlap.
///    Results are joined back in display order.
///
/// # Errors
///
/// A silent [`Exit`](crate::exit::Exit) with the summary's code when a check
/// fails, or warns under `--strict`. The report is already printed.
#[allow(clippy::too_many_lines)]
pub fn run(opts: DoctorOptions) -> Result<(), crate::exit::Exit> {
    type Task = Box<dyn FnOnce() -> CheckResult + Send>;

    let cli_version = env!("CARGO_PKG_VERSION");

    // The dependency audit runs in its own process group, so Ctrl+C does not
    // reach it. Stop it here, or it keeps Cargo's package-cache lock.
    let _ = ctrlc::set_handler(|| {
        crate::deps::stop_all();
        // The handler runs on its own thread with no way back to `main`, so it
        // ends the process with the shell's code for an interrupt.
        #[allow(clippy::exit)]
        std::process::exit(130);
    });

    if !opts.json {
        println!("\u{1F342} autumn doctor\n");
    }

    // ── Phase 1: config reads (serial, cheap) ────────────────────────────────
    let msrv = read_msrv().unwrap_or_else(|| crate::MSRV.to_owned());
    let web_ver = read_autumn_web_version();
    let toml_result = std::fs::read_to_string("autumn.toml");
    // Resolve the database topology, process role and jobs backend from the merged
    // active-profile config plus the `.env` overlay, as the runtime and `autumn migrate` do.
    // A URL or role set only by a profile or `.env` is invisible to the raw table, and missing
    // a SQLite target would run the Postgres-only checks. Env wins over the merged table.
    let (db_canonical, db_selected, _) = resolve_active_profiles();
    let merged_db_toml = get_merged_toml_table_runtime(&db_canonical, &db_selected);
    let db_denv: Box<dyn autumn_web::config::Env> =
        match autumn_web::dotenv::os_env_with_dotenv_for_profile(&db_canonical) {
            Ok(e) => Box::new(e),
            Err(_) => Box::new(autumn_web::config::OsEnv),
        };
    let db_topology = resolve_database_topology_from_sources(
        |key| db_denv.var(key).ok().filter(|value| !value.is_empty()),
        Some(&merged_db_toml),
    );
    let (process_role, jobs_backend) =
        resolve_process_role_and_backend(Some(&merged_db_toml), db_denv.as_ref());
    let port = resolve_server_port();
    let tailwind = tailwind_enabled();
    let signing_secret = resolve_optional_signing_secret();
    let trusted_hosts = resolve_trusted_hosts();
    let is_production = resolve_is_production();
    let rate_limit_key_strategy = resolve_rate_limit_key_strategy();
    let auth_extractor_mounted = resolve_auth_extractor_mounted();
    let compression_enabled = resolve_compression_enabled();
    let (alert_email, alert_webhook_configured, alert_webhook_url) = resolve_alert_destination();
    let alerts_enabled = resolve_alert_enabled();
    let alert_custom_channel = resolve_alert_custom_channel();
    let alert_error_rate_threshold = resolve_alert_error_rate_threshold();
    let (alert_pd_routing_key, alert_pd_url, alert_slack_url, alert_discord_url) =
        resolve_alert_transports();
    let proxy_conflict_data = resolve_proxy_conflict_data();
    let (dotenv_has_example, dotenv_has_env, dotenv_uncovered) = resolve_dotenv_state();

    // ── Phase 2: build tasks in display order ────────────────────────────────
    let mut tasks: Vec<Task> = Vec::new();

    // 0. Platform support tier (#1616). First, because it frames every check below: on
    // Windows a developer needs to know which journeys are native.
    tasks.push(Box::new(|| {
        check_platform_support_impl(std::env::consts::OS)
    }));

    // 0b. Daemon / OS-service readiness (#1639), next to the tier report it complements.
    let daemon_service = resolve_daemon_service_report();
    tasks.push(Box::new(move || check_daemon_service_impl(&daemon_service)));

    // 1. Rust toolchain
    tasks.push(Box::new(move || check_rust_toolchain(&msrv)));

    // 2. Version skew (only when autumn-web appears in the project's Cargo.toml)
    if let Some(web) = web_ver {
        tasks.push(Box::new(move || check_version_compat(cli_version, &web)));
    }

    // 3. autumn.toml
    match toml_result {
        Ok(content) => {
            // 3b. The values behind those keys. A file that is not TOML
            // already fails the row above.
            let base = toml::from_str::<toml::Table>(&content).ok();
            tasks.push(Box::new(move || check_toml_content(&content)));
            if let Some(base) = base {
                let files = find_all_profile_files().into_iter().map(|(name, _)| name);
                let declared = declared_profiles(&base, files);
                // As the loader: with no profile selected, a release build runs
                // as prod.
                let release = std::env::var("AUTUMN_IS_DEBUG").is_ok_and(|value| value == "0");
                let canonical = if db_selected.is_empty() && release {
                    "prod"
                } else {
                    db_canonical.as_str()
                };
                let active = active_profile(&declared, canonical, &db_selected);
                tasks.push(Box::new(move || check_config_values(&active, declared)));
            }
        }
        Err(_) => tasks.push(Box::new(|| CheckResult {
            name: "autumn_toml",
            status: CheckStatus::Warn,
            detail: Some("autumn.toml not found in current directory".into()),
            hint: Some("Run `autumn doctor` from your project root (where autumn.toml lives)"),
        })),
    }

    // 4+. Database topology and role-specific checks.
    let topology_for_check = db_topology.clone();
    tasks.push(Box::new(move || {
        check_database_topology_contract(&topology_for_check, is_production)
    }));

    // 4b. Process role vs. jobs backend: an unknown role fails (#3541). A split
    // web/worker role can't share the in-process `local` job queue across
    // separate processes — nor an in-memory SQLite database, which is private to
    // each of them.
    let split_topology_db_url = db_topology.primary_url.clone();
    tasks.push(Box::new(move || {
        check_process_role(
            &process_role,
            &jobs_backend,
            split_topology_db_url.as_deref(),
        )
    }));

    // 4c. Queue pinning coverage (#1623): warn if `jobs.pin` leaves a configured queue with no
    // worker anywhere. Read from the merged active-profile table so profile-specific
    // `jobs.queues` / `jobs.pin` are honored.
    let (queue_canonical, queue_selected, _) = resolve_active_profiles();
    let merged_jobs_toml = get_merged_toml_table_runtime(&queue_canonical, &queue_selected);
    let (configured_queues, jobs_pin) = resolve_queues_and_pin(Some(&merged_jobs_toml));
    // Precedence mirrors the runtime: `AUTUMN_ROLE` env, then merged-table `role`, then
    // `Combined`. An unknown role already fails the `process_role_backend` row, so fall back
    // to the default here and still report this row.
    let (queue_coverage_role, _) =
        resolve_process_role_and_backend(Some(&merged_jobs_toml), db_denv.as_ref());
    let queue_coverage_role =
        queue_coverage_role.unwrap_or_else(|_| Role::from(ProcessRole::Combined));
    // The declared fleet topology and the compiled `#[job(queue)]` set let `--strict` fail on
    // coverage (#1756). Absent both, `check_queue_coverage_topology` reports per process only.
    // Derived tiers inherit the `jobs.pin` this process resolves, env included.
    let fleet_topology = resolve_fleet_topology_with_pin(Some(&merged_jobs_toml), Some(&jobs_pin));
    let (declared_queues, declared_queues_manifest_error) =
        match resolve_declared_queues(Some(&merged_jobs_toml)) {
            Ok(queues) => (queues, None),
            // A corrupt manifest is a hard Fail below, never a silently narrowed
            // declared set (#2419).
            Err(err) => (Vec::new(), Some(err)),
        };
    tasks.push(Box::new(move || {
        check_queue_coverage_topology(
            &queue_coverage_role,
            &configured_queues,
            &jobs_pin,
            &declared_queues,
            fleet_topology.as_ref(),
            declared_queues_manifest_error.as_ref(),
        )
    }));

    // Route groups (#3544): every declared group needs a role that mounts it.
    // Read from the same merged active-profile table as the roles above.
    let route_groups_toml = merged_jobs_toml;
    let manifest_roles_toml = route_groups_toml.clone();
    tasks.push(Box::new(move || {
        check_route_group_mounts(Some(&route_groups_toml), |path| {
            std::fs::read_to_string(path).ok()
        })
    }));

    // Each role a deploy manifest names must be declared in autumn.toml.
    tasks.push(Box::new(move || {
        let files = read_manifest_role_files(std::path::Path::new("."));
        check_manifest_roles(Some(&manifest_roles_toml), &files)
    }));

    // A `sqlite://` primary boots only as the lone, single-backend, unsharded role;
    // `DatabaseConfig::validate` rejects a replica, shards, a mismatched legacy `url` or mixed
    // backends at boot. Shard presence uses the migrate resolver over the same `.env` overlay
    // and merged table, so doctor and the migration step agree.
    //
    // Keep the `Result`: a malformed `[[database.shards]]` entry is a boot failure, not
    // "no shards", and must withhold the connectivity Pass below.
    let shard_resolution = crate::migrate::try_resolve_shard_database_urls_from_sources(
        |key| db_denv.var(key),
        Some(&merged_db_toml),
    );
    let db_has_shards = shard_resolution
        .as_ref()
        .is_ok_and(|shards| !shards.is_empty());
    let malformed_shard_error = shard_resolution.err();
    let shards_malformed = malformed_shard_error.is_some();
    // The boot-time backend-consistency rule (`DatabaseConfig::validate`) runs whatever the
    // primary's backend: `sqlite_primary_target_is_bootable` only covers a SQLite primary,
    // not a Postgres primary with a `sqlite://` legacy URL, replica or shard. When it fails,
    // the per-role connectivity checks are withheld so a reachable primary cannot contradict it.
    let backend_consistent = autumn_web::config::database_backend_consistency(
        db_topology.legacy_url.as_deref(),
        db_topology.primary_url.as_deref(),
        db_topology.replica_url.as_deref(),
        db_has_shards,
    )
    .is_ok();
    // A no-database app has nothing to be inconsistent about.
    let db_configured = db_topology.primary_url.is_some()
        || db_topology.legacy_url.is_some()
        || db_topology.replica_url.is_some()
        || db_has_shards;
    if db_configured {
        let legacy = db_topology.legacy_url.clone();
        let primary = db_topology.primary_url.clone();
        let replica = db_topology.replica_url.clone();
        tasks.push(Box::new(move || {
            check_database_backend_consistency(
                legacy.as_deref(),
                primary.as_deref(),
                replica.as_deref(),
                db_has_shards,
            )
        }));
    }

    // A malformed `[[database.shards]]` entry blocks boot. Reported independently of
    // `db_configured`, since a shard-only config with a broken entry resolves no other role.
    if let Some(err) = malformed_shard_error {
        tasks.push(Box::new(move || check_shard_config_resolvable(&err)));
    }

    let sqlite_primary_bootable = sqlite_primary_target_is_bootable(
        db_topology.legacy_url.as_deref(),
        db_topology.primary_url.as_deref(),
        db_topology.replica_url.as_deref(),
        db_has_shards,
    );
    // An inconsistent backend or a malformed shard config already fails above; a reachable
    // primary must not add a contradictory connectivity Pass.
    if backend_consistent && !shards_malformed {
        if let Some(url) = db_topology.primary_url.clone() {
            let primary_for_pending = url.clone();
            let primary_is_sqlite = autumn_web::config::DatabaseBackend::detect(&url)
                == Some(autumn_web::config::DatabaseBackend::Sqlite);
            tasks.push(Box::new(move || {
                check_db_connectivity(&url, sqlite_primary_bootable)
            }));
            // `check_pending_migrations` is Postgres-specific (it suggests `diesel_cli
            // --features postgres`). SQLite migration tracking is deferred to #1906.
            if primary_is_sqlite {
                tasks.push(Box::new(check_pending_migrations_sqlite));
            } else {
                tasks.push(Box::new(move || {
                    check_pending_migrations(&primary_for_pending)
                }));
            }
        }

        if let Some(url) = db_topology.replica_url.clone() {
            tasks.push(Box::new(move || {
                check_db_role_connectivity("replica", &url, tcp_reachable, false)
            }));
        }

        if let (Some(primary_url), Some(replica_url)) = (
            db_topology.primary_url.clone(),
            db_topology.replica_url.clone(),
        ) {
            let fallback = db_topology.replica_fallback;
            tasks.push(Box::new(move || {
                check_replica_migrations(&primary_url, &replica_url, fallback)
            }));
        }
    }

    // 6. Port bindable
    tasks.push(Box::new(move || check_port_bindable(port)));

    // 7. Tailwind binary (only when build pipeline is present)
    if tailwind {
        tasks.push(Box::new(check_tailwind_binary));
    }

    // 7b. PostgreSQL client tools behind `autumn db backup` / `db restore`. On a
    // SQLite app these Postgres-only tools do not apply; see
    // `check_pg_client_tools_sqlite`.
    if db_topology
        .primary_url
        .as_deref()
        .and_then(autumn_web::config::DatabaseBackend::detect)
        == Some(autumn_web::config::DatabaseBackend::Sqlite)
    {
        tasks.push(Box::new(check_pg_client_tools_sqlite));
    } else {
        tasks.push(Box::new(check_pg_client_tools));
    }

    // 8. Signing-secret readiness (warn in dev, fail in prod when missing/weak)
    tasks.push(Box::new(move || {
        check_signing_secret_impl(signing_secret.as_deref(), is_production)
    }));
    tasks.push(Box::new(move || {
        check_trusted_hosts_impl(&trusted_hosts, is_production)
    }));

    // 8-deploy. Deploy preflight (#1607), only when `[deploy]` is configured, reusing the
    // graders behind `autumn deploy check`. The offline graders always run; the SSH probe
    // needs `--online`, so doctor stays offline and deterministic by default.
    //
    // `[deploy]` comes from the merged active-profile table, so a block set only by a profile
    // is graded and `--online` probes the effective host.
    let (deploy_canonical, deploy_selected, _) = resolve_active_profiles();
    let merged_deploy_toml = get_merged_toml_table_runtime(&deploy_canonical, &deploy_selected);
    // `AUTUMN_DEPLOY__*` overrides are read through the profile-aware `.env` overlay, as
    // `AutumnConfig::load` layers dotenv. A malformed `.env` falls back to the bare OS env.
    let deploy_denv: Box<dyn autumn_web::config::Env> =
        match autumn_web::dotenv::os_env_with_dotenv_for_profile(&deploy_canonical) {
            Ok(e) => Box::new(e),
            Err(_) => Box::new(autumn_web::config::OsEnv),
        };
    let (deploy_cfg, deploy_config_check) =
        resolve_deploy_doctor_config(&merged_deploy_toml, deploy_denv.as_ref());
    if let Some(check) = deploy_config_check {
        tasks.push(Box::new(move || check));
    }
    if let Some(deploy_cfg) = deploy_cfg {
        // The ambient profile decided `deploy_cfg` and its `[deploy] profile`. The secret and
        // DB values must resolve under that deploy profile, the one the uploaded unit boots
        // under, as `load_runtime_config` in `deploy/runtime_config.rs` does in its two-phase reload.
        let deploy_profile_raw = crate::deploy::trimmed_deploy_profile(&deploy_cfg.profile);
        let deploy_profile_canonical =
            crate::deploy::canonicalize_deploy_profile(&deploy_profile_raw);
        let merged_deploy_toml =
            get_merged_toml_table_runtime(&deploy_profile_canonical, &deploy_profile_raw);
        // The same overlay `load_runtime_config` uses: `.env.<deploy>` loads and `AUTUMN_ENV`
        // reads as the deploy profile.
        let deploy_denv: Box<dyn autumn_web::config::Env> =
            match crate::deploy::deploy_profile_env_overlay(&deploy_profile_raw) {
                Ok(e) => Box::new(e),
                Err(_) => Box::new(autumn_web::config::OsEnv),
            };
        // `get_merged_toml_table_runtime` drops a malformed or unreadable
        // `autumn-<profile>.toml` silently. Run `deploy check`'s own lenient load (#2063) so
        // that file fails here too, while plugin-owned roots such as `[media]` still pass.
        if let Some(check) =
            deploy_profile_config_load_check(&deploy_profile_raw, deploy_denv.as_ref())
        {
            tasks.push(Box::new(move || check));
        }
        // From the merged deploy-profile table, not the raw `autumn.toml` that
        // `resolve_optional_signing_secret` reads, so a profile-only secret is seen.
        let deploy_signing =
            resolve_deploy_signing_secret(&merged_deploy_toml, deploy_denv.as_ref());
        // Rotation secrets accepted during a grace window are validated at boot
        // with the same rule as the current secret, so grade them here from the
        // same merged table (no env override exists for `previous_secrets`).
        let deploy_previous_signing_result =
            resolve_deploy_previous_signing_secrets(&merged_deploy_toml);
        // Resolved under the deploy profile, env overlay first, then the merged table, as
        // `AutumnConfig::load()` sees it.
        let deploy_db_topology = resolve_database_topology_from_sources(
            |key| deploy_denv.var(key).ok().filter(|value| !value.is_empty()),
            Some(&merged_deploy_toml),
        );
        // A shard-only app has no control `primary_url`, so fall back to the first shard's
        // primary, as `autumn migrate` targets each shard. A replica is not writable and does
        // not count. The fallible resolver is used because the exiting one would end
        // `autumn doctor --json` before it prints its result.
        let deploy_shards_result = crate::migrate::try_resolve_shard_database_urls_from_sources(
            |key| deploy_denv.var(key),
            Some(&merged_deploy_toml),
        );
        // Mirrors `collect_preflight` in `deploy/preflight_run.rs`: a resolved URL or shard, not a bare
        // `[database]` table, which a tuning-only `pool_size` would create. `primary_url`
        // already folds in the legacy `url`.
        let deploy_db_configured = deploy_db_topology.primary_url.is_some()
            || deploy_db_topology.replica_url.is_some()
            || deploy_shards_result
                .as_ref()
                .is_ok_and(|shards| !shards.is_empty());
        let deploy_db_url_result = deploy_shards_result.map(|deploy_shards| {
            deploy_db_topology
                .primary_url
                .or_else(|| deploy_shards.into_iter().next().map(|(_, url)| url))
        });
        // A postgres jobs or scheduler backend needs a pool at startup, so a writable DB URL
        // is required even with no migrations dir and no `[database]` section.
        let deploy_db_backed_runtime =
            resolve_deploy_db_backed_runtime(&merged_deploy_toml, deploy_denv.as_ref());

        // Deploy checks grade against the `[deploy] profile` (default `prod`), not the ambient
        // `is_production`, which is false on a dev box. Aliases such as `Production` normalize
        // as in `deploy check`.
        let deploy_is_production = crate::deploy::is_production_profile(Some(
            &crate::deploy::canonicalize_deploy_profile(&deploy_cfg.profile),
        ));

        // Host presence is checked offline; only the TCP probe needs `--online`. The target
        // list (`host`, or a `hosts` fleet, #1621) goes through the validator `deploy check`
        // uses, so a malformed spelling fails `deploy_host` here too.
        //
        // One check per grader name even for a fleet: the name is a `--json` key, so per-host
        // detail goes in the detail text. See `crate::deploy::DOCTOR_PREFLIGHT_GRADERS`.
        let deploy_hosts = crate::deploy::deploy_host_list(&deploy_cfg);
        let media_hosts = deploy_hosts.clone();
        tasks.push(Box::new({
            let deploy_hosts = deploy_hosts.clone();
            move || match &deploy_hosts {
                Ok(hosts) => deploy_preflight_result(
                    "deploy_host",
                    crate::deploy::grade_deploy_hosts_present(hosts),
                ),
                Err(message) => CheckResult {
                    name: "deploy_host",
                    status: CheckStatus::Fail,
                    detail: Some(message.clone()),
                    hint: Some(DEPLOY_HOST_SPELLING_HINT),
                },
            }
        }));
        if opts.online {
            let ssh_port = deploy_cfg.ssh_port;
            tasks.push(Box::new(move || match &deploy_hosts {
                Ok(hosts) => deploy_preflight_result(
                    crate::deploy::DOCTOR_PREFLIGHT_GRADERS[0],
                    crate::deploy::grade_fleet_ssh_reachability(
                        hosts,
                        ssh_port,
                        std::time::Duration::from_secs(5),
                    ),
                ),
                // No host list to probe. Still report the check, so the `--json` key set
                // does not change.
                Err(message) => CheckResult {
                    name: crate::deploy::DOCTOR_PREFLIGHT_GRADERS[0],
                    status: CheckStatus::Fail,
                    detail: Some(message.clone()),
                    hint: Some(DEPLOY_HOST_SPELLING_REACHABILITY_HINT),
                },
            }));
        }

        match deploy_previous_signing_result {
            Ok(deploy_previous_signing) => {
                tasks.push(Box::new(move || {
                    deploy_preflight_result(
                        crate::deploy::DOCTOR_PREFLIGHT_GRADERS[1],
                        crate::deploy::grade_signing_secret(
                            deploy_signing.as_deref(),
                            &deploy_previous_signing,
                            deploy_is_production,
                        ),
                    )
                }));
            }
            Err(msg) => {
                // Fails on every profile: `AutumnConfig::load()` deserializes the field as
                // `Vec<String>` and refuses anything else.
                tasks.push(Box::new(move || CheckResult {
                    name: crate::deploy::DOCTOR_PREFLIGHT_GRADERS[1],
                    status: CheckStatus::Fail,
                    detail: Some(format!(
                        "security.signing_secret.previous_secrets is present but invalid: {msg}"
                    )),
                    hint: Some(
                        "Set security.signing_secret.previous_secrets to an array of strings \
                         (see `autumn deploy check`).",
                    ),
                }));
            }
        }
        match deploy_db_url_result {
            Ok(deploy_db_url) => {
                tasks.push(Box::new(move || {
                    deploy_preflight_result(
                        crate::deploy::DOCTOR_PREFLIGHT_GRADERS[2],
                        crate::deploy::grade_database_url(
                            deploy_db_url.as_deref(),
                            std::path::Path::new("migrations"),
                            deploy_db_configured,
                            deploy_db_backed_runtime,
                        ),
                    )
                }));
            }
            Err(msg) => {
                // A malformed `[[database.shards]]` entry fails the check instead of exiting,
                // so `autumn doctor --json` still emits valid JSON.
                tasks.push(Box::new(move || CheckResult {
                    name: crate::deploy::DOCTOR_PREFLIGHT_GRADERS[2],
                    status: CheckStatus::Fail,
                    detail: Some(format!("[[database.shards]] is present but invalid: {msg}")),
                    hint: Some(
                        "Fix the [[database.shards]] entries in autumn.toml so each has a string \
                         `name` and `primary_url` with unique names (see `autumn deploy check`)",
                    ),
                }));
            }
        }
        tasks.push(Box::new(|| {
            deploy_preflight_result(
                crate::deploy::DOCTOR_PREFLIGHT_GRADERS[3],
                crate::deploy::grade_migrate_check(std::path::Path::new("migrations")),
            )
        }));

        // MediaMTX host checks (#1974), from the same `[media]` subtree `deploy
        // up` reads. Offline: the config-only checks. `--online`: all six over SSH.
        match crate::deploy::media::media_host_config_from_value(toml::Value::Table(
            merged_deploy_toml,
        )) {
            Ok((media_cfg, ffmpeg_bin)) if media_cfg.enabled => {
                let host = opts.online.then(|| {
                    media_ssh_target(&media_hosts, &deploy_cfg)
                        .map(|target| move || crate::deploy::exec::SshExecutor::new(target.clone()))
                });
                tasks.extend(media_doctor_tasks(&media_cfg, &ffmpeg_bin, host));
            }
            Ok(_) => {}
            Err(err) => tasks.push(Box::new(move || CheckResult {
                name: "media_config",
                status: CheckStatus::Fail,
                detail: Some(format!("[media] is present but invalid: {err}")),
                hint: Some("Fix the `[media.mediamtx]` / `[media.ffmpeg]` keys in autumn.toml"),
            })),
        }
    }

    // 8a. Direct-HTTPS certificate readiness (#1603): validate `[server.tls]` cert and
    // key, warn on near-expiry, fail on expired. Skipped for ACME-only deployments; see
    // `should_run_static_tls_check`.
    //
    // ACME is read from the merged active-profile table, as `resolve_tls_paths()` reads
    // the static paths, so a profile-only `[server.tls.acme]` is not mistaken for static TLS.
    let (acme_canonical, acme_selected, _) = resolve_active_profiles();
    let merged_acme_toml = get_merged_toml_table_runtime(&acme_canonical, &acme_selected);
    let acme_config = resolve_acme_doctor_config(Some(&merged_acme_toml));
    // The canonical profile, not the raw env value: the runtime maps `production` to `prod`
    // before loading `config/credentials/<profile>.toml.enc` (#1620).
    let acme_credentials_profile = if acme_canonical.trim().is_empty() {
        "dev".to_owned()
    } else {
        acme_canonical.trim().to_ascii_lowercase()
    };
    let tenancy_base_domain = merged_acme_toml
        .get("tenancy")
        .and_then(toml::Value::as_table)
        .and_then(|t| t.get("base_domain"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned);

    // Key presence, not value: `TlsConfig::validate` keys static mode on `is_some()`, so
    // `cert_path = ""` alongside `[server.tls.acme]` is a mixed config the runtime rejects.
    let (has_static_cert, has_static_key) = resolve_static_tls_presence();

    // A non-empty pair, gating the inspection below. An empty path alongside ACME skips it,
    // since the mixed-mode Fail already fired.
    let (has_cert_path, has_key_path) = resolve_tls_paths()
        .map_or((false, false), |(cert, key)| {
            (!cert.as_os_str().is_empty(), !key.as_os_str().is_empty())
        });
    let static_cert_key_present = has_cert_path && has_key_path;

    if let Some(mode_fail) =
        check_tls_mode_impl(has_static_cert, has_static_key, acme_config.is_some())
    {
        tasks.push(Box::new(move || mode_fail));
    }

    if should_run_static_tls_check(acme_config.is_some(), static_cert_key_present) {
        let tls_data = resolve_tls_doctor_data();
        tasks.push(Box::new(move || check_tls_impl(&tls_data)));
    }

    // HTTP/3: the TLS dependency, the UDP reminder, the Linux receive buffer.
    let http3_data = resolve_http3_doctor_data();
    tasks.push(Box::new(move || check_http3_impl(&http3_data)));

    // iroh: the key file, the relay and lookup modes, the cluster transport.
    let iroh_data = resolve_iroh_doctor_data();
    tasks.push(Box::new(move || check_iroh_impl(&iroh_data)));

    // 8a-ter. Mutual TLS (#1640): grade the client-CA bundle and CRL offline, from the merged
    // table. Runs in both static and ACME modes: client auth is independent of how the
    // server's own certificate is provisioned.
    let client_auth_data = resolve_client_auth_doctor_data(
        merged_acme_toml
            .get("server")
            .and_then(toml::Value::as_table)
            .and_then(|s| s.get("tls"))
            .and_then(toml::Value::as_table),
    );
    tasks.push(Box::new(move || check_client_auth_impl(&client_auth_data)));

    // 8a-bis. Automatic ACME provisioning (issue #1608). When [server.tls.acme]
    // is configured: always inspect the stored certificate offline (expiry), and
    // — only under --online — actively probe port reachability and DNS.
    if let Some(acme) = acme_config {
        // An ACME config the runtime refuses to boot fails here, and the stored-cert and
        // online probes are skipped: there is nothing valid to inspect.
        if let Some(config_fail) = check_acme_config_impl(&acme) {
            tasks.push(Box::new(move || config_fail));
        } else {
            // Offline: stored certificate expiry. Only the namespace the runtime loads from,
            // `{cache_dir}/{directory_label}/`, never a sibling one.
            let stored = resolve_acme_stored_cert_data(
                &acme.cache_dir,
                &acme.directory_label,
                &acme.domains,
            );
            tasks.push(Box::new(move || check_acme_stored_cert_impl(&stored)));

            // Offline: the private-CA trust anchor, if one is configured. A bad
            // path here fails every order at the TLS handshake, so it is graded
            // even though no network probe is involved.
            let ca_root = resolve_acme_ca_root_data(
                acme.ca_root_path.as_deref(),
                acme.ca_root_error.as_deref(),
                &acme.directory_label,
            );
            tasks.push(Box::new(move || check_acme_ca_root_impl(&ca_root)));

            // Offline: the DNS-01 provider credential (#1620), read as the runtime reads it:
            // the encrypted credentials store overlaid with AUTUMN_ACME_DNS_*. That needs
            // autumn-web's `acme` feature, pulled in by `tls`; without it the check warns.
            #[cfg(feature = "tls")]
            {
                let credential = resolve_acme_dns_credential(
                    &acme,
                    &acme_credentials_profile,
                    std::path::Path::new("."),
                );
                tasks.push(Box::new(move || {
                    check_acme_dns_credential_impl(&credential)
                }));
            }
            #[cfg(not(feature = "tls"))]
            if acme.dns.is_some() || acme.dns_error.is_some() {
                tasks.push(Box::new(|| CheckResult {
                    name: "acme_dns_credential",
                    status: CheckStatus::Warn,
                    detail: Some(
                        "this autumn binary was built without the `tls` feature, so the DNS-01 \
                         provider credential cannot be read or validated"
                            .to_owned(),
                    ),
                    hint: Some("Rebuild the CLI with the `tls` feature to run this check"),
                }));
            }

            // Offline: does the certificate actually cover the tenant subdomains
            // `[tenancy] base_domain` will serve? A base domain the certificate
            // does not cover means every tenant host serves a name mismatch.
            let tenancy_base = tenancy_base_domain;
            let tenancy_domains = acme.domains.clone();
            let covers = tenancy_base
                .as_deref()
                .is_some_and(|base| acme_covers_tenant_subdomains(base, &tenancy_domains));
            tasks.push(Box::new(move || {
                check_acme_tenancy_domain_impl(tenancy_base.as_deref(), &tenancy_domains, covers)
            }));

            // Tenant custom domains (#1635). Offline: the section itself, read
            // alongside the registry on disk so the cap can be compared
            // against what is actually registered.
            let cd_cfg = acme.custom_domains.clone();
            let cd_error = acme.custom_domains_error.clone();
            let registered = cd_cfg
                .as_ref()
                .filter(|cd| cd.enabled)
                .map(|cd| read_custom_domain_registry(&cd.store_dir))
                .unwrap_or_default();
            let cd_ingress = cd_cfg
                .as_ref()
                .filter(|cd| cd.enabled)
                .map(autumn_web::config::CustomDomainsConfig::ingress);
            // Every ingress target a tenant can point at: the CNAME hostname for a subdomain,
            // the A/AAAA addresses for an apex, which cannot carry a CNAME. Each is probed.
            let http01_targets: Vec<String> = cd_ingress.as_ref().map_or_else(Vec::new, |ing| {
                ing.hostname
                    .iter()
                    .cloned()
                    .chain(ing.ipv4.iter().map(ToString::to_string))
                    .chain(ing.ipv6.iter().map(ToString::to_string))
                    .collect()
            });
            #[cfg(feature = "tls")]
            let txt_resolvers = cd_cfg
                .as_ref()
                .and_then(|cd| cd.resolver_addrs().ok())
                .unwrap_or_default();
            let registry_read = registered.clone();
            tasks.push(Box::new(move || {
                check_custom_domains_config_impl(
                    cd_cfg.as_ref(),
                    cd_error.as_deref(),
                    &registry_read,
                )
                .unwrap_or_else(|| {
                    CheckResult {
                    name: "custom_domains",
                    status: CheckStatus::Pass,
                    detail: Some(
                        "no [server.tls.acme.custom_domains] section: tenants cannot connect their \
                         own domains"
                            .to_owned(),
                    ),
                    hint: None,
                }
                })
            }));

            // Online: does each registered domain still point here? An active domain that has
            // moved away will fail its next renewal. Bounded, and the bound is reported.
            if opts.online {
                let registered = registered.domains;
                let total = registered.len();
                // The ingress every registered domain is graded against — the
                // deployment's, not this CLI host's.
                let probe_ingress = cd_ingress.unwrap_or_default();
                for (index, (hostname, tenant, status, token)) in registered
                    .into_iter()
                    .take(MAX_CUSTOM_DOMAIN_PROBES)
                    .enumerate()
                {
                    // A pending domain also needs its ownership TXT token
                    // (#2642). A settled one proved it already, and a record
                    // with no token is either grandfathered or given one at
                    // the next start.
                    #[cfg(feature = "tls")]
                    if let (Some(token), "pending_dns") = (token, status.as_str()) {
                        let (hostname, tenant) = (hostname.clone(), tenant.clone());
                        let resolvers = txt_resolvers.clone();
                        tasks.push(Box::new(move || {
                            let txt = resolve_custom_domain_txt(&hostname, &token, &resolvers);
                            check_custom_domain_txt_impl(&CustomDomainOwnershipProbe {
                                hostname,
                                tenant,
                                token,
                                txt,
                            })
                        }));
                    }
                    #[cfg(not(feature = "tls"))]
                    let _ = token;
                    let probe_ingress = probe_ingress.clone();
                    tasks.push(Box::new(move || {
                        let dns = resolve_custom_domain_dns(&hostname, &probe_ingress);
                        let mut result = check_custom_domain_dns_impl(&CustomDomainProbe {
                            hostname,
                            tenant,
                            status,
                            dns,
                        });
                        // Say once, on the last probe, that the sweep was
                        // partial — silently checking 25 of 1,000 would read as
                        // a clean bill of health for 975 unprobed domains.
                        if index + 1 == MAX_CUSTOM_DOMAIN_PROBES && total > MAX_CUSTOM_DOMAIN_PROBES
                        {
                            let detail = result.detail.take().unwrap_or_default();
                            result.detail = Some(format!(
                                "{detail} (probed the first {MAX_CUSTOM_DOMAIN_PROBES} of {total} \
                                 registered domains)"
                            ));
                        }
                        result
                    }));
                }
            }

            // Tenant certificates are always HTTP-01, so port 80 must be open at the ingress
            // even when the deployment's own certificate uses DNS-01.
            if opts.online {
                for target in http01_targets {
                    tasks.push(Box::new(move || {
                        let probed = probe_port_every_address(&target, 80);
                        check_custom_domain_http01_impl(&target, &probed)
                    }));
                }
            }

            // Probe every configured domain: issuance orders an authorization for each, so
            // probing the first alone can pass while issuance fails.
            if opts.online {
                let dns01 = acme.dns.is_some();
                for host in acme_online_reachability_hosts(&acme) {
                    let d80 = host.clone();
                    tasks.push(Box::new(move || {
                        let p80 = probe_port(&d80, 80);
                        let p443 = probe_port(&d80, 443);
                        check_acme_ports_for_challenge(&d80, p80, p443, dns01)
                    }));
                    let d_dns = host;
                    tasks.push(Box::new(move || {
                        let outcome = resolve_dns_points_here(&d_dns);
                        check_acme_dns_for_challenge(&d_dns, &outcome, dns01)
                    }));
                }

                // Online: can public DNS answer for the zone's _acme-challenge
                // name at all? The CA reads the challenge record from public
                // DNS, so a broken delegation fails every DNS-01 order however
                // correctly the record is written (#1620).
                #[cfg(feature = "tls")]
                if let Some(dns_cfg) = acme.dns.clone() {
                    let resolvers = dns_cfg.resolver_addrs().unwrap_or_default();
                    for domain in acme_online_probe_domains(&acme) {
                        let fqdn = autumn_web::acme::dns::challenge_fqdn(&domain);
                        let resolvers = resolvers.clone();
                        tasks.push(Box::new(move || {
                            let visibility = resolve_challenge_dns_visibility(&fqdn, &resolvers);
                            check_acme_dns_propagation_impl(&fqdn, &visibility)
                        }));
                    }
                }
            }
        }
    }

    // 8b. Rate-limit key-strategy misconfiguration
    tasks.push(Box::new(move || {
        check_rate_limit_key_strategy_impl(&rate_limit_key_strategy, auth_extractor_mounted)
    }));

    // 8c. Conflicting trusted-proxy configuration (new vs. deprecated fields)
    tasks.push(Box::new(move || {
        check_proxy_conflict_impl(&proxy_conflict_data)
    }));

    // 8d. Deprecated config key usage
    let deprecated_keys = resolve_deprecations();
    tasks.push(Box::new(move || {
        check_deprecated_keys_impl(&deprecated_keys)
    }));

    // 9. OAuth2 provider checks (client_id and client_secret validation)
    let oauth2_providers = resolve_oauth2_providers();
    for p in oauth2_providers {
        tasks.push(Box::new(move || {
            check_oauth2_provider_impl(&p.name, &p.client_id, &p.client_secret, is_production)
        }));
    }

    // 9b. List-Unsubscribe wiring: fail closed in prod when a `#[mailer]` declares
    // `list_unsubscribe` but no unsubscribe destination is configured. Profile selection
    // mirrors `resolve_profile_input`: a blank AUTUMN_ENV is ignored before falling back to
    // AUTUMN_PROFILE, so it cannot downgrade a prod selection to dev.
    let raw_mail_profile = std::env::var("AUTUMN_ENV")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| {
            std::env::var("AUTUMN_PROFILE")
                .ok()
                .filter(|v| !v.trim().is_empty())
        })
        .unwrap_or_else(|| "dev".to_owned());
    let selected_input = raw_mail_profile.trim().to_owned();
    let normalized_profile = match selected_input.to_lowercase().as_str() {
        "prod" | "production" => "prod".to_owned(),
        "dev" | "development" | "" => "dev".to_owned(),
        other => other.to_owned(),
    };
    let merged_mail_toml = get_merged_toml_table_runtime(&normalized_profile, &selected_input);
    let (unsub_base_url, unsub_mailto) = resolve_mail_unsubscribe(Some(&merged_mail_toml));
    // As the runtime: a valid env override wins, then `[mail].transport`, then the profile
    // default (`log` for `dev`, `disabled` otherwise).
    let effective_transport = resolve_effective_mail_transport(
        std::env::var("AUTUMN_MAIL__TRANSPORT").ok(),
        merged_mail_toml
            .get("mail")
            .and_then(toml::Value::as_table)
            .and_then(|m| m.get("transport"))
            .and_then(toml::Value::as_str),
        &normalized_profile,
    );
    let mail_transport_disabled = effective_transport == "disabled";
    let unsub_token_ttl_days = resolve_unsubscribe_token_ttl_days(Some(&merged_mail_toml));
    let unsub_ttl_toml_type_invalid = unsubscribe_ttl_toml_type_invalid(Some(&merged_mail_toml));
    let unsub_dest_toml_type_invalid = unsubscribe_dest_toml_type_invalid(Some(&merged_mail_toml));
    let has_list_unsubscribe_usage = detect_list_unsubscribe_usage();
    tasks.push(Box::new(move || {
        // A non-string destination fails the runtime's typed load; in the untyped table it
        // would look absent.
        if unsub_dest_toml_type_invalid {
            return CheckResult {
                name: "mail_unsubscribe",
                status: CheckStatus::Fail,
                detail: Some(
                    "mail.unsubscribe_base_url and mail.unsubscribe_mailto must be strings; a \
                     non-string TOML value (e.g. an integer or array) fails configuration loading \
                     before the app can boot"
                        .into(),
                ),
                hint: Some(
                    "Set mail.unsubscribe_base_url / mail.unsubscribe_mailto to quoted string values",
                ),
            };
        }
        // A non-integer TTL fails the runtime's typed load; `resolve_unsubscribe_token_ttl_days`
        // would default it silently.
        if unsub_ttl_toml_type_invalid {
            return CheckResult {
                name: "mail_unsubscribe",
                status: CheckStatus::Fail,
                detail: Some(
                    "mail.unsubscribe_token_ttl_days must be an integer number of days; a \
                     non-integer TOML value (e.g. a quoted string or a float) fails configuration \
                     loading before the app can boot"
                        .into(),
                ),
                hint: Some(
                    "Set mail.unsubscribe_token_ttl_days to a bare integer, e.g. unsubscribe_token_ttl_days = 30",
                ),
            };
        }
        check_mail_unsubscribe_config_impl(
            has_list_unsubscribe_usage,
            unsub_base_url.as_deref(),
            unsub_mailto.as_deref(),
            mail_transport_disabled,
            is_production,
            unsub_token_ttl_days,
        )
    }));

    // 10. Stale artifacts (warn only, never fail)
    tasks.push(Box::new(check_stale_artifacts));

    // 11. Maintenance mode state
    tasks.push(Box::new(check_maintenance_mode));

    // 12. Compression (warn in production when disabled)
    tasks.push(Box::new(move || {
        check_compression_impl(compression_enabled, is_production)
    }));

    // 12a. Operator alerts (warn in production when no destination configured).
    //      An email with a disabled transport installs no alert channel, as runtime
    //      `mailer.is_disabled()` decides, so it does not count as a destination.
    let mail_transport_usable = !mail_transport_disabled;
    // SMTP also needs a valid `[mail] from`: alert mail sets no per-message `from`, and an
    // unparsable value aborts boot in `MailerBuilder::build`. Empty when unset.
    let mail_from = resolve_mail_from(Some(&merged_mail_toml)).unwrap_or_default();
    let transport_requires_from = mail_transport_requires_from(&effective_transport);
    // A native transport (PagerDuty / Slack / Discord) counts as a destination, as in
    // `AlertConfig::has_destination`.
    let alert_native_configured = native_alert_transport_configured(
        &alert_pd_routing_key,
        &alert_slack_url,
        &alert_discord_url,
    );
    tasks.push(Box::new(move || {
        check_alert_destination_impl(
            alerts_enabled,
            &alert_email,
            alert_webhook_configured,
            &alert_webhook_url,
            mail_transport_usable,
            is_production,
            &mail_from,
            transport_requires_from,
            alert_custom_channel,
            alert_native_configured,
        )
    }));

    // 12a2. `[alerts] error_rate_threshold` sanity: a non-finite or out-of-(0,1]
    //       value silently breaks the 5xx alert (the runtime falls back to the
    //       default). Warn in production so the operator fixes the config.
    tasks.push(Box::new(move || {
        check_alert_error_rate_threshold_impl(&alert_error_rate_threshold, is_production)
    }));

    // 12a3. Native alert transports (#1630): a configured PagerDuty / Slack / Discord
    //       destination needs a well-formed routing key or absolute URL. Warns in production.
    tasks.push(Box::new(move || {
        check_alert_transports_impl(
            &alert_pd_routing_key,
            &alert_pd_url,
            &alert_slack_url,
            &alert_discord_url,
            is_production,
        )
    }));

    // 12b. Local-dev `.env` handling (warn on `.env.example` without `.env`,
    //      or a present-but-ungitignored `.env`).
    tasks.push(Box::new(move || {
        check_dotenv_impl(dotenv_has_example, dotenv_has_env, &dotenv_uncovered)
    }));

    // 12c. Offsite backup config presence (issue #1619): informational when
    //      unconfigured; flags an unset bucket, a shared bucket without opt-in,
    //      or credentials that aren't ready. Never prints credential values.
    tasks.push(Box::new(|| {
        check_offsite_backup_impl(&resolve_offsite_backup_data())
    }));

    // 13. System-test browser (warn if missing; not all projects use system tests)
    tasks.push(Box::new(check_system_test_browser));

    // 14. GDPR export/erasure registration (warn when auth starter is present
    //     but #[repository] models are not registered in GdprRegistry).
    //     File-system work runs inside the task so it overlaps with other checks.
    tasks.push(Box::new(|| {
        let has_auth_starter = std::path::Path::new("src/routes/auth.rs").exists();
        let unregistered = resolve_gdpr_unregistered_tables();
        check_gdpr_export_registration_impl(
            has_auth_starter,
            &unregistered.iter().map(String::as_str).collect::<Vec<_>>(),
        )
    }));

    // 15. Model column privacy (issue #1374): warn when a `#[model]` has a
    //     sensitively-named column (password/token/secret/*_hash) that is not
    //     marked `#[private]`, so it would leak into JSON responses.
    tasks.push(Box::new(|| {
        let found = resolve_unprivate_sensitive_columns();
        check_model_private_columns_impl(&found)
    }));

    // A virtual workspace root has no sources of its own, so the edge checks warn instead of
    // scanning the wrong directory and passing (#2244).
    let edge_virtual_workspace_root =
        edge_manifest_is_virtual_workspace_root(std::path::Path::new("."));

    // 16. Edge capsule toolchain (#1790): `#[edge]` routes need the wasm32-wasip1 std
    //     library, or `autumn build` cannot emit the capsule.
    tasks.push(Box::new(move || {
        if edge_virtual_workspace_root {
            return edge_virtual_workspace_warn("edge_target");
        }
        let capsule_bin = resolve_edge_capsule_bin(std::path::Path::new("."));
        let scan = crate::edge_scan::resolve_edge_scan_with_extra_file(
            std::path::Path::new("."),
            &[],
            capsule_bin.as_deref(),
        );
        // Probe the toolchain only when the answer can matter: a project with no
        // #[edge] routes must not pay for a `rustc` spawn on every doctor run.
        let installed = !scan.is_empty() && crate::build::edge_target_installed();
        check_edge_target_impl(&scan, installed)
    }));

    // 17. Edge route wiring (#1790): an `#[edge]` handler with an auth guard fails the build,
    //     an unregistered one is never served, and a missing capsule bin leaves nothing to
    //     compile. A capsule bin outside `src/` is scanned too (#2244).
    tasks.push(Box::new(move || {
        if edge_virtual_workspace_root {
            return edge_virtual_workspace_warn("edge_routes");
        }
        let capsule_bin = resolve_edge_capsule_bin(std::path::Path::new("."));
        let scan = crate::edge_scan::resolve_edge_scan_with_extra_file(
            std::path::Path::new("."),
            &[],
            capsule_bin.as_deref(),
        );
        let capsule_bin_exists = capsule_bin.is_some_and(|p| p.exists());
        check_edge_routes_impl(&scan, capsule_bin_exists)
    }));

    // 17b. Edge capabilities (#1790): warn on each `#[edge]` route that needs something
    //      the edge cannot provide.
    tasks.push(Box::new(move || {
        if edge_virtual_workspace_root {
            return edge_virtual_workspace_warn("edge_capabilities");
        }
        let capsule_bin = resolve_edge_capsule_bin(std::path::Path::new("."));
        let scan = crate::edge_scan::resolve_edge_scan_with_extra_file(
            std::path::Path::new("."),
            &[],
            capsule_bin.as_deref(),
        );
        check_edge_capabilities_impl(&scan)
    }));

    // 18. Orphaned plugin residue (#1631): a dependency with no mount, a mount with no
    //     dependency, or migrations still applied for a removed plugin. The migration half is
    //     best effort: `__diesel_schema_migrations` has no source column, so versions are
    //     attributed only through each plugin's declared list, and reading the history needs a
    //     database and the `diesel` CLI. Without them only the two static findings report.
    let residue_database_url = db_topology.primary_url.clone().or(db_topology.legacy_url);
    tasks.push(Box::new(move || {
        let wirings = resolve_plugin_wirings(std::path::Path::new("."), || {
            residue_database_url
                .as_deref()
                .map_or_else(Vec::new, applied_migration_versions)
        });
        check_plugin_residue_impl(&wirings)
    }));

    // 19. Dependency advisories and policy (#1633): the lockfile graded against `deny.toml`
    //     with the same auditor as the #1600 CI gate. Offline and bounded, so a `cargo
    //     metadata` stuck on Cargo's package-cache lock reports no verdict instead of hanging.
    tasks.push(Box::new(|| {
        check_dependencies_impl(&crate::deps::evaluate_within(
            std::path::Path::new("."),
            crate::deps::DOCTOR_BUDGET,
        ))
    }));

    // 20. Table-ownership boundaries (#3549). Only when the app declares them.
    let boundaries_path = std::path::Path::new(autumn_web::graph::boundaries::CONFIG_FILE);
    if boundaries_path.exists() {
        tasks.push(Box::new(move || check_table_boundaries(boundaries_path)));
    }

    // 21. The database role of each boundary. It connects to the
    //     database, so it runs with `--strict` or `--online` only.
    if boundaries_path.exists() && (opts.strict || opts.online) {
        let primary = db_topology.primary_url;
        let roles = crate::db::grants::role_urls(
            Some(&merged_db_toml),
            db_denv.as_ref(),
            primary.as_deref(),
        );
        tasks.push(Box::new(move || {
            check_database_roles(boundaries_path, primary.as_deref(), roles)
        }));
    }

    // ── Phase 3: spawn all tasks concurrently ────────────────────────────────
    run_doctor_tasks(tasks, opts)
}

pub(super) fn run_doctor_tasks(
    tasks: Vec<Box<dyn FnOnce() -> CheckResult + Send>>,
    opts: DoctorOptions,
) -> Result<(), crate::exit::Exit> {
    #[allow(clippy::needless_collect)]
    let handles: Vec<std::thread::JoinHandle<CheckResult>> =
        tasks.into_iter().map(std::thread::spawn).collect();

    // Join in spawn order so results print in check order.
    let results: Vec<CheckResult> = handles
        .into_iter()
        .map(|h| {
            h.join().unwrap_or_else(|_| CheckResult {
                name: "internal_error",
                status: CheckStatus::Fail,
                detail: Some("a check panicked unexpectedly".into()),
                hint: None,
            })
        })
        .collect();

    let summary = compute_summary(&results);
    let code = exit_code(&summary, opts.strict);

    if opts.json {
        println!("{}", to_json_output(&results, &summary));
    } else {
        for r in &results {
            println!("{}", format_check_line(r));
        }
        println!();
        println!("{}", format_summary_line(&summary, code));
    }

    crate::exit::Exit::check(code)
}
