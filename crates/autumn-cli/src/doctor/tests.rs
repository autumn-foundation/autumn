#[cfg(any(not(feature = "tls"), test))]
use super::acme_checks::acme_cert_id;
use super::acme_checks::{
    AcmeCaRootData, AcmeDoctorConfig, acme_directory_label, acme_online_probe_domains,
    acme_online_reachability_hosts, check_acme_ca_root_impl, check_acme_config_impl,
    check_acme_stored_cert_impl, check_tls_mode_impl, configured_acme_cert_pair,
    parse_acme_directory, resolve_acme_ca_root_data, resolve_acme_doctor_config,
    resolve_acme_stored_cert_data, should_run_static_tls_check,
};
use super::acme_preflight::{
    ChallengeDnsVisibility, DnsCredentialOutcome, DnsPointsHere, PortReachability,
    acme_covers_tenant_subdomains, check_acme_dns_credential_impl, check_acme_dns_for_challenge,
    check_acme_dns_propagation_impl, check_acme_ports_for_challenge,
    check_acme_tenancy_domain_impl,
};
use super::alert_sources::{
    native_alert_transport_configured, normalize_alert_profile,
    resolve_alert_custom_channel_from_sources, resolve_alert_destination_from_sources,
    resolve_alert_enabled_from_sources, resolve_alert_error_rate_threshold_from_sources,
};
#[cfg(feature = "tls")]
use super::alerts_mail::is_valid_alert_mailbox_doctor;
use super::alerts_mail::{
    check_alert_destination_impl, check_alert_error_rate_threshold_impl,
    check_alert_transports_impl, check_mail_unsubscribe_config_impl, check_oauth2_provider_impl,
    is_absolute_http_url_doctor, is_absolute_https_url_doctor, is_valid_https_base_url_doctor,
    is_valid_mailto_address_doctor,
};
use super::client_auth::{ClientAuthDoctorData, check_client_auth_impl};
use super::config_checks::{
    ProxyConflictData, TlsDoctorData, check_deprecated_keys_impl, check_proxy_conflict_impl,
    check_rate_limit_key_strategy_impl, check_signing_secret_impl, check_tls_impl,
    check_trusted_hosts_impl,
};
use super::custom_domains::{
    CustomDomainDns, CustomDomainOwnershipProbe, CustomDomainProbe, CustomDomainRegistryRead,
    CustomDomainTxt, check_custom_domain_dns_impl, check_custom_domain_http01_impl,
    check_custom_domain_txt_impl, check_custom_domains_config_impl, grade_custom_domain_txt,
    grade_dns_points_here, ingress_contains, is_public_ip, probe_port_every_address,
    read_custom_domain_registry, resolve_custom_domain_dns,
};
use super::edge::{
    EDGE_CAPSULE_BIN, EDGE_CAPSULE_BIN_DIR, check_edge_capabilities_impl, check_edge_routes_impl,
    check_edge_target_impl, edge_manifest_is_virtual_workspace_root, resolve_edge_capsule_bin,
};
use super::http3_iroh::{
    HTTP3_RMEM_MAX_RECOMMENDED, Http3DoctorData, IrohAppAccess, IrohClusterAccess, IrohDoctorData,
    IrohKeyFile, check_http3_impl, check_iroh_impl, http3_doctor_data_from, iroh_doctor_data_from,
};
use super::local_checks::{
    check_pg_client_tools_impl, check_pg_client_tools_sqlite, check_pg_client_tools_with,
    check_port_bindable_impl, check_rust_toolchain_impl, check_tailwind_binary_at,
    check_tailwind_binary_at_with_executable_probe, check_toml_content, check_version_compat,
    rust_toolchain_failure, tailwind_not_evaluated,
};
use super::mail_sources::{
    file_declares_list_unsubscribe, mail_transport_requires_from, resolve_effective_mail_transport,
    resolve_oauth2_providers_from_sources, resolve_unsubscribe_token_ttl_days_from_sources,
    scan_dir_for_list_unsubscribe, strip_rust_comments, unsubscribe_dest_toml_type_invalid,
    unsubscribe_ttl_toml_type_invalid,
};
use super::media::{deploy_profile_config_load_check, resolve_deploy_doctor_config};
use super::ops_checks::{
    OffsiteBackupData, check_compression_impl, check_dotenv_impl, check_maintenance_mode,
    check_offsite_backup_impl, cred_env_present, gitignore_covers, is_secret_dotenv_filename,
    offsite_shares_active_app_bucket,
};
use super::plugins_deps::{
    check_plugin_residue_impl, parse_applied_migration_versions, resolve_plugin_wirings,
};
use super::report::{
    compute_summary, exit_code, format_check_line, format_summary_line, glyph, to_json_output,
};
#[cfg(test)]
use super::role_sources::resolve_fleet_topology;
use super::role_sources::{
    DeclaredQueuesManifestError, autumn_role_values, check_manifest_roles,
    check_route_group_mounts, helm_value_roles, read_manifest_role_files,
    resolve_database_topology_from_sources, resolve_declared_queues,
    resolve_declared_queues_from_sources, resolve_fleet_topology_with_pin,
    resolve_process_role_and_backend, resolve_process_role_and_backend_from_sources,
    resolve_queues_and_pin_from_sources,
};
use super::runner::{DEPLOY_HOST_SPELLING_HINT, DEPLOY_HOST_SPELLING_REACHABILITY_HINT};
use super::runtime_sources::{
    any_tls_env_var_set_in, parse_config_bool, resolve_client_auth_doctor_data,
    resolve_deploy_previous_signing_secrets, resolve_deploy_signing_secret,
    resolve_tls_paths_from_sources, static_tls_env_presence_in, static_tls_presence_from,
};
use super::source_scans::{
    UnprivateSensitiveColumn, attr_line_is_model, browser_candidate_paths,
    cargo_toml_features_has_key, check_gdpr_export_registration_impl,
    check_model_private_columns_impl, check_system_test_browser, column_name_is_sensitive,
    scan_source_for_gdpr_registrations, scan_source_for_unprivate_sensitive_columns,
};
use super::toml_sources::{
    deep_merge, get_merged_toml_table_runtime_with, inline_profile_lookup_names,
    override_file_lookup_names,
};
use super::topology::{
    DoctorDatabaseTopology, DoctorReplicaFallback, FleetTopology,
    check_database_backend_consistency, check_database_topology_contract, check_db_connectivity,
    check_db_role_connectivity, check_pending_migrations_sqlite, check_process_role,
    check_queue_coverage, check_queue_coverage_topology, check_replica_migration_versions,
    check_shard_config_resolvable, check_split_topology_on_local, parse_db_host_port,
    parse_latest_applied_migration_version, sqlite_primary_target_is_bootable,
};
use super::types::{CheckResult, CheckStatus, DoctorDeprecation, PluginWiring, Summary};

use super::*;

// ── Edge capsule preflight (#1790) ───────────────────────────────────────

fn edge_scan_of(src: &str) -> crate::edge_scan::EdgeScan {
    crate::edge_scan::scan_sources(&[("src/routes.rs", src)])
}

/// One marked, registered, guard-free handler — the healthy shape.
fn healthy_edge_scan() -> crate::edge_scan::EdgeScan {
    edge_scan_of("#[edge]\nfn greet() {}\nfn wire() { edge_routes![greet]; }")
}

/// #1621. Both hints are `hint` fields on `CheckResult`, so
/// they are serialized verbatim into `autumn doctor --json`; a dropped `\`
/// line continuation bakes the source indentation into the message as a long
/// run of spaces mid-sentence. Pin the exact text.
#[test]
fn deploy_host_spelling_hints_carry_no_line_continuation_gutter() {
    assert_eq!(
        DEPLOY_HOST_SPELLING_HINT,
        "Fix the [deploy] host spelling in autumn.toml \u{2014} set one of `host` (one \
             server), `hosts` (a fleet) or `[[deploy.groups]]` (a role per host group), never \
             two, and use a plain SSH host (see `autumn deploy check`)",
    );
    assert_eq!(
        DEPLOY_HOST_SPELLING_REACHABILITY_HINT,
        "Fix the [deploy] host spelling in autumn.toml before probing reachability \
             (see `autumn deploy check`)",
    );
    for hint in [
        DEPLOY_HOST_SPELLING_HINT,
        DEPLOY_HOST_SPELLING_REACHABILITY_HINT,
    ] {
        assert!(
            !hint.contains("   "),
            "a run of spaces mid-sentence means a `\\` continuation was dropped: {hint}",
        );
    }
}

#[test]
fn edge_target_passes_without_edge_routes() {
    let scan = edge_scan_of("#[get(\"/\")]\nfn home() {}");
    // Passes whether or not the wasm target happens to be installed.
    for installed in [true, false] {
        let r = check_edge_target_impl(&scan, installed);
        assert_eq!(r.status, CheckStatus::Pass);
        assert_eq!(r.detail.as_deref(), Some("no #[edge] routes"));
        assert!(r.hint.is_none());
    }
}

#[test]
fn edge_target_passes_when_installed() {
    let r = check_edge_target_impl(&healthy_edge_scan(), true);
    assert_eq!(r.status, CheckStatus::Pass);
    assert!(r.detail.unwrap().contains("wasm32-wasip1"));
}

#[test]
fn edge_target_fails_with_rustup_hint_when_missing() {
    let r = check_edge_target_impl(&healthy_edge_scan(), false);
    assert_eq!(r.status, CheckStatus::Fail);
    let detail = r.detail.unwrap();
    assert!(detail.contains("1 #[edge] route(s)"), "{detail}");
    assert!(detail.contains("src/routes.rs"), "{detail}");
    assert_eq!(r.hint, Some("Run `rustup target add wasm32-wasip1`"));
}

#[test]
fn edge_routes_passes_without_edge_routes() {
    let r = check_edge_routes_impl(&edge_scan_of("fn home() {}"), false);
    assert_eq!(r.status, CheckStatus::Pass);
    assert_eq!(r.detail.as_deref(), Some("no #[edge] routes"));
}

#[test]
fn edge_routes_passes_when_registered_with_a_capsule_bin() {
    let r = check_edge_routes_impl(&healthy_edge_scan(), true);
    assert_eq!(r.status, CheckStatus::Pass);
    assert!(r.detail.unwrap().contains("1 #[edge] route(s) registered"));
}

#[test]
fn edge_routes_warns_on_an_unregistered_handler() {
    let scan = edge_scan_of("#[edge]\nfn greet() {}");
    let r = check_edge_routes_impl(&scan, true);
    assert_eq!(r.status, CheckStatus::Warn);
    assert!(
        r.detail.unwrap().contains("greet @ src/routes.rs:2"),
        "the warning must name the handler and its location"
    );
    assert!(r.hint.unwrap().contains("edge_routes![]"));
}

#[test]
fn edge_capabilities_passes_without_edge_routes() {
    let r = check_edge_capabilities_impl(&edge_scan_of("fn plain() {}"));
    assert_eq!(r.status, CheckStatus::Pass);
    assert_eq!(r.detail.as_deref(), Some("no #[edge] routes"));
}

#[test]
fn edge_capabilities_passes_for_supported_capabilities() {
    let scan = edge_scan_of("#[edge(needs(kv))]\nfn note(cache: EdgeCache) {}");
    let r = check_edge_capabilities_impl(&scan);
    assert_eq!(r.status, CheckStatus::Pass, "{:?}", r.detail);
}

/// The scan is a best guess (it cannot see `mod` reachability, target
/// cfgs or every alias), so doctor warns. rustc is the authority, and
/// `autumn build` stops on a real case.
#[test]
fn edge_capabilities_warns_on_a_capability_the_edge_cannot_provide() {
    let scan = edge_scan_of(
        "#[get(\"/d\")]\n#[edge(needs(db))]\nfn dash(db: Db) {}\nfn wire() { edge_routes![dash]; }",
    );
    let r = check_edge_capabilities_impl(&scan);
    assert_eq!(r.status, CheckStatus::Warn);
    let detail = r.detail.unwrap();
    assert!(detail.contains("dash @ src/routes.rs:3"), "{detail}");
    assert!(detail.contains("needs(db)"), "{detail}");
    assert!(detail.contains("`Db`"), "{detail}");
    let hint = r.hint.unwrap();
    assert!(hint.contains("needs(kv)"), "{hint}");
    assert!(hint.contains("Remove #[edge]"), "{hint}");
}

#[test]
fn edge_routes_fails_on_an_auth_guarded_handler() {
    // The `#[edge]` macro rejects this pair; doctor catches it pre-build.
    let scan = edge_scan_of("#[edge]\n#[secured]\nfn dash() {}\nfn wire() { edge_routes![dash]; }");
    let r = check_edge_routes_impl(&scan, true);
    assert_eq!(r.status, CheckStatus::Fail);
    let detail = r.detail.unwrap();
    assert!(detail.contains("dash @ src/routes.rs:3"), "{detail}");
    assert!(detail.contains("#[secured]"), "{detail}");
    assert!(r.hint.unwrap().contains("unauthenticated read-path"));
}

#[test]
fn edge_routes_guard_failure_outranks_registration_warning() {
    // Both problems present: the build-breaking one must be reported.
    let scan = edge_scan_of("#[edge]\n#[authorize(\"admin\")]\nfn dash() {}");
    assert_eq!(
        check_edge_routes_impl(&scan, false).status,
        CheckStatus::Fail
    );
}

#[test]
fn edge_routes_warns_when_the_capsule_bin_is_missing() {
    let r = check_edge_routes_impl(&healthy_edge_scan(), false);
    assert_eq!(r.status, CheckStatus::Warn);
    assert!(
        r.detail.unwrap().contains("src/bin/edge-capsule.rs"),
        "the warning must name the file to create"
    );
    assert!(r.hint.unwrap().contains("autumn_edge::serve"));
}

// ── Virtual workspace root (issue #2244) ─────────────────────────────────

#[test]
fn virtual_workspace_root_true_for_workspace_without_package() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\"]\n",
    )
    .unwrap();
    assert!(edge_manifest_is_virtual_workspace_root(dir.path()));
}

#[test]
fn virtual_workspace_root_false_for_a_normal_package() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    assert!(!edge_manifest_is_virtual_workspace_root(dir.path()));
}

#[test]
fn virtual_workspace_root_false_for_workspace_with_own_package() {
    // A workspace root with its own [package] has sources of its own, so it is not a
    // virtual root.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"app\"]\n\n[package]\nname = \"root\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    assert!(!edge_manifest_is_virtual_workspace_root(dir.path()));
}

#[test]
fn virtual_workspace_root_false_when_manifest_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!edge_manifest_is_virtual_workspace_root(dir.path()));
}

/// A comment mentioning `[package]` must not read as a real one — parsed
/// keys, not a text search (Codex review on #2739, P2).
#[test]
fn virtual_workspace_root_true_despite_a_comment_mentioning_package() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "# each member has a [package] table\n[workspace]\nmembers = [\"app\"]\n",
    )
    .unwrap();
    assert!(edge_manifest_is_virtual_workspace_root(dir.path()));
}

// ── Edge-capsule bin resolution (issue #2244) ────────────────────────────

#[test]
fn resolve_edge_capsule_bin_none_without_a_manifest() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(resolve_edge_capsule_bin(dir.path()), None);
}

#[test]
fn resolve_edge_capsule_bin_conventional_path_by_default() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    assert_eq!(
        resolve_edge_capsule_bin(dir.path()),
        Some(dir.path().join(EDGE_CAPSULE_BIN))
    );
}

/// Cargo accepts a directory-style bin target (`src/bin/edge-capsule/
/// main.rs`) exactly like the flat-file one for autobin discovery and
/// for a pathless `[[bin]] name = "edge-capsule"` entry. Without
/// checking for it, this resolver always points at the flat file, so
/// `edge_routes` wrongly reports the capsule bin as missing even though
/// Cargo builds it (Codex review on #2739, round 5, P2).
#[test]
fn resolve_edge_capsule_bin_recognizes_the_directory_style_layout() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("src/bin/edge-capsule")).unwrap();
    std::fs::write(dir.path().join(EDGE_CAPSULE_BIN_DIR), "fn main() {}\n").unwrap();
    assert_eq!(
        resolve_edge_capsule_bin(dir.path()),
        Some(dir.path().join(EDGE_CAPSULE_BIN_DIR))
    );
}

/// A package literally named `edge-capsule` gets an implicit
/// `src/main.rs` bin target of that same name — Cargo's own default
/// binary naming rule, verified directly via `cargo metadata` — with no
/// `[[bin]]` entry needed at all. Without checking for it, this
/// resolver falls back to the (nonexistent) `src/bin/edge-capsule.rs`
/// convention, so `autumn doctor` wrongly reports the capsule missing
/// even though `autumn build` finds and compiles it via real Cargo
/// metadata (Codex review on #2739, round 22, P2).
#[test]
fn resolve_edge_capsule_bin_recognizes_the_package_named_edge_capsules_main_rs() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"edge-capsule\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    assert_eq!(
        resolve_edge_capsule_bin(dir.path()),
        Some(dir.path().join("src/main.rs"))
    );
}

/// Same package name, but no `src/main.rs` at all (a library-only
/// package that merely happens to be named `edge-capsule`) — falls
/// through to the ordinary `src/bin/` convention like any other package.
#[test]
fn resolve_edge_capsule_bin_falls_back_to_convention_when_package_named_edge_capsule_has_no_main_rs()
 {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"edge-capsule\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    assert_eq!(
        resolve_edge_capsule_bin(dir.path()),
        Some(dir.path().join(EDGE_CAPSULE_BIN))
    );
}

#[test]
fn resolve_edge_capsule_bin_none_when_autobins_disabled_and_undeclared() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nautobins = false\n",
    )
    .unwrap();
    assert_eq!(resolve_edge_capsule_bin(dir.path()), None);
}

#[test]
fn resolve_edge_capsule_bin_honors_a_custom_path() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nautobins = false\n\n\
             [[bin]]\nname = \"edge-capsule\"\npath = \"cmd/edge.rs\"\n",
    )
    .unwrap();
    assert_eq!(
        resolve_edge_capsule_bin(dir.path()),
        Some(dir.path().join("cmd/edge.rs"))
    );
}

#[test]
fn resolve_edge_capsule_bin_explicit_entry_without_path_uses_convention() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n\
             [[bin]]\nname = \"edge-capsule\"\n",
    )
    .unwrap();
    assert_eq!(
        resolve_edge_capsule_bin(dir.path()),
        Some(dir.path().join(EDGE_CAPSULE_BIN))
    );
}

/// A pathless explicit `[[bin]] name = "edge-capsule"` entry, when the
/// PACKAGE is also named "edge-capsule", resolves to `src/main.rs` —
/// verified via `cargo metadata` on exactly this manifest shape. Before
/// this fix, the explicit-`[[bin]]`-loop returned `conventional()`
/// unconditionally for a pathless entry, never reaching the
/// package-named-edge-capsule check below it, so `autumn doctor`
/// reported the capsule missing even though `autumn build` (which reads
/// real Cargo metadata) found and compiled it (Codex review on #2739,
/// round 22, P2).
#[test]
fn resolve_edge_capsule_bin_explicit_entry_without_path_on_the_edge_capsule_package_uses_main_rs() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"edge-capsule\"\nversion = \"0.1.0\"\n\n\
             [[bin]]\nname = \"edge-capsule\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    assert_eq!(
        resolve_edge_capsule_bin(dir.path()),
        Some(dir.path().join("src/main.rs"))
    );
}

#[test]
fn resolve_edge_capsule_bin_ignores_an_unrelated_bin_entry() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n\
             [[bin]]\nname = \"cli\"\npath = \"src/bin/cli.rs\"\n",
    )
    .unwrap();
    assert_eq!(
        resolve_edge_capsule_bin(dir.path()),
        Some(dir.path().join(EDGE_CAPSULE_BIN))
    );
}

#[test]
fn offsite_backup_pass_when_unconfigured() {
    let r = check_offsite_backup_impl(&OffsiteBackupData::default());
    assert_eq!(r.status, CheckStatus::Pass);
    assert!(r.detail.unwrap().contains("not disaster recovery"));
}

#[test]
fn offsite_backup_fail_when_bucket_unset() {
    let data = OffsiteBackupData {
        configured: true,
        ..Default::default()
    };
    let r = check_offsite_backup_impl(&data);
    assert_eq!(r.status, CheckStatus::Fail);
    assert!(r.detail.unwrap().contains("bucket is unset"));
}

#[test]
fn offsite_backup_fail_on_shared_bucket_without_optin() {
    let data = OffsiteBackupData {
        configured: true,
        bucket: Some("shared".to_owned()),
        shared_bucket_without_optin: true,
        ..Default::default()
    };
    let r = check_offsite_backup_impl(&data);
    assert_eq!(r.status, CheckStatus::Fail);
    assert!(r.detail.unwrap().contains("same as the app"));
}

#[test]
fn doctor_shared_bucket_matches_runtime_guard() {
    // A stale [storage.s3] bucket equal to the offsite bucket is shared only when the
    // backend is S3; otherwise `--strict` would false-fail a local or disabled app.
    assert!(!offsite_shares_active_app_bucket(
        false,
        Some("shared"),
        None,
        Some("shared"),
        None
    ));
    // Feeding that into the check: not shared → no --strict failure.
    let local_data = OffsiteBackupData {
        configured: true,
        bucket: Some("shared".to_owned()),
        access_key_env: Some("K".to_owned()),
        secret_key_env: Some("S".to_owned()),
        access_key_env_set: true,
        secret_key_env_set: true,
        shared_bucket_without_optin: false, // gated off by backend != S3
    };
    assert_ne!(
        check_offsite_backup_impl(&local_data).status,
        CheckStatus::Fail
    );

    // An app endpoint left `None` (AWS default) and an explicit AWS regional endpoint
    // canonicalize equal, so the same bucket is shared, as the runtime guard decides.
    assert!(offsite_shares_active_app_bucket(
        true,
        Some("shared"),
        Some("https://s3.us-east-1.amazonaws.com"),
        Some("shared"),
        None,
    ));
    // Both endpoints None (AWS default on both sides), same bucket → shared.
    assert!(offsite_shares_active_app_bucket(
        true,
        Some("shared"),
        None,
        Some("shared"),
        None
    ));
    // Different bucket → not shared even on S3.
    assert!(!offsite_shares_active_app_bucket(
        true,
        Some("offsite"),
        None,
        Some("appbucket"),
        None
    ));
    // Genuinely different endpoints (AWS vs self-hosted MinIO) → not shared.
    assert!(!offsite_shares_active_app_bucket(
        true,
        Some("shared"),
        Some("https://minio.example:9000"),
        Some("shared"),
        None,
    ));
}

#[test]
fn offsite_backup_warn_when_credentials_not_ready() {
    // Bucket set, env var names configured, but the vars aren't exported.
    let data = OffsiteBackupData {
        configured: true,
        bucket: Some("offsite".to_owned()),
        access_key_env: Some("OFF_KEY".to_owned()),
        secret_key_env: Some("OFF_SECRET".to_owned()),
        access_key_env_set: false,
        secret_key_env_set: false,
        shared_bucket_without_optin: false,
    };
    let r = check_offsite_backup_impl(&data);
    assert_eq!(r.status, CheckStatus::Warn);
    // Names the situation, never a credential value.
    let detail = r.detail.unwrap();
    assert!(detail.contains("credentials are not ready"));
    assert!(!detail.contains("supersecret"));
}

#[test]
fn offsite_backup_pass_when_ready() {
    let data = OffsiteBackupData {
        configured: true,
        bucket: Some("offsite".to_owned()),
        access_key_env: Some("OFF_KEY".to_owned()),
        secret_key_env: Some("OFF_SECRET".to_owned()),
        access_key_env_set: true,
        secret_key_env_set: true,
        shared_bucket_without_optin: false,
    };
    let r = check_offsite_backup_impl(&data);
    assert_eq!(r.status, CheckStatus::Pass);
    assert!(r.detail.unwrap().contains("offsite backups configured"));
}

#[test]
fn cred_env_present_honors_dotenv_supplied_creds() {
    // Readiness reads the profile-aware overlay (real env + `.env.<profile>`), so a
    // credential set only in `.env.prod` counts as ready.
    let overlay = autumn_web::config::MockEnv::new().with("OFF_SECRET", "from-dot-env-prod");
    assert!(cred_env_present(&overlay, Some("OFF_SECRET")));
    // Absent / unnamed / blank-name / empty-value => not present.
    assert!(!cred_env_present(&overlay, Some("MISSING")));
    assert!(!cred_env_present(&overlay, None));
    assert!(!cred_env_present(&overlay, Some("   ")));
    let empty = autumn_web::config::MockEnv::new().with("OFF_SECRET", "");
    assert!(!cred_env_present(&empty, Some("OFF_SECRET")));
}

#[test]
fn known_toml_sections_includes_backup() {
    assert!(KNOWN_TOML_SECTIONS.contains(&"backup"));
}

#[test]
fn model_private_columns_pass_when_none_flagged() {
    let r = check_model_private_columns_impl(&[]);
    assert_eq!(r.status, CheckStatus::Pass);
}

#[test]
fn pg_client_tools_pass_when_all_present() {
    let r = check_pg_client_tools_impl(&[]);
    assert_eq!(r.status, CheckStatus::Pass);
    assert!(r.hint.is_none());
}

#[test]
fn pg_client_tools_warn_lists_missing() {
    let r = check_pg_client_tools_impl(&["pg_dump", "pg_restore"]);
    assert_eq!(r.status, CheckStatus::Warn);
    let detail = r.detail.unwrap();
    assert!(detail.contains("pg_dump"));
    assert!(detail.contains("pg_restore"));
    assert!(r.hint.unwrap().contains("AUTUMN_PG_BIN_DIR"));
}

/// Regression: doctor must honour the same tool-discovery precedence as
/// `db backup`/`restore`. When the tools are reachable via a candidate `bin`
/// directory (e.g. `AUTUMN_PG_BIN_DIR` or the managed-pg bundle) rather than
/// PATH, `check_pg_client_tools` must not raise a false warning. Exercised
/// through `db backup`'s own locator so doctor and backup can't drift.
#[test]
fn pg_client_tools_pass_when_found_via_bin_dir() {
    let temp = tempfile::tempdir().expect("temp dir");
    let bin = temp.path();
    for tool in ["pg_dump", "pg_restore"] {
        let name = if cfg!(windows) {
            format!("{tool}.exe")
        } else {
            tool.to_owned()
        };
        std::fs::write(bin.join(name), b"").expect("write fake tool");
    }

    let tools = crate::db::backup::PgTools::with_dirs(vec![bin.to_path_buf()]);
    let r = check_pg_client_tools_with(&tools);
    assert_eq!(r.status, CheckStatus::Pass);
    assert!(r.hint.is_none());
}

#[test]
fn model_private_columns_warn_lists_offenders() {
    let found = vec![
        UnprivateSensitiveColumn {
            model: "User".into(),
            column: "password_hash".into(),
        },
        UnprivateSensitiveColumn {
            model: "ApiKey".into(),
            column: "secret".into(),
        },
    ];
    let r = check_model_private_columns_impl(&found);
    assert_eq!(r.status, CheckStatus::Warn);
    let detail = r.detail.unwrap();
    assert!(detail.contains("User.password_hash"));
    assert!(detail.contains("ApiKey.secret"));
}

#[test]
fn sensitive_name_heuristic_matches_expected() {
    assert!(column_name_is_sensitive("password_hash"));
    assert!(column_name_is_sensitive("reset_token"));
    assert!(column_name_is_sensitive("api_secret"));
    assert!(column_name_is_sensitive("password"));
    assert!(!column_name_is_sensitive("email"));
    assert!(!column_name_is_sensitive("display_name"));
}

#[test]
fn scan_flags_unprivate_sensitive_columns_only() {
    let src = r"
#[model]
pub struct User {
    #[id]
    pub id: i64,
    pub email: String,
    pub password_hash: String,
    #[private]
    pub reset_token: String,
}
";
    let mut found = Vec::new();
    scan_source_for_unprivate_sensitive_columns(src, &mut found);
    assert_eq!(
        found.len(),
        1,
        "only password_hash should be flagged: {found:?}"
    );
    assert_eq!(found[0].model, "User");
    assert_eq!(found[0].column, "password_hash");
}

#[test]
fn scan_terminates_struct_on_brace_with_trailing_tokens() {
    // A closing brace followed by a trailing comment or `;` still ends the struct, so the
    // scan does not swallow the next declaration.
    for closing in ["} // User", "};", "}  // trailing"] {
        let src = format!(
            "#[model]\npub struct User {{\n    #[id]\n    pub id: i64,\n    pub password_hash: String,\n{closing}\npub struct Other {{\n    pub api_secret: String,\n}}\n"
        );
        let mut found = Vec::new();
        scan_source_for_unprivate_sensitive_columns(&src, &mut found);
        assert_eq!(
            found.len(),
            1,
            "closing line `{closing}` must terminate the struct: {found:?}"
        );
        assert_eq!(found[0].model, "User");
        assert_eq!(found[0].column, "password_hash");
    }
}

#[test]
fn scan_treats_encrypted_as_private_in_json() {
    let src = r"
#[model]
pub struct Vault {
    #[id]
    pub id: i64,
    #[encrypted]
    pub api_secret: String,
}
";
    let mut found = Vec::new();
    scan_source_for_unprivate_sensitive_columns(src, &mut found);
    assert!(
        found.is_empty(),
        "encrypted columns are private-in-JSON: {found:?}"
    );
}

#[test]
fn scan_matches_path_qualified_model_attributes() {
    // Path-qualified `#[model]` forms must be scanned too, or the privacy check silently
    // skips files that use them.
    for attr in [
        "#[autumn_web::model]",
        "#[macros::model]",
        "#[model(table = \"users\")]",
    ] {
        let src = format!(
            "{attr}\npub struct User {{\n    #[id]\n    pub id: i64,\n    pub password_hash: String,\n}}\n"
        );
        let mut found = Vec::new();
        scan_source_for_unprivate_sensitive_columns(&src, &mut found);
        assert_eq!(
            found.len(),
            1,
            "path-qualified `{attr}` must be scanned and flag password_hash: {found:?}"
        );
        assert_eq!(found[0].column, "password_hash");
    }

    // Only an attribute whose last path segment is `model` matches.
    assert!(attr_line_is_model("#[autumn_web::model(table = \"x\")]"));
    assert!(attr_line_is_model("  #[macros::model]"));
    assert!(attr_line_is_model("#[model]"));
    assert!(!attr_line_is_model("#[models]"));
    assert!(!attr_line_is_model("#[model_config]"));
    assert!(!attr_line_is_model("pub struct User {"));
}

#[test]
fn test_recursive_toml_validation() {
    let valid_toml = r#"
            [server]
            port = 4000
            host = "0.0.0.0"

            [database]
            primary_url = "postgres://localhost/db"
        "#;
    let r = check_toml_content(valid_toml);
    assert_eq!(r.status, CheckStatus::Pass);

    let typo_toml = r#"
            [database]
            primry_url = "postgres://localhost/db"
        "#;
    let r = check_toml_content(typo_toml);
    assert_eq!(r.status, CheckStatus::Warn);
    let detail = r.detail.as_ref().unwrap();
    assert!(detail.contains("database.primry_url"));
    assert!(detail.contains("did you mean \"database.primary_url\"?"));

    let unknown_toml = r"
            [server]
            xyz_completely_unknown_key = 123
        ";
    let r = check_toml_content(unknown_toml);
    assert_eq!(r.status, CheckStatus::Warn);
    let detail = r.detail.as_ref().unwrap();
    assert!(detail.contains("server.xyz_completely_unknown_key"));
    assert!(!detail.contains("did you mean"));
}

// ── mail_unsubscribe check ─────────────────────────────────────────────────

#[test]
fn mail_unsubscribe_no_usage_passes() {
    let r = check_mail_unsubscribe_config_impl(false, None, None, false, true, 30);
    assert_eq!(r.status, CheckStatus::Pass);
}

#[test]
fn mail_unsubscribe_usage_without_config_fails_in_prod() {
    let r = check_mail_unsubscribe_config_impl(true, None, None, false, true, 30);
    assert_eq!(r.status, CheckStatus::Fail);
    assert!(r.detail.unwrap().contains("list_unsubscribe"));
}

#[test]
fn mail_unsubscribe_usage_without_config_warns_outside_prod() {
    let r = check_mail_unsubscribe_config_impl(true, None, Some("   "), false, false, 30);
    assert_eq!(r.status, CheckStatus::Warn);
}

#[test]
fn mail_unsubscribe_disabled_transport_passes() {
    // Disabled transport emits no list mail, so config isn't required.
    let r = check_mail_unsubscribe_config_impl(true, None, None, true, true, 30);
    assert_eq!(r.status, CheckStatus::Pass);
}

#[test]
fn mail_unsubscribe_base_url_warns_in_prod_but_passes_outside() {
    // In production a base_url additionally requires a suppression backend the
    // runtime fails closed without; doctor can't verify it, so it warns.
    let r = check_mail_unsubscribe_config_impl(
        true,
        Some("https://app.example.com"),
        None,
        false,
        true,
        30,
    );
    assert_eq!(r.status, CheckStatus::Warn);
    assert!(r.detail.unwrap().contains("suppression backend"));
    // Outside production the runtime does not gate on the backend, so it passes.
    let r = check_mail_unsubscribe_config_impl(
        true,
        Some("https://app.example.com"),
        None,
        false,
        false,
        30,
    );
    assert_eq!(r.status, CheckStatus::Pass);
}

#[test]
fn mail_unsubscribe_usage_with_mailto_passes() {
    let r =
        check_mail_unsubscribe_config_impl(true, None, Some("unsub@example.com"), false, true, 30);
    assert_eq!(r.status, CheckStatus::Pass);
}

#[test]
fn detects_mailer_attribute_but_not_builder_or_comment() {
    assert!(file_declares_list_unsubscribe(
        "#[mailer(list_unsubscribe = \"weekly_digest\")]"
    ));
    // whitespace / newlines inside the attribute still match
    assert!(file_declares_list_unsubscribe(
        "#[mailer(\n    list_unsubscribe = \"x\"\n)]"
    ));
    // builder call must NOT match
    assert!(!file_declares_list_unsubscribe(
        "Mail::builder().list_unsubscribe(\"x\").build()"
    ));
    // line comment must NOT match
    assert!(!file_declares_list_unsubscribe(
        "// remember to set list_unsubscribe later"
    ));
    // commented-out attribute (line and mid-line) must NOT match
    assert!(!file_declares_list_unsubscribe(
        "// #[mailer(list_unsubscribe = \"x\")]"
    ));
    assert!(!file_declares_list_unsubscribe(
        "let x = 1; // #[mailer(list_unsubscribe = \"x\")]"
    ));
    // block-commented attribute must NOT match
    assert!(!file_declares_list_unsubscribe(
        "/* #[mailer(list_unsubscribe = \"weekly\")] */"
    ));
    assert!(!file_declares_list_unsubscribe(
        "before /*\n#[mailer(list_unsubscribe = \"x\")]\n*/ after"
    ));
}

#[test]
fn scan_finds_workspace_mailer_but_skips_vendored_copy() {
    let root = tempfile::tempdir().expect("temp dir");
    // A vendored dependency copy (e.g. `cargo vendor`) carries the framework's
    // own list mailer in its tests — this must NOT count as app usage.
    let vendored = root.path().join("vendor/autumn-web/tests");
    std::fs::create_dir_all(&vendored).expect("create vendor dir");
    std::fs::write(
        vendored.join("mail_unsubscribe.rs"),
        "#[mailer(list_unsubscribe = \"weekly_digest\")]\nfn x() {}",
    )
    .expect("write vendored source");
    assert!(
        !scan_dir_for_list_unsubscribe(root.path()),
        "vendored dependency sources must be skipped"
    );

    // tests/ and examples/ are not compiled into the app binary, so the runtime never
    // registers their mailers.
    for tree in ["tests", "examples"] {
        let dir = root.path().join(tree);
        std::fs::create_dir_all(&dir).expect("create test/example dir");
        std::fs::write(
            dir.join("fixture.rs"),
            "#[mailer(list_unsubscribe = \"weekly_digest\")]\nfn f() {}",
        )
        .expect("write fixture source");
    }
    assert!(
        !scan_dir_for_list_unsubscribe(root.path()),
        "tests/ and examples/ fixtures must be skipped"
    );

    // A real workspace member that declares one is still detected.
    let app = root.path().join("crates/marketing/src");
    std::fs::create_dir_all(&app).expect("create app dir");
    std::fs::write(
        app.join("mailers.rs"),
        "#[mailer(list_unsubscribe = \"weekly_digest\")]\nfn y() {}",
    )
    .expect("write app source");
    assert!(
        scan_dir_for_list_unsubscribe(root.path()),
        "workspace member mailer must still be detected"
    );
}

#[test]
fn inline_profile_lookup_order_matches_runtime() {
    // Canonical spelling applied last so it wins over the legacy alias —
    // matching autumn_web::config::profile_lookup_names.
    assert_eq!(
        inline_profile_lookup_names("prod"),
        vec!["production", "prod"]
    );
    assert_eq!(
        inline_profile_lookup_names("dev"),
        vec!["development", "dev"]
    );
    assert_eq!(inline_profile_lookup_names("staging"), vec!["staging"]);
}

#[test]
fn override_file_lookup_order_prefers_selected_spelling() {
    // Default canonical selection prefers the canonical file.
    assert_eq!(
        override_file_lookup_names("prod", "prod"),
        vec!["prod".to_owned(), "production".to_owned()]
    );
    // When the operator selected the legacy spelling, that file is preferred.
    assert_eq!(
        override_file_lookup_names("prod", "production"),
        vec!["production".to_owned(), "prod".to_owned()]
    );
    assert_eq!(
        override_file_lookup_names("dev", "dev"),
        vec!["dev".to_owned(), "development".to_owned()]
    );
    assert_eq!(
        override_file_lookup_names("dev", "development"),
        vec!["development".to_owned(), "dev".to_owned()]
    );
    assert_eq!(
        override_file_lookup_names("staging", "staging"),
        vec!["staging".to_owned()]
    );
}

#[test]
fn mail_unsubscribe_invalid_base_url_fails_in_prod() {
    // Non-empty but malformed: runtime validate() would reject this, so doctor
    // must not return Pass on it.
    let r = check_mail_unsubscribe_config_impl(
        true,
        Some("http://app.example.com"),
        None,
        false,
        true,
        30,
    );
    assert_eq!(r.status, CheckStatus::Fail);
    let r = check_mail_unsubscribe_config_impl(
        true,
        Some("https://app.example.com:abc"),
        None,
        false,
        true,
        30,
    );
    assert_eq!(r.status, CheckStatus::Fail);
}

#[test]
fn mail_unsubscribe_invalid_mailto_fails_in_prod() {
    let r = check_mail_unsubscribe_config_impl(
        true,
        None,
        Some("unsubscribe example.com"),
        false,
        true,
        30,
    );
    assert_eq!(r.status, CheckStatus::Fail);
}

#[test]
fn mail_unsubscribe_invalid_value_is_lenient_outside_prod() {
    // Dev mirrors the runtime: malformed values are not a hard gate.
    let r = check_mail_unsubscribe_config_impl(
        true,
        Some("http://app.example.com"),
        None,
        false,
        false,
        30,
    );
    assert_eq!(r.status, CheckStatus::Pass);
}

#[test]
fn doctor_url_validation_matches_runtime_cases() {
    assert!(is_valid_https_base_url_doctor("https://app.example.com"));
    assert!(is_valid_https_base_url_doctor(
        "https://app.example.com:8443"
    ));
    assert!(is_valid_https_base_url_doctor(
        "https://app.example.com/base"
    ));
    assert!(!is_valid_https_base_url_doctor("http://app.example.com"));
    assert!(!is_valid_https_base_url_doctor(
        "https://app.example.com:abc"
    ));
    assert!(!is_valid_https_base_url_doctor("https://@/base"));
    assert!(!is_valid_https_base_url_doctor("https:///path"));
    assert!(!is_valid_https_base_url_doctor("https:/app.example.com"));
    assert!(!is_valid_https_base_url_doctor("https:app.example.com"));
    assert!(!is_valid_https_base_url_doctor(
        "https://user@app.example.com"
    ));
    assert!(!is_valid_https_base_url_doctor(
        "https://app.example.com?q=1"
    ));

    assert!(is_valid_mailto_address_doctor("unsub@example.com"));
    assert!(is_valid_mailto_address_doctor("mailto:unsub@example.com"));
    assert!(!is_valid_mailto_address_doctor("not-an-email"));
    assert!(!is_valid_mailto_address_doctor("unsubscribe example.com"));
    assert!(!is_valid_mailto_address_doctor("https://unsub@example.com"));
    assert!(!is_valid_mailto_address_doctor("unsub@https://example.com"));
}

#[test]
fn is_absolute_http_url_doctor_matches_runtime_absoluteness() {
    // The runtime treats a URL as absolute iff it starts with `http://` or `https://`, and
    // a webhook needs no TLS, so doctor accepts both schemes.
    assert!(is_absolute_http_url_doctor(
        "https://alerts.example.com/hooks"
    ));
    assert!(is_absolute_http_url_doctor(
        "http://alerts.example.com/hooks"
    ));
    // The runtime posts the URL verbatim, so userinfo, query and port are fine (unlike
    // the stricter https-base-url validator).
    assert!(is_absolute_http_url_doctor(
        "https://user@h.example.com/x?a=1"
    ));
    assert!(is_absolute_http_url_doctor("http://h.example.com:8080/x"));
    // Relative values never carry the scheme prefix runtime requires, and an
    // alert webhook has no base-url alias to resolve them against.
    assert!(!is_absolute_http_url_doctor("hooks.example/x"));
    assert!(!is_absolute_http_url_doctor("/hooks/autumn"));
    assert!(!is_absolute_http_url_doctor("alerts.example.com"));
    assert!(!is_absolute_http_url_doctor(""));
    // Non-http(s) schemes are not dispatched by the client as absolute here.
    assert!(!is_absolute_http_url_doctor("ftp://h.example.com/x"));
    assert!(!is_absolute_http_url_doctor("ws://h.example.com/x"));
    // Carries the prefix but has no host reqwest can send to.
    assert!(!is_absolute_http_url_doctor("https://"));
    assert!(!is_absolute_http_url_doctor("http://"));
}

// Gated to the Postgres build, where the `mail` re-export (lettre) is compiled. The sqlite
// fallback is a coarse syntactic check and is not held to lettre parity.
#[cfg(feature = "postgres")]
#[test]
fn is_valid_alert_mailbox_matches_lettre_and_accepts_display_name() {
    // Bare mailboxes, as lettre parses `[alerts] email` at send time.
    assert!(is_valid_alert_mailbox_doctor("oncall@example.com"));
    assert!(is_valid_alert_mailbox_doctor("a+b@sub.example.co"));
    // The RFC 5322 display-name form is accepted: lettre parses and delivers to it, so
    // rejecting it would false-fail `--strict`.
    assert!(is_valid_alert_mailbox_doctor("Ops <ops@example.com>"));
    // `mailto:` is rejected (unlike the unsubscribe-mailto validator): the runtime hands it
    // to lettre verbatim, which rejects it as a recipient.
    assert!(!is_valid_alert_mailbox_doctor("mailto:oncall@example.com"));
    // Other scheme/URI forms and malformed values stay rejected.
    assert!(!is_valid_alert_mailbox_doctor("https://oncall@example.com"));
    assert!(!is_valid_alert_mailbox_doctor("not-an-address"));
    assert!(!is_valid_alert_mailbox_doctor("oncall example.com"));
    assert!(!is_valid_alert_mailbox_doctor(""));

    // Doctor must agree with the lettre parser behind the runtime's `is_valid_alert_mailbox`,
    // so it is neither stricter nor looser than the SMTP send path.
    for case in [
        "oncall@example.com",
        "a+b@sub.example.co",
        "Ops <ops@example.com>",
        "mailto:oncall@example.com",
        "https://oncall@example.com",
        "not-an-address",
        "oncall example.com",
        "",
    ] {
        let runtime_ok = case
            .parse::<autumn_web::reexports::lettre::message::Mailbox>()
            .is_ok();
        assert_eq!(
            is_valid_alert_mailbox_doctor(case),
            runtime_ok,
            "doctor and the runtime lettre parser must agree on {case:?}"
        );
    }
}

#[test]
fn mail_unsubscribe_usage_with_both_url_and_mailto_warns_in_prod() {
    // base_url presence drives the suppression-backend warning even when a
    // mailto fallback is also configured.
    let r = check_mail_unsubscribe_config_impl(
        true,
        Some("https://app.example.com"),
        Some("unsub@example.com"),
        false,
        true,
        30,
    );
    assert_eq!(r.status, CheckStatus::Warn);
}

#[test]
fn transport_resolver_trims_and_ignores_invalid_env() {
    // Valid env override wins (trimmed + case-insensitive).
    assert_eq!(
        resolve_effective_mail_transport(Some(" SMTP ".to_owned()), Some("disabled"), "prod"),
        "smtp"
    );
    // Whitespace-only "disabled" must resolve to disabled, not be treated raw.
    assert_eq!(
        resolve_effective_mail_transport(Some(" disabled ".to_owned()), None, "prod"),
        "disabled"
    );
    // Invalid env override is ignored → falls back to TOML.
    assert_eq!(
        resolve_effective_mail_transport(Some("bogus".to_owned()), Some("disabled"), "prod"),
        "disabled"
    );
    // No env, no TOML → profile smart-default.
    assert_eq!(resolve_effective_mail_transport(None, None, "dev"), "log");
    assert_eq!(
        resolve_effective_mail_transport(None, None, "prod"),
        "disabled"
    );
    // TOML value is parsed too (case-insensitive).
    assert_eq!(
        resolve_effective_mail_transport(None, Some("LOG"), "prod"),
        "log"
    );
}

#[test]
fn ttl_resolver_ignores_invalid_env_like_runtime() {
    let table: toml::Table = toml::from_str("[mail]\nunsubscribe_token_ttl_days = 14\n").unwrap();
    // Absent env → TOML value.
    assert_eq!(
        resolve_unsubscribe_token_ttl_days_from_sources(None, Some(&table)),
        14
    );
    // No TOML, no env → default 30.
    assert_eq!(
        resolve_unsubscribe_token_ttl_days_from_sources(None, None),
        30
    );
    // Valid env overrides TOML.
    assert_eq!(
        resolve_unsubscribe_token_ttl_days_from_sources(Some("7".to_owned()), Some(&table)),
        7
    );
    // Blank / non-integer env is ignored (runtime warns + keeps TOML/default),
    // so it must NOT resolve to 0 and falsely fail the positive-days check.
    assert_eq!(
        resolve_unsubscribe_token_ttl_days_from_sources(Some(String::new()), Some(&table)),
        14
    );
    assert_eq!(
        resolve_unsubscribe_token_ttl_days_from_sources(Some("abc".to_owned()), Some(&table)),
        14
    );
    assert_eq!(
        resolve_unsubscribe_token_ttl_days_from_sources(Some("  ".to_owned()), None),
        30
    );
}

#[test]
fn ttl_toml_type_invalid_flags_non_integer_values() {
    // Absent key → not invalid (the default applies).
    assert!(!unsubscribe_ttl_toml_type_invalid(None));
    let empty: toml::Table = toml::from_str("[mail]\n").unwrap();
    assert!(!unsubscribe_ttl_toml_type_invalid(Some(&empty)));
    // A bare integer is valid.
    let int: toml::Table = toml::from_str("[mail]\nunsubscribe_token_ttl_days = 30\n").unwrap();
    assert!(!unsubscribe_ttl_toml_type_invalid(Some(&int)));
    // A quoted string or a float is the wrong type — the runtime's typed i64
    // deserialize rejects it before boot, so doctor must flag it.
    let string: toml::Table =
        toml::from_str("[mail]\nunsubscribe_token_ttl_days = \"30\"\n").unwrap();
    assert!(unsubscribe_ttl_toml_type_invalid(Some(&string)));
    let float: toml::Table = toml::from_str("[mail]\nunsubscribe_token_ttl_days = 30.0\n").unwrap();
    assert!(unsubscribe_ttl_toml_type_invalid(Some(&float)));
}

#[test]
fn dest_toml_type_invalid_flags_non_string_values() {
    assert!(!unsubscribe_dest_toml_type_invalid(None));
    let empty: toml::Table = toml::from_str("[mail]\n").unwrap();
    assert!(!unsubscribe_dest_toml_type_invalid(Some(&empty)));
    // String values are valid.
    let strings: toml::Table = toml::from_str(
        "[mail]\nunsubscribe_base_url = \"https://x\"\nunsubscribe_mailto = \"u@x.com\"\n",
    )
    .unwrap();
    assert!(!unsubscribe_dest_toml_type_invalid(Some(&strings)));
    // A present non-string (integer/array) is the wrong type — the runtime's
    // Option<String> deserialize rejects it before boot, so doctor must flag it.
    let int_url: toml::Table = toml::from_str("[mail]\nunsubscribe_base_url = 42\n").unwrap();
    assert!(unsubscribe_dest_toml_type_invalid(Some(&int_url)));
    let arr_mailto: toml::Table =
        toml::from_str("[mail]\nunsubscribe_mailto = [\"u@x.com\"]\n").unwrap();
    assert!(unsubscribe_dest_toml_type_invalid(Some(&arr_mailto)));
}

#[test]
fn mail_unsubscribe_non_positive_ttl_fails_in_any_profile() {
    // Runtime validate() rejects a non-positive TTL in every profile, even
    // with no list usage or a disabled transport, so the app won't boot.
    for is_prod in [true, false] {
        let r = check_mail_unsubscribe_config_impl(false, None, None, true, is_prod, 0);
        assert_eq!(r.status, CheckStatus::Fail, "ttl=0 prod={is_prod}");
        let r = check_mail_unsubscribe_config_impl(false, None, None, true, is_prod, -5);
        assert_eq!(r.status, CheckStatus::Fail, "ttl=-5 prod={is_prod}");
    }
}

#[test]
fn mail_unsubscribe_invalid_destination_fails_even_without_usage() {
    // Runtime validate() rejects a malformed destination in prod regardless of
    // whether any #[mailer] declares list_unsubscribe, so doctor must not Pass
    // before validating it.
    let r = check_mail_unsubscribe_config_impl(
        false,
        Some("http://app.example.com"),
        None,
        true,
        true,
        30,
    );
    assert_eq!(r.status, CheckStatus::Fail);
    let r = check_mail_unsubscribe_config_impl(
        false,
        None,
        Some("unsubscribe example.com"),
        true,
        true,
        30,
    );
    assert_eq!(r.status, CheckStatus::Fail);
}

#[test]
fn strip_rust_comments_handles_unterminated_block_comment() {
    // Should not panic; the remaining unclosed block is simply stripped.
    let result = strip_rust_comments("code /* unclosed comment");
    assert!(result.contains("code"));
    assert!(!result.contains("unclosed"));
}

#[test]
fn strip_rust_comments_removes_line_comments_and_preserves_code() {
    // Code before a comment is retained; everything after `//` is dropped.
    let result = strip_rust_comments("let x = 1; // this comment should disappear");
    assert!(
        result.contains("let x = 1;"),
        "code before comment preserved: {result}"
    );
    assert!(
        !result.contains("disappear"),
        "line comment stripped: {result}"
    );
}

// ── glyph ────────────────────────────────────────────────────────────────

#[test]
fn glyph_pass() {
    assert_eq!(glyph(&CheckStatus::Pass), "✅");
}

#[test]
fn glyph_warn() {
    assert_eq!(glyph(&CheckStatus::Warn), "⚠️ ");
}

#[test]
fn glyph_fail() {
    assert_eq!(glyph(&CheckStatus::Fail), "❌");
}

#[test]
fn trusted_hosts_fail_in_production_when_empty() {
    let result = check_trusted_hosts_impl(&[], true);
    assert_eq!(result.name, "trusted_hosts");
    assert!(matches!(result.status, CheckStatus::Fail));
}

#[test]
fn trusted_hosts_warn_on_wildcard() {
    let result = check_trusted_hosts_impl(&["*".to_owned()], true);
    assert_eq!(result.name, "trusted_hosts");
    assert!(matches!(result.status, CheckStatus::Warn));
}

#[test]
fn trusted_hosts_warn_on_wildcard_when_mixed_with_other_entries() {
    let result = check_trusted_hosts_impl(&["example.com".to_owned(), "*".to_owned()], true);
    assert_eq!(result.name, "trusted_hosts");
    assert!(matches!(result.status, CheckStatus::Warn));
}

// ── check_client_auth_impl (issue #1640) ─────────────────────────────────

/// A healthy mTLS state with everything clean, for tests to perturb.
fn healthy_client_auth(mode: &str, required_path_count: usize) -> ClientAuthDoctorData {
    ClientAuthDoctorData::Healthy {
        mode: mode.to_owned(),
        expired_cas: Vec::new(),
        near_expiry_cas: Vec::new(),
        ca_count: 1,
        crl_stale: None,
        crl_coverage_gaps: Vec::new(),
        required_path_count,
    }
}

#[test]
fn client_auth_passes_when_not_configured() {
    let r = check_client_auth_impl(&ClientAuthDoctorData::NotConfigured);
    assert_eq!(r.name, "tls_client_auth");
    assert!(matches!(r.status, CheckStatus::Pass));
    assert!(r.hint.is_none());
}

#[test]
fn client_auth_passes_when_mode_is_off() {
    let r = check_client_auth_impl(&ClientAuthDoctorData::ModeOff);
    assert!(matches!(r.status, CheckStatus::Pass));
}

#[test]
fn client_auth_warns_when_the_cli_lacks_the_tls_feature() {
    let r = check_client_auth_impl(&ClientAuthDoctorData::FeatureDisabled);
    assert!(matches!(r.status, CheckStatus::Warn));
    assert!(r.hint.is_some());
}

#[test]
fn client_auth_fails_on_an_unloadable_bundle() {
    // The same conditions the runtime refuses to boot on.
    let r = check_client_auth_impl(&ClientAuthDoctorData::Invalid {
        detail: "no CAs found in the mTLS client CA bundle `ca.pem`".to_owned(),
    });
    assert!(matches!(r.status, CheckStatus::Fail));
    assert!(r.detail.unwrap().contains("ca.pem"));
}

#[test]
fn client_auth_fails_on_an_expired_ca() {
    let mut data = healthy_client_auth("required", 0);
    if let ClientAuthDoctorData::Healthy { expired_cas, .. } = &mut data {
        expired_cas.push("CN=Retired CA".to_owned());
    }
    let r = check_client_auth_impl(&data);
    assert!(matches!(r.status, CheckStatus::Fail));
    assert!(r.detail.unwrap().contains("CN=Retired CA"));
}

#[test]
fn client_auth_warns_on_a_near_expiry_ca() {
    let mut data = healthy_client_auth("required", 0);
    if let ClientAuthDoctorData::Healthy {
        near_expiry_cas, ..
    } = &mut data
    {
        near_expiry_cas.push(("CN=Aging CA".to_owned(), 12));
    }
    let r = check_client_auth_impl(&data);
    assert!(matches!(r.status, CheckStatus::Warn));
    let detail = r.detail.unwrap();
    assert!(detail.contains("CN=Aging CA"), "{detail}");
    assert!(detail.contains("12 day(s)"), "{detail}");
}

#[test]
fn client_auth_warns_on_a_stale_crl() {
    let mut data = healthy_client_auth("required", 1);
    if let ClientAuthDoctorData::Healthy { crl_stale, .. } = &mut data {
        *crl_stale = Some(true);
    }
    let r = check_client_auth_impl(&data);
    assert!(matches!(r.status, CheckStatus::Warn));
    assert!(r.detail.unwrap().contains("stale"));
}

#[test]
fn client_auth_warns_when_optional_enforces_nothing() {
    // Configured, but no route requires a certificate: the operator
    // believes they are protected and nothing is enforced.
    let r = check_client_auth_impl(&healthy_client_auth("optional", 0));
    assert!(matches!(r.status, CheckStatus::Warn));
    assert!(r.detail.unwrap().contains("enforcing nothing"));
}

#[test]
fn client_auth_does_not_warn_when_optional_guards_a_route() {
    let r = check_client_auth_impl(&healthy_client_auth("optional", 1));
    assert!(matches!(r.status, CheckStatus::Pass), "{:?}", r.detail);
}

#[test]
fn client_auth_does_not_warn_when_required_locks_the_whole_listener() {
    // `required` needs no required_paths: the handshake already rejects an
    // uncertified client, so there is nothing left un-enforced.
    let r = check_client_auth_impl(&healthy_client_auth("required", 0));
    assert!(matches!(r.status, CheckStatus::Pass), "{:?}", r.detail);
    let detail = r.detail.unwrap();
    assert!(detail.contains("required"), "{detail}");
    assert!(detail.contains("1 trusted client CA(s)"), "{detail}");
}

#[test]
fn client_auth_grades_the_worst_problem_first() {
    // An expired CA outranks a stale CRL: the bundle verifies nothing.
    let data = ClientAuthDoctorData::Healthy {
        mode: "required".to_owned(),
        expired_cas: vec!["CN=Retired CA".to_owned()],
        near_expiry_cas: vec![("CN=Aging CA".to_owned(), 3)],
        ca_count: 2,
        crl_stale: Some(true),
        crl_coverage_gaps: vec!["CN=Uncovered CA".to_owned()],
        required_path_count: 0,
    };
    let r = check_client_auth_impl(&data);
    assert!(matches!(r.status, CheckStatus::Fail));
    assert!(r.detail.unwrap().contains("expired"));
}

#[test]
fn client_auth_warns_on_a_crl_coverage_gap() {
    // Issue #2706: the CRL set names only some of the bundle's CAs, so
    // the runtime would refuse the uncovered CAs' clients — and refuse
    // to boot at all.
    let mut data = healthy_client_auth("required", 1);
    if let ClientAuthDoctorData::Healthy {
        crl_coverage_gaps, ..
    } = &mut data
    {
        crl_coverage_gaps.push("CN=New CA".to_owned());
    }
    let r = check_client_auth_impl(&data);
    assert!(matches!(r.status, CheckStatus::Warn));
    let detail = r.detail.unwrap();
    assert!(detail.contains("CN=New CA"), "{detail}");
    assert!(detail.contains("refuses to boot"), "{detail}");
}

#[test]
fn client_auth_grades_an_expired_ca_above_a_crl_coverage_gap() {
    // Worst problem first: the expired CA is a Fail, the coverage gap a
    // Warn, so the Fail must win.
    let mut data = healthy_client_auth("required", 1);
    if let ClientAuthDoctorData::Healthy {
        expired_cas,
        crl_coverage_gaps,
        ..
    } = &mut data
    {
        expired_cas.push("CN=Retired CA".to_owned());
        crl_coverage_gaps.push("CN=New CA".to_owned());
    }
    let r = check_client_auth_impl(&data);
    assert!(matches!(r.status, CheckStatus::Fail));
    assert!(r.detail.unwrap().contains("expired"));
}

#[test]
fn client_auth_fails_on_an_unsupported_mode() {
    // `ClientAuthMode` deserialization refuses these, so the app cannot
    // start; falling back to `off` would let `--strict` bless it.
    for bad in [
        toml::Value::Integer(1),
        toml::Value::String("requred".to_owned()),
        toml::Value::Boolean(true),
    ] {
        let mut section = toml::Table::new();
        section.insert("mode".to_owned(), bad.clone());
        section.insert(
            "ca_bundle_path".to_owned(),
            toml::Value::String("ca.pem".to_owned()),
        );
        let mut tls = toml::Table::new();
        tls.insert("client_auth".to_owned(), toml::Value::Table(section));

        let data = resolve_client_auth_doctor_data(Some(&tls));
        assert!(
            matches!(data, ClientAuthDoctorData::Invalid { .. }),
            "mode = {bad} should be graded invalid, got {data:?}"
        );
        assert!(matches!(
            check_client_auth_impl(&data).status,
            CheckStatus::Fail
        ));
    }
}

#[test]
fn client_auth_fails_on_required_paths_under_mode_off() {
    // `ClientAuthConfig::validate` refuses this, so the server exits at
    // boot; doctor must not Pass it.
    let mut section = toml::Table::new();
    section.insert("mode".to_owned(), toml::Value::String("off".to_owned()));
    section.insert(
        "required_paths".to_owned(),
        toml::Value::Array(vec![toml::Value::String("/internal/".to_owned())]),
    );
    let mut tls = toml::Table::new();
    tls.insert("client_auth".to_owned(), toml::Value::Table(section));

    let data = resolve_client_auth_doctor_data(Some(&tls));
    assert!(
        matches!(data, ClientAuthDoctorData::Invalid { .. }),
        "got {data:?}"
    );
    let result = check_client_auth_impl(&data);
    assert!(matches!(result.status, CheckStatus::Fail));
    assert!(result.detail.unwrap().contains("required_paths"));
}

/// A `[server.tls.client_auth]` table holding `mode = "required"`, a bundle
/// path, and the one extra key under test.
fn client_auth_tls_with(key: &str, value: toml::Value) -> toml::Table {
    let mut section = toml::Table::new();
    section.insert(
        "mode".to_owned(),
        toml::Value::String("required".to_owned()),
    );
    section.insert(
        "ca_bundle_path".to_owned(),
        toml::Value::String("ca.pem".to_owned()),
    );
    section.insert(key.to_owned(), value);
    let mut tls = toml::Table::new();
    tls.insert("client_auth".to_owned(), toml::Value::Table(section));
    tls
}

#[test]
fn client_auth_fails_on_malformed_key_shapes() {
    // Serde or `validate` refuses each of these, so the app cannot start
    // (#2706). The detail names the key and the offending value.
    let cases: Vec<(&str, toml::Value, &str)> = vec![
        ("required_paths", "/internal".into(), "\"/internal\""),
        ("required_paths", toml::Value::Array(vec![1.into()]), "1"),
        (
            "required_paths",
            toml::Value::Array(vec!["/users/{id}".into()]),
            "/users/{id}",
        ),
        ("crl_path", "".into(), "crl_path"),
        ("crl_path", "   ".into(), "crl_path"),
        ("ca_bundle_path", 1.into(), "ca_bundle_path"),
        ("reload_interval_secs", 1.5.into(), "1.5"),
        ("crl_path", 1.into(), "1"),
        ("reload_interval_secs", "60".into(), "\"60\""),
        ("reload_interval_secs", (-1).into(), "-1"),
    ];
    for (key, value, needle) in cases {
        let tls = client_auth_tls_with(key, value.clone());
        let data = resolve_client_auth_doctor_data(Some(&tls));
        let ClientAuthDoctorData::Invalid { detail } = &data else {
            panic!("{key} = {value} should be invalid, got {data:?}");
        };
        assert!(detail.contains(key) && detail.contains(needle), "{detail}");
    }
}

#[test]
fn client_auth_fails_on_malformed_key_under_mode_off() {
    let mut tls = client_auth_tls_with("crl_path", 1.into());
    if let Some(toml::Value::Table(t)) = tls.get_mut("client_auth") {
        t.insert("mode".to_owned(), "off".into());
    }
    let data = resolve_client_auth_doctor_data(Some(&tls));
    assert!(
        matches!(data, ClientAuthDoctorData::Invalid { .. }),
        "{data:?}"
    );
}

#[test]
fn client_auth_fails_when_the_section_is_not_a_table() {
    // `client_auth = "required"` under `[server.tls]`. The schema check
    // validates key names, not value types, so nothing else catches it —
    // and the runtime refuses to deserialize it.
    let mut tls = toml::Table::new();
    tls.insert(
        "client_auth".to_owned(),
        toml::Value::String("required".to_owned()),
    );

    let data = resolve_client_auth_doctor_data(Some(&tls));
    assert!(
        matches!(data, ClientAuthDoctorData::Invalid { .. }),
        "got {data:?}"
    );
    assert!(matches!(
        check_client_auth_impl(&data).status,
        CheckStatus::Fail
    ));
}

#[test]
fn client_auth_reads_an_absent_mode_as_off() {
    let mut tls = toml::Table::new();
    tls.insert(
        "client_auth".to_owned(),
        toml::Value::Table(toml::Table::new()),
    );
    assert!(matches!(
        resolve_client_auth_doctor_data(Some(&tls)),
        ClientAuthDoctorData::ModeOff
    ));
}

// ── check_iroh_impl ──────────────────────────────────────────────────────

fn iroh_data(enabled: bool, key_file: IrohKeyFile, cluster: bool) -> IrohDoctorData {
    IrohDoctorData {
        enabled,
        relay: "disabled".into(),
        address_lookup: "static".into(),
        key_file,
        cluster: IrohClusterAccess {
            uses_iroh: cluster,
            accepts_any_peer: false,
            has_seeds: true,
        },
        allow_readable_secret_key: false,
        has_allowed_peers: false,
        app: IrohAppAccess::default(),
    }
}

#[test]
fn iroh_hints_have_no_runs_of_spaces() {
    let mut app = iroh_data(true, IrohKeyFile::Ok, true);
    app.app.serve = true;
    let mut both = app.clone();
    both.app.to_any_peer = true;
    both.cluster.accepts_any_peer = true;
    let mut alone = iroh_data(true, IrohKeyFile::Ok, true);
    alone.cluster.has_seeds = false;
    for data in [app, both, alone] {
        let r = check_iroh_impl(&data);
        for text in [
            r.detail.unwrap_or_default(),
            r.hint.unwrap_or_default().to_owned(),
        ] {
            assert!(!text.contains("  "), "{text:?}");
        }
    }
}

#[test]
fn iroh_shows_every_warning_at_once() {
    let mut data = iroh_data(true, IrohKeyFile::Ok, true);
    data.app.serve = true;
    data.app.to_any_peer = true;
    data.cluster.accepts_any_peer = true;
    let r = check_iroh_impl(&data);
    assert!(matches!(r.status, CheckStatus::Warn), "{r:?}");
    let detail = r.detail.unwrap();
    assert!(detail.contains("app"), "{detail}");
    assert!(detail.contains("cluster"), "{detail}");
    // A warning keeps the modes in view, as a pass does.
    assert!(detail.contains("relay = disabled"), "{detail}");
    assert!(detail.contains("address_lookup = static"), "{detail}");
}

#[test]
fn iroh_fail_on_a_relay_that_boot_refuses() {
    let mut data = iroh_data(true, IrohKeyFile::Ok, false);
    data.relay = "invalid".into();
    let r = check_iroh_impl(&data);
    assert!(matches!(r.status, CheckStatus::Fail), "{r:?}");
    assert!(r.detail.unwrap().contains("relay"));
}

#[test]
fn iroh_fail_on_serve_app_without_a_list_also_when_iroh_is_off() {
    let mut data = iroh_data(false, IrohKeyFile::Missing, false);
    data.app.serve = true;
    let r = check_iroh_impl(&data);
    assert!(
        matches!(r.status, CheckStatus::Fail),
        "boot checks [iroh] also when it is off: {r:?}"
    );
}

#[test]
fn iroh_warn_when_the_cluster_can_admit_no_peer() {
    let mut data = iroh_data(true, IrohKeyFile::Ok, true);
    data.cluster.has_seeds = false;
    let r = check_iroh_impl(&data);
    assert!(matches!(r.status, CheckStatus::Warn), "{r:?}");
    assert!(r.detail.unwrap().contains("seed_peers"));
    data.cluster.accepts_any_peer = true;
    let r = check_iroh_impl(&data);
    assert!(
        !r.detail.unwrap().contains("no seed_peers"),
        "the opt-in admits peers without seeds"
    );
}

#[test]
fn iroh_fail_when_serve_app_has_no_allow_list_and_no_opt_in() {
    let mut data = iroh_data(true, IrohKeyFile::Ok, false);
    data.app.serve = true;
    let r = check_iroh_impl(&data);
    assert!(
        matches!(r.status, CheckStatus::Fail),
        "boot refuses it: {r:?}"
    );
    assert!(r.detail.unwrap().contains("allowed_peers"));

    data.has_allowed_peers = true;
    assert!(matches!(check_iroh_impl(&data).status, CheckStatus::Pass));
}

#[test]
fn iroh_warn_when_the_app_or_the_cluster_accepts_any_peer() {
    let mut app = iroh_data(true, IrohKeyFile::Ok, false);
    app.app.serve = true;
    app.app.to_any_peer = true;
    let r = check_iroh_impl(&app);
    assert!(matches!(r.status, CheckStatus::Warn), "{r:?}");
    assert!(r.detail.unwrap().contains("any peer"));

    let mut cluster = iroh_data(true, IrohKeyFile::Ok, true);
    cluster.cluster.accepts_any_peer = true;
    let r = check_iroh_impl(&cluster);
    assert!(matches!(r.status, CheckStatus::Warn), "{r:?}");
    assert!(r.detail.unwrap().contains("cluster"));

    cluster.has_allowed_peers = true;
    assert!(
        matches!(check_iroh_impl(&cluster).status, CheckStatus::Pass),
        "allowed_peers replaces the opt-in"
    );
}

#[test]
fn iroh_data_reads_the_access_settings() {
    let dir = tempfile::tempdir().unwrap();
    let table: toml::Table = toml::from_str(
        "[iroh]\nenabled = true\nserve_app = true\nallowed_peers = []\n\
             [cluster]\nenabled = true\ntransport = \"iroh\"\naccept_any_iroh_peer = true\n",
    )
    .unwrap();
    let env = autumn_web::config::MockEnv::new();
    let data = iroh_doctor_data_from(&table, &env, dir.path());
    assert!(data.app.serve);
    assert!(!data.has_allowed_peers, "an empty list is no list");
    assert!(!data.app.to_any_peer);
    assert!(data.cluster.accepts_any_peer);
    assert!(!data.cluster.has_seeds);

    let env = autumn_web::config::MockEnv::new()
        .with("AUTUMN_CLUSTER__SEED_PEERS", "ab")
        .with("AUTUMN_IROH__ALLOWED_PEERS", "ab")
        .with("AUTUMN_IROH__SERVE_APP_TO_ANY_PEER", "true")
        .with("AUTUMN_CLUSTER__TRANSPORT", "tcp");
    let data = iroh_doctor_data_from(&table, &env, dir.path());
    assert!(data.has_allowed_peers);
    assert!(data.cluster.has_seeds);
    assert!(data.app.to_any_peer);
    assert!(
        !data.cluster.accepts_any_peer,
        "the opt-in applies only to a cluster on iroh"
    );
}

#[test]
fn iroh_pass_when_off() {
    let r = check_iroh_impl(&iroh_data(false, IrohKeyFile::Missing, false));
    assert_eq!(r.name, "iroh");
    assert!(matches!(r.status, CheckStatus::Pass));
}

#[test]
fn iroh_fail_when_the_cluster_needs_it_and_it_is_off() {
    let r = check_iroh_impl(&iroh_data(false, IrohKeyFile::Missing, true));
    assert!(matches!(r.status, CheckStatus::Fail));
    assert!(r.detail.unwrap().contains("transport = \"iroh\""));
}

#[test]
fn iroh_fail_on_a_key_file_that_others_can_read_or_that_holds_no_key() {
    let r = check_iroh_impl(&iroh_data(true, IrohKeyFile::Exposed(0o644), false));
    assert!(matches!(r.status, CheckStatus::Fail));
    assert!(r.hint.unwrap().contains("chmod 600"));
    let r = check_iroh_impl(&iroh_data(true, IrohKeyFile::NotAKey, false));
    assert!(matches!(r.status, CheckStatus::Fail));
    let r = check_iroh_impl(&iroh_data(true, IrohKeyFile::Unreadable, false));
    assert!(matches!(r.status, CheckStatus::Warn));
    let mut opted_in = iroh_data(true, IrohKeyFile::Exposed(0o644), false);
    opted_in.allow_readable_secret_key = true;
    let r = check_iroh_impl(&opted_in);
    assert!(
        matches!(r.status, CheckStatus::Warn),
        "the opt-in warns: {r:?}"
    );
}

#[test]
fn iroh_pass_names_the_modes_and_the_need_for_a_direct_address() {
    let r = check_iroh_impl(&iroh_data(true, IrohKeyFile::Ok, true));
    assert!(matches!(r.status, CheckStatus::Pass));
    let detail = r.detail.unwrap();
    assert!(detail.contains("relay = disabled"), "{detail}");
    assert!(detail.contains("direct address"), "{detail}");
    let mut relayed = iroh_data(true, IrohKeyFile::Missing, false);
    relayed.relay = "n0".into();
    let detail = check_iroh_impl(&relayed).detail.unwrap();
    assert!(detail.contains("created on first boot"), "{detail}");
    assert!(!detail.contains("direct address"), "{detail}");
}

#[test]
fn iroh_data_reads_relay_urls_as_custom() {
    let dir = tempfile::tempdir().unwrap();
    let env = autumn_web::config::MockEnv::new();
    for relay in [
        "[\"https://a.example\", \"https://b.example\"]",
        "\"https://a.example\"",
    ] {
        let table: toml::Table =
            toml::from_str(&format!("[iroh]\nenabled = true\nrelay = {relay}\n")).unwrap();
        assert_eq!(
            iroh_doctor_data_from(&table, &env, dir.path()).relay,
            "custom",
            "{relay}"
        );
    }
    let table: toml::Table = toml::from_str("[iroh]\nrelay = [\"n0\"]\n").unwrap();
    assert_eq!(iroh_doctor_data_from(&table, &env, dir.path()).relay, "n0");
    // Boot refuses these, so doctor does not show them as `disabled`.
    for relay in [
        "\"bogus\"",
        "[\"n0\", \"https://a.example\"]",
        "5",
        "[\"ftp://relay.example\"]",
        "[\"https://\"]",
        "[\"http://127.0.0.1:3340\"]",
        "\"custom\"",
        "[\"https://a.example\"]\nrelay_urls = [\"https://b.example\"]",
    ] {
        let table: toml::Table = toml::from_str(&format!("[iroh]\nrelay = {relay}\n")).unwrap();
        assert_eq!(
            iroh_doctor_data_from(&table, &env, dir.path()).relay,
            "invalid",
            "{relay}"
        );
    }

    // The keys that make a relay valid count too.
    for iroh in [
        "relay = [\"http://127.0.0.1:3340\"]\nallow_http_relay = true",
        "relay = \"custom\"\nrelay_urls = [\"https://a.example\"]",
    ] {
        let table: toml::Table = toml::from_str(&format!("[iroh]\n{iroh}\n")).unwrap();
        assert_eq!(
            iroh_doctor_data_from(&table, &env, dir.path()).relay,
            "custom",
            "{iroh}"
        );
    }

    let urls = autumn_web::config::MockEnv::new()
        .with("AUTUMN_IROH__RELAY", "https://a.example,https://b.example");
    let table = toml::Table::new();
    assert_eq!(
        iroh_doctor_data_from(&table, &urls, dir.path()).relay,
        "custom"
    );
}

#[test]
fn iroh_data_reads_toml_env_and_the_key_file() {
    let dir = tempfile::tempdir().unwrap();
    let table: toml::Table = toml::from_str(
        "[iroh]\nenabled = true\nsecret_key_path = \"keys/iroh.key\"\nrelay = \"n0\"\n\
             [cluster]\nenabled = true\ntransport = \"iroh\"\n",
    )
    .unwrap();
    let env = autumn_web::config::MockEnv::new();
    let data = iroh_doctor_data_from(&table, &env, dir.path());
    assert!(data.enabled);
    assert_eq!(data.relay, "n0");
    assert_eq!(data.address_lookup, "static");
    assert_eq!(data.key_file, IrohKeyFile::Missing);
    assert!(data.cluster.uses_iroh);

    std::fs::create_dir_all(dir.path().join("keys")).unwrap();
    let key = dir.path().join("keys/iroh.key");
    std::fs::write(&key, format!("{}\n", "ab".repeat(32))).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            iroh_doctor_data_from(&table, &env, dir.path()).key_file,
            IrohKeyFile::Ok
        );
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o640)).unwrap();
        assert_eq!(
            iroh_doctor_data_from(&table, &env, dir.path()).key_file,
            IrohKeyFile::Exposed(0o640)
        );
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    std::fs::write(&key, b"short").unwrap();
    assert_eq!(
        iroh_doctor_data_from(&table, &env, dir.path()).key_file,
        IrohKeyFile::NotAKey
    );

    let bogus = autumn_web::config::MockEnv::new()
        .with("AUTUMN_IROH__RELAY", "bogus")
        .with("AUTUMN_CLUSTER__TRANSPORT", "Iroh");
    let data = iroh_doctor_data_from(&table, &bogus, dir.path());
    assert_eq!(data.relay, "invalid", "boot refuses the env value");
    assert!(data.cluster.uses_iroh);

    for (relay, expected) in [("n0,https://x.example", "invalid"), (" ", "n0")] {
        let env = autumn_web::config::MockEnv::new().with("AUTUMN_IROH__RELAY", relay);
        let data = iroh_doctor_data_from(&table, &env, dir.path());
        assert_eq!(data.relay, expected, "{relay:?}");
    }

    let env = autumn_web::config::MockEnv::new()
        .with("AUTUMN_IROH__ENABLED", "false")
        .with("AUTUMN_CLUSTER__TRANSPORT", "tcp");
    let data = iroh_doctor_data_from(&table, &env, dir.path());
    assert!(!data.enabled, "the env override wins");
    assert!(!data.cluster.uses_iroh);
}

// ── check_http3_impl ─────────────────────────────────────────────────────

fn http3_data(enabled: bool, tls: bool, rmem_max: Option<u64>) -> Http3DoctorData {
    Http3DoctorData {
        enabled,
        tls_configured: tls,
        udp_port: 443,
        rmem_max,
    }
}

#[test]
fn http3_pass_when_off() {
    let r = check_http3_impl(&http3_data(false, false, None));
    assert_eq!(r.name, "http3");
    assert!(matches!(r.status, CheckStatus::Pass));
}

#[test]
fn http3_fail_without_tls() {
    let r = check_http3_impl(&http3_data(true, false, Some(HTTP3_RMEM_MAX_RECOMMENDED)));
    assert!(matches!(r.status, CheckStatus::Fail));
    assert!(r.detail.unwrap().contains("[server.tls]"));
}

#[test]
fn http3_warn_on_a_small_receive_buffer() {
    let r = check_http3_impl(&http3_data(true, true, Some(212_992)));
    assert!(matches!(r.status, CheckStatus::Warn));
    assert!(r.hint.unwrap().contains("net.core.rmem_max"));
}

#[test]
fn http3_pass_names_the_udp_port() {
    for rmem in [Some(HTTP3_RMEM_MAX_RECOMMENDED), None] {
        let r = check_http3_impl(&http3_data(true, true, rmem));
        assert!(matches!(r.status, CheckStatus::Pass), "{r:?}");
        assert!(r.detail.unwrap().contains("UDP 443"));
    }
}

#[test]
fn http3_data_reads_toml_and_env() {
    let table: toml::Table = toml::from_str(
        "[server]\nport = 8443\n[server.tls]\ncert_path = \"c\"\nkey_path = \"k\"\n\
             [server.http3]\nenabled = true\n",
    )
    .unwrap();
    let env = autumn_web::config::MockEnv::new();
    let data = http3_doctor_data_from(&table, &env, Some(1));
    assert!(data.enabled);
    assert!(data.tls_configured);
    assert_eq!(data.udp_port, 8443);
    assert_eq!(data.rmem_max, Some(1));

    let env = autumn_web::config::MockEnv::new()
        .with("AUTUMN_SERVER__HTTP3__ENABLED", "false")
        .with("AUTUMN_SERVER__HTTP3__PORT", "9443");
    let data = http3_doctor_data_from(&table, &env, None);
    assert!(!data.enabled, "the env override wins");
    assert_eq!(data.udp_port, 9443);
}

#[test]
fn http3_data_parses_the_port_env_as_the_runtime_does() {
    let table: toml::Table =
        toml::from_str("[server]\nport = 8443\n[server.http3]\nenabled = true\nport = 9443\n")
            .unwrap();
    let empty = autumn_web::config::MockEnv::new().with("AUTUMN_SERVER__HTTP3__PORT", "");
    assert_eq!(
        http3_doctor_data_from(&table, &empty, None).udp_port,
        8443,
        "an empty value clears the TOML port"
    );
    let padded = autumn_web::config::MockEnv::new().with("AUTUMN_SERVER__HTTP3__PORT", " 7443");
    assert_eq!(
        http3_doctor_data_from(&table, &padded, None).udp_port,
        9443,
        "an invalid value keeps the TOML port"
    );
}

#[test]
fn http3_data_sees_tls_set_by_env_only() {
    let table: toml::Table = toml::from_str("[server.http3]\nenabled = true\n").unwrap();
    let env = autumn_web::config::MockEnv::new().with("AUTUMN_SERVER__TLS__CERT_PATH", "c.pem");
    assert!(http3_doctor_data_from(&table, &env, None).tls_configured);
}

// ── check_tls_impl (issue #1603) ─────────────────────────────────────────

#[test]
fn tls_pass_when_not_configured() {
    let r = check_tls_impl(&TlsDoctorData::NotConfigured);
    assert_eq!(r.name, "tls");
    assert!(matches!(r.status, CheckStatus::Pass));
    assert!(r.hint.is_none());
}

#[test]
fn tls_fail_when_expired() {
    let r = check_tls_impl(&TlsDoctorData::Healthy {
        not_yet_valid: false,
        expired: true,
        days_until_expiry: -3,
    });
    assert!(matches!(r.status, CheckStatus::Fail));
    assert!(r.detail.as_deref().unwrap().contains("expired"));
    assert!(r.hint.is_some());
}

// A not-yet-valid leaf fails every handshake until its window opens, so the runtime rejects
// it at startup and doctor grades it a Fail, even when the expiry fields would Pass (#1603).
#[test]
fn tls_fail_when_not_yet_valid() {
    let r = check_tls_impl(&TlsDoctorData::Healthy {
        not_yet_valid: true,
        expired: false,
        days_until_expiry: 365,
    });
    assert!(matches!(r.status, CheckStatus::Fail));
    assert!(r.detail.as_deref().unwrap().contains("not yet valid"));
    assert!(r.hint.is_some());
}

#[test]
fn tls_warn_when_near_expiry() {
    let r = check_tls_impl(&TlsDoctorData::Healthy {
        not_yet_valid: false,
        expired: false,
        days_until_expiry: 10,
    });
    assert!(matches!(r.status, CheckStatus::Warn));
    assert!(r.detail.as_deref().unwrap().contains("10 day"));
}

#[test]
fn tls_warn_at_exactly_thirty_days() {
    // The 30-day boundary is inclusive of the warning window.
    let r = check_tls_impl(&TlsDoctorData::Healthy {
        not_yet_valid: false,
        expired: false,
        days_until_expiry: 30,
    });
    assert!(matches!(r.status, CheckStatus::Warn));
}

#[test]
fn tls_pass_when_healthy() {
    let r = check_tls_impl(&TlsDoctorData::Healthy {
        not_yet_valid: false,
        expired: false,
        days_until_expiry: 365,
    });
    assert!(matches!(r.status, CheckStatus::Pass));
    assert!(r.hint.is_none());
}

// A certificate that expired under 24h ago truncates to `0` days but must grade a Fail, not
// a near-expiry Warn (#1603). Grading uses `LeafInspection::is_expired` on the injected
// notAfter, so no time-dependent fixture is needed.
#[cfg(feature = "tls")]
#[test]
fn tls_grades_from_raw_timestamp_not_day_bucket() {
    use autumn_web::tls::LeafInspection;

    let now: i64 = 1_700_000_000;

    // A notBefore a day in the past keeps every fixture below currently
    // valid (not_yet_valid == false), isolating the expiry grading.
    let not_before = now - 86_400;

    // Expired 1h ago: buckets to 0 days, but is_expired → Fail.
    let just_expired = LeafInspection {
        not_before_unix: not_before,
        not_after_unix: now - 3_600,
    };
    assert!(just_expired.is_expired(now));
    assert!(!just_expired.is_not_yet_valid(now));
    let r = check_tls_impl(&TlsDoctorData::Healthy {
        not_yet_valid: just_expired.is_not_yet_valid(now),
        expired: just_expired.is_expired(now),
        days_until_expiry: just_expired.days_until_expiry(now),
    });
    assert!(
        matches!(r.status, CheckStatus::Fail),
        "cert expired <24h ago must Fail, got {:?}",
        r.status
    );

    // Expires in 1h (not yet expired): near-expiry Warn.
    let expiring_soon = LeafInspection {
        not_before_unix: not_before,
        not_after_unix: now + 3_600,
    };
    assert!(!expiring_soon.is_expired(now));
    let r = check_tls_impl(&TlsDoctorData::Healthy {
        not_yet_valid: expiring_soon.is_not_yet_valid(now),
        expired: expiring_soon.is_expired(now),
        days_until_expiry: expiring_soon.days_until_expiry(now),
    });
    assert!(
        matches!(r.status, CheckStatus::Warn),
        "cert expiring in <24h (not expired) must Warn, got {:?}",
        r.status
    );

    // Expires in 40 days: healthy Pass.
    let healthy = LeafInspection {
        not_before_unix: not_before,
        not_after_unix: now + 40 * 86_400,
    };
    assert!(!healthy.is_expired(now));
    let r = check_tls_impl(&TlsDoctorData::Healthy {
        not_yet_valid: healthy.is_not_yet_valid(now),
        expired: healthy.is_expired(now),
        days_until_expiry: healthy.days_until_expiry(now),
    });
    assert!(
        matches!(r.status, CheckStatus::Pass),
        "cert with 40 days left must Pass, got {:?}",
        r.status
    );

    // Not yet valid: notBefore an hour in the future → Fail, even though
    // notAfter is far off (days_until_expiry would otherwise Pass).
    let not_yet_valid = LeafInspection {
        not_before_unix: now + 3_600,
        not_after_unix: now + 40 * 86_400,
    };
    assert!(not_yet_valid.is_not_yet_valid(now));
    assert!(!not_yet_valid.is_expired(now));
    let r = check_tls_impl(&TlsDoctorData::Healthy {
        not_yet_valid: not_yet_valid.is_not_yet_valid(now),
        expired: not_yet_valid.is_expired(now),
        days_until_expiry: not_yet_valid.days_until_expiry(now),
    });
    assert!(
        matches!(r.status, CheckStatus::Fail),
        "not-yet-valid cert must Fail, got {:?}",
        r.status
    );
    assert!(r.detail.as_deref().unwrap().contains("not yet valid"));
}

#[test]
fn tls_fail_when_invalid() {
    let r = check_tls_impl(&TlsDoctorData::Invalid {
        detail: "cert file not found".to_owned(),
    });
    assert!(matches!(r.status, CheckStatus::Fail));
    assert_eq!(r.detail.as_deref(), Some("cert file not found"));
    assert!(r.hint.is_some());
}

// A tuning-only TLS env (e.g. only `AUTUMN_SERVER__TLS__RELOAD_INTERVAL_SECS`, no cert/key)
// makes the runtime materialize `[server.tls]` and fail fast (#1603). Doctor must resolve it
// as configured with empty paths so it reports the "must set both" Fail. Tested through the
// pure sources helper so the process environment is not mutated.
#[test]
fn tls_tuning_only_env_resolves_as_incomplete_config() {
    let resolved = resolve_tls_paths_from_sources(
        false, // no [server.tls] section
        None,  // toml_cert
        None,  // toml_key
        None,  // env_cert (CERT_PATH unset)
        None,  // env_key (KEY_PATH unset)
        true,  // any_tls_env: a tuning-only var such as RELOAD_INTERVAL_SECS is set
    );
    let (cert, key) = resolved.expect("tuning-only TLS env must resolve as configured");
    assert!(
        cert.as_os_str().is_empty() && key.as_os_str().is_empty(),
        "cert/key must be empty so the caller reports 'must set both'"
    );

    // Empty paths are exactly what `resolve_tls_doctor_data` maps to the
    // incomplete-config Invalid, which grades as a Fail.
    assert!(
        cert.as_os_str().is_empty() || key.as_os_str().is_empty(),
        "mirrors resolve_tls_doctor_data's incomplete-config guard"
    );
    let data = TlsDoctorData::Invalid {
        detail: "[server.tls] must set both cert_path and key_path".to_owned(),
    };
    let r = check_tls_impl(&data);
    assert!(matches!(r.status, CheckStatus::Fail));
    assert!(r.detail.as_deref().unwrap().contains("must set both"));
}

// The runtime reads `autumn.toml` from `AUTUMN_MANIFEST_DIR` first, so a `[server.tls]`
// section only in the manifest-dir config must be graded, not reported NotConfigured (#1603).
// The manifest dir is injected through `resolve_path` so the process env is not mutated.
#[test]
fn tls_section_in_manifest_dir_config_is_detected() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[server.tls]\ncert_path = \"/etc/tls/cert.pem\"\nkey_path = \"/etc/tls/key.pem\"\n",
    )
    .unwrap();

    // Resolve the merged table the way `resolve_tls_paths` does when
    // `AUTUMN_MANIFEST_DIR` points at `dir`: each filename resolves under it.
    let base = dir.path().to_path_buf();
    let merged = get_merged_toml_table_runtime_with("dev", "dev", move |f| base.join(f));

    let tls = merged
        .get("server")
        .and_then(toml::Value::as_table)
        .and_then(|s| s.get("tls"))
        .and_then(toml::Value::as_table);
    assert!(
        tls.is_some(),
        "a [server.tls] section in the manifest-dir autumn.toml must be visible"
    );

    let toml_cert = tls
        .and_then(|t| t.get("cert_path"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned);
    let toml_key = tls
        .and_then(|t| t.get("key_path"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned);

    let (cert, key) =
        resolve_tls_paths_from_sources(tls.is_some(), toml_cert, toml_key, None, None, false)
            .expect("manifest-dir [server.tls] must resolve as configured, not NotConfigured");
    assert_eq!(cert, std::path::PathBuf::from("/etc/tls/cert.pem"));
    assert_eq!(key, std::path::PathBuf::from("/etc/tls/key.pem"));
}

// With no section and no TLS env var, TLS is unconfigured.
#[test]
fn tls_paths_none_when_unconfigured() {
    assert!(
        resolve_tls_paths_from_sources(false, None, None, None, None, false).is_none(),
        "no section and no TLS env means not configured"
    );
}

// Only `TLS_ENV_VAR_NAMES` mark TLS configured: the runtime builds `[server.tls]` from exactly
// that set (#1603). An unrecognized var such as `AUTUMN_SERVER__TLS__ENABLED=false` leaves the
// server on plain HTTP, so counting it would make `doctor --strict` fail a config the server
// accepts.
#[test]
fn unrecognized_tls_env_var_is_not_detected() {
    use autumn_web::config::MockEnv;

    // Unrecognized prefix var, no cert/key: NOT detected → not configured.
    let unrecognized = MockEnv::new().with("AUTUMN_SERVER__TLS__ENABLED", "false");
    assert!(
        !any_tls_env_var_set_in(&unrecognized),
        "an unrecognized AUTUMN_SERVER__TLS__* var must not mark TLS configured"
    );
    assert!(
        resolve_tls_paths_from_sources(
            false, // no [server.tls] section
            None,
            None,
            None,
            None,
            any_tls_env_var_set_in(&unrecognized),
        )
        .is_none(),
        "an unrecognized TLS env var must resolve as not-configured (no spurious Fail)"
    );

    // A recognized tuning var IS still detected (materializes the table).
    let recognized = MockEnv::new().with("AUTUMN_SERVER__TLS__HANDSHAKE_TIMEOUT_SECS", "5");
    assert!(
        any_tls_env_var_set_in(&recognized),
        "a recognized TLS tuning var must still mark TLS configured"
    );
}

// Env cert/key win over toml, and a fully-specified pair resolves as-is.
#[test]
fn tls_paths_env_overrides_toml() {
    let resolved = resolve_tls_paths_from_sources(
        true,
        Some("/toml/c.pem".to_owned()),
        Some("/toml/k.pem".to_owned()),
        Some("/env/c.pem".to_owned()),
        Some("/env/k.pem".to_owned()),
        true,
    )
    .expect("configured");
    assert_eq!(resolved.0, std::path::PathBuf::from("/env/c.pem"));
    assert_eq!(resolved.1, std::path::PathBuf::from("/env/k.pem"));
}

// A present-but-empty `AUTUMN_SERVER__TLS__CERT_PATH=` overrides the TOML cert path with an
// empty `PathBuf`, and the runtime fails fast on it (#1603). Doctor reads env vars with
// `.ok()` and no empty filter so it resolves the same empty path and grades a Fail.
#[test]
fn tls_empty_env_override_clears_toml_path() {
    use autumn_web::config::{Env, MockEnv};

    // TOML has a valid pair, but the deployment exports an empty CERT_PATH.
    let env = MockEnv::new().with("AUTUMN_SERVER__TLS__CERT_PATH", "");
    // As in `resolve_tls_paths`: a present-but-empty var is `Some("")` (a clearing
    // override); an unset var is `None` and falls through to TOML.
    let env_cert = env.var("AUTUMN_SERVER__TLS__CERT_PATH").ok();
    let env_key = env.var("AUTUMN_SERVER__TLS__KEY_PATH").ok();
    assert_eq!(
        env_cert.as_deref(),
        Some(""),
        "a present-but-empty CERT_PATH must survive as Some(\"\"), not be dropped"
    );
    assert!(env_key.is_none(), "an unset KEY_PATH stays None");

    let (cert, key) = resolve_tls_paths_from_sources(
        true,                              // [server.tls] section present
        Some("/toml/cert.pem".to_owned()), // valid TOML cert
        Some("/toml/key.pem".to_owned()),  // valid TOML key
        env_cert,                          // present-but-empty override
        env_key,                           // unset -> falls back to TOML key
        any_tls_env_var_set_in(&env),
    )
    .expect("a present TLS env var means TLS is configured");

    // The empty override wins over the TOML cert, matching the runtime.
    assert!(
        cert.as_os_str().is_empty(),
        "empty CERT_PATH override must clear the TOML cert path"
    );
    assert_eq!(
        key,
        std::path::PathBuf::from("/toml/key.pem"),
        "the unset KEY_PATH keeps the TOML value"
    );

    // An empty cert path is what `resolve_tls_doctor_data` maps to the incomplete-config
    // Invalid, the same failure the server reports at startup.
    let r = check_tls_impl(&TlsDoctorData::Invalid {
        detail: "[server.tls] must set both cert_path and key_path".to_owned(),
    });
    assert!(matches!(r.status, CheckStatus::Fail));
}

// TLS vars supplied through the `.env`/`.env.<profile>` overlay (not the process env) must be
// visible to doctor (#1603). `resolve_tls_paths` reads them through the profile-aware `Env`
// overlay; a map-backed `MockEnv` stands in for it here.
#[test]
fn dotenv_supplied_tls_var_is_detected() {
    use autumn_web::config::{Env, MockEnv};

    // A cert/key pair visible only through the overlay resolves as configured.
    let env = MockEnv::new()
        .with("AUTUMN_SERVER__TLS__CERT_PATH", "/dotenv/cert.pem")
        .with("AUTUMN_SERVER__TLS__KEY_PATH", "/dotenv/key.pem");
    assert!(
        any_tls_env_var_set_in(&env),
        "a dotenv-supplied TLS var must count as configured"
    );
    let env_cert = env
        .var("AUTUMN_SERVER__TLS__CERT_PATH")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let env_key = env
        .var("AUTUMN_SERVER__TLS__KEY_PATH")
        .ok()
        .filter(|v| !v.trim().is_empty());
    let resolved = resolve_tls_paths_from_sources(
        false, // no [server.tls] section in autumn.toml
        None,  // toml_cert
        None,  // toml_key
        env_cert,
        env_key,
        any_tls_env_var_set_in(&env),
    )
    .expect("dotenv-supplied TLS cert/key must resolve as configured");
    assert_eq!(resolved.0, std::path::PathBuf::from("/dotenv/cert.pem"));
    assert_eq!(resolved.1, std::path::PathBuf::from("/dotenv/key.pem"));

    // A tuning-only var (no cert/key) still marks TLS configured, so doctor emits the
    // "must set both" Fail instead of a false Pass.
    let tuning_only = MockEnv::new().with("AUTUMN_SERVER__TLS__RELOAD_INTERVAL_SECS", "30");
    assert!(
        any_tls_env_var_set_in(&tuning_only),
        "a dotenv-supplied tuning var must count as configured"
    );
    let (cert, key) = resolve_tls_paths_from_sources(
        false,
        None,
        None,
        None,
        None,
        any_tls_env_var_set_in(&tuning_only),
    )
    .expect("tuning-only dotenv TLS var must resolve as configured");
    assert!(
        cert.as_os_str().is_empty() && key.as_os_str().is_empty(),
        "cert/key must be empty so the caller reports 'must set both'"
    );
}

#[test]
fn tls_warn_when_feature_disabled() {
    let r = check_tls_impl(&TlsDoctorData::FeatureDisabled);
    assert!(matches!(r.status, CheckStatus::Warn));
    assert!(r.detail.as_deref().unwrap().contains("tls"));
}

// ── ACME preflight graders (issue #1608) ─────────────────────────────────

#[test]
fn acme_ports_pass_when_both_open() {
    let r = check_acme_ports_for_challenge(
        "app.example.com",
        PortReachability::Open,
        PortReachability::Open,
        false,
    );
    assert!(matches!(r.status, CheckStatus::Pass));
}

#[test]
fn acme_ports_fail_when_80_unreachable() {
    for p80 in [
        PortReachability::Refused,
        PortReachability::TimedOut,
        PortReachability::Error,
    ] {
        let r =
            check_acme_ports_for_challenge("app.example.com", p80, PortReachability::Open, false);
        assert!(matches!(r.status, CheckStatus::Fail), "port80={p80:?}");
        assert!(r.detail.as_deref().unwrap().contains("port 80"));
    }
}

#[test]
fn acme_ports_warn_when_only_443_down() {
    let r = check_acme_ports_for_challenge(
        "app.example.com",
        PortReachability::Open,
        PortReachability::Refused,
        false,
    );
    assert!(matches!(r.status, CheckStatus::Warn));
}

#[test]
fn acme_dns_pass_when_points_here() {
    let r = check_acme_dns_for_challenge("app.example.com", &DnsPointsHere::Matches, false);
    assert!(matches!(r.status, CheckStatus::Pass));
}

#[test]
fn acme_dns_fail_when_resolves_elsewhere() {
    let r = check_acme_dns_for_challenge(
        "app.example.com",
        &DnsPointsHere::ResolvesElsewhere {
            resolved: vec!["203.0.113.7".to_owned()],
        },
        false,
    );
    assert!(matches!(r.status, CheckStatus::Fail));
    assert!(r.detail.as_deref().unwrap().contains("203.0.113.7"));
}

#[test]
fn acme_dns_warn_when_indeterminate() {
    for outcome in [DnsPointsHere::Unresolved, DnsPointsHere::LocalIpsUnknown] {
        let r = check_acme_dns_for_challenge("app.example.com", &outcome, false);
        assert!(matches!(r.status, CheckStatus::Warn), "outcome={outcome:?}");
    }
}

// In NAT/container deployments the local source IP is private/CGNAT/link-local while the
// domain resolves to a public LB IP. With no public local IP the result is the inconclusive
// `LocalIpsUnknown`, not `ResolvesElsewhere` (which fails `--online --strict`).
#[test]
fn dns_private_local_ips_are_inconclusive_not_elsewhere() {
    let resolved: Vec<std::net::IpAddr> = vec!["203.0.113.10".parse().unwrap()];
    let local: Vec<std::net::IpAddr> = vec![
        "10.0.0.5".parse().unwrap(),     // RFC1918
        "172.16.4.9".parse().unwrap(),   // RFC1918
        "192.168.1.20".parse().unwrap(), // RFC1918
        "100.72.0.1".parse().unwrap(),   // CGNAT 100.64/10
        "169.254.3.4".parse().unwrap(),  // link-local
        "127.0.0.1".parse().unwrap(),    // loopback
        "fe80::1".parse().unwrap(),      // IPv6 link-local
        "fd00::1".parse().unwrap(),      // IPv6 unique-local
    ];
    assert_eq!(
        grade_dns_points_here(&resolved, &local),
        DnsPointsHere::LocalIpsUnknown,
        "only private/link-local local IPs must be inconclusive, never ResolvesElsewhere"
    );
}

#[test]
fn dns_public_local_ip_matching_result_points_here() {
    let ip: std::net::IpAddr = "203.0.113.10".parse().unwrap();
    // A private IP alongside a matching public one must not suppress the match.
    let local: Vec<std::net::IpAddr> = vec!["192.168.1.20".parse().unwrap(), ip];
    assert_eq!(grade_dns_points_here(&[ip], &local), DnsPointsHere::Matches);
}

#[test]
fn dns_public_local_ip_not_in_result_resolves_elsewhere() {
    let resolved: Vec<std::net::IpAddr> = vec!["203.0.113.10".parse().unwrap()];
    // A public local IP absent from the DNS result is a real mismatch.
    let local: Vec<std::net::IpAddr> = vec!["198.51.100.7".parse().unwrap()];
    assert_eq!(
        grade_dns_points_here(&resolved, &local),
        DnsPointsHere::ResolvesElsewhere {
            resolved: vec!["203.0.113.10".to_owned()],
        }
    );
}

#[test]
fn dns_unresolved_when_no_addresses() {
    let local: Vec<std::net::IpAddr> = vec!["203.0.113.9".parse().unwrap()];
    assert_eq!(
        grade_dns_points_here(&[], &local),
        DnsPointsHere::Unresolved
    );
}

// The domain resolves to two public addresses, only one of them this host. HTTP-01's
// challenge token is per-process, so a CA validating against the other address gets a 404:
// a partial match is a Warn naming the unmatched address, not a Pass.
#[test]
fn dns_partial_match_flags_unmatched_address() {
    let here: std::net::IpAddr = "203.0.113.10".parse().unwrap();
    let elsewhere: std::net::IpAddr = "198.51.100.7".parse().unwrap();
    let resolved: Vec<std::net::IpAddr> = vec![here, elsewhere];
    let local: Vec<std::net::IpAddr> = vec![here];

    assert_eq!(
        grade_dns_points_here(&resolved, &local),
        DnsPointsHere::PartialMatch {
            unmatched: vec!["198.51.100.7".to_owned()],
        },
        "an unmatched resolved address must not be swallowed by a first-match Pass"
    );

    let outcome = grade_dns_points_here(&resolved, &local);
    let r = check_acme_dns_for_challenge("app.example.com", &outcome, false);
    assert!(
        matches!(r.status, CheckStatus::Warn),
        "a partial DNS match must be a Warn, not a clean Pass"
    );
    assert!(
        r.detail
            .as_deref()
            .unwrap_or_default()
            .contains("198.51.100.7"),
        "the unmatched address must be reported: {:?}",
        r.detail
    );
}

#[test]
fn is_public_ip_classifies_ranges() {
    for public in ["203.0.113.10", "198.51.100.7", "2001:4860:4860::8888"] {
        assert!(
            is_public_ip(public.parse().unwrap()),
            "{public} should be public"
        );
    }
    for private in [
        "10.0.0.1",
        "172.16.0.1",
        "192.168.0.1",
        "100.64.0.1",
        "100.127.255.255",
        "169.254.1.1",
        "127.0.0.1",
        "0.0.0.0",
        "fe80::1",
        "fc00::1",
        "fdff::1",
        "::1",
    ] {
        assert!(
            !is_public_ip(private.parse().unwrap()),
            "{private} should NOT be public"
        );
    }
    // Just outside CGNAT (100.64/10) is public again.
    assert!(is_public_ip("100.128.0.1".parse().unwrap()));
    assert!(is_public_ip("100.63.255.255".parse().unwrap()));
}

#[test]
fn acme_ca_root_unset_against_a_custom_directory_warns() {
    // A private directory whose root is neither configured nor installed host-wide fails
    // every order at the TLS handshake, so `doctor --strict` must not grade it Pass.
    let r = check_acme_ca_root_impl(&AcmeCaRootData::MissingForPrivateDirectory);
    assert_eq!(r.status, CheckStatus::Warn);
    assert_eq!(r.name, "acme_ca_root");
    assert!(r.hint.unwrap().contains("ca_root_path"));
}

#[test]
fn acme_ca_root_unset_passes() {
    // Let's Encrypt (staging and production) serves its directory under a
    // publicly-trusted certificate, so the platform trust store is right.
    let r = check_acme_ca_root_impl(&AcmeCaRootData::NotConfigured);
    assert_eq!(r.status, CheckStatus::Pass);
    assert_eq!(r.name, "acme_ca_root");
}

#[test]
fn acme_ca_root_usable_passes() {
    let r = check_acme_ca_root_impl(&AcmeCaRootData::Usable);
    assert_eq!(r.status, CheckStatus::Pass);
}

#[test]
fn acme_ca_root_unreadable_fails() {
    // Setting ca_root_path REPLACES the client's trust anchors, so an
    // unreadable file leaves it trusting nothing: every order dies at the
    // TLS handshake. That is a Fail, not a Warn.
    let r = check_acme_ca_root_impl(&AcmeCaRootData::Unreadable {
        path: "/etc/autumn/pebble-root.pem".to_owned(),
        reason: "No such file or directory".to_owned(),
    });
    assert_eq!(r.status, CheckStatus::Fail);
    assert!(r.detail.unwrap().contains("/etc/autumn/pebble-root.pem"));
    assert!(r.hint.is_some());
}

#[test]
fn acme_ca_root_non_certificate_fails() {
    let r = check_acme_ca_root_impl(&AcmeCaRootData::NotACertificate {
        path: "/etc/autumn/notes.txt".to_owned(),
        reason: "no items found".to_owned(),
    });
    assert_eq!(r.status, CheckStatus::Fail);
    assert!(r.hint.unwrap().contains("BEGIN CERTIFICATE"));
}

#[test]
fn acme_ca_root_malformed_toml_value_fails() {
    // The runtime's `Option<PathBuf>` rejects a non-string, so the server
    // will not boot; doctor must not report the "unset" Pass for it.
    let r = check_acme_ca_root_impl(&AcmeCaRootData::Malformed {
        value: "123".to_owned(),
    });
    assert_eq!(r.status, CheckStatus::Fail);
    assert!(r.detail.unwrap().contains("not a string"));
}

#[test]
fn acme_ca_root_bundle_warns_that_only_the_first_cert_is_used() {
    // `builder_with_root` installs only the FIRST PEM section, and a root is
    // conventionally LAST in a fullchain bundle — so a bundle that "looks
    // fine" pins the leaf as the anchor and fails every order.
    let r = check_acme_ca_root_impl(&AcmeCaRootData::ExtraCertificatesIgnored {
        path: "/etc/autumn/fullchain.pem".to_owned(),
        certificates: 3,
    });
    assert_eq!(r.status, CheckStatus::Warn);
    let detail = r.detail.unwrap();
    assert!(detail.contains('3'));
    assert!(detail.contains("FIRST"));
}

#[test]
fn acme_ca_root_with_a_public_directory_warns() {
    let r = check_acme_ca_root_impl(&AcmeCaRootData::UnneededForPublicDirectory {
        path: "/etc/autumn/private-root.pem".to_owned(),
        directory: "production".to_owned(),
    });
    assert_eq!(r.status, CheckStatus::Warn);
    assert!(r.detail.unwrap().contains("production"));
}

/// The resolver must agree with `instant_acme::Account::builder_with_root`,
/// which is `CertificateDer::from_pem_file` (FIRST section only) plus
/// `RootCertStore::add`. Anything doctor passes that the runtime rejects is
/// a false green light on a config that can only produce failed orders.
#[test]
fn acme_ca_root_resolver_matches_what_the_runtime_accepts() {
    let dir = tempfile::tempdir().expect("tempdir");

    assert_eq!(
        resolve_acme_ca_root_data(None, None, "production"),
        AcmeCaRootData::NotConfigured
    );
    // Unset against a custom directory is the failure this check exists to catch.
    assert_eq!(
        resolve_acme_ca_root_data(None, None, "custom-abc"),
        AcmeCaRootData::MissingForPrivateDirectory
    );
    assert!(matches!(
        resolve_acme_ca_root_data(None, Some("123"), "custom-abc"),
        AcmeCaRootData::Malformed { .. }
    ));

    let missing = dir.path().join("absent.pem");
    assert!(matches!(
        resolve_acme_ca_root_data(Some(&missing), None, "custom-abc"),
        AcmeCaRootData::Unreadable { .. }
    ));

    // A directory is not a root PEM, and must not be read as one.
    assert!(matches!(
        resolve_acme_ca_root_data(Some(dir.path()), None, "custom-abc"),
        AcmeCaRootData::Unreadable { .. }
    ));

    let junk = dir.path().join("junk.pem");
    std::fs::write(&junk, "not a certificate").expect("write");
    assert!(matches!(
        resolve_acme_ca_root_data(Some(&junk), None, "custom-abc"),
        AcmeCaRootData::NotACertificate { .. }
    ));

    // A PEM block wrapping non-DER passes the PEM decoder but not `RootCertStore::add`,
    // which is where the runtime fails.
    let bogus = dir.path().join("bogus.pem");
    std::fs::write(
        &bogus,
        "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
    )
    .expect("write");
    assert!(
        matches!(
            resolve_acme_ca_root_data(Some(&bogus), None, "custom-abc"),
            AcmeCaRootData::NotACertificate { .. }
        ),
        "a PEM block holding junk must not pass; the runtime rejects it"
    );

    let (root_pem, _) = self_signed_root_pem();
    let root = dir.path().join("root.pem");
    std::fs::write(&root, &root_pem).expect("write");
    assert_eq!(
        resolve_acme_ca_root_data(Some(&root), None, "custom-abc"),
        AcmeCaRootData::Usable
    );

    // ...but pinned against a public Let's Encrypt directory it is a Warn.
    assert!(matches!(
        resolve_acme_ca_root_data(Some(&root), None, "production"),
        AcmeCaRootData::UnneededForPublicDirectory { .. }
    ));

    // A bundle warns: only the first section becomes an anchor.
    let bundle = dir.path().join("fullchain.pem");
    std::fs::write(&bundle, format!("{root_pem}{root_pem}")).expect("write");
    assert!(matches!(
        resolve_acme_ca_root_data(Some(&bundle), None, "custom-abc"),
        AcmeCaRootData::ExtraCertificatesIgnored {
            certificates: 2,
            ..
        }
    ));

    // A bundle against a public directory reports the public-directory case: trimming the
    // bundle would still leave ca_root_path set against Let's Encrypt, the real failure.
    assert!(
        matches!(
            resolve_acme_ca_root_data(Some(&bundle), None, "production"),
            AcmeCaRootData::UnneededForPublicDirectory { .. }
        ),
        "a bundle must not mask the public-directory warning"
    );
}

/// A self-signed CA certificate PEM, for the `ca_root_path` resolver tests.
fn self_signed_root_pem() -> (String, String) {
    let key = rcgen::KeyPair::generate().expect("key");
    let mut params = rcgen::CertificateParams::new(Vec::new()).expect("params");
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params.key_usages = vec![
        rcgen::KeyUsagePurpose::KeyCertSign,
        rcgen::KeyUsagePurpose::CrlSign,
    ];
    let cert = params.self_signed(&key).expect("self-sign");
    (cert.pem(), key.serialize_pem())
}

#[test]
fn acme_stored_cert_pass_when_none_yet() {
    let r = check_acme_stored_cert_impl(&TlsDoctorData::NotConfigured);
    assert!(matches!(r.status, CheckStatus::Pass));
    assert!(r.detail.as_deref().unwrap().contains("first boot"));
}

#[test]
fn acme_stored_cert_fail_when_expired() {
    let r = check_acme_stored_cert_impl(&TlsDoctorData::Healthy {
        not_yet_valid: false,
        expired: true,
        days_until_expiry: -3,
    });
    assert!(matches!(r.status, CheckStatus::Fail));
}

#[test]
fn acme_stored_cert_fail_when_not_yet_valid() {
    // As in check_tls_impl: a cert whose notBefore is in the future fails every handshake
    // until its window opens, so it is a Fail even when the expiry fields would Pass.
    let r = check_acme_stored_cert_impl(&TlsDoctorData::Healthy {
        not_yet_valid: true,
        expired: false,
        days_until_expiry: 365,
    });
    assert!(matches!(r.status, CheckStatus::Fail));
    assert!(r.detail.as_deref().unwrap().contains("not yet valid"));
}

#[test]
fn acme_stored_cert_warn_when_near_expiry() {
    let r = check_acme_stored_cert_impl(&TlsDoctorData::Healthy {
        not_yet_valid: false,
        expired: false,
        days_until_expiry: 10,
    });
    assert!(matches!(r.status, CheckStatus::Warn));
}

#[test]
fn acme_stored_cert_pass_when_healthy() {
    let r = check_acme_stored_cert_impl(&TlsDoctorData::Healthy {
        not_yet_valid: false,
        expired: false,
        days_until_expiry: 75,
    });
    assert!(matches!(r.status, CheckStatus::Pass));
}

/// A minimal, valid [`AcmeDoctorConfig`] for the pure `check_acme_config_impl`
/// tests, so each case names only the field it exercises. Mirrors the runtime
/// defaults an absent key resolves to (port 80, renew-before 30 days,
/// `config/acme`, staging) with no recorded deserialize errors.
fn acme_doctor_cfg(domains: &[&str], contact_email: &str) -> AcmeDoctorConfig {
    AcmeDoctorConfig {
        domains: domains.iter().map(|d| (*d).to_owned()).collect(),
        contact_email: contact_email.to_owned(),
        http_challenge_port: 80,
        renew_before_days: 30,
        cache_dir: std::path::PathBuf::from("config/acme"),
        directory_label: "staging".to_owned(),
        directory_error: None,
        port_error: None,
        ca_root_path: None,
        ca_root_error: None,
        domains_error: None,
        renew_before_days_error: None,
        cache_dir_error: None,
        contact_email_error: None,
        section_error: None,
        dns: None,
        dns_error: None,
        custom_domains: None,
        custom_domains_error: None,
    }
}

// ── DNS-01 / wildcard preflight (issue #1620) ─────────────────────────────

fn acme_dns_cfg(
    provider: autumn_web::config::AcmeDnsProvider,
) -> autumn_web::config::AcmeDnsConfig {
    toml::from_str(&format!("provider = \"{}\"\n", provider.as_str()))
        .expect("the minimal DNS section parses")
}

// ── Tenant custom domains (#1635) ───────────────────────────────────

/// A read of `count` healthy records, for the config check's arithmetic.
fn read_of(count: usize) -> CustomDomainRegistryRead {
    CustomDomainRegistryRead {
        domains: (0..count)
            .map(|i| {
                (
                    format!("d{i}.clientco.com"),
                    "tenant-a".to_owned(),
                    "active".to_owned(),
                    None,
                )
            })
            .collect(),
        ..CustomDomainRegistryRead::default()
    }
}

fn custom_domains_config(enabled: bool) -> autumn_web::config::CustomDomainsConfig {
    autumn_web::config::CustomDomainsConfig {
        enabled,
        ingress_hostname: Some("ingress.myapp.com".to_owned()),
        ..autumn_web::config::CustomDomainsConfig::default()
    }
}

#[test]
fn custom_domains_config_check_grades_the_section() {
    // Absent section: nothing to say.
    let empty = CustomDomainRegistryRead::default();
    assert!(check_custom_domains_config_impl(None, None, &empty).is_none());

    // Disabled: a Pass that says so, not silence.
    let off = check_custom_domains_config_impl(Some(&custom_domains_config(false)), None, &empty)
        .expect("a present section is always graded");
    assert_eq!(off.status, CheckStatus::Pass);
    assert!(off.detail.unwrap().contains("enabled = false"));

    // Enabled with an ingress: Pass, naming the count and the cap.
    let on =
        check_custom_domains_config_impl(Some(&custom_domains_config(true)), None, &read_of(3))
            .unwrap();
    assert_eq!(on.status, CheckStatus::Pass);
    assert!(on.detail.unwrap().contains('3'));

    // Enabled with no ingress: the same Fail the runtime exits on at boot.
    let no_ingress = autumn_web::config::CustomDomainsConfig {
        enabled: true,
        ingress_hostname: None,
        ..autumn_web::config::CustomDomainsConfig::default()
    };
    assert_eq!(
        check_custom_domains_config_impl(Some(&no_ingress), None, &empty)
            .unwrap()
            .status,
        CheckStatus::Fail
    );

    // A malformed section fails rather than reading as "off".
    assert_eq!(
        check_custom_domains_config_impl(None, Some("unknown field `ingres_hostname`"), &empty)
            .unwrap()
            .status,
        CheckStatus::Fail
    );

    // Over the cap is a Warn: the stored domains still serve.
    let mut capped = custom_domains_config(true);
    capped.max_domains = 2;
    assert_eq!(
        check_custom_domains_config_impl(Some(&capped), None, &read_of(5))
            .unwrap()
            .status,
        CheckStatus::Warn
    );
}

/// A read of one healthy record per hostname.
fn read_of_hosts(hosts: &[&str]) -> CustomDomainRegistryRead {
    CustomDomainRegistryRead {
        domains: hosts
            .iter()
            .map(|h| {
                (
                    (*h).to_owned(),
                    "tenant-a".to_owned(),
                    "pending_dns".to_owned(),
                    None,
                )
            })
            .collect(),
        ..CustomDomainRegistryRead::default()
    }
}

/// #2643: doctor warns when a registered domain gets no DNS instructions.
/// It uses the same builder as the tenant view.
#[test]
fn custom_domains_config_check_warns_when_a_domain_gets_no_dns_instructions() {
    let hostname_only = custom_domains_config(true);
    let warn = check_custom_domains_config_impl(
        Some(&hostname_only),
        None,
        &read_of_hosts(&["app.clientco.com", "clientco.co.uk"]),
    )
    .unwrap();
    assert_eq!(warn.status, CheckStatus::Warn);
    let detail = warn.detail.unwrap();
    assert!(detail.starts_with("1 registered domain gets"), "{detail}");
    assert!(detail.contains("clientco.co.uk"), "{detail}");
    assert!(!detail.contains("app.clientco.com"), "{detail}");
    assert!(warn.hint.unwrap().contains("ingress_ipv4"));

    // Subdomains only: a CNAME serves them all.
    let subs = check_custom_domains_config_impl(
        Some(&hostname_only),
        None,
        &read_of_hosts(&["app.clientco.com", "app.clientco.co.uk"]),
    )
    .unwrap();
    assert_eq!(subs.status, CheckStatus::Pass);

    // Addresses configured: the apex has its A records.
    let mut with_addresses = custom_domains_config(true);
    with_addresses.ingress_ipv4 = vec!["203.0.113.10".to_owned()];
    let pass = check_custom_domains_config_impl(
        Some(&with_addresses),
        None,
        &read_of_hosts(&["clientco.co.uk"]),
    )
    .unwrap();
    assert_eq!(pass.status, CheckStatus::Pass);

    // Addresses only: a subdomain gets no CNAME target.
    with_addresses.ingress_hostname = None;
    let no_cname = check_custom_domains_config_impl(
        Some(&with_addresses),
        None,
        &read_of_hosts(&["app.clientco.co.uk"]),
    )
    .unwrap();
    assert_eq!(no_cname.status, CheckStatus::Warn);
    assert!(no_cname.hint.unwrap().contains("ingress_hostname"));

    // Many domains: the detail shows five names and a count.
    let hosts: Vec<String> = (1..=7).map(|i| format!("c{i}.co.uk")).collect();
    let hosts: Vec<&str> = hosts.iter().map(String::as_str).collect();
    let many = check_custom_domains_config_impl(Some(&hostname_only), None, &read_of_hosts(&hosts))
        .unwrap();
    let detail = many.detail.unwrap();
    assert!(detail.starts_with("7 registered domains get"), "{detail}");
    assert!(detail.contains("c5.co.uk and 2 more"), "{detail}");
    assert!(!detail.contains("c6.co.uk"), "{detail}");
}

fn probe(status: &str, dns: CustomDomainDns) -> CustomDomainProbe {
    CustomDomainProbe {
        hostname: "app.clientco.com".to_owned(),
        tenant: "tenant-a".to_owned(),
        status: status.to_owned(),
        dns,
    }
}

#[test]
fn the_probe_names_only_the_addresses_that_are_not_the_ingress() {
    // The addresses shown are computed, not parsed back out of the grader's message.
    let ingress = autumn_web::custom_domain::ExpectedIngress {
        hostname: None,
        ipv4: vec!["203.0.113.10".parse().unwrap()],
        ipv6: vec![],
    };
    assert!(ingress_contains(&ingress, "203.0.113.10".parse().unwrap()));
    assert!(!ingress_contains(&ingress, "198.51.100.7".parse().unwrap()));

    // An ingress that resolves to nothing is inconclusive, not a failure: doctor may not see
    // the ingress from where it runs.
    let empty = autumn_web::custom_domain::ExpectedIngress::default();
    assert_eq!(
        resolve_custom_domain_dns("no-such-host.invalid", &empty),
        CustomDomainDns::IngressUnknown
    );
}

#[test]
fn a_live_custom_domain_whose_dns_moved_away_fails() {
    let moved = probe(
        "active",
        CustomDomainDns::PointsElsewhere {
            seen: vec!["198.51.100.7".to_owned()],
        },
    );
    let result = check_custom_domain_dns_impl(&moved);
    assert_eq!(result.status, CheckStatus::Fail);
    let detail = result.detail.unwrap();
    assert!(detail.contains("app.clientco.com"), "{detail}");
    assert!(detail.contains("tenant-a"), "{detail}");
    assert!(detail.contains("198.51.100.7"), "{detail}");

    // Gone entirely is just as bad.
    assert_eq!(
        check_custom_domain_dns_impl(&probe("active", CustomDomainDns::Unresolved)).status,
        CheckStatus::Fail
    );
}

#[test]
fn a_pending_custom_domain_that_does_not_point_here_yet_is_only_a_warning() {
    // Not yet published is the ordinary state right after registration.
    assert_eq!(
        check_custom_domain_dns_impl(&probe("pending_dns", CustomDomainDns::Unresolved)).status,
        CheckStatus::Warn
    );
    assert_eq!(
        check_custom_domain_dns_impl(&probe(
            "pending_dns",
            CustomDomainDns::PointsElsewhere {
                seen: vec!["198.51.100.7".to_owned()],
            }
        ))
        .status,
        CheckStatus::Warn
    );
    // Pointing here is a Pass whatever the state.
    assert_eq!(
        check_custom_domain_dns_impl(&probe("active", CustomDomainDns::PointsHere)).status,
        CheckStatus::Pass
    );
    // Unknowable from inside a NAT is never a hard failure.
    assert_eq!(
        check_custom_domain_dns_impl(&probe("active", CustomDomainDns::IngressUnknown)).status,
        CheckStatus::Warn
    );
}

#[test]
fn the_ingress_hostname_is_resolved_alongside_the_configured_addresses() {
    // Mixed setup: tenant subdomains CNAME to a load balancer while apex domains use static
    // A/AAAA records. The runtime grades against the union of both
    // (`CustomDomainTask::effective_ingress`), so the hostname is resolved even when
    // addresses are configured.
    let ingress = autumn_web::custom_domain::ExpectedIngress {
        // Resolvable without a network, and not one of the apex addresses.
        hostname: Some("localhost".to_owned()),
        ipv4: vec!["203.0.113.10".parse().unwrap()],
        ipv6: vec![],
    };
    assert_eq!(
        resolve_custom_domain_dns("localhost", &ingress),
        CustomDomainDns::PointsHere,
        "a domain pointing at the ingress HOSTNAME must grade as pointing here even when \
             apex addresses are configured too"
    );

    // A domain at neither the hostname nor the addresses is elsewhere.
    let apex_only = autumn_web::custom_domain::ExpectedIngress {
        hostname: Some("no-such-ingress.invalid".to_owned()),
        ipv4: vec!["203.0.113.10".parse().unwrap()],
        ipv6: vec![],
    };
    assert!(matches!(
        resolve_custom_domain_dns("localhost", &apex_only),
        CustomDomainDns::PointsElsewhere { .. }
    ));
}

#[test]
fn a_registry_doctor_cannot_read_is_a_failure_not_an_empty_one() {
    // The runtime's `load()` fails on an unreadable directory, which also stops every new
    // registration (#1635), so doctor must not report it as "0 registered, Pass".
    let unreadable = CustomDomainRegistryRead {
        unreadable: Some("/var/lib/autumn/custom-domains: permission denied".to_owned()),
        ..CustomDomainRegistryRead::default()
    };
    let result =
        check_custom_domains_config_impl(Some(&custom_domains_config(true)), None, &unreadable)
            .unwrap();
    assert_eq!(result.status, CheckStatus::Fail);
    let detail = result.detail.unwrap();
    assert!(detail.contains("permission denied"), "{detail}");
    assert!(detail.contains("cannot be read"), "{detail}");

    // A single unparseable record is a Warn, not a Fail: the runtime skips
    // it, serves the rest, and refuses new domains.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("good.json"),
        serde_json::json!({
            "hostname": "app.clientco.com",
            "tenant": "tenant-a",
            "status": "active",
            "failure_reason": null,
            "registered_at_unix": 1,
            "verified_at_unix": 1,
            "activated_at_unix": 1,
            "cert_not_after_unix": 2,
            "consecutive_failures": 0,
            "next_attempt_unix": null
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(dir.path().join("torn.json"), "{not json").unwrap();
    let read = read_custom_domain_registry(dir.path());
    assert_eq!(read.domains.len(), 1, "the readable record still counts");
    assert_eq!(read.skipped.len(), 1, "and the torn one is reported");
    assert!(read.unreadable.is_none());
    let partial =
        check_custom_domains_config_impl(Some(&custom_domains_config(true)), None, &read).unwrap();
    assert_eq!(partial.status, CheckStatus::Warn);
    let detail = partial.detail.unwrap();
    assert!(detail.contains("will not load"), "{detail}");
    assert!(
        detail.contains("no new domain can be connected"),
        "{detail}"
    );
}

#[test]
fn port_80_is_required_for_custom_domains_whatever_the_deployment_uses() {
    // The deployment's own cert may use DNS-01, under which a closed port 80 is optional.
    // Tenant zones belong to tenants, so every tenant cert is HTTP-01 and a closed port 80
    // fails them all while `acme_ports` reports the deployment healthy.
    let optional_for_the_deployment = check_acme_ports_for_challenge(
        "myapp.com",
        PortReachability::Refused,
        PortReachability::Open,
        true,
    );
    assert_eq!(optional_for_the_deployment.status, CheckStatus::Warn);

    let result = check_custom_domain_http01_impl(
        "ingress.myapp.com",
        &[("203.0.113.10".to_owned(), PortReachability::Refused)],
    );
    assert_eq!(
        result.status,
        CheckStatus::Fail,
        "a closed port 80 blocks every tenant custom domain"
    );
    let detail = result.detail.unwrap();
    assert!(detail.contains("ingress.myapp.com"), "{detail}");
    assert!(detail.contains("HTTP-01"), "{detail}");

    for unreachable in [PortReachability::TimedOut, PortReachability::Error] {
        assert_eq!(
            check_custom_domain_http01_impl(
                "203.0.113.10",
                &[("203.0.113.10".to_owned(), unreachable)]
            )
            .status,
            CheckStatus::Fail
        );
    }
    assert_eq!(
        check_custom_domain_http01_impl(
            "ingress.myapp.com",
            &[("203.0.113.10".to_owned(), PortReachability::Open)]
        )
        .status,
        CheckStatus::Pass
    );
}

#[test]
fn one_unreachable_address_behind_the_ingress_fails_the_http01_check() {
    // A load balancer published as several A/AAAA records is reached at whichever address
    // the CA's resolver returns, so one member that drops port 80 fails HTTP-01 for the
    // tenants that land on it. Every address is probed.
    let mixed = check_custom_domain_http01_impl(
        "ingress.myapp.com",
        &[
            ("203.0.113.10".to_owned(), PortReachability::Open),
            ("203.0.113.11".to_owned(), PortReachability::TimedOut),
            ("2001:db8::1".to_owned(), PortReachability::Open),
        ],
    );
    assert_eq!(mixed.status, CheckStatus::Fail);
    let detail = mixed.detail.unwrap();
    assert!(detail.contains("203.0.113.11"), "{detail}");
    assert!(
        !detail.contains("203.0.113.10"),
        "only the unreachable addresses are named: {detail}"
    );

    // All reachable passes and says how many were probed.
    let all_open = check_custom_domain_http01_impl(
        "ingress.myapp.com",
        &[
            ("203.0.113.10".to_owned(), PortReachability::Open),
            ("2001:db8::1".to_owned(), PortReachability::Open),
        ],
    );
    assert_eq!(all_open.status, CheckStatus::Pass);
    assert!(all_open.detail.unwrap().contains('2'));

    // A target that resolves to nothing is reported, not silently passed.
    let unresolvable = check_custom_domain_http01_impl("ingress.myapp.com", &[]);
    assert_eq!(unresolvable.status, CheckStatus::Fail);
    assert!(unresolvable.detail.unwrap().contains("does not resolve"));

    // The probe walks every resolved address. `localhost` resolves without a network, and
    // nothing listens on port 1.
    let probed = probe_port_every_address("localhost", 1);
    assert!(!probed.is_empty());
    assert!(
        probed
            .iter()
            .all(|(_, state)| *state != PortReachability::Open)
    );
}

// #2642: a pending domain's TXT token is graded apart from its address.
#[test]
fn the_txt_grader_tells_missing_from_stale_from_present() {
    let ok = |values: &[&str]| Ok(values.iter().map(|v| (*v).to_owned()).collect());
    assert_eq!(
        grade_custom_domain_txt("tok", &[Err("timeout".to_owned()), ok(&["tok"])]),
        CustomDomainTxt::Present
    );
    assert_eq!(
        grade_custom_domain_txt("tok", &[ok(&[])]),
        CustomDomainTxt::Missing
    );
    assert_eq!(
        grade_custom_domain_txt("tok", &[ok(&["old-token"]), ok(&[])]),
        CustomDomainTxt::Stale { values: 1 }
    );
    assert_eq!(
        grade_custom_domain_txt("tok", &[Err("REFUSED".to_owned())]),
        CustomDomainTxt::Unanswerable("REFUSED".to_owned())
    );
}

#[test]
fn the_txt_check_names_the_record_and_the_token_to_publish() {
    let probe = |txt| CustomDomainOwnershipProbe {
        hostname: "app.clientco.com".to_owned(),
        tenant: "tenant-b".to_owned(),
        token: "tok".to_owned(),
        txt,
    };
    let present = check_custom_domain_txt_impl(&probe(CustomDomainTxt::Present));
    assert_eq!(present.name, "custom_domain_txt");
    assert_eq!(present.status, CheckStatus::Pass);

    let missing = check_custom_domain_txt_impl(&probe(CustomDomainTxt::Missing));
    assert_eq!(missing.status, CheckStatus::Warn);
    let detail = missing.detail.unwrap();
    assert!(detail.contains("not published"), "{detail}");
    assert!(
        detail.contains("`_autumn-challenge.app.clientco.com` TXT `tok`"),
        "{detail}"
    );

    let stale = check_custom_domain_txt_impl(&probe(CustomDomainTxt::Stale { values: 1 }));
    assert_eq!(stale.status, CheckStatus::Warn);
    assert!(stale.detail.unwrap().contains("earlier registration"));
}

#[test]
fn the_registry_reader_skips_unreadable_records_and_sorts() {
    let dir = tempfile::tempdir().unwrap();
    // A missing directory is empty, not an error: nothing has registered yet.
    let absent = read_custom_domain_registry(&dir.path().join("absent"));
    assert!(absent.domains.is_empty());
    assert!(
        absent.unreadable.is_none(),
        "a directory that does not exist yet is not a fault"
    );

    for (file, host) in [("b.json", "b.clientco.com"), ("a.json", "a.clientco.com")] {
        std::fs::write(
            dir.path().join(file),
            serde_json::json!({
                "hostname": host,
                "tenant": "tenant-a",
                "status": "active",
                "failure_reason": null,
                "registered_at_unix": 1,
                "verified_at_unix": 1,
                "activated_at_unix": 1,
                "cert_not_after_unix": 2,
                "consecutive_failures": 0,
                "next_attempt_unix": null
            })
            .to_string(),
        )
        .unwrap();
    }
    std::fs::write(dir.path().join("corrupt.json"), "{not json").unwrap();
    std::fs::write(dir.path().join("ignored.txt"), "irrelevant").unwrap();

    let read = read_custom_domain_registry(dir.path());
    let records = read.domains;
    assert_eq!(
        records.len(),
        2,
        "the corrupt record must not blind the rest"
    );
    assert_eq!(records[0].0, "a.clientco.com");
    assert_eq!(records[1].0, "b.clientco.com");
    // Records from before #2642 carry no token.
    assert_eq!(records[0].3, None);
}

#[test]
fn dns_credential_check_passes_when_no_dns_section_is_configured() {
    let result = check_acme_dns_credential_impl(&DnsCredentialOutcome::NotConfigured);
    assert_eq!(result.status, CheckStatus::Pass);
    assert!(
        result.detail.unwrap().contains("HTTP-01"),
        "the pass must explain why no credential is needed"
    );
}

// A missing DNS provider credential is a Fail, not a Warn: every issuance and renewal fails,
// and nothing about the running app shows it until the cert expires.
#[test]
fn a_missing_dns_credential_fails_and_says_where_to_put_it() {
    let outcome = DnsCredentialOutcome::Unusable(
        "no Cloudflare API token found for [server.tls.acme.dns] credential `acme_dns`: add \
             it under `[acme_dns]` in the encrypted credentials store (`autumn credentials edit`) \
             as `api_token = \"...\"`, or set the AUTUMN_ACME_DNS_API_TOKEN environment variable"
            .to_owned(),
    );
    let result = check_acme_dns_credential_impl(&outcome);
    assert_eq!(result.status, CheckStatus::Fail);
    let detail = result.detail.unwrap();
    assert!(detail.contains("api_token"), "got: {detail}");
    assert!(detail.contains("autumn credentials edit"), "got: {detail}");
}

// The runtime refuses to boot on a `[server.tls.acme.dns]` that does not deserialize (such
// as one with an inline `api_token`), so doctor fails it rather than report no provider.
#[test]
fn a_malformed_dns_section_fails_and_names_the_problem() {
    let result = check_acme_dns_credential_impl(&DnsCredentialOutcome::Malformed(
        "unknown field `api_token`".to_owned(),
    ));
    assert_eq!(result.status, CheckStatus::Fail);
    assert!(result.detail.unwrap().contains("api_token"));
    assert!(result.hint.unwrap().contains("never in autumn.toml"));
}

#[test]
fn a_usable_dns_credential_passes_and_names_the_provider_and_key() {
    let result = check_acme_dns_credential_impl(&DnsCredentialOutcome::Usable {
        provider: "cloudflare".to_owned(),
        key: "acme_dns".to_owned(),
    });
    assert_eq!(result.status, CheckStatus::Pass);
    let detail = result.detail.unwrap();
    assert!(detail.contains("cloudflare"), "got: {detail}");
    assert!(detail.contains("acme_dns"), "got: {detail}");
}

// A challenge name the resolvers cannot answer for defeats a correct TXT record, so it is a
// Fail; leftover records are only a Warn.
#[test]
fn challenge_dns_visibility_grades_answerability_then_leftovers() {
    let fqdn = "_acme-challenge.myapp.com";

    let pass =
        check_acme_dns_propagation_impl(fqdn, &ChallengeDnsVisibility::Answered { values: 0 });
    assert_eq!(pass.status, CheckStatus::Pass);

    let warn = check_acme_dns_propagation_impl(fqdn, &ChallengeDnsVisibility::Stale { values: 2 });
    assert_eq!(warn.status, CheckStatus::Warn);
    assert!(warn.detail.unwrap().contains('2'));

    let fail = check_acme_dns_propagation_impl(
        fqdn,
        &ChallengeDnsVisibility::Unanswerable(
            "SERVFAIL — the zone's nameservers did not answer".to_owned(),
        ),
    );
    assert_eq!(fail.status, CheckStatus::Fail);
    let detail = fail.detail.unwrap();
    assert!(
        detail.contains(fqdn),
        "the message must name the record: {detail}"
    );
    assert!(detail.contains("SERVFAIL"), "got: {detail}");
}

// A subdomain-per-tenant deployment whose certificate does not cover `tenancy.base_domain`'s
// subdomains serves a name mismatch to every tenant.
#[test]
fn tenancy_base_domain_must_be_covered_by_the_certificate() {
    let single = vec!["myapp.com".to_owned()];
    let covers = acme_covers_tenant_subdomains("myapp.com", &single);
    assert!(!covers, "an apex-only certificate covers no subdomain");
    let result = check_acme_tenancy_domain_impl(Some("myapp.com"), &single, covers);
    assert_eq!(result.status, CheckStatus::Fail);
    let detail = result.detail.unwrap();
    assert!(detail.contains("myapp.com"), "got: {detail}");
    assert!(result.hint.unwrap().contains("*.<base_domain>"));

    let wildcard = vec!["myapp.com".to_owned(), "*.myapp.com".to_owned()];
    let covers = acme_covers_tenant_subdomains("myapp.com", &wildcard);
    assert!(covers);
    assert_eq!(
        check_acme_tenancy_domain_impl(Some("myapp.com"), &wildcard, covers).status,
        CheckStatus::Pass
    );

    // No tenancy configured: nothing to cover.
    assert_eq!(
        check_acme_tenancy_domain_impl(None, &single, false).status,
        CheckStatus::Pass
    );
    assert_eq!(
        check_acme_tenancy_domain_impl(Some("   "), &single, false).status,
        CheckStatus::Pass
    );
}

// An explicitly-listed tenant hostname is NOT coverage for tenant N+1 — the
// probe host must be one no explicit SAN could plausibly name.
#[test]
fn one_explicit_tenant_san_is_not_subdomain_coverage() {
    let explicit = vec!["myapp.com".to_owned(), "tenant1.myapp.com".to_owned()];
    assert!(!acme_covers_tenant_subdomains("myapp.com", &explicit));
    // A wildcard for a different zone is not coverage either.
    assert!(!acme_covers_tenant_subdomains(
        "myapp.com",
        &["*.other.com".to_owned()]
    ));
}

// The address check is HTTP-01-specific: a DNS-01 wildcard deployment behind a load balancer
// must not fail `--online --strict` because its name resolves elsewhere (#1620).
#[test]
fn resolving_elsewhere_is_not_a_failure_under_dns01() {
    let elsewhere = DnsPointsHere::ResolvesElsewhere {
        resolved: vec!["203.0.113.10".to_owned()],
    };

    // HTTP-01: the CA fetches the token from whatever the name resolves to,
    // so pointing elsewhere means issuance hits the wrong server.
    assert_eq!(
        check_acme_dns_for_challenge("myapp.com", &elsewhere, false).status,
        CheckStatus::Fail
    );

    // DNS-01: the CA reads a TXT record and never connects here at all.
    let dns01 = check_acme_dns_for_challenge("myapp.com", &elsewhere, true);
    assert_eq!(dns01.status, CheckStatus::Pass);
    assert!(
        dns01.detail.unwrap().contains("TXT record"),
        "the pass must say why the mismatch does not matter"
    );

    // A partial match and an unknowable local IP are the same story.
    for inconclusive in [
        DnsPointsHere::PartialMatch {
            unmatched: vec!["203.0.113.10".to_owned()],
        },
        DnsPointsHere::LocalIpsUnknown,
    ] {
        assert_eq!(
            check_acme_dns_for_challenge("myapp.com", &inconclusive, true).status,
            CheckStatus::Pass
        );
    }

    // A name that resolves nowhere is still worth a Warn: issuance would
    // succeed, but no visitor could reach the app.
    let unresolved = check_acme_dns_for_challenge("myapp.com", &DnsPointsHere::Unresolved, true);
    assert_eq!(unresolved.status, CheckStatus::Warn);
    assert!(unresolved.detail.unwrap().contains("visitors"));

    // Resolving here is a plain pass either way.
    for dns01 in [false, true] {
        assert_eq!(
            check_acme_dns_for_challenge("myapp.com", &DnsPointsHere::Matches, dns01).status,
            CheckStatus::Pass
        );
    }
}

// Under DNS-01 the CA never connects to :80, so an unreachable port 80 costs
// only the HTTP→HTTPS redirect. Failing it would make `doctor --online
// --strict` reject a correct wildcard deployment on a :443-only host.
#[test]
fn port_80_is_only_a_warning_under_dns01() {
    let http01 = check_acme_ports_for_challenge(
        "myapp.com",
        PortReachability::Refused,
        PortReachability::Open,
        false,
    );
    assert_eq!(http01.status, CheckStatus::Fail);

    let dns01 = check_acme_ports_for_challenge(
        "myapp.com",
        PortReachability::Refused,
        PortReachability::Open,
        true,
    );
    assert_eq!(dns01.status, CheckStatus::Warn);
    assert!(
        dns01.detail.unwrap().contains("redirect"),
        "the warning must say what is actually lost"
    );

    // With both ports open the grading is identical either way.
    for dns in [false, true] {
        assert_eq!(
            check_acme_ports_for_challenge(
                "myapp.com",
                PortReachability::Open,
                PortReachability::Open,
                dns
            )
            .status,
            CheckStatus::Pass
        );
    }
}

// A `*.myapp.com` entry has no address record of its own, so it is probed as the base domain
// it covers, deduplicated against an explicit apex.
#[test]
fn wildcard_domains_are_probed_as_their_base_domain() {
    let mut cfg = acme_doctor_cfg(&["myapp.com", "*.myapp.com"], "ops@myapp.com");
    cfg.dns = Some(acme_dns_cfg(
        autumn_web::config::AcmeDnsProvider::Cloudflare,
    ));
    assert_eq!(
        acme_online_probe_domains(&cfg),
        vec!["myapp.com".to_owned()],
        "the apex is probed once, and the wildcard resolves to it"
    );

    // A wildcard with no explicit apex still probes the base domain.
    let cfg = acme_doctor_cfg(&["*.myapp.com"], "ops@myapp.com");
    assert_eq!(
        acme_online_probe_domains(&cfg),
        vec!["myapp.com".to_owned()]
    );

    // Non-wildcard configs are unchanged.
    let cfg = acme_doctor_cfg(&["a.example.com", "b.example.com"], "ops@example.com");
    assert_eq!(
        acme_online_probe_domains(&cfg),
        vec!["a.example.com".to_owned(), "b.example.com".to_owned()]
    );
}

// #2478: a wildcard needs no apex record, so reachability checks use a
// host the wildcard covers. `_acme-challenge` still uses the base name.
#[test]
fn wildcard_reachability_probes_a_covered_host() {
    let cfg = acme_doctor_cfg(&["*.myapp.com"], "ops@myapp.com");
    assert_eq!(
        acme_online_reachability_hosts(&cfg),
        vec!["doctor-check.myapp.com".to_owned()]
    );
    assert_eq!(
        acme_online_probe_domains(&cfg),
        vec!["myapp.com".to_owned()],
        "the challenge record stays at the base domain"
    );

    // Other bases and plain names stay separate; a bare `*.` is skipped.
    let cfg = acme_doctor_cfg(&["*.a.com", "b.com", "*.", "*.sub.a.com"], "o@a.com");
    assert_eq!(
        acme_online_reachability_hosts(&cfg),
        vec![
            "doctor-check.a.com".to_owned(),
            "b.com".to_owned(),
            "doctor-check.sub.a.com".to_owned(),
        ]
    );

    // An explicit apex is probed too; plain names are unchanged.
    let cfg = acme_doctor_cfg(&["myapp.com", "*.myapp.com", "*.myapp.com"], "o@myapp.com");
    assert_eq!(
        acme_online_reachability_hosts(&cfg),
        vec!["myapp.com".to_owned(), "doctor-check.myapp.com".to_owned()]
    );
}

// Doctor mirrors `AcmeConfig::validate()`, which rejects empty `domains` at boot.
#[test]
fn acme_config_fail_when_domains_empty() {
    let r = check_acme_config_impl(&acme_doctor_cfg(&[], "ops@example.com"))
        .expect("empty domains must be a FAIL, not Pass");
    assert!(matches!(r.status, CheckStatus::Fail));
    assert_eq!(r.name, "acme_config");
}

#[test]
fn acme_config_fail_when_contact_email_blank() {
    let r = check_acme_config_impl(&acme_doctor_cfg(&["app.example.com"], "   "))
        .expect("blank contact_email must be a FAIL");
    assert!(matches!(r.status, CheckStatus::Fail));
}

#[test]
fn acme_config_fail_when_wildcard_domain_has_no_dns_provider() {
    let r = check_acme_config_impl(&acme_doctor_cfg(&["*.example.com"], "ops@example.com"))
        .expect("a wildcard with no DNS-01 provider must be a FAIL");
    assert!(matches!(r.status, CheckStatus::Fail));
    // Names the section that fixes it, mirroring AcmeConfig::validate().
    let detail = r.detail.as_deref().unwrap_or_default();
    assert!(detail.contains("[server.tls.acme.dns]"), "got: {detail}");
    assert!(detail.contains("DNS-01"), "got: {detail}");

    // With the section present the config is accepted: DNS-01 makes a wildcard issuable.
    let mut cfg = acme_doctor_cfg(&["*.example.com"], "ops@example.com");
    cfg.dns = Some(acme_dns_cfg(
        autumn_web::config::AcmeDnsProvider::Cloudflare,
    ));
    assert!(
        check_acme_config_impl(&cfg).is_none(),
        "a wildcard WITH a DNS-01 provider is a valid config"
    );
}

#[test]
fn acme_config_ok_when_valid() {
    assert!(
        check_acme_config_impl(&acme_doctor_cfg(&["app.example.com"], "ops@example.com")).is_none(),
        "a valid ACME config must not raise an acme_config failure"
    );
}

// `domains = [""]` passes the empty-list check, but the runtime would order a cert for an
// empty identifier. `AcmeConfig::validate()` rejects blank entries, and so does doctor.
#[test]
fn acme_config_fail_when_domain_entry_blank() {
    let r = check_acme_config_impl(&acme_doctor_cfg(&[""], "ops@example.com"))
        .expect("a blank domain entry must be a FAIL");
    assert!(matches!(r.status, CheckStatus::Fail));
    assert_eq!(r.name, "acme_config");
    assert!(
        r.detail.as_deref().unwrap_or_default().contains("blank"),
        "detail must mention blank entries: {:?}",
        r.detail
    );

    // Whitespace-only is rejected the same way.
    let r = check_acme_config_impl(&acme_doctor_cfg(&["   "], "ops@example.com"))
        .expect("a whitespace-only domain entry must be a FAIL");
    assert!(matches!(r.status, CheckStatus::Fail));
}

// Port 0 binds an ephemeral port the HTTP-01 validator (always port 80) never reaches, so
// every issuance fails while the process stays up. `AcmeConfig::validate()` rejects it too.
#[test]
fn acme_config_fail_when_http_challenge_port_zero() {
    let mut cfg = acme_doctor_cfg(&["app.example.com"], "ops@example.com");
    cfg.http_challenge_port = 0;
    let r = check_acme_config_impl(&cfg).expect("http_challenge_port = 0 must be a FAIL");
    assert!(matches!(r.status, CheckStatus::Fail));
    assert_eq!(r.name, "acme_config");
    assert!(
        r.detail
            .as_deref()
            .unwrap_or_default()
            .contains("http_challenge_port"),
        "detail must mention http_challenge_port: {:?}",
        r.detail
    );
}

/// Grade a `[server.tls.acme]` body written as TOML text (#2413).
fn grade_acme_toml(toml_text: &str) -> CheckResult {
    let raw: toml::Table = toml::from_str(toml_text).unwrap();
    let acme = resolve_acme_doctor_config(Some(&raw)).expect("[server.tls.acme] present");
    check_acme_config_impl(&acme).expect("config must FAIL")
}

// A non-string `cache_dir` fails rather than defaulting (#2413).
#[test]
fn acme_config_fail_when_cache_dir_not_a_string() {
    for bad in ["42", "true", "[\"config/acme\"]", "{ x = 1 }"] {
        let r = grade_acme_toml(&format!(
            "[server.tls.acme]\ndomains = [\"a.example.com\"]\n\
                 contact_email = \"ops@example.com\"\ncache_dir = {bad}\n"
        ));
        assert!(matches!(r.status, CheckStatus::Fail), "{bad}");
        let detail = r.detail.as_deref().unwrap_or_default();
        assert!(
            detail.contains("cache_dir") && detail.contains(bad),
            "detail must name cache_dir and {bad}: {detail}"
        );
    }
}

#[test]
fn acme_cache_dir_string_and_absent_still_resolve() {
    let raw: toml::Table =
        toml::from_str("[server.tls.acme]\ncache_dir = \"/var/acme\"\n").unwrap();
    let acme = resolve_acme_doctor_config(Some(&raw)).unwrap();
    assert!(acme.cache_dir_error.is_none());
    assert_eq!(acme.cache_dir, std::path::PathBuf::from("/var/acme"));
    let raw: toml::Table = toml::from_str("[server.tls.acme]\n").unwrap();
    let acme = resolve_acme_doctor_config(Some(&raw)).unwrap();
    assert!(acme.cache_dir_error.is_none());
    assert_eq!(acme.cache_dir, std::path::PathBuf::from("config/acme"));
}

// A non-table `acme` key must not skip the ACME checks (#2413).
#[test]
fn acme_config_fail_when_acme_section_not_a_table() {
    for bad in ["\"yes\"", "true", "7", "[1]"] {
        let r = grade_acme_toml(&format!("[server.tls]\nacme = {bad}\n"));
        assert!(matches!(r.status, CheckStatus::Fail), "{bad}");
        let detail = r.detail.as_deref().unwrap_or_default();
        assert!(
            detail.contains("[server.tls.acme]")
                && detail.contains("table")
                && detail.contains(bad),
            "detail must say acme must be a table and show {bad}: {detail}"
        );
    }
}

// A wrong type is named as such, not as a downstream symptom (#2413).
#[test]
fn acme_config_names_type_error_for_contact_email_and_domains() {
    let r =
        grade_acme_toml("[server.tls.acme]\ndomains = [\"a.example.com\"]\ncontact_email = 42\n");
    let detail = r.detail.as_deref().unwrap_or_default();
    assert!(
        detail.contains("contact_email") && detail.contains("42") && detail.contains("string"),
        "{detail}"
    );
    let r = grade_acme_toml(
        "[server.tls.acme]\ndomains = \"a.example.com\"\ncontact_email = \"o@example.com\"\n",
    );
    let detail = r.detail.as_deref().unwrap_or_default();
    assert!(
        detail.contains("a.example.com") && detail.contains("list"),
        "{detail}"
    );
    assert!(!detail.contains("at least one domain"), "{detail}");
}

// #2413: doctor and the runtime must agree on every bad ACME value shape.
#[test]
fn acme_doctor_agrees_with_runtime_deserialize() {
    let bad_values = ["42", "true", "[\"x\"]", "{ x = 1 }"];
    let mut cases = vec![
        "[server.tls]\nacme = \"yes\"".to_owned(),
        "[server.tls]\nacme = 7".to_owned(),
        "[server.tls.acme]\ndomains = [\"a.example.com\"]\ncontact_email = \"o@example.com\""
            .to_owned(),
    ];
    for bad in bad_values {
        for key in ["cache_dir", "contact_email", "domains"] {
            let email = if key == "contact_email" {
                bad
            } else {
                "\"o@example.com\""
            };
            let domains = if key == "domains" {
                bad
            } else {
                "[\"a.example.com\"]"
            };
            let dir = if key == "cache_dir" {
                bad
            } else {
                "\"/var/acme\""
            };
            cases.push(format!(
                "[server.tls.acme]\ndomains = {domains}\ncontact_email = {email}\ncache_dir = {dir}"
            ));
        }
    }
    for text in cases {
        let raw: toml::Table = toml::from_str(&text).unwrap();
        let doctor_fails = resolve_acme_doctor_config(Some(&raw))
            .and_then(|acme| check_acme_config_impl(&acme))
            .is_some();
        let runtime_ok = raw
            .get("server")
            .and_then(|server| server.get("tls"))
            .cloned()
            .is_some_and(|tls| {
                tls.try_into::<autumn_web::config::TlsConfig>()
                    .is_ok_and(|tls| tls.acme.as_ref().is_none_or(|a| a.validate().is_ok()))
            });
        assert_eq!(doctor_fails, !runtime_ok, "disagreement on:\n{text}");
    }
}

// The runtime deserializes `http_challenge_port` as a `u16`, so an out-of-range or
// non-integer value stops boot. Doctor fails it rather than defaulting to 80.
#[test]
fn acme_config_fail_when_http_challenge_port_malformed() {
    let raw: toml::Table = toml::from_str(
        "\
[server.tls.acme]
domains = [\"app.example.com\"]
contact_email = \"ops@example.com\"
http_challenge_port = 70000
",
    )
    .unwrap();
    let acme = resolve_acme_doctor_config(Some(&raw)).expect("[server.tls.acme] present");
    assert!(
        acme.port_error.is_some(),
        "an out-of-range http_challenge_port must be recorded, not defaulted to 80"
    );
    let r = check_acme_config_impl(&acme)
        .expect("an out-of-range http_challenge_port must be a FAIL, not silently 80");
    assert!(matches!(r.status, CheckStatus::Fail));
    assert_eq!(r.name, "acme_config");
    let detail = r.detail.as_deref().unwrap_or_default();
    assert!(
        detail.contains("http_challenge_port") && detail.contains("70000"),
        "detail must name the bad port value: {detail}"
    );

    // A non-integer (quoted string) is rejected the same way.
    let raw: toml::Table = toml::from_str(
        "\
[server.tls.acme]
domains = [\"app.example.com\"]
contact_email = \"ops@example.com\"
http_challenge_port = \"80\"
",
    )
    .unwrap();
    let acme = resolve_acme_doctor_config(Some(&raw)).expect("[server.tls.acme] present");
    assert!(
        acme.port_error.is_some(),
        "a quoted-string http_challenge_port must be recorded, not defaulted to 80"
    );
    let r =
        check_acme_config_impl(&acme).expect("a non-integer http_challenge_port must be a FAIL");
    assert!(matches!(r.status, CheckStatus::Fail));
    assert_eq!(r.name, "acme_config");
}

#[test]
fn acme_config_ok_when_http_challenge_port_valid() {
    let raw: toml::Table = toml::from_str(
        "\
[server.tls.acme]
domains = [\"app.example.com\"]
contact_email = \"ops@example.com\"
http_challenge_port = 8080
",
    )
    .unwrap();
    let acme = resolve_acme_doctor_config(Some(&raw)).expect("[server.tls.acme] present");
    assert!(acme.port_error.is_none());
    assert_eq!(acme.http_challenge_port, 8080);
    assert!(
        check_acme_config_impl(&acme).is_none(),
        "a valid http_challenge_port must not raise an acme_config FAIL"
    );
}

// A `renew_before_days` at or above the cert lifetime (~90 days for a public CA) keeps a
// fresh cert always due, so renewal re-orders every tick and burns CA rate limits.
// `AcmeConfig::validate()` rejects it, and so does doctor.
#[test]
fn acme_config_fail_when_renew_before_days_at_or_above_cert_lifetime() {
    let raw: toml::Table = toml::from_str(
        "\
[server.tls.acme]
domains = [\"app.example.com\"]
contact_email = \"ops@example.com\"
renew_before_days = 100
",
    )
    .unwrap();
    let acme = resolve_acme_doctor_config(Some(&raw)).expect("[server.tls.acme] present");
    assert_eq!(acme.renew_before_days, 100);
    let r = check_acme_config_impl(&acme).expect("renew_before_days >= 90 must be a FAIL");
    assert!(matches!(r.status, CheckStatus::Fail));
    assert_eq!(r.name, "acme_config");
    let detail = r.detail.as_deref().unwrap_or_default();
    assert!(
        detail.contains("renew_before_days") && detail.contains("100"),
        "detail must name the bad renew_before_days value: {detail}"
    );

    let raw: toml::Table = toml::from_str(
        "\
[server.tls.acme]
domains = [\"app.example.com\"]
contact_email = \"ops@example.com\"
renew_before_days = 30
",
    )
    .unwrap();
    let acme = resolve_acme_doctor_config(Some(&raw)).expect("[server.tls.acme] present");
    assert_eq!(acme.renew_before_days, 30);
    assert!(
        check_acme_config_impl(&acme).is_none(),
        "a valid renew_before_days must not raise an acme_config FAIL"
    );
}

// The runtime deserializes `renew_before_days` as a `u32`, so a quoted string, float, bool,
// negative or out-of-range value stops boot (#1874). Doctor fails it rather than defaulting
// to 30.
#[test]
fn acme_config_fail_when_renew_before_days_malformed() {
    for (bad_line, needle) in [
        // The quoting is the fault, so the detail must echo it: a bare `30` would also
        // appear in a `>= 90` message.
        ("renew_before_days = \"30\"", "\"30\""),
        ("renew_before_days = 30.5", "30.5"),
        ("renew_before_days = true", "true"),
        ("renew_before_days = -1", "-1"),
        ("renew_before_days = 4294967296", "4294967296"),
    ] {
        let raw: toml::Table = toml::from_str(&format!(
            "\
[server.tls.acme]
domains = [\"app.example.com\"]
contact_email = \"ops@example.com\"
{bad_line}
"
        ))
        .unwrap();
        let acme = resolve_acme_doctor_config(Some(&raw)).expect("[server.tls.acme] present");
        assert!(
            acme.renew_before_days_error.is_some(),
            "`{bad_line}` must be recorded, not silently defaulted to 30"
        );
        let r = check_acme_config_impl(&acme)
            .unwrap_or_else(|| panic!("`{bad_line}` must be an acme_config FAIL"));
        assert!(matches!(r.status, CheckStatus::Fail));
        assert_eq!(r.name, "acme_config");
        let detail = r.detail.as_deref().unwrap_or_default();
        assert!(
            detail.contains("renew_before_days") && detail.contains(needle),
            "detail must name the bad renew_before_days value: {detail}"
        );
        // The deserialize tier, not the `>= 90` renewal-window rule: the
        // runtime never gets far enough to compare this against 90.
        assert!(
            detail.contains("is not a valid renewal window"),
            "`{bad_line}` must FAIL as a malformed value, not as a >= 90 \
                 renewal window: {detail}"
        );
    }
}

#[test]
fn acme_config_ok_when_renew_before_days_valid_or_absent() {
    let raw: toml::Table = toml::from_str(
        "\
[server.tls.acme]
domains = [\"app.example.com\"]
contact_email = \"ops@example.com\"
renew_before_days = 45
",
    )
    .unwrap();
    let acme = resolve_acme_doctor_config(Some(&raw)).expect("[server.tls.acme] present");
    assert!(acme.renew_before_days_error.is_none());
    assert_eq!(acme.renew_before_days, 45);
    assert!(check_acme_config_impl(&acme).is_none());

    let raw: toml::Table = toml::from_str(
        "\
[server.tls.acme]
domains = [\"app.example.com\"]
contact_email = \"ops@example.com\"
",
    )
    .unwrap();
    let acme = resolve_acme_doctor_config(Some(&raw)).expect("[server.tls.acme] present");
    assert!(acme.renew_before_days_error.is_none());
    assert_eq!(
        acme.renew_before_days, 30,
        "absent key uses the runtime default"
    );
    assert!(check_acme_config_impl(&acme).is_none());
}

// `AcmeConfig::validate()` rejects a whitespace-padded domain (#1874), so doctor fails it too.
#[test]
fn acme_config_fail_when_domain_entry_whitespace_padded() {
    let raw: toml::Table = toml::from_str(
        "\
[server.tls.acme]
domains = [\" app.example.com \"]
contact_email = \"ops@example.com\"
",
    )
    .unwrap();
    let acme = resolve_acme_doctor_config(Some(&raw)).expect("[server.tls.acme] present");
    let r = check_acme_config_impl(&acme)
        .expect("a whitespace-padded domain must be an acme_config FAIL");
    assert!(matches!(r.status, CheckStatus::Fail));
    assert_eq!(r.name, "acme_config");
    let detail = r.detail.as_deref().unwrap_or_default();
    assert!(
        detail.contains("whitespace") && detail.contains("` app.example.com `"),
        "detail must name the problem and echo the RAW padded entry (not just \
             the trimmed spelling it suggests): {detail}"
    );

    // Leading-only, trailing-only and tab/newline padding are rejected too.
    for line in [
        "domains = [\" app.example.com\"]",
        "domains = [\"app.example.com \"]",
        "domains = [\"\\tapp.example.com\\n\"]",
    ] {
        let raw: toml::Table = toml::from_str(&format!(
            "\
[server.tls.acme]
{line}
contact_email = \"ops@example.com\"
"
        ))
        .unwrap();
        let acme = resolve_acme_doctor_config(Some(&raw)).expect("[server.tls.acme] present");
        let r = check_acme_config_impl(&acme)
            .unwrap_or_else(|| panic!("`{line}` must be an acme_config FAIL"));
        assert!(
            r.detail
                .as_deref()
                .unwrap_or_default()
                .contains("whitespace"),
            "`{line}` must FAIL on whitespace: {:?}",
            r.detail
        );
    }

    // A padded entry is caught behind a well-formed one, and the FAIL names
    // the right index.
    let raw: toml::Table = toml::from_str(
        "\
[server.tls.acme]
domains = [\"app.example.com\", \" www.example.com\"]
contact_email = \"ops@example.com\"
",
    )
    .unwrap();
    let acme = resolve_acme_doctor_config(Some(&raw)).expect("[server.tls.acme] present");
    let r = check_acme_config_impl(&acme).expect("a padded entry at index 1 must FAIL");
    assert!(
        r.detail.as_deref().unwrap_or_default().contains("index 1"),
        "detail must name the offending index: {:?}",
        r.detail
    );

    // And, as in the runtime, the padded rule does not shadow the blank or
    // wildcard rules.
    for (line, needle) in [
        ("domains = [\"   \"]", "blank entries"),
        ("domains = [\" *.example.com \"]", "wildcard"),
    ] {
        let raw: toml::Table = toml::from_str(&format!(
            "\
[server.tls.acme]
{line}
contact_email = \"ops@example.com\"
"
        ))
        .unwrap();
        let acme = resolve_acme_doctor_config(Some(&raw)).expect("[server.tls.acme] present");
        let r = check_acme_config_impl(&acme).expect("must FAIL");
        let detail = r.detail.as_deref().unwrap_or_default();
        assert!(
            detail.contains(needle),
            "`{line}` should report `{needle}`, got: {detail}"
        );
    }
}

// The doctor grader is a hand-copy of `AcmeConfig::validate()` and has drifted from it
// before (#1608, #1874), so this pins the two against each other. It compares verdicts only:
// doctor splits the runtime's closing advice into a `hint`. `ca_root_path` is left out
// because doctor grades it in `check_acme_ca_root_impl`.
#[test]
fn acme_config_grader_agrees_with_runtime_validate() {
    let cases: &[(&[&str], &str, u16, u32)] = &[
        (&["app.example.com"], "ops@example.com", 80, 30),
        (
            &["app.example.com", "www.example.com"],
            "ops@example.com",
            8080,
            89,
        ),
        // Padded (#1874), wildcard and blank entries.
        (&[" app.example.com "], "ops@example.com", 80, 30),
        (&["app.example.com\t"], "ops@example.com", 80, 30),
        (&["\u{a0}app.example.com"], "ops@example.com", 80, 30),
        (&[" *.example.com "], "ops@example.com", 80, 30),
        (&["   "], "ops@example.com", 80, 30),
        (
            &["app.example.com", " www.example.com"],
            "ops@example.com",
            80,
            30,
        ),
        (&[], "ops@example.com", 80, 30),
        (&["app.example.com"], "  ", 80, 30),
        (&["app.example.com"], "ops@example.com", 0, 30),
        (&["app.example.com"], "ops@example.com", 80, 0),
        (&["app.example.com"], "ops@example.com", 80, 90),
        (&["app.example.com"], "ops@example.com", 80, 100),
        // Whitespace inside a name is checked by neither side; this row records that they
        // agree, not that it is allowed.
        (&["app .example.com"], "ops@example.com", 80, 30),
    ];

    // Each case runs with and without a `[server.tls.acme.dns]` section, which decides
    // whether a wildcard entry is valid (#1620).
    for (domains, contact_email, http_challenge_port, renew_before_days) in cases {
        for dns in [
            None,
            Some(acme_dns_cfg(
                autumn_web::config::AcmeDnsProvider::Cloudflare,
            )),
            // A DNS section the runtime rejects: `exec` with no command.
            Some(
                toml::from_str::<autumn_web::config::AcmeDnsConfig>("provider = \"exec\"\n")
                    .expect("parses; validate() is what rejects it"),
            ),
        ] {
            let mut doctor_cfg = acme_doctor_cfg(domains, contact_email);
            doctor_cfg.http_challenge_port = *http_challenge_port;
            doctor_cfg.renew_before_days = *renew_before_days;
            doctor_cfg.dns = dns.clone();

            let runtime_cfg = autumn_web::config::AcmeConfig {
                domains: domains.iter().map(|d| (*d).to_owned()).collect(),
                contact_email: (*contact_email).to_owned(),
                directory: autumn_web::config::AcmeDirectory::Staging,
                cache_dir: std::path::PathBuf::from("config/acme"),
                http_challenge_port: *http_challenge_port,
                renew_before_days: *renew_before_days,
                ca_root_path: None,
                dns: dns.clone(),
                // Tenant custom domains are graded by the `custom_domains` check, not
                // `acme_config`.
                custom_domains: None,
            };

            assert_eq!(
                check_acme_config_impl(&doctor_cfg).is_some(),
                runtime_cfg.validate().is_err(),
                "doctor and AcmeConfig::validate disagree on domains={domains:?} \
                     contact_email={contact_email:?} port={http_challenge_port} \
                     renew_before_days={renew_before_days} dns={:?} (runtime said {:?})",
                dns.as_ref().map(|d| d.provider),
                runtime_cfg.validate()
            );
        }
    }
}

// A wildcard is valid exactly when a DNS-01 provider is configured, and a malformed one
// never is (#1620).
#[test]
fn wildcard_domain_parity_depends_on_the_dns_section() {
    let wildcard_cases: &[&[&str]] = &[
        &["*.myapp.com"],
        &["myapp.com", "*.myapp.com"],
        &["*"],
        &["*."],
        &["*myapp.com"],
        &["app.*.myapp.com"],
        &["*.*.myapp.com"],
    ];
    for domains in wildcard_cases {
        for dns in [
            None,
            Some(acme_dns_cfg(
                autumn_web::config::AcmeDnsProvider::Cloudflare,
            )),
        ] {
            let mut doctor_cfg = acme_doctor_cfg(domains, "ops@myapp.com");
            doctor_cfg.dns = dns.clone();
            let runtime_cfg = autumn_web::config::AcmeConfig {
                domains: domains.iter().map(|d| (*d).to_owned()).collect(),
                contact_email: "ops@myapp.com".to_owned(),
                directory: autumn_web::config::AcmeDirectory::Staging,
                cache_dir: std::path::PathBuf::from("config/acme"),
                http_challenge_port: 80,
                renew_before_days: 30,
                ca_root_path: None,
                dns: dns.clone(),
                // Tenant custom domains are graded by the `custom_domains` check, not
                // `acme_config`.
                custom_domains: None,
            };
            assert_eq!(
                check_acme_config_impl(&doctor_cfg).is_some(),
                runtime_cfg.validate().is_err(),
                "doctor and AcmeConfig::validate disagree on domains={domains:?} with \
                     dns={} (runtime said {:?})",
                dns.is_some(),
                runtime_cfg.validate()
            );
        }
    }
}

// A non-string entry in `domains` fails the runtime's `Vec<String>` deserialization, so
// doctor fails it rather than dropping it and passing the valid names.
#[test]
fn acme_config_fail_when_domain_entry_not_a_string() {
    let raw: toml::Table = toml::from_str(
        "\
[server.tls.acme]
domains = [\"app.example.com\", 123]
contact_email = \"ops@example.com\"
",
    )
    .unwrap();
    let acme = resolve_acme_doctor_config(Some(&raw)).expect("[server.tls.acme] present");
    assert!(
        acme.domains_error.is_some(),
        "a non-string domain entry must be recorded, not silently dropped"
    );
    let r = check_acme_config_impl(&acme)
        .expect("a non-string domain entry must be a FAIL, not silently dropped");
    assert!(matches!(r.status, CheckStatus::Fail));
    assert_eq!(r.name, "acme_config");
    let detail = r.detail.as_deref().unwrap_or_default();
    assert!(
        detail.contains("domains") && detail.contains("123"),
        "detail must name the non-string domains entry: {detail}"
    );
}

// The runtime fails to boot on a `directory` that does not deserialize as `AcmeDirectory`,
// so doctor fails it rather than defaulting to staging and inspecting the wrong cache.
#[test]
fn acme_config_fail_when_directory_invalid() {
    let raw: toml::Table = toml::from_str(
        "\
[server.tls.acme]
domains = [\"app.example.com\"]
contact_email = \"ops@example.com\"
directory = \"prod\"
",
    )
    .unwrap();
    let acme = resolve_acme_doctor_config(Some(&raw)).expect("[server.tls.acme] present");
    assert!(
        acme.directory_error.is_some(),
        "a malformed `directory` must be recorded as an error, not defaulted"
    );
    let r = check_acme_config_impl(&acme)
        .expect("an invalid `directory` must be a FAIL, not silently staging");
    assert!(matches!(r.status, CheckStatus::Fail));
    assert_eq!(r.name, "acme_config");
    let detail = r.detail.as_deref().unwrap_or_default();
    assert!(
        detail.contains("prod"),
        "detail must name the bad value: {detail}"
    );
    assert!(
        detail.contains("directory"),
        "detail must mention `directory`: {detail}"
    );
}

#[test]
fn acme_config_ok_for_valid_directories() {
    let cases = [
        ("directory = \"staging\"", "staging"),
        ("directory = \"production\"", "production"),
        (
            "directory = { custom = { url = \"https://acme.example.com/directory\" } }",
            "custom-",
        ),
    ];
    for (line, label_prefix) in cases {
        let raw: toml::Table = toml::from_str(&format!(
            "\
[server.tls.acme]
domains = [\"app.example.com\"]
contact_email = \"ops@example.com\"
{line}
"
        ))
        .unwrap();
        let acme = resolve_acme_doctor_config(Some(&raw)).expect("[server.tls.acme] present");
        assert!(
            acme.directory_error.is_none(),
            "valid directory `{line}` must not be an error"
        );
        assert!(
            acme.directory_label.starts_with(label_prefix),
            "directory label for `{line}` should start with `{label_prefix}`, got `{}`",
            acme.directory_label
        );
        assert!(
            check_acme_config_impl(&acme).is_none(),
            "valid directory `{line}` must not raise an acme_config FAIL"
        );
    }

    // Absent `directory` → runtime default (staging), no error.
    let raw: toml::Table = toml::from_str(
        "\
[server.tls.acme]
domains = [\"app.example.com\"]
contact_email = \"ops@example.com\"
",
    )
    .unwrap();
    let acme = resolve_acme_doctor_config(Some(&raw)).expect("[server.tls.acme] present");
    assert!(acme.directory_error.is_none());
    assert_eq!(acme.directory_label, "staging");
}

// An ACME-only deployment has an enclosing `[server.tls]` with empty cert/key paths, which
// check_tls_impl would grade as "must set both". TlsConfig::validate() accepts ACME-only, so
// the static check is skipped.
#[test]
fn acme_only_config_skips_static_tls_check() {
    assert!(
        !should_run_static_tls_check(true, false),
        "ACME-only deployment must skip the static [server.tls] cert/key check"
    );

    // Static TLS (cert/key present) is still checked, even alongside acme.
    assert!(should_run_static_tls_check(true, true));
    assert!(should_run_static_tls_check(false, true));

    // Neither: run the static check so an incomplete config gets the "must set both" Fail.
    assert!(should_run_static_tls_check(false, false));
}

// Doctor mirrors `TlsConfig::validate`: static TLS and ACME are mutually exclusive, and the
// static cert/key must be set as a pair.
#[test]
fn tls_mode_fails_static_and_acme_together() {
    // Fails even though the static pair alone would pass.
    let r = check_tls_mode_impl(true, true, true).expect("both modes must Fail");
    assert!(matches!(r.status, CheckStatus::Fail));
    assert_eq!(r.name, "tls_mode");
    assert!(r.detail.as_deref().unwrap().contains("[server.tls.acme]"));

    // Any single static path counts as static-configured, so it plus acme is mixed mode.
    assert!(check_tls_mode_impl(true, false, true).is_some());
    assert!(check_tls_mode_impl(false, true, true).is_some());
}

#[test]
fn tls_mode_fails_half_static_pair_without_acme() {
    for (has_cert, has_key) in [(true, false), (false, true)] {
        let r = check_tls_mode_impl(has_cert, has_key, false)
            .unwrap_or_else(|| panic!("half pair ({has_cert},{has_key}) must Fail"));
        assert!(matches!(r.status, CheckStatus::Fail));
        assert!(
            r.detail
                .as_deref()
                .unwrap()
                .contains("must be set together")
        );
    }
}

#[test]
fn tls_mode_passes_valid_single_mode_configs() {
    // ACME-only is graded by the dedicated acme checks.
    assert!(
        check_tls_mode_impl(false, false, true).is_none(),
        "ACME-only is a valid single mode"
    );
    assert!(
        check_tls_mode_impl(true, true, false).is_none(),
        "static-only with both paths is a valid single mode"
    );
    // Neither configured: TLS is optional.
    assert!(check_tls_mode_impl(false, false, false).is_none());
}

// The runtime keys `TlsConfig::validate` on `cert_path.is_some()`, so `cert_path = ""` next
// to `[server.tls.acme]` is mixed mode it rejects at boot. Doctor keys on presence too.
#[test]
fn empty_static_path_with_acme_is_mixed_mode_not_acme_only() {
    let raw: toml::Table = toml::from_str(
        "\
[server.tls]
cert_path = \"\"

[server.tls.acme]
domains = [\"app.example.com\"]
contact_email = \"ops@example.com\"
",
    )
    .unwrap();
    let tls = raw
        .get("server")
        .and_then(toml::Value::as_table)
        .and_then(|s| s.get("tls"))
        .and_then(toml::Value::as_table);

    let (has_static_cert, has_static_key) = static_tls_presence_from(tls, false, false);
    assert!(
        has_static_cert,
        "a present-but-empty `cert_path` must count as static-mode present"
    );
    assert!(!has_static_key, "no `key_path` key is set");

    let acme = resolve_acme_doctor_config(Some(&raw)).expect("[server.tls.acme] present");
    let r = check_tls_mode_impl(has_static_cert, has_static_key, true)
        .expect("mixed static+ACME (present-but-empty cert_path) must FAIL");
    assert!(matches!(r.status, CheckStatus::Fail));
    assert_eq!(r.name, "tls_mode");
    assert!(
        r.detail
            .as_deref()
            .unwrap_or_default()
            .contains("[server.tls.acme]"),
        "the FAIL must name the mutually-exclusive [server.tls.acme]"
    );
    // The acme section itself resolves, with its configured domain.
    assert_eq!(acme.domains, ["app.example.com"]);
}

#[test]
fn acme_only_without_static_keys_is_valid() {
    let raw: toml::Table = toml::from_str(
        "\
[server.tls.acme]
domains = [\"app.example.com\"]
contact_email = \"ops@example.com\"
",
    )
    .unwrap();
    let tls = raw
        .get("server")
        .and_then(toml::Value::as_table)
        .and_then(|s| s.get("tls"))
        .and_then(toml::Value::as_table);

    let (has_static_cert, has_static_key) = static_tls_presence_from(tls, false, false);
    assert!(
        !has_static_cert && !has_static_key,
        "ACME-only config must report NO static cert/key keys present"
    );
    assert!(
        check_tls_mode_impl(has_static_cert, has_static_key, true).is_none(),
        "ACME-only (no static keys) is a valid single mode — no mixed-mode FAIL"
    );
}

// The static cert/key env overrides are read through the profile-aware dotenv overlay, as in
// `resolve_tls_paths()`: a cert/key from `.env`/`.env.<profile>` next to `[server.tls.acme]`
// is mixed mode the runtime rejects. A `MockEnv` stands in for the overlay.
#[test]
fn tls_mode_fails_when_dotenv_overlay_supplies_cert_key_with_acme() {
    use autumn_web::config::MockEnv;

    // Overlay-only cert/key, one an empty clearing override: both count as present, as the
    // runtime's `env.var(..).ok()` does.
    let env = MockEnv::new()
        .with("AUTUMN_SERVER__TLS__CERT_PATH", "/dotenv/cert.pem")
        .with("AUTUMN_SERVER__TLS__KEY_PATH", "");
    let (cert_env, key_env) = static_tls_env_presence_in(&env);
    assert!(
        cert_env,
        "a dotenv-supplied CERT_PATH must be seen as present"
    );
    assert!(
        key_env,
        "a present-but-empty dotenv KEY_PATH override is still present"
    );

    let (has_static_cert, has_static_key) = static_tls_presence_from(None, cert_env, key_env);
    assert!(has_static_cert && has_static_key);
    let r = check_tls_mode_impl(has_static_cert, has_static_key, true)
        .expect("dotenv-supplied static cert/key + [server.tls.acme] must FAIL as mixed mode");
    assert!(matches!(r.status, CheckStatus::Fail));
    assert_eq!(r.name, "tls_mode");
    assert!(
        r.detail
            .as_deref()
            .unwrap_or_default()
            .contains("[server.tls.acme]"),
        "the FAIL must name the mutually-exclusive [server.tls.acme]"
    );

    let empty = MockEnv::new();
    let (c, k) = static_tls_env_presence_in(&empty);
    let (hc, hk) = static_tls_presence_from(None, c, k);
    assert!(
        check_tls_mode_impl(hc, hk, true).is_none(),
        "no dotenv-supplied cert/key + acme is a valid ACME-only mode"
    );
}

// An env override for `cert_path`, even an empty one, counts as static-mode present: the
// runtime applies an empty `AUTUMN_SERVER__TLS__CERT_PATH` as `Some("")`.
#[test]
fn static_presence_counts_empty_env_override() {
    // No [server.tls] table at all, but the cert env override is set.
    let (has_static_cert, has_static_key) = static_tls_presence_from(None, true, false);
    assert!(
        has_static_cert,
        "an env cert override must count as present"
    );
    assert!(!has_static_key);
}

// `[server.tls.acme]` set only by an active profile (`[profile.prod]`, `autumn-prod.toml`)
// must be detected (#1608), or the static TLS check fails a valid ACME deployment on its
// static-path-less `[server.tls]`. The raw top-level table misses it; the merged runtime
// table finds it.
#[test]
fn profile_only_acme_skips_static_tls_check() {
    // acme appears only under [profile.prod]; the base [server.tls] has no acme or cert/key.
    let raw: toml::Table = toml::from_str(
        "\
[server.tls]

[profile.prod.server.tls.acme]
domains = [\"app.example.com\"]
directory = \"production\"
",
    )
    .unwrap();

    assert!(
        resolve_acme_doctor_config(Some(&raw)).is_none(),
        "raw top-level table must miss profile-scoped [server.tls.acme]"
    );

    // Merge as get_merged_toml_table_runtime does: base top-level, then [profile.prod].
    let mut merged = toml::Table::new();
    deep_merge(&mut merged, &raw);
    let prof = raw
        .get("profile")
        .and_then(toml::Value::as_table)
        .and_then(|p| p.get("prod"))
        .and_then(toml::Value::as_table)
        .expect("[profile.prod] table");
    deep_merge(&mut merged, prof);

    let acme = resolve_acme_doctor_config(Some(&merged))
        .expect("merged/profile table must surface [server.tls.acme]");
    assert_eq!(acme.domains, ["app.example.com"]);
    assert_eq!(acme.directory_label, "production");

    assert!(
        !should_run_static_tls_check(resolve_acme_doctor_config(Some(&merged)).is_some(), false,),
        "profile-scoped ACME deployment must skip the static TLS check"
    );
}

// Issuance orders an authorization for every domain, so `--online` probes each one, not just
// the first.
#[test]
fn online_probes_every_configured_domain() {
    let mut config = acme_doctor_cfg(&["ok.example.com", "bad.example.com"], "ops@example.com");
    config.directory_label = "production".to_owned();

    let domains = acme_online_reachability_hosts(&config);
    assert_eq!(
        domains,
        vec!["ok.example.com".to_owned(), "bad.example.com".to_owned()],
        "every configured domain must be probed, not just the first"
    );

    // Each domain gets its own labeled port and DNS check, as run() enqueues them.
    let mut ports_checks = Vec::new();
    let mut dns_checks = Vec::new();
    for domain in &domains {
        ports_checks.push(check_acme_ports_for_challenge(
            domain,
            PortReachability::Open,
            PortReachability::Open,
            false,
        ));
        dns_checks.push(check_acme_dns_for_challenge(
            domain,
            &DnsPointsHere::Matches,
            false,
        ));
    }

    assert_eq!(ports_checks.len(), 2, "one acme_ports check per domain");
    assert_eq!(dns_checks.len(), 2, "one acme_dns check per domain");
    for domain in &domains {
        assert!(
            ports_checks
                .iter()
                .any(|c| c.detail.as_deref().is_some_and(|d| d.contains(domain))),
            "{domain} must be represented by a labeled acme_ports check"
        );
        assert!(
            dns_checks
                .iter()
                .any(|c| c.detail.as_deref().is_some_and(|d| d.contains(domain))),
            "{domain} must be represented by a labeled acme_dns check"
        );
    }
}

// The doctor's ACME directory label must match FsAcmeStore's namespacing so
// the stored-cert scan reads the SAME subdirectory the runtime loads.
#[test]
fn acme_directory_label_matches_store() {
    let label_of = |src: &str| {
        let table: toml::Table = toml::from_str(src).unwrap();
        acme_directory_label(&parse_acme_directory(&table).expect("valid directory"))
    };

    assert_eq!(label_of("directory = \"staging\""), "staging");
    assert_eq!(label_of("directory = \"production\""), "production");

    // Unset directory defaults to staging (the runtime default).
    assert_eq!(
        acme_directory_label(&parse_acme_directory(&toml::Table::new()).unwrap()),
        "staging"
    );

    // A custom directory hashes its URL, mirroring the store's `custom-<hash>`.
    let label = label_of("directory = { custom = { url = \"https://pebble.test/dir\" } }");
    assert!(label.starts_with("custom-"), "got {label}");
}

// Doctor inspects the cert id derived from the active `acme.domains` (what
// `build_acme_tls_listener` loads), not the newest `*.chain.pem`. A leftover cert for other
// domains is not the stored cert.
#[test]
fn acme_scan_inspects_configured_domain_cert() {
    let dir = tempfile::tempdir().unwrap();
    let label = "production";
    let cert_dir = dir.path().join(label);
    std::fs::create_dir_all(&cert_dir).unwrap();

    let configured = vec!["app.example.com".to_owned()];
    let old = vec!["old.example.com".to_owned()];
    let configured_id = acme_cert_id(&configured);
    let old_id = acme_cert_id(&old);
    assert_ne!(configured_id, old_id);

    let write_pair = |id: &str| {
        std::fs::write(cert_dir.join(format!("{id}.chain.pem")), b"chain").unwrap();
        std::fs::write(cert_dir.join(format!("{id}.key.pem")), b"key").unwrap();
    };

    write_pair(&old_id);
    assert!(
        configured_acme_cert_pair(dir.path(), label, &configured).is_none(),
        "a cert for different domains must not be reported as the stored cert"
    );

    // With both present, the lookup picks exactly the configured id.
    write_pair(&configured_id);
    let picked = configured_acme_cert_pair(dir.path(), label, &configured)
        .expect("configured-domains cert must be found");
    assert!(
        picked.0.to_string_lossy().contains(&configured_id),
        "must inspect the configured-domains cert, got {:?}",
        picked.0
    );
    assert!(
        !picked.0.to_string_lossy().contains(&old_id),
        "must NOT inspect the old different-domains cert, got {:?}",
        picked.0
    );
}

// A missing configured-domains cert (nothing, or a partial pair) is the benign first-run
// state "not stored yet".
#[test]
fn acme_scan_absent_configured_cert_is_not_stored() {
    let dir = tempfile::tempdir().unwrap();
    let label = "production";
    let cert_dir = dir.path().join(label);
    std::fs::create_dir_all(&cert_dir).unwrap();
    let domains = vec!["app.example.com".to_owned()];
    let id = acme_cert_id(&domains);

    // Nothing stored yet.
    assert!(configured_acme_cert_pair(dir.path(), label, &domains).is_none());

    // Only the chain, no key: FsAcmeStore treats a partial pair as absent.
    std::fs::write(cert_dir.join(format!("{id}.chain.pem")), b"chain").unwrap();
    assert!(configured_acme_cert_pair(dir.path(), label, &domains).is_none());

    assert_eq!(
        resolve_acme_stored_cert_data(dir.path(), label, &domains),
        TlsDoctorData::NotConfigured
    );
}

// A directory (or other non-regular node) at a cert path is a broken cache, not an absent
// one (#1864): the runtime fails to load it at boot, so it grades Invalid, not NotConfigured.
#[cfg(feature = "tls")]
#[test]
fn acme_scan_occupied_directory_is_invalid_not_not_configured() {
    let dir = tempfile::tempdir().unwrap();
    let label = "production";
    let cert_dir = dir.path().join(label);
    let domains = vec!["app.example.com".to_owned()];
    let id = acme_cert_id(&domains);

    // The chain path is a directory; the key path is an ordinary file.
    std::fs::create_dir_all(cert_dir.join(format!("{id}.chain.pem"))).unwrap();
    std::fs::write(cert_dir.join(format!("{id}.key.pem")), b"key").unwrap();

    assert!(
        configured_acme_cert_pair(dir.path(), label, &domains).is_some(),
        "an occupied path must be reported as present, not absent"
    );
    assert!(
        matches!(
            resolve_acme_stored_cert_data(dir.path(), label, &domains),
            TlsDoctorData::Invalid { .. }
        ),
        "an occupied-but-unreadable cert must FAIL --strict, not pass as NotConfigured"
    );
}

// Doctor's feature-less replica of the cert-id hashing must match the store's
// `CertId::from_domains` byte for byte. Gated on this crate's `tls` feature (on by default),
// which pulls in `autumn_web::acme`; the separate `acme` feature does not gate it (#1864).
#[cfg(feature = "tls")]
#[test]
fn doctor_cert_id_matches_store() {
    let cases: &[&[&str]] = &[
        &["app.example.com"],
        &["b.example.com", "a.example.com"],
        &["a.example.com", "b.example.com", "a.example.com"],
        &["one.example.com", "two.example.net", "three.example.org"],
    ];
    for case in cases {
        let domains: Vec<String> = case.iter().map(|s| (*s).to_owned()).collect();
        assert_eq!(
            acme_cert_id(&domains),
            autumn_web::acme::store::CertId::from_domains(&domains).as_str(),
            "doctor cert-id replica drifted from CertId::from_domains for {domains:?}"
        );
    }
}

// ── check_alert_destination_impl (issue #1610) ───────────────────────────

#[test]
fn alert_destination_warns_in_production_when_none() {
    let r = check_alert_destination_impl(
        true,
        "",
        false,
        "",
        true,
        true,
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert_eq!(r.name, "alert_destination");
    assert!(matches!(r.status, CheckStatus::Warn));
    assert!(r.hint.is_some());
}

#[test]
fn alert_destination_passes_in_production_with_native_transport_only() {
    // A native transport (PagerDuty routing key, Slack/Discord webhook) is a valid
    // destination: the runtime's `has_destination()` returns true for it. It is the only
    // destination configured here.
    let r = check_alert_destination_impl(
        true,  // alerts_enabled
        "",    // email
        false, // webhook_configured
        "",    // webhook_url
        true,  // mail_transport_usable
        true,  // is_production
        "noreply@example.com",
        true,  // transport_requires_from
        false, // custom_channel
        true,  // native_transport_configured
    );
    assert!(
        matches!(r.status, CheckStatus::Pass),
        "a native-transport-only config must pass the destination gate"
    );
    assert!(
        !r.detail
            .as_deref()
            .unwrap_or_default()
            .contains("no operator alert destination"),
        "must not warn about a missing destination when a native transport is configured"
    );
    // With the native flag off, the same config warns.
    let off = check_alert_destination_impl(
        true,
        "",
        false,
        "",
        true,
        true,
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(matches!(off.status, CheckStatus::Warn));
}

#[test]
fn native_alert_transport_configured_matches_runtime_predicate() {
    // Mirrors AlertConfig::has_destination: any native config non-empty after trim counts.
    assert!(!native_alert_transport_configured("", "", ""));
    assert!(!native_alert_transport_configured("  ", "\t", " "));
    assert!(native_alert_transport_configured("R0UT1NGKEY", "", ""));
    assert!(native_alert_transport_configured(
        "",
        "https://hooks.slack.com/services/x",
        ""
    ));
    assert!(native_alert_transport_configured(
        "",
        "",
        "https://discord.com/api/webhooks/x/slack"
    ));
}

#[test]
fn alert_destination_passes_in_production_with_email() {
    let r = check_alert_destination_impl(
        true,
        "ops@example.com",
        false,
        "",
        true,
        true,
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(matches!(r.status, CheckStatus::Pass));
}

#[test]
fn alert_destination_passes_in_production_with_webhook() {
    let r = check_alert_destination_impl(
        true,
        "",
        true,
        "",
        true,
        true,
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(matches!(r.status, CheckStatus::Pass));
}

#[test]
fn alert_destination_passes_in_dev_without_destination() {
    let r = check_alert_destination_impl(
        true,
        "",
        false,
        "",
        true,
        false,
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(matches!(r.status, CheckStatus::Pass));
}

// ── email destination requires a usable mail transport (issue #1610) ──────
// `alerts::install_from_config` skips `MailAlertChannel` when the mailer is disabled (the
// default outside dev), so doctor does not count an email against a disabled transport.

#[test]
fn alert_destination_email_only_with_disabled_transport_warns_in_prod() {
    // With no `[mail] transport`, a prod profile resolves to `disabled`, so the runtime
    // installs no email channel.
    let table: toml::Table = toml::from_str("[alerts]\nemail = \"ops@example.com\"\n").unwrap();
    let (email, webhook) = resolve_alert_destination_from_sources(no_env, Some(&table), "prod");
    assert!(email, "the [alerts] email itself resolves as present");
    assert!(!webhook);
    let transport = resolve_effective_mail_transport(None, None, "prod");
    assert_eq!(transport, "disabled");
    let usable = transport != "disabled";
    let r = check_alert_destination_impl(
        true,
        "ops@example.com",
        webhook,
        "",
        usable,
        true,
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(
        matches!(r.status, CheckStatus::Warn),
        "email with a disabled mail transport delivers nothing → must warn in prod"
    );
    assert!(
        r.detail
            .as_deref()
            .is_some_and(|d| d.contains("transport is disabled")),
        "the dedicated warning must name the disabled transport as the cause"
    );
}

#[test]
fn alert_destination_email_with_usable_transport_passes_in_prod() {
    let table: toml::Table = toml::from_str("[alerts]\nemail = \"ops@example.com\"\n").unwrap();
    let (email, webhook) = resolve_alert_destination_from_sources(no_env, Some(&table), "prod");
    assert!(email, "the [alerts] email resolves as present");
    let transport = resolve_effective_mail_transport(None, Some("smtp"), "prod");
    assert_eq!(transport, "smtp");
    // SMTP requires a `from`; one is set here.
    let requires_from = mail_transport_requires_from(&transport);
    let r = check_alert_destination_impl(
        true,
        "ops@example.com",
        webhook,
        "",
        transport != "disabled",
        true,
        "noreply@example.com",
        requires_from,
        false,
        false,
    );
    assert!(
        matches!(r.status, CheckStatus::Pass),
        "email with a usable (smtp) transport is a valid destination in prod"
    );
}

#[test]
fn mail_transport_requires_from_only_for_smtp() {
    // Only SMTP builds an RFC 5322 message (`lettre_message`), which errors
    // without a `from`. `log`/`file` render `from` only when present and
    // deliver without it; `disabled` delivers nothing at all.
    assert!(mail_transport_requires_from("smtp"));
    assert!(!mail_transport_requires_from("log"));
    assert!(!mail_transport_requires_from("file"));
    assert!(!mail_transport_requires_from("disabled"));
}

// ── email destination requires a mail `from` for SMTP (issue #1610) ───────
// `MailAlertChannel` sets no per-message `from`, so alert mail uses `[mail] from`. Under SMTP
// with none set, `lettre_message` fails with "mail from address is required". `log`/`file`
// deliver without a `from`.

#[test]
fn alert_destination_email_smtp_with_from_passes_in_prod() {
    let transport = resolve_effective_mail_transport(None, Some("smtp"), "prod");
    assert_eq!(transport, "smtp");
    let requires_from = mail_transport_requires_from(&transport);
    assert!(requires_from, "smtp must be flagged as requiring a from");
    let mail_from = "noreply@example.com";
    let r = check_alert_destination_impl(
        true,
        "ops@example.com",
        false,
        "",
        transport != "disabled",
        true,
        mail_from,
        requires_from,
        false,
        false,
    );
    assert!(
        matches!(r.status, CheckStatus::Pass),
        "email + smtp + [mail] from is a valid destination in prod"
    );
}

#[test]
fn alert_destination_email_smtp_without_from_warns_in_prod() {
    // The warning names the missing `from`, distinct from the disabled-transport and
    // no-destination warnings.
    let transport = resolve_effective_mail_transport(None, Some("smtp"), "prod");
    let requires_from = mail_transport_requires_from(&transport);
    let mail_from = "";
    let r = check_alert_destination_impl(
        true,
        "ops@example.com",
        false,
        "",
        transport != "disabled",
        true,
        mail_from,
        requires_from,
        false,
        false,
    );
    assert!(
        matches!(r.status, CheckStatus::Warn),
        "email on smtp with no [mail] from delivers nothing → must warn in prod"
    );
    assert!(
        r.detail
            .as_deref()
            .is_some_and(|d| d.contains("`[mail] from` is not set")),
        "the dedicated warning must name the missing [mail] from as the cause"
    );
}

#[test]
fn alert_destination_email_log_transport_without_from_still_passes() {
    let transport = resolve_effective_mail_transport(None, Some("log"), "prod");
    assert_eq!(transport, "log");
    let requires_from = mail_transport_requires_from(&transport);
    assert!(
        !requires_from,
        "log must NOT be flagged as requiring a from"
    );
    let mail_from = "";
    let r = check_alert_destination_impl(
        true,
        "ops@example.com",
        false,
        "",
        transport != "disabled",
        true,
        mail_from,
        requires_from,
        false,
        false,
    );
    assert!(
        matches!(r.status, CheckStatus::Pass),
        "email on a log transport delivers without a from → must not warn"
    );
}

// ── invalid `[mail] from` for SMTP (issue #1610 follow-up) ────────────────
// An unparsable `[mail] from` on SMTP aborts boot (`MailerBuilder::build` runs
// `parse_mailbox`) and leaves alert mail with no valid sender. Non-SMTP transports never
// parse `from`.

#[test]
fn alert_destination_email_smtp_with_invalid_from_warns_in_prod() {
    let transport = resolve_effective_mail_transport(None, Some("smtp"), "prod");
    let requires_from = mail_transport_requires_from(&transport);
    assert!(requires_from, "smtp must require a from");
    let r = check_alert_destination_impl(
        true,
        "ops@example.com",
        false,
        "",
        transport != "disabled",
        true,
        "not-a-mailbox",
        requires_from,
        false,
        false,
    );
    assert!(
        matches!(r.status, CheckStatus::Warn),
        "smtp with an unparsable [mail] from delivers nothing → must warn in prod"
    );
    let detail = r.detail.unwrap_or_default();
    assert!(
        detail.contains("`[mail] from`")
            && detail.contains("not a valid email address")
            && detail.contains("not-a-mailbox"),
        "the dedicated invalid-from warning must fire and name the value, got: {detail}"
    );
}

#[test]
fn alert_destination_email_smtp_with_display_name_from_passes_in_prod() {
    // The runtime's `parse_mailbox` accepts an RFC 5322 display-name `from`.
    let transport = resolve_effective_mail_transport(None, Some("smtp"), "prod");
    let requires_from = mail_transport_requires_from(&transport);
    let r = check_alert_destination_impl(
        true,
        "ops@example.com",
        false,
        "",
        transport != "disabled",
        true,
        "Ops <ops@example.com>",
        requires_from,
        false,
        false,
    );
    assert!(
        matches!(r.status, CheckStatus::Pass),
        "a valid display-name [mail] from is a working sender → must not warn"
    );
}

#[test]
fn alert_destination_email_smtp_with_invalid_from_is_lenient_in_dev() {
    let transport = resolve_effective_mail_transport(None, Some("smtp"), "prod");
    let requires_from = mail_transport_requires_from(&transport);
    let r = check_alert_destination_impl(
        true,
        "ops@example.com",
        false,
        "",
        transport != "disabled",
        false, // dev
        "not-a-mailbox",
        requires_from,
        false,
        false,
    );
    assert!(
        matches!(r.status, CheckStatus::Pass),
        "dev-mode leniency: an invalid [mail] from must not warn outside production"
    );
}

#[test]
fn alert_destination_email_log_transport_with_invalid_from_still_passes() {
    let transport = resolve_effective_mail_transport(None, Some("log"), "prod");
    assert_eq!(transport, "log");
    let requires_from = mail_transport_requires_from(&transport);
    assert!(!requires_from, "log must NOT require a from");
    let r = check_alert_destination_impl(
        true,
        "ops@example.com",
        false,
        "",
        transport != "disabled",
        true,
        "not-a-mailbox",
        requires_from,
        false,
        false,
    );
    assert!(
        matches!(r.status, CheckStatus::Pass),
        "log transport ignores [mail] from → an invalid value must not warn"
    );
}

// ── invalid `[alerts] email` (issue #1610 follow-up) ──────────────────────
// lettre parses the recipient only at send time (`lettre_message`), so an unparsable address
// passes every earlier gate yet fails every delivery with `MailError::InvalidAddress`.

#[test]
fn alert_destination_invalid_email_warns_in_prod() {
    // Usable SMTP transport with a `[mail] from` set: only the address is wrong.
    let r = check_alert_destination_impl(
        true,
        "not-an-address",
        false,
        "",
        true,                  // usable transport
        true,                  // production
        "noreply@example.com", // [mail] from present
        true,                  // smtp requires from
        false,                 // custom_channel
        false,
    );
    assert!(
        matches!(r.status, CheckStatus::Warn),
        "an invalid alert email delivers nothing at runtime → must warn in prod"
    );
    assert!(
        r.detail
            .as_deref()
            .is_some_and(|d| d.contains("not a valid email address")),
        "the dedicated warning must name the invalid address as the cause"
    );
    assert!(
        r.detail
            .as_deref()
            .is_some_and(|d| d.contains("not-an-address")),
        "the warning should echo the offending value"
    );
}

#[test]
fn alert_destination_invalid_email_is_lenient_in_dev() {
    let r = check_alert_destination_impl(
        true,
        "not-an-address",
        false,
        "",
        true,
        false, // dev
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(
        matches!(r.status, CheckStatus::Pass),
        "dev-mode leniency: an invalid alert email must not warn outside production"
    );
}

#[test]
fn alert_destination_valid_plus_addressing_passes_in_prod() {
    let r = check_alert_destination_impl(
        true,
        "a+b@sub.example.co",
        false,
        "",
        true,
        true,
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(
        matches!(r.status, CheckStatus::Pass),
        "a valid `+`-addressed, multi-label-domain email is a working destination"
    );
}

#[test]
fn alert_destination_mailto_uri_email_warns_in_prod() {
    // lettre rejects a `mailto:` URI as a bare recipient, so every send fails. The unsubscribe
    // `mailto` validator strips the prefix and would accept it; this needs the bare-mailbox
    // check.
    let r = check_alert_destination_impl(
        true,
        "mailto:oncall@example.com",
        false,
        "",
        true,                  // usable transport
        true,                  // production
        "noreply@example.com", // [mail] from present
        true,                  // smtp requires from
        false,                 // custom_channel
        false,
    );
    assert!(
        matches!(r.status, CheckStatus::Warn),
        "a mailto: URI alert email delivers nothing at runtime → must warn in prod"
    );
    assert!(
        r.detail
            .as_deref()
            .is_some_and(|d| d.contains("not a valid email address")),
        "the dedicated invalid-email warning must fire for the mailto: URI form"
    );
    assert!(
        r.detail
            .as_deref()
            .is_some_and(|d| d.contains("mailto:oncall@example.com")),
        "the warning should echo the offending value"
    );
}

#[test]
fn alert_destination_invalid_email_not_a_destination_when_alerts_disabled() {
    let r = check_alert_destination_impl(
        false, // alerting disabled
        "not-an-address",
        false,
        "",
        true,
        true,
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(matches!(r.status, CheckStatus::Warn));
    assert!(
        r.detail
            .as_deref()
            .is_some_and(|d| d.contains("alerting is disabled")
                && !d.contains("even though a destination is configured")),
        "an invalid email must not be counted as a configured destination"
    );
}

#[test]
fn alert_destination_webhook_survives_disabled_transport() {
    // The webhook path does not use the mailer, so a disabled mail transport does not
    // affect it.
    let table: toml::Table = toml::from_str(
            "[alerts]\nemail = \"ops@example.com\"\nwebhook_url = \"https://hooks.example/x\"\nwebhook_secret = \"s3cr3t\"\n[profile.prod.alerts]\nemail = \"\"\n",
        )
        .unwrap();
    let (email, webhook) = resolve_alert_destination_from_sources(no_env, Some(&table), "prod");
    assert!(!email, "the prod profile cleared the email");
    assert!(webhook, "the signed webhook remains configured");
    let r = check_alert_destination_impl(
        true,
        "",
        webhook,
        "",
        false,
        true,
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(
        matches!(r.status, CheckStatus::Pass),
        "a signed webhook is a valid destination regardless of mail transport"
    );
}

// ── resolve_alert_destination_from_sources precedence (issue #1610) ───────

fn no_env(_: &str) -> Option<String> {
    None
}

#[test]
fn resolve_alert_destination_base_email_is_detected() {
    let table: toml::Table = toml::from_str("[alerts]\nemail = \"dev@example.com\"\n").unwrap();
    let (email, webhook) = resolve_alert_destination_from_sources(no_env, Some(&table), "prod");
    assert!(email, "base [alerts] email should resolve as configured");
    assert!(!webhook);
}

#[test]
fn resolve_alert_destination_prod_profile_clears_base_email() {
    let table: toml::Table = toml::from_str(
        "[alerts]\nemail = \"dev@example.com\"\n[profile.prod.alerts]\nemail = \"\"\n",
    )
    .unwrap();
    let (email, _webhook) = resolve_alert_destination_from_sources(no_env, Some(&table), "prod");
    assert!(
        !email,
        "an empty prod-profile override must CLEAR the base email, not OR it back in"
    );

    let r = check_alert_destination_impl(
        true,
        "",
        false,
        "",
        true,
        true,
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(matches!(r.status, CheckStatus::Warn));
}

#[test]
fn resolve_alert_destination_dev_profile_does_not_clear_base_for_prod_run() {
    // Only the active profile's layer participates.
    let table: toml::Table = toml::from_str(
        "[alerts]\nemail = \"dev@example.com\"\n[profile.dev.alerts]\nemail = \"\"\n",
    )
    .unwrap();
    let (email, _webhook) = resolve_alert_destination_from_sources(no_env, Some(&table), "prod");
    assert!(email, "dev-profile clear must not affect a prod run");
}

#[test]
fn resolve_alert_destination_empty_env_clears_base_email() {
    // An empty AUTUMN_ALERTS__EMAIL is the highest-priority layer and clears the base value;
    // the unset webhook vars fall through to the base's signed webhook.
    let table: toml::Table = toml::from_str(
            "[alerts]\nemail = \"dev@example.com\"\nwebhook_url = \"https://hooks.example/x\"\nwebhook_secret = \"s3cr3t\"\n",
        )
        .unwrap();
    let env = |key: &str| (key == "AUTUMN_ALERTS__EMAIL").then(String::new);
    let (email, webhook) = resolve_alert_destination_from_sources(env, Some(&table), "prod");
    assert!(
        !email,
        "empty AUTUMN_ALERTS__EMAIL must clear the base email"
    );
    assert!(webhook, "unset webhook env should fall through to base");
}

#[test]
fn resolve_alert_destination_nonempty_env_wins_over_absent_toml() {
    let env = |key: &str| match key {
        "AUTUMN_ALERTS__WEBHOOK_URL" => Some("https://hooks.example/y".to_owned()),
        "AUTUMN_ALERTS__WEBHOOK_SECRET" => Some("s3cr3t".to_owned()),
        _ => None,
    };
    let (email, webhook) = resolve_alert_destination_from_sources(env, None, "prod");
    assert!(!email);
    assert!(
        webhook,
        "env webhook should resolve as configured with no TOML"
    );
}

#[test]
fn resolve_alert_destination_webhook_requires_secret() {
    let table: toml::Table = toml::from_str(
        "[alerts]\nwebhook_url = \"https://hooks.example/x\"\nwebhook_secret = \"s3cr3t\"\n",
    )
    .unwrap();
    let (email, webhook) = resolve_alert_destination_from_sources(no_env, Some(&table), "prod");
    assert!(!email);
    assert!(
        webhook,
        "webhook_url + webhook_secret must count as configured"
    );
    let r = check_alert_destination_impl(
        true,
        "",
        webhook,
        "",
        true,
        true,
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(matches!(r.status, CheckStatus::Pass));
}

#[test]
fn resolve_alert_destination_webhook_url_without_secret_is_not_configured() {
    // The runtime installs no unsigned webhook channel.
    let table: toml::Table =
        toml::from_str("[alerts]\nwebhook_url = \"https://hooks.example/x\"\n").unwrap();
    let (email, webhook) = resolve_alert_destination_from_sources(no_env, Some(&table), "prod");
    assert!(!email);
    assert!(
        !webhook,
        "a webhook_url with no signing secret is not a destination"
    );
    let r = check_alert_destination_impl(
        true,
        "",
        webhook,
        "",
        true,
        true,
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(
        matches!(r.status, CheckStatus::Warn),
        "URL-without-secret in production must warn"
    );
}

#[test]
fn resolve_alert_destination_prod_profile_clears_webhook_secret() {
    let table: toml::Table = toml::from_str(
            "[alerts]\nwebhook_url = \"https://hooks.example/x\"\nwebhook_secret = \"s3cr3t\"\n[profile.prod.alerts]\nwebhook_secret = \"\"\n",
        )
        .unwrap();
    let (email, webhook) = resolve_alert_destination_from_sources(no_env, Some(&table), "prod");
    assert!(!email);
    assert!(
        !webhook,
        "a prod-profile empty webhook_secret must clear the base secret"
    );
    let r = check_alert_destination_impl(
        true,
        "",
        webhook,
        "",
        true,
        true,
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(matches!(r.status, CheckStatus::Warn));

    // An empty AUTUMN_ALERTS__WEBHOOK_SECRET clears it too.
    let env = |key: &str| (key == "AUTUMN_ALERTS__WEBHOOK_SECRET").then(String::new);
    let (_email, webhook_env) = resolve_alert_destination_from_sources(env, Some(&table), "prod");
    assert!(
        !webhook_env,
        "an empty AUTUMN_ALERTS__WEBHOOK_SECRET must clear the secret"
    );
}

#[test]
fn resolve_alert_destination_absolute_webhook_url_with_secret_passes() {
    let table: toml::Table = toml::from_str(
        "[alerts]\nwebhook_url = \"https://hooks.example/x\"\nwebhook_secret = \"s3cr3t\"\n",
    )
    .unwrap();
    let (email, webhook) = resolve_alert_destination_from_sources(no_env, Some(&table), "prod");
    assert!(!email);
    assert!(webhook, "absolute https webhook_url + secret is configured");
    let r = check_alert_destination_impl(
        true,
        "",
        webhook,
        "https://hooks.example/x",
        true,
        true,
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(matches!(r.status, CheckStatus::Pass));
}

#[test]
fn resolve_alert_destination_absolute_http_webhook_url_with_secret_passes() {
    // The runtime treats `http://` as absolute too; it does not require TLS.
    let table: toml::Table = toml::from_str(
        "[alerts]\nwebhook_url = \"http://hooks.example/x\"\nwebhook_secret = \"s3cr3t\"\n",
    )
    .unwrap();
    let (_email, webhook) = resolve_alert_destination_from_sources(no_env, Some(&table), "prod");
    assert!(
        webhook,
        "an absolute http:// webhook_url + secret must count, matching runtime"
    );
    let r = check_alert_destination_impl(
        true,
        "",
        webhook,
        "http://hooks.example/x",
        true,
        true,
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(matches!(r.status, CheckStatus::Pass));
}

#[test]
fn resolve_alert_destination_relative_webhook_url_is_not_configured_and_warns() {
    // The runtime's HTTP client dispatches only http(s):// URLs, and an alert webhook has no
    // base URL to resolve a relative value against, so every signed POST fails. Production
    // gets a warning naming the value, not the generic "no destination" one.
    let table: toml::Table = toml::from_str(
        "[alerts]\nwebhook_url = \"hooks.example/x\"\nwebhook_secret = \"s3cr3t\"\n",
    )
    .unwrap();
    let (email, webhook) = resolve_alert_destination_from_sources(no_env, Some(&table), "prod");
    assert!(!email);
    assert!(
        !webhook,
        "a relative webhook_url is not an absolute http(s) URL, so it is not a destination"
    );
    let r = check_alert_destination_impl(
        true,
        "",
        webhook,
        "hooks.example/x",
        true,
        true,
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(
        matches!(r.status, CheckStatus::Warn),
        "a relative webhook_url in production must warn"
    );
    let detail = r.detail.unwrap_or_default();
    assert!(
        detail.contains("not an absolute http(s) URL") && detail.contains("hooks.example/x"),
        "the warning must name the offending value and its cause, got: {detail}"
    );
}

#[test]
fn alert_destination_relative_webhook_url_is_lenient_in_dev() {
    let r = check_alert_destination_impl(
        true,
        "",
        false,
        "hooks.example/x",
        true,
        false, // dev
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(matches!(r.status, CheckStatus::Pass));
}

// ── merged-config view (issue #1610) ──────────────────────────────────────
// Doctor resolves `[alerts]` from the fully merged config (base `autumn.toml` +
// `[profile.{name}]` + `autumn-{profile}.toml`, alias-normalized) with an empty profile.
// These tests build that table with `deep_merge` instead of on-disk files, because the
// doctor bin does not change the process cwd.

#[test]
fn normalize_alert_profile_resolves_aliases() {
    // Mirrors `autumn_web::config::normalize_profile_name`'s alias table so
    // doctor merges the same profile sources the app will boot with.
    assert_eq!(normalize_alert_profile("production"), "prod");
    assert_eq!(normalize_alert_profile("PRODUCTION"), "prod");
    assert_eq!(normalize_alert_profile("  prod "), "prod");
    assert_eq!(normalize_alert_profile("development"), "dev");
    assert_eq!(normalize_alert_profile("DEV"), "dev");
    assert_eq!(normalize_alert_profile("staging"), "staging");
    assert_eq!(normalize_alert_profile(""), "");
    assert_eq!(normalize_alert_profile("   "), "");
}

#[test]
fn resolve_alert_destination_merged_override_file_clears_base_email() {
    // `autumn-prod.toml` clears the only alert channel. `deep_merge` flattens it onto the
    // top-level `[alerts]`, so resolving with an empty profile must see no destination.
    let mut merged: toml::Table =
        toml::from_str("[alerts]\nemail = \"dev@example.com\"\n").unwrap();
    let override_file: toml::Table = toml::from_str("[alerts]\nemail = \"\"\n").unwrap();
    deep_merge(&mut merged, &override_file);

    let (email, _webhook) = resolve_alert_destination_from_sources(no_env, Some(&merged), "");
    assert!(
        !email,
        "an autumn-prod.toml that clears [alerts].email must resolve as no destination"
    );
    let r = check_alert_destination_impl(
        true,
        "",
        false,
        "",
        true,
        true,
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(
        matches!(r.status, CheckStatus::Warn),
        "a production deploy whose override file cleared the only alert channel must WARN"
    );
}

#[test]
fn resolve_alert_destination_merged_ignores_stale_profile_section() {
    // The merged table still carries the raw `[profile.prod.alerts]`, but the override file
    // already flattened the effective value onto the top-level `[alerts]`. Resolution must
    // read the top level, or a stale profile section would mask a cleared destination.
    let mut merged: toml::Table = toml::from_str(
            "[alerts]\nemail = \"dev@example.com\"\n[profile.prod.alerts]\nemail = \"ops@example.com\"\n",
        )
        .unwrap();
    let override_file: toml::Table = toml::from_str("[alerts]\nemail = \"\"\n").unwrap();
    deep_merge(&mut merged, &override_file);

    let (email, _webhook) = resolve_alert_destination_from_sources(no_env, Some(&merged), "");
    assert!(
        !email,
        "the flattened top-level [alerts] wins; a stale [profile.prod.alerts] must not mask a cleared destination"
    );
}

#[test]
fn resolve_alert_destination_merged_base_email_survives_without_override() {
    let merged: toml::Table = toml::from_str("[alerts]\nemail = \"ops@example.com\"\n").unwrap();
    let (email, webhook) = resolve_alert_destination_from_sources(no_env, Some(&merged), "");
    assert!(email);
    assert!(!webhook);
    let r = check_alert_destination_impl(
        true,
        "ops@example.com",
        webhook,
        "",
        true,
        true,
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(matches!(r.status, CheckStatus::Pass));
}

#[test]
fn resolve_alert_destination_merged_webhook_requires_both_url_and_secret() {
    // The override file clears the webhook secret, so the webhook is no longer a signed
    // destination and must not count.
    let mut merged: toml::Table = toml::from_str(
        "[alerts]\nwebhook_url = \"https://hooks.example/x\"\nwebhook_secret = \"s3cr3t\"\n",
    )
    .unwrap();
    let override_file: toml::Table = toml::from_str("[alerts]\nwebhook_secret = \"\"\n").unwrap();
    deep_merge(&mut merged, &override_file);

    let (email, webhook) = resolve_alert_destination_from_sources(no_env, Some(&merged), "");
    assert!(!email);
    assert!(
        !webhook,
        "a webhook whose secret was cleared by the override file is not a signed destination"
    );
    let r = check_alert_destination_impl(
        true,
        "",
        webhook,
        "",
        true,
        true,
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(matches!(r.status, CheckStatus::Warn));

    let intact: toml::Table = toml::from_str(
        "[alerts]\nwebhook_url = \"https://hooks.example/x\"\nwebhook_secret = \"s3cr3t\"\n",
    )
    .unwrap();
    let (_e, webhook_ok) = resolve_alert_destination_from_sources(no_env, Some(&intact), "");
    assert!(
        webhook_ok,
        "url + secret through the merged view is a signed destination"
    );
}

// ── [alerts] enabled master switch (issue #1610 follow-up) ────────────────
// The runtime installs no alerter when `enabled` is false, so a configured destination
// delivers nothing. Doctor honours the same switch (env > profile > base > default `true`).

#[test]
fn resolve_alert_enabled_defaults_true_when_unset() {
    let table: toml::Table = toml::from_str("[alerts]\nemail = \"ops@example.com\"\n").unwrap();
    let enabled = resolve_alert_enabled_from_sources(no_env, Some(&table), "prod");
    assert!(enabled);
    assert!(resolve_alert_enabled_from_sources(no_env, None, "prod"));
}

#[test]
fn resolve_alert_enabled_base_false_is_detected() {
    let table: toml::Table =
        toml::from_str("[alerts]\nenabled = false\nemail = \"ops@example.com\"\n").unwrap();
    let enabled = resolve_alert_enabled_from_sources(no_env, Some(&table), "prod");
    assert!(!enabled);
}

#[test]
fn resolve_alert_enabled_env_true_overrides_base_false() {
    // Env parsing mirrors runtime `parse_env_bool`: "true"/"1" enable.
    let env = |k: &str| (k == "AUTUMN_ALERTS__ENABLED").then(|| "true".to_owned());
    let table: toml::Table = toml::from_str("[alerts]\nenabled = false\n").unwrap();
    let enabled = resolve_alert_enabled_from_sources(env, Some(&table), "prod");
    assert!(enabled);
    let env1 = |k: &str| (k == "AUTUMN_ALERTS__ENABLED").then(|| "1".to_owned());
    let enabled_one = resolve_alert_enabled_from_sources(env1, Some(&table), "prod");
    assert!(enabled_one);
}

#[test]
fn resolve_alert_enabled_invalid_env_falls_through_to_toml() {
    // A non-boolean env value is ignored, as at runtime.
    let env = |k: &str| (k == "AUTUMN_ALERTS__ENABLED").then(|| "yes".to_owned());
    let table: toml::Table = toml::from_str("[alerts]\nenabled = false\n").unwrap();
    let enabled = resolve_alert_enabled_from_sources(env, Some(&table), "prod");
    assert!(!enabled);
}

#[test]
fn resolve_alert_enabled_profile_false_overrides_base_true() {
    let table: toml::Table = toml::from_str(
        "[alerts]\nemail = \"ops@example.com\"\n[profile.prod.alerts]\nenabled = false\n",
    )
    .unwrap();
    let under_profile = resolve_alert_enabled_from_sources(no_env, Some(&table), "prod");
    assert!(!under_profile);
    let under_base = resolve_alert_enabled_from_sources(no_env, Some(&table), "");
    assert!(under_base);
}

#[test]
fn alert_disabled_at_base_in_prod_with_email_warns() {
    let table: toml::Table =
        toml::from_str("[alerts]\nenabled = false\nemail = \"ops@example.com\"\n").unwrap();
    let enabled = resolve_alert_enabled_from_sources(no_env, Some(&table), "prod");
    let (email, webhook) = resolve_alert_destination_from_sources(no_env, Some(&table), "prod");
    assert!(!enabled);
    assert!(email, "the email itself is still configured");
    let r = check_alert_destination_impl(
        enabled,
        "ops@example.com",
        webhook,
        "",
        true,
        true,
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(
        matches!(r.status, CheckStatus::Warn),
        "disabled alerting with a configured destination must warn in prod"
    );
    assert!(
        r.detail.as_deref().is_some_and(|d| d.contains("disabled")),
        "the warning must name the disabled master switch"
    );
}

#[test]
fn alert_disabled_via_env_in_prod_warns() {
    let env = |k: &str| (k == "AUTUMN_ALERTS__ENABLED").then(|| "false".to_owned());
    let table: toml::Table = toml::from_str("[alerts]\nemail = \"ops@example.com\"\n").unwrap();
    let enabled = resolve_alert_enabled_from_sources(env, Some(&table), "prod");
    let (_email, webhook) = resolve_alert_destination_from_sources(no_env, Some(&table), "prod");
    assert!(!enabled);
    let r = check_alert_destination_impl(
        enabled,
        "ops@example.com",
        webhook,
        "",
        true,
        true,
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(matches!(r.status, CheckStatus::Warn));
}

#[test]
fn alert_enabled_default_true_preserves_existing_prod_pass() {
    let table: toml::Table = toml::from_str("[alerts]\nemail = \"ops@example.com\"\n").unwrap();
    let enabled = resolve_alert_enabled_from_sources(no_env, Some(&table), "prod");
    let (_email, webhook) = resolve_alert_destination_from_sources(no_env, Some(&table), "prod");
    assert!(enabled);
    let r = check_alert_destination_impl(
        enabled,
        "ops@example.com",
        webhook,
        "",
        true,
        true,
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(matches!(r.status, CheckStatus::Pass));
}

#[test]
fn alert_disabled_in_dev_does_not_warn() {
    let table: toml::Table =
        toml::from_str("[alerts]\nenabled = false\nemail = \"ops@example.com\"\n").unwrap();
    let enabled = resolve_alert_enabled_from_sources(no_env, Some(&table), "dev");
    let (_email, webhook) = resolve_alert_destination_from_sources(no_env, Some(&table), "dev");
    assert!(!enabled);
    let r = check_alert_destination_impl(
        enabled,
        "ops@example.com",
        webhook,
        "",
        true,
        false,
        "noreply@example.com",
        true,
        false,
        false,
    );
    assert!(
        matches!(r.status, CheckStatus::Pass),
        "dev-mode leniency: disabled alerting must not warn outside production"
    );
}

// ── [alerts] custom_channel declaration (issue #1610 follow-up) ───────────
// `custom_channel = true` declares an alert channel registered in code
// (`AppBuilder::with_alert_channel`), so the no-destination fall-through passes. A broken
// configured destination still warns.

#[test]
fn alert_destination_custom_channel_passes_in_prod_without_destination() {
    // Passing keeps `autumn doctor --strict` green for a code-only alert setup.
    let r = check_alert_destination_impl(
        true,
        "",
        false,
        "",
        true,
        true,
        "noreply@example.com",
        true,
        /* custom_channel */ true,
        false,
    );
    assert!(
        matches!(r.status, CheckStatus::Pass),
        "custom_channel = true declares a code-registered channel → no-destination must pass"
    );
    assert!(
        r.detail
            .as_deref()
            .is_some_and(|d| d.contains("custom_channel")),
        "the pass detail should name the custom_channel declaration"
    );
}

#[test]
fn alert_destination_without_custom_channel_still_warns_in_prod() {
    let r = check_alert_destination_impl(
        true,
        "",
        false,
        "",
        true,
        true,
        "noreply@example.com",
        true,
        /* custom_channel */ false,
        false,
    );
    assert!(matches!(r.status, CheckStatus::Warn));
    assert!(
        r.detail
            .as_deref()
            .is_some_and(|d| d.contains("custom_channel")),
        "the no-destination warning should mention the custom_channel escape hatch"
    );
}

#[test]
fn alert_destination_custom_channel_does_not_mask_broken_webhook() {
    // `custom_channel` suppresses only the "no destination" fall-through, never a
    // misconfigured destination.
    let r = check_alert_destination_impl(
        true,
        "",
        false, // relative URL is not a usable webhook, so webhook_configured is false
        "not-a-url/hooks", // present but non-absolute → dedicated invalid warning
        true,
        true,
        "noreply@example.com",
        true,
        /* custom_channel */ true,
        false,
    );
    assert!(
        matches!(r.status, CheckStatus::Warn),
        "a broken configured webhook_url must still warn even with custom_channel = true"
    );
    assert!(
        r.detail
            .as_deref()
            .is_some_and(|d| d.contains("not an absolute")),
        "the broken-webhook warning must fire, not the custom_channel pass"
    );
}

#[test]
fn resolve_alert_custom_channel_defaults_false_when_unset() {
    let table: toml::Table = toml::from_str("[alerts]\nemail = \"ops@example.com\"\n").unwrap();
    assert!(!resolve_alert_custom_channel_from_sources(
        no_env,
        Some(&table),
        "prod"
    ));
    assert!(!resolve_alert_custom_channel_from_sources(
        no_env, None, "prod"
    ));
}

#[test]
fn resolve_alert_custom_channel_base_true_is_detected() {
    let table: toml::Table = toml::from_str("[alerts]\ncustom_channel = true\n").unwrap();
    assert!(resolve_alert_custom_channel_from_sources(
        no_env,
        Some(&table),
        "prod"
    ));
}

#[test]
fn resolve_alert_custom_channel_env_true_overrides_base_false() {
    let table: toml::Table = toml::from_str("[alerts]\ncustom_channel = false\n").unwrap();
    let env = |k: &str| (k == "AUTUMN_ALERTS__CUSTOM_CHANNEL").then(|| "true".to_owned());
    assert!(resolve_alert_custom_channel_from_sources(
        env,
        Some(&table),
        "prod"
    ));
    let env1 = |k: &str| (k == "AUTUMN_ALERTS__CUSTOM_CHANNEL").then(|| "1".to_owned());
    assert!(resolve_alert_custom_channel_from_sources(
        env1,
        Some(&table),
        "prod"
    ));
}

#[test]
fn resolve_alert_custom_channel_env_resolves_and_passes() {
    let table: toml::Table = toml::from_str("[alerts]\nemail = \"ops@example.com\"\n").unwrap();
    let env = |k: &str| (k == "AUTUMN_ALERTS__CUSTOM_CHANNEL").then(|| "true".to_owned());
    let custom = resolve_alert_custom_channel_from_sources(env, Some(&table), "prod");
    assert!(
        custom,
        "AUTUMN_ALERTS__CUSTOM_CHANNEL=true must resolve true"
    );
    let r = check_alert_destination_impl(
        true,
        "",
        false,
        "",
        true,
        true,
        "noreply@example.com",
        true,
        custom,
        false,
    );
    assert!(matches!(r.status, CheckStatus::Pass));
}

#[test]
fn resolve_alert_custom_channel_profile_true_overrides_base_false() {
    let table: toml::Table = toml::from_str(
        "[alerts]\ncustom_channel = false\n[profile.prod.alerts]\ncustom_channel = true\n",
    )
    .unwrap();
    assert!(resolve_alert_custom_channel_from_sources(
        no_env,
        Some(&table),
        "prod"
    ));
    assert!(!resolve_alert_custom_channel_from_sources(
        no_env,
        Some(&table),
        ""
    ));
}

// ── check_alert_error_rate_threshold_impl (issue #1610) ──────────────────
// The threshold is compared against a fraction (err/req), so only (0, 1] is meaningful:
// above 1 or non-finite never fires, and <= 0 fires on error-free windows. Production
// warns; dev passes quietly.

#[test]
fn alert_threshold_unset_passes() {
    // No value set: the runtime uses the valid default (0.05).
    let r = check_alert_error_rate_threshold_impl("", true);
    assert!(matches!(r.status, CheckStatus::Pass));
    let r = check_alert_error_rate_threshold_impl("   ", true);
    assert!(matches!(r.status, CheckStatus::Pass));
}

#[test]
fn alert_threshold_valid_in_range_passes() {
    for v in ["0.05", "0.2", "1", "1.0", "0.001"] {
        let r = check_alert_error_rate_threshold_impl(v, true);
        assert!(
            matches!(r.status, CheckStatus::Pass),
            "{v} is a valid (0, 1] rate and must pass"
        );
    }
}

#[test]
fn alert_threshold_nan_warns_in_prod() {
    let r = check_alert_error_rate_threshold_impl("nan", true);
    assert!(matches!(r.status, CheckStatus::Warn));
    assert!(
        r.detail.as_deref().is_some_and(|d| d.contains("nan")),
        "the warning must name the offending value"
    );
    assert!(r.hint.is_some());
}

#[test]
fn alert_threshold_out_of_range_warns_in_prod() {
    // > 1: the alert can never fire. <= 0: it fires on 0%-error windows.
    for v in ["1.5", "0", "-0.1", "inf"] {
        let r = check_alert_error_rate_threshold_impl(v, true);
        assert!(
            matches!(r.status, CheckStatus::Warn),
            "{v} is out of (0, 1] and must warn in production"
        );
    }
}

#[test]
fn alert_threshold_unparsable_warns_in_prod() {
    let r = check_alert_error_rate_threshold_impl("high", true);
    assert!(matches!(r.status, CheckStatus::Warn));
}

#[test]
fn alert_threshold_invalid_is_lenient_outside_prod() {
    for v in ["nan", "1.5", "0", "-0.1"] {
        let r = check_alert_error_rate_threshold_impl(v, false);
        assert!(
            matches!(r.status, CheckStatus::Pass),
            "{v} must pass quietly outside production"
        );
    }
}

#[test]
fn resolve_alert_error_rate_threshold_reads_base_float() {
    let table: toml::Table = toml::from_str("[alerts]\nerror_rate_threshold = 0.2\n").unwrap();
    let raw = resolve_alert_error_rate_threshold_from_sources(no_env, Some(&table), "prod");
    assert_eq!(raw, "0.2");
    let r = check_alert_error_rate_threshold_impl(&raw, true);
    assert!(matches!(r.status, CheckStatus::Pass));
}

#[test]
fn resolve_alert_error_rate_threshold_out_of_range_float_warns() {
    let table: toml::Table = toml::from_str("[alerts]\nerror_rate_threshold = 1.5\n").unwrap();
    let raw = resolve_alert_error_rate_threshold_from_sources(no_env, Some(&table), "prod");
    assert_eq!(raw, "1.5");
    let r = check_alert_error_rate_threshold_impl(&raw, true);
    assert!(matches!(r.status, CheckStatus::Warn));
}

#[test]
fn resolve_alert_error_rate_threshold_env_overrides_base() {
    // A present env var (even a bad one) wins over the base TOML.
    let table: toml::Table = toml::from_str("[alerts]\nerror_rate_threshold = 0.05\n").unwrap();
    let env = |k: &str| (k == "AUTUMN_ALERTS__ERROR_RATE_THRESHOLD").then(|| "nan".to_owned());
    let raw = resolve_alert_error_rate_threshold_from_sources(env, Some(&table), "prod");
    assert_eq!(raw, "nan");
    assert!(matches!(
        check_alert_error_rate_threshold_impl(&raw, true).status,
        CheckStatus::Warn
    ));
}

#[test]
fn resolve_alert_error_rate_threshold_profile_overrides_base() {
    let table: toml::Table = toml::from_str(
            "[alerts]\nerror_rate_threshold = 0.05\n[profile.prod.alerts]\nerror_rate_threshold = 2.0\n",
        )
        .unwrap();
    let under_profile =
        resolve_alert_error_rate_threshold_from_sources(no_env, Some(&table), "prod");
    assert_eq!(under_profile, "2");
    let under_base = resolve_alert_error_rate_threshold_from_sources(no_env, Some(&table), "");
    assert_eq!(under_base, "0.05");
}

#[test]
fn resolve_alert_error_rate_threshold_unset_is_empty() {
    let table: toml::Table = toml::from_str("[alerts]\nemail = \"ops@example.com\"\n").unwrap();
    let raw = resolve_alert_error_rate_threshold_from_sources(no_env, Some(&table), "prod");
    assert_eq!(raw, "");
    assert!(matches!(
        check_alert_error_rate_threshold_impl(&raw, true).status,
        CheckStatus::Pass
    ));
}

// ── check_alert_transports_impl (issue #1630) ────────────────────────────
// A configured PagerDuty / Slack / Discord transport must carry what it needs to deliver.
// Production warns on a malformed routing key or URL; dev passes quietly.

#[test]
fn alert_transports_none_configured_passes() {
    let r = check_alert_transports_impl("", "", "", "", true);
    assert!(matches!(r.status, CheckStatus::Pass));
}

#[test]
fn alert_transports_all_valid_pass() {
    let r = check_alert_transports_impl(
        "R0UT1NGKEY0000000000000000000000",
        "https://events.pagerduty.com/v2/enqueue",
        "https://hooks.slack.com/services/T/B/x",
        "https://discord.com/api/webhooks/1/abc/slack",
        true,
    );
    assert!(matches!(r.status, CheckStatus::Pass), "{:?}", r.detail);
    assert_eq!(r.name, "alert_transports");
}

#[test]
fn alert_transports_malformed_routing_key_warns_in_prod() {
    let r = check_alert_transports_impl("bad key with spaces", "", "", "", true);
    assert!(matches!(r.status, CheckStatus::Warn));
    assert!(
        r.detail
            .as_deref()
            .is_some_and(|d| d.contains("routing key")),
        "must name the malformed routing key"
    );
}

#[test]
fn alert_transports_pagerduty_url_without_key_warns() {
    let r =
        check_alert_transports_impl("", "https://events.pagerduty.com/v2/enqueue", "", "", true);
    assert!(matches!(r.status, CheckStatus::Warn));
    assert!(
        r.detail
            .as_deref()
            .is_some_and(|d| d.contains("routing_key"))
    );
}

#[test]
fn alert_transports_non_absolute_pagerduty_url_warns() {
    let r = check_alert_transports_impl(
        "R0UT1NGKEY",
        "events.pagerduty.com/v2/enqueue",
        "",
        "",
        true,
    );
    assert!(matches!(r.status, CheckStatus::Warn));
}

#[test]
fn alert_transports_non_https_slack_url_warns() {
    // Plaintext http is rejected — Slack only exposes https endpoints.
    let r = check_alert_transports_impl("", "", "http://hooks.slack.com/services/x", "", true);
    assert!(matches!(r.status, CheckStatus::Warn));
    assert!(
        r.detail
            .as_deref()
            .is_some_and(|d| d.contains("slack_webhook_url"))
    );
}

#[test]
fn alert_transports_relative_discord_url_warns() {
    let r = check_alert_transports_impl("", "", "", "/webhooks/x/slack", true);
    assert!(matches!(r.status, CheckStatus::Warn));
    assert!(
        r.detail
            .as_deref()
            .is_some_and(|d| d.contains("discord_webhook_url"))
    );
}

#[test]
fn alert_transports_invalid_is_lenient_outside_prod() {
    let r = check_alert_transports_impl(
        "bad key",
        "not-a-url",
        "http://hooks.slack.com/x",
        "/relative",
        false,
    );
    assert!(matches!(r.status, CheckStatus::Pass));
}

#[test]
fn is_absolute_https_url_doctor_requires_https_and_host() {
    assert!(is_absolute_https_url_doctor(
        "https://hooks.slack.com/services/x"
    ));
    assert!(!is_absolute_https_url_doctor(
        "http://hooks.slack.com/services/x"
    ));
    assert!(!is_absolute_https_url_doctor("hooks.slack.com/x"));
    assert!(!is_absolute_https_url_doctor("https://"));
    assert!(!is_absolute_https_url_doctor(""));
}

// ── compute_summary ──────────────────────────────────────────────────────

#[test]
fn compute_summary_all_pass() {
    let results = vec![
        CheckResult {
            name: "a",
            status: CheckStatus::Pass,
            detail: None,
            hint: None,
        },
        CheckResult {
            name: "b",
            status: CheckStatus::Pass,
            detail: None,
            hint: None,
        },
    ];
    let s = compute_summary(&results);
    assert_eq!(s.passed, 2);
    assert_eq!(s.warned, 0);
    assert_eq!(s.failed, 0);
}

#[test]
fn compute_summary_mixed() {
    let results = vec![
        CheckResult {
            name: "a",
            status: CheckStatus::Pass,
            detail: None,
            hint: None,
        },
        CheckResult {
            name: "b",
            status: CheckStatus::Warn,
            detail: None,
            hint: None,
        },
        CheckResult {
            name: "c",
            status: CheckStatus::Fail,
            detail: None,
            hint: None,
        },
    ];
    let s = compute_summary(&results);
    assert_eq!(s.passed, 1);
    assert_eq!(s.warned, 1);
    assert_eq!(s.failed, 1);
}

#[test]
fn compute_summary_empty() {
    let s = compute_summary(&[]);
    assert_eq!(s.passed, 0);
    assert_eq!(s.warned, 0);
    assert_eq!(s.failed, 0);
}

// ── exit_code ────────────────────────────────────────────────────────────

#[test]
fn exit_code_no_failures() {
    let s = Summary {
        passed: 3,
        warned: 0,
        failed: 0,
    };
    assert_eq!(exit_code(&s, false), 0);
}

#[test]
fn exit_code_with_failure() {
    let s = Summary {
        passed: 2,
        warned: 0,
        failed: 1,
    };
    assert_eq!(exit_code(&s, false), 1);
}

#[test]
fn exit_code_warn_non_strict() {
    let s = Summary {
        passed: 2,
        warned: 1,
        failed: 0,
    };
    assert_eq!(exit_code(&s, false), 0);
}

#[test]
fn exit_code_warn_strict() {
    let s = Summary {
        passed: 2,
        warned: 1,
        failed: 0,
    };
    assert_eq!(exit_code(&s, true), 1);
}

#[test]
fn exit_code_zero_when_all_pass_strict() {
    let s = Summary {
        passed: 5,
        warned: 0,
        failed: 0,
    };
    assert_eq!(exit_code(&s, true), 0);
}

// ── format_check_line ────────────────────────────────────────────────────

#[test]
fn format_check_line_pass_contains_glyph_and_name() {
    let r = CheckResult {
        name: "rust_toolchain",
        status: CheckStatus::Pass,
        detail: Some("1.88.0".into()),
        hint: None,
    };
    let line = format_check_line(&r);
    assert!(line.contains("✅"));
    assert!(line.contains("rust_toolchain"));
}

#[test]
fn format_check_line_fail_includes_hint() {
    let r = CheckResult {
        name: "port_bindable",
        status: CheckStatus::Fail,
        detail: Some("port 3000 in use".into()),
        hint: Some("Kill the process using port 3000 or change server.port in autumn.toml"),
    };
    let line = format_check_line(&r);
    assert!(line.contains("❌"));
    assert!(line.contains("port_bindable"));
    assert!(line.contains("Kill the process"));
}

#[test]
fn format_check_line_pass_omits_hint() {
    let r = CheckResult {
        name: "rust_toolchain",
        status: CheckStatus::Pass,
        detail: None,
        hint: Some("some hint that should not appear on pass"),
    };
    let line = format_check_line(&r);
    assert!(!line.contains("some hint"));
}

#[test]
fn format_check_line_warn_includes_hint() {
    let r = CheckResult {
        name: "version_compat",
        status: CheckStatus::Warn,
        detail: Some("patch skew".into()),
        hint: Some("Update your dependency"),
    };
    let line = format_check_line(&r);
    assert!(line.contains("⚠️"));
    assert!(line.contains("Update your dependency"));
}

// ── format_summary_line ──────────────────────────────────────────────────

#[test]
fn format_summary_all_pass() {
    let s = Summary {
        passed: 7,
        warned: 0,
        failed: 0,
    };
    let line = format_summary_line(&s, 0);
    assert!(line.contains("7 passed"));
    assert!(line.contains("0 warnings"));
    assert!(line.contains("0 failed"));
    assert!(line.contains("all clear"));
}

#[test]
fn format_summary_with_failure() {
    let s = Summary {
        passed: 5,
        warned: 1,
        failed: 1,
    };
    let line = format_summary_line(&s, 1);
    assert!(line.contains("5 passed"));
    assert!(line.contains("1 warning"));
    assert!(line.contains("1 failed"));
    assert!(line.contains("problems found"));
}

#[test]
fn format_summary_singular_warning_label() {
    let s = Summary {
        passed: 3,
        warned: 1,
        failed: 0,
    };
    let line = format_summary_line(&s, 0);
    assert!(line.contains("1 warning,"));
}

#[test]
fn format_summary_plural_warning_label() {
    let s = Summary {
        passed: 1,
        warned: 2,
        failed: 0,
    };
    let line = format_summary_line(&s, 0);
    assert!(line.contains("2 warnings,"));
}

// ── check_toml_content ───────────────────────────────────────────────────

#[test]
fn check_toml_content_valid() {
    let content = r#"
[server]
port = 3000

[database]
url = "postgres://localhost/mydb"
"#;
    let r = check_toml_content(content);
    assert_eq!(r.status, CheckStatus::Pass);
}

#[test]
fn check_toml_content_syntax_error() {
    let content = "[[[[invalid toml";
    let r = check_toml_content(content);
    assert_eq!(r.status, CheckStatus::Fail);
    assert!(r.hint.is_some());
}

#[test]
fn check_toml_content_unknown_key_warns() {
    let content = r#"
[server]
port = 3000

[totally_unknown_section]
foo = "bar"
"#;
    let r = check_toml_content(content);
    assert_eq!(r.status, CheckStatus::Warn);
    assert!(
        r.detail
            .as_deref()
            .unwrap_or("")
            .contains("totally_unknown_section"),
        "detail should mention the unknown key"
    );
}

#[test]
fn check_toml_content_empty_is_pass() {
    let r = check_toml_content("");
    assert_eq!(r.status, CheckStatus::Pass);
}

// autumn-web's schema drops `[mail]` when the mail feature is off (the sqlite build), but
// `KNOWN_TOML_SECTIONS` always lists it, so this parity check runs on Postgres only.
#[cfg(feature = "postgres")]
#[test]
fn check_toml_content_all_known_sections_pass() {
    let content: String = KNOWN_TOML_SECTIONS
        .iter()
        .flat_map(|&s| ["[", s, "]\n"])
        .collect();
    let r = check_toml_content(&content);
    assert_eq!(
        r.status,
        CheckStatus::Pass,
        "Test failed with result: {r:?}"
    );
}

// ── check_version_compat ─────────────────────────────────────────────────

#[test]
fn check_version_compat_matching() {
    let r = check_version_compat("0.3.0", "0.3.0");
    assert_eq!(r.status, CheckStatus::Pass);
}

#[test]
fn check_version_compat_minor_skew_fails() {
    let r = check_version_compat("0.3.0", "0.4.0");
    assert_eq!(r.status, CheckStatus::Fail);
    assert!(r.hint.is_some());
}

#[test]
fn check_version_compat_patch_skew_warns() {
    let r = check_version_compat("0.3.0", "0.3.1");
    assert_eq!(r.status, CheckStatus::Warn);
}

#[test]
fn check_version_compat_caret_requirement_stripped() {
    let r = check_version_compat("0.3.0", "^0.3");
    assert_eq!(r.status, CheckStatus::Pass);
}

#[test]
fn check_version_compat_tilde_requirement_stripped() {
    let r = check_version_compat("0.3.0", "~0.3.0");
    assert_eq!(r.status, CheckStatus::Pass);
}

#[test]
fn check_version_compat_exact_requirement_stripped() {
    let r = check_version_compat("0.3.0", "=0.3.0");
    assert_eq!(r.status, CheckStatus::Pass);
}

// ── check_port_bindable_impl ─────────────────────────────────────────────

#[test]
fn check_port_bindable_impl_success() {
    let r = check_port_bindable_impl(3000, |_port| true);
    assert_eq!(r.status, CheckStatus::Pass);
    assert!(r.detail.as_deref().unwrap_or("").contains("available"));
}

#[test]
fn check_port_bindable_impl_failure() {
    let r = check_port_bindable_impl(3000, |_port| false);
    assert_eq!(r.status, CheckStatus::Fail);
    assert!(r.hint.is_some());
    assert!(r.detail.as_deref().unwrap_or("").contains("in use"));
}

#[test]
fn check_port_bindable_impl_reports_correct_port() {
    let r = check_port_bindable_impl(8080, |_| true);
    assert!(r.detail.as_deref().unwrap_or("").contains("8080"));
}

// ── no toolchain installs ────────────────────────────────────────────────

/// The body of the first `fn` whose signature starts with `signature`.
/// Line endings are normalized first: a Windows checkout has CRLF.
fn fn_body(source: &str, signature: &str) -> String {
    let source = source.replace("\r\n", "\n");
    let start = source.find(signature).expect("function present");
    let end = source[start..].find("\n}\n").expect("function end");
    source[start..start + end].to_owned()
}

#[test]
fn fn_body_reads_a_crlf_checkout() {
    let source = "fn a() {\r\n    body();\r\n}\r\nfn b() {}\r\n";
    assert_eq!(fn_body(source, "fn a("), "fn a() {\n    body();");
}

#[test]
fn doctor_checks_never_make_rustup_install_a_toolchain() {
    // Doctor runs its checks concurrently, and on Windows `rustc`/`cargo` are rustup shims
    // that install the pinned toolchain on first use. Concurrent installs left it
    // half-installed and broke the next `cargo`. A check must never install anything.
    let doctor = include_str!("local_checks.rs");
    assert!(
        fn_body(doctor, "fn check_rust_toolchain(msrv").contains("no_toolchain_installs(&mut"),
        "the rust_toolchain check must forbid a toolchain install"
    );
    let dev = include_str!("../dev.rs");
    assert!(
        fn_body(dev, "pub fn try_resolve_target_directory(").contains("no_toolchain_installs(&mut"),
        "doctor's target-dir lookup must forbid a toolchain install"
    );
}

#[test]
fn a_missing_pinned_toolchain_points_at_rustup_toolchain_install() {
    let r = rust_toolchain_failure(
        "error: toolchain '1.88.0-x86_64-pc-windows-msvc' is not installed\n\
             help: run `rustup toolchain install` to install it\n",
    );
    assert_eq!(r.status, CheckStatus::Fail);
    assert_eq!(
        r.detail.as_deref(),
        Some(
            "`rustc --version` failed: error: toolchain \
                 '1.88.0-x86_64-pc-windows-msvc' is not installed"
        )
    );
    assert!(r.hint.expect("a hint").contains("rustup toolchain install"));
}

#[test]
fn any_other_rustc_failure_still_points_at_installing_rust() {
    let r = rust_toolchain_failure("");
    assert_eq!(r.detail.as_deref(), Some("`rustc --version` failed"));
    assert_eq!(r.hint, Some("Install Rust via https://rustup.rs/"));
}

// ── check_rust_toolchain_impl ────────────────────────────────────────────

#[test]
fn check_rust_toolchain_impl_pass() {
    let r = check_rust_toolchain_impl("rustc 1.88.0 (abc123 2026-04-01)", "1.88.0");
    assert_eq!(r.status, CheckStatus::Pass);
}

#[test]
fn check_rust_toolchain_impl_fail() {
    let r = check_rust_toolchain_impl("rustc 1.80.0 (abc123 2025-01-01)", "1.88.0");
    assert_eq!(r.status, CheckStatus::Fail);
    assert!(r.hint.is_some());
}

#[test]
fn check_rust_toolchain_impl_newer_passes() {
    let r = check_rust_toolchain_impl("rustc 1.90.0 (abc 2026-01-01)", "1.88.0");
    assert_eq!(r.status, CheckStatus::Pass);
}

#[test]
fn check_rust_toolchain_impl_exact_msrv_passes() {
    let r = check_rust_toolchain_impl("1.88.0", "1.88.0");
    assert_eq!(r.status, CheckStatus::Pass);
}

#[test]
fn check_rust_toolchain_impl_unparseable_warns() {
    let r = check_rust_toolchain_impl("not-a-version", "1.88.0");
    assert_eq!(r.status, CheckStatus::Warn);
}

// ── parse_db_host_port ───────────────────────────────────────────────────

#[test]
fn parse_db_host_port_full_url() {
    let (host, port) = parse_db_host_port("postgres://user:pass@localhost:5432/mydb").unwrap();
    assert_eq!(host, "localhost");
    assert_eq!(port, 5432);
}

#[test]
fn parse_db_host_port_no_credentials() {
    let (host, port) = parse_db_host_port("postgres://localhost/mydb").unwrap();
    assert_eq!(host, "localhost");
    assert_eq!(port, 5432);
}

#[test]
fn parse_db_host_port_default_port() {
    let (host, port) = parse_db_host_port("postgres://user:pass@db.example.com/mydb").unwrap();
    assert_eq!(host, "db.example.com");
    assert_eq!(port, 5432);
}

#[test]
fn parse_db_host_port_custom_port() {
    let (host, port) = parse_db_host_port("postgres://localhost:6543/test").unwrap();
    assert_eq!(host, "localhost");
    assert_eq!(port, 6543);
}

#[test]
fn parse_db_host_port_unbracketed_ipv6_defaults_port() {
    let (host, port) = parse_db_host_port("postgres://::1/db").unwrap();
    assert_eq!(host, "::1");
    assert_eq!(port, 5432);
}

#[test]
fn parse_db_host_port_bracketed_ipv6_custom_port() {
    let (host, port) = parse_db_host_port("postgres://[::1]:6543/db").unwrap();
    assert_eq!(host, "::1");
    assert_eq!(port, 6543);
}

#[test]
fn parse_db_host_port_postgresql_scheme() {
    let (host, port) = parse_db_host_port("postgresql://localhost:5432/db").unwrap();
    assert_eq!(host, "localhost");
    assert_eq!(port, 5432);
}

#[test]
fn parse_db_host_port_invalid_scheme() {
    assert!(parse_db_host_port("mysql://localhost/db").is_none());
}

// ── check_tailwind_binary_at ─────────────────────────────────────────────

#[test]
fn database_topology_doctor_fails_replica_without_primary() {
    let topology = DoctorDatabaseTopology {
        primary_url: None,
        replica_url: Some("postgres://user:secret@replica:5432/app".to_owned()),
        legacy_url: None,
        auto_migrate_in_production: false,
        replica_fallback: DoctorReplicaFallback::FailReadiness,
    };

    let result = check_database_topology_contract(&topology, true);

    assert_eq!(result.status, CheckStatus::Fail);
    assert!(result.detail.unwrap_or_default().contains("replica"));
    assert!(result.hint.unwrap_or_default().contains("primary"));
}

#[test]
fn database_topology_doctor_fails_prod_replica_with_startup_migrations() {
    let topology = DoctorDatabaseTopology {
        primary_url: Some("postgres://user:secret@primary:5432/app".to_owned()),
        replica_url: Some("postgres://user:secret@replica:5432/app".to_owned()),
        legacy_url: None,
        auto_migrate_in_production: true,
        replica_fallback: DoctorReplicaFallback::FailReadiness,
    };

    let result = check_database_topology_contract(&topology, true);

    assert_eq!(result.status, CheckStatus::Fail);
    let detail = result.detail.unwrap_or_default();
    assert!(detail.contains("migration"));
    assert!(!detail.contains("secret"));
}

#[test]
fn database_topology_doctor_fails_stale_replica_when_readiness_must_fail() {
    let result = check_replica_migration_versions(
        Some("20260510000000"),
        Some("20260509000000"),
        DoctorReplicaFallback::FailReadiness,
    );

    assert_eq!(result.status, CheckStatus::Fail);
    assert!(result.detail.unwrap_or_default().contains("replica"));
    assert!(result.hint.unwrap_or_default().contains("replay"));
}

#[test]
fn database_topology_doctor_warns_stale_replica_when_falling_back_to_primary() {
    let result = check_replica_migration_versions(
        Some("20260510000000"),
        Some("20260509000000"),
        DoctorReplicaFallback::Primary,
    );

    assert_eq!(result.status, CheckStatus::Warn);
    assert!(result.detail.unwrap_or_default().contains("primary"));
}

// ── process role vs. jobs backend ─────────────────────────────────────────

#[test]
fn split_topology_fails_on_web_role_with_local_backend() {
    let result = check_split_topology_on_local(&ProcessRole::Web.into(), "local", None);
    assert_eq!(result.status, CheckStatus::Fail);
    let detail = result.detail.unwrap_or_default();
    assert!(
        detail.contains("web"),
        "detail must name the role: {detail}"
    );
    assert!(
        detail.contains("local"),
        "detail must name the backend: {detail}"
    );
    assert!(result.hint.unwrap_or_default().contains("postgres"));
}

#[test]
fn split_topology_fails_on_worker_role_with_local_backend() {
    let result = check_split_topology_on_local(&ProcessRole::Worker.into(), "local", None);
    assert_eq!(result.status, CheckStatus::Fail);
    assert!(result.detail.unwrap_or_default().contains("worker"));
}

#[test]
fn split_topology_passes_for_combined_role_on_local_backend() {
    let result = check_split_topology_on_local(&ProcessRole::Combined.into(), "local", None);
    assert_eq!(result.status, CheckStatus::Pass);
    // Combined never splits, so the detail need not mention the backend.
    assert_eq!(result.detail.as_deref(), Some("role=combined"));
    assert!(result.hint.is_none());
}

#[test]
fn split_topology_passes_for_web_role_on_postgres_backend() {
    let result = check_split_topology_on_local(&ProcessRole::Web.into(), "postgres", None);
    assert_eq!(result.status, CheckStatus::Pass);
    let detail = result.detail.unwrap_or_default();
    assert!(detail.contains("role=web"), "got: {detail}");
    assert!(detail.contains("postgres"), "got: {detail}");
}

#[test]
fn split_topology_passes_for_worker_role_on_redis_backend() {
    let result = check_split_topology_on_local(&ProcessRole::Worker.into(), "redis", None);
    assert_eq!(result.status, CheckStatus::Pass);
    let detail = result.detail.unwrap_or_default();
    assert!(detail.contains("role=worker"), "got: {detail}");
    assert!(detail.contains("redis"), "got: {detail}");
}

/// Issue #1907: the durable `SQLite` queue is a table both processes on the
/// host open, so it backs a split role.
#[test]
fn split_topology_passes_for_worker_role_on_sqlite_backend() {
    let result = check_split_topology_on_local(
        &ProcessRole::Worker.into(),
        "sqlite",
        Some("sqlite:///var/lib/app.db"),
    );
    assert_eq!(result.status, CheckStatus::Pass);
    let detail = result.detail.unwrap_or_default();
    assert!(detail.contains("role=worker"), "got: {detail}");
    assert!(detail.contains("sqlite"), "got: {detail}");
}

/// Issue #1907: the sqlite queue backs a split role only on a FILE.
#[test]
fn split_topology_fails_for_sqlite_on_an_in_memory_database() {
    let result =
        check_split_topology_on_local(&ProcessRole::Web.into(), "sqlite", Some("sqlite::memory:"));
    assert_eq!(result.status, CheckStatus::Fail);
    let detail = result.detail.unwrap_or_default();
    assert!(detail.contains("in-memory"), "got: {detail}");
    let hint = result.hint.unwrap_or_default();
    assert!(hint.contains("FILE"), "the hint names the fix: {hint}");
}

#[test]
fn split_topology_fails_on_web_role_with_backend_typo() {
    // An unrecognized backend such as `postgresql` falls through to the in-process local
    // runtime, so a split role is rejected as for `local`.
    let result = check_split_topology_on_local(&ProcessRole::Web.into(), "postgresql", None);
    assert_eq!(result.status, CheckStatus::Fail);
    let detail = result.detail.unwrap_or_default();
    assert!(
        detail.contains("web"),
        "detail must name the role: {detail}"
    );
    assert!(
        detail.contains("postgresql"),
        "detail must name the offending backend: {detail}"
    );
    assert!(result.hint.unwrap_or_default().contains("postgres"));
}

#[test]
fn split_topology_fails_on_web_role_with_blank_backend() {
    // A blank backend also falls through to the local runtime.
    let result = check_split_topology_on_local(&ProcessRole::Web.into(), "", None);
    assert_eq!(result.status, CheckStatus::Fail);
    assert!(result.detail.unwrap_or_default().contains("web"));
}

#[test]
fn resolve_process_role_prefers_env_over_toml() {
    let table: toml::Table =
        toml::from_str("role = \"web\"\n[jobs]\nbackend = \"local\"\n").expect("parse toml");
    // Env overrides the toml `role`, and reads the jobs backend from toml.
    let (role, backend) = resolve_process_role_and_backend_from_sources(
        |key| (key == "AUTUMN_ROLE").then(|| "worker".to_owned()),
        Some(&table),
    );
    let role = role.expect("valid role");
    assert_eq!(role, ProcessRole::Worker);
    assert_eq!(backend, "local");
}

#[test]
fn resolve_process_role_defaults_to_combined_and_local() {
    let (role, backend) = resolve_process_role_and_backend_from_sources(|_| None, None);
    let role = role.expect("valid role");
    assert_eq!(role, ProcessRole::Combined);
    assert_eq!(backend, "local");
}

#[test]
fn queue_coverage_passes_when_pin_unset() {
    let result = check_queue_coverage(
        &ProcessRole::Combined.into(),
        &["critical".into(), "low".into()],
        &[],
    );
    assert_eq!(result.status, CheckStatus::Pass);
}

#[test]
fn queue_coverage_passes_when_pin_covers_all_queues() {
    let queues = vec!["critical".to_string(), "low".to_string()];
    let pin = vec!["critical".to_string(), "low".to_string()];
    assert_eq!(
        check_queue_coverage(&ProcessRole::Combined.into(), &queues, &pin).status,
        CheckStatus::Pass
    );
}

#[test]
fn queue_coverage_passes_for_valid_subset_pin() {
    // #1461: a subset pin that claims at least one known queue is a legitimate multi-tier
    // deployment. It passes and lists the unclaimed queues.
    let queues = vec!["critical".to_string(), "low".to_string()];
    let pin = vec!["critical".to_string()];
    let result = check_queue_coverage(&ProcessRole::Combined.into(), &queues, &pin);
    assert_eq!(result.status, CheckStatus::Pass);
    assert!(result.detail.unwrap().contains("low"));
}

#[test]
fn queue_coverage_passes_for_web_role_even_with_failing_pin() {
    // A web-only role runs no job workers, so queue coverage does not apply to it. The pin
    // names only unknown queues, the worst case for a worker-bearing role.
    let queues = vec!["default".to_string()];
    let pin = vec!["critical".to_string()]; // matches no known queue → would Warn on a worker

    let web = check_queue_coverage(&ProcessRole::Web.into(), &queues, &pin);
    assert_eq!(web.status, CheckStatus::Pass);
    assert!(
        web.detail
            .as_deref()
            .unwrap_or_default()
            .contains("web-only role"),
        "web-role detail should explain the check is not applicable: {:?}",
        web.detail
    );
    let web_summary = Summary {
        passed: 1,
        warned: 0,
        failed: 0,
    };
    assert_eq!(exit_code(&web_summary, true), 0);

    // On a worker-bearing role the same pin is informational only: doctor reads one
    // process's config and cannot prove a coverage gap. The runtime startup warning is the
    // authoritative check.
    let worker = check_queue_coverage(&ProcessRole::Worker.into(), &queues, &pin);
    assert_eq!(worker.status, CheckStatus::Pass);
    let worker_summary = Summary {
        passed: 1,
        warned: 0,
        failed: 0,
    };
    assert_eq!(exit_code(&worker_summary, true), 0);

    // Combined behaves like Worker here (also runs workers).
    assert_eq!(
        check_queue_coverage(&ProcessRole::Combined.into(), &queues, &pin).status,
        CheckStatus::Pass
    );
}

#[test]
fn resolve_queues_zero_config_uses_implicit_default_queue() {
    // No `[jobs.queues]`: the runtime still creates the implicit `default`
    // queue, so doctor must resolve it too (#1623).
    let table: toml::Table = toml::from_str("[jobs]\npin = [\"critical\"]\n").expect("parse");
    let (queues, pin) = resolve_queues_and_pin_from_sources(|_| None, Some(&table));
    assert_eq!(queues, vec!["default"]);
    assert_eq!(pin, vec!["critical"]);
}

#[test]
fn queue_coverage_reports_default_when_zero_config_app_is_pinned_elsewhere() {
    // `critical` is absent from `[jobs.queues]`, but it may be a `#[job(queue = "critical")]`
    // queue the runtime drains, and a sibling tier may cover `default`. Doctor cannot see
    // either, so the check passes and reports both. The runtime's
    // `warn_pinned_uncovered_queues` is the authoritative guard.
    let table: toml::Table = toml::from_str("[jobs]\npin = [\"critical\"]\n").expect("parse");
    let (queues, pin) = resolve_queues_and_pin_from_sources(|_| None, Some(&table));
    let result = check_queue_coverage(&ProcessRole::Combined.into(), &queues, &pin);
    assert_eq!(result.status, CheckStatus::Pass);
    let detail = result.detail.unwrap();
    assert!(
        detail.contains("default"),
        "detail should name the unclaimed configured queue: {detail}"
    );
    assert!(
        detail.contains("critical"),
        "detail should name the config-unknown pinned queue: {detail}"
    );
    assert!(
        detail.contains("job(queue"),
        "detail should note the pinned queue may be #[job(queue=…)]-declared: {detail}"
    );
    let summary = Summary {
        passed: 1,
        warned: 0,
        failed: 0,
    };
    assert_eq!(exit_code(&summary, true), 0);
}

#[test]
fn queue_coverage_passes_for_zero_config_app_without_pin() {
    let table: toml::Table = toml::from_str("").expect("parse");
    let (queues, pin) = resolve_queues_and_pin_from_sources(|_| None, Some(&table));
    assert_eq!(queues, vec!["default"]);
    assert!(pin.is_empty());
    assert_eq!(
        check_queue_coverage(&ProcessRole::Combined.into(), &queues, &pin).status,
        CheckStatus::Pass
    );
}

#[test]
fn queue_coverage_honors_profile_layer_jobs_config() {
    // #1623: queue config set only under a profile must be read from the merged
    // active-profile table (base + `[profile.<env>]` + `autumn-<env>.toml`), as the runtime
    // does. Here the prod profile pins `critical` and leaves `bulk` uncovered.
    let base: toml::Table = toml::from_str(
        "[profile.prod.jobs]\npin = [\"critical\"]\nqueues = [\"critical\", \"bulk\"]\n",
    )
    .expect("parse toml");

    // The raw top-level table has no `[jobs]`, so it falls back to the implicit `default`
    // queue with no pin.
    let (raw_queues, raw_pin) = resolve_queues_and_pin_from_sources(|_| None, Some(&base));
    assert_eq!(raw_queues, vec!["default"]);
    assert!(raw_pin.is_empty());
    assert_eq!(
        check_queue_coverage(&ProcessRole::Combined.into(), &raw_queues, &raw_pin).status,
        CheckStatus::Pass
    );

    // Merged as `get_merged_toml_table_runtime` does, the profile's queues and pin apply.
    // Pinning the known `critical` is a valid subset (#1461); the detail naming `bulk` proves
    // the profile's queues were read.
    let mut merged = toml::Table::new();
    deep_merge(&mut merged, &base);
    for profile_name in inline_profile_lookup_names("prod") {
        if let Some(prof) = base
            .get("profile")
            .and_then(toml::Value::as_table)
            .and_then(|p| p.get(profile_name))
            .and_then(toml::Value::as_table)
        {
            deep_merge(&mut merged, prof);
        }
    }
    let (queues, pin) = resolve_queues_and_pin_from_sources(|_| None, Some(&merged));
    assert_eq!(queues, vec!["critical", "bulk"]);
    assert_eq!(pin, vec!["critical"]);
    let result = check_queue_coverage(&ProcessRole::Combined.into(), &queues, &pin);
    assert_eq!(result.status, CheckStatus::Pass);
    assert!(result.detail.unwrap().contains("bulk"));
    let summary = Summary {
        passed: 1,
        warned: 0,
        failed: 0,
    };
    assert_eq!(exit_code(&summary, true), 0);
}

#[test]
fn queue_coverage_resolves_web_role_from_profile_layer() {
    // The role must come from the same merged active-profile table as `jobs.queues` and
    // `jobs.pin`. Here `role = "web"` is set only under `[profile.prod]`, with a pin that
    // matches no configured queue.
    let base: toml::Table = toml::from_str(
            "[profile.prod]\nrole = \"web\"\n[profile.prod.jobs]\npin = [\"ghost\"]\nqueues = [\"critical\"]\n",
        )
        .expect("parse toml");

    // The raw top-level table has no `role`, so it defaults to `Combined`, which runs
    // workers.
    let (raw_role, _) = resolve_process_role_and_backend_from_sources(|_| None, Some(&base));
    let raw_role = raw_role.expect("valid role");
    assert_eq!(raw_role, ProcessRole::Combined);
    let (raw_queues, raw_pin) = resolve_queues_and_pin_from_sources(|_| None, Some(&base));
    let raw_result = check_queue_coverage(&raw_role, &raw_queues, &raw_pin);
    assert!(raw_role.runs_workers());
    let _ = raw_result;

    // Merged as `get_merged_toml_table_runtime` does, the prod `role = "web"` applies.
    let mut merged = toml::Table::new();
    deep_merge(&mut merged, &base);
    for profile_name in inline_profile_lookup_names("prod") {
        if let Some(prof) = base
            .get("profile")
            .and_then(toml::Value::as_table)
            .and_then(|p| p.get(profile_name))
            .and_then(toml::Value::as_table)
        {
            deep_merge(&mut merged, prof);
        }
    }
    let (merged_role, _) = resolve_process_role_and_backend_from_sources(|_| None, Some(&merged));
    let merged_role = merged_role.expect("valid role");
    assert_eq!(
        merged_role,
        ProcessRole::Web,
        "role must be resolved from the merged profile layer"
    );
    assert!(!merged_role.runs_workers());

    // The web role runs no workers, so coverage is skipped although the pin matches no queue.
    let (queues, pin) = resolve_queues_and_pin_from_sources(|_| None, Some(&merged));
    let result = check_queue_coverage(&merged_role, &queues, &pin);
    assert_eq!(result.status, CheckStatus::Pass);
    assert!(
        result
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("web-only role"),
        "web-role coverage detail should explain the check is skipped: {:?}",
        result.detail
    );
    let summary = Summary {
        passed: 1,
        warned: 0,
        failed: 0,
    };
    assert_eq!(exit_code(&summary, true), 0);

    // `AUTUMN_ROLE` still wins over the merged role. A worker with an unmatched pin passes:
    // the check is informational, and the runtime startup warning is authoritative.
    let (env_role, _) = resolve_process_role_and_backend_from_sources(
        |key| (key == "AUTUMN_ROLE").then(|| "worker".to_owned()),
        Some(&merged),
    );
    let env_role = env_role.expect("valid role");
    assert_eq!(env_role, ProcessRole::Worker);
    assert_eq!(
        check_queue_coverage(&env_role, &queues, &pin).status,
        CheckStatus::Pass,
    );
}

#[test]
fn queue_coverage_web_role_from_top_level_role_still_passes() {
    let table: toml::Table =
        toml::from_str("role = \"web\"\n[jobs]\npin = [\"ghost\"]\nqueues = [\"critical\"]\n")
            .expect("parse toml");
    let (role, _) = resolve_process_role_and_backend_from_sources(|_| None, Some(&table));
    let role = role.expect("valid role");
    assert_eq!(role, ProcessRole::Web);
    let (queues, pin) = resolve_queues_and_pin_from_sources(|_| None, Some(&table));
    let result = check_queue_coverage(&role, &queues, &pin);
    assert_eq!(result.status, CheckStatus::Pass);
    let summary = Summary {
        passed: 1,
        warned: 0,
        failed: 0,
    };
    assert_eq!(exit_code(&summary, true), 0);
}

#[test]
fn queue_coverage_worker_role_from_profile_with_empty_schedule_is_informational() {
    // Doctor cannot see `#[job(queue = …)]` queues or sibling tiers, so a pin matching no
    // configured queue is informational: the check passes.
    let base: toml::Table = toml::from_str(
            "[profile.prod]\nrole = \"worker\"\n[profile.prod.jobs]\npin = [\"ghost\"]\nqueues = [\"critical\"]\n",
        )
        .expect("parse toml");
    let mut merged = toml::Table::new();
    deep_merge(&mut merged, &base);
    for profile_name in inline_profile_lookup_names("prod") {
        if let Some(prof) = base
            .get("profile")
            .and_then(toml::Value::as_table)
            .and_then(|p| p.get(profile_name))
            .and_then(toml::Value::as_table)
        {
            deep_merge(&mut merged, prof);
        }
    }
    let (role, _) = resolve_process_role_and_backend_from_sources(|_| None, Some(&merged));
    let role = role.expect("valid role");
    assert_eq!(role, ProcessRole::Worker);
    let (queues, pin) = resolve_queues_and_pin_from_sources(|_| None, Some(&merged));
    let result = check_queue_coverage(&role, &queues, &pin);
    assert_eq!(result.status, CheckStatus::Pass);
    let summary = Summary {
        passed: 1,
        warned: 0,
        failed: 0,
    };
    assert_eq!(exit_code(&summary, true), 0);
}

#[test]
fn queue_coverage_passes_for_multi_tier_subset_pins() {
    // #1461: a multi-tier deployment splits queues across worker tiers. Each tier's subset
    // pin is legitimate, and one doctor run cannot see the sibling tiers.
    let queues = vec![
        "critical".to_string(),
        "bulk".to_string(),
        "default".to_string(),
    ];

    // Critical tier: the detail names the queues left to other tiers.
    let critical_tier = check_queue_coverage(
        &ProcessRole::Combined.into(),
        &queues,
        &["critical".to_string()],
    );
    assert_eq!(critical_tier.status, CheckStatus::Pass);
    let detail = critical_tier.detail.unwrap();
    assert!(detail.contains("bulk"), "detail should list bulk: {detail}");
    assert!(
        detail.contains("default"),
        "detail should list default: {detail}"
    );

    let bulk_tier = check_queue_coverage(
        &ProcessRole::Combined.into(),
        &queues,
        &["bulk".to_string(), "default".to_string()],
    );
    assert_eq!(bulk_tier.status, CheckStatus::Pass);

    let summary = Summary {
        passed: 1,
        warned: 0,
        failed: 0,
    };
    assert_eq!(exit_code(&summary, true), 0);
}

// ── #1756: sound, topology/registry-aware `--strict` hard-fail ──────────────

#[test]
fn topology_absent_delegates_to_informational_pass() {
    // Without a fleet topology the check matches the informational per-process report.
    let queues = vec!["critical".to_string(), "bulk".to_string()];
    let pin = vec!["critical".to_string()];
    let result = check_queue_coverage_topology(
        &ProcessRole::Combined.into(),
        &queues,
        &pin,
        &[],  // no declared queues
        None, // no fleet topology → informational fallback
        None, // no manifest error
    );
    assert_eq!(result.status, CheckStatus::Pass);
    assert!(result.detail.unwrap().contains("bulk"));
    let summary = Summary {
        passed: 1,
        warned: 0,
        failed: 0,
    };
    assert_eq!(exit_code(&summary, true), 0);
}

#[test]
fn topology_with_full_union_coverage_passes() {
    let queues = vec![
        "critical".to_string(),
        "bulk".to_string(),
        "default".to_string(),
    ];
    let fleet = FleetTopology {
        tiers: vec![
            vec!["critical".to_string()],
            vec!["bulk".to_string(), "default".to_string()],
        ],
        malformed: false,
        derived: false,
    };
    let result = check_queue_coverage_topology(
        &ProcessRole::Combined.into(),
        &queues,
        &["critical".to_string()],
        &[],
        Some(&fleet),
        None,
    );
    assert_eq!(result.status, CheckStatus::Pass, "{:?}", result.detail);
    let summary = Summary {
        passed: 1,
        warned: 0,
        failed: 0,
    };
    assert_eq!(exit_code(&summary, true), 0);
}

#[test]
fn topology_valid_multi_tier_subset_split_does_not_fail() {
    // #1746: one process sees only its own pin, which looks like a gap, but the declared
    // fleet's union covers every queue.
    let queues = vec![
        "critical".to_string(),
        "bulk".to_string(),
        "default".to_string(),
    ];
    let fleet = FleetTopology {
        tiers: vec![
            vec!["critical".to_string()],
            vec!["bulk".to_string(), "default".to_string()],
        ],
        malformed: false,
        derived: false,
    };
    // Doctor runs as the critical tier.
    let result = check_queue_coverage_topology(
        &ProcessRole::Worker.into(),
        &queues,
        &["critical".to_string()],
        &[],
        Some(&fleet),
        None,
    );
    assert_ne!(
        result.status,
        CheckStatus::Fail,
        "a valid multi-tier subset split must not fail: {:?}",
        result.detail
    );
    assert_eq!(result.status, CheckStatus::Pass);
}

#[test]
fn topology_with_genuine_gap_fails_strict() {
    // A configured queue no tier drains is a provable gap; `--strict` turns it into exit 1.
    let queues = vec![
        "critical".to_string(),
        "bulk".to_string(),
        "default".to_string(),
    ];
    let fleet = FleetTopology {
        // No tier drains `bulk`.
        tiers: vec![vec!["critical".to_string()], vec!["default".to_string()]],
        malformed: false,
        derived: false,
    };
    let result = check_queue_coverage_topology(
        &ProcessRole::Worker.into(),
        &queues,
        &["critical".to_string()],
        &[],
        Some(&fleet),
        None,
    );
    assert_eq!(result.status, CheckStatus::Fail, "{:?}", result.detail);
    assert!(
        result.detail.unwrap().contains("bulk"),
        "the failure must name the uncovered queue"
    );
    assert!(result.hint.is_some());
    let summary = Summary {
        passed: 0,
        warned: 0,
        failed: 1,
    };
    assert_eq!(exit_code(&summary, true), 1);
}

#[test]
fn topology_unpinned_tier_covers_everything() {
    // An unpinned tier drains every queue, so coverage is total.
    let queues = vec!["critical".to_string(), "bulk".to_string()];
    let fleet = FleetTopology {
        tiers: vec![
            vec!["critical".to_string()],
            Vec::new(), // unpinned tier: drains everything
        ],
        malformed: false,
        derived: false,
    };
    let result = check_queue_coverage_topology(
        &ProcessRole::Worker.into(),
        &queues,
        &["critical".to_string()],
        &[],
        Some(&fleet),
        None,
    );
    assert_eq!(result.status, CheckStatus::Pass, "{:?}", result.detail);
}

#[test]
fn topology_job_declared_queue_pinned_but_absent_from_config_passes() {
    // `email` is a `#[job(queue = "email")]` queue absent from `[jobs.queues]`. With the
    // declared set known, it is needed and covered by the pinning tier.
    let queues = vec!["default".to_string()];
    let declared = vec!["email".to_string()];
    let fleet = FleetTopology {
        tiers: vec![vec!["default".to_string(), "email".to_string()]],
        malformed: false,
        derived: false,
    };
    let result = check_queue_coverage_topology(
        &ProcessRole::Worker.into(),
        &queues,
        &["default".to_string(), "email".to_string()],
        &declared,
        Some(&fleet),
        None,
    );
    assert_eq!(result.status, CheckStatus::Pass, "{:?}", result.detail);

    // With the declared set unknown, a job-declared pin still makes no gap.
    let result_no_manifest = check_queue_coverage_topology(
        &ProcessRole::Worker.into(),
        &queues,
        &["default".to_string(), "email".to_string()],
        &[],
        Some(&fleet),
        None,
    );
    assert_eq!(
        result_no_manifest.status,
        CheckStatus::Pass,
        "{:?}",
        result_no_manifest.detail
    );
}

/// Every `[jobs.fleet]` example in the jobs guide must be a config that
/// `autumn doctor` actually passes.
///
/// The first draft of that section shipped a `declared_queues =
/// ["thumbnails"]` example whose `tiers` pinned no tier to `thumbnails` —
/// a reader who copied it verbatim got exit 1 from the very check the
/// section is teaching them to use. Prose review did not catch it because
/// the example reads correctly; only running it does. So run it: pull each
/// `[jobs.fleet]` TOML block straight out of the guide and push it through
/// the same resolvers and the same check `autumn doctor` uses.
#[test]
fn documented_fleet_topology_examples_pass_the_coverage_check() {
    const GUIDE: &str = include_str!("../../../../docs/guide/jobs.md");
    // The `JobFleetConfig` rustdoc mirrors the example; scan both so they cannot drift.
    const CONFIG_RS: &str = include_str!("../../../autumn-web/src/config/jobs.rs");

    // Check only the blocks that declare a topology. Rustdoc fences carry a `/// ` prefix
    // on every line, so strip it.
    let mut blocks: Vec<String> = GUIDE
        .split("```toml")
        .skip(1)
        .filter_map(|rest| rest.split("```").next())
        .filter(|block| block.contains("[jobs.fleet]"))
        .map(str::to_owned)
        .collect();
    blocks.extend(
        CONFIG_RS
            .split("/// ```toml")
            .skip(1)
            .filter_map(|rest| rest.split("/// ```").next())
            .filter(|block| block.contains("[jobs.fleet]"))
            .map(|block| {
                block
                    .lines()
                    .map(|l| l.trim_start().trim_start_matches("///").trim_start())
                    .collect::<Vec<_>>()
                    .join("\n")
            }),
    );
    assert!(
        blocks.len() >= 2,
        "expected a [jobs.fleet] example in both docs/guide/jobs.md and the \
             JobFleetConfig rustdoc, found {} — either an example was removed or the \
             fence style changed (fix the extractor), but do not leave this test \
             silently checking nothing",
        blocks.len(),
    );

    for block in &blocks {
        let block = block.as_str();
        let table: toml::Table = toml::from_str(block).unwrap_or_else(|e| {
            panic!("documented [jobs.fleet] example is not valid TOML: {e}\n{block}")
        });
        // The app must accept it too, or the example fails boot under
        // `server.strict_config_enforce_all`.
        let fleet_value = table
            .get("jobs")
            .and_then(|j| j.get("fleet"))
            .cloned()
            .expect("block was selected for containing [jobs.fleet]");
        let _: autumn_web::config::JobFleetConfig = fleet_value.try_into().unwrap_or_else(|e| {
            panic!("documented [jobs.fleet] example is not valid config: {e}\n{block}")
        });

        let fleet = resolve_fleet_topology(Some(&table))
            .expect("a block containing [jobs.fleet] tiers declares a topology");
        let declared = resolve_declared_queues_from_sources(|_| None, Some(&table))
            .expect("docs example manifests are well-formed");
        let configured: Vec<String> = table
            .get("jobs")
            .and_then(|j| j.get("queues"))
            .and_then(toml::Value::as_table)
            .map(|q| q.keys().cloned().collect())
            .unwrap_or_default();
        // Read as the tier the example's first entry describes.
        let pin = fleet.tiers.first().cloned().unwrap_or_default();

        let result = check_queue_coverage_topology(
            &ProcessRole::Worker.into(),
            &configured,
            &pin,
            &declared,
            Some(&fleet),
            None,
        );
        assert_eq!(
            result.status,
            CheckStatus::Pass,
            "a [jobs.fleet] example in docs/guide/jobs.md fails `autumn doctor`: {:?}\n{block}",
            result.detail,
        );
    }
}

#[test]
fn topology_declared_gap_on_job_declared_queue_fails() {
    // Once the declared set is known, a job-declared queue no tier drains is a provable gap.
    let queues = vec!["default".to_string()];
    let declared = vec!["email".to_string()];
    let fleet = FleetTopology {
        // No tier pins `email`.
        tiers: vec![vec!["default".to_string()]],
        malformed: false,
        derived: false,
    };
    let result = check_queue_coverage_topology(
        &ProcessRole::Worker.into(),
        &queues,
        &["default".to_string()],
        &declared,
        Some(&fleet),
        None,
    );
    assert_eq!(result.status, CheckStatus::Fail, "{:?}", result.detail);
    assert!(result.detail.unwrap().contains("email"));
}

#[test]
fn topology_empty_tiers_stays_informational() {
    let queues = vec!["critical".to_string(), "bulk".to_string()];
    let fleet = FleetTopology {
        tiers: Vec::new(),
        malformed: false,
        derived: false,
    };
    let result = check_queue_coverage_topology(
        &ProcessRole::Worker.into(),
        &queues,
        &["critical".to_string()],
        &[],
        Some(&fleet),
        None,
    );
    assert_eq!(result.status, CheckStatus::Pass, "{:?}", result.detail);
}

#[test]
fn resolve_fleet_topology_reads_tiers_array() {
    let table: toml::Table =
        toml::from_str("[jobs.fleet]\ntiers = [[\"critical\"], [\"bulk\", \"default\"], []]\n")
            .expect("parse toml");
    let fleet = resolve_fleet_topology(Some(&table)).expect("topology declared");
    assert_eq!(
        fleet.tiers,
        vec![
            vec!["critical".to_string()],
            vec!["bulk".to_string(), "default".to_string()],
            Vec::<String>::new(),
        ]
    );
    assert!(fleet.has_unpinned_tier());
}

/// Anti-drift guard (#1623). `doctor` reads `[jobs.fleet]` out of the merged
/// raw TOML table (it needs profile-aware merging the typed loader doesn't
/// give it), while the app boots the same file through
/// `autumn_web::config::JobFleetConfig`. Two readers, one spelling: if either
/// side renames a key, the app rejects a topology doctor accepts (or the
/// reverse), and the AC6 hard-fail silently stops covering real deployments.
/// So parse one document both ways and require the same answer.
#[test]
fn doctor_and_app_agree_on_the_fleet_topology_spelling() {
    const DOC: &str = "[jobs.fleet]\n\
                           tiers = [[\"critical\"], [\"bulk\", \"default\"], []]\n\
                           manifest = \"target/autumn-jobs.toml\"\n\
                           declared_queues = [\"thumbnails\"]\n";

    let table: toml::Table = toml::from_str(DOC).expect("parse toml");
    let doctor_view = resolve_fleet_topology(Some(&table)).expect("topology declared");
    let app_view: autumn_web::config::JobFleetConfig = toml::from_str::<toml::Table>(DOC)
        .expect("parse toml")
        .get("jobs")
        .and_then(|j| j.get("fleet"))
        .cloned()
        .expect("jobs.fleet present")
        .try_into()
        .expect("app config accepts the same [jobs.fleet] doctor reads");

    assert_eq!(
        doctor_view.tiers, app_view.tiers,
        "doctor and the app must read the same `tiers` from one autumn.toml",
    );
    assert_eq!(
        resolve_declared_queues_from_sources(|_| None, Some(&table))
            .expect("docs example has a well-formed manifest"),
        app_view.declared_queues,
        "doctor and the app must read the same `declared_queues`",
    );
    assert_eq!(
        app_view.manifest.as_deref(),
        Some("target/autumn-jobs.toml"),
        "the app must accept the `manifest` key doctor resolves",
    );
}

/// A `tiers` that is present but is not a list of lists — most likely the
/// flat `tiers = ["critical"]`, since `jobs.pin` uses exactly that shape a
/// few lines above it in the same file — must not be read as "no topology
/// declared". Doing so silently switches the AC6 hard-fail back off: the
/// check falls through to the informational-only report and passes, and
/// nothing anywhere says coverage is no longer being enforced. The app
/// rejects the same input at boot, so a pre-deploy gate that passes it has
/// the ordering exactly backwards.
#[test]
fn a_malformed_tiers_fails_instead_of_silently_disabling_the_check() {
    // Every shape the app's typed `JobFleetConfig` rejects at boot.
    for doc in [
        // The flat shape `jobs.pin` uses a few lines above it.
        "[jobs.fleet]\ntiers = [\"critical\", \"bulk\"]\n",
        // A bare value instead of a list at all.
        "[jobs.fleet]\ntiers = \"critical\"\n",
        "[jobs.fleet]\ntiers = 3\n",
        // Mixed: one well-formed tier and one that is not.
        "[jobs.fleet]\ntiers = [[\"critical\"], \"bulk\"]\n",
        // A non-string queue name. Dropping it from `[[1]]` would leave an empty tier,
        // which means "drains everything" and passes unconditionally.
        "[jobs.fleet]\ntiers = [[1]]\n",
        "[jobs.fleet]\ntiers = [[\"critical\", 1]]\n",
        "[jobs.fleet]\ntiers = [[\"critical\"], [[\"bulk\"]]]\n",
    ] {
        let table: toml::Table = toml::from_str(doc).expect("parse toml");
        let fleet = resolve_fleet_topology(Some(&table)).unwrap_or_else(|| {
            panic!("a present-but-malformed tiers must be reported, not dropped: {doc}")
        });
        assert!(fleet.malformed, "{doc}");

        let result = check_queue_coverage_topology(
            &ProcessRole::Worker.into(),
            &["critical".to_string(), "bulk".to_string()],
            &["critical".to_string()],
            &[],
            Some(&fleet),
            None,
        );
        assert_eq!(
            result.status,
            CheckStatus::Fail,
            "{doc}: {:?}",
            result.detail
        );
        assert!(
            result.detail.unwrap_or_default().contains("list of lists"),
            "the failure must say what is wrong with the value: {doc}",
        );

        // The app refuses the same document, so both gates agree.
        let fleet_value = table
            .get("jobs")
            .and_then(|j| j.get("fleet"))
            .cloned()
            .expect("jobs.fleet present");
        let parsed: Result<autumn_web::config::JobFleetConfig, _> = fleet_value.try_into();
        assert!(
            parsed.is_err(),
            "the typed config must reject it too: {doc}"
        );
    }

    // An empty tier legitimately means "unpinned, drains everything", so a malformed tier
    // must never collapse into one.
    let unpinned = FleetTopology {
        tiers: vec![Vec::new()],
        malformed: false,
        derived: false,
    };
    assert!(unpinned.has_unpinned_tier());
    assert_eq!(
        check_queue_coverage_topology(
            &ProcessRole::Worker.into(),
            &["critical".to_string(), "bulk".to_string()],
            &[],
            &[],
            Some(&unpinned),
            None,
        )
        .status,
        CheckStatus::Pass,
        "an empty tier means 'drains everything' — so a malformed tier must never \
             be allowed to collapse into one",
    );

    // `[jobs.fleet]` itself not a table is the same class of mistake.
    let table: toml::Table = toml::from_str("[jobs]\nfleet = \"critical\"\n").expect("parse toml");
    let fleet = resolve_fleet_topology(Some(&table))
        .expect("a present-but-malformed [jobs.fleet] must be reported");
    assert!(fleet.malformed);

    // …while a genuinely absent section stays "nothing declared".
    let absent: toml::Table = toml::from_str("[jobs]\npin = [\"critical\"]\n").expect("parse toml");
    assert!(resolve_fleet_topology(Some(&absent)).is_none());
    let no_tiers: toml::Table =
        toml::from_str("[jobs.fleet]\ndeclared_queues = [\"a\"]\n").expect("parse toml");
    assert!(resolve_fleet_topology(Some(&no_tiers)).is_none());
}

#[test]
fn resolve_fleet_topology_absent_is_none() {
    let table: toml::Table =
        toml::from_str("[jobs]\nqueues = [\"critical\"]\n").expect("parse toml");
    assert!(resolve_fleet_topology(Some(&table)).is_none());
    // Present but empty tiers → still None (nothing declared).
    let empty: toml::Table = toml::from_str("[jobs.fleet]\ntiers = []\n").expect("parse toml");
    assert!(resolve_fleet_topology(Some(&empty)).is_none());
}

#[test]
fn resolve_declared_queues_reads_inline_list_and_manifest() {
    // Inline list.
    let inline: toml::Table = toml::from_str(
        "[jobs.fleet]\ntiers = [[\"default\"]]\ndeclared_queues = [\"email\", \"sms\"]\n",
    )
    .expect("parse toml");
    let declared = resolve_declared_queues_from_sources(|_| None, Some(&inline))
        .expect("inline list is well-formed");
    assert_eq!(declared, vec!["email".to_string(), "sms".to_string()]);

    // Emitted manifest takes precedence over the inline list.
    let with_manifest: toml::Table = toml::from_str(
        "[jobs.fleet]\nmanifest = \"target/jobs-manifest.toml\"\ndeclared_queues = [\"stale\"]\n",
    )
    .expect("parse toml");
    let declared_from_manifest = resolve_declared_queues_from_sources(
        |path| {
            (path == "target/jobs-manifest.toml")
                .then(|| "queues = [\"critical\", \"email\"]\n".to_string())
        },
        Some(&with_manifest),
    )
    .expect("well-formed manifest is authoritative");
    assert_eq!(
        declared_from_manifest,
        vec!["critical".to_string(), "email".to_string()]
    );

    // An empty manifest array means "no job-declared queues", so it wins over a stale
    // inline list instead of letting that list manufacture a coverage failure.
    let empty_manifest = resolve_declared_queues_from_sources(
        |path| (path == "target/jobs-manifest.toml").then(|| "queues = []\n".to_string()),
        Some(&with_manifest),
    )
    .expect("empty manifest is a real answer");
    assert!(
        empty_manifest.is_empty(),
        "an empty manifest must win over declared_queues, got {empty_manifest:?}",
    );

    // A manifest that genuinely says nothing DOES fall through: unreadable
    // file, unparseable TOML, or no `queues` array at all.
    for (label, read) in [
        ("unreadable", None::<String>),
        ("unparseable", Some("this is not toml =".to_string())),
        ("no queues key", Some("other = 1\n".to_string())),
    ] {
        let fell_through =
            resolve_declared_queues_from_sources(|_| read.clone(), Some(&with_manifest))
                .expect("a silent manifest falls through to the inline list");
        assert_eq!(
            fell_through,
            vec!["stale".to_string()],
            "a manifest that says nothing ({label}) must fall through to declared_queues",
        );
    }

    // No `[jobs.fleet]` → empty.
    let none: toml::Table =
        toml::from_str("[jobs]\nqueues = [\"critical\"]\n").expect("parse toml");
    assert!(
        resolve_declared_queues_from_sources(|_| None, Some(&none))
            .expect("absent section reads empty")
            .is_empty()
    );
}

/// #2419: a jobs manifest whose `queues` array carries a non-string element
/// is corrupt, not partially readable — doctor must fail loudly, naming the
/// manifest, instead of silently narrowing the declared set.
#[test]
fn resolve_declared_queues_rejects_a_manifest_with_non_string_queues() {
    let with_manifest: toml::Table = toml::from_str(
        "[jobs.fleet]\nmanifest = \"target/jobs-manifest.toml\"\ndeclared_queues = [\"stale\"]\n",
    )
    .expect("parse toml");

    for (label, manifest) in [
        (
            "non-string element",
            "queues = [\"critical\", \"thumbnails\", 1]\n",
        ),
        ("all non-string", "queues = [1]\n"),
        ("non-array queues", "queues = \"critical\"\n"),
    ] {
        let err = resolve_declared_queues_from_sources(
            |path| (path == "target/jobs-manifest.toml").then(|| manifest.to_string()),
            Some(&with_manifest),
        )
        .expect_err("a corrupt manifest must not be trusted");
        assert_eq!(
            err.manifest_path, "target/jobs-manifest.toml",
            "the failure must name the manifest ({label})"
        );
        assert!(
            !err.detail.is_empty(),
            "the failure must say what was wrong ({label})"
        );
    }
}

/// #2419: the issue's reproduction — a corrupt manifest must turn the
/// topology coverage check into a hard Fail, even on a topology that would
/// otherwise Pass.
#[test]
fn check_queue_coverage_topology_fails_on_corrupt_manifest() {
    let err = DeclaredQueuesManifestError {
        manifest_path: "target/jobs-manifest.toml".to_string(),
        detail: "`queues` is not an array of strings".to_string(),
    };
    let fleet = FleetTopology {
        // Every needed queue IS drained — the verdict must still Fail,
        // because the declared set is unreadable.
        tiers: vec![vec!["critical".to_string(), "thumbnails".to_string()]],
        malformed: false,
        derived: false,
    };
    let result = check_queue_coverage_topology(
        &ProcessRole::Worker.into(),
        &["critical".to_string()],
        &["critical".to_string()],
        &[],
        Some(&fleet),
        Some(&err),
    );
    assert_eq!(result.status, CheckStatus::Fail, "{:?}", result.detail);
    let detail = result.detail.expect("detail names the manifest");
    assert!(
        detail.contains("target/jobs-manifest.toml"),
        "the failure must name the manifest, got: {detail}"
    );
}

// ── Jobs manifest emit → consume loop (#1756) ──────────────────────────
//
// The manifest `autumn jobs manifest` emits (pinned by autumn-web's
// `jobs_manifest_renders_*` tests) is written to disk, read back through
// `[jobs.fleet] manifest = ...`, and drives the coverage verdict.

/// The exact bytes `render_jobs_manifest` emits for a `[jobs.queues] =
/// ["critical"]` app carrying one `#[job(queue = "email")]`.
const EMITTED_MANIFEST: &str = "queues = [\"critical\", \"email\"]\n";

#[test]
fn manifest_emit_consume_loop_fails_on_genuine_gap() {
    // The manifest surfaces the job-declared `email`, which no tier drains, so the check
    // fails and `--strict` exits 1.
    let temp = tempfile::tempdir().expect("temp dir");
    let manifest_path = temp.path().join("jobs-manifest.toml");
    std::fs::write(&manifest_path, EMITTED_MANIFEST).expect("write manifest");

    let table: toml::Table = toml::from_str(&format!(
            "[jobs]\nqueues = [\"critical\"]\n\n[jobs.fleet]\nmanifest = {path:?}\ntiers = [[\"critical\"]]\n",
            path = manifest_path.to_str().expect("utf8 path"),
        ))
        .expect("parse toml");

    let declared =
        resolve_declared_queues(Some(&table)).expect("the emitted manifest is well-formed");
    assert_eq!(
        declared,
        vec!["critical".to_string(), "email".to_string()],
        "the emitted manifest is the declared-queue source of truth"
    );

    let fleet = resolve_fleet_topology(Some(&table)).expect("topology declared");
    let result = check_queue_coverage_topology(
        &ProcessRole::Worker.into(),
        &["critical".to_string()],
        &["critical".to_string()],
        &declared,
        Some(&fleet),
        None,
    );
    assert_eq!(result.status, CheckStatus::Fail, "{:?}", result.detail);
    assert!(
        result.detail.unwrap().contains("email"),
        "the failure must name the manifest-surfaced uncovered queue"
    );
    let summary = Summary {
        passed: 0,
        warned: 0,
        failed: 1,
    };
    assert_eq!(exit_code(&summary, true), 1);
}

#[test]
fn manifest_emit_consume_loop_passes_on_full_coverage() {
    // A dedicated tier drains `email`, so coverage is total.
    let temp = tempfile::tempdir().expect("temp dir");
    let manifest_path = temp.path().join("jobs-manifest.toml");
    std::fs::write(&manifest_path, EMITTED_MANIFEST).expect("write manifest");

    let table: toml::Table = toml::from_str(&format!(
            "[jobs]\nqueues = [\"critical\"]\n\n[jobs.fleet]\nmanifest = {path:?}\ntiers = [[\"critical\"], [\"email\"]]\n",
            path = manifest_path.to_str().expect("utf8 path"),
        ))
        .expect("parse toml");

    let declared =
        resolve_declared_queues(Some(&table)).expect("the emitted manifest is well-formed");
    let fleet = resolve_fleet_topology(Some(&table)).expect("topology declared");
    let result = check_queue_coverage_topology(
        &ProcessRole::Worker.into(),
        &["critical".to_string()],
        &["critical".to_string()],
        &declared,
        Some(&fleet),
        None,
    );
    assert_eq!(result.status, CheckStatus::Pass, "{:?}", result.detail);
}

#[test]
fn resolve_queues_empty_pin_env_overrides_toml_pin() {
    // #2290: a present but empty `AUTUMN_JOBS__PIN` clears the pin, as at runtime, so doctor
    // must not fall back to the TOML `jobs.pin`.
    let table: toml::Table = toml::from_str("[jobs]\npin = [\"critical\"]\n").expect("parse");
    let (queues, pin) = resolve_queues_and_pin_from_sources(
        |key| (key == "AUTUMN_JOBS__PIN").then(String::new),
        Some(&table),
    );
    assert_eq!(queues, vec!["default"]);
    assert!(pin.is_empty(), "empty env pin must clear the TOML pin");
    let result = check_queue_coverage(&ProcessRole::Combined.into(), &queues, &pin);
    assert_eq!(result.status, CheckStatus::Pass);
    let summary = Summary {
        passed: 1,
        warned: 0,
        failed: 0,
    };
    assert_eq!(exit_code(&summary, true), 0);
}

#[test]
fn resolve_queues_and_pin_reads_array_queues_and_toml_pin() {
    let table: toml::Table =
        toml::from_str("[jobs]\nqueues = [\"critical\", \"low\"]\npin = [\"critical\"]\n")
            .expect("parse toml");
    let (queues, pin) = resolve_queues_and_pin_from_sources(|_| None, Some(&table));
    assert_eq!(queues, vec!["critical", "low"]);
    assert_eq!(pin, vec!["critical"]);
}

#[test]
fn resolve_queues_and_pin_reads_table_queue_names_and_env_pin() {
    let table: toml::Table =
        toml::from_str("[jobs.queues]\ncritical = 4\nlow = 1\n").expect("parse toml");
    let (mut queues, pin) = resolve_queues_and_pin_from_sources(
        |key| (key == "AUTUMN_JOBS__PIN").then(|| "critical, low".to_owned()),
        Some(&table),
    );
    queues.sort();
    assert_eq!(queues, vec!["critical", "low"]);
    // Env pin overrides (there is no TOML pin here).
    assert_eq!(pin, vec!["critical", "low"]);
}

#[test]
fn resolve_process_role_reads_backend_from_env() {
    let table: toml::Table = toml::from_str("role = \"web\"\n").expect("parse toml");
    let (role, backend) = resolve_process_role_and_backend_from_sources(
        |key| (key == "AUTUMN_JOBS__BACKEND").then(|| "postgres".to_owned()),
        Some(&table),
    );
    let role = role.expect("valid role");
    assert_eq!(role, ProcessRole::Web);
    assert_eq!(backend, "postgres");
}

/// #3541: an unknown `AUTUMN_ROLE` is an error, as at boot. It does not
/// fall back to the TOML role.
#[test]
fn resolve_process_role_rejects_unknown_env_value() {
    let table: toml::Table =
        toml::from_str("role = \"worker\"\n[jobs]\nbackend = \"local\"\n").expect("parse toml");
    let (role, backend) = resolve_process_role_and_backend_from_sources(
        |key| (key == "AUTUMN_ROLE").then(|| "workers".to_owned()),
        Some(&table),
    );
    let expected = "workers"
        .parse::<ProcessRole>()
        .expect_err("unknown")
        .to_string();
    let message = role.expect_err("unknown env role must fail");
    assert!(message.contains("AUTUMN_ROLE"), "{message}");
    assert!(message.contains(&expected), "{message}");
    assert_eq!(backend, "local");
}

/// #3541: a bad TOML `role` fails the same way the loader does.
#[test]
fn resolve_process_role_rejects_unknown_toml_value() {
    for source in ["role = \"wrker\"\n", "role = \"\"\n", "role = 5\n"] {
        let table: toml::Table = toml::from_str(source).expect("parse toml");
        let (role, _) = resolve_process_role_and_backend_from_sources(|_| None, Some(&table));
        let message = role.expect_err(source);
        assert!(message.starts_with("role: "), "{source}: {message}");
        assert!(
            toml::from_str::<autumn_web::config::AutumnConfig>(source)
                .map_err(|err| err.to_string())
                .and_then(|config| config.validate().map_err(|err| err.to_string()))
                .is_err(),
            "{source}"
        );
    }
}

/// #3541: doctor accepts the table form of `role`, as the loader does.
#[test]
fn resolve_process_role_accepts_table_form() {
    let source = "role = { web = {} }\n";
    let loaded: autumn_web::config::AutumnConfig =
        toml::from_str(source).expect("loader accepts the table form");
    let table: toml::Table = toml::from_str(source).expect("parse toml");
    let (role, _) = resolve_process_role_and_backend_from_sources(|_| None, Some(&table));
    let role = role.expect("table form");
    assert_eq!(role, loaded.resolve_role().expect("loader resolves"));
    assert_eq!(role, ProcessRole::Web);

    let table: toml::Table = toml::from_str("role = { wrker = {} }\n").expect("parse toml");
    let (role, _) = resolve_process_role_and_backend_from_sources(|_| None, Some(&table));
    assert!(role.expect_err("unknown").contains("\"wrker\""));
}

/// #3541: boot parses the TOML `role` first. A bad one fails even when
/// `AUTUMN_ROLE` is valid.
#[test]
fn resolve_process_role_rejects_bad_toml_role_under_valid_env() {
    let table: toml::Table = toml::from_str("role = \"wrker\"\n").expect("parse toml");
    let (role, _) = resolve_process_role_and_backend_from_sources(
        |key| (key == "AUTUMN_ROLE").then(|| "worker".to_owned()),
        Some(&table),
    );
    let message = role.expect_err("bad TOML role must fail");
    assert!(message.contains("\"wrker\""), "{message}");
}

/// #3541: doctor reads `AUTUMN_ROLE` from the env it is given. `run()`
/// gives it the `.env` overlay, as the app loader uses.
#[test]
fn resolve_process_role_reads_the_given_env() {
    let env = autumn_web::config::MockEnv::new()
        .with("AUTUMN_ROLE", "workers")
        .with("AUTUMN_JOBS__BACKEND", "postgres");
    let (role, backend) = resolve_process_role_and_backend(None, &env);
    assert!(role.expect_err("unknown").contains("\"workers\""));
    assert_eq!(backend, "postgres");

    let env = autumn_web::config::MockEnv::new().with("AUTUMN_ROLE", "server");
    let (role, _) = resolve_process_role_and_backend(None, &env);
    assert_eq!(role.expect("valid role"), ProcessRole::Web);
}

// ── Named roles (#3543) ──────────────────────────────────────────────

const ROLES_3543: &str = "[jobs]\nbackend = \"local\"\nqueues = [\"critical\", \"bulk\", \"default\"]\n\
         [roles.critical]\nbase = \"worker\"\npin = [\"critical\"]\nscheduler = false\n\
         [roles.bulk]\nbase = \"worker\"\npin = [\"bulk\"]\n\
         [roles.cron]\nbase = \"worker\"\npin = []\n\
         [roles.api]\nbase = \"web\"\n";

fn roles_table_3543(extra: &str) -> toml::Table {
    toml::from_str(&format!("{extra}{ROLES_3543}")).expect("parse toml")
}

#[test]
fn resolve_process_role_selects_a_named_role() {
    let table = roles_table_3543("role = \"critical\"\n");
    let (role, _) = resolve_process_role_and_backend_from_sources(|_| None, Some(&table));
    let role = role.expect("critical");
    assert_eq!(role.name(), "critical");
    assert_eq!(role.base(), ProcessRole::Worker);
    assert!(!role.capabilities().scheduler);

    let (role, _) = resolve_process_role_and_backend_from_sources(
        |key| (key == "AUTUMN_ROLE").then(|| "BULK".to_owned()),
        Some(&table),
    );
    assert_eq!(role.expect("bulk").name(), "bulk");
}

#[test]
fn resolve_process_role_rejects_an_undeclared_name() {
    let table = roles_table_3543("");
    let (role, _) = resolve_process_role_and_backend_from_sources(
        |key| (key == "AUTUMN_ROLE").then(|| "critcal".to_owned()),
        Some(&table),
    );
    let message = role.expect_err("undeclared");
    assert!(message.contains("AUTUMN_ROLE"), "{message}");
    assert!(message.contains("\"critcal\""), "{message}");
    assert!(message.contains("critical"), "{message}");
}

/// A bad preset fails the row, as it fails the boot.
#[test]
fn resolve_process_role_rejects_a_bad_preset() {
    for body in [
        "[roles.worker]\nbase = \"worker\"\n",
        "[roles.api]\nbase = \"web\"\nscheduler = true\n",
        "[roles.x]\nbase = \"worker\"\nschedular = false\n",
        "roles = 5\n",
    ] {
        let table: toml::Table = toml::from_str(body).expect("parse toml");
        let (role, _) = resolve_process_role_and_backend_from_sources(|_| None, Some(&table));
        let message = role.expect_err(body);
        assert!(
            message.starts_with("roles: ") || message.starts_with("[roles."),
            "{body}: {message}"
        );
        let mut config = toml::from_str::<autumn_web::config::AutumnConfig>(body);
        if let Ok(config) = config.as_mut() {
            assert!(config.validate().is_err(), "{body}");
        }
    }
}

#[test]
fn process_role_row_fails_for_named_split_role_on_local() {
    for name in ["critical", "api"] {
        let table = roles_table_3543(&format!("role = \"{name}\"\n"));
        let (role, backend) = resolve_process_role_and_backend_from_sources(|_| None, Some(&table));
        let result = check_process_role(&role, &backend, None);
        assert_eq!(result.status, CheckStatus::Fail, "{name}");
        let detail = result.detail.unwrap_or_default();
        assert!(detail.contains(&format!("role={name}")), "{detail}");
    }
}

/// `[jobs.fleet] tiers` is derived from `[roles.*]` when it is not set.
#[test]
fn strict_coverage_derives_the_fleet_from_roles() {
    let table = roles_table_3543("");
    let fleet = resolve_fleet_topology(Some(&table)).expect("derived topology");
    assert!(fleet.derived);
    assert_eq!(
        fleet.tiers,
        vec![vec!["bulk".to_owned()], vec!["critical".to_owned()]]
    );
    let (queues, pin) = resolve_queues_and_pin_from_sources(|_| None, Some(&table));
    let role = autumn_web::config::Role::from(ProcessRole::Combined);
    let result = check_queue_coverage_topology(&role, &queues, &pin, &[], Some(&fleet), None);
    // A plain built-in tier can drain the gap, so a derived gap warns.
    // `--strict` turns the warning into a failure.
    assert_eq!(result.status, CheckStatus::Warn, "{:?}", result.detail);
    let detail = result.detail.unwrap_or_default();
    assert!(detail.contains("default"), "{detail}");
    assert!(detail.contains("[roles.*]"), "{detail}");

    // A role that drains `default` closes the gap.
    let table = roles_table_3543("[roles.rest]\nbase = \"worker\"\npin = [\"default\"]\n");
    let fleet = resolve_fleet_topology(Some(&table)).expect("derived topology");
    let result = check_queue_coverage_topology(&role, &queues, &pin, &[], Some(&fleet), None);
    assert_eq!(result.status, CheckStatus::Pass, "{:?}", result.detail);
}

/// `[jobs.fleet]` with no `tiers`, or `tiers = []`, still derives.
#[test]
fn fleet_without_tiers_derives_from_roles() {
    for fleet in [
        "[jobs.fleet]\ndeclared_queues = [\"thumbnails\"]\n",
        "[jobs.fleet]\ntiers = []\n",
    ] {
        let table = roles_table_3543(fleet);
        let topology = resolve_fleet_topology(Some(&table)).expect(fleet);
        assert!(topology.derived, "{fleet}");
        assert_eq!(topology.tiers.len(), 2, "{fleet}");
    }
}

/// A derived tier without its own `pin` inherits the resolved `jobs.pin`,
/// env included.
#[test]
fn derived_tier_inherits_the_resolved_jobs_pin() {
    let table: toml::Table =
        toml::from_str("[roles.rest]\nbase = \"worker\"\n").expect("parse toml");
    let pin = vec!["bulk".to_owned()];
    let fleet = resolve_fleet_topology_with_pin(Some(&table), Some(&pin)).expect("derived");
    assert_eq!(fleet.tiers, vec![pin]);
    let fleet = resolve_fleet_topology(Some(&table)).expect("derived");
    assert_eq!(fleet.tiers, vec![Vec::<String>::new()]);
}

/// A `combined` preset that drains nothing counts as split.
#[test]
fn process_role_row_fails_for_a_non_draining_combined_preset() {
    let table: toml::Table =
        toml::from_str("role = \"api\"\n[roles.api]\nbase = \"combined\"\njob_workers = false\n")
            .expect("parse toml");
    let (role, backend) = resolve_process_role_and_backend_from_sources(|_| None, Some(&table));
    let result = check_process_role(&role, &backend, None);
    assert_eq!(result.status, CheckStatus::Fail);
    assert!(
        result
            .detail
            .unwrap_or_default()
            .contains("role=api (base combined)")
    );
}

#[test]
fn explicit_fleet_tiers_win_over_roles() {
    let table = roles_table_3543("[jobs.fleet]\ntiers = [[]]\n");
    let fleet = resolve_fleet_topology(Some(&table)).expect("declared topology");
    assert!(!fleet.derived);
    assert_eq!(fleet.tiers, vec![Vec::<String>::new()]);
}

/// Roles with no job workers derive no topology.
#[test]
fn roles_without_job_workers_derive_no_topology() {
    let table: toml::Table =
        toml::from_str("[roles.api]\nbase = \"web\"\n[roles.cron]\nbase = \"worker\"\npin = []\n")
            .expect("parse toml");
    assert!(resolve_fleet_topology(Some(&table)).is_none());
}

/// The per-process report uses the preset pin of the selected role.
#[test]
fn queue_coverage_uses_the_named_role_pin() {
    let table = roles_table_3543("role = \"critical\"\n");
    let (role, _) = resolve_process_role_and_backend_from_sources(|_| None, Some(&table));
    let role = role.expect("critical");
    let result = check_queue_coverage(&role, &["critical".into(), "bulk".into()], &[]);
    let detail = result.detail.unwrap_or_default();
    assert!(
        detail.contains("does not claim configured queue(s): bulk"),
        "{detail}"
    );

    let table = roles_table_3543("role = \"cron\"\n");
    let (role, _) = resolve_process_role_and_backend_from_sources(|_| None, Some(&table));
    let result = check_queue_coverage(&role.expect("cron"), &["bulk".into()], &[]);
    assert!(
        result
            .detail
            .unwrap_or_default()
            .contains("runs no job workers")
    );
}

/// #3541: a blank `AUTUMN_ROLE=` is unset. The TOML role applies.
#[test]
fn resolve_process_role_treats_blank_env_as_unset() {
    let table: toml::Table = toml::from_str("role = \"web\"\n").expect("parse toml");
    for value in ["", "  "] {
        let (role, _) = resolve_process_role_and_backend_from_sources(
            |key| (key == "AUTUMN_ROLE").then(|| value.to_owned()),
            Some(&table),
        );
        assert_eq!(role.expect("blank is unset"), ProcessRole::Web, "{value:?}");
    }
    let (role, _) = resolve_process_role_and_backend_from_sources(
        |key| (key == "AUTUMN_ROLE").then(|| "jobs".to_owned()),
        Some(&table),
    );
    assert_eq!(role.expect("jobs"), ProcessRole::Worker);
}

/// #3541: the `process_role_backend` row fails on an unknown role.
#[test]
fn process_role_check_fails_on_unknown_role() {
    let (role, backend) = resolve_process_role_and_backend_from_sources(
        |key| (key == "AUTUMN_ROLE").then(|| "workers".to_owned()),
        None,
    );
    let result = check_process_role(&role, &backend, None);
    assert_eq!(result.name, "process_role_backend");
    assert_eq!(result.status, CheckStatus::Fail);
    let detail = result.detail.unwrap_or_default();
    assert!(detail.contains("\"workers\""), "{detail}");
    assert!(result.hint.is_some());

    // A valid role still runs the split-topology check.
    let result = check_process_role(&Ok(ProcessRole::Worker.into()), "local", None);
    assert_eq!(result.status, CheckStatus::Fail);
    assert!(result.detail.unwrap_or_default().contains("worker"));
    let result = check_process_role(&Ok(ProcessRole::Combined.into()), "local", None);
    assert_eq!(result.status, CheckStatus::Pass);
}

// ── Route groups (#3544) ─────────────────────────────────────────────

const GROUPS_3544: &str = r#"
[route_groups]
declared = ["marketing", "service", "app"]

[roles.marketing]
base = "web"
mount = ["marketing"]

[roles.service]
base = "web"
mount = ["service"]
"#;

fn groups_table_3544(extra: &str) -> toml::Table {
    toml::from_str(&format!("{GROUPS_3544}{extra}")).expect("parse toml")
}

const MANIFEST_ROLES_TOML: &str = "[roles.marketing]\nbase = \"web\"\n";

fn manifest_roles_row(toml_text: &str, files: &[(&str, &str)]) -> CheckResult {
    let table: toml::Table = toml::from_str(toml_text).expect("parse toml");
    let files: Vec<(String, String)> = files
        .iter()
        .map(|(n, t)| ((*n).to_owned(), (*t).to_owned()))
        .collect();
    check_manifest_roles(Some(&table), &files)
}

const HELM_VALUES_ROLES: &str = "# comment\nroles:\n  web:\n    enabled: true\n    \
        servesHttp: true\n    ingress:\n      hosts: []\n  marketing:\n    servesHttp: true\n\
        \nimage:\n  repository: x\n";

#[test]
fn helm_value_roles_reads_the_top_level_roles_keys() {
    assert_eq!(
        helm_value_roles(HELM_VALUES_ROLES),
        [
            ("web".to_owned(), Some(true)),
            ("marketing".to_owned(), Some(true))
        ]
    );
    assert!(helm_value_roles("image:\n  roles: x\n").is_empty());
}

#[test]
fn autumn_role_values_reads_every_manifest_shape() {
    let kustomize = "env:\n  - name: AUTUMN_ROLE\n    value: worker\n  - name: X\n    value: y\n";
    assert_eq!(autumn_role_values(kustomize), ["worker"]);
    let fly = "[processes]\n  web = \"env AUTUMN_ROLE=web /usr/local/bin/app\"\n";
    assert_eq!(autumn_role_values(fly), ["web"]);
    let compose = "    environment:\n      AUTUMN_ROLE: \"worker\"\n      - AUTUMN_ROLE=web\n";
    assert_eq!(autumn_role_values(compose), ["worker", "web"]);
    let helm = "        - name: AUTUMN_ROLE\n          value: {{ .name | quote }}\n";
    assert!(
        autumn_role_values(helm).is_empty(),
        "a templated value is skipped"
    );
}

#[test]
fn manifest_roles_passes_declared_roles() {
    let row = manifest_roles_row(
        MANIFEST_ROLES_TOML,
        &[
            ("deploy/helm/values.yaml", HELM_VALUES_ROLES),
            (
                "fly.toml",
                "  worker = \"env AUTUMN_ROLE=worker /usr/local/bin/app\"\n",
            ),
        ],
    );
    assert_eq!(row.name, "manifest_roles");
    assert_eq!(row.status, CheckStatus::Pass, "{:?}", row.detail);
}

#[test]
fn manifest_roles_warns_on_an_undeclared_role() {
    let row = manifest_roles_row(
        "",
        &[
            ("deploy/helm/values.yaml", HELM_VALUES_ROLES),
            (
                "deploy/kustomize/components/critical/deployment.yaml",
                "        - name: AUTUMN_ROLE\n          value: critical\n",
            ),
        ],
    );
    assert_eq!(row.status, CheckStatus::Warn, "{:?}", row.detail);
    let detail = row.detail.unwrap_or_default();
    assert!(
        detail.contains("\"marketing\" (deploy/helm/values.yaml)"),
        "{detail}"
    );
    assert!(
        detail.contains("\"critical\" (deploy/kustomize/components/critical/deployment.yaml)"),
        "{detail}"
    );
    assert!(!detail.contains("\"web\""), "{detail}");
    assert!(row.hint.is_some());
}

#[test]
fn manifest_roles_warns_on_an_undeclared_deploy_group_role() {
    let row = manifest_roles_row(
        "[[deploy.groups]]\nrole = \"critical\"\nhosts = [\"a\"]\n",
        &[],
    );
    assert_eq!(row.status, CheckStatus::Warn, "{:?}", row.detail);
    assert!(row.detail.unwrap_or_default().contains("[[deploy.groups]]"));
}

#[test]
fn manifest_roles_warns_when_serves_http_does_not_match_the_base() {
    let values = "roles:\n  worker:\n    servesHttp: true\n";
    let row = manifest_roles_row("", &[("deploy/helm/values.yaml", values)]);
    assert_eq!(row.status, CheckStatus::Warn, "{:?}", row.detail);
    assert!(row.detail.unwrap_or_default().contains("servesHttp"));
}

#[test]
fn manifest_role_scanners_skip_comments_and_off_roles() {
    let values = "\u{feff}roles:   # one per role\n    web:  # main\n      servesHttp: true # yes\n    \
                      old:\n      enabled: false\n";
    assert_eq!(helm_value_roles(values), [("web".to_owned(), Some(true))]);
    let compose = "# AUTUMN_ROLE=old\n  AUTUMN_ROLE: worker  # tier\n  MY_AUTUMN_ROLE=x\n";
    assert_eq!(autumn_role_values(compose), ["worker"]);
    let fly_env = "[env]\n  AUTUMN_ROLE = \"worker\"\n";
    assert_eq!(autumn_role_values(fly_env), ["worker"]);
}

#[test]
fn a_disabled_role_keeps_its_own_fields() {
    let values = "roles:\n  web:\n    enabled: true\n    servesHttp: true\n  worker:\n    \
                      enabled: false\n    servesHttp: false\n  critical:\n    servesHttp: false\n";
    assert_eq!(
        helm_value_roles(values),
        [
            ("web".to_owned(), Some(true)),
            ("critical".to_owned(), Some(false))
        ]
    );
}

#[test]
fn manifest_roles_warns_on_a_split_group_role_on_the_local_backend() {
    let row = manifest_roles_row(
        "[[deploy.groups]]\nrole = \"worker\"\nhosts = [\"a\"]\n",
        &[],
    );
    assert_eq!(row.status, CheckStatus::Warn, "{:?}", row.detail);
    assert!(row.detail.unwrap_or_default().contains("local"));
    let row = manifest_roles_row(
        "[jobs]\nbackend = \"postgres\"\n[[deploy.groups]]\nrole = \"worker\"\nhosts = [\"a\"]\n",
        &[],
    );
    assert_eq!(row.status, CheckStatus::Pass, "{:?}", row.detail);
}

/// A component that the base no longer lists is not deployed, so its
/// role is not checked.
#[test]
fn manifest_role_walk_skips_components_the_base_does_not_list() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("deploy/kustomize");
    for role in ["web", "old"] {
        let component = root.join("components").join(role);
        std::fs::create_dir_all(&component).unwrap();
        std::fs::write(
            component.join("deployment.yaml"),
            format!("- name: AUTUMN_ROLE\n  value: {role}\n"),
        )
        .unwrap();
    }
    std::fs::create_dir_all(root.join("base")).unwrap();
    std::fs::write(
        root.join("base/kustomization.yaml"),
        "components:\n  - ../components/web # main\nimages: []\n",
    )
    .unwrap();
    let files = read_manifest_role_files(dir.path());
    let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    assert!(
        names.contains(&"deploy/kustomize/components/web/deployment.yaml"),
        "{names:?}"
    );
    assert!(
        !names.iter().any(|n| n.contains("components/old")),
        "{names:?}"
    );
    assert!(
        names.contains(&"deploy/kustomize/base/kustomization.yaml"),
        "{names:?}"
    );
}

#[cfg(unix)]
#[test]
fn manifest_role_walk_survives_a_link_loop() {
    let dir = tempfile::tempdir().unwrap();
    let kustomize = dir.path().join("deploy/kustomize/base");
    std::fs::create_dir_all(&kustomize).unwrap();
    std::os::unix::fs::symlink(dir.path().join("deploy"), kustomize.join("loop")).unwrap();
    std::fs::write(
        kustomize.join("d.yaml"),
        "- name: AUTUMN_ROLE\n  value: web\n",
    )
    .unwrap();
    let files = read_manifest_role_files(dir.path());
    assert_eq!(files.len(), 1, "{files:?}");
}

#[test]
fn manifest_roles_passes_with_no_manifests() {
    let row = manifest_roles_row("", &[]);
    assert_eq!(row.status, CheckStatus::Pass, "{:?}", row.detail);
}

#[test]
fn manifest_roles_reads_the_generated_golden_output() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden/release/kubernetes-roles");
    let files = read_manifest_role_files(&root);
    assert!(
        files.iter().any(|(n, _)| n == "deploy/helm/values.yaml"),
        "{files:?}"
    );
    assert!(
        files
            .iter()
            .any(|(n, _)| n == "deploy/kustomize/components/worker/deployment.yaml"),
        "{files:?}"
    );
    let declared = "[roles.marketing]\nbase = \"web\"\nmount = [\"marketing\"]\n";
    let table: toml::Table = toml::from_str(declared).unwrap();
    let row = check_manifest_roles(Some(&table), &files);
    assert_eq!(row.status, CheckStatus::Pass, "{:?}", row.detail);
    let row = check_manifest_roles(None, &files);
    assert_eq!(row.status, CheckStatus::Warn, "{:?}", row.detail);
}

#[test]
fn route_group_mounts_warns_for_a_group_no_role_mounts() {
    let table = groups_table_3544("");
    let row = check_route_group_mounts(Some(&table), |_| None);
    assert_eq!(row.name, "route_group_mounts");
    assert_eq!(row.status, CheckStatus::Warn, "{:?}", row.detail);
    let detail = row.detail.clone().unwrap_or_default();
    assert!(detail.contains("\"app\""), "{detail}");
    assert!(!detail.contains("\"marketing\""), "{detail}");
    assert!(row.hint.is_some());
    // `--strict` turns the warning into a failure.
    let summary = compute_summary(&[row]);
    assert_eq!(exit_code(&summary, true), 1);
    assert_eq!(exit_code(&summary, false), 0);
}

#[test]
fn route_group_mounts_passes_when_every_group_is_mounted() {
    let table = groups_table_3544("[roles.core]\nbase = \"combined\"\nmount = [\"app\"]\n");
    let row = check_route_group_mounts(Some(&table), |_| None);
    assert_eq!(row.status, CheckStatus::Pass, "{:?}", row.detail);
    // A preset without `mount` mounts every group.
    let table = groups_table_3544("[roles.api]\nbase = \"web\"\n");
    let row = check_route_group_mounts(Some(&table), |_| None);
    assert_eq!(row.status, CheckStatus::Pass, "{:?}", row.detail);
}

#[test]
fn route_group_mounts_reads_groups_from_the_routes_manifest() {
    let table: toml::Table = toml::from_str(
        "[route_groups]\nmanifest = \"routes.json\"\n\
             [roles.marketing]\nbase = \"web\"\nmount = [\"marketing\"]\n",
    )
    .expect("parse");
    let manifest = r#"[
            {"method": "GET", "path": "/landing", "handler": "landing", "source": "user", "middleware": [], "group": "marketing"},
            {"method": "GET", "path": "/desk", "handler": "desk", "source": "user", "middleware": [], "group": "service"},
            {"method": "GET", "path": "/live", "handler": "live", "source": "framework", "middleware": []}
        ]"#;
    let row = check_route_group_mounts(Some(&table), |path| {
        (path == "routes.json").then(|| manifest.to_owned())
    });
    assert_eq!(row.status, CheckStatus::Warn, "{:?}", row.detail);
    let detail = row.detail.unwrap_or_default();
    assert!(detail.contains("\"service\""), "{detail}");

    // A corrupt manifest fails loudly.
    let row = check_route_group_mounts(Some(&table), |_| Some("not json".to_owned()));
    assert_eq!(row.status, CheckStatus::Fail, "{:?}", row.detail);
}

/// A manifest path with no file, or a manifest with no `group` key, does
/// not turn the check off: the row warns, so `--strict` fails.
#[test]
fn route_group_mounts_warns_for_a_missing_or_groupless_manifest() {
    let table: toml::Table = toml::from_str(
        "[route_groups]\nmanifest = \"routes.json\"\ndeclared = [\"marketing\"]\n\
             [roles.marketing]\nbase = \"web\"\nmount = [\"marketing\"]\n",
    )
    .expect("parse");
    let row = check_route_group_mounts(Some(&table), |_| None);
    assert_eq!(row.status, CheckStatus::Warn, "{:?}", row.detail);
    assert!(row.detail.unwrap_or_default().contains("is not there"));

    let old_dump =
        r#"[{"method": "GET", "path": "/x", "handler": "x", "source": "user", "middleware": []}]"#;
    let row = check_route_group_mounts(Some(&table), |_| Some(old_dump.to_owned()));
    assert_eq!(row.status, CheckStatus::Warn, "{:?}", row.detail);
    assert!(
        row.detail
            .unwrap_or_default()
            .contains("names no route group")
    );
}

/// `run()` pushes the `route_group_mounts` row.
#[test]
fn doctor_run_registers_route_group_mounts() {
    let source = include_str!("runner.rs");
    let run = source.find("pub fn run(opts").expect("run exists");
    let end = run + source[run..].find("fn run_doctor_tasks").expect("tasks fn");
    assert!(
        source[run..end].contains("check_route_group_mounts(Some(&route_groups_toml)"),
        "doctor run() must push the route_group_mounts row"
    );
}

#[test]
fn route_group_mounts_passes_when_nothing_is_narrowed() {
    // No preset sets `mount`: every HTTP role serves every group.
    let table: toml::Table =
        toml::from_str("[route_groups]\ndeclared = [\"marketing\"]\n[roles.api]\nbase = \"web\"\n")
            .expect("parse");
    assert_eq!(
        check_route_group_mounts(Some(&table), |_| None).status,
        CheckStatus::Pass
    );
    // `mount` is set, but no group is declared: nothing to compare.
    let table: toml::Table =
        toml::from_str("[roles.m]\nbase = \"web\"\nmount = [\"marketing\"]\n").expect("parse");
    let row = check_route_group_mounts(Some(&table), |_| None);
    assert_eq!(row.status, CheckStatus::Pass);
    assert!(
        row.detail.unwrap_or_default().contains("[route_groups]"),
        "the row says how to turn the check on"
    );
    assert_eq!(
        check_route_group_mounts(None, |_| None).status,
        CheckStatus::Pass
    );
}

#[test]
fn database_topology_parses_latest_applied_migration_version() {
    let output = r"
            [X] 20260509000000_create_widgets
            [ ] 20260510000000_add_widget_index
            [X] 20260508000000_create_users
        ";

    assert_eq!(
        parse_latest_applied_migration_version(output).as_deref(),
        Some("20260509000000_create_widgets")
    );
}

#[test]
fn database_topology_connectivity_names_role_without_credentials() {
    let result = check_db_role_connectivity(
        "primary",
        "postgres://user:secret@db:5432/app",
        |host, port| {
            assert_eq!(host, "db");
            assert_eq!(port, 5432);
            false
        },
        false,
    );

    assert_eq!(result.status, CheckStatus::Fail);
    let detail = result.detail.unwrap_or_default();
    assert!(detail.contains("primary"));
    assert!(detail.contains("db:5432"));
    assert!(!detail.contains("user"));
    assert!(!detail.contains("secret"));
}

/// `SQLite` foundation (issue #1614): a bootable single-role `sqlite://`
/// primary is valid, so the connectivity check must Pass and never nudge the
/// user to "use postgres://" nor Fail on an unreachable host (there is no
/// host).
#[test]
fn db_connectivity_sqlite_target_passes_without_postgres_hint() {
    for url in ["sqlite://app.db", "sqlite:data/app.db", "file:app.db"] {
        let result = check_db_role_connectivity(
            "primary",
            url,
            |_, _| panic!("SQLite target must not attempt TCP reachability"),
            true,
        );
        assert_eq!(result.status, CheckStatus::Pass, "url={url}");
        let detail = result.detail.unwrap_or_default();
        assert!(detail.contains("SQLite"), "detail={detail}");
        assert!(
            result.hint.is_none(),
            "SQLite target must not emit a postgres:// hint (url={url})"
        );
    }
}

/// A Postgres target keeps the historical behavior — the `SQLite`
/// short-circuit must not swallow a real connectivity failure.
#[test]
fn db_connectivity_postgres_target_still_evaluated() {
    let result =
        check_db_role_connectivity("primary", "postgres://db:5432/app", |_, _| false, false);
    assert_eq!(result.status, CheckStatus::Fail);
}

/// Finding F19: `doctor` must agree with `DatabaseConfig::validate`, which
/// rejects any config that pairs `SQLite` with a read replica or mixes
/// backends. A `sqlite://` target that is NOT the bootable lone primary must
/// Fail (not blanket-Pass), so `doctor --strict` cannot greenlight a config
/// that cannot boot.
#[test]
fn db_connectivity_sqlite_replica_or_mixed_backend_fails() {
    // A SQLite replica is never bootable (read replicas require postgres).
    let replica = check_db_role_connectivity(
        "replica",
        "sqlite://replica.db",
        |_, _| panic!("SQLite target must not attempt TCP reachability"),
        false,
    );
    assert_eq!(replica.status, CheckStatus::Fail);
    let detail = replica.detail.unwrap_or_default();
    assert!(detail.contains("replica"), "detail={detail}");
    assert!(detail.contains("same backend"), "detail={detail}");

    // A SQLite primary is not bootable when a replica is configured.
    let primary = check_db_role_connectivity(
        "primary",
        "sqlite://app.db",
        |_, _| panic!("SQLite target must not attempt TCP reachability"),
        false,
    );
    assert_eq!(primary.status, CheckStatus::Fail);
}

/// Finding F19: the bootability rule mirrors
/// `DatabaseConfig::validate_backend_consistency` for the primary/replica
/// topology — a `sqlite://` primary boots only as the single database role.
#[test]
fn sqlite_primary_bootable_only_as_single_role() {
    // Signature: (legacy_url, primary_url, replica_url, has_shards).
    assert!(sqlite_primary_target_is_bootable(
        None,
        Some("sqlite://app.db"),
        None,
        false
    ));
    // SQLite primary + any replica → not bootable (replicas need postgres).
    assert!(!sqlite_primary_target_is_bootable(
        None,
        Some("sqlite://app.db"),
        Some("postgres://db:5432/app"),
        false
    ));
    assert!(!sqlite_primary_target_is_bootable(
        None,
        Some("sqlite://app.db"),
        Some("sqlite://replica.db"),
        false
    ));
    // Postgres primary (even with a SQLite replica) is never gated by this
    // SQLite-only helper — the replica's own check handles the mismatch.
    assert!(!sqlite_primary_target_is_bootable(
        None,
        Some("postgres://db:5432/app"),
        Some("sqlite://replica.db"),
        false
    ));
    // All-postgres is untouched by the SQLite gate.
    assert!(!sqlite_primary_target_is_bootable(
        None,
        Some("postgres://db:5432/app"),
        Some("postgres://replica:5432/app"),
        false
    ));
}

/// Finding F23: the bootability rule must also mirror the shard clause of
/// `DatabaseConfig::validate_backend_consistency` — a `sqlite://` primary with
/// any `[[database.shards]]` is rejected at boot (database shards require the
/// postgres backend), so doctor must Fail it rather than skip the Postgres
/// probes. A lone `SQLite` primary with no replica and no shards still Passes.
#[test]
fn sqlite_primary_with_shards_is_not_bootable() {
    // Signature: (legacy_url, primary_url, replica_url, has_shards).
    // SQLite primary + shards → not bootable (shards need postgres).
    assert!(!sqlite_primary_target_is_bootable(
        None,
        Some("sqlite://app.db"),
        None,
        true
    ));
    // Replica AND shards together are likewise not bootable.
    assert!(!sqlite_primary_target_is_bootable(
        None,
        Some("sqlite://app.db"),
        Some("sqlite://replica.db"),
        true
    ));
    // Lone SQLite primary (no replica, no shards) stays bootable.
    assert!(sqlite_primary_target_is_bootable(
        None,
        Some("sqlite://app.db"),
        None,
        false
    ));
}

/// Finding F26: the bootability decision must also mirror the legacy
/// `database.url` clause of the backend-consistency rule. A config with
/// `primary_url = "sqlite://…"` while the legacy `database.url` stays
/// `postgres://…` is a mixed-backend topology `DatabaseConfig::validate`
/// rejects at boot; doctor collapses to the effective (`SQLite`) primary, so
/// without threading the legacy URL it would greenlight a config the app
/// refuses to load. Delegating to `database_backend_consistency` fixes this.
#[test]
fn sqlite_primary_with_mismatched_legacy_url_is_not_bootable() {
    // Signature: (legacy_url, primary_url, replica_url, has_shards).
    // SQLite primary + Postgres legacy url → mixed backends, NOT bootable.
    assert!(!sqlite_primary_target_is_bootable(
        Some("postgres://db:5432/app"),
        Some("sqlite://app.db"),
        None,
        false
    ));
    // A redundant sqlite:// legacy url of the same backend is not a mismatch.
    assert!(sqlite_primary_target_is_bootable(
        Some("sqlite://app.db"),
        Some("sqlite://app.db"),
        None,
        false
    ));
    // A lone sqlite:// primary stays bootable.
    assert!(sqlite_primary_target_is_bootable(
        None,
        Some("sqlite://app.db"),
        None,
        false
    ));
}

/// Finding F26, end-to-end through the doctor connectivity check: with the
/// effective primary resolving to `sqlite://` but the legacy `database.url`
/// naming Postgres, the `SQLite` Pass must be withheld and `check_db_connectivity`
/// must Fail, matching what `DatabaseConfig::validate` does at boot.
#[test]
fn sqlite_primary_with_mismatched_legacy_url_connectivity_fails() {
    let bootable = sqlite_primary_target_is_bootable(
        Some("postgres://db:5432/app"),
        Some("sqlite://app.db"),
        None,
        false,
    );
    assert!(!bootable, "mismatched legacy url must not be bootable");
    let r = check_db_connectivity("sqlite://app.db", bootable);
    assert_eq!(r.status, CheckStatus::Fail);
    // Boot rejects the same config, naming the mismatched legacy role and backend.
    assert_eq!(
        autumn_web::config::database_backend_consistency(
            Some("postgres://db:5432/app"),
            Some("sqlite://app.db"),
            None,
            false,
        ),
        Err(
            "database.url does not match the primary database backend (sqlite); \
                 every configured database role must use the same backend"
                .to_owned()
        )
    );
}

/// Finding F27: the backend-consistency check is UNCONDITIONAL — it must Fail
/// a mismatched config whatever the effective primary backend, so a reachable
/// Postgres primary can't greenlight `doctor --strict` for a config
/// `DatabaseConfig::validate` rejects at boot. This is the mirror image of F26.
#[test]
fn backend_consistency_check_catches_mismatch_for_any_primary() {
    // Signature: (legacy_url, primary_url, replica_url, has_shards).

    // Postgres primary + SQLite legacy `database.url`. The SQLite-only bootability gate
    // never fires for a Postgres primary, so only this check catches it.
    let r = check_database_backend_consistency(
        Some("sqlite://app.db"),
        Some("postgres://db:5432/app"),
        None,
        false,
    );
    assert_eq!(
        r.status,
        CheckStatus::Fail,
        "F27: pg primary + sqlite legacy"
    );
    assert!(
        r.detail.unwrap_or_default().contains("backend"),
        "the FAIL detail must explain the backend mismatch"
    );

    // Mirror image: SQLite primary + Postgres legacy `database.url`.
    let r = check_database_backend_consistency(
        Some("postgres://db:5432/app"),
        Some("sqlite://app.db"),
        None,
        false,
    );
    assert_eq!(
        r.status,
        CheckStatus::Fail,
        "F26: sqlite primary + pg legacy"
    );

    // Replica mismatch: Postgres primary + SQLite replica → Fail.
    let r = check_database_backend_consistency(
        None,
        Some("postgres://db:5432/app"),
        Some("sqlite://replica.db"),
        false,
    );
    assert_eq!(r.status, CheckStatus::Fail, "pg primary + sqlite replica");

    // Shard mismatch: SQLite primary + shards → Fail.
    let r = check_database_backend_consistency(None, Some("sqlite://app.db"), None, true);
    assert_eq!(r.status, CheckStatus::Fail, "sqlite primary + shards");

    // Clean all-Postgres (primary + replica, no mismatch) → Pass.
    let r = check_database_backend_consistency(
        None,
        Some("postgres://db:5432/app"),
        Some("postgres://replica:5432/app"),
        false,
    );
    assert_eq!(r.status, CheckStatus::Pass, "clean all-postgres");

    // Clean single SQLite primary (no legacy/replica/shards) → Pass.
    let r = check_database_backend_consistency(None, Some("sqlite://app.db"), None, false);
    assert_eq!(r.status, CheckStatus::Pass, "clean single sqlite");

    // A redundant same-backend legacy `database.url` alongside the primary is
    // consistent → Pass (both directions).
    let r = check_database_backend_consistency(
        Some("postgres://db:5432/app"),
        Some("postgres://db:5432/app"),
        None,
        false,
    );
    assert_eq!(
        r.status,
        CheckStatus::Pass,
        "redundant pg legacy == pg primary"
    );
}

/// Finding F23: `check_db_connectivity` must Fail (not Pass) for a `SQLite`
/// primary that is not bootable because shards are present, mirroring
/// `validate_backend_consistency`. The Fail detail names shards as a
/// postgres-only topology so the operator sees why the config cannot boot.
#[test]
fn sqlite_primary_with_shards_connectivity_fails_and_cites_shards() {
    let r = check_db_connectivity("sqlite://app.db", false);
    assert_eq!(r.status, CheckStatus::Fail);
    let detail = r.detail.unwrap_or_default();
    assert!(detail.contains("shards"), "detail={detail}");
}

/// The pg-client-tools check must not warn about missing
/// `pg_dump`/`pg_restore` on a `SQLite` app (#1614), and since #1909 it must
/// not defer either: backup/restore are wired, in-process, so the Pass says
/// the tools are not needed and offers no follow-up hint.
#[test]
fn pg_client_tools_sqlite_variant_passes_on_the_merits() {
    let r = check_pg_client_tools_sqlite();
    assert_eq!(r.status, CheckStatus::Pass);
    assert_eq!(r.hint, None, "a working path needs no tracking-issue hint");
    let detail = r.detail.unwrap_or_default();
    assert!(
        detail.contains("in-process") && !detail.contains("1909"),
        "the detail must state the working mechanism, not a deferral: {detail}"
    );
    assert!(!detail.contains("not required for"), "{detail}");
}

/// `SQLite` foundation (issue #1614), finding F20: the pending-migration
/// probe must not shell out to `diesel migration pending` or emit the
/// Postgres `diesel_cli --features postgres` install hint on a `SQLite` app.
/// The `SQLite` variant Passes with an honest deferred note citing #1906
/// rather than silently claiming migrations are up to date.
#[test]
fn pending_migrations_sqlite_variant_passes_and_cites_1906() {
    let r = check_pending_migrations_sqlite();
    assert_eq!(r.status, CheckStatus::Pass);
    let detail = r.detail.unwrap_or_default();
    assert!(
        detail.contains("not yet wired"),
        "detail must be an honest deferred note, got {detail:?}"
    );
    assert!(
        !detail.to_lowercase().contains("no pending"),
        "must not claim migrations are up to date, got {detail:?}"
    );
    assert!(r.hint.unwrap_or_default().contains("1906"));
}

/// Finding F21: doctor must resolve its database topology from the MERGED
/// active-profile config, not the raw top-level `autumn.toml`. A `sqlite://`
/// primary supplied ONLY under `[profile.prod.database]` (active via
/// `AUTUMN_ENV=prod`) must be detected as the `SQLite` target — otherwise the
/// `pg_dump`/`pg_restore` + pending-migration probes run against a Postgres
/// assumption. Mirrors `tls_section_in_manifest_dir_config_is_detected`:
/// builds the merged table from a temp dir (no process-env mutation) and
/// feeds `resolve_database_topology_from_sources` the way `run()` does.
#[test]
fn sqlite_primary_in_active_profile_is_detected_as_sqlite() {
    use autumn_web::config::DatabaseBackend;
    let dir = tempfile::tempdir().unwrap();
    // The URL lives only under the prod profile, so a raw-table lookup would miss it.
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[profile.prod.database]\nprimary_url = \"sqlite://app.db\"\n",
    )
    .unwrap();

    let base = dir.path().to_path_buf();
    let merged = get_merged_toml_table_runtime_with("prod", "prod", move |f| base.join(f));
    // Env returns nothing, so the URL must come from the merged profile table.
    let topology = resolve_database_topology_from_sources(|_| None, Some(&merged));

    assert_eq!(
        topology.primary_url.as_deref(),
        Some("sqlite://app.db"),
        "the [profile.prod.database] primary_url must be resolved from the merged table"
    );
    assert_eq!(
        topology
            .primary_url
            .as_deref()
            .and_then(DatabaseBackend::detect),
        Some(DatabaseBackend::Sqlite),
        "profile-merged SQLite primary must be detected as SQLite, gating pg_client_tools \
             and the pending-migration probe"
    );
    assert!(
        sqlite_primary_target_is_bootable(
            topology.legacy_url.as_deref(),
            topology.primary_url.as_deref(),
            None,
            false
        ),
        "a lone SQLite primary from the active profile is a bootable single-role target"
    );
}

/// Finding F21, override-file variant: a `sqlite://` primary supplied only by
/// the `autumn-prod.toml` override file (selected by `AUTUMN_ENV=prod`) must
/// likewise be resolved from the merged table.
#[test]
fn sqlite_primary_in_override_file_is_detected_as_sqlite() {
    use autumn_web::config::DatabaseBackend;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("autumn.toml"), "[server]\nport = 8080\n").unwrap();
    std::fs::write(
        dir.path().join("autumn-prod.toml"),
        "[database]\nprimary_url = \"sqlite://prod.db\"\n",
    )
    .unwrap();

    let base = dir.path().to_path_buf();
    let merged = get_merged_toml_table_runtime_with("prod", "prod", move |f| base.join(f));
    let topology = resolve_database_topology_from_sources(|_| None, Some(&merged));

    assert_eq!(
        topology
            .primary_url
            .as_deref()
            .and_then(DatabaseBackend::detect),
        Some(DatabaseBackend::Sqlite),
        "autumn-prod.toml SQLite primary must be detected as SQLite"
    );
}

/// Finding F21 counter-case: a base-file Postgres app (no profile overlay)
/// must still resolve as Postgres so doctor keeps running the Postgres
/// connectivity / `pg_client_tools` / pending-migration checks.
#[test]
fn base_file_postgres_primary_still_detected_as_postgres() {
    use autumn_web::config::DatabaseBackend;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[database]\nprimary_url = \"postgres://db:5432/app\"\n",
    )
    .unwrap();

    let base = dir.path().to_path_buf();
    let merged = get_merged_toml_table_runtime_with("prod", "prod", move |f| base.join(f));
    let topology = resolve_database_topology_from_sources(|_| None, Some(&merged));

    let backend = topology
        .primary_url
        .as_deref()
        .and_then(DatabaseBackend::detect);
    assert_eq!(
        backend,
        Some(DatabaseBackend::Postgres),
        "a base-file Postgres app must stay Postgres and run the Postgres checks"
    );
    assert!(
        !sqlite_primary_target_is_bootable(
            topology.legacy_url.as_deref(),
            topology.primary_url.as_deref(),
            None,
            false
        ),
        "a Postgres primary is not a SQLite target"
    );
}

/// Finding F27, end-to-end through topology resolution: a config with a
/// Postgres `primary_url` and a mismatched legacy `sqlite://` `database.url`
/// must resolve BOTH roles from the merged table, and the unconditional
/// backend-consistency check must Fail — mirroring `DatabaseConfig::validate`,
/// which rejects this mixed-backend config at boot. Before F27 doctor collapsed
/// to the (reachable) Postgres primary and never validated the legacy `SQLite`
/// role, so `doctor --strict` could greenlight a config the app refuses to load.
#[test]
fn postgres_primary_with_mismatched_sqlite_legacy_url_fails_consistency() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[database]\nprimary_url = \"postgres://db:5432/app\"\nurl = \"sqlite://app.db\"\n",
    )
    .unwrap();

    let base = dir.path().to_path_buf();
    let merged = get_merged_toml_table_runtime_with("prod", "prod", move |f| base.join(f));
    let topology = resolve_database_topology_from_sources(|_| None, Some(&merged));

    // The effective primary collapses to Postgres, but the legacy SQLite role
    // must be threaded through so the consistency check can see the mismatch.
    assert_eq!(
        topology.primary_url.as_deref(),
        Some("postgres://db:5432/app"),
        "primary_url wins for the effective primary"
    );
    assert_eq!(
        topology.legacy_url.as_deref(),
        Some("sqlite://app.db"),
        "the legacy database.url must be resolved separately for the mismatch check"
    );

    // The SQLite-only bootability gate does not fire for a Postgres primary, which is why
    // the consistency check must be unconditional.
    assert!(!sqlite_primary_target_is_bootable(
        topology.legacy_url.as_deref(),
        topology.primary_url.as_deref(),
        topology.replica_url.as_deref(),
        false,
    ));

    let r = check_database_backend_consistency(
        topology.legacy_url.as_deref(),
        topology.primary_url.as_deref(),
        topology.replica_url.as_deref(),
        false,
    );
    assert_eq!(
        r.status,
        CheckStatus::Fail,
        "F27: pg primary + sqlite legacy url must Fail the unconditional check"
    );
}

/// Finding F28: a MALFORMED `[[database.shards]]` entry (here missing
/// `primary_url`) on a `sqlite://` primary must Fail doctor, not slip through
/// as "no shards". The runtime config loader and `autumn migrate` reject the
/// same entry, so doctor must too. Before F28 the resolver's `Err` collapsed
/// to `has_shards = false`, leaving the `SQLite` primary a bootable lone-primary
/// target — the `db_shard_config` Fail is what now blocks that misleading Pass.
#[test]
fn sqlite_primary_with_malformed_shard_entry_fails() {
    let dir = tempfile::tempdir().unwrap();
    // `name` present but `primary_url` missing → the resolver rejects it.
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[database]\nprimary_url = \"sqlite://app.db\"\n\n\
             [[database.shards]]\nname = \"shard-a\"\n",
    )
    .unwrap();

    let base = dir.path().to_path_buf();
    let merged = get_merged_toml_table_runtime_with("prod", "prod", move |f| base.join(f));

    // `run()` resolves shard presence with the exact migrate resolver.
    let shard_resolution = crate::migrate::try_resolve_shard_database_urls_from_sources(
        |_| Err(std::env::VarError::NotPresent),
        Some(&merged),
    );
    let err = shard_resolution
        .expect_err("a shard entry missing primary_url must be rejected by the resolver");
    assert!(
        err.contains("primary_url"),
        "the resolver error must name the missing field: {err}"
    );

    // With the malformed entry dropped, the SQLite primary would read as a bootable lone
    // primary, so doctor must fail on the shard config instead.
    assert!(
        sqlite_primary_target_is_bootable(None, Some("sqlite://app.db"), None, false),
        "demonstrates the F28 trap: with the malformed entry dropped, the SQLite \
             primary would wrongly read as bootable"
    );

    let r = check_shard_config_resolvable(&err);
    assert_eq!(
        r.status,
        CheckStatus::Fail,
        "a malformed [[database.shards]] entry must Fail doctor"
    );
    let detail = r.detail.unwrap_or_default();
    assert!(
        detail.contains("database.shards") && detail.contains("primary_url"),
        "the Fail detail must name the malformed shard config: {detail}"
    );
}

/// Finding F28 counter-case: a WELL-FORMED `[[database.shards]]` entry on a
/// `sqlite://` primary must still Fail — via the existing backend-consistency
/// path (F23/F27), because shards require the postgres backend. The shard
/// resolver accepts the entry (`db_has_shards = true`), so no `db_shard_config`
/// Fail fires; the consistency check is what rejects the topology.
#[test]
fn sqlite_primary_with_wellformed_shard_still_fails_via_consistency() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[database]\nprimary_url = \"sqlite://app.db\"\n\n\
             [[database.shards]]\nname = \"shard-a\"\nprimary_url = \"sqlite://shard-a.db\"\n",
    )
    .unwrap();

    let base = dir.path().to_path_buf();
    let merged = get_merged_toml_table_runtime_with("prod", "prod", move |f| base.join(f));

    let shards = crate::migrate::try_resolve_shard_database_urls_from_sources(
        |_| Err(std::env::VarError::NotPresent),
        Some(&merged),
    )
    .expect("a well-formed shard entry must resolve");
    assert_eq!(shards.len(), 1, "the well-formed shard must be resolved");

    // No malformed-shard Fail; the shards-require-postgres rule catches it.
    let r = check_database_backend_consistency(None, Some("sqlite://app.db"), None, true);
    assert_eq!(
        r.status,
        CheckStatus::Fail,
        "a SQLite primary with shards must Fail: shards require postgres"
    );
}

/// Finding F28 counter-case: a clean single-role `sqlite://` primary with NO
/// shards must still Pass — the resolver returns an empty shard list, so no
/// `db_shard_config` Fail fires and the lone `SQLite` primary stays bootable.
#[test]
fn clean_sqlite_primary_without_shards_still_passes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[database]\nprimary_url = \"sqlite://app.db\"\n",
    )
    .unwrap();

    let base = dir.path().to_path_buf();
    let merged = get_merged_toml_table_runtime_with("prod", "prod", move |f| base.join(f));

    let shards = crate::migrate::try_resolve_shard_database_urls_from_sources(
        |_| Err(std::env::VarError::NotPresent),
        Some(&merged),
    )
    .expect("no shard table must resolve to an empty list, not an error");
    assert!(shards.is_empty(), "a shard-free config has no shards");

    let r = check_database_backend_consistency(None, Some("sqlite://app.db"), None, false);
    assert_eq!(
        r.status,
        CheckStatus::Pass,
        "a lone SQLite primary is a bootable single-role config"
    );
    assert!(
        sqlite_primary_target_is_bootable(None, Some("sqlite://app.db"), None, false),
        "the lone SQLite primary target is bootable"
    );
}

/// Finding F28 counter-case: a WELL-FORMED Postgres shard config is unchanged —
/// the resolver accepts every entry, so no `db_shard_config` Fail fires, and
/// backend consistency Passes because postgres supports horizontal sharding.
#[test]
fn wellformed_postgres_shard_config_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[database]\nprimary_url = \"postgres://db:5432/app\"\n\n\
             [[database.shards]]\nname = \"shard-a\"\nprimary_url = \"postgres://db:5432/a\"\n\n\
             [[database.shards]]\nname = \"shard-b\"\nprimary_url = \"postgres://db:5432/b\"\n",
    )
    .unwrap();

    let base = dir.path().to_path_buf();
    let merged = get_merged_toml_table_runtime_with("prod", "prod", move |f| base.join(f));

    let shards = crate::migrate::try_resolve_shard_database_urls_from_sources(
        |_| Err(std::env::VarError::NotPresent),
        Some(&merged),
    )
    .expect("well-formed postgres shards must resolve without error");
    assert_eq!(shards.len(), 2, "both postgres shards must resolve");

    let r = check_database_backend_consistency(None, Some("postgres://db:5432/app"), None, true);
    assert_eq!(
        r.status,
        CheckStatus::Pass,
        "a postgres primary with shards is a consistent, bootable topology"
    );
}

fn temp_tailwind_path(temp: &tempfile::TempDir) -> std::path::PathBuf {
    let tailwind_name = if cfg!(windows) {
        "tailwindcss.exe"
    } else {
        "tailwindcss"
    };
    temp.path()
        .join("target")
        .join("autumn")
        .join(tailwind_name)
}

fn create_executable_tailwind_fixture(path: &std::path::Path) {
    let parent = path.parent().expect("tailwind path has parent");
    std::fs::create_dir_all(parent).expect("create tailwind parent");
    std::fs::copy(std::env::current_exe().expect("current test exe"), path)
        .expect("copy executable fixture");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut permissions = std::fs::metadata(path)
            .expect("tailwind fixture metadata")
            .permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(path, permissions).expect("make tailwind fixture executable");
    }
}

#[test]
fn check_tailwind_expected_path_directory_fails() {
    let temp = tempfile::tempdir().expect("temp dir");
    let tailwind_path = temp_tailwind_path(&temp);
    std::fs::create_dir_all(&tailwind_path).expect("create directory at tailwind path");

    let r = check_tailwind_binary_at(&tailwind_path);
    assert_eq!(r.status, CheckStatus::Fail);
    assert!(
        r.detail.as_deref().unwrap_or("").contains("directory"),
        "detail should identify directory path, got {r:?}"
    );
}

#[test]
fn an_unknown_target_dir_leaves_the_tailwind_check_unevaluated() {
    // `cargo metadata` gave no answer, so doctor does not know where Cargo
    // builds. It must not judge the binary at any guessed path.
    let r = tailwind_not_evaluated();
    assert_eq!(r.status, CheckStatus::Pass);
    let detail = r.detail.expect("a detail");
    assert!(detail.contains("not evaluated"), "{detail}");
}

#[test]
fn check_tailwind_not_found() {
    let temp = tempfile::tempdir().expect("temp dir");
    let r = check_tailwind_binary_at(&temp_tailwind_path(&temp));
    assert_eq!(r.status, CheckStatus::Fail);
    assert!(r.detail.as_deref().unwrap_or("").contains("not found"));
    assert!(r.hint.unwrap_or("").contains("autumn setup"));
}

#[test]
fn check_tailwind_regular_file_without_execute_permission_fails() {
    let temp = tempfile::tempdir().expect("temp dir");
    let tailwind_path = temp_tailwind_path(&temp);
    std::fs::create_dir_all(tailwind_path.parent().expect("tailwind path has parent"))
        .expect("create tailwind parent");
    std::fs::write(&tailwind_path, "not an executable").expect("write non-executable file");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut permissions = std::fs::metadata(&tailwind_path)
            .expect("tailwind file metadata")
            .permissions();
        permissions.set_mode(0o644);
        std::fs::set_permissions(&tailwind_path, permissions).expect("clear executable permission");
    }

    let r = check_tailwind_binary_at(&tailwind_path);
    assert_eq!(r.status, CheckStatus::Fail);
    assert!(r.detail.as_deref().unwrap_or("").contains("not executable"));
    assert!(r.hint.unwrap_or("").contains("--force"));
}

#[test]
fn check_tailwind_existing_file_fails_when_current_user_cannot_execute() {
    let temp = tempfile::tempdir().expect("temp dir");
    let tailwind_path = temp_tailwind_path(&temp);
    create_executable_tailwind_fixture(&tailwind_path);

    let r = check_tailwind_binary_at_with_executable_probe(&tailwind_path, |_, _| false);
    assert_eq!(r.status, CheckStatus::Fail);
    assert!(r.detail.as_deref().unwrap_or("").contains("not executable"));
}

#[test]
fn check_tailwind_executable_file_passes() {
    let temp = tempfile::tempdir().expect("temp dir");
    let tailwind_path = temp_tailwind_path(&temp);
    create_executable_tailwind_fixture(&tailwind_path);

    let r = check_tailwind_binary_at(&tailwind_path);
    assert_eq!(r.status, CheckStatus::Pass);
    assert!(r.detail.as_deref().unwrap_or("").contains("executable"));
}

#[cfg(unix)]
#[test]
fn check_tailwind_broken_symlink_fails() {
    let temp = tempfile::tempdir().expect("temp dir");
    let tailwind_path = temp_tailwind_path(&temp);
    std::fs::create_dir_all(tailwind_path.parent().expect("tailwind path has parent"))
        .expect("create tailwind parent");
    std::os::unix::fs::symlink(temp.path().join("missing-tailwind"), &tailwind_path)
        .expect("create broken symlink");

    let r = check_tailwind_binary_at(&tailwind_path);
    assert_eq!(r.status, CheckStatus::Fail);
    assert!(r.detail.as_deref().unwrap_or("").contains("broken symlink"));
}

// ── check_signing_secret_impl ────────────────────────────────────────────

#[test]
fn check_signing_secret_impl_name_is_signing_secret() {
    let r = check_signing_secret_impl(None, false);
    assert_eq!(r.name, "signing_secret");
}

#[test]
fn check_signing_secret_impl_dev_no_secret_warns() {
    // #2152: sessions and CSRF tokens ride UNSIGNED with no configured
    // secret (see docs/guide/signing-secrets.md) — they are not signed
    // with an ephemeral key. Only local-storage signed URLs get one.
    let r = check_signing_secret_impl(None, false);
    assert_eq!(r.status, CheckStatus::Warn);
    let detail = r.detail.as_deref().unwrap_or("");
    assert!(detail.contains("unsigned"), "{detail}");
    assert!(detail.contains("local-storage"), "{detail}");
}

#[test]
fn check_signing_secret_impl_dev_with_valid_secret_passes() {
    let r = check_signing_secret_impl(Some("a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4"), false);
    assert_eq!(r.status, CheckStatus::Pass);
}

#[test]
fn check_signing_secret_impl_prod_missing_fails() {
    let r = check_signing_secret_impl(None, true);
    assert_eq!(r.status, CheckStatus::Fail);
    assert!(r.hint.is_some());
}

#[test]
fn check_signing_secret_impl_prod_too_short_fails() {
    let r = check_signing_secret_impl(Some("short"), true);
    assert_eq!(r.status, CheckStatus::Fail);
    assert!(r.detail.as_deref().unwrap_or("").contains("short"));
}

#[test]
fn check_signing_secret_impl_prod_demo_value_fails() {
    let r = check_signing_secret_impl(Some("changeme"), true);
    assert_eq!(r.status, CheckStatus::Fail);
    assert!(r.hint.is_some());
}

#[test]
fn check_signing_secret_impl_prod_valid_secret_passes() {
    let secret = "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4";
    let r = check_signing_secret_impl(Some(secret), true);
    assert_eq!(r.status, CheckStatus::Pass);
}

#[test]
fn check_signing_secret_impl_prod_hint_mentions_openssl() {
    let r = check_signing_secret_impl(None, true);
    let hint = r.hint.unwrap_or("");
    assert!(hint.contains("openssl") || hint.contains("rand"));
}

#[test]
fn check_signing_secret_impl_dev_warn_has_hint() {
    let r = check_signing_secret_impl(None, false);
    assert!(r.hint.is_some());
}

// ── to_json_output ───────────────────────────────────────────────────────

#[test]
fn json_output_contains_checks_and_summary() {
    let results = vec![
        CheckResult {
            name: "rust_toolchain",
            status: CheckStatus::Pass,
            detail: Some("1.88.0".into()),
            hint: None,
        },
        CheckResult {
            name: "port_bindable",
            status: CheckStatus::Fail,
            detail: None,
            hint: Some("hint text"),
        },
    ];
    let summary = compute_summary(&results);
    let json = to_json_output(&results, &summary);

    assert!(json.contains("rust_toolchain"));
    assert!(json.contains("port_bindable"));
    assert!(json.contains("\"passed\": 1"));
    assert!(json.contains("\"failed\": 1"));
}

#[test]
fn json_output_valid_json() {
    let results = vec![CheckResult {
        name: "test",
        status: CheckStatus::Pass,
        detail: None,
        hint: None,
    }];
    let summary = compute_summary(&results);
    let json = to_json_output(&results, &summary);
    assert!(serde_json::from_str::<serde_json::Value>(&json).is_ok());
}

// ── check_rate_limit_key_strategy ────────────────────────────────────────

#[test]
fn rate_limit_key_strategy_ip_always_passes() {
    let r = check_rate_limit_key_strategy_impl("ip", false);
    assert_eq!(r.status, CheckStatus::Pass);
}

#[test]
fn rate_limit_key_strategy_api_token_always_passes() {
    let r = check_rate_limit_key_strategy_impl("api_token", false);
    assert_eq!(r.status, CheckStatus::Pass);
}

#[test]
fn rate_limit_key_strategy_authenticated_principal_without_auth_warns_in_strict() {
    let r = check_rate_limit_key_strategy_impl("authenticated_principal", false);
    assert_eq!(r.status, CheckStatus::Warn);
    assert!(r.hint.is_some());
    assert!(
        r.detail.as_deref().unwrap_or("").contains("auth extractor"),
        "detail should mention auth extractor"
    );
}

#[test]
fn rate_limit_key_strategy_authenticated_principal_with_auth_passes() {
    let r = check_rate_limit_key_strategy_impl("authenticated_principal", true);
    assert_eq!(r.status, CheckStatus::Pass);
}

#[test]
fn rate_limit_key_strategy_name_is_stable() {
    let r = check_rate_limit_key_strategy_impl("authenticated_principal", false);
    assert_eq!(r.name, "rate_limit_key_strategy");
}

#[test]
fn rate_limit_key_strategy_empty_strategy_passes() {
    // Unconfigured / empty strategy is treated as default (ip).
    let r = check_rate_limit_key_strategy_impl("", false);
    assert_eq!(r.status, CheckStatus::Pass);
}

#[test]
fn rate_limit_key_strategy_invalid_value_fails() {
    let r = check_rate_limit_key_strategy_impl("authenticated_principals", false);
    assert_eq!(r.status, CheckStatus::Fail);
    assert!(
        r.detail
            .as_deref()
            .unwrap_or("")
            .contains("not a valid strategy")
    );
}

// ── check_maintenance_mode ────────────────────────────────────────────────

#[test]
fn check_maintenance_mode_passes_when_off() {
    let result = check_maintenance_mode();
    // In CI there should be no flag file; if there is, accept Warn too.
    assert!(
        result.status == CheckStatus::Pass || result.status == CheckStatus::Warn,
        "unexpected status: {:?}",
        result.status
    );
}

// ── check_oauth2 ─────────────────────────────────────────────────────────

#[test]
fn check_oauth2_empty_client_id_in_production_fails() {
    let result = check_oauth2_provider_impl("github", "", "real-secret-value", true);
    assert_eq!(
        result.status,
        CheckStatus::Fail,
        "empty client_id in production must fail: {result:?}",
    );
    assert!(
        result.detail.as_deref().unwrap_or("").contains("client_id"),
        "detail must mention client_id: {:?}",
        result.detail
    );
}

#[test]
fn check_oauth2_empty_client_secret_in_production_fails() {
    let result = check_oauth2_provider_impl("github", "cid", "", true);
    assert_eq!(
        result.status,
        CheckStatus::Fail,
        "empty client_secret in production must fail: {result:?}",
    );
    assert!(
        result
            .detail
            .as_deref()
            .unwrap_or("")
            .contains("client_secret"),
        "detail must mention client_secret: {:?}",
        result.detail
    );
}

#[test]
fn check_oauth2_empty_client_secret_in_dev_warns() {
    let result = check_oauth2_provider_impl("github", "cid", "", false);
    assert_eq!(
        result.status,
        CheckStatus::Warn,
        "empty client_secret outside production must warn: {result:?}",
    );
}

#[test]
fn check_oauth2_non_empty_client_secret_passes() {
    let result = check_oauth2_provider_impl("github", "cid", "real-secret-value", true);
    assert_eq!(
        result.status,
        CheckStatus::Pass,
        "non-empty client_secret must pass: {result:?}",
    );
}

#[test]
fn check_oauth2_provider_name_appears_in_check_name() {
    let result = check_oauth2_provider_impl("google", "cid", "", true);
    assert!(
        result.name.contains("oauth2") || result.name.contains("google"),
        "check name must identify the provider: {}",
        result.name
    );
}

#[test]
fn resolve_oauth2_providers_prefers_env_var_over_empty_toml_secret() {
    let toml: toml::Table = toml::from_str(
        r#"
[auth.oauth2.github]
client_id = "cid"
client_secret = ""
authorize_url = "https://github.com/login/oauth/authorize"
token_url = "https://github.com/login/oauth/access_token"
redirect_uri = "http://localhost/callback"
"#,
    )
    .unwrap();

    let providers = resolve_oauth2_providers_from_sources(
        |key| {
            if key == "AUTUMN_AUTH__OAUTH2__GITHUB__CLIENT_SECRET" {
                Some("ghp_test_secret".to_owned())
            } else {
                None
            }
        },
        Some(&toml),
        "dev",
    );

    let p = providers.into_iter().find(|p| p.name == "github").unwrap();
    assert_eq!(
        p.client_secret, "ghp_test_secret",
        "env var must override empty TOML client_secret"
    );
}

// ── check_compression ────────────────────────────────────────────────────

#[test]
fn compression_warns_in_production_when_disabled() {
    let result = check_compression_impl(false, true);
    assert_eq!(result.name, "compression");
    assert!(
        matches!(result.status, CheckStatus::Warn),
        "expected Warn, got {:?}",
        result.status
    );
}

#[test]
fn compression_passes_in_production_when_enabled() {
    let result = check_compression_impl(true, true);
    assert_eq!(result.name, "compression");
    assert!(
        matches!(result.status, CheckStatus::Pass),
        "expected Pass, got {:?}",
        result.status
    );
}

#[test]
fn compression_passes_in_dev_when_disabled() {
    let result = check_compression_impl(false, false);
    assert_eq!(result.name, "compression");
    assert!(
        matches!(result.status, CheckStatus::Pass),
        "expected Pass in dev profile, got {:?}",
        result.status
    );
}

// ── check_dotenv ─────────────────────────────────────────────────────────

#[test]
fn dotenv_warns_when_example_present_without_env() {
    let result = check_dotenv_impl(true, false, &[]);
    assert_eq!(result.name, "dotenv");
    assert!(
        matches!(result.status, CheckStatus::Warn),
        "expected Warn, got {:?}",
        result.status
    );
    assert!(result.detail.as_deref().unwrap().contains(".env.example"));
}

#[test]
fn dotenv_warns_when_env_present_but_not_gitignored() {
    let result = check_dotenv_impl(true, true, &[".env".to_owned()]);
    assert_eq!(result.name, "dotenv");
    assert!(
        matches!(result.status, CheckStatus::Warn),
        "expected Warn, got {:?}",
        result.status
    );
    let detail = result.detail.as_deref().unwrap();
    assert!(detail.contains("not gitignored"), "got: {detail:?}");
    assert!(detail.contains(".env"), "got: {detail:?}");
}

#[test]
fn dotenv_warns_when_env_local_present_but_not_gitignored() {
    // A `.env.local` with no root `.env` must still warn: the loader reads
    // it and it is always secret.
    let result = check_dotenv_impl(false, false, &[".env.local".to_owned()]);
    assert_eq!(result.name, "dotenv");
    assert!(
        matches!(result.status, CheckStatus::Warn),
        "expected Warn, got {:?}",
        result.status
    );
    assert!(
        result.detail.as_deref().unwrap().contains(".env.local"),
        "detail should name the offending file: {:?}",
        result.detail
    );
}

#[test]
fn dotenv_uncovered_secret_takes_priority_over_missing_env() {
    // With `.env.example` present and an ungitignored `.env.local`, the secret warning wins
    // over the copy-the-template hint.
    let result = check_dotenv_impl(true, false, &[".env.local".to_owned()]);
    assert_eq!(result.name, "dotenv");
    assert!(
        matches!(result.status, CheckStatus::Warn),
        "expected Warn, got {:?}",
        result.status
    );
    let detail = result.detail.as_deref().unwrap();
    assert!(
        detail.contains(".env.local"),
        "detail must name the uncovered secret file: {detail:?}"
    );
    assert!(
        detail.contains("not gitignored"),
        "detail must lead with the security issue: {detail:?}"
    );
    // The gitignore hint is the actionable one for the security issue.
    assert!(
        result.hint.unwrap().contains(".gitignore"),
        "hint should point at .gitignore: {:?}",
        result.hint
    );
}

#[test]
fn dotenv_warns_when_profile_local_present_but_not_gitignored() {
    let result = check_dotenv_impl(false, false, &[".env.dev.local".to_owned()]);
    assert!(
        matches!(result.status, CheckStatus::Warn),
        "expected Warn, got {:?}",
        result.status
    );
    assert!(
        result.detail.as_deref().unwrap().contains(".env.dev.local"),
        "got: {:?}",
        result.detail
    );
}

#[test]
fn dotenv_passes_when_all_present_secret_files_gitignored() {
    let result = check_dotenv_impl(true, true, &[]);
    assert_eq!(result.name, "dotenv");
    assert!(
        matches!(result.status, CheckStatus::Pass),
        "expected Pass, got {:?}",
        result.status
    );
}

#[test]
fn dotenv_passes_when_nothing_configured() {
    let result = check_dotenv_impl(false, false, &[]);
    assert_eq!(result.name, "dotenv");
    assert!(
        matches!(result.status, CheckStatus::Pass),
        "expected Pass, got {:?}",
        result.status
    );
}

#[test]
fn is_secret_dotenv_filename_classifies_local_vs_committable() {
    assert!(is_secret_dotenv_filename(".env"));
    assert!(is_secret_dotenv_filename(".env.local"));
    assert!(is_secret_dotenv_filename(".env.dev.local"));
    assert!(is_secret_dotenv_filename(".env.production.local"));
    // Committable per-profile (non-local) files are NOT secret.
    assert!(!is_secret_dotenv_filename(".env.dev"));
    assert!(!is_secret_dotenv_filename(".env.production"));
    // The template is not itself a secret.
    assert!(!is_secret_dotenv_filename(".env.example"));
    assert!(!is_secret_dotenv_filename("env.local"));
}

#[test]
fn gitignore_covers_truth_table() {
    // `.env` covers `.env` but NOT `.env.local`.
    assert!(gitignore_covers(".env\n", ".env"));
    assert!(!gitignore_covers(".env\n", ".env.local"));
    // `.env.*` covers `.env.local` but NOT `.env`.
    assert!(gitignore_covers(".env.*\n", ".env.local"));
    assert!(!gitignore_covers(".env.*\n", ".env"));
    // `.env*` covers both.
    assert!(gitignore_covers(".env*\n", ".env"));
    assert!(gitignore_covers(".env*\n", ".env.local"));
    // `*.local` and `.env.*.local` cover `.env.dev.local`.
    assert!(gitignore_covers("*.local\n", ".env.dev.local"));
    assert!(gitignore_covers(".env.*.local\n", ".env.dev.local"));
    // `.env.example` covers neither `.env` nor `.env.local`.
    assert!(!gitignore_covers(".env.example\n", ".env"));
    assert!(!gitignore_covers(".env.example\n", ".env.local"));
    // `**/.env` covers `.env`.
    assert!(gitignore_covers("**/.env\n", ".env"));
    // Leading `/` anchor and surrounding whitespace.
    assert!(gitignore_covers("/target\n.env\n", ".env"));
    assert!(gitignore_covers("  .env  \n", ".env"));
    // Comment, blank, and negation lines never count as coverage.
    assert!(!gitignore_covers("# .env\n\n", ".env"));
    assert!(!gitignore_covers("!.env\n", ".env"));
    assert!(!gitignore_covers("", ".env"));
    // A path pattern in a subdirectory does not cover a root-level file.
    assert!(!gitignore_covers("config/.env\n", ".env"));
    // A directory-only pattern does not cover a regular file.
    assert!(!gitignore_covers(".env/\n", ".env"));
    // Last-match-wins with `!` negations (gitignore precedence): a `!.env`
    // re-include after a broader ignore means `.env` is NOT covered.
    assert!(!gitignore_covers(".env*\n!.env\n", ".env"));
    assert!(!gitignore_covers(".env\n!.env\n", ".env"));
    // `.env*` still covers a sibling the negation does not re-include.
    assert!(gitignore_covers(".env*\n!.env\n", ".env.local"));
    // Order matters: a later ignore re-covers a file an earlier `!` freed.
    assert!(gitignore_covers("!.env\n.env\n", ".env"));
}

#[test]
fn parse_config_bool_handles_false_values() {
    assert_eq!(parse_config_bool("false"), Some(false));
    assert_eq!(parse_config_bool("0"), Some(false));
    assert_eq!(parse_config_bool("no"), Some(false));
    assert_eq!(parse_config_bool("off"), Some(false));
    assert_eq!(parse_config_bool("true"), Some(true));
    assert_eq!(parse_config_bool("1"), Some(true));
    assert_eq!(parse_config_bool("yes"), Some(true));
    assert_eq!(parse_config_bool("on"), Some(true));
    assert_eq!(parse_config_bool("garbage"), None);
}

// ── check_proxy_conflict ─────────────────────────────────────────────────

#[test]
fn proxy_conflict_passes_when_only_new_fields_set() {
    let data = ProxyConflictData {
        new_ranges: vec!["10.0.0.0/8".into()],
        new_trust_fwd: true,
        new_hops: None,
        old_ranges: vec![],
        old_trust_fwd: false,
    };
    let r = check_proxy_conflict_impl(&data);
    assert_eq!(r.status, CheckStatus::Pass);
}

#[test]
fn proxy_conflict_passes_when_only_old_fields_set() {
    let data = ProxyConflictData {
        new_ranges: vec![],
        new_trust_fwd: false,
        new_hops: None,
        old_ranges: vec!["10.0.0.0/8".into()],
        old_trust_fwd: true,
    };
    let r = check_proxy_conflict_impl(&data);
    assert_eq!(r.status, CheckStatus::Pass);
}

#[test]
fn proxy_conflict_warns_when_both_set_with_different_ranges() {
    let data = ProxyConflictData {
        new_ranges: vec!["10.0.0.0/8".into()],
        new_trust_fwd: true,
        new_hops: None,
        old_ranges: vec!["192.168.0.0/16".into()],
        old_trust_fwd: true,
    };
    let r = check_proxy_conflict_impl(&data);
    assert_eq!(r.status, CheckStatus::Warn);
    assert!(r.hint.is_some());
}

#[test]
fn proxy_conflict_warns_when_trusted_hops_set_alongside_old_fields() {
    let data = ProxyConflictData {
        new_ranges: vec![],
        new_trust_fwd: true,
        new_hops: Some(1),
        old_ranges: vec![],
        old_trust_fwd: true,
    };
    let r = check_proxy_conflict_impl(&data);
    assert_eq!(r.status, CheckStatus::Warn);
}

#[test]
fn proxy_conflict_passes_when_matching_values_no_hops() {
    let data = ProxyConflictData {
        new_ranges: vec!["10.0.0.0/8".into()],
        new_trust_fwd: true,
        new_hops: None,
        old_ranges: vec!["10.0.0.0/8".into()],
        old_trust_fwd: true,
    };
    let r = check_proxy_conflict_impl(&data);
    assert_eq!(r.status, CheckStatus::Pass);
}

// ── system_test_browser ───────────────────────────────────────────────────

#[test]
fn browser_check_not_found_is_warn_not_fail() {
    // A missing browser warns rather than fails, so projects without system tests are not
    // penalized. This runs the real host check, so Pass is accepted when Chrome is installed.
    let result = check_system_test_browser();
    assert!(
        result.status == CheckStatus::Pass || result.status == CheckStatus::Warn,
        "browser check must be Pass or Warn, got {:?}",
        result.status
    );
}

#[test]
fn browser_candidate_paths_includes_common_locations() {
    let paths = browser_candidate_paths();
    let as_strs: Vec<_> = paths
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    assert!(
        as_strs
            .iter()
            .any(|s| s.contains("chromium") || s.contains("chrome")),
        "candidate list must include common Chrome paths; got {as_strs:?}"
    );
}

#[test]
fn browser_check_hint_mentions_apt_get() {
    let result = check_system_test_browser();
    if result.status == CheckStatus::Warn {
        let hint = result.hint.unwrap_or("");
        assert!(
            hint.contains("apt-get") || hint.contains("AUTUMN_CHROMIUM"),
            "hint must mention install command; got: {hint}"
        );
    }
}

// ── cargo_toml_features_has_key ───────────────────────────────────────────

#[test]
fn features_has_key_detects_bare_key() {
    let toml = "[features]\nsystem-tests = [\"autumn-web/system-tests\"]\n";
    assert!(cargo_toml_features_has_key(toml, "system-tests"));
}

#[test]
fn features_has_key_detects_quoted_key() {
    let toml = "[features]\n\"system-tests\" = [\"autumn-web/system-tests\"]\n";
    assert!(cargo_toml_features_has_key(toml, "system-tests"));
}

#[test]
fn features_has_key_ignores_dev_dependency_mention() {
    // The key appears in [dev-dependencies] but NOT in [features].
    let toml = "[dev-dependencies]\nautumn-web = { features = [\"system-tests\"] }\n";
    assert!(!cargo_toml_features_has_key(toml, "system-tests"));
}

#[test]
fn features_has_key_no_features_section() {
    let toml = "[package]\nname = \"x\"\n";
    assert!(!cargo_toml_features_has_key(toml, "system-tests"));
}

#[test]
fn features_has_key_commented_header() {
    let toml = "[features] # project features\nsystem-tests = []\n";
    assert!(cargo_toml_features_has_key(toml, "system-tests"));
}

// ── check_gdpr_export_registration ───────────────────────────────────────

#[test]
fn gdpr_check_passes_when_no_auth_starter() {
    let r = check_gdpr_export_registration_impl(false, &[]);
    assert_eq!(
        r.status,
        CheckStatus::Pass,
        "no auth starter → should always pass: {r:?}"
    );
}

#[test]
fn gdpr_check_passes_when_no_auth_starter_even_with_unregistered_tables() {
    let r = check_gdpr_export_registration_impl(false, &["posts", "comments"]);
    assert_eq!(
        r.status,
        CheckStatus::Pass,
        "no auth starter → must not warn about unregistered tables: {r:?}"
    );
}

#[test]
fn gdpr_check_passes_when_all_tables_registered() {
    let r = check_gdpr_export_registration_impl(true, &[]);
    assert_eq!(
        r.status,
        CheckStatus::Pass,
        "auth starter present + all tables registered → should pass: {r:?}"
    );
}

#[test]
fn gdpr_check_warns_when_unregistered_tables_present() {
    let r = check_gdpr_export_registration_impl(true, &["posts", "comments"]);
    assert_eq!(
        r.status,
        CheckStatus::Warn,
        "unregistered tables with auth starter must warn: {r:?}"
    );
}

#[test]
fn gdpr_check_name_is_stable() {
    let r = check_gdpr_export_registration_impl(false, &[]);
    assert_eq!(r.name, "gdpr_export_registration");
}

#[test]
fn gdpr_check_detail_lists_unregistered_table_names() {
    let r = check_gdpr_export_registration_impl(true, &["posts", "comments"]);
    let detail = r.detail.as_deref().unwrap_or("");
    assert!(
        detail.contains("posts"),
        "detail must mention unregistered table 'posts': {detail}"
    );
    assert!(
        detail.contains("comments"),
        "detail must mention unregistered table 'comments': {detail}"
    );
}

#[test]
fn gdpr_check_hint_references_registry_api() {
    let r = check_gdpr_export_registration_impl(true, &["orders"]);
    let hint = r.hint.unwrap_or("");
    assert!(
        hint.contains("GdprRegistry") || hint.contains("gdpr"),
        "hint must reference the GdprRegistry API: {hint}"
    );
}

#[test]
fn gdpr_check_detail_mentions_count_of_unregistered_tables() {
    let r = check_gdpr_export_registration_impl(true, &["t1", "t2", "t3"]);
    let detail = r.detail.as_deref().unwrap_or("");
    assert!(
        detail.contains('3') || detail.contains("3 "),
        "detail must mention the count of unregistered tables: {detail}"
    );
}

// ── scan_source_for_gdpr_registrations / extract_quoted_table_name ─────────

#[test]
fn scanner_detects_single_line_hard_delete() {
    let src = r#"registry.register(ModelRegistration::hard_delete("posts"));"#;
    let mut found = std::collections::HashSet::new();
    scan_source_for_gdpr_registrations(src, &mut found);
    assert!(
        found.contains("posts"),
        "should detect single-line hard_delete: {found:?}"
    );
}

#[test]
fn scanner_detects_multiline_retain_call() {
    let src = "registry.register(ModelRegistration::retain(\n    \"invoices\",\n    \"7-year financial hold\",\n));";
    let mut found = std::collections::HashSet::new();
    scan_source_for_gdpr_registrations(src, &mut found);
    assert!(
        found.contains("invoices"),
        "should detect multi-line retain registration: {found:?}"
    );
}

#[test]
fn scanner_detects_multiline_anonymize_call() {
    let src = "registry.register(ModelRegistration::anonymize(\n    \"comments\",\n));";
    let mut found = std::collections::HashSet::new();
    scan_source_for_gdpr_registrations(src, &mut found);
    assert!(
        found.contains("comments"),
        "should detect multi-line anonymize registration: {found:?}"
    );
}

#[test]
fn scanner_ignores_string_before_token() {
    let src = r#"let _x = "not_a_table"; ModelRegistration::hard_delete("real_table");"#;
    let mut found = std::collections::HashSet::new();
    scan_source_for_gdpr_registrations(src, &mut found);
    assert!(
        found.contains("real_table"),
        "should contain real_table: {found:?}"
    );
    assert!(
        !found.contains("not_a_table"),
        "should not contain string before token: {found:?}"
    );
}

// ── Deprecated-keys check tests ───────────────────────────────────────────

#[test]
fn red_check_deprecated_keys_empty_is_pass() {
    let result = check_deprecated_keys_impl(&[]);
    assert_eq!(result.status, CheckStatus::Pass);
    assert_eq!(result.name, "deprecated_keys");
}

#[test]
fn red_check_deprecated_keys_warns_one_line_per_key() {
    let found = vec![
        DoctorDeprecation {
            path: "security.rate_limit.trusted_proxies".into(),
            replacement: Some("security.trusted_proxies.ranges".into()),
            since: "0.5.0".into(),
            remove_in: "1.0.0".into(),
        },
        DoctorDeprecation {
            path: "security.rate_limit.trust_forwarded_headers".into(),
            replacement: Some("security.trusted_proxies.trust_forwarded_headers".into()),
            since: "0.5.0".into(),
            remove_in: "1.0.0".into(),
        },
    ];
    let result = check_deprecated_keys_impl(&found);
    assert_eq!(result.status, CheckStatus::Warn);
    assert_eq!(result.name, "deprecated_keys");
    let detail = result.detail.unwrap();
    let lines: Vec<&str> = detail.lines().collect();
    assert_eq!(lines.len(), 2, "one line per key: {detail:?}");
    assert!(lines[0].contains("security.rate_limit.trusted_proxies"));
    assert!(lines[0].contains("security.trusted_proxies.ranges"));
    assert!(
        lines[0].contains("0.5.0"),
        "detail must include since version"
    );
    assert!(lines[0].contains("1.0.0"));
    assert!(lines[1].contains("security.rate_limit.trust_forwarded_headers"));
}

#[test]
fn red_check_deprecated_keys_json_includes_detail() {
    let found = vec![DoctorDeprecation {
        path: "security.rate_limit.trusted_proxies".into(),
        replacement: Some("security.trusted_proxies.ranges".into()),
        since: "0.5.0".into(),
        remove_in: "1.0.0".into(),
    }];
    let results = vec![check_deprecated_keys_impl(&found)];
    let summary = compute_summary(&results);
    let json = to_json_output(&results, &summary);
    assert!(
        json.contains("\"deprecated_keys\""),
        "JSON must name the check"
    );
    assert!(json.contains("\"warn\""), "JSON must include warn status");
    assert!(
        json.contains("security.rate_limit.trusted_proxies"),
        "JSON must contain the deprecated key path"
    );
}

#[test]
fn deploy_doctor_config_absent_is_skipped() {
    use autumn_web::config::MockEnv;
    let table: toml::Table = "".parse().unwrap();
    let (cfg, check) = resolve_deploy_doctor_config(&table, &MockEnv::new());
    assert!(cfg.is_none(), "absent [deploy] must not yield a config");
    assert!(
        check.is_none(),
        "absent [deploy] must not emit a failing check"
    );
}

#[test]
fn deploy_doctor_config_valid_parses() {
    use autumn_web::config::MockEnv;
    let table: toml::Table = "[deploy]\nhost = \"203.0.113.10\"\nssh_port = 2222\n"
        .parse()
        .unwrap();
    let (cfg, check) = resolve_deploy_doctor_config(&table, &MockEnv::new());
    assert!(check.is_none(), "valid [deploy] must not emit a fail check");
    let cfg = cfg.expect("valid [deploy] must parse into a config");
    assert_eq!(cfg.host.as_deref(), Some("203.0.113.10"));
    assert_eq!(cfg.ssh_port, 2222);
}

#[test]
fn deploy_doctor_config_fails_a_hostile_service_name_like_deploy_check() {
    use autumn_web::config::MockEnv;
    let table: toml::Table = "[deploy]\nhost = \"203.0.113.10\"\nservice_name = \"x; id\"\n"
        .parse()
        .unwrap();
    let (cfg, check) = resolve_deploy_doctor_config(&table, &MockEnv::new());
    assert!(cfg.is_some(), "the config still parses");
    let check = check.expect("doctor must fail the name");
    assert_eq!(check.name, "deploy_config");
    assert!(matches!(check.status, CheckStatus::Fail));
    let detail = check.detail.expect("detail");
    assert!(detail.contains("[deploy] service_name"), "{detail}");
}

#[test]
fn deploy_doctor_config_env_only_host_materializes_config() {
    use autumn_web::config::MockEnv;
    // An env-only host still materializes a config so the preflight runs, as
    // `autumn deploy check` grades `AutumnConfig::load().deploy` with env applied.
    let table: toml::Table = "".parse().unwrap();
    let env = MockEnv::new()
        .with("AUTUMN_DEPLOY__HOST", "203.0.113.99")
        .with("AUTUMN_DEPLOY__SSH_PORT", "2201");
    let (cfg, check) = resolve_deploy_doctor_config(&table, &env);
    assert!(
        check.is_none(),
        "env-only deploy must not emit a fail check"
    );
    let cfg = cfg.expect("env-only AUTUMN_DEPLOY__HOST must materialize a config");
    assert_eq!(cfg.host.as_deref(), Some("203.0.113.99"));
    assert_eq!(cfg.ssh_port, 2201);
}

#[test]
fn deploy_doctor_config_env_overrides_toml_host() {
    use autumn_web::config::MockEnv;
    // The env host wins, matching the target `autumn deploy check` grades.
    let table: toml::Table = "[deploy]\nhost = \"toml.example\"\nssh_port = 22\n"
        .parse()
        .unwrap();
    let env = MockEnv::new().with("AUTUMN_DEPLOY__HOST", "env.example");
    let (cfg, check) = resolve_deploy_doctor_config(&table, &env);
    assert!(check.is_none());
    let cfg = cfg.expect("config must be present");
    assert_eq!(
        cfg.host.as_deref(),
        Some("env.example"),
        "AUTUMN_DEPLOY__HOST must override the TOML host"
    );
    // Unset env fields fall back to the TOML value.
    assert_eq!(cfg.ssh_port, 22);
}

#[test]
fn deploy_doctor_config_bad_type_fails_not_skipped() {
    use autumn_web::config::MockEnv;
    // A present but invalid `[deploy]` must fail loudly, not skip every deploy check.
    let table: toml::Table = "[deploy]\nhost = \"h\"\nssh_port = \"22\"\n"
        .parse()
        .unwrap();
    let (cfg, check) = resolve_deploy_doctor_config(&table, &MockEnv::new());
    assert!(
        cfg.is_none(),
        "an invalid [deploy] must not yield a config to preflight"
    );
    let check = check.expect("an invalid [deploy] must emit a failing check");
    assert_eq!(check.name, "deploy_config");
    assert_eq!(check.status, CheckStatus::Fail);
    assert!(
        check.detail.unwrap().contains("present but invalid"),
        "detail must explain the [deploy] table is present but invalid"
    );
}

/// Issue found via #1966 review: doctor must resolve the deploy SIGNING
/// SECRET under the `[deploy] profile`, NOT the ambient CLI runtime profile
/// (default `dev`). A secret supplied only under `[profile.prod]` is invisible
/// to the ambient (dev) resolution, so grading it there falsely reports it
/// MISSING even though `autumn deploy check` (fixed in #1966) resolves it.
/// This mirrors `run()`'s two-phase deploy resolution the way the F21 DB tests
/// mirror `run()`'s DB resolution — via the injectable
/// `get_merged_toml_table_runtime_with`, no process-env mutation.
#[test]
fn deploy_signing_secret_in_deploy_profile_is_resolved_under_that_profile() {
    use autumn_web::config::MockEnv;
    let dir = tempfile::tempdir().unwrap();
    // The signing secret lives only under `[profile.prod]`, which the ambient (dev) lookup
    // misses.
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[deploy]\nhost = \"deploy.example.com\"\nprofile = \"prod\"\n\
             [profile.prod.security.signing_secret]\n\
             secret = \"prod-only-32-char-strong-secret-value-xyz\"\n",
    )
    .unwrap();
    let base = dir.path().to_path_buf();

    // Phase 1: learn the deploy profile from `[deploy]` in the ambient (dev) table, as
    // `run()` does.
    let base_dev = base.clone();
    let ambient_merged =
        get_merged_toml_table_runtime_with("dev", "dev", move |f| base_dev.join(f));
    let (deploy_cfg, config_check) = resolve_deploy_doctor_config(&ambient_merged, &MockEnv::new());
    assert!(
        config_check.is_none(),
        "the [deploy] table parses under the ambient profile"
    );
    let deploy_cfg = deploy_cfg.expect("[deploy] present");
    assert_eq!(
        crate::deploy::trimmed_deploy_profile(&deploy_cfg.profile),
        "prod",
        "deploy target profile is learned from the ambient [deploy] table"
    );

    // The ambient (dev) table does not see the prod-only secret.
    assert_eq!(
        resolve_deploy_signing_secret(&ambient_merged, &MockEnv::new()),
        None,
        "prod-only secret is invisible under the ambient dev profile (the bug)"
    );

    // Phase 2: re-derive the merged table under the `[deploy] profile`, as `run()` does.
    let deploy_profile_raw = crate::deploy::trimmed_deploy_profile(&deploy_cfg.profile);
    let deploy_profile_canonical = crate::deploy::canonicalize_deploy_profile(&deploy_profile_raw);
    let deploy_merged = get_merged_toml_table_runtime_with(
        &deploy_profile_canonical,
        &deploy_profile_raw,
        move |f| base.join(f),
    );
    assert_eq!(
        resolve_deploy_signing_secret(&deploy_merged, &MockEnv::new()).as_deref(),
        Some("prod-only-32-char-strong-secret-value-xyz"),
        "the fix: doctor resolves the deploy signing secret under the [deploy] profile"
    );
}

/// Companion to the signing-secret case for the deploy DATABASE URL: a
/// `primary_url` supplied only under `[profile.prod.database]` must be resolved
/// under the `[deploy] profile`, not the ambient (dev) profile — otherwise
/// `deploy_database_url` falsely fails under `--strict` even though `autumn
/// deploy check` (fixed in #1966) resolves it.
#[test]
fn deploy_database_url_in_deploy_profile_is_resolved_under_that_profile() {
    use autumn_web::config::MockEnv;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[deploy]\nhost = \"deploy.example.com\"\nprofile = \"prod\"\n\
             [profile.prod.database]\n\
             primary_url = \"postgres://prod-host/appdb\"\n",
    )
    .unwrap();
    let base = dir.path().to_path_buf();

    // Phase 1: learn the deploy profile from the ambient `[deploy]` table.
    let base_dev = base.clone();
    let ambient_merged =
        get_merged_toml_table_runtime_with("dev", "dev", move |f| base_dev.join(f));
    let (deploy_cfg, _) = resolve_deploy_doctor_config(&ambient_merged, &MockEnv::new());
    let deploy_cfg = deploy_cfg.expect("[deploy] present");

    // The prod-only DB URL is invisible under the ambient dev merge.
    let ambient_topology = resolve_database_topology_from_sources(|_| None, Some(&ambient_merged));
    assert_eq!(
        ambient_topology.primary_url, None,
        "prod-only DB URL is invisible under the ambient dev profile (the bug)"
    );

    // Phase 2: resolve the DB topology under the `[deploy] profile`.
    let deploy_profile_raw = crate::deploy::trimmed_deploy_profile(&deploy_cfg.profile);
    let deploy_profile_canonical = crate::deploy::canonicalize_deploy_profile(&deploy_profile_raw);
    let deploy_merged = get_merged_toml_table_runtime_with(
        &deploy_profile_canonical,
        &deploy_profile_raw,
        move |f| base.join(f),
    );
    let deploy_topology = resolve_database_topology_from_sources(|_| None, Some(&deploy_merged));
    assert_eq!(
        deploy_topology.primary_url.as_deref(),
        Some("postgres://prod-host/appdb"),
        "the fix: doctor resolves the deploy DB URL under the [deploy] profile"
    );
}

/// Negative/parity: a signing secret present ONLY under the AMBIENT (dev)
/// profile — while `[deploy] profile = "prod"` — must NOT be what the deploy
/// grade keys on. The deploy grade reflects the `[deploy] profile`'s config, so
/// resolving under prod does not see the dev-only value. This proves the fix
/// keys strictly on the deploy profile, not a leaky ambient value.
#[test]
fn deploy_signing_secret_only_under_ambient_profile_is_not_keyed_by_deploy_grade() {
    use autumn_web::config::MockEnv;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[deploy]\nhost = \"deploy.example.com\"\nprofile = \"prod\"\n\
             [profile.dev.security.signing_secret]\n\
             secret = \"dev-only-secret-not-for-prod-grade-xyz\"\n",
    )
    .unwrap();
    let base = dir.path().to_path_buf();

    let deploy_merged = get_merged_toml_table_runtime_with("prod", "prod", move |f| base.join(f));
    assert_eq!(
        resolve_deploy_signing_secret(&deploy_merged, &MockEnv::new()),
        None,
        "a dev-only secret is not keyed by the deploy grade under the prod profile"
    );
}

/// Codex review (P2): doctor's deploy value graders build the merged TOML via
/// `get_merged_toml_table_runtime`, whose profile-override read uses `.ok()`,
/// so a MALFORMED `autumn-<profile>.toml` is silently dropped — doctor would
/// then grade only the base values and PASS `--strict`, while `autumn deploy
/// check` (which loads the config under the deploy profile) FAILS on the same
/// file. `deploy_profile_config_load_check` closes that gap:
/// a malformed deploy-profile override FAILS the `deploy_config` check; a
/// well-formed one does NOT newly fail. Uses an `AUTUMN_MANIFEST_DIR`-scoped
/// `MockEnv` (the same mechanism the runtime's own config tests use) so
/// `load_with_env` reads the temp-dir files with no process-env mutation.
#[test]
fn malformed_deploy_profile_override_fails_deploy_config_load_check() {
    use autumn_web::config::MockEnv;
    let dir = tempfile::tempdir().unwrap();
    // The prod override file is invalid TOML, which the `.ok()` merge in
    // `get_merged_toml_table_runtime` silently drops.
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[deploy]\nhost = \"deploy.example.com\"\nprofile = \"prod\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("autumn-prod.toml"),
        "this line has no equals sign and is not valid toml\n",
    )
    .unwrap();

    // `AUTUMN_MANIFEST_DIR` selects the temp dir and `AUTUMN_ENV` pulls in
    // `autumn-prod.toml`, without mutating the process env.
    let env = MockEnv::new()
        .with("AUTUMN_MANIFEST_DIR", dir.path().to_str().unwrap())
        .with("AUTUMN_ENV", "prod");

    let check = deploy_profile_config_load_check("prod", &env)
        .expect("a malformed autumn-prod.toml must fail the deploy_config load check");
    assert_eq!(check.name, "deploy_config");
    assert!(
        matches!(check.status, CheckStatus::Fail),
        "the malformed override must FAIL, not pass"
    );
    let detail = check.detail.unwrap_or_default();
    assert!(
        detail.contains("prod"),
        "the failure names the deploy profile: {detail}"
    );
    assert!(
        detail.contains("failed to load"),
        "the failure surfaces the load error: {detail}"
    );

    // A well-formed prod override passes, as it does under `autumn deploy check`.
    std::fs::write(
        dir.path().join("autumn-prod.toml"),
        "[server]\nport = 8443\n",
    )
    .unwrap();
    assert!(
        deploy_profile_config_load_check("prod", &env).is_none(),
        "a well-formed autumn-prod.toml must not newly fail the deploy_config check"
    );
}

/// Codex review (P2, #2067): the deploy CLI now loads config leniently toward
/// unknown top-level roots (`deploy/runtime_config.rs::load_runtime_config` uses
/// `AutumnConfig::load_with_env_lenient_unknown_roots`), so `autumn deploy
/// check`/`up` accept a plugin-owned root like `[media]` under `strict_config`
/// and defer to app boot. `deploy_profile_config_load_check` must mirror that
/// SAME lenient loader, or `doctor --strict` would turn the very config
/// `deploy check` passes into a FAILING `deploy_config` check — the two
/// deploy workflows disagreeing. This asserts a `[media]` + `strict_config`
/// project does NOT fail the doctor deploy-config guard, while a typo inside a
/// KNOWN section (`[database] primry_url`) still FAILS it (leniency is scoped
/// to unknown top-level roots only, matching the loader-level guarantee).
#[test]
fn plugin_owned_root_does_not_fail_deploy_config_load_check_but_known_typo_does() {
    use autumn_web::config::MockEnv;
    let dir = tempfile::tempdir().unwrap();
    // `[media]` is a plugin-owned top-level root the CLI cannot know about (#2067).
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[server]\nstrict_config = true\n\n\
             [deploy]\nhost = \"deploy.example.com\"\nprofile = \"prod\"\n\n\
             [media]\nmediamtx_host = \"cdn.example\"\n",
    )
    .unwrap();
    let env = MockEnv::new()
        .with("AUTUMN_MANIFEST_DIR", dir.path().to_str().unwrap())
        .with("AUTUMN_ENV", "prod");

    assert!(
        deploy_profile_config_load_check("prod", &env).is_none(),
        "a plugin-owned [media] top-level root under strict_config must not fail \
             the deploy_config load check (it passes `autumn deploy check`)"
    );

    // A typo inside a known section stays fatal in the lenient loader, as under
    // `autumn deploy check`.
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[server]\nstrict_config = true\n\n\
             [deploy]\nhost = \"deploy.example.com\"\nprofile = \"prod\"\n\n\
             [database]\nprimry_url = \"postgres://localhost/db\"\n",
    )
    .unwrap();
    let check = deploy_profile_config_load_check("prod", &env)
        .expect("a known-section typo must still fail the deploy_config load check");
    assert_eq!(check.name, "deploy_config");
    assert!(
        matches!(check.status, CheckStatus::Fail),
        "the known-section typo must FAIL, not pass"
    );
}

#[test]
fn deploy_previous_secrets_non_string_element_is_malformed() {
    // `AutumnConfig::load()` fails on `previous_secrets = [123]`, so doctor treats it as
    // malformed rather than dropping it.
    let table: toml::Table = "[security.signing_secret]\nprevious_secrets = [123]\n"
        .parse()
        .unwrap();
    assert!(
        resolve_deploy_previous_signing_secrets(&table).is_err(),
        "a non-string previous_secrets element must be malformed"
    );
}

#[test]
fn deploy_previous_secrets_non_array_is_malformed() {
    // A scalar `previous_secrets` cannot deserialize into `Vec<String>`.
    let table: toml::Table = "[security.signing_secret]\nprevious_secrets = \"nope\"\n"
        .parse()
        .unwrap();
    assert!(
        resolve_deploy_previous_signing_secrets(&table).is_err(),
        "a non-array previous_secrets must be malformed"
    );
}

#[test]
fn deploy_previous_secrets_absent_or_strings_ok() {
    // Absent key → empty vec.
    let empty: toml::Table = toml::Table::new();
    assert_eq!(
        resolve_deploy_previous_signing_secrets(&empty).unwrap(),
        Vec::<String>::new()
    );
    // Array of strings → collected; empty strings are NOT rejected (load()
    // accepts them; value-validation is downstream in the grader).
    let table: toml::Table = "[security.signing_secret]\nprevious_secrets = [\"a\", \"\"]\n"
        .parse()
        .unwrap();
    assert_eq!(
        resolve_deploy_previous_signing_secrets(&table).unwrap(),
        vec!["a".to_owned(), String::new()]
    );
}

#[test]
fn deploy_doctor_config_negative_keep_releases_fails() {
    use autumn_web::config::MockEnv;
    // `keep_releases = -1` cannot deserialize into u32 → fail, not skip.
    let table: toml::Table = "[deploy]\nhost = \"h\"\nkeep_releases = -1\n"
        .parse()
        .unwrap();
    let (cfg, check) = resolve_deploy_doctor_config(&table, &MockEnv::new());
    assert!(cfg.is_none());
    assert_eq!(
        check.expect("negative keep_releases must fail").status,
        CheckStatus::Fail
    );
}
// ── `plugin_residue` (issue #1631, AC #7) ────────────────────────────────

fn wiring(crate_name: &str, dependency: bool, mount: bool) -> PluginWiring {
    PluginWiring {
        crate_name: crate_name.to_owned(),
        community: false,
        dependency,
        mount,
        mount_qualified: mount,
        orphaned_migrations: Vec::new(),
    }
}

#[test]
fn plugin_residue_passes_when_every_plugin_is_wired_consistently() {
    let result = check_plugin_residue_impl(&[
        wiring("autumn-admin-plugin", true, true),
        wiring("autumn-search", false, false),
    ]);
    assert_eq!(result.status, CheckStatus::Pass);
    assert_eq!(result.name, "plugin_residue");
}

/// A dependency with no mount is the residue `plugin remove` exists to
/// prevent, and what a half-finished manual install leaves behind.
#[test]
fn plugin_residue_warns_on_a_dependency_with_no_mount() {
    let result = check_plugin_residue_impl(&[wiring("autumn-admin-plugin", true, false)]);
    assert_eq!(result.status, CheckStatus::Warn);
    let detail = result.detail.unwrap_or_default();
    assert!(detail.contains("autumn-admin-plugin"), "{detail}");
    assert!(detail.contains("mount"), "{detail}");
}

/// A mount with no dependency does not compile — that is a failure, not a
/// warning, whatever `--strict` is set to.
#[test]
fn plugin_residue_fails_on_a_mount_with_no_dependency() {
    let result = check_plugin_residue_impl(&[wiring("autumn-search", false, true)]);
    assert_eq!(result.status, CheckStatus::Fail);
    let detail = result.detail.unwrap_or_default();
    assert!(detail.contains("autumn-search"), "{detail}");
}

/// The third residue kind: the plugin is gone from the code, but its
/// migrations are still recorded as applied.
#[test]
fn plugin_residue_warns_on_migrations_whose_plugin_is_gone() {
    let result = check_plugin_residue_impl(&[PluginWiring {
        crate_name: "autumn-media-plugin".to_owned(),
        community: false,
        dependency: false,
        mount: false,
        mount_qualified: false,
        orphaned_migrations: vec!["20260720000000".to_owned()],
    }]);
    assert_eq!(result.status, CheckStatus::Warn);
    let detail = result.detail.unwrap_or_default();
    assert!(detail.contains("20260720000000"), "{detail}");
    assert!(detail.contains("autumn-media-plugin"), "{detail}");
}

/// A plugin that is still installed is not residue, however many of its
/// migrations are applied — that is just a working install.
#[test]
fn plugin_residue_ignores_migrations_of_an_installed_plugin() {
    let result = check_plugin_residue_impl(&[PluginWiring {
        crate_name: "autumn-media-plugin".to_owned(),
        community: false,
        dependency: true,
        mount: true,
        mount_qualified: true,
        orphaned_migrations: vec!["20260720000000".to_owned()],
    }]);
    assert_eq!(result.status, CheckStatus::Pass);
}

/// The worst finding decides the status, and every finding is reported —
/// a fail must not hide the warnings alongside it.
#[test]
fn plugin_residue_reports_every_finding_and_takes_the_worst_status() {
    let result = check_plugin_residue_impl(&[
        wiring("autumn-admin-plugin", true, false),
        wiring("autumn-search", false, true),
    ]);
    assert_eq!(result.status, CheckStatus::Fail);
    let detail = result.detail.unwrap_or_default();
    assert!(detail.contains("autumn-admin-plugin"), "{detail}");
    assert!(detail.contains("autumn-search"), "{detail}");
}

/// The residue check has to survive the `--json` contract like every other
/// check: a name, a status, and a detail string.
#[test]
fn plugin_residue_serializes_under_the_json_contract() {
    let results = vec![check_plugin_residue_impl(&[wiring(
        "autumn-admin-plugin",
        true,
        false,
    )])];
    let summary = compute_summary(&results);
    let json = to_json_output(&results, &summary);
    let value: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
    let check = value["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|c| c["name"] == "plugin_residue")
        .expect("plugin_residue row");
    assert_eq!(check["status"], "warn");
    assert!(check["detail"].as_str().is_some_and(|d| !d.is_empty()));
}

/// `--strict` turns the dependency-without-mount warning into a failing
/// run; that is the contract AC #7 asks the check to inherit.
#[test]
fn plugin_residue_warnings_are_strict_failures() {
    let results = vec![check_plugin_residue_impl(&[wiring(
        "autumn-admin-plugin",
        true,
        false,
    )])];
    let summary = compute_summary(&results);
    assert_eq!(summary.warned, 1);
    assert_eq!(summary.failed, 0);
    // The contract is the exit code, not the counts: `--strict` turns this
    // warning into a failing run, and a plain run leaves it advisory.
    assert_eq!(exit_code(&summary, true), 1);
    assert_eq!(exit_code(&summary, false), 0);
}

/// A community `autumn-plugin-*` dependency with no mount is residue too —
/// but `plugin add` never writes a community mount, so the advice has to
/// be different from a first-party plugin's.
#[test]
fn plugin_residue_gives_community_crates_their_own_advice() {
    let result = check_plugin_residue_impl(&[PluginWiring {
        crate_name: "autumn-plugin-live-feed".to_owned(),
        community: true,
        dependency: true,
        mount: false,
        mount_qualified: false,
        orphaned_migrations: Vec::new(),
    }]);
    assert_eq!(result.status, CheckStatus::Warn);
    let detail = result.detail.unwrap_or_default();
    assert!(detail.contains("README"), "{detail}");
    assert!(!detail.contains("to finish the install"), "{detail}");
}

/// The `Fail` says "this app does not compile", so it needs evidence that
/// the app really reaches into THIS crate. A bare `SearchPlugin::new(` may
/// be the app's own same-named type, and a hard failure on a substring
/// collision is a verdict this check has not earned.
#[test]
fn plugin_residue_does_not_fail_on_an_unqualified_constructor_collision() {
    let result = check_plugin_residue_impl(&[PluginWiring {
        crate_name: "autumn-search".to_owned(),
        community: false,
        dependency: false,
        mount: true,
        mount_qualified: false,
        orphaned_migrations: Vec::new(),
    }]);
    assert_eq!(result.status, CheckStatus::Pass);
}

/// The disk glue, end to end: a dependency declared with no mount anywhere
/// in `src/` is residue, and a mount that lives OUTSIDE `src/main.rs` is
/// not — the shape `plugin add`'s manual fallback tells users to write.
#[test]
fn plugin_wirings_are_resolved_from_the_whole_src_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"demo\"\n\n[dependencies]\nautumn-web = \"0.7.0\"\nautumn-admin-plugin = \"0.7.0\"\nautumn-plugin-live-feed = \"0.3.1\"\n",
        )
        .unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() { app::build(); }\n").unwrap();
    // The builder lives in a sibling module, not in `main.rs`.
    std::fs::write(
            root.join("src/app.rs"),
            "pub fn build() {\n    autumn_web::app().plugin(autumn_admin_plugin::AdminPlugin::new());\n}\n",
        )
        .unwrap();

    let wirings = resolve_plugin_wirings(root, Vec::new);
    let admin = wirings
        .iter()
        .find(|w| w.crate_name == "autumn-admin-plugin")
        .expect("admin wiring");
    assert!(admin.dependency && admin.mount, "{admin:?}");
    assert!(admin.mount_qualified, "{admin:?}");

    let feed = wirings
        .iter()
        .find(|w| w.crate_name == "autumn-plugin-live-feed")
        .expect("community wiring");
    assert!(feed.community && feed.dependency, "{feed:?}");
    assert!(!feed.mount, "{feed:?}");

    assert_eq!(
        check_plugin_residue_impl(&wirings).status,
        CheckStatus::Warn,
        "the unmounted community crate is the only finding"
    );
}

/// A declared migration still recorded as applied, for a plugin that is
/// gone from the code — and the version key is matched after the
/// `_name` suffix is stripped, the way `diesel migration list` prints it.
#[test]
fn plugin_wirings_match_declared_migrations_against_applied_versions() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"demo\"\n\n[dependencies]\nautumn-web = \"0.7.0\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();

    let wirings = resolve_plugin_wirings(root, || vec!["20260720000000".to_owned()]);
    let media = wirings
        .iter()
        .find(|w| w.crate_name == "autumn-media-plugin")
        .expect("media wiring");
    assert_eq!(media.orphaned_migrations, vec!["20260720000000".to_owned()]);
    assert_eq!(
        check_plugin_residue_impl(&wirings).status,
        CheckStatus::Warn
    );
}

/// The migration history costs a subprocess and a database round trip, so
/// it must not be read when no departed plugin could possibly have left
/// one. Nothing on disk records a past install, so "could have left one"
/// is approximated as "declares migrations and is absent from the app":
/// a project carrying every schema-owning first-party plugin never reads
/// the history. The manifest and the mounts are built from the catalog
/// so that a new schema-owning plugin cannot silently turn this project
/// into one that queries the database.
#[test]
fn plugin_wirings_do_not_read_the_migration_history_without_a_reason() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let schema_owners: Vec<&crate::plugin::catalog::CatalogEntry> =
        crate::plugin::catalog::FIRST_PARTY
            .iter()
            .filter(|entry| !entry.migrations.is_empty())
            .collect();
    assert!(
        !schema_owners.is_empty(),
        "no schema-owning plugin to install"
    );
    let mut manifest =
        String::from("[package]\nname = \"demo\"\n\n[dependencies]\nautumn-web = \"0.7.0\"\n");
    let mut main_rs = String::from("fn main() {\n    autumn_web::app()\n");
    for entry in &schema_owners {
        manifest.push_str(entry.crate_name);
        manifest.push_str(" = \"0.7.0\"\n");
        main_rs.push_str(entry.mount);
    }
    main_rs.push_str("        ;\n}\n");
    std::fs::write(root.join("Cargo.toml"), manifest).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/main.rs"), main_rs).unwrap();

    // The closure panics if called: every plugin that owns schema is
    // installed, so there is no orphan to look for.
    let wirings = resolve_plugin_wirings(root, || panic!("must not query the database"));
    assert_eq!(
        check_plugin_residue_impl(&wirings).status,
        CheckStatus::Pass
    );
}

/// Every applied version is needed, not just the newest: an orphan can sit
/// anywhere in the history.
#[test]
fn applied_migration_versions_are_parsed_from_the_diesel_listing() {
    let output = "Migrations:\n  [X] 20260101000000_create_users\n  [ ] 20260202000000_pending\n  [X] 20260720000000_media_rooms\n";
    let versions = parse_applied_migration_versions(output);
    assert_eq!(versions, vec!["20260101000000", "20260720000000"]);
}

// ── #1633: dependency advisories and policy in the dev loop ──────────────

mod dependencies {
    use super::super::*;
    use crate::deps::{Evaluation, Finding, Severity};

    fn finding(id: &str, code: &str, severity: Severity, waived: bool, blocking: bool) -> Finding {
        Finding {
            id: id.to_owned(),
            code: code.to_owned(),
            package: "badcrate 1.2.3".to_owned(),
            title: "boom".to_owned(),
            severity,
            waived,
            blocking,
        }
    }

    fn audited(findings: Vec<Finding>, db_age_days: Option<u64>) -> Evaluation {
        Evaluation::Audited {
            findings,
            checks: vec!["advisories".to_owned()],
            db_age_days,
            auditor: "cargo-deny 0.20.2".to_owned(),
        }
    }

    #[test]
    fn a_clean_tree_is_exactly_one_passing_line() {
        let result = check_dependencies_impl(&audited(Vec::new(), Some(2)));
        assert_eq!(result.name, "dependencies");
        assert_eq!(result.status, CheckStatus::Pass);
        let line = format_check_line(&result);
        assert_eq!(line.lines().count(), 1, "{line}");
        assert!(line.contains("dependencies"), "{line}");
    }

    #[test]
    fn a_blocking_finding_fails_and_names_its_id_and_severity() {
        let result = check_dependencies_impl(&audited(
            vec![finding(
                "RUSTSEC-2099-0001",
                "vulnerability",
                Severity::Critical,
                false,
                true,
            )],
            Some(1),
        ));
        assert_eq!(result.status, CheckStatus::Fail);
        let detail = result.detail.expect("detail");
        assert!(detail.contains("RUSTSEC-2099-0001"), "{detail}");
        assert!(detail.contains("critical"), "{detail}");
        assert!(detail.contains("badcrate 1.2.3"), "{detail}");
    }

    #[test]
    fn a_policy_violation_fails_and_names_its_violation_id() {
        let result = check_dependencies_impl(&audited(
            vec![finding("banned", "banned", Severity::High, false, true)],
            Some(1),
        ));
        assert_eq!(result.status, CheckStatus::Fail);
        let detail = result.detail.expect("detail");
        assert!(detail.contains("banned"), "{detail}");
        assert!(detail.contains("high"), "{detail}");
    }

    #[test]
    fn findings_the_policy_only_warns_about_warn() {
        let result = check_dependencies_impl(&audited(
            vec![finding("yanked", "yanked", Severity::Low, false, false)],
            Some(1),
        ));
        assert_eq!(result.status, CheckStatus::Warn);
    }

    #[test]
    fn a_waived_finding_displays_as_waived_and_never_fails() {
        let result = check_dependencies_impl(&audited(
            vec![finding(
                "RUSTSEC-2023-0071",
                "vulnerability",
                Severity::Critical,
                true,
                false,
            )],
            Some(1),
        ));
        assert_eq!(
            result.status,
            CheckStatus::Pass,
            "a waived finding is not a failure"
        );
        let detail = result.detail.expect("detail");
        assert!(detail.contains("waived"), "{detail}");
        assert!(detail.contains("RUSTSEC-2023-0071"), "{detail}");
    }

    #[test]
    fn a_waived_finding_alongside_a_live_one_still_fails_on_the_live_one() {
        let result = check_dependencies_impl(&audited(
            vec![
                finding(
                    "RUSTSEC-2023-0071",
                    "vulnerability",
                    Severity::Low,
                    true,
                    false,
                ),
                finding(
                    "RUSTSEC-2099-0001",
                    "vulnerability",
                    Severity::High,
                    false,
                    true,
                ),
            ],
            Some(1),
        ));
        assert_eq!(result.status, CheckStatus::Fail);
        let detail = result.detail.expect("detail");
        // The live finding is listed first: it is the one to act on.
        let live = detail
            .find("RUSTSEC-2099-0001")
            .expect("live finding listed");
        let waived = detail
            .find("RUSTSEC-2023-0071")
            .expect("waived finding listed");
        assert!(live < waived, "{detail}");
    }

    #[test]
    fn a_missing_policy_file_warns_and_says_ci_needs_one() {
        let result = check_dependencies_impl(&Evaluation::NoPolicy);
        assert_eq!(result.status, CheckStatus::Warn);
        let detail = result.detail.expect("detail");
        assert!(detail.contains("deny.toml"), "{detail}");
    }

    #[test]
    fn a_machine_without_the_auditor_does_not_fail_doctor_strict() {
        // `exit_code` treats any warning as a failure under `--strict`, and
        // cargo-deny is not installed by any Autumn install path. Warning
        // here would make `autumn doctor --strict` — a Tier 1 command —
        // exit 1 on every machine that has not opted in.
        let result = check_dependencies_impl(&Evaluation::AuditorMissing {
            checks: vec!["advisories".to_owned()],
        });
        assert_eq!(result.status, CheckStatus::Pass);
        let summary = compute_summary(std::slice::from_ref(&result));
        assert_eq!(exit_code(&summary, true), 0);
        let detail = result.detail.expect("detail");
        assert!(
            detail.contains("not evaluated"),
            "a pass must not read as a verdict: {detail}"
        );
        assert!(
            detail.contains("cargo install"),
            "the detail must say how to enable it: {detail}"
        );
    }

    #[test]
    fn a_missing_auditor_says_the_policy_is_not_validated_either() {
        // Only cargo-deny knows its config schema. `yanked = "bogus"` is
        // valid TOML, so doctor passes it, and CI rejects it (issue #2575).
        let result = check_dependencies_impl(&Evaluation::AuditorMissing {
            checks: vec!["advisories".to_owned()],
        });
        assert_eq!(result.status, CheckStatus::Pass);
        let detail = result.detail.expect("detail");
        assert!(detail.contains("not installed"), "{detail}");
        assert!(detail.contains("valid"), "{detail}");
        assert!(detail.contains("CI can still reject"), "{detail}");
    }

    #[test]
    fn an_unfetched_database_does_not_fail_doctor_strict_either() {
        // The advisory database is populated only by an explicit `cargo deny fetch db`, so its
        // absence must not fail `--strict`.
        let result = check_dependencies_impl(&Evaluation::DatabaseMissing {
            checks: vec!["advisories".to_owned()],
        });
        assert_eq!(result.status, CheckStatus::Pass);
        let summary = compute_summary(std::slice::from_ref(&result));
        assert_eq!(exit_code(&summary, true), 0);
        let detail = result.detail.expect("detail");
        assert!(detail.contains("not evaluated"), "{detail}");
        assert!(
            detail.contains("cargo deny fetch db"),
            "the detail must say how to fetch it: {detail}"
        );
    }

    #[test]
    fn an_unevaluated_policy_still_names_the_checks_it_would_run() {
        // The derived check list is what a reader compares against CI, so
        // it must survive a state where nothing could be audited.
        let result = check_dependencies_impl(&Evaluation::AuditorMissing {
            checks: vec!["advisories".to_owned(), "licenses".to_owned()],
        });
        let detail = result.detail.expect("detail");
        assert!(detail.contains("advisories"), "{detail}");
        assert!(detail.contains("licenses"), "{detail}");
    }

    #[test]
    fn a_stale_database_warns_once_and_reports_the_data_age() {
        // Offline behavior: one warning with the data age, never a failure
        // and never a hang.
        let age = crate::deps::STALE_AFTER_DAYS + 5;
        let result = check_dependencies_impl(&audited(Vec::new(), Some(age)));
        assert_eq!(result.status, CheckStatus::Warn);
        let detail = result.detail.clone().expect("detail");
        assert!(
            detail.contains(&age.to_string()),
            "the age must appear: {detail}"
        );
        assert_eq!(
            format_check_line(&result).lines().count(),
            2,
            "one warning line plus its hint"
        );
    }

    #[test]
    fn fresh_data_reports_its_age_without_warning() {
        let result = check_dependencies_impl(&audited(Vec::new(), Some(3)));
        assert_eq!(result.status, CheckStatus::Pass);
        assert!(result.detail.expect("detail").contains('3'));
    }

    #[test]
    fn an_auditor_that_produced_no_verdict_warns_with_the_reason() {
        let result = check_dependencies_impl(&Evaluation::Unavailable {
            reason: "cargo metadata failed".to_owned(),
            checks: Vec::new(),
        });
        assert_eq!(result.status, CheckStatus::Warn);
        assert!(
            result
                .detail
                .expect("detail")
                .contains("cargo metadata failed"),
            "the reason must be surfaced"
        );
    }

    #[test]
    fn a_long_finding_list_is_capped() {
        // 731 `source-not-allowed` findings is a real cargo-deny output.
        // Doctor names a bounded few and counts the rest.
        let findings: Vec<Finding> = (0..40)
            .map(|n| {
                finding(
                    &format!("RUSTSEC-2099-{n:04}"),
                    "vulnerability",
                    Severity::High,
                    false,
                    true,
                )
            })
            .collect();
        let result = check_dependencies_impl(&audited(findings, Some(1)));
        let detail = result.detail.expect("detail");
        assert!(
            detail.lines().count() <= 12,
            "detail must stay bounded, got {} lines",
            detail.lines().count()
        );
        assert!(
            detail.contains("40"),
            "the total must still be reported: {detail}"
        );
        assert!(detail.contains("more"), "{detail}");
    }

    #[test]
    fn a_multi_line_title_cannot_break_the_cap() {
        // Defence in depth: the parser normalizes titles, and the renderer
        // must not depend on that having happened.
        let findings: Vec<Finding> = (0..40)
            .map(|n| {
                let mut f = finding(
                    &format!("RUSTSEC-2099-{n:04}"),
                    "duplicate",
                    Severity::Low,
                    false,
                    false,
                );
                f.title = "lock entries:\nfirst\nsecond\nthird".to_owned();
                f
            })
            .collect();
        let result = check_dependencies_impl(&audited(findings, Some(1)));
        let detail = result.detail.expect("detail");
        assert!(
            detail.lines().count() <= 12,
            "one line per finding, got {} lines",
            detail.lines().count()
        );
    }

    #[test]
    fn a_finding_line_never_repeats_its_own_identifier() {
        // A policy violation's id *is* its code, so naming both reads
        // "duplicate low duplicate aes 0.8.4".
        let result = check_dependencies_impl(&audited(
            vec![finding(
                "duplicate",
                "duplicate",
                Severity::Low,
                false,
                false,
            )],
            Some(1),
        ));
        let detail = result.detail.expect("detail");
        assert_eq!(
            detail.matches("duplicate").count(),
            1,
            "the identifier is named once: {detail}"
        );
    }

    #[test]
    fn finding_lines_are_indented_under_the_check() {
        let result = check_dependencies_impl(&audited(
            vec![finding(
                "RUSTSEC-2099-0001",
                "vulnerability",
                Severity::High,
                false,
                true,
            )],
            Some(1),
        ));
        let detail = result.detail.expect("detail");
        let mut lines = detail.lines();
        assert!(
            !lines.next().expect("summary").starts_with(' '),
            "the summary shares the check's own line"
        );
        for line in lines {
            assert!(line.starts_with("   "), "unindented finding line: {line:?}");
        }
    }

    #[test]
    fn the_check_survives_the_json_contract() {
        let result = check_dependencies_impl(&audited(
            vec![finding(
                "RUSTSEC-2099-0001",
                "vulnerability",
                Severity::Critical,
                false,
                true,
            )],
            Some(1),
        ));
        let summary = compute_summary(std::slice::from_ref(&result));
        let json = to_json_output(std::slice::from_ref(&result), &summary);
        let parsed: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        let check = &parsed["checks"][0];
        assert_eq!(check["name"], "dependencies");
        assert_eq!(check["status"], "fail");
        assert!(
            check["detail"]
                .as_str()
                .expect("detail")
                .contains("RUSTSEC-2099-0001"),
            "--json must carry the advisory id"
        );
    }

    #[test]
    fn the_checks_the_policy_activates_are_reported() {
        // The reader has to be able to tell which CI gate this predicts.
        let result = check_dependencies_impl(&Evaluation::Audited {
            findings: Vec::new(),
            checks: vec!["advisories".to_owned(), "licenses".to_owned()],
            db_age_days: Some(1),
            auditor: "cargo-deny 0.20.2".to_owned(),
        });
        let detail = result.detail.expect("detail");
        assert!(detail.contains("advisories"), "{detail}");
        assert!(detail.contains("licenses"), "{detail}");
    }
}
