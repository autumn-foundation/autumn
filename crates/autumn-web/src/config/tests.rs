use super::FeatureBuild;
use super::backup::{ReplicationConfig, ReplicationS3Config};
use super::cache::{CacheBackend, SchedulerBackend};
use super::database::{
    ConnectionBackend, DatabaseBackend, DatabaseConfig, DatabaseFleetConfig, FleetMaxOpenPolicy,
    FleetOwnershipConfig, ReadYourWrites, ReplicaFallback, SLOT_COUNT, SQLITE_MAX_MMAP_SIZE,
    ShardConfig, ShardSlotAssignment, SlotSpec, SqliteTuning, check_mmap_address_space,
    check_stored_slot_map, format_slot_ranges, mmap_reservation, open_file_limit,
    open_files_warning, percent_decode_uri_path, should_warn_total_connections, sqlite_open_files,
    total_connections_warning,
};
use super::defaults::{
    DRAIN_MARGIN_SECS, MAX_ACME_DNS_PROPAGATION_TIMEOUT_SECS, PROD_MIN_ADMISSION_LIMIT,
    PROD_REQUESTS_PER_POOL_CONNECTION, default_acme_cache_dir, default_acme_dns_credential,
    default_acme_dns_poll_interval_secs, default_acme_dns_propagation_timeout_secs,
    default_acme_dns_resolvers, default_acme_http_challenge_port, default_acme_renew_before_days,
    default_pool_size, default_tls_handshake_timeout_secs, default_tls_reload_interval_secs,
};
use super::deploy::{DeployConfig, DeployGroup};
use super::deprecation::{
    DeprecatedKey, DeprecationSource, deprecated_env_var_name, detect_deprecated_keys,
    toml_path_present,
};
use super::env::{
    Env, MAX_MERGE_DEPTH, MockEnv, deep_merge, find_config_file_named, levenshtein, load_raw_toml,
    profile_defaults_as_toml, profile_section_from_base_toml, profile_shutdown_defaults,
    resolve_profile, should_warn_missing_profile_file, suggest_profile, warn_profile_typo,
};
use super::env_overrides::{
    EnvOverrides, parse_env, parse_env_bool, parse_env_csv, parse_env_option_string,
    parse_env_string,
};
use super::error::ConfigError;
#[cfg(feature = "http-client")]
use super::http_client::HttpClientConfig;
use super::jobs::{JobRedisConfig, JobSqliteConfig};
use super::loader::{
    ConfigLoader, TomlEnvConfigLoader, deserialize_duration, deserialize_option_duration,
    parse_duration_str,
};
#[cfg(feature = "http-client")]
use super::ops::HttpConfig;
use super::ops::{CostConfig, FailureCaptureConfig, server_timing_enabled};
use super::realtime::{
    ChannelBackend, ClusterConfig, ClusterTransport, IrohAddressLookup, IrohConfig, IrohRelayMode,
    MAX_CLUSTER_IDENT_LEN, MIN_CLUSTER_PUSH_INTERVAL_MS, MIN_CLUSTER_SECRET_LEN,
    MIN_CLUSTER_SUSPICION_MULTIPLE, RealtimeConfig, parse_iroh_peer, parse_iroh_relay,
};
use super::roles::{
    Capability, ProcessRole, ProcessRoleVisitor, Role, RoleError, RoleName, RolePreset,
    is_valid_capability_name, validate_role_presets,
};
use super::route_groups::{
    derive_fleet_tiers, groups_mounted_by_no_preset, is_in_memory_sqlite_target,
    split_role_requires_durable_backend, split_role_requires_file_backed_sqlite,
};
use super::server::{
    AdmissionAlgorithm, AdmissionMode, HttpServerConfig, RequestTimeoutsConfig, ServerConfig,
};
use super::services::{OutboxConfig, OutboxDestinationConfig, OutboxInboxConfig, SchedulerConfig};
use super::telemetry::{
    ActuatorConfig, CorsConfig, HealthConfig, LogConfig, LogFormat, TelemetryConfig,
    TelemetryProtocol,
};
use super::tenancy::TenantHeaderTrust;
use super::tls::{
    AcmeConfig, AcmeDirectory, AcmeDnsConfig, AcmeDnsProvider, ClientAuthConfig, ClientAuthMode,
    Http3Config, KeyExchange, TlsConfig, san_covers_host,
};

use super::*;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use std::collections::{BTreeSet, HashMap};

struct FakeEnv(std::collections::HashMap<String, String>);
impl Env for FakeEnv {
    fn var(&self, key: &str) -> Result<String, std::env::VarError> {
        self.0
            .get(key)
            .cloned()
            .ok_or(std::env::VarError::NotPresent)
    }
}

#[test]
fn test_schema_extractor() {
    let keys = AutumnConfig::get_schema_keys();
    assert!(keys.contains_key(""));
    let root_keys = &keys[""];
    assert!(root_keys.contains("server"));
    assert!(root_keys.contains("database"));

    assert!(keys.contains_key("server"));
    assert!(keys["server"].contains("port"));
    assert!(keys["server"].contains("host"));

    assert!(keys.contains_key("database"));
    assert!(keys["database"].contains("primary_url"));
}

// Regression (#1608): `server.tls.acme.directory` is an enum declared before `database`.
// The schema walk must treat it as an opaque leaf; erroring on it would drop `database` and
// every later section from the schema and disable unknown-key checks there.
#[cfg(feature = "acme")]
#[test]
fn acme_enum_field_does_not_truncate_schema_traversal() {
    let keys = AutumnConfig::get_schema_keys();
    assert!(
        keys.contains_key("server.tls.acme"),
        "acme section must be in the schema"
    );
    assert!(
        keys.contains_key("database"),
        "database schema dropped: the acme enum truncated traversal"
    );
    assert!(keys["database"].contains("primary_url"));

    // The unknown-key validator must still flag a typo in a section declared
    // after the enum, with the edit-distance suggestion.
    let errs = AutumnConfig::validate_toml("[database]\nprimry_url = \"x\"\n", &keys);
    assert_eq!(
        errs,
        vec![(
            "database.primry_url".to_owned(),
            Some("database.primary_url".to_owned())
        )]
    );
}

#[test]
fn test_strict_config_startup_fails_on_typo() {
    let temp = tempfile::tempdir().unwrap();
    let config_path = temp.path().join("autumn.toml");
    std::fs::write(
        &config_path,
        "[database]\nprimry_url = \"postgres://localhost/db\"",
    )
    .unwrap();

    let env = FakeEnv(
        [
            ("AUTUMN_SERVER__STRICT_CONFIG".to_owned(), "true".to_owned()),
            (
                "AUTUMN_MANIFEST_DIR".to_owned(),
                temp.path().to_str().unwrap().to_owned(),
            ),
        ]
        .into(),
    );

    let res = AutumnConfig::load_with_env(&env);
    assert!(res.is_err());
    let err_str = format!("{:?}", res.err().unwrap());
    assert!(err_str.contains("primry_url"));
}

// Pinned to `prod`: the dev smart defaults inject `[storage]`, which would show up as an
// unknown top-level root and skew these assertions.
fn strict_prod_env_2063(temp: &std::path::Path) -> FakeEnv {
    FakeEnv(
        [
            ("AUTUMN_ENV".to_owned(), "prod".to_owned()),
            (
                "AUTUMN_MANIFEST_DIR".to_owned(),
                temp.to_str().unwrap().to_owned(),
            ),
        ]
        .into(),
    )
}

// #2063: the deploy CLI's lenient load accepts a plugin-owned top-level table under
// `strict_config`, while app boot still rejects it.
#[test]
fn deploy_cli_lenient_accepts_plugin_owned_top_level_root() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("autumn.toml"),
        "[server]\nstrict_config = true\n\n[media]\nmediamtx_host = \"cdn.example\"\n",
    )
    .unwrap();
    let env = strict_prod_env_2063(temp.path());

    // App boot stays strict: an unknown `[media]` root is a hard error.
    let strict = AutumnConfig::load_with_env(&env);
    assert!(
        strict.is_err(),
        "app boot must stay strict for unknown plugin roots: {strict:?}"
    );
    let strict_err = format!("{:?}", strict.err().unwrap());
    assert!(
        strict_err.contains("media"),
        "strict error should name the unknown root: {strict_err}"
    );

    // Deploy CLI accepts it as opaque (warn, not fail) so the project deploys.
    let lenient = AutumnConfig::load_with_env_lenient_unknown_roots(&env);
    assert!(
        lenient.is_ok(),
        "deploy CLI must accept plugin-owned [media] under strict_config: {lenient:?}"
    );
}

// #2063: any genuinely-unknown top-level root (not just `[media]`) is
// warn-not-fail under the lenient CLI load, and still fatal under app boot.
#[test]
fn deploy_cli_lenient_accepts_arbitrary_unknown_top_level_root() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("autumn.toml"),
        "[server]\nstrict_config = true\n\n[definitely_not_a_root]\nx = 1\n",
    )
    .unwrap();
    let env = strict_prod_env_2063(temp.path());

    assert!(
        AutumnConfig::load_with_env(&env).is_err(),
        "app boot must reject an unknown top-level root"
    );
    assert!(
        AutumnConfig::load_with_env_lenient_unknown_roots(&env).is_ok(),
        "deploy CLI must accept an unknown top-level root as opaque"
    );
}

// #2063: leniency covers top-level roots only; a typo inside a known section still fails.
#[test]
fn deploy_cli_lenient_still_rejects_known_section_typo() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("autumn.toml"),
        "[server]\nstrict_config = true\n\n[database]\nprimry_url = \"postgres://localhost/db\"\n",
    )
    .unwrap();
    let env = strict_prod_env_2063(temp.path());

    let res = AutumnConfig::load_with_env_lenient_unknown_roots(&env);
    assert!(
        res.is_err(),
        "known-section typo must still hard-fail under the lenient CLI load: {res:?}"
    );
    let err = format!("{:?}", res.err().unwrap());
    assert!(
        err.contains("primry_url"),
        "error should name the known-section typo: {err}"
    );
}

// #2063: malformed TOML is fatal everywhere — the lenient policy never
// softens a parse failure.
#[test]
fn deploy_cli_lenient_still_rejects_malformed_toml() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("autumn.toml"),
        "[server]\nstrict_config = true\n\nthis is not = = valid toml\n",
    )
    .unwrap();
    let env = strict_prod_env_2063(temp.path());

    assert!(
        AutumnConfig::load_with_env_lenient_unknown_roots(&env).is_err(),
        "malformed TOML must still fail under the lenient CLI load"
    );
}

// #2067: a profile-prefixed root (`[profile.prod.media]`) has an empty schema parent but is
// not a top-level root, so the lenient load rejects it, matching app boot.
#[test]
fn deploy_cli_lenient_still_rejects_profile_prefixed_root() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("autumn.toml"),
        "[server]\nstrict_config = true\n\n[profile.prod.media]\nmediamtx_host = \"cdn.example\"\n",
    )
    .unwrap();
    let env = strict_prod_env_2063(temp.path());

    let res = AutumnConfig::load_with_env_lenient_unknown_roots(&env);
    assert!(
        res.is_err(),
        "a profile-prefixed root ([profile.prod.media]) must stay strict under \
             the lenient CLI load — it is not a true top-level root and the deployed \
             app rejects it at boot: {res:?}"
    );
    let err = format!("{:?}", res.err().unwrap());
    assert!(
        err.contains("media"),
        "error should name the profile-prefixed root: {err}"
    );
}

// #2067: a profile-prefixed unknown root that no plugin owns also fails the lenient load.
#[test]
fn deploy_cli_lenient_still_rejects_profile_prefixed_unknown_root() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("autumn.toml"),
        "[server]\nstrict_config = true\n\n[profile.prod.definitely_unknown]\nx = 1\n",
    )
    .unwrap();
    let env = strict_prod_env_2063(temp.path());

    let res = AutumnConfig::load_with_env_lenient_unknown_roots(&env);
    assert!(
        res.is_err(),
        "a profile-prefixed unknown root must stay strict under the lenient CLI \
             load: {res:?}"
    );
    let err = format!("{:?}", res.err().unwrap());
    assert!(
        err.contains("definitely_unknown"),
        "error should name the profile-prefixed unknown root: {err}"
    );
}

// #2067: leniency applies only to a table. A scalar or array root is malformed and app boot
// rejects it, so the lenient load must too.
#[test]
fn deploy_cli_lenient_still_rejects_non_table_root() {
    // Scalar root: `media = "enabled"`.
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("autumn.toml"),
        "[server]\nstrict_config = true\n\nmedia = \"enabled\"\n",
    )
    .unwrap();
    let env = strict_prod_env_2063(temp.path());

    let res = AutumnConfig::load_with_env_lenient_unknown_roots(&env);
    assert!(
        res.is_err(),
        "a SCALAR top-level root (media = \"enabled\") must hard-fail under the \
             lenient CLI load — it is not a table and the deployed app rejects it at \
             boot: {res:?}"
    );
    let err = format!("{:?}", res.err().unwrap());
    assert!(
        err.contains("media"),
        "error should name the non-table root: {err}"
    );

    // Array root: `media = ["a", "b"]`.
    let temp2 = tempfile::tempdir().unwrap();
    std::fs::write(
        temp2.path().join("autumn.toml"),
        "[server]\nstrict_config = true\n\nmedia = [\"a\", \"b\"]\n",
    )
    .unwrap();
    let env2 = strict_prod_env_2063(temp2.path());

    let res2 = AutumnConfig::load_with_env_lenient_unknown_roots(&env2);
    assert!(
        res2.is_err(),
        "an ARRAY top-level root (media = [\"a\", \"b\"]) must hard-fail under the \
             lenient CLI load — it is not a table and the deployed app rejects it at \
             boot: {res2:?}"
    );
    let err2 = format!("{:?}", res2.err().unwrap());
    assert!(
        err2.contains("media"),
        "error should name the non-table root: {err2}"
    );
}

// #2067: a quoted-dotted top-level table (`["my.plugin"]`, from
// `config_section("my.plugin")`) is one top-level key, so the lenient load accepts it as app
// boot does, even though its rendered path `my.plugin` looks two-level.
#[test]
fn deploy_cli_lenient_accepts_quoted_dotted_top_level_root() {
    // `["my.plugin"]` is one top-level key containing a dot, not the two-level `[my.plugin]`.
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("autumn.toml"),
        "[server]\nstrict_config = true\n\n[\"my.plugin\"]\nenabled = true\n",
    )
    .unwrap();
    let env = strict_prod_env_2063(temp.path());

    let lenient = AutumnConfig::load_with_env_lenient_unknown_roots(&env);
    assert!(
        lenient.is_ok(),
        "deploy CLI must leniently accept a quoted-dotted TOP-LEVEL table root \
             ([\"my.plugin\"]) — it is a true top-level plugin root the app accepts at \
             boot, and top-level-ness is structural (empty parent path), not \
             `path.contains('.')`: {lenient:?}"
    );

    // The inline-table form must come before `[server]` to bind at the top level.
    let temp2 = tempfile::tempdir().unwrap();
    std::fs::write(
        temp2.path().join("autumn.toml"),
        "\"my.plugin\" = { enabled = true }\n\n[server]\nstrict_config = true\n",
    )
    .unwrap();
    let env2 = strict_prod_env_2063(temp2.path());
    assert!(
        AutumnConfig::load_with_env_lenient_unknown_roots(&env2).is_ok(),
        "deploy CLI must accept the inline-table quoted-dotted top-level root too"
    );
}

// #1890: a typo in a section the schema-walk fix newly validates (`[log]`) warns during the
// warn-first rollout instead of failing.
#[test]
fn post_database_section_typo_warns_but_does_not_fail() {
    let temp = tempfile::tempdir().unwrap();
    let config_path = temp.path().join("autumn.toml");
    std::fs::write(&config_path, "[log]\nbogus_zzz = true\n").unwrap();

    let env = FakeEnv(
        [
            ("AUTUMN_SERVER__STRICT_CONFIG".to_owned(), "true".to_owned()),
            // Not `dev`: its smart defaults inject a `[storage]` table that, with the `storage`
            // feature off, is itself an unknown root.
            ("AUTUMN_ENV".to_owned(), "prod".to_owned()),
            (
                "AUTUMN_MANIFEST_DIR".to_owned(),
                temp.path().to_str().unwrap().to_owned(),
            ),
        ]
        .into(),
    );

    let res = AutumnConfig::load_with_env(&env);
    assert!(
        res.is_ok(),
        "a post-database section typo must warn (not fail) under warn-first rollout: {res:?}"
    );
}

// #1890: `strict_config_enforce_all` turns the same typo into an error.
#[test]
fn post_database_section_typo_fails_under_enforce_all() {
    let temp = tempfile::tempdir().unwrap();
    let config_path = temp.path().join("autumn.toml");
    std::fs::write(
            &config_path,
            "[server]\nstrict_config = true\nstrict_config_enforce_all = true\n\n[log]\nbogus_zzz = true\n",
        )
        .unwrap();

    let env = FakeEnv(
        [
            // Not `dev`: its smart defaults inject a `[storage]` table that, with the `storage`
            // feature off, is itself an unknown root.
            ("AUTUMN_ENV".to_owned(), "prod".to_owned()),
            (
                "AUTUMN_MANIFEST_DIR".to_owned(),
                temp.path().to_str().unwrap().to_owned(),
            ),
        ]
        .into(),
    );

    let res = AutumnConfig::load_with_env(&env);
    assert!(
        res.is_err(),
        "strict_config_enforce_all must hard-fail the post-database typo"
    );
    let err_str = format!("{:?}", res.err().unwrap());
    assert!(
        err_str.contains("bogus_zzz"),
        "error should name the key: {err_str}"
    );
}

// #1890: sections validated before the fix (`[server]`) still fail on unknown keys.
#[test]
fn pre_database_section_typo_still_hard_fails() {
    let temp = tempfile::tempdir().unwrap();
    let config_path = temp.path().join("autumn.toml");
    std::fs::write(&config_path, "[server]\nbogus_zzz = true\n").unwrap();

    let env = FakeEnv(
        [
            ("AUTUMN_SERVER__STRICT_CONFIG".to_owned(), "true".to_owned()),
            // Not `dev`: its smart defaults inject a `[storage]` table that, with the `storage`
            // feature off, is itself an unknown root.
            ("AUTUMN_ENV".to_owned(), "prod".to_owned()),
            (
                "AUTUMN_MANIFEST_DIR".to_owned(),
                temp.path().to_str().unwrap().to_owned(),
            ),
        ]
        .into(),
    );

    let res = AutumnConfig::load_with_env(&env);
    assert!(
        res.is_err(),
        "an unknown [server] key must still hard-fail (pre-fix strictness preserved)"
    );
    let err_str = format!("{:?}", res.err().unwrap());
    assert!(
        err_str.contains("bogus_zzz"),
        "error should name the key: {err_str}"
    );
}

// ── Plugin config-section seam (#1974) ───────────────────────────────────
//
// Declared plugin roots such as `[media]` are exempt from the strict unknown-key check as
// known and opaque; every other unknown root still fails. Tests pin `AUTUMN_ENV=prod` so the
// dev smart defaults' `[storage]` root is not flagged too.

fn plugin_roots(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|s| (*s).to_owned()).collect()
}

fn strict_prod_env(dir: &std::path::Path, enforce_all: bool) -> FakeEnv {
    let mut vars = vec![
        ("AUTUMN_SERVER__STRICT_CONFIG".to_owned(), "true".to_owned()),
        ("AUTUMN_ENV".to_owned(), "prod".to_owned()),
        (
            "AUTUMN_MANIFEST_DIR".to_owned(),
            dir.to_str().unwrap().to_owned(),
        ),
    ];
    if enforce_all {
        vars.push((
            "AUTUMN_SERVER__STRICT_CONFIG_ENFORCE_ALL".to_owned(),
            "true".to_owned(),
        ));
    }
    FakeEnv(vars.into_iter().collect())
}

// A registered `[media]` root boots under strict_config.
#[test]
fn strict_config_accepts_registered_plugin_root() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("autumn.toml"),
        "[media]\nqueue = \"media\"\n[media.mediamtx]\napi_base = \"http://localhost:9997\"\n",
    )
    .unwrap();

    let env = strict_prod_env(temp.path(), false);
    let res = AutumnConfig::load_with_env_and_plugin_roots(&env, &plugin_roots(&["media"]));
    assert!(
        res.is_ok(),
        "a registered [media] root must boot under strict_config: {res:?}"
    );
}

// #2067: a registered quoted-dotted root (`["my.plugin"]`) is exempt at app boot too: the
// exemption matches the raw table key, so the dot is irrelevant. Deploy leniency agrees.
#[test]
fn strict_config_accepts_quoted_dotted_registered_plugin_root() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("autumn.toml"),
        "[\"my.plugin\"]\nenabled = true\n[\"my.plugin\".nested]\nx = 1\n",
    )
    .unwrap();

    let env = strict_prod_env(temp.path(), false);
    let res = AutumnConfig::load_with_env_and_plugin_roots(&env, &plugin_roots(&["my.plugin"]));
    assert!(
        res.is_ok(),
        "a registered quoted-dotted top-level root ([\"my.plugin\"]) must boot \
             under strict_config, exactly as deploy leniency accepts it: {res:?}"
    );
}

// A registered root written as a scalar or array is malformed, not the opaque table
// `config_section` declares. Exempting it would boot silently on default plugin config.
#[test]
fn strict_config_rejects_non_table_registered_plugin_root() {
    // Scalar root: `media = "enabled"`.
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("autumn.toml"), "media = \"enabled\"\n").unwrap();

    let env = strict_prod_env(temp.path(), false);
    let res = AutumnConfig::load_with_env_and_plugin_roots(&env, &plugin_roots(&["media"]));
    assert!(
        res.is_err(),
        "a scalar-valued registered root (media = \"enabled\") must hard-fail \
             under strict_config, not be exempted as an opaque table: {res:?}"
    );
    assert!(
        format!("{:?}", res.err().unwrap()).contains("media"),
        "error should name the malformed media root"
    );

    // Array root: `media = ["a", "b"]`.
    let temp_arr = tempfile::tempdir().unwrap();
    std::fs::write(
        temp_arr.path().join("autumn.toml"),
        "media = [\"a\", \"b\"]\n",
    )
    .unwrap();

    let env_arr = strict_prod_env(temp_arr.path(), false);
    let res_arr = AutumnConfig::load_with_env_and_plugin_roots(&env_arr, &plugin_roots(&["media"]));
    assert!(
        res_arr.is_err(),
        "an array-valued registered root (media = [\"a\", \"b\"]) must hard-fail \
             under strict_config, not be exempted as an opaque table: {res_arr:?}"
    );
    assert!(
        format!("{:?}", res_arr.err().unwrap()).contains("media"),
        "error should name the malformed media array root"
    );
}

// Without registration the same `[media]` root is still an unknown top-level
// key and hard-fails — the seam is fail-closed, not a blanket allow.
#[test]
fn strict_config_rejects_unregistered_plugin_root() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("autumn.toml"),
        "[media]\nqueue = \"media\"\n",
    )
    .unwrap();

    let env = strict_prod_env(temp.path(), false);
    let res = AutumnConfig::load_with_env_and_plugin_roots(&env, &BTreeSet::new());
    assert!(
        res.is_err(),
        "an unregistered [media] root must still hard-fail under strict_config"
    );
    assert!(format!("{:?}", res.err().unwrap()).contains("media"));
}

// Registering `[media]` does not weaken the check for OTHER unknown roots: a
// genuinely-unknown top-level table still hard-fails.
#[test]
fn strict_config_still_rejects_other_unknown_root_when_plugin_registered() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("autumn.toml"),
        "[media]\nqueue = \"media\"\n\n[definitely_not_a_root]\nx = 1\n",
    )
    .unwrap();

    let env = strict_prod_env(temp.path(), false);
    let res = AutumnConfig::load_with_env_and_plugin_roots(&env, &plugin_roots(&["media"]));
    assert!(
        res.is_err(),
        "an unrelated unknown root must still hard-fail even with [media] registered"
    );
    let err_str = format!("{:?}", res.err().unwrap());
    assert!(
        err_str.contains("definitely_not_a_root"),
        "error should name the unknown root: {err_str}"
    );
}

// A registered root is OPAQUE: even with `strict_config_enforce_all` set,
// arbitrary nested children of `[media]` are never descended into and so are
// never flagged — the plugin owns validation of its own subtree.
#[test]
fn registered_plugin_root_is_opaque_under_enforce_all() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("autumn.toml"),
        "[media]\nwholly_made_up = true\n[media.deeply.nested]\nalso_bogus = 42\n",
    )
    .unwrap();

    let env = strict_prod_env(temp.path(), true);
    let res = AutumnConfig::load_with_env_and_plugin_roots(&env, &plugin_roots(&["media"]));
    assert!(
        res.is_ok(),
        "enforce_all must NOT flag children of a registered opaque root: {res:?}"
    );
}

// The exemption covers only the top-level `[media]`: the plugin reads only `root.media`,
// without the profile merge, so `[profile.prod.media]` must fail rather than boot on
// defaults.
#[test]
fn strict_config_still_rejects_profile_prefixed_plugin_root() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("autumn.toml"),
        "[profile.prod.media]\nwholly_made_up = true\n\
             [profile.prod.media.deeply.nested]\nalso_bogus = 42\n",
    )
    .unwrap();

    let env = strict_prod_env(temp.path(), true);
    let res = AutumnConfig::load_with_env_and_plugin_roots(&env, &plugin_roots(&["media"]));
    assert!(
        res.is_err(),
        "a profile-prefixed plugin root ([profile.prod.media]) must stay strict \
             and be rejected — the plugin reads only the top-level [media] table, so \
             exempting the profile layer would boot silently on default config: {res:?}"
    );
    let err_str = format!("{:?}", res.err().unwrap());
    assert!(
        err_str.contains("media"),
        "error should name the media/profile root: {err_str}"
    );
}

// A non-plugin unknown root under a profile prefix still fails against the root schema.
#[test]
fn strict_config_rejects_profile_prefixed_unknown_root() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("autumn.toml"),
        "[profile.prod.definitely_not_a_root]\nx = 1\n",
    )
    .unwrap();

    let env = strict_prod_env(temp.path(), false);
    let res = AutumnConfig::load_with_env_and_plugin_roots(&env, &plugin_roots(&["media"]));
    assert!(
        res.is_err(),
        "a profile-prefixed genuinely-unknown root must still hard-fail even \
             with [media] registered (the fix must not blanket-allow profile subtrees)"
    );
    let err_str = format!("{:?}", res.err().unwrap());
    assert!(
        err_str.contains("definitely_not_a_root"),
        "error should name the unknown root: {err_str}"
    );
}

// Non-strict config tolerates `[media]` with no roots registered. `prod` turns
// strict_config on (#3057), so the test turns it off explicitly.
#[test]
fn non_strict_config_tolerates_media_root_without_registration() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(
        temp.path().join("autumn.toml"),
        "[server]\nstrict_config = false\n\n[media]\nqueue = \"media\"\n",
    )
    .unwrap();

    let env = FakeEnv(
        [
            ("AUTUMN_ENV".to_owned(), "prod".to_owned()),
            (
                "AUTUMN_MANIFEST_DIR".to_owned(),
                temp.path().to_str().unwrap().to_owned(),
            ),
        ]
        .into(),
    );
    let res = AutumnConfig::load_with_env_and_plugin_roots(&env, &BTreeSet::new());
    assert!(
        res.is_ok(),
        "non-strict config must tolerate an unregistered [media] root: {res:?}"
    );
}

// A malformed `[profile]` entry (error path `profile.dev`) is a structural error
// and must hard-fail under strict_config, while a typo in a section only covered
// since #1890 (`[resilience]`) still only warns with enforce_all off.
#[test]
fn malformed_profile_entry_still_hard_fails() {
    // `dev = "prod"` is a scalar where a profile table is expected.
    let temp = tempfile::tempdir().unwrap();
    let config_path = temp.path().join("autumn.toml");
    std::fs::write(&config_path, "[profile]\ndev = \"prod\"\n").unwrap();

    let env = FakeEnv(
        [
            ("AUTUMN_SERVER__STRICT_CONFIG".to_owned(), "true".to_owned()),
            // Non-dev profile: the `dev` smart defaults inject a feature-gated
            // `[storage]` table that would fail first.
            ("AUTUMN_ENV".to_owned(), "prod".to_owned()),
            (
                "AUTUMN_MANIFEST_DIR".to_owned(),
                temp.path().to_str().unwrap().to_owned(),
            ),
        ]
        .into(),
    );

    let res = AutumnConfig::load_with_env(&env);
    assert!(
        res.is_err(),
        "a malformed [profile] entry is a structural error that must keep \
             hard-failing under strict_config (not be demoted to warn-only): {res:?}"
    );
    assert!(
        matches!(res.err().unwrap(), ConfigError::Validation(_)),
        "malformed profile entry must fail as a validation error"
    );

    // A typo in a section covered since #1890 still only warns.
    let temp2 = tempfile::tempdir().unwrap();
    let config_path2 = temp2.path().join("autumn.toml");
    std::fs::write(&config_path2, "[resilience]\nboguz = 1\n").unwrap();

    let env2 = FakeEnv(
        [
            ("AUTUMN_SERVER__STRICT_CONFIG".to_owned(), "true".to_owned()),
            // Non-dev profile: the `dev` smart defaults inject a `[storage]` table
            // that would hard-fail when the storage feature is off.
            ("AUTUMN_ENV".to_owned(), "prod".to_owned()),
            (
                "AUTUMN_MANIFEST_DIR".to_owned(),
                temp2.path().to_str().unwrap().to_owned(),
            ),
        ]
        .into(),
    );

    let res2 = AutumnConfig::load_with_env(&env2);
    assert!(
        res2.is_ok(),
        "a newly-#1890-covered section typo must still only warn under \
             strict_config (enforce_all off), proving the profile fix is narrow: {res2:?}"
    );
}

// `"prod.eu"` is one TOML key with a literal dot, so a typo under
// `[profile."prod.eu".server]` has schema parent `server` and must hard-fail.
// Splitting the joined path on dots would misclassify it as warn-only. The same
// typo under a section covered since #1890 (`resilience`) still only warns.
#[test]
fn dotted_profile_name_preserves_strictness() {
    let temp = tempfile::tempdir().unwrap();
    let config_path = temp.path().join("autumn.toml");
    std::fs::write(
        &config_path,
        "[profile.\"prod.eu\".server]\nbogus_zzz = true\n",
    )
    .unwrap();

    let env = FakeEnv(
        [
            ("AUTUMN_SERVER__STRICT_CONFIG".to_owned(), "true".to_owned()),
            // Non-dev profile: the `dev` smart defaults inject a feature-gated
            // `[storage]` table that would fail first.
            ("AUTUMN_ENV".to_owned(), "prod".to_owned()),
            (
                "AUTUMN_MANIFEST_DIR".to_owned(),
                temp.path().to_str().unwrap().to_owned(),
            ),
        ]
        .into(),
    );

    let res = AutumnConfig::load_with_env(&env);
    assert!(
        res.is_err(),
        "a [server] typo under a quoted dotted profile name must hard-fail \
             (pre-#1890 strictness must not be downgraded by string-splitting the \
             joined path): {res:?}"
    );
    let err_str = format!("{:?}", res.err().unwrap());
    assert!(
        err_str.contains("server") && err_str.contains("bogus_zzz"),
        "hard-fail must be for the [server] typo (right reason): {err_str}"
    );

    let temp2 = tempfile::tempdir().unwrap();
    let config_path2 = temp2.path().join("autumn.toml");
    std::fs::write(
        &config_path2,
        "[profile.\"prod.eu\".resilience]\nboguz = 1\n",
    )
    .unwrap();

    let env2 = FakeEnv(
        [
            ("AUTUMN_SERVER__STRICT_CONFIG".to_owned(), "true".to_owned()),
            ("AUTUMN_ENV".to_owned(), "prod".to_owned()),
            (
                "AUTUMN_MANIFEST_DIR".to_owned(),
                temp2.path().to_str().unwrap().to_owned(),
            ),
        ]
        .into(),
    );

    let res2 = AutumnConfig::load_with_env(&env2);
    assert!(
        res2.is_ok(),
        "a newly-#1890-covered section typo under a quoted dotted profile name \
             must still only warn under strict_config (enforce_all off): {res2:?}"
    );
}

// `database.statement_timeout` accepts a duration string or integer milliseconds.
#[test]
fn statement_timeout_duration_field_loads() {
    let temp = tempfile::tempdir().unwrap();
    let config_path = temp.path().join("autumn.toml");

    std::fs::write(&config_path, "[database]\nstatement_timeout = \"30s\"\n").unwrap();
    let env = FakeEnv(
        [(
            "AUTUMN_MANIFEST_DIR".to_owned(),
            temp.path().to_str().unwrap().to_owned(),
        )]
        .into(),
    );
    let config = AutumnConfig::load_with_env(&env).expect("config with duration string must load");
    assert_eq!(
        config.database.statement_timeout,
        Some(std::time::Duration::from_secs(30))
    );

    // Integer form is interpreted as milliseconds.
    std::fs::write(&config_path, "[database]\nstatement_timeout = 250\n").unwrap();
    let config = AutumnConfig::load_with_env(&env).expect("config with integer duration must load");
    assert_eq!(
        config.database.statement_timeout,
        Some(std::time::Duration::from_millis(250))
    );
}

#[test]
fn should_warn_total_connections_at_and_above_threshold() {
    assert!(should_warn_total_connections(100, 100));
    assert!(should_warn_total_connections(250, 100));
    assert!(!should_warn_total_connections(99, 100));
}

#[test]
fn should_warn_total_connections_zero_threshold_disables() {
    assert!(!should_warn_total_connections(0, 0));
    assert!(!should_warn_total_connections(10_000, 0));
}

#[test]
fn the_connection_warning_speaks_sqlite_to_a_sqlite_app() {
    let sqlite_backend = ConnectionBackend::Sqlite { databases: 65 };
    let sqlite = total_connections_warning(266, 100, sqlite_backend).expect("warns");
    assert!(!sqlite.contains("Postgres"), "{sqlite}");
    assert!(sqlite.contains("266"), "{sqlite}");
    assert!(sqlite.contains("database.fleet.max_open"), "{sqlite}");
    assert!(sqlite.contains("max_connections_warn_threshold = 0"));
    let postgres = total_connections_warning(266, 100, ConnectionBackend::Postgres).expect("warns");
    assert!(postgres.contains("Postgres"), "{postgres}");
    assert!(total_connections_warning(99, 100, sqlite_backend).is_none());
    assert!(total_connections_warning(10_000, 0, ConnectionBackend::Postgres).is_none());
}

#[test]
fn the_sqlite_warning_gives_the_open_file_count() {
    // On SQLite the budget is open files, not connections.
    // 64 fleet files x 2 connections, plus a control file with 10.
    let backend = ConnectionBackend::Sqlite { databases: 65 };
    let message = total_connections_warning(138, 100, backend).expect("warns");
    // 2 x 138 (database and -wal) + 65 (-shm).
    assert!(message.contains("about 341 files open"), "{message}");
    assert!(message.contains("-wal"), "{message}");
    assert!(message.contains("soft limit"), "{message}");
    assert!(message.contains("ulimit -n"), "{message}");
    assert!(!message.contains("Postgres"), "{message}");
}

#[test]
fn the_open_file_warning_fires_below_the_connection_threshold() {
    // 99 connections stay under the connection threshold of 100, but
    // their 297 files pass a limit of 256 (the macOS default).
    let files = sqlite_open_files(99, 99);
    assert!(
        total_connections_warning(99, 100, ConnectionBackend::Sqlite { databases: 99 }).is_none()
    );
    let message = open_files_warning(files, Some(256), 100).expect("warns");
    assert!(message.contains("about 297 files"), "{message}");
    assert!(message.contains("limit of 256"), "{message}");
    assert!(message.contains("ulimit -n"), "{message}");
    assert!(message.contains("soft limit"), "{message}");
    assert!(message.contains("max_connections_warn_threshold = 0"));
}

#[test]
fn the_open_file_warning_fires_at_eighty_percent_of_the_limit() {
    // 80%: the process also needs files for sockets and logs.
    assert!(open_files_warning(205, Some(256), 100).is_some());
    assert!(open_files_warning(204, Some(256), 100).is_none());
    assert!(open_files_warning(100, Some(1024), 100).is_none());
}

#[test]
fn the_open_file_warning_needs_a_limit_and_a_threshold() {
    assert!(open_files_warning(10_000, None, 100).is_none(), "no limit");
    assert!(
        open_files_warning(10_000, Some(256), 0).is_none(),
        "silenced"
    );
    assert!(open_files_warning(usize::MAX, Some(u64::MAX), 100).is_some());
}

#[cfg(unix)]
#[test]
fn the_open_file_limit_reads_the_process_limit() {
    // `None` only for an unlimited process.
    assert!(open_file_limit().is_none_or(|limit| limit > 0));
}

#[test]
fn sqlite_open_files_counts_two_per_connection_and_one_per_database() {
    assert_eq!(sqlite_open_files(0, 0), 0);
    assert_eq!(
        sqlite_open_files(2, 1),
        5,
        "the fleet guide's 2 x pool_size + 1"
    );
    assert_eq!(sqlite_open_files(128, 64), 64 * 5);
    assert_eq!(sqlite_open_files(usize::MAX, 1), usize::MAX, "saturates");
}

#[test]
fn database_config_default_warn_threshold_is_100() {
    assert_eq!(
        DatabaseConfig::default().max_connections_warn_threshold,
        100
    );
}

/// Mock loader for tests — returns a hand-built config without touching disk.
struct MockConfigLoader {
    config: AutumnConfig,
}

impl ConfigLoader for MockConfigLoader {
    async fn load(&self) -> Result<AutumnConfig, ConfigError> {
        Ok(self.config.clone())
    }
}

#[tokio::test]
async fn config_loader_trait_returns_supplied_config() {
    let mut custom = AutumnConfig::default();
    custom.server.port = 9999;
    custom.profile = Some("integration-test".to_owned());

    let loader = MockConfigLoader {
        config: custom.clone(),
    };
    let resolved = loader.load().await.expect("mock loader should succeed");

    assert_eq!(resolved.server.port, 9999);
    assert_eq!(resolved.profile.as_deref(), Some("integration-test"));
}

#[test]
fn validate_does_not_error_on_redis_backend_without_url() {
    // Session backend validation lives in `build_session_layer`, which a custom
    // store from `with_session_store(...)` short-circuits. `validate()` checks
    // config shape only, so it must accept this combination.
    let mut config = AutumnConfig::default();
    config.session.backend = crate::session::SessionBackend::Redis;
    config.session.redis.url = None;

    config.validate().expect(
        "validate() must accept redis-backend-without-url so custom \
             session store overrides aren't blocked at boot",
    );
}

#[tokio::test]
async fn default_toml_env_loader_succeeds_without_files() {
    // No autumn.toml in the test runner's pwd: the loader falls back to defaults.
    let loader = TomlEnvConfigLoader::new();
    let resolved = loader.load().await.expect("default loader should succeed");
    assert_eq!(resolved.server.port, 3000);
}

#[test]
fn database_config_validate_none() {
    let config = DatabaseConfig {
        url: None,
        ..Default::default()
    };
    assert!(config.validate().is_ok());
}

#[test]
fn database_config_validate_valid_postgres() {
    let config = DatabaseConfig {
        url: Some("postgres://user:pass@localhost:5432/db".to_string()),
        ..Default::default()
    };
    assert!(config.validate().is_ok());
}

#[test]
fn database_config_validate_valid_postgresql() {
    let config = DatabaseConfig {
        url: Some("postgresql://user:pass@localhost:5432/db".to_string()),
        ..Default::default()
    };
    assert!(config.validate().is_ok());
}

#[test]
fn database_config_validate_invalid_scheme() {
    let config = DatabaseConfig {
        url: Some("mysql://user:pass@localhost:3306/db".to_string()),
        ..Default::default()
    };
    let result = config.validate();
    assert!(result.is_err());
    match result {
        Err(ConfigError::Validation(msg)) => {
            assert!(msg.contains("must start with postgres:// or postgresql://"));
        }
        _ => panic!("Expected ConfigError::Validation"),
    }
}

// This error reaches `tracing::error!`, so under `log.format = "json"` anything
// it names lands in the structured log stream.
#[test]
fn database_config_validate_does_not_echo_credentials() {
    for url in [
        "mysql://user:hunter2@localhost:3306/db",
        "redis://:hunter2@localhost:6379",
        "amqp://app:hunter2@broker/vhost",
    ] {
        let config = DatabaseConfig {
            url: Some(url.to_owned()),
            ..Default::default()
        };
        let Err(ConfigError::Validation(msg)) = config.validate() else {
            panic!("{url} must be refused");
        };
        assert!(!msg.contains("hunter2"), "password leaked in: {msg}");
        // Still names the host, so the operator knows which URL to fix.
        assert!(msg.contains("localhost") || msg.contains("broker"), "{msg}");
    }
}

#[test]
fn database_shard_url_validation_does_not_echo_credentials() {
    let config = DatabaseConfig {
        shards: vec![ShardConfig {
            name: "shard0".to_owned(),
            primary_url: "mysql://user:hunter2@localhost:3306/db".to_owned(),
            slots: None,
            replica_url: None,
            primary_pool_size: None,
            replica_pool_size: None,
            replica_fallback: None,
        }],
        ..Default::default()
    };
    let Err(ConfigError::Validation(msg)) = config.validate() else {
        panic!("a non-Postgres shard url must be refused");
    };
    assert!(!msg.contains("hunter2"), "password leaked in: {msg}");
}

#[test]
fn server_defaults() {
    let config = ServerConfig::default();
    assert_eq!(config.port, 3000);
    assert_eq!(config.host, "127.0.0.1");
    assert_eq!(config.shutdown_timeout_secs, 30);
}

#[test]
fn database_defaults() {
    let config = DatabaseConfig::default();
    assert!(config.url.is_none());
    assert_eq!(config.pool_size, 10);
    assert_eq!(config.connect_timeout_secs, 5);
}

#[test]
fn database_validate_none_url_is_ok() {
    let config = DatabaseConfig {
        url: None,
        ..Default::default()
    };
    assert!(config.validate().is_ok());
}

#[test]
fn database_validate_postgres_url_is_ok() {
    let config = DatabaseConfig {
        url: Some("postgres://user:pass@localhost/db".to_string()),
        ..Default::default()
    };
    assert!(config.validate().is_ok());
}

#[test]
fn database_validate_postgresql_url_is_ok() {
    let config = DatabaseConfig {
        url: Some("postgresql://user:pass@localhost/db".to_string()),
        ..Default::default()
    };
    assert!(config.validate().is_ok());
}

#[test]
fn database_validate_invalid_url_is_err() {
    let config = DatabaseConfig {
        url: Some("mysql://user:pass@localhost/db".to_string()),
        ..Default::default()
    };
    let result = config.validate();
    assert!(result.is_err());
    if let Err(ConfigError::Validation(msg)) = result {
        assert!(msg.contains("Invalid database URL"));
        assert!(msg.contains("must start with postgres:// or postgresql://"));
    } else {
        panic!("Expected ConfigError::Validation");
    }
}

#[test]
fn database_topology_deserializes_primary_and_replica_urls() {
    let config: AutumnConfig = toml::from_str(
        r#"
[database]
primary_url = "postgres://primary.example/app"
replica_url = "postgres://replica.example/app"
primary_pool_size = 12
replica_pool_size = 4
replica_fallback = "primary"
"#,
    )
    .expect("database topology config should parse");

    assert_eq!(
        config.database.primary_url.as_deref(),
        Some("postgres://primary.example/app")
    );
    assert_eq!(
        config.database.replica_url.as_deref(),
        Some("postgres://replica.example/app")
    );
    assert_eq!(config.database.primary_pool_size, Some(12));
    assert_eq!(config.database.replica_pool_size, Some(4));
    assert_eq!(config.database.replica_fallback, ReplicaFallback::Primary);
    assert_eq!(
        config.database.effective_primary_url(),
        Some("postgres://primary.example/app")
    );
    assert_eq!(config.database.effective_primary_pool_size(), 12);
    assert_eq!(config.database.effective_replica_pool_size(), 4);
}

#[test]
fn database_topology_keeps_url_as_single_primary_compatibility_path() {
    let config: AutumnConfig = toml::from_str(
        r#"
[database]
url = "postgres://single.example/app"
pool_size = 7
"#,
    )
    .expect("legacy database.url config should parse");

    assert_eq!(
        config.database.effective_primary_url(),
        Some("postgres://single.example/app")
    );
    assert_eq!(config.database.effective_primary_pool_size(), 7);
    assert_eq!(config.database.effective_replica_pool_size(), 7);
    assert!(config.database.replica_url.is_none());
}

#[test]
fn database_topology_rejects_replica_without_primary() {
    let config = DatabaseConfig {
        replica_url: Some("postgres://replica.example/app".to_owned()),
        ..Default::default()
    };

    let result = config.validate();

    assert!(result.is_err());
    let Err(ConfigError::Validation(message)) = result else {
        panic!("expected database topology validation error");
    };
    assert!(message.contains("database.replica_url"));
    assert!(message.contains("database.primary_url"));
}

#[test]
fn time_zone_identifier_env_override_applies() {
    let env = MockEnv::new().with("AUTUMN_TIME_ZONE__IDENTIFIER", "America/New_York");
    let mut config = AutumnConfig::default();
    assert_eq!(config.time_zone.identifier, "UTC");

    config.apply_env_overrides_with_env(&env);

    assert_eq!(config.time_zone.identifier, "America/New_York");
    assert!(config.time_zone.validate().is_ok());
}

#[test]
fn alerts_severities_env_overrides_apply() {
    let env = MockEnv::new()
        .with("AUTUMN_ALERTS__SLACK_SEVERITIES", "critical")
        .with("AUTUMN_ALERTS__PAGERDUTY_SEVERITIES", "all")
        .with("AUTUMN_ALERTS__DISCORD_SEVERITIES", "critical");
    let mut config = AutumnConfig::default();
    assert_eq!(
        config.alerts.slack_severities,
        crate::alerts::AlertRouting::All
    );

    config.apply_env_overrides_with_env(&env);

    assert_eq!(
        config.alerts.slack_severities,
        crate::alerts::AlertRouting::Critical,
        "AUTUMN_ALERTS__SLACK_SEVERITIES=critical must set the Slack channel routing"
    );
    assert_eq!(
        config.alerts.discord_severities,
        crate::alerts::AlertRouting::Critical
    );
    assert_eq!(
        config.alerts.pagerduty_severities,
        crate::alerts::AlertRouting::All
    );
}

#[test]
fn database_topology_env_overrides_role_fields() {
    let env = MockEnv::new()
        .with("AUTUMN_DATABASE__PRIMARY_URL", "postgres://primary.env/app")
        .with("AUTUMN_DATABASE__REPLICA_URL", "postgres://replica.env/app")
        .with("AUTUMN_DATABASE__PRIMARY_POOL_SIZE", "9")
        .with("AUTUMN_DATABASE__REPLICA_POOL_SIZE", "3")
        .with("AUTUMN_DATABASE__REPLICA_FALLBACK", "primary");
    let mut config = AutumnConfig::default();

    config.apply_env_overrides_with_env(&env);

    assert_eq!(
        config.database.primary_url.as_deref(),
        Some("postgres://primary.env/app")
    );
    assert_eq!(
        config.database.replica_url.as_deref(),
        Some("postgres://replica.env/app")
    );
    assert_eq!(config.database.primary_pool_size, Some(9));
    assert_eq!(config.database.replica_pool_size, Some(3));
    assert_eq!(config.database.replica_fallback, ReplicaFallback::Primary);
}

#[test]
fn database_shards_parse_from_toml_with_effective_fallbacks() {
    let config: AutumnConfig = toml::from_str(
        r#"
[database]
primary_url = "postgres://control.example/app"
pool_size = 8
replica_fallback = "primary"

[[database.shards]]
name = "shard0"
primary_url = "postgres://shard0.example/app"

[[database.shards]]
name = "shard1"
primary_url = "postgres://shard1.example/app"
replica_url = "postgres://shard1-ro.example/app"
primary_pool_size = 3
replica_pool_size = 2
replica_fallback = "fail_readiness"
"#,
    )
    .expect("sharded database config should parse");

    let db = &config.database;
    assert!(db.has_shards());
    assert_eq!(db.shards.len(), 2);

    let shard0 = &db.shards[0];
    assert_eq!(shard0.name, "shard0");
    assert_eq!(shard0.primary_url, "postgres://shard0.example/app");
    assert!(shard0.replica_url.is_none());
    // Unset shard fields fall back to the [database] defaults.
    assert_eq!(shard0.effective_primary_pool_size(db), 8);
    assert_eq!(shard0.effective_replica_pool_size(db), 8);
    assert_eq!(
        shard0.effective_replica_fallback(db),
        ReplicaFallback::Primary
    );

    let shard1 = &db.shards[1];
    assert_eq!(shard1.effective_primary_pool_size(db), 3);
    assert_eq!(shard1.effective_replica_pool_size(db), 2);
    assert_eq!(
        shard1.effective_replica_fallback(db),
        ReplicaFallback::FailReadiness
    );

    config.validate().expect("sharded config should validate");
}

#[test]
fn database_shards_default_to_empty() {
    let config = AutumnConfig::default();
    assert!(!config.database.has_shards());
    assert!(config.database.shards.is_empty());
}

#[test]
fn database_shard_env_overrides_existing_entry_fields() {
    let mut config: AutumnConfig = toml::from_str(
        r#"
[[database.shards]]
name = "shard0"
primary_url = "postgres://toml.example/app"
"#,
    )
    .expect("config should parse");
    let env = MockEnv::new()
        .with(
            "AUTUMN_DATABASE__SHARDS__0__PRIMARY_URL",
            "postgres://env.example/app",
        )
        .with(
            "AUTUMN_DATABASE__SHARDS__0__REPLICA_URL",
            "postgres://env-ro.example/app",
        )
        .with("AUTUMN_DATABASE__SHARDS__0__PRIMARY_POOL_SIZE", "5")
        .with("AUTUMN_DATABASE__SHARDS__0__REPLICA_FALLBACK", "primary");

    config.apply_env_overrides_with_env(&env);

    let shard = &config.database.shards[0];
    assert_eq!(shard.name, "shard0");
    assert_eq!(shard.primary_url, "postgres://env.example/app");
    assert_eq!(
        shard.replica_url.as_deref(),
        Some("postgres://env-ro.example/app")
    );
    assert_eq!(shard.primary_pool_size, Some(5));
    assert_eq!(shard.replica_fallback, Some(ReplicaFallback::Primary));
}

#[test]
fn database_shard_env_appends_new_entry_when_name_and_primary_url_present() {
    let mut config = AutumnConfig::default();
    let env = MockEnv::new()
        .with("AUTUMN_DATABASE__SHARDS__0__NAME", "shard0")
        .with(
            "AUTUMN_DATABASE__SHARDS__0__PRIMARY_URL",
            "postgres://shard0.env/app",
        )
        .with("AUTUMN_DATABASE__SHARDS__1__NAME", "shard1")
        .with(
            "AUTUMN_DATABASE__SHARDS__1__PRIMARY_URL",
            "postgres://shard1.env/app",
        )
        // Index 3 is unreachable because index 2 is absent: probing stops.
        .with("AUTUMN_DATABASE__SHARDS__3__NAME", "orphan")
        .with(
            "AUTUMN_DATABASE__SHARDS__3__PRIMARY_URL",
            "postgres://orphan.env/app",
        );

    config.apply_env_overrides_with_env(&env);

    assert_eq!(config.database.shards.len(), 2);
    assert_eq!(config.database.shards[0].name, "shard0");
    assert_eq!(config.database.shards[1].name, "shard1");
}

#[test]
fn database_shard_env_does_not_append_incomplete_entry() {
    let mut config = AutumnConfig::default();
    // NAME without PRIMARY_URL is not enough to create a shard.
    let env = MockEnv::new().with("AUTUMN_DATABASE__SHARDS__0__NAME", "shard0");

    config.apply_env_overrides_with_env(&env);

    assert!(config.database.shards.is_empty());
}

fn shard(name: &str, primary_url: &str) -> ShardConfig {
    ShardConfig {
        name: name.to_owned(),
        primary_url: primary_url.to_owned(),
        slots: None,
        replica_url: None,
        primary_pool_size: None,
        replica_pool_size: None,
        replica_fallback: None,
    }
}

fn shard_with_slots(name: &str, primary_url: &str, slots: &[&str]) -> ShardConfig {
    let mut config = shard(name, primary_url);
    config.slots = Some(
        slots
            .iter()
            .map(|spec| SlotSpec::Range((*spec).to_owned()))
            .collect(),
    );
    config
}

#[test]
fn slot_spec_expands_indices_and_ranges() {
    assert_eq!(SlotSpec::Index(5).expand().unwrap(), vec![5]);
    assert_eq!(SlotSpec::Range("7".to_owned()).expand().unwrap(), vec![7]);
    assert_eq!(
        SlotSpec::Range("3-6".to_owned()).expand().unwrap(),
        vec![3, 4, 5, 6]
    );
    assert!(SlotSpec::Range("6-3".to_owned()).expand().is_err());
    assert!(SlotSpec::Range("x-3".to_owned()).expand().is_err());
    assert!(SlotSpec::Range(String::new()).expand().is_err());
}

#[test]
fn slot_map_auto_splits_contiguously_by_declaration_order() {
    let config = DatabaseConfig {
        shards: vec![
            shard("a", "postgres://a/app"),
            shard("b", "postgres://b/app"),
            shard("c", "postgres://c/app"),
        ],
        ..Default::default()
    };
    let map = config
        .resolved_slot_map()
        .expect("auto-split should resolve");
    assert_eq!(map.len(), usize::from(SLOT_COUNT));
    // slot * 3 / 16384 — contiguous, near-even thirds.
    assert_eq!((map[0], map[5461]), (0, 0));
    assert_eq!((map[5462], map[10922]), (1, 1));
    assert_eq!((map[10923], map[16383]), (2, 2));
    assert!(map.windows(2).all(|w| w[0] <= w[1]), "must be contiguous");
    for owner in 0..3 {
        let count = map.iter().filter(|&&o| o == owner).count();
        assert!(
            (5461..=5462).contains(&count),
            "shard {owner} owns {count} slots (expected near-even split)"
        );
    }
}

#[test]
fn slot_map_uses_explicit_assignments_regardless_of_order() {
    let config = DatabaseConfig {
        shards: vec![
            shard_with_slots("late", "postgres://late/app", &["8192-16383"]),
            shard_with_slots("early", "postgres://early/app", &["0-8191"]),
        ],
        ..Default::default()
    };
    let map = config
        .resolved_slot_map()
        .expect("explicit map should resolve");
    assert!(map[..8192].iter().all(|&owner| owner == 1));
    assert!(map[8192..].iter().all(|&owner| owner == 0));
}

#[test]
fn slot_map_allows_drained_shard_with_empty_slots() {
    let config = DatabaseConfig {
        shards: vec![
            shard_with_slots("live", "postgres://live/app", &["0-16383"]),
            shard_with_slots("drained", "postgres://drained/app", &[]),
        ],
        ..Default::default()
    };
    let map = config
        .resolved_slot_map()
        .expect("drained shard is allowed");
    assert_eq!(map.len(), usize::from(SLOT_COUNT));
    assert!(map.iter().all(|&owner| owner == 0));
}

#[test]
fn slot_map_rejects_mixed_declared_and_undeclared_slots() {
    let config = DatabaseConfig {
        shards: vec![
            shard_with_slots("a", "postgres://a/app", &["0-16383"]),
            shard("b", "postgres://b/app"),
        ],
        ..Default::default()
    };
    assert!(config.resolved_slot_map().is_err());
}

#[test]
fn slot_map_rejects_overlap_gap_and_out_of_range() {
    // Overlap.
    let config = DatabaseConfig {
        shards: vec![
            shard_with_slots("a", "postgres://a/app", &["0-8192"]),
            shard_with_slots("b", "postgres://b/app", &["8192-16383"]),
        ],
        ..Default::default()
    };
    let Err(ConfigError::Validation(message)) = config.resolved_slot_map() else {
        panic!("overlapping slots should fail");
    };
    assert!(message.contains("already owned"));

    // Gap — reported as compact ranges, not thousands of indices.
    let config = DatabaseConfig {
        shards: vec![
            shard_with_slots("a", "postgres://a/app", &["0-8000"]),
            shard_with_slots("b", "postgres://b/app", &["8192-16383"]),
        ],
        ..Default::default()
    };
    let Err(ConfigError::Validation(message)) = config.resolved_slot_map() else {
        panic!("uncovered slots should fail");
    };
    assert!(message.contains("unassigned"));
    assert!(message.contains("8001-8191"), "got: {message}");

    // Out of range.
    let config = DatabaseConfig {
        shards: vec![shard_with_slots("a", "postgres://a/app", &["0-16384"])],
        ..Default::default()
    };
    assert!(config.resolved_slot_map().is_err());
}

#[test]
fn slot_map_rejects_more_shards_than_slots() {
    let config = DatabaseConfig {
        shards: (0..=usize::from(SLOT_COUNT))
            .map(|i| shard(&format!("s{i}"), "postgres://s/app"))
            .collect(),
        ..Default::default()
    };
    let Err(ConfigError::Validation(message)) = config.resolved_slot_map() else {
        panic!("more shards than slots cannot auto-split");
    };
    assert!(message.contains("at most"), "got: {message}");
}

#[test]
fn slots_parse_from_toml_ints_and_ranges() {
    let config: AutumnConfig = toml::from_str(
        r#"
[[database.shards]]
name = "a"
primary_url = "postgres://a/app"
slots = ["0-8191", 8192, "8193"]

[[database.shards]]
name = "b"
primary_url = "postgres://b/app"
slots = ["8194-16383"]
"#,
    )
    .expect("slots config should parse");
    let map = config
        .database
        .resolved_slot_map()
        .expect("mixed int/range specs should resolve");
    assert!(map[..8194].iter().all(|&owner| owner == 0));
    assert!(map[8194..].iter().all(|&owner| owner == 1));
    config.validate().expect("config should validate");
}

#[test]
fn slot_env_overrides_assignments() {
    let mut config = AutumnConfig::default();
    let env = MockEnv::new()
        .with("AUTUMN_DATABASE__SHARDS__0__NAME", "a")
        .with(
            "AUTUMN_DATABASE__SHARDS__0__PRIMARY_URL",
            "postgres://a/app",
        )
        .with("AUTUMN_DATABASE__SHARDS__0__SLOTS", "0-8191, 12288-16383")
        .with("AUTUMN_DATABASE__SHARDS__1__NAME", "b")
        .with(
            "AUTUMN_DATABASE__SHARDS__1__PRIMARY_URL",
            "postgres://b/app",
        )
        .with("AUTUMN_DATABASE__SHARDS__1__SLOTS", "8192-12287");

    config.apply_env_overrides_with_env(&env);

    let map = config
        .database
        .resolved_slot_map()
        .expect("env slot specs should resolve");
    assert!(map[..8192].iter().all(|&owner| owner == 0));
    assert!(map[8192..12288].iter().all(|&owner| owner == 1));
    assert!(map[12288..].iter().all(|&owner| owner == 0));
}

#[test]
fn slot_ranges_format_compactly() {
    assert_eq!(format_slot_ranges(&[]), "");
    assert_eq!(format_slot_ranges(&[3]), "3");
    assert_eq!(format_slot_ranges(&[0, 1, 2, 5, 7, 8]), "0-2, 5, 7-8");
}

#[test]
fn database_shard_validation_rejects_bad_names() {
    for bad_name in ["", "Shard0", "shard 0", "shard:0", "shärd"] {
        let config = DatabaseConfig {
            shards: vec![shard(bad_name, "postgres://s0.example/app")],
            ..Default::default()
        };
        assert!(
            config.validate().is_err(),
            "shard name should be rejected: {bad_name:?}"
        );
    }
}

#[test]
fn database_shard_validation_rejects_duplicate_names() {
    let config = DatabaseConfig {
        shards: vec![
            shard("shard0", "postgres://a.example/app"),
            shard("shard0", "postgres://b.example/app"),
        ],
        ..Default::default()
    };
    let Err(ConfigError::Validation(message)) = config.validate() else {
        panic!("duplicate shard names should fail validation");
    };
    assert!(message.contains("unique"));
}

#[test]
fn database_shard_validation_rejects_bad_urls() {
    let config = DatabaseConfig {
        shards: vec![shard("shard0", "mysql://s0.example/app")],
        ..Default::default()
    };
    assert!(config.validate().is_err());

    let mut with_bad_replica = shard("shard0", "postgres://s0.example/app");
    with_bad_replica.replica_url = Some("http://s0-ro.example/app".to_owned());
    let config = DatabaseConfig {
        shards: vec![with_bad_replica],
        ..Default::default()
    };
    assert!(config.validate().is_err());
}

#[test]
fn database_shards_without_control_role_are_allowed() {
    let config = DatabaseConfig {
        shards: vec![shard("shard0", "postgres://s0.example/app")],
        ..Default::default()
    };
    config
        .validate()
        .expect("shards without a control role should validate");
}

#[test]
fn postgres_scheduler_with_shards_requires_control_database() {
    let mut config = AutumnConfig::default();
    config.database.shards = vec![shard("shard0", "postgres://s0.example/app")];
    config.scheduler.backend = SchedulerBackend::Postgres;

    let Err(ConfigError::Validation(message)) = config.validate() else {
        panic!("postgres scheduler without a control database should fail validation");
    };
    assert!(message.contains("control database"));

    config.database.primary_url = Some("postgres://control.example/app".to_owned());
    config
        .validate()
        .expect("control role should satisfy the scheduler requirement");
}

#[test]
fn postgres_jobs_with_shards_requires_control_database() {
    let mut config = AutumnConfig::default();
    config.database.shards = vec![shard("shard0", "postgres://s0.example/app")];
    config.jobs.backend = "postgres".to_owned();

    assert!(config.validate().is_err());

    config.database.url = Some("postgres://control.example/app".to_owned());
    config
        .validate()
        .expect("legacy url should satisfy the jobs requirement");
}

#[test]
fn shard_local_jobs_need_postgres_jobs_and_shards() {
    let mut config = AutumnConfig::default();
    config.jobs.postgres.shard_local = true;
    let Err(ConfigError::Validation(message)) = config.validate() else {
        panic!("shard_local without postgres jobs and shards should fail validation");
    };
    assert!(message.contains("shard_local"), "{message}");

    config.jobs.backend = "postgres".to_owned();
    assert!(config.validate().is_err(), "shard_local without shards");

    config.database.shards = vec![shard("shard0", "postgres://s0.example/app")];
    config.database.primary_url = Some("postgres://control.example/app".to_owned());
    config
        .validate()
        .expect("postgres jobs with shards satisfy shard_local");
}

#[test]
fn database_validate_url_edge_cases() {
    let invalid_urls = vec![
        "POSTGRES://localhost/db",
        "postgres:/localhost/db",
        "postgres:localhost/db",
        "http://postgres",
        "   postgres://localhost/db",
        "",
    ];

    for invalid_url in invalid_urls {
        let config = DatabaseConfig {
            url: Some(invalid_url.to_string()),
            ..Default::default()
        };
        assert!(
            config.validate().is_err(),
            "URL should be invalid: {invalid_url}"
        );
    }
}

#[test]
fn autumn_config_validate_ok() {
    let config = AutumnConfig::default();
    assert!(config.validate().is_ok());
}

#[test]
fn autumn_config_validate_no_longer_errors_on_invalid_session_backend() {
    // The backend error lives in `build_session_layer`, so a custom store from
    // `AppBuilder::with_session_store(...)` can override an invalid backend config.
    // `crate::session::tests::session_backend_plan_*` cover the error cases.
    let mut config = AutumnConfig::default();
    config.session.backend = crate::session::SessionBackend::Redis;
    config.session.redis.url = None;

    config
        .validate()
        .expect("validate() must accept invalid session backend so custom store can override");
}

#[test]
fn autumn_config_validate_database_err() {
    let mut config = AutumnConfig::default();
    config.database.url = Some("mysql://localhost/test".to_string());
    assert!(config.validate().is_err());
}

#[test]
fn log_defaults() {
    let config = LogConfig::default();
    assert_eq!(config.level, "info");
    assert_eq!(config.format, LogFormat::Auto);
}

#[test]
fn telemetry_defaults() {
    let config = TelemetryConfig::default();
    assert!(!config.enabled);
    assert_eq!(config.service_name, "autumn-app");
    assert!(config.service_namespace.is_none());
    assert_eq!(config.service_version, "unknown");
    assert_eq!(config.environment, "development");
    assert!(config.otlp_endpoint.is_none());
    assert_eq!(config.protocol, TelemetryProtocol::Grpc);
    assert!(!config.strict);
}

#[test]
fn health_defaults() {
    let config = HealthConfig::default();
    assert_eq!(config.path, "/health");
    assert_eq!(config.live_path, "/live");
    assert_eq!(config.ready_path, "/ready");
    assert_eq!(config.startup_path, "/startup");
    assert!(!config.detailed);
}

#[test]
fn top_level_default_populates_all_sections() {
    let config = AutumnConfig::default();
    assert_eq!(config.server.port, 3000);
    assert!(config.database.url.is_none());
    assert_eq!(config.log.level, "info");
    assert_eq!(config.health.path, "/health");
}

#[test]
fn deserialize_empty_object_uses_all_defaults() {
    let config: AutumnConfig = serde_json::from_str("{}").expect("empty object should parse");
    assert_eq!(config.server.port, 3000);
    assert_eq!(config.server.host, "127.0.0.1");
    assert_eq!(config.server.shutdown_timeout_secs, 30);
    assert!(config.database.url.is_none());
    assert_eq!(config.database.pool_size, 10);
    assert_eq!(config.database.connect_timeout_secs, 5);
    assert!(!config.database.auto_migrate_in_production);
    assert_eq!(config.log.level, "info");
    assert_eq!(config.log.format, LogFormat::Auto);
    assert_eq!(config.health.path, "/health");
}

#[test]
fn deserialize_partial_config_merges_with_defaults() {
    let json = r#"{"server": {"port": 8080}}"#;
    let config: AutumnConfig = serde_json::from_str(json).expect("partial config should parse");
    assert_eq!(config.server.port, 8080);
    assert_eq!(config.server.host, "127.0.0.1");
    assert_eq!(config.database.pool_size, 10);
    assert_eq!(config.log.level, "info");
}

#[test]
fn log_format_variants_deserialize() {
    let auto: LogFormat = serde_json::from_str(r#""Auto""#).expect("Auto");
    let pretty: LogFormat = serde_json::from_str(r#""Pretty""#).expect("Pretty");
    let json: LogFormat = serde_json::from_str(r#""Json""#).expect("Json");
    assert_eq!(auto, LogFormat::Auto);
    assert_eq!(pretty, LogFormat::Pretty);
    assert_eq!(json, LogFormat::Json);
}

// ── TOML loading tests ───────────────────────────────────────────

#[test]
fn load_missing_file_returns_defaults() {
    let config = AutumnConfig::load_from(Path::new("this_file_does_not_exist.toml")).unwrap();
    assert_eq!(config.server.port, 3000);
    assert!(config.database.url.is_none());
}

#[test]
fn load_valid_full_config() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("autumn.toml");
    std::fs::write(
        &path,
        r#"
[server]
port = 8080
host = "0.0.0.0"
shutdown_timeout_secs = 60

[database]
url = "postgres://user:pass@db:5432/myapp"
pool_size = 20
connect_timeout_secs = 10
auto_migrate_in_production = true

[log]
level = "debug"
format = "Json"

[health]
path = "/healthz"
"#,
    )
    .unwrap();

    let config = AutumnConfig::load_from(&path).unwrap();
    assert_eq!(config.server.port, 8080);
    assert_eq!(config.server.host, "0.0.0.0");
    assert_eq!(config.server.shutdown_timeout_secs, 60);
    assert_eq!(
        config.database.url.as_deref(),
        Some("postgres://user:pass@db:5432/myapp")
    );
    assert_eq!(config.database.pool_size, 20);
    assert_eq!(config.database.connect_timeout_secs, 10);
    assert!(config.database.auto_migrate_in_production);
    assert_eq!(config.log.level, "debug");
    assert_eq!(config.log.format, LogFormat::Json);
    assert_eq!(config.health.path, "/healthz");
}

#[test]
fn load_partial_config_merges_with_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("autumn.toml");
    std::fs::write(&path, "[server]\nport = 9090\n").unwrap();

    let config = AutumnConfig::load_from(&path).unwrap();
    assert_eq!(config.server.port, 9090);
    assert_eq!(config.server.host, "127.0.0.1");
    assert_eq!(config.database.pool_size, 10);
    assert_eq!(config.log.level, "info");
}

#[test]
fn access_log_defaults_on_with_probe_and_asset_exclusions() {
    let log = LogConfig::default();
    assert!(log.access_log);
    assert_eq!(
        log.access_log_exclude,
        vec![
            "/health",
            "/live",
            "/ready",
            "/startup",
            "/actuator",
            "/static"
        ]
    );
}

#[test]
fn env_override_access_log_off() {
    let env = MockEnv::new().with("AUTUMN_LOG__ACCESS_LOG", "false");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert!(!config.log.access_log);
}

#[test]
fn log_buffered_is_on_and_can_be_turned_off() {
    assert!(AutumnConfig::default().log.buffered);
    let from_toml: AutumnConfig = toml::from_str("[log]\nbuffered = false\n").unwrap();
    assert!(!from_toml.log.buffered);
    let empty_section: AutumnConfig = toml::from_str("[log]\n").unwrap();
    assert!(empty_section.log.buffered);

    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&MockEnv::new().with("AUTUMN_LOG__BUFFERED", "false"));
    assert!(!config.log.buffered);
}

#[test]
fn env_override_access_log_exclude_csv() {
    let env = MockEnv::new().with("AUTUMN_LOG__ACCESS_LOG_EXCLUDE", "/internal, /probes");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.log.access_log_exclude, vec!["/internal", "/probes"]);
}

#[test]
fn access_log_is_configurable_from_toml() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("autumn.toml");
    std::fs::write(
        &path,
        "[log]\naccess_log = false\naccess_log_exclude = [\"/internal\"]\n",
    )
    .unwrap();

    let config = AutumnConfig::load_from(&path).unwrap();
    assert!(!config.log.access_log);
    assert_eq!(config.log.access_log_exclude, vec!["/internal"]);
}

#[test]
fn load_invalid_toml_returns_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("autumn.toml");
    std::fs::write(&path, "not valid [[[toml").unwrap();

    let result = AutumnConfig::load_from(&path);
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.to_string().contains("invalid autumn.toml"));
}

#[test]
fn load_empty_file_returns_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("autumn.toml");
    std::fs::write(&path, "").unwrap();

    let config = AutumnConfig::load_from(&path).unwrap();
    assert_eq!(config.server.port, 3000);
}

// ── Environment variable override tests ──────────────────────

#[test]
fn env_override_database_url() {
    let env = MockEnv::new().with("AUTUMN_DATABASE__URL", "postgres://override:5432/test");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(
        config.database.url.as_deref(),
        Some("postgres://override:5432/test")
    );
}

#[test]
fn metrics_section_defaults_to_the_shipped_caps() {
    // An app that configures nothing keeps the caps 0.7.0 shipped.
    let config = AutumnConfig::default();
    assert_eq!(config.metrics.limits(), crate::metrics::Limits::default());

    let parsed: AutumnConfig =
        toml::from_str("[server]\nport = 3000\n").expect("config without [metrics] parses");
    assert_eq!(parsed.metrics.limits(), crate::metrics::Limits::default());
}

#[test]
fn metrics_section_parses_a_raised_cap() {
    let parsed: AutumnConfig =
        toml::from_str("[metrics]\nmax_series_per_metric = 500\nmax_labels_per_series = 12\n")
            .expect("[metrics] parses");

    assert_eq!(parsed.metrics.max_series_per_metric, 500);
    assert_eq!(parsed.metrics.max_labels_per_series, 12);
    assert_eq!(
        parsed.metrics.max_instruments,
        crate::metrics::DEFAULT_MAX_INSTRUMENTS,
        "an unset key keeps its default rather than zeroing"
    );
    parsed.metrics.validate().expect("in-range caps validate");
}

#[test]
fn env_override_metrics_caps() {
    let env = MockEnv::new()
        .with("AUTUMN_METRICS__MAX_SERIES_PER_METRIC", "500")
        .with("AUTUMN_METRICS__MAX_INSTRUMENTS", "512")
        .with("AUTUMN_METRICS__MAX_LABELS_PER_SERIES", "12");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);

    assert_eq!(
        config.metrics.limits(),
        crate::metrics::Limits {
            max_series_per_metric: 500,
            max_instruments: 512,
            max_labels_per_series: 12,
        }
    );
}

#[test]
fn validate_rejects_an_out_of_range_metrics_cap() {
    // A cap of 0 would silently drop every labeled sample, so it fails the boot
    // and `autumn check` by name.
    let mut config = AutumnConfig::default();
    config.metrics.max_series_per_metric = 0;

    let error = config
        .validate()
        .expect_err("a zero cap must not validate")
        .to_string();
    assert!(
        error.contains("max_series_per_metric"),
        "the error must name the key at fault; got {error}"
    );

    let mut config = AutumnConfig::default();
    config.metrics.max_labels_per_series = crate::metrics::MAX_LABELS_PER_SERIES_CEILING + 1;
    assert!(
        config.validate().is_err(),
        "a cap above its ceiling must not validate"
    );

    AutumnConfig::default()
        .validate()
        .expect("the default [metrics] section validates");
}

#[test]
fn env_override_actuator_prometheus_disables() {
    let env = MockEnv::new().with("AUTUMN_ACTUATOR__PROMETHEUS", "false");
    let mut config = AutumnConfig::default();
    assert!(config.actuator.prometheus, "default should be enabled");
    config.apply_env_overrides_with_env(&env);
    assert!(
        !config.actuator.prometheus,
        "AUTUMN_ACTUATOR__PROMETHEUS=false must disable the scrape endpoint"
    );
}

#[test]
fn env_override_actuator_sensitive() {
    let env = MockEnv::new().with("AUTUMN_ACTUATOR__SENSITIVE", "true");
    let mut config = AutumnConfig::default();
    assert!(!config.actuator.sensitive);
    config.apply_env_overrides_with_env(&env);
    assert!(config.actuator.sensitive);
}

#[test]
fn env_override_upload_reject_on_content_type_mismatch() {
    let env = MockEnv::new().with(
        "AUTUMN_SECURITY__UPLOAD__REJECT_ON_CONTENT_TYPE_MISMATCH",
        "true",
    );
    let mut config = AutumnConfig::default();
    assert!(!config.security.upload.reject_on_content_type_mismatch);
    config.apply_env_overrides_with_env(&env);
    assert!(config.security.upload.reject_on_content_type_mismatch);
}

#[test]
fn env_override_actuator_prefix() {
    let env = MockEnv::new().with("AUTUMN_ACTUATOR__PREFIX", "/ops");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.actuator.prefix, "/ops");
}

#[test]
fn env_override_database_url_wins_over_file_primary_url() {
    let env = MockEnv::new().with("AUTUMN_DATABASE__URL", "postgres://env.example/app");
    let mut config = AutumnConfig::default();
    config.database.primary_url = Some("postgres://file.example/app".to_owned());

    config.apply_env_overrides_with_env(&env);

    assert_eq!(
        config.database.effective_primary_url(),
        Some("postgres://env.example/app")
    );
    assert!(config.database.primary_url.is_none());
}

#[test]
fn env_override_database_primary_url_wins_over_legacy_database_url() {
    let env = MockEnv::new()
        .with("AUTUMN_DATABASE__URL", "postgres://legacy.env/app")
        .with("AUTUMN_DATABASE__PRIMARY_URL", "postgres://primary.env/app");
    let mut config = AutumnConfig::default();
    config.database.primary_url = Some("postgres://file.example/app".to_owned());

    config.apply_env_overrides_with_env(&env);

    assert_eq!(
        config.database.effective_primary_url(),
        Some("postgres://primary.env/app")
    );
    assert_eq!(
        config.database.url.as_deref(),
        Some("postgres://legacy.env/app")
    );
}

#[test]
fn env_override_pool_size() {
    let env = MockEnv::new().with("AUTUMN_DATABASE__POOL_SIZE", "25");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.database.pool_size, 25);
}

#[cfg(feature = "error-reporting")]
#[test]
fn env_override_reporting() {
    let env = MockEnv::new()
        .with("AUTUMN_REPORTING__ENABLED", "false")
        .with("AUTUMN_REPORTING__SAMPLE_RATE", "0.1");
    let mut config = AutumnConfig::default();
    assert!(config.reporting.enabled);
    assert!((config.reporting.sample_rate - 1.0).abs() < f64::EPSILON);
    config.apply_env_overrides_with_env(&env);
    assert!(!config.reporting.enabled);
    assert!((config.reporting.sample_rate - 0.1).abs() < f64::EPSILON);
}

#[test]
fn failure_capture_defaults_are_off() {
    let config = AutumnConfig::default();
    assert!(
        !config.failure_capture.enabled,
        "capture writes production request data to disk; it must be opt-in"
    );
    assert_eq!(config.failure_capture.dir, "tmp/autumn-capsules");
    assert_eq!(config.failure_capture.max_body_bytes, 65_536);
    assert_eq!(config.failure_capture.max_capsule_bytes, 1_048_576);
    assert_eq!(config.failure_capture.max_capsules, 50);
}

#[test]
fn failure_capture_env_overrides_apply() {
    let env = MockEnv::new()
        .with("AUTUMN_FAILURE_CAPTURE__ENABLED", "true")
        .with("AUTUMN_FAILURE_CAPTURE__DIR", "/var/tmp/capsules")
        .with("AUTUMN_FAILURE_CAPTURE__MAX_BODY_BYTES", "1024")
        .with("AUTUMN_FAILURE_CAPTURE__MAX_CAPSULE_BYTES", "2048")
        .with("AUTUMN_FAILURE_CAPTURE__MAX_CAPSULES", "5");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);

    assert!(config.failure_capture.enabled);
    assert_eq!(config.failure_capture.dir, "/var/tmp/capsules");
    assert_eq!(config.failure_capture.max_body_bytes, 1024);
    assert_eq!(config.failure_capture.max_capsule_bytes, 2048);
    assert_eq!(config.failure_capture.max_capsules, 5);
}

/// Regression guard for the `[failure_capture]` field ordering.
///
/// Mirrors `deploy_child_keys_are_strictly_validated`: the strict
/// unknown-key validator only descends into a config.rs-internal section
/// declared *before* `database`, because `DatabaseConfig`'s
/// `deserialize_with` duration field aborts the schema walk. If someone
/// moves `failure_capture` below `database`, its child keys silently
/// vanish from the schema and this fails.
#[test]
fn failure_capture_child_keys_are_strictly_validated() {
    let leaves = AutumnConfig::schema_leaf_paths();
    for key in [
        "failure_capture.enabled",
        "failure_capture.dir",
        "failure_capture.max_body_bytes",
        "failure_capture.max_capsule_bytes",
        "failure_capture.max_capsules",
    ] {
        assert!(
            leaves.contains(key),
            "{key} must be a schema leaf so strict validation descends into \
                 [failure_capture]; if this fails, the section was likely moved below \
                 `database` in AutumnConfig"
        );
    }

    let schema = AutumnConfig::get_schema_keys();
    let errors = AutumnConfig::validate_toml("[failure_capture]\nenabledd = true\n", &schema);
    assert!(
        errors
            .iter()
            .any(|(path, _)| path == "failure_capture.enabledd"),
        "a bogus [failure_capture] child key must be rejected by strict validation, \
             got: {errors:?}"
    );
}

// ── [cluster] (issue #1762) ──────────────────────────────────────────

#[test]
fn failure_capture_enabled_without_the_feature_fails() {
    let err = FailureCaptureConfig::check_feature(true, FeatureBuild::Absent).unwrap_err();
    let text = err.to_string();
    assert!(text.contains("`reporting` feature"), "{text}");
    assert!(FailureCaptureConfig::check_feature(true, FeatureBuild::Present).is_ok());
    assert!(FailureCaptureConfig::check_feature(false, FeatureBuild::Absent).is_ok());
}

#[test]
fn boot_accepts_or_refuses_failure_capture_by_the_build() {
    let on = FailureCaptureConfig {
        enabled: true,
        ..FailureCaptureConfig::default()
    };
    // A build with `reporting` can capture. A build without it cannot.
    assert_eq!(on.check_build().is_ok(), cfg!(feature = "reporting"));
    assert!(FailureCaptureConfig::default().check_build().is_ok());
}

#[cfg(not(feature = "reporting"))]
#[test]
fn boot_refuses_failure_capture_in_a_build_without_reporting() {
    let on = FailureCaptureConfig {
        enabled: true,
        ..FailureCaptureConfig::default()
    };
    let text = on.check_build().unwrap_err().to_string();
    assert!(text.contains("`reporting` feature"), "{text}");
}

#[test]
fn cluster_enabled_without_the_feature_fails() {
    let err = ClusterConfig::check_feature(true, FeatureBuild::Absent).unwrap_err();
    let text = err.to_string();
    assert!(text.contains("`cluster` feature"), "{text}");
    assert!(ClusterConfig::check_feature(true, FeatureBuild::Present).is_ok());
    assert!(ClusterConfig::check_feature(false, FeatureBuild::Absent).is_ok());
}

/// A cluster with no shared secret is an unauthenticated cluster: anyone
/// who can reach the port can inject state. Boot must fail, not warn.
#[test]
fn cluster_enabled_requires_secret() {
    let mut config = AutumnConfig::default();
    config.cluster.enabled = true;
    config.cluster.secret = None;

    let result = config.cluster.validate();
    assert!(
        result.is_err(),
        "[cluster] enabled = true with no secret must fail validation, got {result:?}"
    );
    let message = result.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(
        message.contains("secret"),
        "the error must name the missing key so an operator can fix it; got {message:?}"
    );

    assert!(
        AutumnConfig::default().cluster.validate().is_ok(),
        "a disabled [cluster] section must validate with no secret at all"
    );
}

#[test]
fn cluster_rejects_short_secret() {
    let mut config = AutumnConfig::default();
    config.cluster.enabled = true;
    config.cluster.secret = Some(secrecy::SecretString::from("too-short".to_owned()));

    let result = config.cluster.validate();
    assert!(
        result.is_err(),
        "a secret shorter than {MIN_CLUSTER_SECRET_LEN} bytes must be refused, got {result:?}"
    );

    // …and a long-enough secret must be accepted, or the rule is vacuous.
    config.cluster.secret = Some(secrecy::SecretString::from(
        "a-perfectly-adequate-cluster-secret".to_owned(),
    ));
    assert!(
        config.cluster.validate().is_ok(),
        "a secret of at least {MIN_CLUSTER_SECRET_LEN} bytes must be accepted"
    );
}

/// Anti-flap hysteresis: a suspicion timeout under three push intervals
/// turns one lost packet into a membership change.
#[test]
fn cluster_rejects_suspicion_below_3x_push_interval() {
    let mut config = AutumnConfig::default();
    config.cluster.enabled = true;
    config.cluster.secret = Some(secrecy::SecretString::from(
        "a-perfectly-adequate-cluster-secret".to_owned(),
    ));
    config.cluster.push_interval_ms = 500;
    config.cluster.suspicion_timeout_ms = 1_000;

    let result = config.cluster.validate();
    assert!(
        result.is_err(),
        "suspicion_timeout_ms must be at least {MIN_CLUSTER_SUSPICION_MULTIPLE}x \
             push_interval_ms, got {result:?}"
    );

    config.cluster.suspicion_timeout_ms = 1_500;
    assert!(
        config.cluster.validate().is_ok(),
        "exactly {MIN_CLUSTER_SUSPICION_MULTIPLE}x the push interval must be accepted"
    );

    // A push interval below the floor is refused too.
    config.cluster.push_interval_ms = 1;
    config.cluster.suspicion_timeout_ms = 3;
    assert!(
        config.cluster.validate().is_err(),
        "push_interval_ms below {MIN_CLUSTER_PUSH_INTERVAL_MS}ms must be refused"
    );
}

/// Counter cells are keyed `"{node_id}#{incarnation}"`, so a `#` in a node
/// id (or a cluster name, which is signed alongside it) makes the key
/// ambiguous. Validation refuses it rather than shipping a counter whose
/// cells can collide.
#[test]
fn cluster_rejects_node_id_with_cell_separator() {
    let mut config = AutumnConfig::default();
    config.cluster.enabled = true;
    config.cluster.secret = Some(secrecy::SecretString::from(
        "a-perfectly-adequate-cluster-secret".to_owned(),
    ));

    config.cluster.node_id = Some("node#1".to_owned());
    assert!(
        config.cluster.validate().is_err(),
        "a node_id containing '#' must be refused: it is the counter cell-key separator"
    );

    config.cluster.node_id = Some("node-1".to_owned());
    config.cluster.cluster_name = "orch#ard".to_owned();
    assert!(
        config.cluster.validate().is_err(),
        "a cluster_name containing '#' must be refused for the same reason"
    );

    config.cluster.cluster_name = "orchard".to_owned();
    assert!(
        config.cluster.validate().is_ok(),
        "…and separator-free names must be accepted, or the rule is vacuous"
    );
}

/// Port `0` means "any free port". That is a legal *bind*, because the node
/// advertises the port it was actually given — but it is never a legal
/// thing to publish or to dial, and a peer pointed at port 0 fails in a way
/// that reads as a network fault rather than as a typo.
#[test]
fn cluster_rejects_ephemeral_port_where_a_peer_must_dial() {
    let mut config = AutumnConfig::default();
    config.cluster.enabled = true;
    config.cluster.secret = Some(secrecy::SecretString::from(
        "a-perfectly-adequate-cluster-secret".to_owned(),
    ));

    // An ephemeral BIND is the documented default and must keep working.
    config.cluster.bind_addr = "127.0.0.1:0".to_owned();
    assert!(
        config.cluster.validate().is_ok(),
        "bind_addr with port 0 is the ephemeral-bind spelling and must be accepted"
    );

    config.cluster.advertise_addr = Some("10.0.0.4:0".to_owned());
    let result = config.cluster.validate();
    assert!(
        result.is_err(),
        "an explicit advertise_addr on port 0 must be refused: peers dial it verbatim, \
             got {result:?}"
    );
    let message = result.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(
        message.contains("cluster.advertise_addr"),
        "the error must name the offending key; got {message:?}"
    );

    config.cluster.advertise_addr = Some("10.0.0.4:7946".to_owned());
    assert!(
        config.cluster.validate().is_ok(),
        "…and a real advertised port must be accepted, or the rule is vacuous"
    );

    config.cluster.seed_peers = vec!["10.0.0.5:7946".to_owned(), "10.0.0.6:0".to_owned()];
    let result = config.cluster.validate();
    assert!(
        result.is_err(),
        "a seed peer on port 0 is equally undialable and must be refused, got {result:?}"
    );
    let message = result.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(
        message.contains("cluster.seed_peers[1]"),
        "the error must name which seed is wrong; got {message:?}"
    );

    config.cluster.seed_peers = vec!["10.0.0.5:7946".to_owned()];
    assert!(
        config.cluster.validate().is_ok(),
        "…and dialable seeds must be accepted"
    );
}

/// `0.0.0.0` is a bind, never a dial address. A node that gossips it hands
/// its peer an address nothing can reach — the one-way cluster the guide's
/// "Choosing addresses" section warns about, which then looks exactly like
/// a network fault from the other side rather than like the typo it is.
#[test]
fn cluster_rejects_a_wildcard_advertised_address() {
    let mut config = AutumnConfig::default();
    config.cluster.enabled = true;
    config.cluster.secret = Some(secrecy::SecretString::from(
        "a-perfectly-adequate-cluster-secret".to_owned(),
    ));

    // A wildcard bind with nothing to advertise: the bound address IS what
    // peers would be told to dial.
    config.cluster.bind_addr = "0.0.0.0:7946".to_owned();
    let result = config.cluster.validate();
    assert!(
        result.is_err(),
        "binding a wildcard with no advertise_addr must be refused: the node \
             would gossip 0.0.0.0 as its dial address, got {result:?}"
    );
    let message = result.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(
        message.contains("cluster.bind_addr"),
        "the error must name the key the operator has to fix; got {message:?}"
    );

    // An EXPLICIT wildcard advertise is the same mistake, spelled out.
    config.cluster.advertise_addr = Some("0.0.0.0:7946".to_owned());
    let result = config.cluster.validate();
    assert!(
        result.is_err(),
        "an explicit wildcard advertise_addr must be refused too, got {result:?}"
    );
    let message = result.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(
        message.contains("cluster.advertise_addr"),
        "…and must blame advertise_addr, not the (legal) wildcard bind; \
             got {message:?}"
    );

    // A wildcard bind with a concrete advertised address is the documented
    // container spelling.
    config.cluster.advertise_addr = Some("10.0.1.7:7946".to_owned());
    assert!(
        config.cluster.validate().is_ok(),
        "0.0.0.0 bind + explicit advertise_addr is the documented spelling \
             and must be accepted"
    );

    config.cluster.enabled = false;
    config.cluster.advertise_addr = None;
    assert!(
        config.cluster.validate().is_ok(),
        "a disabled section advertises nothing, so the wildcard rule must \
             not fire on it"
    );
}

/// `node_id` and `cluster_name` travel in every frame and are covered by
/// the MAC, so the 64-byte cap keeps a push's fixed overhead predictable.
#[test]
fn cluster_rejects_over_long_idents() {
    let mut config = AutumnConfig::default();
    config.cluster.enabled = true;
    config.cluster.secret = Some(secrecy::SecretString::from(
        "a-perfectly-adequate-cluster-secret".to_owned(),
    ));

    let at_cap = "n".repeat(MAX_CLUSTER_IDENT_LEN);
    let over_cap = "n".repeat(MAX_CLUSTER_IDENT_LEN.saturating_add(1));

    config.cluster.node_id = Some(at_cap.clone());
    assert!(
        config.cluster.validate().is_ok(),
        "exactly {MAX_CLUSTER_IDENT_LEN} bytes must be accepted, or the cap \
             is off by one"
    );

    config.cluster.node_id = Some(over_cap.clone());
    let result = config.cluster.validate();
    assert!(
        result.is_err(),
        "a node_id one byte over {MAX_CLUSTER_IDENT_LEN} must be refused, \
             got {result:?}"
    );
    let message = result.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(
        message.contains("cluster.node_id"),
        "the error must name the offending key; got {message:?}"
    );

    config.cluster.node_id = Some("node-a".to_owned());
    config.cluster.cluster_name = over_cap;
    let result = config.cluster.validate();
    assert!(
        result.is_err(),
        "an over-long cluster_name must be refused for the same reason, \
             got {result:?}"
    );
    let message = result.err().map(|e| e.to_string()).unwrap_or_default();
    assert!(
        message.contains("cluster.cluster_name"),
        "…naming cluster_name this time; got {message:?}"
    );

    config.cluster.cluster_name = at_cap;
    assert!(
        config.cluster.validate().is_ok(),
        "…and a cluster_name at the cap must be accepted, or the rule is vacuous"
    );
}

#[test]
fn shadow_env_overrides_apply() {
    let env = MockEnv::new()
        .with("AUTUMN_SHADOW__ENABLED", "true")
        .with("AUTUMN_SHADOW__TARGET", "http://127.0.0.1:9091")
        .with("AUTUMN_SHADOW__SAMPLE_RATE", "0.25")
        .with("AUTUMN_SHADOW__ROUTES", "/api/*, /status")
        .with("AUTUMN_SHADOW__TIMEOUT_MS", "750")
        .with("AUTUMN_SHADOW__MAX_IN_FLIGHT", "16")
        .with("AUTUMN_SHADOW__MAX_BODY_BYTES", "4096")
        .with("AUTUMN_SHADOW__MAX_RECORDS", "12")
        .with("AUTUMN_SHADOW__MAX_SAMPLE_BYTES", "256");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);

    assert!(config.shadow.enabled);
    assert_eq!(
        config.shadow.target.as_deref(),
        Some("http://127.0.0.1:9091")
    );
    assert!((config.shadow.sample_rate - 0.25).abs() < f64::EPSILON);
    assert_eq!(config.shadow.routes, vec!["/api/*", "/status"]);
    assert_eq!(config.shadow.timeout_ms, 750);
    assert_eq!(config.shadow.max_in_flight, 16);
    assert_eq!(config.shadow.max_body_bytes, 4096);
    assert_eq!(config.shadow.max_records, 12);
    assert_eq!(config.shadow.max_sample_bytes, 256);
    assert!(config.validate().is_ok());
}

#[test]
fn an_empty_shadow_routes_override_does_not_disable_mirroring() {
    // An unfilled template (`AUTUMN_SHADOW__ROUTES=`) must not become an
    // allowlist holding the empty pattern: it matches no path, so the mirror
    // would silently mirror nothing.
    let env = MockEnv::new().with("AUTUMN_SHADOW__ROUTES", "");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert!(config.shadow.routes.is_empty());
}

#[test]
fn top_level_validation_rejects_an_unusable_shadow_section() {
    // Guards the `self.shadow.validate()?` call in `AutumnConfig::validate`:
    // without it a replica boots with mirroring "on" and no target.
    let mut config = AutumnConfig::default();
    config.shadow.enabled = true;
    let error = config.validate().expect_err("must reject");
    assert!(
        error.to_string().contains("shadow.target"),
        "the boot failure must name the missing key, got: {error}"
    );
}

#[test]
fn cluster_env_overrides_apply() {
    let env = MockEnv::new()
        .with("AUTUMN_CLUSTER__ENABLED", "true")
        .with("AUTUMN_CLUSTER__SECRET", "a-shared-cluster-secret-value")
        .with("AUTUMN_CLUSTER__CLUSTER_NAME", "orchard")
        .with("AUTUMN_CLUSTER__BIND_ADDR", "0.0.0.0:7946")
        .with("AUTUMN_CLUSTER__ADVERTISE_ADDR", "10.0.0.4:7946")
        .with("AUTUMN_CLUSTER__SEED_PEERS", "10.0.0.5:7946, 10.0.0.6:7946")
        .with("AUTUMN_CLUSTER__NODE_ID", "node-a")
        .with("AUTUMN_CLUSTER__PUSH_INTERVAL_MS", "250")
        .with("AUTUMN_CLUSTER__SUSPICION_TIMEOUT_MS", "1500");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);

    assert!(config.cluster.enabled);
    assert_eq!(
        config
            .cluster
            .secret
            .as_ref()
            .map(|s| secrecy::ExposeSecret::expose_secret(s).to_owned()),
        Some("a-shared-cluster-secret-value".to_owned())
    );
    assert_eq!(config.cluster.cluster_name, "orchard");
    assert_eq!(config.cluster.bind_addr, "0.0.0.0:7946");
    assert_eq!(
        config.cluster.advertise_addr.as_deref(),
        Some("10.0.0.4:7946")
    );
    assert_eq!(
        config.cluster.seed_peers,
        vec!["10.0.0.5:7946".to_owned(), "10.0.0.6:7946".to_owned()],
        "AUTUMN_CLUSTER__SEED_PEERS must split on commas and trim"
    );
    assert_eq!(config.cluster.node_id.as_deref(), Some("node-a"));
    assert_eq!(config.cluster.push_interval_ms, 250);
    assert_eq!(config.cluster.suspicion_timeout_ms, 1_500);
}

#[test]
fn env_override_connect_timeout() {
    let env = MockEnv::new().with("AUTUMN_DATABASE__CONNECT_TIMEOUT_SECS", "15");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.database.connect_timeout_secs, 15);
}

#[test]
fn env_override_read_your_writes() {
    let env = MockEnv::new().with("AUTUMN_DATABASE__READ_YOUR_WRITES", "request");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.database.read_your_writes, ReadYourWrites::Request);
}

#[test]
fn env_override_read_your_writes_session() {
    let env = MockEnv::new().with("AUTUMN_DATABASE__READ_YOUR_WRITES", "session");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.database.read_your_writes, ReadYourWrites::Session);
}

#[test]
fn env_override_pin_after_write_secs() {
    let env = MockEnv::new().with("AUTUMN_DATABASE__PIN_AFTER_WRITE_SECS", "10");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.database.pin_after_write_secs, 10);
}

#[test]
fn replica_max_lag_and_pooler_warning_config() {
    let config = AutumnConfig::default();
    assert_eq!(config.database.replica_max_lag_ms, None);
    assert!(config.database.warn_on_pooler);

    let parsed: AutumnConfig =
        toml::from_str("[database]\nreplica_max_lag_ms = 2500\nwarn_on_pooler = false\n").unwrap();
    assert_eq!(parsed.database.replica_max_lag_ms, Some(2500));
    assert!(!parsed.database.warn_on_pooler);

    let env = MockEnv::new()
        .with("AUTUMN_DATABASE__REPLICA_MAX_LAG_MS", "750")
        .with("AUTUMN_DATABASE__WARN_ON_POOLER", "false");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.database.replica_max_lag_ms, Some(750));
    assert!(!config.database.warn_on_pooler);
}

#[test]
fn env_override_invalid_pool_size_ignored() {
    let env = MockEnv::new().with("AUTUMN_DATABASE__POOL_SIZE", "not_a_number");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.database.pool_size, 10);
}

// ── auth.magic_link env overrides ─────────────────────────────────────────

#[test]
fn env_override_magic_link_ttl_minutes() {
    let env = MockEnv::new().with("AUTUMN_AUTH__MAGIC_LINK__TTL_MINUTES", "45");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.auth.magic_link.ttl_minutes, 45);
}

#[test]
fn env_override_magic_link_email_cooldown_secs() {
    let env = MockEnv::new().with("AUTUMN_AUTH__MAGIC_LINK__EMAIL_COOLDOWN_SECS", "120");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.auth.magic_link.email_cooldown_secs, 120);
}

#[test]
fn env_override_magic_link_overrides_toml_value() {
    let env = MockEnv::new()
        .with("AUTUMN_AUTH__MAGIC_LINK__TTL_MINUTES", "45")
        .with("AUTUMN_AUTH__MAGIC_LINK__EMAIL_COOLDOWN_SECS", "120");
    let mut config = AutumnConfig::default();
    // Simulate values loaded from autumn.toml.
    config.auth.magic_link.ttl_minutes = 30;
    config.auth.magic_link.email_cooldown_secs = 200;
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.auth.magic_link.ttl_minutes, 45);
    assert_eq!(config.auth.magic_link.email_cooldown_secs, 120);
}

#[test]
fn env_unset_leaves_magic_link_toml_value_intact() {
    let env = MockEnv::new();
    let mut config = AutumnConfig::default();
    // Simulate values loaded from autumn.toml.
    config.auth.magic_link.ttl_minutes = 30;
    config.auth.magic_link.email_cooldown_secs = 200;
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.auth.magic_link.ttl_minutes, 30);
    assert_eq!(config.auth.magic_link.email_cooldown_secs, 200);
}

#[test]
fn env_override_invalid_magic_link_ttl_minutes_ignored() {
    let env = MockEnv::new().with("AUTUMN_AUTH__MAGIC_LINK__TTL_MINUTES", "not_a_number");
    let mut config = AutumnConfig::default();
    // Simulate a value loaded from autumn.toml.
    config.auth.magic_link.ttl_minutes = 30;
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.auth.magic_link.ttl_minutes, 30);
}

// ── startup_wait_secs ─────────────────────────────────────────────────────

#[test]
fn startup_wait_secs_default_is_zero() {
    assert_eq!(DatabaseConfig::default().startup_wait_secs, 0);
}

#[test]
fn env_override_startup_wait_secs() {
    let env = MockEnv::new().with("AUTUMN_DATABASE__STARTUP_WAIT_SECS", "60");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.database.startup_wait_secs, 60);
}

#[test]
fn startup_wait_secs_parses_from_toml() {
    let config: AutumnConfig = toml::from_str("[database]\nstartup_wait_secs = 30").unwrap();
    assert_eq!(config.database.startup_wait_secs, 30);
}

#[cfg(feature = "storage")]
#[test]
fn env_override_storage_fields() {
    let env = MockEnv::new()
        .with("AUTUMN_STORAGE__BACKEND", "s3")
        .with("AUTUMN_STORAGE__DEFAULT_PROVIDER", "media")
        .with("AUTUMN_STORAGE__ALLOW_LOCAL_IN_PRODUCTION", "true")
        .with("AUTUMN_STORAGE__LOCAL__ROOT", "var/blobs")
        .with("AUTUMN_STORAGE__LOCAL__MOUNT_PATH", "/files")
        .with("AUTUMN_STORAGE__LOCAL__DEFAULT_URL_EXPIRY_SECS", "42")
        .with("AUTUMN_STORAGE__LOCAL__SIGNING_KEY", "secret")
        .with("AUTUMN_STORAGE__S3__BUCKET", "uploads")
        .with("AUTUMN_STORAGE__S3__REGION", "us-east-1")
        .with("AUTUMN_STORAGE__S3__ENDPOINT", "https://s3.example.test")
        .with(
            "AUTUMN_STORAGE__S3__PUBLIC_BASE_URL",
            "https://cdn.example.test",
        )
        .with("AUTUMN_STORAGE__S3__ACCESS_KEY_ID_ENV", "AWS_ACCESS_KEY_ID")
        .with(
            "AUTUMN_STORAGE__S3__SECRET_ACCESS_KEY_ENV",
            "AWS_SECRET_ACCESS_KEY",
        )
        .with("AUTUMN_STORAGE__S3__FORCE_PATH_STYLE", "true")
        .with("AUTUMN_STORAGE__S3__DEFAULT_URL_EXPIRY_SECS", "99")
        .with("AUTUMN_STORAGE__VARIANTS__MAX_SOURCE_BYTES", "5242880")
        .with("AUTUMN_STORAGE__VARIANTS__MAX_SOURCE_WIDTH", "2000")
        .with("AUTUMN_STORAGE__VARIANTS__MAX_SOURCE_HEIGHT", "1500");
    let mut config = AutumnConfig::default();

    config.apply_env_overrides_with_env(&env);

    assert_eq!(config.storage.backend, crate::storage::StorageBackend::S3);
    assert_eq!(config.storage.default_provider, "media");
    assert!(config.storage.allow_local_in_production);
    assert_eq!(config.storage.local.root, PathBuf::from("var/blobs"));
    assert_eq!(config.storage.local.mount_path, "/files");
    assert_eq!(config.storage.local.default_url_expiry_secs, 42);
    assert_eq!(config.storage.local.signing_key.as_deref(), Some("secret"));
    assert_eq!(config.storage.s3.bucket.as_deref(), Some("uploads"));
    assert_eq!(config.storage.s3.region.as_deref(), Some("us-east-1"));
    assert_eq!(
        config.storage.s3.endpoint.as_deref(),
        Some("https://s3.example.test")
    );
    assert_eq!(
        config.storage.s3.public_base_url.as_deref(),
        Some("https://cdn.example.test")
    );
    assert_eq!(
        config.storage.s3.access_key_id_env.as_deref(),
        Some("AWS_ACCESS_KEY_ID")
    );
    assert_eq!(
        config.storage.s3.secret_access_key_env.as_deref(),
        Some("AWS_SECRET_ACCESS_KEY")
    );
    assert!(config.storage.s3.force_path_style);
    assert_eq!(config.storage.s3.default_url_expiry_secs, 99);
    assert_eq!(config.storage.variants.max_source_bytes, 5_242_880);
    assert_eq!(config.storage.variants.max_source_width, 2_000);
    assert_eq!(config.storage.variants.max_source_height, 1_500);
}

// ── [replication] (issue #1628) ──────────────────────────────────────────

#[test]
fn replication_parses_from_toml() {
    let toml = r#"
            [replication]
            enabled = true
            rpo_secs = 5
            sync_interval_secs = 2
            snapshot_interval_secs = 900
            max_wal_bytes = 8388608
            retention_hours = 48
            verify_interval_secs = 3600
            prefix = "db"
            allow_shared_bucket = true

            [replication.s3]
            bucket = "myapp-replicas"
            region = "auto"
            endpoint = "https://acct.r2.cloudflarestorage.com"
            access_key_id_env = "AUTUMN_REPLICA_ACCESS_KEY_ID"
            secret_access_key_env = "AUTUMN_REPLICA_SECRET_ACCESS_KEY"
            force_path_style = true
        "#;
    let config: AutumnConfig = toml::from_str(toml).expect("parse");
    let replication = *config.replication.expect("section present");
    assert!(replication.enabled);
    assert_eq!(replication.rpo_secs, 5);
    assert_eq!(
        replication.sync_interval(),
        std::time::Duration::from_secs(2)
    );
    assert_eq!(replication.snapshot_interval_secs, 900);
    assert_eq!(replication.max_wal_bytes, 8_388_608);
    assert_eq!(replication.retention_hours, 48);
    assert_eq!(
        replication.verify_interval(),
        Some(std::time::Duration::from_secs(3600))
    );
    assert_eq!(replication.prefix.as_deref(), Some("db"));
    assert!(replication.allow_shared_bucket);
    let s3 = replication.s3.expect("s3 destination");
    assert_eq!(s3.bucket.as_deref(), Some("myapp-replicas"));
    assert_eq!(s3.region.as_deref(), Some("auto"));
    assert_eq!(
        s3.endpoint.as_deref(),
        Some("https://acct.r2.cloudflarestorage.com")
    );
    assert_eq!(
        s3.access_key_id_env.as_deref(),
        Some("AUTUMN_REPLICA_ACCESS_KEY_ID")
    );
    assert_eq!(
        s3.secret_access_key_env.as_deref(),
        Some("AUTUMN_REPLICA_SECRET_ACCESS_KEY")
    );
    assert!(s3.force_path_style);
}

#[test]
fn replication_defaults_to_absent_and_carries_the_documented_rpo() {
    let config = AutumnConfig::default();
    assert!(config.replication.is_none());

    let defaults = ReplicationConfig::default();
    assert!(!defaults.enabled, "replication is opt-in");
    assert_eq!(defaults.rpo_secs, 10, "AC #2: at most 10s of data loss");
    assert_eq!(defaults.retention_hours, 168);
    assert_eq!(defaults.max_wal_bytes, 16 * 1024 * 1024);
    assert!(
        !defaults.allow_shared_bucket,
        "#1619's distinct-bucket posture"
    );
    assert!(defaults.validation_errors().is_empty(), "disabled is valid");
}

#[test]
fn replication_validation_names_every_problem() {
    let no_destination = ReplicationConfig {
        enabled: true,
        ..ReplicationConfig::default()
    };
    assert!(
        no_destination
            .validation_errors()
            .iter()
            .any(|e| e.contains("no destination is configured")),
        "{:?}",
        no_destination.validation_errors()
    );

    let both = ReplicationConfig {
        enabled: true,
        path: Some("/mnt/replica".to_owned()),
        s3: Some(ReplicationS3Config {
            bucket: Some("b".to_owned()),
            ..ReplicationS3Config::default()
        }),
        ..ReplicationConfig::default()
    };
    assert!(
        both.validation_errors()
            .iter()
            .any(|e| e.contains("pick exactly one destination"))
    );

    let no_credentials = ReplicationConfig {
        enabled: true,
        s3: Some(ReplicationS3Config {
            bucket: Some("b".to_owned()),
            ..ReplicationS3Config::default()
        }),
        rpo_secs: 0,
        retention_hours: 0,
        ..ReplicationConfig::default()
    };
    let errors = no_credentials.validation_errors();
    assert!(
        errors.iter().any(|e| e.contains("access_key_id_env")),
        "{errors:?}"
    );
    assert!(errors.iter().any(|e| e.contains("rpo_secs")), "{errors:?}");
    assert!(
        errors.iter().any(|e| e.contains("retention_hours")),
        "{errors:?}"
    );
}

#[test]
fn env_override_replication_fields() {
    let env = MockEnv::new()
        .with("AUTUMN_REPLICATION__ENABLED", "true")
        .with("AUTUMN_REPLICATION__RPO_SECS", "20")
        .with("AUTUMN_REPLICATION__SYNC_INTERVAL_SECS", "7")
        .with("AUTUMN_REPLICATION__SNAPSHOT_INTERVAL_SECS", "600")
        .with("AUTUMN_REPLICATION__MAX_WAL_BYTES", "1048576")
        .with("AUTUMN_REPLICATION__RETENTION_HOURS", "12")
        .with("AUTUMN_REPLICATION__VERIFY_INTERVAL_SECS", "0")
        .with("AUTUMN_REPLICATION__PREFIX", "replicas")
        .with("AUTUMN_REPLICATION__ALLOW_SHARED_BUCKET", "true")
        .with("AUTUMN_REPLICATION__S3__BUCKET", "from-env")
        .with("AUTUMN_REPLICATION__S3__REGION", "auto")
        .with(
            "AUTUMN_REPLICATION__S3__ENDPOINT",
            "https://minio.test:9000",
        )
        .with("AUTUMN_REPLICATION__S3__ACCESS_KEY_ID_ENV", "KEY")
        .with("AUTUMN_REPLICATION__S3__SECRET_ACCESS_KEY_ENV", "SECRET")
        .with("AUTUMN_REPLICATION__S3__FORCE_PATH_STYLE", "true");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);

    let replication = *config.replication.expect("materialized from env alone");
    assert!(replication.enabled);
    assert_eq!(replication.rpo_secs, 20);
    assert_eq!(replication.sync_interval_secs, Some(7));
    assert_eq!(replication.snapshot_interval_secs, 600);
    assert_eq!(replication.max_wal_bytes, 1_048_576);
    assert_eq!(replication.retention_hours, 12);
    assert_eq!(replication.verify_interval(), None);
    assert_eq!(replication.prefix.as_deref(), Some("replicas"));
    assert!(replication.allow_shared_bucket);
    let s3 = replication.s3.expect("s3 from env");
    assert_eq!(s3.bucket.as_deref(), Some("from-env"));
    assert_eq!(s3.endpoint.as_deref(), Some("https://minio.test:9000"));
    assert!(s3.force_path_style);
}

#[test]
fn replication_env_does_not_materialize_a_section_from_optional_keys_alone() {
    // A lone region/prefix cannot replicate anywhere, so it must not create a
    // section that then fails validation.
    let env = MockEnv::new()
        .with("AUTUMN_REPLICATION__S3__REGION", "auto")
        .with("AUTUMN_REPLICATION__PREFIX", "db")
        .with("AUTUMN_REPLICATION__ENABLED", "false");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert!(config.replication.is_none());
}

#[test]
fn a_path_destination_from_env_never_grows_an_empty_s3_section() {
    let env = MockEnv::new()
        .with("AUTUMN_REPLICATION__ENABLED", "true")
        .with("AUTUMN_REPLICATION__PATH", "/mnt/replica");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    let replication = *config.replication.expect("materialized");
    assert_eq!(replication.path.as_deref(), Some("/mnt/replica"));
    assert!(replication.s3.is_none(), "no S3 key was set");
    assert!(replication.validation_errors().is_empty());
}

#[test]
fn replication_env_overlays_a_toml_section() {
    let mut config: AutumnConfig = toml::from_str(
        "[replication]\nenabled = false\nretention_hours = 24\npath = \"/from-toml\"",
    )
    .expect("parse");
    let env = MockEnv::new().with("AUTUMN_REPLICATION__ENABLED", "true");
    config.apply_env_overrides_with_env(&env);
    let replication = *config.replication.expect("section");
    assert!(replication.enabled, "env flips the TOML toggle");
    assert_eq!(replication.retention_hours, 24, "TOML value survives");
    assert_eq!(replication.path.as_deref(), Some("/from-toml"));
}

#[test]
fn backup_offsite_parses_from_toml() {
    let toml = r#"
            [backup.offsite]
            prefix = "db"
            keep = 5
            auto_upload = true
            allow_shared_bucket = true

            [backup.offsite.s3]
            bucket = "offsite-backups"
            region = "auto"
            endpoint = "https://minio.example.test"
            access_key_id_env = "OFFSITE_KEY_ID"
            secret_access_key_env = "OFFSITE_SECRET"
            force_path_style = true
        "#;
    let config: AutumnConfig = toml::from_str(toml).unwrap();
    let offsite = config.backup.offsite.expect("offsite section present");
    assert_eq!(offsite.prefix.as_deref(), Some("db"));
    assert_eq!(offsite.keep, Some(5));
    assert!(offsite.auto_upload);
    assert!(offsite.allow_shared_bucket);
    assert_eq!(offsite.s3.bucket.as_deref(), Some("offsite-backups"));
    assert_eq!(offsite.s3.region.as_deref(), Some("auto"));
    assert_eq!(
        offsite.s3.endpoint.as_deref(),
        Some("https://minio.example.test")
    );
    // Credentials are indirected: config names the env vars, never the values.
    assert_eq!(
        offsite.s3.access_key_id_env.as_deref(),
        Some("OFFSITE_KEY_ID")
    );
    assert_eq!(
        offsite.s3.secret_access_key_env.as_deref(),
        Some("OFFSITE_SECRET")
    );
    assert!(offsite.s3.force_path_style);
}

#[test]
fn backup_offsite_defaults_to_none() {
    let config = AutumnConfig::default();
    assert!(config.backup.offsite.is_none());
}

#[test]
fn env_override_backup_offsite_fields() {
    let env = MockEnv::new()
        .with("AUTUMN_BACKUP__OFFSITE__S3__BUCKET", "offsite")
        .with("AUTUMN_BACKUP__OFFSITE__S3__REGION", "us-west-2")
        .with(
            "AUTUMN_BACKUP__OFFSITE__S3__ENDPOINT",
            "https://s3.offsite.test",
        )
        .with("AUTUMN_BACKUP__OFFSITE__S3__ACCESS_KEY_ID_ENV", "OFF_KEY")
        .with(
            "AUTUMN_BACKUP__OFFSITE__S3__SECRET_ACCESS_KEY_ENV",
            "OFF_SECRET",
        )
        .with("AUTUMN_BACKUP__OFFSITE__S3__FORCE_PATH_STYLE", "true")
        .with("AUTUMN_BACKUP__OFFSITE__PREFIX", "nightly")
        .with("AUTUMN_BACKUP__OFFSITE__KEEP", "3")
        .with("AUTUMN_BACKUP__OFFSITE__AUTO_UPLOAD", "true")
        .with("AUTUMN_BACKUP__OFFSITE__ALLOW_SHARED_BUCKET", "true");
    let mut config = AutumnConfig::default();

    config.apply_env_overrides_with_env(&env);

    let offsite = config.backup.offsite.expect("materialized from env");
    assert_eq!(offsite.s3.bucket.as_deref(), Some("offsite"));
    assert_eq!(offsite.s3.region.as_deref(), Some("us-west-2"));
    assert_eq!(
        offsite.s3.endpoint.as_deref(),
        Some("https://s3.offsite.test")
    );
    assert_eq!(offsite.s3.access_key_id_env.as_deref(), Some("OFF_KEY"));
    assert_eq!(
        offsite.s3.secret_access_key_env.as_deref(),
        Some("OFF_SECRET")
    );
    assert!(offsite.s3.force_path_style);
    assert_eq!(offsite.prefix.as_deref(), Some("nightly"));
    assert_eq!(offsite.keep, Some(3));
    assert!(offsite.auto_upload);
    assert!(offsite.allow_shared_bucket);
}

#[test]
fn env_override_backup_offsite_absent_stays_none() {
    let env = MockEnv::new();
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert!(config.backup.offsite.is_none());
}

#[test]
fn env_override_backup_offsite_lone_opt_out_toggle_stays_none() {
    // A lone opt-out toggle must not materialize an empty [backup.offsite],
    // which would then fail validation and `doctor` with "bucket is unset".
    for key in [
        "AUTUMN_BACKUP__OFFSITE__AUTO_UPLOAD",
        "AUTUMN_BACKUP__OFFSITE__ALLOW_SHARED_BUCKET",
    ] {
        let env = MockEnv::new().with(key, "false");
        let mut config = AutumnConfig::default();
        config.apply_env_overrides_with_env(&env);
        assert!(
            config.backup.offsite.is_none(),
            "{key}=false must not materialize an offsite section",
        );
    }
}

#[test]
fn env_override_backup_offsite_truthy_auto_upload_materializes() {
    // AUTO_UPLOAD=true needs a validated destination, so it does materialize.
    let env = MockEnv::new().with("AUTUMN_BACKUP__OFFSITE__AUTO_UPLOAD", "true");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    let offsite = config
        .backup
        .offsite
        .expect("auto_upload=true materializes offsite");
    assert!(offsite.auto_upload);
}

#[test]
fn env_override_backup_offsite_destination_key_materializes() {
    let env = MockEnv::new()
        .with("AUTUMN_BACKUP__OFFSITE__S3__BUCKET", "offsite")
        .with("AUTUMN_BACKUP__OFFSITE__AUTO_UPLOAD", "false");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    let offsite = config
        .backup
        .offsite
        .expect("a bucket key materializes offsite");
    assert_eq!(offsite.s3.bucket.as_deref(), Some("offsite"));
    assert!(!offsite.auto_upload);
}

#[test]
fn env_override_backup_offsite_lone_optional_key_stays_none() {
    // Optional keys alone cannot upload anywhere, so they must not produce an
    // empty section that then fails `doctor` with "bucket is unset" (#1791).
    for (key, val) in [
        ("AUTUMN_BACKUP__OFFSITE__S3__REGION", "us-east-1"),
        ("AUTUMN_BACKUP__OFFSITE__S3__ENDPOINT", "https://s3.test"),
        ("AUTUMN_BACKUP__OFFSITE__S3__FORCE_PATH_STYLE", "true"),
        ("AUTUMN_BACKUP__OFFSITE__PREFIX", "nightly"),
        ("AUTUMN_BACKUP__OFFSITE__KEEP", "3"),
    ] {
        let env = MockEnv::new().with(key, val);
        let mut config = AutumnConfig::default();
        config.apply_env_overrides_with_env(&env);
        assert!(
            config.backup.offsite.is_none(),
            "{key} is optional-only and must not materialize an offsite section",
        );
    }
}

#[test]
fn env_override_backup_offsite_credential_key_materializes() {
    for key in [
        "AUTUMN_BACKUP__OFFSITE__S3__ACCESS_KEY_ID_ENV",
        "AUTUMN_BACKUP__OFFSITE__S3__SECRET_ACCESS_KEY_ENV",
    ] {
        let env = MockEnv::new().with(key, "SOME_ENV_NAME");
        let mut config = AutumnConfig::default();
        config.apply_env_overrides_with_env(&env);
        assert!(
            config.backup.offsite.is_some(),
            "{key} is a required credential signal and must materialize offsite",
        );
    }
}

#[test]
fn env_override_backup_offsite_bucket_only_materializes() {
    let env = MockEnv::new().with("AUTUMN_BACKUP__OFFSITE__S3__BUCKET", "offsite");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    let offsite = config
        .backup
        .offsite
        .expect("a bucket key materializes offsite");
    assert_eq!(offsite.s3.bucket.as_deref(), Some("offsite"));
}

#[test]
fn env_override_backup_offsite_region_only_applied_when_materialized() {
    let env = MockEnv::new()
        .with("AUTUMN_BACKUP__OFFSITE__S3__BUCKET", "offsite")
        .with("AUTUMN_BACKUP__OFFSITE__S3__REGION", "us-west-2")
        .with("AUTUMN_BACKUP__OFFSITE__PREFIX", "nightly")
        .with("AUTUMN_BACKUP__OFFSITE__KEEP", "5");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    let offsite = config.backup.offsite.expect("bucket materializes offsite");
    assert_eq!(offsite.s3.region.as_deref(), Some("us-west-2"));
    assert_eq!(offsite.prefix.as_deref(), Some("nightly"));
    assert_eq!(offsite.keep, Some(5));
}

#[test]
fn env_override_database_auto_migrate_in_production() {
    let env = MockEnv::new().with("AUTUMN_DATABASE__AUTO_MIGRATE_IN_PRODUCTION", "true");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert!(config.database.auto_migrate_in_production);
}

#[test]
fn database_auto_migrate_defaults_to_none() {
    // Unset by default, so the profile decides: dev on, everything else opt-in (#1903).
    assert_eq!(DatabaseConfig::default().auto_migrate, None);
}

#[test]
fn env_override_database_auto_migrate() {
    let env = MockEnv::new().with("AUTUMN_DATABASE__AUTO_MIGRATE", "true");
    let mut config = AutumnConfig::default();
    assert_eq!(config.database.auto_migrate, None);
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.database.auto_migrate, Some(true));

    let env_false = MockEnv::new().with("AUTUMN_DATABASE__AUTO_MIGRATE", "false");
    let mut config_false = AutumnConfig::default();
    config_false.apply_env_overrides_with_env(&env_false);
    assert_eq!(config_false.database.auto_migrate, Some(false));
}

/// Issue #4199: the default queue is in memory, so a misspelt durable backend
/// must not reach it.
#[test]
fn a_misspelt_jobs_backend_in_toml_is_refused_like_its_siblings() {
    for name in ["postgresql", "Postgres", " postgres", ""] {
        let text = format!("[jobs]\nbackend = {name:?}\n");
        let error = toml::from_str::<AutumnConfig>(&text)
            .expect_err(name)
            .to_string();
        assert!(
            error.contains(&format!("unknown variant `{name}`"))
                && error.contains("expected one of `local`, `postgres`, `redis`, `sqlite`"),
            "{error}"
        );
    }
}

#[test]
fn every_jobs_backend_name_is_accepted() {
    for name in ["local", "postgres", "redis", "sqlite"] {
        let text = format!("[jobs]\nbackend = {name:?}\n");
        let config: AutumnConfig = toml::from_str(&text).expect(name);
        assert_eq!(config.jobs.backend, name);
        config.validate().expect(name);
    }
}

#[test]
fn a_misspelt_jobs_backend_in_the_environment_is_refused() {
    let env = MockEnv::new().with("AUTUMN_JOBS__BACKEND", "postgresql");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    let Err(ConfigError::Validation(message)) = config.validate() else {
        panic!("an unknown jobs backend must fail validation");
    };
    assert!(
        message.contains("AUTUMN_JOBS__BACKEND") && message.contains("`postgresql`"),
        "{message}"
    );
}

#[test]
fn a_blank_jobs_backend_in_the_environment_keeps_the_configured_one() {
    for blank in ["", "  "] {
        let env = MockEnv::new().with("AUTUMN_JOBS__BACKEND", blank);
        let mut config = AutumnConfig::default();
        config.jobs.backend = "postgres".to_owned();
        config.apply_env_overrides_with_env(&env);
        assert_eq!(config.jobs.backend, "postgres", "{blank:?}");
    }
}

#[test]
fn env_override_jobs_fields() {
    let env = MockEnv::new()
        .with("AUTUMN_JOBS__BACKEND", "redis")
        .with("AUTUMN_JOBS__WORKERS", "8")
        .with("AUTUMN_JOBS__MAX_ATTEMPTS", "12")
        .with("AUTUMN_JOBS__INITIAL_BACKOFF_MS", "750")
        .with("AUTUMN_JOBS__MAX_BACKOFF_MS", "90000")
        .with("AUTUMN_JOBS__REDIS__URL", "redis://jobs:6379/2")
        .with("AUTUMN_JOBS__REDIS__KEY_PREFIX", "myapp:jobs")
        .with("AUTUMN_JOBS__REDIS__VISIBILITY_TIMEOUT_MS", "45000");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);

    assert_eq!(config.jobs.backend, "redis");
    assert_eq!(config.jobs.workers, 8);
    assert_eq!(config.jobs.max_attempts, 12);
    assert_eq!(config.jobs.initial_backoff_ms, 750);
    assert_eq!(config.jobs.max_backoff_ms, 90_000);
    assert_eq!(
        config.jobs.redis.url.as_deref(),
        Some("redis://jobs:6379/2")
    );
    assert_eq!(config.jobs.redis.key_prefix, "myapp:jobs");
    assert_eq!(config.jobs.redis.visibility_timeout_ms, 45_000);
}

/// `jobs.default_timeout_ms` defaults to `0` (no limit) and reads from
/// TOML and the environment (issue #3051).
#[test]
fn jobs_default_timeout_ms_defaults_to_zero_and_overrides() {
    assert_eq!(AutumnConfig::default().jobs.default_timeout_ms, 0);

    let config: AutumnConfig = toml::from_str("[jobs]\ndefault_timeout_ms = 30000\n").unwrap();
    assert_eq!(config.jobs.default_timeout_ms, 30_000);

    let env = MockEnv::new().with("AUTUMN_JOBS__DEFAULT_TIMEOUT_MS", "1500");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.jobs.default_timeout_ms, 1_500);
}

// ── [retention] unified framework-owned data retention (issue #1605) ──

#[test]
fn retention_config_defaults_leave_every_dataset_unset() {
    // An unset dataset keeps its existing behavior, so every window defaults to
    // None and the section reports itself as unconfigured.
    let config = AutumnConfig::default();
    assert!(
        config.retention.job_history.is_none(),
        "job_history must default to unset"
    );
    assert!(config.retention.job_tracking.is_none());
    assert!(config.retention.idempotency.is_none());
    assert!(config.retention.experiment_assignments.is_none());
    assert!(config.retention.webhook_replay.is_none());
    assert!(config.retention.sessions.is_none());
    assert!(config.retention.audit_archives.is_none());
    assert!(
        !config.retention.any_window_configured(),
        "a default config must register no retention sweep at all"
    );
    assert_eq!(
        config.retention.sweep_interval, "1h",
        "the sweep cadence has a documented default even when no window is set"
    );
}

#[test]
fn retention_toml_deserializes_every_dataset_window() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [retention]
            sweep_interval = "30m"
            job_history = "90d"
            job_tracking = "7d"
            idempotency = "2d"
            experiment_assignments = "365d"
            webhook_replay = "3d"
            sessions = "30d"
            audit_archives = "400d"
            "#,
    )
    .unwrap();

    assert_eq!(config.retention.sweep_interval, "30m");
    assert_eq!(config.retention.job_history.as_deref(), Some("90d"));
    assert_eq!(config.retention.job_tracking.as_deref(), Some("7d"));
    assert_eq!(config.retention.idempotency.as_deref(), Some("2d"));
    assert_eq!(
        config.retention.experiment_assignments.as_deref(),
        Some("365d")
    );
    assert_eq!(config.retention.webhook_replay.as_deref(), Some("3d"));
    assert_eq!(config.retention.sessions.as_deref(), Some("30d"));
    assert_eq!(config.retention.audit_archives.as_deref(), Some("400d"));
    assert!(config.retention.any_window_configured());
    config.validate().expect("a well-formed section validates");
}

#[test]
fn env_override_retention_windows() {
    let env = MockEnv::new()
        .with("AUTUMN_RETENTION__SWEEP_INTERVAL", "15m")
        .with("AUTUMN_RETENTION__JOB_HISTORY", "45d")
        .with("AUTUMN_RETENTION__JOB_TRACKING", "2d")
        .with("AUTUMN_RETENTION__IDEMPOTENCY", "12h")
        .with("AUTUMN_RETENTION__EXPERIMENT_ASSIGNMENTS", "180d")
        .with("AUTUMN_RETENTION__WEBHOOK_REPLAY", "1d")
        .with("AUTUMN_RETENTION__SESSIONS", "14d")
        .with("AUTUMN_RETENTION__AUDIT_ARCHIVES", "365d")
        .with("AUTUMN_RETENTION__CUSTOM_DOMAINS", "30d");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);

    assert_eq!(config.retention.sweep_interval, "15m");
    assert_eq!(config.retention.job_history.as_deref(), Some("45d"));
    assert_eq!(config.retention.job_tracking.as_deref(), Some("2d"));
    assert_eq!(config.retention.idempotency.as_deref(), Some("12h"));
    assert_eq!(
        config.retention.experiment_assignments.as_deref(),
        Some("180d")
    );
    assert_eq!(config.retention.webhook_replay.as_deref(), Some("1d"));
    assert_eq!(config.retention.sessions.as_deref(), Some("14d"));
    assert_eq!(config.retention.audit_archives.as_deref(), Some("365d"));
    assert_eq!(config.retention.custom_domains.as_deref(), Some("30d"));
}

#[test]
fn env_override_retention_empty_value_clears_a_window() {
    // An empty env value unsets a window that autumn.toml declared.
    let env = MockEnv::new().with("AUTUMN_RETENTION__JOB_HISTORY", "");
    let mut config = AutumnConfig::default();
    config.retention.job_history = Some("90d".to_owned());
    config.apply_env_overrides_with_env(&env);

    assert!(config.retention.job_history.is_none());
}

#[test]
fn retention_validate_rejects_an_unparseable_window() {
    let mut config = AutumnConfig::default();
    config.retention.job_history = Some("ninety days".to_owned());
    let error = config
        .validate()
        .expect_err("an unparseable duration must fail boot, not be ignored");
    let message = error.to_string();
    assert!(
        message.contains("retention.job_history"),
        "the error must name the offending key: {message}"
    );
}

#[test]
fn retention_validate_rejects_a_zero_window() {
    // "0s" would purge everything the instant it is written: almost certainly a typo.
    let mut config = AutumnConfig::default();
    config.retention.sessions = Some("0s".to_owned());
    let error = config.validate().expect_err("a zero window must fail boot");
    assert!(error.to_string().contains("retention.sessions"), "{error}");
}

#[test]
fn retention_validate_rejects_an_unparseable_sweep_interval() {
    let mut config = AutumnConfig::default();
    config.retention.job_history = Some("30d".to_owned());
    config.retention.sweep_interval = "whenever".to_owned();
    let error = config.validate().expect_err("bad cadence must fail boot");
    assert!(
        error.to_string().contains("retention.sweep_interval"),
        "{error}"
    );
}

#[test]
fn retention_validate_accepts_a_default_config() {
    AutumnConfig::default()
        .validate()
        .expect("an unconfigured [retention] section must validate");
}

#[test]
fn job_tracking_config_defaults_ttl_86400_and_route_enabled() {
    let config = AutumnConfig::default();
    assert_eq!(config.jobs.tracking.ttl_secs, 86_400);
    assert!(config.jobs.tracking.route_enabled);
}

#[test]
fn env_override_jobs_tracking_fields() {
    let env = MockEnv::new()
        .with("AUTUMN_JOBS__TRACKING__TTL_SECS", "3600")
        .with("AUTUMN_JOBS__TRACKING__ROUTE_ENABLED", "false");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);

    assert_eq!(config.jobs.tracking.ttl_secs, 3_600);
    assert!(!config.jobs.tracking.route_enabled);
}

#[test]
fn jobs_toml_deserializes_tracking_fields() {
    let config: AutumnConfig = toml::from_str(
        r"
            [jobs.tracking]
            ttl_secs = 7200
            route_enabled = false
            ",
    )
    .unwrap();

    assert_eq!(config.jobs.tracking.ttl_secs, 7_200);
    assert!(!config.jobs.tracking.route_enabled);
}

#[test]
fn jobs_toml_deserializes_redis_visibility_timeout() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [jobs]
            backend = "redis"

            [jobs.redis]
            url = "redis://localhost:6379/5"
            key_prefix = "demo:jobs"
            visibility_timeout_ms = 15000
            "#,
    )
    .unwrap();

    assert_eq!(config.jobs.backend, "redis");
    assert_eq!(
        config.jobs.redis.url.as_deref(),
        Some("redis://localhost:6379/5")
    );
    assert_eq!(config.jobs.redis.key_prefix, "demo:jobs");
    assert_eq!(config.jobs.redis.visibility_timeout_ms, 15_000);
}

/// Issue #3055: the dead-letter cap is configurable, and `0` is unbounded.
#[test]
fn jobs_redis_dead_letter_limit_defaults_parses_and_overrides() {
    let defaults = JobRedisConfig::default();
    assert_eq!(defaults.dead_letter_limit, 10_000);
    assert_eq!(AutumnConfig::default().jobs.redis.dead_letter_limit, 10_000);

    let config: AutumnConfig =
        toml::from_str("[jobs.redis]\ndead_letter_limit = 0\n").expect("dead_letter_limit");
    assert_eq!(config.jobs.redis.dead_letter_limit, 0);

    let config: AutumnConfig = toml::from_str("[jobs.redis]\nkey_prefix = \"x\"\n").unwrap();
    assert_eq!(config.jobs.redis.dead_letter_limit, 10_000);

    let env = MockEnv::new().with("AUTUMN_JOBS__REDIS__DEAD_LETTER_LIMIT", "250");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.jobs.redis.dead_letter_limit, 250);
}

#[test]
fn outbox_validate_rejects_zero_values() {
    assert!(OutboxConfig::default().validate().is_ok());
    for config in [
        OutboxConfig {
            lease_ms: 0,
            ..OutboxConfig::default()
        },
        OutboxConfig {
            max_attempts: 0,
            ..OutboxConfig::default()
        },
        OutboxConfig {
            batch_size: 0,
            ..OutboxConfig::default()
        },
    ] {
        let error = config.validate().unwrap_err().to_string();
        assert!(error.contains("must be greater than zero"), "{error}");
    }
    let error = OutboxConfig {
        initial_backoff_ms: 300_000,
        max_backoff_ms: 1_000,
        ..OutboxConfig::default()
    }
    .validate()
    .unwrap_err()
    .to_string();
    assert!(error.contains("max_backoff_ms"), "{error}");
}

#[test]
fn outbox_defaults_parse_and_env_overrides() {
    let defaults = AutumnConfig::default().outbox;
    assert!(!defaults.enabled, "the outbox is off by default");
    assert_eq!(defaults, OutboxConfig::default());
    assert_eq!(defaults.max_attempts, 10);

    let config: AutumnConfig =
        toml::from_str("[outbox]\nenabled = true\nlease_ms = 5000\n").expect("outbox");
    assert!(config.outbox.enabled);
    assert_eq!(config.outbox.lease_ms, 5_000);
    assert_eq!(config.outbox.batch_size, 100, "unset keys keep defaults");

    let env = MockEnv::new()
        .with("AUTUMN_OUTBOX__ENABLED", "true")
        .with("AUTUMN_OUTBOX__POLL_INTERVAL_MS", "50")
        .with("AUTUMN_OUTBOX__BATCH_SIZE", "7")
        .with("AUTUMN_OUTBOX__MAX_ATTEMPTS", "3")
        .with("AUTUMN_OUTBOX__INITIAL_BACKOFF_MS", "20")
        .with("AUTUMN_OUTBOX__MAX_BACKOFF_MS", "200")
        .with("AUTUMN_OUTBOX__LEASE_MS", "900")
        .with("AUTUMN_OUTBOX__RETENTION_MS", "1000");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(
        config.outbox,
        OutboxConfig {
            enabled: true,
            poll_interval_ms: 50,
            batch_size: 7,
            max_attempts: 3,
            initial_backoff_ms: 20,
            max_backoff_ms: 200,
            lease_ms: 900,
            retention_ms: 1_000,
            ..OutboxConfig::default()
        }
    );
}

const REMOTE_SECRET: &str = "marketing-inbox-secret-0123456789abcdef";

fn destination(url: &str, topics: &[&str]) -> OutboxDestinationConfig {
    OutboxDestinationConfig {
        url: url.to_owned(),
        signing_secret: Some(REMOTE_SECRET.to_owned()),
        topics: topics.iter().map(|topic| (*topic).to_owned()).collect(),
    }
}

fn with_destinations(destinations: &[(&str, OutboxDestinationConfig)]) -> OutboxConfig {
    OutboxConfig {
        enabled: true,
        destinations: destinations
            .iter()
            .map(|(name, destination)| ((*name).to_owned(), destination.clone()))
            .collect(),
        ..OutboxConfig::default()
    }
}

#[test]
fn outbox_destinations_and_inbox_parse_from_toml() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [outbox]
            enabled = true

            [outbox.destinations.marketing]
            url = "https://marketing.internal/_autumn/inbox"
            signing_secret = "s3cret-value-0123456789abcdef0123"
            topics = ["deal.won", "contact.updated.v2"]

            [outbox.inbox]
            enabled = true
            signing_secret = "s3cret-value-0123456789abcdef0123"
            previous_signing_secrets = ["old-value-0123456789abcdef012345"]
            "#,
    )
    .expect("outbox remote config");
    let marketing = &config.outbox.destinations["marketing"];
    assert_eq!(marketing.url, "https://marketing.internal/_autumn/inbox");
    assert_eq!(marketing.topics, ["deal.won", "contact.updated.v2"]);
    assert!(config.outbox.inbox.enabled);
    assert_eq!(config.outbox.inbox.previous_signing_secrets.len(), 1);
    assert_eq!(config.outbox.inbox.timestamp_tolerance_secs, 300);
    config.outbox.validate().expect("valid");
}

#[test]
fn outbox_remote_secrets_resolve_from_the_environment() {
    let mut config = AutumnConfig {
        outbox: with_destinations(&[(
            "marketing",
            OutboxDestinationConfig {
                signing_secret: Some("${MARKETING_INBOX_SECRET}".to_owned()),
                ..destination("https://m/_autumn/inbox", &["deal.won"])
            },
        )]),
        ..AutumnConfig::default()
    };
    config.outbox.inbox.signing_secret = Some("${CORE_INBOX_SECRET}".to_owned());
    config.outbox.inbox.previous_signing_secrets = vec!["${OLD_SECRET}".to_owned()];
    let env = MockEnv::new()
        .with("MARKETING_INBOX_SECRET", "from-env-1")
        .with("CORE_INBOX_SECRET", "from-env-2")
        .with("OLD_SECRET", "from-env-3");
    config.apply_env_overrides_with_env(&env);
    assert_eq!(
        config.outbox.destinations["marketing"]
            .signing_secret
            .as_deref(),
        Some("from-env-1")
    );
    assert_eq!(
        config.outbox.inbox.signing_secret.as_deref(),
        Some("from-env-2")
    );
    assert_eq!(config.outbox.inbox.previous_signing_secrets, ["from-env-3"]);
}

#[test]
fn outbox_remote_unset_secret_reference_fails_validation() {
    let mut config = AutumnConfig {
        outbox: with_destinations(&[(
            "marketing",
            OutboxDestinationConfig {
                signing_secret: Some("${NOT_SET_ANYWHERE}".to_owned()),
                ..destination("https://m/_autumn/inbox", &["deal.won"])
            },
        )]),
        ..AutumnConfig::default()
    };
    config.apply_env_overrides_with_env(&MockEnv::new());
    let error = config.outbox.validate().unwrap_err().to_string();
    assert!(error.contains("NOT_SET_ANYWHERE"), "{error}");
}

#[test]
fn outbox_destination_validation_refuses_bad_values() {
    let cases: Vec<(OutboxConfig, &str)> = vec![
        (
            with_destinations(&[("m", destination("", &["deal.won"]))]),
            "url",
        ),
        (
            with_destinations(&[("m", destination("ftp://m/inbox", &["deal.won"]))]),
            "url",
        ),
        (
            with_destinations(&[("m", destination("https://m/_autumn/inbox", &[]))]),
            "topics",
        ),
        (
            with_destinations(&[("m", destination("https://m/i", &["autumn.event"]))]),
            "reserved",
        ),
        (
            with_destinations(&[("m", destination("https://m/i", &["deal won"]))]),
            "topic",
        ),
        (
            with_destinations(&[(
                "m",
                OutboxDestinationConfig {
                    signing_secret: None,
                    ..destination("https://m/i", &["deal.won"])
                },
            )]),
            "signing_secret",
        ),
        (
            with_destinations(&[
                ("a", destination("https://a/i", &["deal.won"])),
                ("b", destination("https://b/i", &["deal.won"])),
            ]),
            "more than one destination",
        ),
        (
            OutboxConfig {
                enabled: true,
                inbox: OutboxInboxConfig {
                    enabled: true,
                    ..OutboxInboxConfig::default()
                },
                ..OutboxConfig::default()
            },
            "signing_secret",
        ),
        (
            OutboxConfig {
                inbox: OutboxInboxConfig {
                    enabled: true,
                    signing_secret: Some(REMOTE_SECRET.to_owned()),
                    ..OutboxInboxConfig::default()
                },
                ..OutboxConfig::default()
            },
            "outbox.enabled",
        ),
        (
            OutboxConfig {
                enabled: true,
                retention_ms: 600_000,
                inbox: OutboxInboxConfig {
                    enabled: true,
                    signing_secret: Some(REMOTE_SECRET.to_owned()),
                    ..OutboxInboxConfig::default()
                },
                ..OutboxConfig::default()
            },
            "retention_ms",
        ),
    ];
    for (config, needle) in cases {
        let error = config.validate().unwrap_err().to_string();
        assert!(error.contains(needle), "{needle:?} not in {error:?}");
    }
    with_destinations(&[("m", destination("http://m/_autumn/inbox", &["deal.won"]))])
        .validate()
        .expect("plain http is allowed for an internal host");
}

#[test]
fn outbox_remote_weak_secret_is_refused_in_production() {
    let outbox = with_destinations(&[(
        "marketing",
        OutboxDestinationConfig {
            signing_secret: Some("short".to_owned()),
            ..destination("https://m/_autumn/inbox", &["deal.won"])
        },
    )]);
    let error = outbox
        .validate_signing_secrets(true)
        .unwrap_err()
        .to_string();
    assert!(error.contains("marketing"), "{error}");
    outbox
        .validate_signing_secrets(false)
        .expect("dev accepts any secret");
    let prod = AutumnConfig {
        profile: Some("prod".to_owned()),
        outbox,
        ..AutumnConfig::default()
    };
    assert!(prod.validate().is_err(), "boot validation checks it");
}

#[test]
fn outbox_remote_debug_redacts_secrets() {
    let mut config = with_destinations(&[("m", destination("https://m/i", &["deal.won"]))]);
    config.inbox.signing_secret = Some(REMOTE_SECRET.to_owned());
    config.inbox.previous_signing_secrets = vec![REMOTE_SECRET.to_owned()];
    let debug = format!("{config:?}");
    assert!(!debug.contains(REMOTE_SECRET), "{debug}");
    assert!(debug.contains("redacted"), "{debug}");
}

#[test]
fn job_queues_defaults_to_single_default_queue() {
    let config = AutumnConfig::default();
    assert!(config.jobs.queues.strict);
    assert_eq!(config.jobs.queues.queues.len(), 1);
    assert_eq!(config.jobs.queues.queues[0].name, "default");
    assert_eq!(config.jobs.queues.queues[0].weight, 1);
}

#[test]
fn jobs_without_queues_key_keeps_single_default_queue() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [jobs]
            backend = "local"
            workers = 4
            "#,
    )
    .unwrap();
    assert!(config.jobs.queues.strict);
    assert_eq!(config.jobs.queues.queues.len(), 1);
    assert_eq!(config.jobs.queues.queues[0].name, "default");
}

#[test]
fn job_queues_parse_ordered_list_as_strict_priority() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [jobs]
            backend = "local"
            queues = ["critical", "default", "low"]
            "#,
    )
    .unwrap();
    assert!(config.jobs.queues.strict, "list form is strict priority");
    let names: Vec<&str> = config
        .jobs
        .queues
        .queues
        .iter()
        .map(|q| q.name.as_str())
        .collect();
    assert_eq!(names, ["critical", "default", "low"]);
    assert!(config.jobs.queues.queues.iter().all(|q| q.weight == 1));
}

#[test]
fn job_queues_parse_weight_map_as_weighted() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [jobs]
            backend = "local"

            [jobs.queues]
            critical = 4
            default = 2
            low = 1
            "#,
    )
    .unwrap();
    assert!(!config.jobs.queues.strict, "map form is weighted");
    let weight = |name: &str| {
        config
            .jobs
            .queues
            .queues
            .iter()
            .find(|q| q.name == name)
            .map(|q| q.weight)
    };
    assert_eq!(weight("critical"), Some(4));
    assert_eq!(weight("default"), Some(2));
    assert_eq!(weight("low"), Some(1));
}

#[test]
fn job_queues_strict_list_rejects_duplicate_names() {
    let err = toml::from_str::<AutumnConfig>(
        r#"
            [jobs]
            queues = ["critical", "default", "critical"]
            "#,
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("duplicate queue name") && err.contains("critical"),
        "unexpected error: {err}"
    );
}

#[test]
fn job_queues_table_form_parses_caps_and_reserved_slots() {
    // A queue value is a bare weight or a table with `concurrency` (cap) and
    // `reserved` (dedicated) slots (#1623).
    let config: AutumnConfig = toml::from_str(
        r"
            [jobs.queues]
            critical = { weight = 3, reserved = 2 }
            bulk = { weight = 1, concurrency = 4 }
            default = 2
            ",
    )
    .unwrap();
    assert!(!config.jobs.queues.strict, "table form is weighted");
    let find = |name: &str| {
        config
            .jobs
            .queues
            .queues
            .iter()
            .find(|q| q.name == name)
            .cloned()
            .unwrap()
    };
    let critical = find("critical");
    assert_eq!(critical.weight, 3);
    assert_eq!(critical.reserved, Some(2));
    assert_eq!(critical.concurrency, None);
    let bulk = find("bulk");
    assert_eq!(bulk.weight, 1);
    assert_eq!(bulk.concurrency, Some(4));
    assert_eq!(bulk.reserved, None);
    // Bare integer still works alongside the table form.
    let default = find("default");
    assert_eq!(default.weight, 2);
    assert_eq!(default.concurrency, None);
    assert_eq!(default.reserved, None);
}

#[test]
fn job_queues_table_form_defaults_weight_to_one() {
    let config: AutumnConfig = toml::from_str(
        r"
            [jobs.queues]
            critical = { reserved = 1 }
            ",
    )
    .unwrap();
    let critical = &config.jobs.queues.queues[0];
    assert_eq!(critical.weight, 1, "omitted weight defaults to 1");
    assert_eq!(critical.reserved, Some(1));
}

#[test]
fn job_queues_table_form_rejects_zero_weight() {
    let err = toml::from_str::<AutumnConfig>(
        r"
            [jobs.queues]
            critical = { weight = 0, reserved = 1 }
            ",
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("weight must be at least 1") && err.contains("critical"),
        "unexpected error: {err}"
    );
}

#[test]
fn job_queues_table_form_rejects_unknown_setting() {
    let err = toml::from_str::<AutumnConfig>(
        r"
            [jobs.queues]
            critical = { weight = 1, bogus = 3 }
            ",
    )
    .unwrap_err()
    .to_string();
    assert!(err.contains("bogus"), "unexpected error: {err}");
}

#[test]
fn jobs_pin_defaults_empty_and_parses_from_toml() {
    let default = AutumnConfig::default();
    assert!(default.jobs.pin.is_empty(), "pin is empty by default (AC4)");
    let config: AutumnConfig = toml::from_str(
        r#"
            [jobs]
            pin = ["critical", "default"]
            "#,
    )
    .unwrap();
    assert_eq!(config.jobs.pin, vec!["critical", "default"]);
}

/// Issue #1623, AC6: `autumn doctor --strict` can only *prove* a zero-coverage
/// gap when the operator declares the fleet topology under `[jobs.fleet]
/// tiers` — every worker tier's `jobs.pin`. That key lives in the same
/// `autumn.toml` the app boots from, so the app's own schema must know it;
/// otherwise declaring the topology that makes the doctor check work is an
/// unknown config key that hard-fails boot under `strict_config_enforce_all`.
#[test]
fn jobs_fleet_tiers_parse_from_toml() {
    let default = AutumnConfig::default();
    assert!(
        default.jobs.fleet.tiers.is_empty(),
        "no fleet topology is declared by default (AC4)"
    );
    let config: AutumnConfig = toml::from_str(
        r#"
            [jobs.fleet]
            tiers = [["critical"], ["bulk", "default"], []]
            "#,
    )
    .unwrap();
    assert_eq!(
        config.jobs.fleet.tiers,
        vec![
            vec!["critical".to_owned()],
            vec!["bulk".to_owned(), "default".to_owned()],
            // An empty inner list is an unpinned tier that drains everything.
            Vec::<String>::new(),
        ],
    );
}

/// The regression this closes: `[jobs.fleet]` is documented for
/// `autumn doctor`, so an operator who declares it must still be able to
/// boot the app with the strictest config validation turned on.
#[test]
fn declared_fleet_topology_boots_under_enforce_all() {
    let temp = tempfile::tempdir().unwrap();
    let config_path = temp.path().join("autumn.toml");
    std::fs::write(
        &config_path,
        "[server]\nstrict_config = true\nstrict_config_enforce_all = true\n\n\
             [jobs]\npin = [\"critical\"]\n\n\
             [jobs.fleet]\ntiers = [[\"critical\"], [\"bulk\", \"default\"]]\n",
    )
    .unwrap();

    let env = FakeEnv(
        [
            ("AUTUMN_ENV".to_owned(), "prod".to_owned()),
            (
                "AUTUMN_MANIFEST_DIR".to_owned(),
                temp.path().to_str().unwrap().to_owned(),
            ),
        ]
        .into(),
    );

    let res = AutumnConfig::load_with_env(&env);
    assert!(
        res.is_ok(),
        "a declared [jobs.fleet] topology must not be an unknown config key: {res:?}"
    );
    let config = res.unwrap();
    assert_eq!(config.jobs.fleet.tiers.len(), 2);
    assert_eq!(config.jobs.pin, vec!["critical".to_owned()]);
}

/// A typo *inside* `[jobs.fleet]` must still be caught — accepting the
/// section must not turn it into an opaque bag that swallows mistakes. The
/// crate catches unknown keys through the strict-config schema walk (not
/// `deny_unknown_fields`), so this asserts it there.
#[test]
fn jobs_fleet_typo_is_caught_by_strict_config() {
    let temp = tempfile::tempdir().unwrap();
    let config_path = temp.path().join("autumn.toml");
    std::fs::write(
        &config_path,
        "[server]\nstrict_config = true\nstrict_config_enforce_all = true\n\n\
             [jobs.fleet]\nteirs = [[\"critical\"]]\n",
    )
    .unwrap();

    let env = FakeEnv(
        [
            ("AUTUMN_ENV".to_owned(), "prod".to_owned()),
            (
                "AUTUMN_MANIFEST_DIR".to_owned(),
                temp.path().to_str().unwrap().to_owned(),
            ),
        ]
        .into(),
    );

    let res = AutumnConfig::load_with_env(&env);
    assert!(
        res.is_err(),
        "a typo inside [jobs.fleet] must not be silently accepted"
    );
    let err_str = format!("{:?}", res.err().unwrap());
    assert!(
        err_str.contains("teirs"),
        "error should name the typo: {err_str}"
    );
}

#[test]
fn jobs_pin_env_override_is_comma_separated() {
    let env = MockEnv::new().with("AUTUMN_JOBS__PIN", "critical, bulk ,");
    let mut config = AutumnConfig::default();
    config.apply_jobs_env_overrides_with_env(&EnvOverrides::new(&env));
    assert_eq!(
        config.jobs.pin,
        vec!["critical".to_string(), "bulk".to_string()],
        "trims whitespace and drops empty entries"
    );
}

#[test]
fn job_queues_weighted_rejects_zero_weight() {
    let err = toml::from_str::<AutumnConfig>(
        r"
            [jobs.queues]
            critical = 4
            default = 0
            ",
    )
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("weight must be at least 1") && err.contains("default"),
        "unexpected error: {err}"
    );
}

#[test]
fn channels_defaults_to_in_process_backend() {
    let config = AutumnConfig::default();

    assert_eq!(config.channels.backend, ChannelBackend::InProcess);
    assert_eq!(config.channels.capacity, 32);
    assert_eq!(config.channels.replay_buffer, 256);
    assert_eq!(config.channels.redis.key_prefix, "autumn:channels");
    assert!(config.channels.redis.url.is_none());
}

#[test]
fn channels_env_overrides_fields() {
    let env = MockEnv::new()
        .with("AUTUMN_CHANNELS__BACKEND", "redis")
        .with("AUTUMN_CHANNELS__CAPACITY", "128")
        .with("AUTUMN_CHANNELS__REPLAY_BUFFER", "512")
        .with("AUTUMN_CHANNELS__REDIS__URL", "redis://channels:6379/4")
        .with("AUTUMN_CHANNELS__REDIS__KEY_PREFIX", "myapp:channels");
    let mut config = AutumnConfig::default();

    config.apply_env_overrides_with_env(&env);

    assert_eq!(config.channels.backend, ChannelBackend::Redis);
    assert_eq!(config.channels.capacity, 128);
    assert_eq!(config.channels.replay_buffer, 512);
    assert_eq!(
        config.channels.redis.url.as_deref(),
        Some("redis://channels:6379/4")
    );
    assert_eq!(config.channels.redis.key_prefix, "myapp:channels");
}

#[test]
fn channels_toml_deserializes_redis_backend() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [channels]
            backend = "redis"
            capacity = 64

            [channels.redis]
            url = "redis://localhost:6379/5"
            key_prefix = "demo:channels"
            "#,
    )
    .unwrap();

    assert_eq!(config.channels.backend, ChannelBackend::Redis);
    assert_eq!(config.channels.capacity, 64);
    assert_eq!(
        config.channels.redis.url.as_deref(),
        Some("redis://localhost:6379/5")
    );
    assert_eq!(config.channels.redis.key_prefix, "demo:channels");
}

#[test]
fn env_override_invalid_jobs_numeric_values_ignored() {
    let env = MockEnv::new()
        .with("AUTUMN_JOBS__WORKERS", "many")
        .with("AUTUMN_JOBS__MAX_ATTEMPTS", "a_lot")
        .with("AUTUMN_JOBS__INITIAL_BACKOFF_MS", "soon");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);

    assert_eq!(config.jobs.workers, 1);
    assert_eq!(config.jobs.max_attempts, 5);
    assert_eq!(config.jobs.initial_backoff_ms, 250);
}

// ── Server env override tests ────────────────────────────────

#[test]
fn env_override_server_port() {
    let env = MockEnv::new().with("AUTUMN_SERVER__PORT", "8080");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.server.port, 8080);
}

#[test]
fn parse_env_works() {
    let env = MockEnv::new().with("SOME_NUM", "123");
    let mut target: u32 = 0;
    parse_env(&EnvOverrides::new(&env), "SOME_NUM", &mut target);
    assert_eq!(target, 123);

    let env_err = MockEnv::new().with("SOME_NUM", "abc");
    let mut target_err: u32 = 0;
    parse_env(&EnvOverrides::new(&env_err), "SOME_NUM", &mut target_err);
    assert_eq!(target_err, 0); // Unchanged
}

#[test]
fn parse_env_option_string_works() {
    let env = MockEnv::new().with("SOME_OPT", "val");
    let mut target = None;
    parse_env_option_string(&env, "SOME_OPT", &mut target);
    assert_eq!(target, Some("val".to_string()));

    let env_empty = MockEnv::new().with("SOME_OPT", "");
    let mut target_empty = Some("old".to_string());
    parse_env_option_string(&env_empty, "SOME_OPT", &mut target_empty);
    assert_eq!(target_empty, None);
}

#[test]
fn parse_env_string_works() {
    let env = MockEnv::new().with("SOME_STR", "val");
    let mut target = "old".to_string();
    parse_env_string(&env, "SOME_STR", &mut target);
    assert_eq!(target, "val");
}

// ── server_timing_enabled resolver tests ────────────────────

fn cfg_with_profile(profile: Option<&str>) -> AutumnConfig {
    AutumnConfig {
        profile: profile.map(str::to_owned),
        ..Default::default()
    }
}

#[test]
fn server_timing_defaults_on_in_dev_profile() {
    let cfg = cfg_with_profile(Some("dev"));
    assert!(server_timing_enabled(&cfg));

    let cfg = cfg_with_profile(Some("development"));
    assert!(server_timing_enabled(&cfg));
}

#[test]
fn server_timing_defaults_off_in_prod_and_test_profiles() {
    let cfg = cfg_with_profile(Some("prod"));
    assert!(!server_timing_enabled(&cfg));

    let cfg = cfg_with_profile(Some("production"));
    assert!(!server_timing_enabled(&cfg));

    let cfg = cfg_with_profile(Some("test"));
    assert!(!server_timing_enabled(&cfg));

    let cfg = cfg_with_profile(None);
    assert!(!server_timing_enabled(&cfg));
}

#[test]
fn server_timing_explicit_config_overrides_profile_default() {
    let mut cfg = cfg_with_profile(Some("prod"));
    cfg.observability.server_timing = Some(true);
    assert!(server_timing_enabled(&cfg));

    let mut cfg = cfg_with_profile(Some("dev"));
    cfg.observability.server_timing = Some(false);
    assert!(!server_timing_enabled(&cfg));
}

#[test]
fn server_timing_env_override_wires_into_dispatcher() {
    let env = MockEnv::new().with("AUTUMN_OBSERVABILITY__SERVER_TIMING", "true");
    let mut config = cfg_with_profile(Some("prod"));
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.observability.server_timing, Some(true));
    assert!(server_timing_enabled(&config));

    let env = MockEnv::new().with("AUTUMN_OBSERVABILITY__SERVER_TIMING", "false");
    let mut config = cfg_with_profile(Some("dev"));
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.observability.server_timing, Some(false));
    assert!(!server_timing_enabled(&config));
}

#[test]
fn cost_section_defaults_and_toml() {
    let config = AutumnConfig::default();
    assert!(!config.cost.enabled);
    assert_eq!(config.cost.defer_threshold, None);
    assert_eq!(config.cost.defer_recheck_secs, 30);
    assert_eq!(config.cost.max_tenants, 1000);
    assert_eq!(config.cost.signal_refresh_secs, 5);

    let config: AutumnConfig =
        toml::from_str("[cost]\nenabled = true\ndefer_threshold = 400.5\n").expect("parse");
    assert!(config.cost.enabled);
    assert_eq!(config.cost.defer_threshold, Some(400.5));
    assert_eq!(
        config.cost.defer_recheck_secs, 30,
        "unset keys keep defaults"
    );
}

#[test]
fn cost_validation_names_the_bad_key() {
    assert!(CostConfig::default().validate().is_ok());
    let cost = CostConfig {
        defer_recheck_secs: 0,
        ..CostConfig::default()
    };
    assert!(cost.validate().unwrap_err().contains("defer_recheck_secs"));
    let cost = CostConfig {
        signal_refresh_secs: 0,
        ..CostConfig::default()
    };
    assert!(cost.validate().unwrap_err().contains("signal_refresh_secs"));
    for bad in [-1.0, f64::NAN, f64::INFINITY] {
        let cost = CostConfig {
            defer_threshold: Some(bad),
            ..CostConfig::default()
        };
        assert!(cost.validate().unwrap_err().contains("defer_threshold"));
    }
    let mut config = AutumnConfig::default();
    config.cost.defer_recheck_secs = 0;
    assert!(config.validate().is_err(), "AutumnConfig::validate runs it");
}

#[test]
fn cost_env_overrides_wire_into_dispatcher() {
    let env = MockEnv::new()
        .with("AUTUMN_COST__ENABLED", "true")
        .with("AUTUMN_COST__DEFER_THRESHOLD", "250")
        .with("AUTUMN_COST__DEFER_RECHECK_SECS", "10")
        .with("AUTUMN_COST__MAX_TENANTS", "7")
        .with("AUTUMN_COST__SIGNAL_REFRESH_SECS", "2");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert!(config.cost.enabled);
    assert_eq!(config.cost.defer_threshold, Some(250.0));
    assert_eq!(config.cost.defer_recheck_secs, 10);
    assert_eq!(config.cost.max_tenants, 7);
    assert_eq!(config.cost.signal_refresh_secs, 2);
}

#[test]
fn parse_env_bool_works() {
    let env = MockEnv::new().with("SOME_BOOL", "true");
    let mut target = false;
    parse_env_bool(&EnvOverrides::new(&env), "SOME_BOOL", &mut target);
    assert!(target);

    let env2 = MockEnv::new().with("SOME_BOOL", "1");
    let mut target2 = false;
    parse_env_bool(&EnvOverrides::new(&env2), "SOME_BOOL", &mut target2);
    assert!(target2);

    let env3 = MockEnv::new().with("SOME_BOOL", "0");
    let mut target3 = true;
    parse_env_bool(&EnvOverrides::new(&env3), "SOME_BOOL", &mut target3);
    assert!(!target3);

    let env_err = MockEnv::new().with("SOME_BOOL", "invalid");
    let mut target_err = true;
    parse_env_bool(&EnvOverrides::new(&env_err), "SOME_BOOL", &mut target_err);
    assert!(target_err); // Unchanged
}

#[test]
fn parse_env_csv_works() {
    let env = MockEnv::new().with("SOME_CSV", "a, b,c");
    let mut target = vec![];
    parse_env_csv(&env, "SOME_CSV", &mut target);
    assert_eq!(target, vec!["a", "b", "c"]);
}

/// Read one list key after `value` overrides a list that holds `from-toml`.
fn csv_override(
    key: &str,
    value: &str,
    list: fn(&mut AutumnConfig) -> &mut Vec<String>,
) -> Vec<String> {
    let mut config = AutumnConfig::default();
    *list(&mut config) = vec!["from-toml".to_owned()];
    config.apply_env_overrides_with_env(&MockEnv::new().with(key, value));
    std::mem::take(list(&mut config))
}

type ListKey = (&'static str, fn(&mut AutumnConfig) -> &mut Vec<String>);

#[test]
fn a_blank_csv_override_clears_the_list() {
    let keys: [ListKey; 8] = [
        ("AUTUMN_CLUSTER__SEED_PEERS", |c| &mut c.cluster.seed_peers),
        ("AUTUMN_TENANCY__PUBLIC_PATHS", |c| {
            &mut c.tenancy.public_paths
        }),
        ("AUTUMN_DEV__DEVTOOLS_ALLOWED_HOSTS", |c| {
            &mut c.dev.devtools_allowed_hosts
        }),
        ("AUTUMN_LOG__ACCESS_LOG_EXCLUDE", |c| {
            &mut c.log.access_log_exclude
        }),
        ("AUTUMN_CORS__ALLOWED_ORIGINS", |c| {
            &mut c.cors.allowed_origins
        }),
        ("AUTUMN_CORS__ALLOWED_METHODS", |c| {
            &mut c.cors.allowed_methods
        }),
        ("AUTUMN_CORS__ALLOWED_HEADERS", |c| {
            &mut c.cors.allowed_headers
        }),
        ("AUTUMN_SECURITY__TRUSTED_HOSTS__HOSTS", |c| {
            &mut c.security.trusted_hosts.hosts
        }),
    ];
    for (key, list) in keys {
        for blank in ["", "   ", ","] {
            assert!(
                csv_override(key, blank, list).is_empty(),
                "{key}={blank:?} must clear the list"
            );
        }
        assert_eq!(csv_override(key, "a,, b,", list), ["a", "b"], "{key}");
    }
}

/// An empty list allows everything for these keys, so an unfilled template slot
/// must not produce one.
#[test]
fn a_blank_csv_override_does_not_open_an_allow_list() {
    let keys: [ListKey; 4] = [
        ("AUTUMN_DEV__DEVTOOLS_EXTENSION_IDS", |c| {
            &mut c.dev.devtools_extension_ids
        }),
        ("AUTUMN_SECURITY__UPLOAD__ALLOWED_MIME_TYPES", |c| {
            &mut c.security.upload.allowed_mime_types
        }),
        ("AUTUMN_SECURITY__TRUSTED_PROXIES__RANGES", |c| {
            &mut c.security.trusted_proxies.ranges
        }),
        ("AUTUMN_SECURITY__RATE_LIMIT__TRUSTED_PROXIES", |c| {
            &mut c.security.rate_limit.trusted_proxies
        }),
    ];
    for (key, list) in keys {
        for blank in ["", "   ", ","] {
            assert_eq!(csv_override(key, blank, list), [""], "{key}={blank:?}");
        }
        assert_eq!(csv_override(key, "a,, b,", list), ["a", "b"], "{key}");
    }
}

#[test]
fn env_override_tenancy_quota_bytes() {
    // Unset: default stays 0 (unlimited).
    let env = MockEnv::new();
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.tenancy.quota_bytes, 0);

    let env = MockEnv::new().with("AUTUMN_TENANCY__QUOTA_BYTES", "1048576");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.tenancy.quota_bytes, 1_048_576);
}

#[test]
fn env_override_tenancy_enabled() {
    let env = MockEnv::new();
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert!(!config.tenancy.enabled);

    let env = MockEnv::new().with("AUTUMN_TENANCY__ENABLED", "true");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert!(config.tenancy.enabled);
}

#[test]
fn env_override_tenancy_string_fields() {
    let env = MockEnv::new()
        .with("AUTUMN_TENANCY__SOURCE", "jwt")
        .with("AUTUMN_TENANCY__HEADER_NAME", "x-org")
        .with("AUTUMN_TENANCY__SESSION_KEY", "org_id")
        .with("AUTUMN_TENANCY__JWT_CLAIM", "org")
        .with("AUTUMN_TENANCY__JWT_ISSUER", "https://issuer.example")
        .with("AUTUMN_TENANCY__JWT_AUDIENCE", "autumn-api")
        .with("AUTUMN_TENANCY__BASE_DOMAIN", "apps.example.com")
        .with("AUTUMN_TENANCY__LOGIN_REDIRECT", "/login")
        .with("AUTUMN_TENANCY__PUBLIC_PATHS", "/login, /signup ,/assets");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.tenancy.source, "jwt");
    assert_eq!(config.tenancy.header_name, "x-org");
    assert_eq!(config.tenancy.session_key, "org_id");
    assert_eq!(config.tenancy.jwt_claim, "org");
    assert_eq!(
        config.tenancy.jwt_issuer.as_deref(),
        Some("https://issuer.example")
    );
    assert_eq!(config.tenancy.jwt_audience.as_deref(), Some("autumn-api"));
    assert_eq!(
        config.tenancy.base_domain.as_deref(),
        Some("apps.example.com")
    );
    assert_eq!(config.tenancy.login_redirect.as_deref(), Some("/login"));
    assert_eq!(
        config.tenancy.public_paths,
        vec!["/login", "/signup", "/assets"]
    );
}

#[test]
fn env_override_tenancy_header_trust() {
    let mut config = AutumnConfig::default();
    assert_eq!(config.tenancy.header_trust, None);
    config.apply_env_overrides_with_env(
        &MockEnv::new().with("AUTUMN_TENANCY__HEADER_TRUST", "trusted_proxy"),
    );
    assert_eq!(
        config.tenancy.header_trust,
        Some(TenantHeaderTrust::TrustedProxy)
    );
    config.apply_env_overrides_with_env(
        &MockEnv::new().with("AUTUMN_TENANCY__HEADER_TRUST", "Any_Client"),
    );
    assert_eq!(
        config.tenancy.header_trust,
        Some(TenantHeaderTrust::AnyClient)
    );
    // An unknown value keeps the old value.
    config.apply_env_overrides_with_env(
        &MockEnv::new().with("AUTUMN_TENANCY__HEADER_TRUST", "everyone"),
    );
    assert_eq!(
        config.tenancy.header_trust,
        Some(TenantHeaderTrust::AnyClient)
    );
    config.apply_env_overrides_with_env(&MockEnv::new().with("AUTUMN_TENANCY__HEADER_TRUST", ""));
    assert_eq!(config.tenancy.header_trust, None);
}

#[test]
fn tenancy_defaults_to_the_session_source_with_no_header_trust() {
    let config: AutumnConfig = toml::from_str("[tenancy]\nenabled = true\n").expect("parses");
    assert_eq!(config.tenancy.source, "session");
    assert_eq!(config.tenancy.header_trust, None);
    let config: AutumnConfig =
        toml::from_str("[tenancy]\nsource = \"header\"\nheader_trust = \"trusted_proxy\"\n")
            .expect("parses");
    assert_eq!(
        config.tenancy.header_trust,
        Some(TenantHeaderTrust::TrustedProxy)
    );
    assert!(
        toml::from_str::<AutumnConfig>("[tenancy]\nheader_trust = \"everyone\"\n").is_err(),
        "an unknown header_trust must not parse"
    );
}

#[test]
fn env_override_isolation_knobs() {
    let env = MockEnv::new()
        .with("AUTUMN_TENANCY__MAX_CONCURRENT_REQUESTS", "32")
        .with("AUTUMN_TENANCY__MAX_DB_CONNECTIONS", "4")
        .with("AUTUMN_JOBS__TENANTS__MAX_CONCURRENT", "2")
        .with("AUTUMN_JOBS__TENANTS__LANES", "8")
        .with("AUTUMN_JOBS__TENANTS__LANES_PER_TENANT", "3")
        .with("AUTUMN_JOBS__POSTGRES__SHARD_LOCAL", "true");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.tenancy.max_concurrent_requests, 32);
    assert_eq!(config.tenancy.max_db_connections, 4);
    assert_eq!(config.jobs.tenants.max_concurrent, 2);
    assert_eq!(config.jobs.tenants.lanes, 8);
    assert_eq!(config.jobs.tenants.lanes_per_tenant, 3);
    assert!(config.jobs.postgres.shard_local);
}

#[test]
fn env_override_tenancy_eviction_knobs() {
    // Unset: defaults stay 0 (unbounded / disabled).
    let env = MockEnv::new();
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.tenancy.max_cells, 0);
    assert_eq!(config.tenancy.idle_ttl_secs, 0);

    let env = MockEnv::new()
        .with("AUTUMN_TENANCY__MAX_CELLS", "512")
        .with("AUTUMN_TENANCY__IDLE_TTL_SECS", "900");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.tenancy.max_cells, 512);
    assert_eq!(config.tenancy.idle_ttl_secs, 900);
}

#[test]
fn env_override_tenancy_secret() {
    use secrecy::ExposeSecret;

    let env = MockEnv::new();
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert!(config.tenancy.jwt_secret.is_none());

    // The value is trimmed.
    let env = MockEnv::new().with("AUTUMN_TENANCY__JWT_SECRET", "  s3cr3t-signing-key  ");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(
        config
            .tenancy
            .jwt_secret
            .as_ref()
            .map(|s| s.expose_secret().to_owned()),
        Some("s3cr3t-signing-key".to_string())
    );

    // A blank value clears the secret.
    let env = MockEnv::new().with("AUTUMN_TENANCY__JWT_SECRET", "   ");
    let mut config = AutumnConfig::default();
    config.tenancy.jwt_secret = Some(secrecy::SecretString::from("preexisting".to_string()));
    config.apply_env_overrides_with_env(&env);
    assert!(config.tenancy.jwt_secret.is_none());
}

#[test]
fn env_override_rate_limit_trusted_proxies() {
    let env = MockEnv::new().with(
        "AUTUMN_SECURITY__RATE_LIMIT__TRUSTED_PROXIES",
        "10.0.0.10, 203.0.113.0/24",
    );
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(
        config.security.rate_limit.trusted_proxies,
        vec!["10.0.0.10", "203.0.113.0/24"]
    );
}

#[test]
fn env_override_rate_limit_backend_redis() {
    use crate::security::config::RateLimitBackend;
    let env = MockEnv::new().with("AUTUMN_SECURITY__RATE_LIMIT__BACKEND", "redis");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.security.rate_limit.backend, RateLimitBackend::Redis);
}

#[test]
fn env_override_rate_limit_backend_memory() {
    use crate::security::config::RateLimitBackend;
    let env = MockEnv::new().with("AUTUMN_SECURITY__RATE_LIMIT__BACKEND", "memory");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.security.rate_limit.backend, RateLimitBackend::Memory);
}

#[test]
fn env_override_rate_limit_backend_invalid_ignored() {
    use crate::security::config::RateLimitBackend;
    let env = MockEnv::new().with("AUTUMN_SECURITY__RATE_LIMIT__BACKEND", "postgres");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.security.rate_limit.backend, RateLimitBackend::Memory);
}

#[cfg(feature = "redis")]
#[test]
fn env_override_rate_limit_on_backend_failure_fail_closed() {
    use crate::security::config::RateLimitBackendFailure;
    let env = MockEnv::new().with(
        "AUTUMN_SECURITY__RATE_LIMIT__ON_BACKEND_FAILURE",
        "fail_closed",
    );
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(
        config.security.rate_limit.on_backend_failure,
        RateLimitBackendFailure::FailClosed
    );
}

#[cfg(feature = "redis")]
#[test]
fn env_override_rate_limit_on_backend_failure_invalid_ignored() {
    use crate::security::config::RateLimitBackendFailure;
    let env = MockEnv::new().with("AUTUMN_SECURITY__RATE_LIMIT__ON_BACKEND_FAILURE", "explode");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(
        config.security.rate_limit.on_backend_failure,
        RateLimitBackendFailure::FailOpen
    );
}

#[cfg(feature = "redis")]
#[test]
fn env_override_rate_limit_redis_url() {
    let env = MockEnv::new().with(
        "AUTUMN_SECURITY__RATE_LIMIT__REDIS__URL",
        "redis://myhost:6379",
    );
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(
        config.security.rate_limit.redis.url.as_deref(),
        Some("redis://myhost:6379")
    );
}

#[cfg(feature = "redis")]
#[test]
fn env_override_rate_limit_redis_key_prefix() {
    let env = MockEnv::new().with("AUTUMN_SECURITY__RATE_LIMIT__REDIS__KEY_PREFIX", "prod:rl");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.security.rate_limit.redis.key_prefix, "prod:rl");
}

#[test]
fn env_override_server_host() {
    let env = MockEnv::new().with("AUTUMN_SERVER__HOST", "0.0.0.0");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.server.host, "0.0.0.0");
}

#[test]
fn env_override_server_shutdown_timeout() {
    let env = MockEnv::new().with("AUTUMN_SERVER__SHUTDOWN_TIMEOUT_SECS", "60");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.server.shutdown_timeout_secs, 60);
}

#[test]
fn env_override_invalid_server_port_ignored() {
    let env = MockEnv::new().with("AUTUMN_SERVER__PORT", "not_a_port");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.server.port, 3000);
}

#[test]
fn env_override_invalid_shutdown_timeout_ignored() {
    let env = MockEnv::new().with("AUTUMN_SERVER__SHUTDOWN_TIMEOUT_SECS", "forever");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.server.shutdown_timeout_secs, 30);
}

#[test]
fn server_config_defaults_unix_socket_none() {
    let config = AutumnConfig::default();
    assert!(config.server.unix_socket.is_none());
}

#[test]
fn env_override_server_unix_socket() {
    let env = MockEnv::new().with("AUTUMN_SERVER__UNIX_SOCKET", "/run/autumn/app.sock");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(
        config.server.unix_socket.as_deref(),
        Some("/run/autumn/app.sock")
    );
}

#[test]
fn unix_socket_parses_from_toml() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [server]
            unix_socket = "/tmp/autumn.sock"
            "#,
    )
    .expect("config with server.unix_socket should parse");
    assert_eq!(
        config.server.unix_socket.as_deref(),
        Some("/tmp/autumn.sock")
    );
}

// ── server.upgrade (#1674) ────────────────────────────────────

#[test]
fn server_upgrade_config_defaults_enabled_with_a_30s_readiness_budget() {
    // On by default: SIGUSR2's default disposition terminates the process, so
    // installing the handler is strictly safer.
    let config = AutumnConfig::default();
    assert!(config.server.upgrade.enabled);
    assert_eq!(config.server.upgrade.ready_timeout_secs, 30);
}

#[test]
fn server_upgrade_parses_from_toml() {
    let config: AutumnConfig = toml::from_str(
        r"
            [server.upgrade]
            enabled = false
            ready_timeout_secs = 5
            ",
    )
    .expect("config with [server.upgrade] should parse");
    assert!(!config.server.upgrade.enabled);
    assert_eq!(config.server.upgrade.ready_timeout_secs, 5);
}

#[test]
fn env_overrides_server_upgrade() {
    let env = MockEnv::new()
        .with("AUTUMN_SERVER__UPGRADE__ENABLED", "false")
        .with("AUTUMN_SERVER__UPGRADE__READY_TIMEOUT_SECS", "90");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert!(!config.server.upgrade.enabled);
    assert_eq!(config.server.upgrade.ready_timeout_secs, 90);
}

// ── server.tls (#1603) ────────────────────────────────────────

#[test]
fn server_config_defaults_tls_none() {
    let config = AutumnConfig::default();
    assert!(config.server.tls.is_none());
}

#[test]
fn server_tls_parses_from_toml() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [server.tls]
            cert_path = "/etc/autumn/tls/fullchain.pem"
            key_path = "/etc/autumn/tls/privkey.pem"
            "#,
    )
    .expect("config with [server.tls] should parse");
    let tls = config.server.tls.expect("tls configured");
    assert_eq!(
        tls.cert_path,
        Some(std::path::PathBuf::from("/etc/autumn/tls/fullchain.pem"))
    );
    assert_eq!(
        tls.key_path,
        Some(std::path::PathBuf::from("/etc/autumn/tls/privkey.pem"))
    );
    assert_eq!(tls.reload_interval_secs, 60);
    assert_eq!(tls.handshake_timeout_secs, 10);
    assert!(tls.acme.is_none());
    assert!(tls.validate().is_ok());
}

#[test]
fn server_tls_handshake_timeout_parses_from_toml() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [server.tls]
            cert_path = "cert.pem"
            key_path = "key.pem"
            handshake_timeout_secs = 25
            "#,
    )
    .expect("config with [server.tls] handshake_timeout_secs should parse");
    assert_eq!(config.server.tls.unwrap().handshake_timeout_secs, 25);
}

#[test]
fn server_tls_reload_interval_parses_from_toml() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [server.tls]
            cert_path = "cert.pem"
            key_path = "key.pem"
            reload_interval_secs = 120
            "#,
    )
    .expect("config with [server.tls] reload_interval_secs should parse");
    assert_eq!(config.server.tls.unwrap().reload_interval_secs, 120);
}

#[test]
fn server_tls_key_exchange_defaults_to_hybrid_and_parses_post_quantum_only() {
    let config = toml::from_str::<AutumnConfig>(
        r#"
            [server.tls]
            cert_path = "cert.pem"
            key_path = "key.pem"
            "#,
    )
    .expect("parses");
    assert_eq!(config.server.tls.unwrap().key_exchange, KeyExchange::Hybrid);
    let config = toml::from_str::<AutumnConfig>(
        r#"
            [server.tls]
            cert_path = "cert.pem"
            key_path = "key.pem"
            key_exchange = "post_quantum_only"
            "#,
    )
    .expect("parses");
    assert_eq!(
        config.server.tls.unwrap().key_exchange,
        KeyExchange::PostQuantumOnly
    );
    assert!(
        toml::from_str::<AutumnConfig>(
            r#"
                [server.tls]
                key_exchange = "classical"
                "#,
        )
        .is_err(),
        "an unknown mode is refused"
    );
}

#[test]
fn env_override_sets_server_tls_key_exchange() {
    let env = MockEnv::new()
        .with("AUTUMN_SERVER__TLS__CERT_PATH", "/env/cert.pem")
        .with("AUTUMN_SERVER__TLS__KEY_PATH", "/env/key.pem")
        .with("AUTUMN_SERVER__TLS__KEY_EXCHANGE", "post_quantum_only");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    let tls = config.server.tls.expect("env should materialize tls");
    assert_eq!(tls.key_exchange, KeyExchange::PostQuantumOnly);
}

/// The load error for one environment variable over an empty config.
fn env_load_error(key: &str, value: &str) -> Option<String> {
    let dir = tempfile::tempdir().expect("tempdir");
    let env = MockEnv::new()
        .with("AUTUMN_MANIFEST_DIR", dir.path().to_str().expect("utf-8"))
        .with("AUTUMN_ENV", "dev")
        .with(key, value);
    AutumnConfig::load_with_env(&env)
        .err()
        .map(|error| error.to_string())
}

/// #4065: the file already refuses the same value.
#[test]
fn a_misspelt_env_key_exchange_stops_the_load() {
    let error = env_load_error("AUTUMN_SERVER__TLS__KEY_EXCHANGE", "post-quantum-only")
        .expect("a misspelt mode must not leave the listener on hybrid");
    assert!(
        error.contains("AUTUMN_SERVER__TLS__KEY_EXCHANGE"),
        "{error}"
    );
    assert!(error.contains("post-quantum-only"), "{error}");
    assert!(error.contains("post_quantum_only"), "{error}");
}

/// One key per section and per way a section reads its values.
#[test]
fn an_unreadable_env_security_value_stops_the_load() {
    for (key, value) in [
        ("AUTUMN_SERVER__TLS__RELOAD_INTERVAL_SECS", "1h"),
        ("AUTUMN_SERVER__TLS__HANDSHAKE_TIMEOUT_SECS", "5s"),
        ("AUTUMN_SECURITY__CSRF__ENABLED", "yes"),
        ("AUTUMN_SECURITY__RATE_LIMIT__BURST", "ten"),
        ("AUTUMN_SECURITY__RATE_LIMIT__KEY_STRATEGY", "cookie"),
        ("AUTUMN_SECURITY__RATE_LIMIT__BACKEND", "memcached"),
        ("AUTUMN_SECURITY__FORBIDDEN_RESPONSE", "418"),
        ("AUTUMN_SECURITY__TRUSTED_PROXIES__TRUSTED_HOPS", "one"),
        ("AUTUMN_SECURITY__WEBHOOKS__REPLAY__BACKEND", "memcached"),
        (
            "AUTUMN_SECURITY__WEBHOOKS__REPLAY__ALLOW_MEMORY_IN_PRODUCTION",
            "yes",
        ),
        ("AUTUMN_BOT_PROTECTION__PROVIDER", "recaptcha"),
        ("AUTUMN_AUTH__LOCKOUT__ENABLED", "on"),
        ("AUTUMN_AUTH__PASSWORD__BREACH_CHECK", "fail-closed"),
        ("AUTUMN_SESSION__BACKEND", "memcached"),
        ("AUTUMN_SESSION__SECURE", "yes"),
        ("AUTUMN_CORS__ALLOW_CREDENTIALS", "no"),
        ("AUTUMN_TENANCY__ENABLED", "on"),
        ("AUTUMN_TENANCY__HEADER_TRUST", "everyone"),
        ("AUTUMN_ACTUATOR__SENSITIVE", "off"),
        ("AUTUMN_CLUSTER__ACCEPT_ANY_IROH_PEER", "no"),
        ("AUTUMN_IROH__SERVE_APP_TO_ANY_PEER", "no"),
        ("AUTUMN_IROH__RELAY", "relay"),
    ] {
        let error = env_load_error(key, value)
            .unwrap_or_else(|| panic!("{key}={value} must stop the load"));
        assert!(error.contains(key) && error.contains(value), "{error}");
    }
}

#[cfg(feature = "mail")]
#[test]
fn an_unreadable_env_smtp_tls_mode_stops_the_load() {
    let error = env_load_error("AUTUMN_MAIL__SMTP__TLS", "start-tls").expect("must stop");
    assert!(error.contains("AUTUMN_MAIL__SMTP__TLS"), "{error}");
}

#[test]
fn every_unreadable_env_security_value_is_named_at_once() {
    let dir = tempfile::tempdir().expect("tempdir");
    let env = MockEnv::new()
        .with("AUTUMN_MANIFEST_DIR", dir.path().to_str().expect("utf-8"))
        .with("AUTUMN_SECURITY__CSRF__ENABLED", "yes")
        .with("AUTUMN_SESSION__SECURE", "yes");
    let error = AutumnConfig::load_with_env(&env)
        .expect_err("two bad values")
        .to_string();
    assert!(error.contains("AUTUMN_SECURITY__CSRF__ENABLED"), "{error}");
    assert!(error.contains("AUTUMN_SESSION__SECURE"), "{error}");
}

/// A blank value is an unfilled template slot, and a value outside the
/// security sections keeps its warning.
#[test]
fn a_blank_or_non_security_env_value_does_not_stop_the_load() {
    for (key, value) in [
        ("AUTUMN_SERVER__TLS__KEY_EXCHANGE", ""),
        ("AUTUMN_SECURITY__CSRF__ENABLED", " "),
        ("AUTUMN_AUTH__LOCKOUT__ENABLED", "1"),
        ("AUTUMN_SERVER__PORT", "80a"),
        ("AUTUMN_LOG__FORMAT", "xml"),
    ] {
        assert_eq!(env_load_error(key, value), None, "{key}={value:?}");
    }
}

/// `apply_env_overrides_with_env` cannot fail, so it keeps the old value.
#[test]
fn applying_an_unreadable_env_security_value_keeps_the_old_one() {
    let env = MockEnv::new().with("AUTUMN_SECURITY__CSRF__ENABLED", "yes");
    let mut config = AutumnConfig::default();
    let before = config.security.csrf.enabled;
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.security.csrf.enabled, before);
}

#[test]
fn env_override_materializes_server_tls() {
    let env = MockEnv::new()
        .with("AUTUMN_SERVER__TLS__CERT_PATH", "/env/cert.pem")
        .with("AUTUMN_SERVER__TLS__KEY_PATH", "/env/key.pem")
        .with("AUTUMN_SERVER__TLS__RELOAD_INTERVAL_SECS", "90")
        .with("AUTUMN_SERVER__TLS__HANDSHAKE_TIMEOUT_SECS", "5");
    let mut config = AutumnConfig::default();
    assert!(config.server.tls.is_none());
    config.apply_env_overrides_with_env(&env);
    let tls = config.server.tls.expect("env should materialize tls");
    assert_eq!(
        tls.cert_path,
        Some(std::path::PathBuf::from("/env/cert.pem"))
    );
    assert_eq!(tls.key_path, Some(std::path::PathBuf::from("/env/key.pem")));
    assert_eq!(tls.reload_interval_secs, 90);
    assert_eq!(tls.handshake_timeout_secs, 5);
}

#[test]
fn env_override_updates_existing_server_tls_cert() {
    let mut config: AutumnConfig = toml::from_str(
        r#"
            [server.tls]
            cert_path = "toml-cert.pem"
            key_path = "toml-key.pem"
            "#,
    )
    .unwrap();
    let env = MockEnv::new().with("AUTUMN_SERVER__TLS__CERT_PATH", "override-cert.pem");
    config.apply_env_overrides_with_env(&env);
    let tls = config.server.tls.expect("tls configured");
    assert_eq!(
        tls.cert_path,
        Some(std::path::PathBuf::from("override-cert.pem"))
    );
    assert_eq!(tls.key_path, Some(std::path::PathBuf::from("toml-key.pem")));
}

#[test]
fn no_tls_env_leaves_tls_none() {
    let env = MockEnv::new().with("AUTUMN_SERVER__PORT", "8080");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert!(config.server.tls.is_none());
}

// ── [iroh] ────────────────────────────────────────────────────

/// Valid endpoint ids: ed25519 public keys as 64 lowercase hex characters.
const PEER_A: &str = "af06a3e3291714e4f356c19c9b15cd1951ec6e6662aa77be07547f289383341d";
const PEER_B: &str = "2df04125f0015afb47ce853aef8772094ff9498c14cb1b9e12973c2927da0fa6";

#[test]
fn iroh_is_off_and_private_by_default() {
    let iroh = IrohConfig::default();
    assert!(!iroh.enabled);
    assert_eq!(iroh.relay, IrohRelayMode::Disabled);
    assert_eq!(iroh.address_lookup, IrohAddressLookup::Static);
    assert_eq!(
        iroh.secret_key_path,
        std::path::PathBuf::from(".autumn/iroh/secret.key")
    );
    assert_eq!(iroh.bind_addr, "0.0.0.0:0");
    assert!(iroh.relay_urls.is_empty());
    assert!(iroh.allowed_peers.is_empty());
    assert!(AutumnConfig::default().validate().is_ok());
}

#[test]
fn iroh_parses_every_key() {
    let config: AutumnConfig = toml::from_str(&format!(
        "[iroh]\nenabled = true\nsecret_key_path = \"/var/lib/app/iroh.key\"\n\
             bind_addr = \"0.0.0.0:7947\"\nrelay = \"custom\"\n\
             relay_urls = [\"https://relay.example.com\"]\naddress_lookup = \"n0-dns\"\n\
             allowed_peers = [\"{PEER_A}\"]\n"
    ))
    .expect("[iroh] parses");
    let iroh = &config.iroh;
    assert!(iroh.enabled);
    assert_eq!(
        iroh.secret_key_path,
        std::path::PathBuf::from("/var/lib/app/iroh.key")
    );
    assert_eq!(iroh.bind_addr, "0.0.0.0:7947");
    assert_eq!(iroh.relay, IrohRelayMode::Custom);
    assert_eq!(
        iroh.relay_urls,
        vec!["https://relay.example.com".to_owned()]
    );
    assert_eq!(iroh.address_lookup, IrohAddressLookup::N0Dns);
    assert_eq!(iroh.allowed_peers, vec![PEER_A.to_owned()]);
    assert!(config.validate().is_ok());
}

#[test]
fn iroh_keys_are_in_the_strict_schema() {
    let keys = AutumnConfig::get_schema_keys();
    let iroh = keys.get("iroh").expect("[iroh] in the schema");
    for key in [
        "allow_readable_secret_key",
        "allow_http_relay",
        "serve_app",
        "serve_app_to_any_peer",
        "enabled",
        "secret_key_path",
        "bind_addr",
        "relay",
        "relay_urls",
        "address_lookup",
        "allowed_peers",
    ] {
        assert!(iroh.contains(key), "missing iroh.{key}");
    }
    assert!(keys["cluster"].contains("transport"));
    assert!(keys["cluster"].contains("accept_any_iroh_peer"));
}

fn iroh_error(toml_src: &str) -> String {
    let config: AutumnConfig = toml::from_str(toml_src).expect("parses");
    config.validate().expect_err("must be rejected").to_string()
}

#[test]
fn iroh_custom_relay_needs_https_urls() {
    let err = iroh_error("[iroh]\nenabled = true\nrelay = \"custom\"\n");
    assert!(err.contains("iroh.relay_urls"), "{err}");
    let err = iroh_error(
        "[iroh]\nenabled = true\nrelay = \"custom\"\nrelay_urls = [\"http://relay.example\"]\n",
    );
    assert!(err.contains("https://"), "{err}");
}

#[test]
fn iroh_relay_urls_without_custom_relay_are_rejected() {
    let err = iroh_error("[iroh]\nenabled = true\nrelay_urls = [\"https://relay.example.com\"]\n");
    assert!(err.contains("relay = \"custom\""), "{err}");
}

/// Parse `[iroh]` through the config loader's deserializer and `toml`.
fn iroh_from(toml_src: &str) -> Result<IrohConfig, String> {
    let value: toml::Value = toml::from_str(toml_src).map_err(|err| err.to_string())?;
    let loaded: AutumnConfig = super::value_de::from_value(value).map_err(|err| err.to_string())?;
    let direct: AutumnConfig = toml::from_str(toml_src).map_err(|err| err.to_string())?;
    assert_eq!(loaded.iroh, direct.iroh, "the two readers agree");
    Ok(loaded.iroh)
}

#[test]
fn iroh_relay_takes_a_list_of_urls() {
    let iroh = iroh_from(
        "[iroh]\nenabled = true\nrelay = [\"https://a.example\", \"https://b.example\"]\n",
    )
    .expect("a list of relay URLs parses");
    assert_eq!(iroh.relay, IrohRelayMode::Custom);
    assert_eq!(
        iroh.relay_urls,
        vec![
            "https://a.example".to_owned(),
            "https://b.example".to_owned()
        ]
    );
    assert!(iroh.validate().is_ok(), "{:?}", iroh.validate());
}

#[test]
fn iroh_relay_takes_one_url() {
    let iroh = iroh_from("[iroh]\nrelay = \"https://relay.example\"\n").expect("parses");
    assert_eq!(iroh.relay, IrohRelayMode::Custom);
    assert_eq!(iroh.relay_urls, vec!["https://relay.example".to_owned()]);
}

#[test]
fn iroh_relay_modes_still_parse() {
    for (mode, expected) in [
        ("disabled", IrohRelayMode::Disabled),
        ("n0", IrohRelayMode::N0),
        ("custom", IrohRelayMode::Custom),
    ] {
        let iroh = iroh_from(&format!("[iroh]\nrelay = \"{mode}\"\n")).expect("parses");
        assert_eq!(iroh.relay, expected, "{mode}");
    }
    let iroh = iroh_from("[iroh]\nrelay = [\"n0\"]\n").expect("a one-mode list parses");
    assert_eq!(iroh.relay, IrohRelayMode::N0);
    assert!(iroh.relay_urls.is_empty());
}

#[test]
fn iroh_relay_list_and_relay_urls_are_not_both_set() {
    let err = iroh_from(
        "[iroh]\nrelay = [\"https://a.example\"]\nrelay_urls = [\"https://b.example\"]\n",
    )
    .expect_err("two places for the URLs");
    assert!(err.contains("iroh.relay_urls"), "{err}");
}

#[test]
fn iroh_relay_list_does_not_mix_a_mode_and_urls() {
    for bad in [
        "[\"n0\", \"https://a.example\"]",
        "[\"disabled\", \"n0\"]",
        "[\"custom\"]",
        "[\"relay.example\"]",
    ] {
        let err = iroh_from(&format!("[iroh]\nrelay = {bad}\n")).expect_err(bad);
        assert!(err.contains("relay"), "{bad}: {err}");
    }
}

#[test]
fn iroh_relay_takes_urls_from_the_env() {
    let env = MockEnv::new().with("AUTUMN_IROH__RELAY", "https://a.example, https://b.example");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.iroh.relay, IrohRelayMode::Custom);
    assert_eq!(
        config.iroh.relay_urls,
        vec![
            "https://a.example".to_owned(),
            "https://b.example".to_owned()
        ]
    );

    // A mode from the env drops the TOML relay URLs.
    let mut config: AutumnConfig =
        toml::from_str("[iroh]\nrelay = [\"https://a.example\"]\n").expect("parses");
    config.apply_env_overrides_with_env(&MockEnv::new().with("AUTUMN_IROH__RELAY", "n0"));
    assert_eq!(config.iroh.relay, IrohRelayMode::N0);
    assert!(config.iroh.relay_urls.is_empty());
    assert!(config.validate().is_ok(), "{:?}", config.validate());

    // A value that is not a mode or URLs is ignored.
    let env = MockEnv::new().with("AUTUMN_IROH__RELAY", "n0,https://a.example");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.iroh.relay, IrohRelayMode::Disabled);
    assert!(config.iroh.relay_urls.is_empty());
}

#[test]
fn parse_iroh_relay_reads_a_mode_or_urls() {
    assert_eq!(
        parse_iroh_relay::<&str>(&[]),
        Ok((IrohRelayMode::Disabled, Vec::new()))
    );
    assert_eq!(
        parse_iroh_relay(&[" n0 "]),
        Ok((IrohRelayMode::N0, Vec::new()))
    );
    assert_eq!(
        parse_iroh_relay(&["https://a.example", ""]),
        Ok((IrohRelayMode::Custom, vec!["https://a.example".to_owned()]))
    );
    assert!(parse_iroh_relay(&["n0", "https://a.example"]).is_err());
    assert!(parse_iroh_relay(&["custom"]).is_err());
}

#[test]
fn an_empty_relay_string_is_refused() {
    for blank in ["", " ", ",", " , "] {
        assert!(
            iroh_from(&format!("[iroh]\nrelay = \"{blank}\"\n")).is_err(),
            "{blank:?}"
        );
    }
    let env = MockEnv::new().with("AUTUMN_IROH__RELAY", ",");
    let mut config: AutumnConfig =
        toml::from_str("[iroh]\nrelay = [\"https://a.example\"]\n").expect("parses");
    config.apply_env_overrides_with_env(&env);
    assert_eq!(
        config.iroh.relay,
        IrohRelayMode::Custom,
        "a blank env is ignored"
    );
    assert_eq!(config.iroh.relay_urls.len(), 1);
}

#[test]
fn a_bad_iroh_section_names_the_iroh_table() {
    let err = iroh_from("iroh = \"on\"\n").expect_err("not a table");
    assert!(
        err.contains("an [iroh] table") && !err.contains("IrohConfigToml"),
        "{err}"
    );
}

#[test]
fn iroh_rejects_an_allowed_peer_that_is_not_an_endpoint_id() {
    let err = iroh_error("[iroh]\nenabled = true\nallowed_peers = [\"10.0.0.1:7947\"]\n");
    assert!(err.contains("iroh.allowed_peers[0]"), "{err}");
}

#[test]
fn iroh_rejects_a_bind_addr_that_is_not_a_socket_addr() {
    let err = iroh_error("[iroh]\nenabled = true\nbind_addr = \"localhost:7947\"\n");
    assert!(err.contains("iroh.bind_addr"), "{err}");
}

#[test]
fn iroh_http_relay_urls_need_an_explicit_opt_in() {
    let base =
        "[iroh]\nenabled = true\nrelay = \"custom\"\nrelay_urls = [\"http://127.0.0.1:3340\"]\n";
    assert!(iroh_error(base).contains("allow_http_relay"));
    let config: AutumnConfig =
        toml::from_str(&format!("{base}allow_http_relay = true\n")).expect("parses");
    assert!(config.validate().is_ok(), "{:?}", config.validate());
}

#[cfg(feature = "iroh")]
#[test]
fn iroh_rejects_an_id_that_is_hex_but_not_a_key() {
    // 64 hex characters, but not a point on the curve: iroh refuses it.
    let bad = "ff".repeat(32);
    if bad.parse::<::iroh::PublicKey>().is_ok() {
        return;
    }
    let err = iroh_error(&format!(
        "[iroh]\nenabled = true\nallowed_peers = [\"{bad}\"]\n"
    ));
    assert!(err.contains("iroh.allowed_peers[0]"), "{err}");
}

#[test]
fn iroh_serve_app_needs_an_allow_list_or_an_explicit_opt_in() {
    let err = iroh_error("[iroh]\nenabled = true\nserve_app = true\n");
    assert!(err.contains("iroh.allowed_peers"), "{err}");
    assert!(err.contains("serve_app_to_any_peer"), "{err}");
    for extra in [
        format!("allowed_peers = [\"{PEER_A}\"]\n"),
        "serve_app_to_any_peer = true\n".to_owned(),
    ] {
        let config: AutumnConfig = toml::from_str(&format!(
            "[iroh]\nenabled = true\nserve_app = true\n{extra}"
        ))
        .expect("parses");
        assert!(
            config.validate().is_ok(),
            "{extra}: {:?}",
            config.validate()
        );
    }
    let env = MockEnv::new()
        .with("AUTUMN_IROH__SERVE_APP", "true")
        .with("AUTUMN_IROH__SERVE_APP_TO_ANY_PEER", "true");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert!(config.iroh.serve_app && config.iroh.serve_app_to_any_peer);
}

#[test]
fn iroh_rejects_unknown_modes_at_parse_time() {
    assert!(toml::from_str::<AutumnConfig>("[iroh]\nrelay = \"public\"\n").is_err());
    assert!(toml::from_str::<AutumnConfig>("[iroh]\naddress_lookup = \"mdns\"\n").is_err());
}

fn iroh_cluster(seeds: &str, advertise: Option<&str>) -> AutumnConfig {
    let advertise = advertise.map_or_else(String::new, |a| format!("advertise_addr = \"{a}\"\n"));
    toml::from_str(&format!(
        "[iroh]\nenabled = true\n\
             [cluster]\nenabled = true\ntransport = \"iroh\"\n\
             secret = \"a-shared-cluster-secret-value-32\"\nseed_peers = [{seeds}]\n{advertise}"
    ))
    .expect("parses")
}

#[test]
fn cluster_transport_is_tcp_by_default() {
    assert_eq!(ClusterConfig::default().transport, ClusterTransport::Tcp);
}

#[test]
fn cluster_iroh_transport_takes_endpoint_id_peers() {
    let seeds = format!("\"{PEER_A}\", \"{PEER_B}@10.0.0.2:7947\"");
    let config = iroh_cluster(&seeds, None);
    assert_eq!(config.cluster.transport, ClusterTransport::Iroh);
    assert!(config.validate().is_ok(), "{:?}", config.validate());
}

#[test]
fn cluster_iroh_transport_rejects_a_host_port_seed() {
    let err = iroh_cluster("\"10.0.0.2:7946\"", None)
        .validate()
        .expect_err("a host:port seed is not an iroh peer")
        .to_string();
    assert!(err.contains("cluster.seed_peers[0]"), "{err}");
}

#[test]
fn cluster_iroh_advertise_addr_is_a_direct_ip_and_port() {
    let seed = format!("\"{PEER_A}\"");
    assert!(
        iroh_cluster(&seed, Some("203.0.113.5:7947"))
            .validate()
            .is_ok()
    );
    for bad in ["node-a.internal:7947", "0.0.0.0:7947", "203.0.113.5:0"] {
        let err = iroh_cluster(&seed, Some(bad))
            .validate()
            .expect_err("not a dialable ip:port")
            .to_string();
        assert!(err.contains("cluster.advertise_addr"), "{bad}: {err}");
    }
}

#[test]
fn cluster_iroh_transport_needs_iroh_enabled() {
    let config: AutumnConfig = toml::from_str(
        "[cluster]\nenabled = true\ntransport = \"iroh\"\n\
             secret = \"a-shared-cluster-secret-value-32\"\n",
    )
    .expect("parses");
    let err = config.validate().expect_err("no endpoint").to_string();
    assert!(err.contains("[iroh] enabled = true"), "{err}");
}

#[test]
fn env_override_sets_iroh_and_the_cluster_transport() {
    let env = MockEnv::new()
        .with("AUTUMN_IROH__ENABLED", "true")
        .with("AUTUMN_IROH__SECRET_KEY_PATH", "/keys/iroh.key")
        .with("AUTUMN_IROH__BIND_ADDR", "0.0.0.0:7947")
        .with("AUTUMN_IROH__RELAY", "custom")
        .with(
            "AUTUMN_IROH__RELAY_URLS",
            "https://a.example,https://b.example",
        )
        .with("AUTUMN_IROH__ADDRESS_LOOKUP", "n0-dns")
        .with("AUTUMN_IROH__ALLOWED_PEERS", PEER_A)
        .with("AUTUMN_CLUSTER__TRANSPORT", "iroh")
        .with("AUTUMN_CLUSTER__ACCEPT_ANY_IROH_PEER", "true");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    let iroh = &config.iroh;
    assert!(iroh.enabled);
    assert_eq!(
        iroh.secret_key_path,
        std::path::PathBuf::from("/keys/iroh.key")
    );
    assert_eq!(iroh.bind_addr, "0.0.0.0:7947");
    assert_eq!(iroh.relay, IrohRelayMode::Custom);
    assert_eq!(iroh.relay_urls.len(), 2);
    assert_eq!(iroh.address_lookup, IrohAddressLookup::N0Dns);
    assert_eq!(iroh.allowed_peers, vec![PEER_A.to_owned()]);
    assert_eq!(config.cluster.transport, ClusterTransport::Iroh);
    assert!(config.cluster.accept_any_iroh_peer);
}

#[test]
fn iroh_enabled_without_the_feature_fails_boot() {
    let err = IrohConfig::check_feature(true, FeatureBuild::Absent).expect_err("no iroh runtime");
    assert!(err.to_string().contains("`iroh` feature"), "{err}");
    assert!(IrohConfig::check_feature(false, FeatureBuild::Absent).is_ok());
    assert!(IrohConfig::check_feature(true, FeatureBuild::Present).is_ok());
}

#[test]
fn iroh_peer_addresses_parse_with_and_without_a_direct_address() {
    assert_eq!(parse_iroh_peer(PEER_A), Ok((PEER_A, None)));
    assert_eq!(
        parse_iroh_peer(&format!("{PEER_B}@10.0.0.2:7947")),
        Ok((PEER_B, Some("10.0.0.2:7947".parse().unwrap())))
    );
    assert_eq!(
        parse_iroh_peer(&format!("{PEER_B}@[::1]:7947")),
        Ok((PEER_B, Some("[::1]:7947".parse().unwrap())))
    );
    assert!(parse_iroh_peer("not-an-id").is_err());
    assert!(parse_iroh_peer(&format!("{PEER_A}@nowhere")).is_err());
    assert!(
        parse_iroh_peer(&PEER_A.to_uppercase()).is_err(),
        "ids are lowercase"
    );
}

// ── [server.http3] ────────────────────────────────────────────

#[test]
fn server_http3_is_off_by_default() {
    let config = AutumnConfig::default();
    let h3 = &config.server.http3;
    assert!(!h3.enabled);
    assert_eq!(h3.port, None);
    assert_eq!(h3.max_idle_timeout_secs, 30);
    assert_eq!(h3.max_concurrent_bidi_streams, 100);
    assert_eq!(h3.alt_svc_max_age, 86_400);
    assert!(config.validate().is_ok());
}

#[test]
fn server_http3_parses_every_key_from_toml() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [server.tls]
            cert_path = "cert.pem"
            key_path = "key.pem"

            [server.http3]
            enabled = true
            port = 8443
            max_idle_timeout_secs = 15
            max_concurrent_bidi_streams = 32
            alt_svc_max_age = 3600
            "#,
    )
    .expect("[server.http3] should parse");
    let h3 = &config.server.http3;
    assert!(h3.enabled);
    assert_eq!(h3.port, Some(8443));
    assert_eq!(h3.max_idle_timeout_secs, 15);
    assert_eq!(h3.max_concurrent_bidi_streams, 32);
    assert_eq!(h3.alt_svc_max_age, 3600);
    assert!(config.validate().is_ok());
}

#[test]
fn server_http3_keys_are_in_the_strict_schema() {
    let keys = AutumnConfig::get_schema_keys();
    let h3 = keys
        .get("server.http3")
        .expect("[server.http3] in the schema");
    for key in [
        "enabled",
        "port",
        "max_idle_timeout_secs",
        "max_concurrent_bidi_streams",
        "alt_svc_max_age",
    ] {
        assert!(h3.contains(key), "missing server.http3.{key}");
    }
}

#[test]
fn server_http3_enabled_without_tls_is_rejected() {
    let config: AutumnConfig = toml::from_str("[server.http3]\nenabled = true\n").expect("parses");
    let err = config.validate().expect_err("h3 needs [server.tls]");
    assert!(err.to_string().contains("[server.tls]"), "{err}");
}

#[test]
fn server_http3_disabled_without_tls_is_accepted() {
    let config: AutumnConfig =
        toml::from_str("[server.http3]\nenabled = false\nport = 1\n").expect("parses");
    assert!(config.validate().is_ok());
}

#[test]
fn server_http3_rejects_zero_limits() {
    for (key, value) in [
        ("max_idle_timeout_secs", 0),
        ("max_concurrent_bidi_streams", 0),
    ] {
        let config: AutumnConfig = toml::from_str(&format!(
            "[server.tls]\ncert_path = \"c\"\nkey_path = \"k\"\n\
                 [server.http3]\nenabled = true\n{key} = {value}\n"
        ))
        .expect("parses");
        let err = config.validate().expect_err("zero must be rejected");
        assert!(err.to_string().contains(key), "{err}");
    }
}

#[test]
fn server_http3_alt_svc_value_names_port_and_max_age() {
    let h3 = Http3Config {
        enabled: true,
        alt_svc_max_age: 600,
        ..Http3Config::default()
    };
    assert_eq!(h3.alt_svc_value(443), "h3=\":443\"; ma=600");
}

#[test]
fn server_http3_port_falls_back_to_the_tcp_port() {
    let mut h3 = Http3Config::default();
    assert_eq!(h3.effective_port(8443), 8443);
    h3.port = Some(9443);
    assert_eq!(h3.effective_port(8443), 9443);
}

#[test]
fn env_override_sets_server_http3() {
    let env = MockEnv::new()
        .with("AUTUMN_SERVER__HTTP3__ENABLED", "true")
        .with("AUTUMN_SERVER__HTTP3__PORT", "8443")
        .with("AUTUMN_SERVER__HTTP3__MAX_IDLE_TIMEOUT_SECS", "12")
        .with("AUTUMN_SERVER__HTTP3__MAX_CONCURRENT_BIDI_STREAMS", "7")
        .with("AUTUMN_SERVER__HTTP3__ALT_SVC_MAX_AGE", "60");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    let h3 = &config.server.http3;
    assert!(h3.enabled);
    assert_eq!(h3.port, Some(8443));
    assert_eq!(h3.max_idle_timeout_secs, 12);
    assert_eq!(h3.max_concurrent_bidi_streams, 7);
    assert_eq!(h3.alt_svc_max_age, 60);
}

// ── deploy (#1607) ────────────────────────────────────────────

#[test]
fn deploy_absent_is_none() {
    let config = AutumnConfig::default();
    assert!(config.deploy.is_none());
    let parsed: AutumnConfig =
        toml::from_str("[server]\nport = 3000\n").expect("config without [deploy] should parse");
    assert!(parsed.deploy.is_none());
}

#[test]
fn deploy_defaults_from_bare_table() {
    let config: AutumnConfig =
        toml::from_str("[deploy]\n").expect("bare [deploy] table should parse");
    let deploy = config.deploy.expect("deploy configured");
    assert_eq!(deploy.host, None);
    assert_eq!(deploy.user, "root");
    assert_eq!(deploy.ssh_port, 22);
    assert_eq!(deploy.app_name, None);
    assert_eq!(deploy.app_dir, None);
    assert_eq!(deploy.service_name, None);
    assert_eq!(deploy.readiness_timeout_secs, 60);
    assert_eq!(deploy.keep_releases, 3);
    // Host preparation is on by default. A plain `#[serde(default)]` would
    // deserialize `false` while `DeployConfig::default()` says `true`.
    assert!(deploy.install_proxy);
}

#[test]
fn deploy_full_table_parses() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [deploy]
            host = "203.0.113.10"
            user = "deploy"
            ssh_port = 2222
            app_name = "myapp"
            app_dir = "/srv/myapp"
            service_name = "myapp-web"
            readiness_timeout_secs = 90
            keep_releases = 5
            install_proxy = false
            "#,
    )
    .expect("full [deploy] table should parse");
    let deploy = config.deploy.expect("deploy configured");
    assert_eq!(deploy.host.as_deref(), Some("203.0.113.10"));
    assert_eq!(deploy.user, "deploy");
    assert_eq!(deploy.ssh_port, 2222);
    assert_eq!(deploy.app_name.as_deref(), Some("myapp"));
    assert_eq!(deploy.app_dir.as_deref(), Some("/srv/myapp"));
    assert_eq!(deploy.service_name.as_deref(), Some("myapp-web"));
    assert_eq!(deploy.readiness_timeout_secs, 90);
    assert_eq!(deploy.keep_releases, 5);
    assert!(
        !deploy.install_proxy,
        "the host-prep opt-out parses (#1607)"
    );
    assert!(deploy.validate().is_ok());
}

#[test]
fn deploy_validate_rejects_missing_host() {
    // A bare table parses, but validate() rejects it for the missing host.
    let missing = DeployConfig::default();
    let err = missing
        .validate()
        .expect_err("missing host must be rejected");
    assert!(
        err.contains("host"),
        "error should name the missing key: {err}"
    );

    let blank = DeployConfig {
        host: Some("   ".to_owned()),
        ..DeployConfig::default()
    };
    assert!(blank.validate().is_err());

    let ok = DeployConfig {
        host: Some("example.com".to_owned()),
        ..DeployConfig::default()
    };
    assert!(ok.validate().is_ok());
}

#[test]
fn env_override_materializes_deploy() {
    let env = MockEnv::new()
        .with("AUTUMN_DEPLOY__HOST", "203.0.113.10")
        .with("AUTUMN_DEPLOY__USER", "deploy")
        .with("AUTUMN_DEPLOY__SSH_PORT", "2222")
        .with("AUTUMN_DEPLOY__APP_NAME", "myapp")
        .with("AUTUMN_DEPLOY__APP_DIR", "/srv/myapp")
        .with("AUTUMN_DEPLOY__SERVICE_NAME", "myapp-web")
        .with("AUTUMN_DEPLOY__READINESS_TIMEOUT_SECS", "90")
        .with("AUTUMN_DEPLOY__KEEP_RELEASES", "5")
        .with("AUTUMN_DEPLOY__PROFILE", "staging");
    let mut config = AutumnConfig::default();
    assert!(config.deploy.is_none());
    config.apply_env_overrides_with_env(&env);
    let deploy = config.deploy.expect("env should materialize deploy");
    assert_eq!(deploy.host.as_deref(), Some("203.0.113.10"));
    assert_eq!(deploy.user, "deploy");
    assert_eq!(deploy.ssh_port, 2222);
    assert_eq!(deploy.app_name.as_deref(), Some("myapp"));
    assert_eq!(deploy.app_dir.as_deref(), Some("/srv/myapp"));
    assert_eq!(deploy.service_name.as_deref(), Some("myapp-web"));
    assert_eq!(deploy.readiness_timeout_secs, 90);
    assert_eq!(deploy.keep_releases, 5);
    assert_eq!(deploy.profile, "staging");
    assert!(deploy.validate().is_ok());
}

#[test]
fn env_override_declines_deploy_host_preparation() {
    // The key is in the presence probe, so setting only it materializes
    // `[deploy]`; otherwise an env-only config would silently skip it.
    let env = MockEnv::new().with("AUTUMN_DEPLOY__INSTALL_PROXY", "false");
    let mut config = AutumnConfig::default();
    assert!(config.deploy.is_none());
    config.apply_env_overrides_with_env(&env);
    let deploy = config.deploy.expect("env should materialize deploy");
    assert!(!deploy.install_proxy);

    let mut from_toml: AutumnConfig =
        toml::from_str("[deploy]\nhost = \"203.0.113.10\"\ninstall_proxy = true\n").unwrap();
    from_toml.apply_env_overrides_with_env(&env);
    assert!(!from_toml.deploy.expect("deploy configured").install_proxy);
}

#[test]
fn deploy_bake_defaults_to_off() {
    let config: AutumnConfig = toml::from_str("[deploy]\nhost = \"h\"\n").unwrap();
    let bake = config.deploy.expect("deploy").bake;
    assert_eq!(bake.duration_secs, 0);
    assert_eq!(bake.interval_secs, 10);
    assert_eq!(bake.min_requests, 20);
    assert!(bake.max_error_rate.is_none());
    assert!(bake.max_p99_ms.is_none());
}

#[test]
fn deploy_bake_parses_from_toml() {
    let config: AutumnConfig = toml::from_str(
        "[deploy]\nhost = \"h\"\n\n[deploy.bake]\nduration_secs = 300\n\
             interval_secs = 15\nmin_requests = 50\nmax_error_rate = 0.01\nmax_p99_ms = 400\n",
    )
    .unwrap();
    let bake = config.deploy.expect("deploy").bake;
    assert_eq!(bake.duration_secs, 300);
    assert_eq!(bake.interval_secs, 15);
    assert_eq!(bake.min_requests, 50);
    assert_eq!(bake.max_error_rate, Some(0.01));
    assert_eq!(bake.max_p99_ms, Some(400));
}

#[test]
fn env_override_wins_over_toml_deploy_bake_and_ignores_a_bad_value() {
    let mut config: AutumnConfig = toml::from_str(
        "[deploy]\nhost = \"h\"\n\n[deploy.bake]\nduration_secs = 300\nmax_p99_ms = 400\n",
    )
    .unwrap();
    let env = MockEnv::new()
        .with("AUTUMN_DEPLOY__BAKE__DURATION_SECS", "60")
        // Not a number: the TOML value stays.
        .with("AUTUMN_DEPLOY__BAKE__MAX_P99_MS", "5m");
    config.apply_env_overrides_with_env(&env);
    let bake = config.deploy.expect("deploy").bake;
    assert_eq!(bake.duration_secs, 60);
    assert_eq!(bake.max_p99_ms, Some(400));
}

#[test]
fn env_override_sets_every_deploy_bake_key() {
    // Each key alone materializes [deploy].
    let env = MockEnv::new()
        .with("AUTUMN_DEPLOY__BAKE__DURATION_SECS", "120")
        .with("AUTUMN_DEPLOY__BAKE__INTERVAL_SECS", "5")
        .with("AUTUMN_DEPLOY__BAKE__MIN_REQUESTS", "7")
        .with("AUTUMN_DEPLOY__BAKE__MAX_ERROR_RATE", "0.02")
        .with("AUTUMN_DEPLOY__BAKE__MAX_P99_MS", "300");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    let bake = config.deploy.expect("env should materialize deploy").bake;
    assert_eq!(bake.duration_secs, 120);
    assert_eq!(bake.interval_secs, 5);
    assert_eq!(bake.min_requests, 7);
    assert_eq!(bake.max_error_rate, Some(0.02));
    assert_eq!(bake.max_p99_ms, Some(300));

    let only = MockEnv::new().with("AUTUMN_DEPLOY__BAKE__MAX_P99_MS", "250");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&only);
    assert_eq!(
        config.deploy.expect("materialized").bake.max_p99_ms,
        Some(250)
    );
}

#[test]
fn env_override_sets_deploy_tls_enabled_and_host() {
    let env = MockEnv::new()
        .with("AUTUMN_DEPLOY__TLS__ENABLED", "true")
        .with("AUTUMN_DEPLOY__TLS__HOST", "app.example.com");
    let mut config = AutumnConfig::default();
    assert!(config.deploy.is_none());
    config.apply_env_overrides_with_env(&env);
    let deploy = config.deploy.expect("env should materialize deploy");
    assert!(deploy.tls.enabled);
    assert_eq!(deploy.tls.host.as_deref(), Some("app.example.com"));
}

#[test]
fn env_override_wins_over_toml_deploy_tls_host() {
    let mut config: AutumnConfig = toml::from_str(
        r#"
            [deploy]
            host = "203.0.113.10"

            [deploy.tls]
            enabled = true
            host = "toml.example.com"
            "#,
    )
    .unwrap();
    assert_eq!(
        config.deploy.as_ref().unwrap().tls.host.as_deref(),
        Some("toml.example.com"),
    );

    let env = MockEnv::new().with("AUTUMN_DEPLOY__TLS__HOST", "env.example.com");
    config.apply_env_overrides_with_env(&env);
    let deploy = config.deploy.unwrap();
    assert!(deploy.tls.enabled);
    assert_eq!(deploy.tls.host.as_deref(), Some("env.example.com"));
}

#[test]
fn deploy_profile_defaults_to_production() {
    // A deploy never silently runs the `dev` profile.
    let config: AutumnConfig = toml::from_str(
        r#"
            [deploy]
            host = "203.0.113.10"
            "#,
    )
    .unwrap();
    let deploy = config.deploy.expect("deploy configured");
    assert_eq!(deploy.profile, "prod");
    assert_eq!(DeployConfig::default().profile, "prod");
}

#[test]
fn deploy_profile_honors_toml_and_env_override() {
    let mut config: AutumnConfig = toml::from_str(
        r#"
            [deploy]
            host = "toml-host"
            profile = "staging"
            "#,
    )
    .unwrap();
    assert_eq!(config.deploy.as_ref().unwrap().profile, "staging");

    let env = MockEnv::new().with("AUTUMN_DEPLOY__PROFILE", "prod");
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.deploy.unwrap().profile, "prod");
}

#[test]
fn env_override_materializes_deploy_from_single_host() {
    let env = MockEnv::new().with("AUTUMN_DEPLOY__HOST", "198.51.100.7");
    let mut config = AutumnConfig::default();
    assert!(config.deploy.is_none());
    config.apply_env_overrides_with_env(&env);
    let deploy = config.deploy.expect("env should materialize deploy");
    assert_eq!(deploy.host.as_deref(), Some("198.51.100.7"));
    assert_eq!(deploy.user, "root");
    assert_eq!(deploy.ssh_port, 22);
    assert_eq!(deploy.readiness_timeout_secs, 60);
    assert_eq!(deploy.keep_releases, 3);
}

#[test]
fn env_override_updates_existing_deploy_host() {
    let mut config: AutumnConfig = toml::from_str(
        r#"
            [deploy]
            host = "toml-host"
            user = "deploy"
            ssh_port = 2200
            "#,
    )
    .unwrap();
    let env = MockEnv::new().with("AUTUMN_DEPLOY__HOST", "env-host");
    config.apply_env_overrides_with_env(&env);
    let deploy = config.deploy.expect("deploy configured");
    assert_eq!(deploy.host.as_deref(), Some("env-host"));
    assert_eq!(deploy.user, "deploy");
    assert_eq!(deploy.ssh_port, 2200);
}

#[test]
fn env_override_parses_deploy_ssh_port_u16() {
    let env = MockEnv::new()
        .with("AUTUMN_DEPLOY__HOST", "example.com")
        .with("AUTUMN_DEPLOY__SSH_PORT", "65535");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    let deploy = config.deploy.expect("env should materialize deploy");
    assert_eq!(deploy.ssh_port, 65_535_u16);
}

#[test]
fn no_deploy_env_leaves_deploy_none() {
    let env = MockEnv::new().with("AUTUMN_SERVER__PORT", "8080");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert!(config.deploy.is_none());
}

// ── deploy fleet hosts (#1621) ────────────────────────────────

#[test]
fn deploy_hosts_list_parses_in_declaration_order_and_defaults_to_empty() {
    // Declaration order is the rollout order, so parsing must preserve it.
    let config: AutumnConfig = toml::from_str(
        r#"
            [deploy]
            hosts = ["web-1.example.com", "web-2.example.com", "web-3.example.com"]
            "#,
    )
    .expect("[deploy] hosts list should parse");
    let deploy = config.deploy.expect("deploy configured");
    assert_eq!(
        deploy.hosts,
        vec![
            "web-1.example.com".to_owned(),
            "web-2.example.com".to_owned(),
            "web-3.example.com".to_owned(),
        ],
        "hosts must parse in declaration order (the documented rollout order), got: {:?}",
        deploy.hosts
    );
    assert_eq!(
        deploy.host, None,
        "the fleet spelling must not populate the legacy scalar, got: {:?}",
        deploy.host
    );

    let bare: AutumnConfig =
        toml::from_str("[deploy]\nhost = \"203.0.113.10\"\n").expect("legacy table parses");
    let bare_deploy = bare.deploy.expect("deploy configured");
    assert!(
        bare_deploy.hosts.is_empty(),
        "a pre-#1621 [deploy] table must resolve to an empty hosts list, got: {:?}",
        bare_deploy.hosts
    );
    assert!(
        DeployConfig::default().hosts.is_empty(),
        "the hand-written Default impl must seed an empty hosts list, got: {:?}",
        DeployConfig::default().hosts
    );
}

fn group(role: &str, hosts: &[&str]) -> DeployGroup {
    DeployGroup {
        role: role.to_owned(),
        hosts: hosts.iter().map(|h| (*h).to_owned()).collect(),
    }
}

#[test]
fn deploy_groups_parse_from_toml() {
    let cfg: DeployConfig = toml::from_str(
        "[[groups]]\nrole = \"web\"\nhosts = [\"10.0.0.1\", \"10.0.0.2\"]\n\n\
             [[groups]]\nrole = \"worker\"\nhosts = [\"10.0.0.3\"]\n",
    )
    .unwrap();
    assert_eq!(
        cfg.groups,
        [
            group("web", &["10.0.0.1", "10.0.0.2"]),
            group("worker", &["10.0.0.3"])
        ]
    );
    assert!(toml::from_str::<DeployConfig>("[[groups]]\nrole = \"web\"\nhost = \"x\"\n").is_err());
}

/// Strict config knows the `[[deploy.groups]]` keys and flags a typo.
#[test]
fn strict_config_accepts_deploy_groups() {
    let schema = AutumnConfig::get_schema_keys();
    let ok = "[[deploy.groups]]\nrole = \"web\"\nhosts = [\"10.0.0.1\"]\n";
    let errors = AutumnConfig::validate_toml(ok, &schema);
    assert!(errors.is_empty(), "{errors:?}");
    let typo = "[[deploy.groups]]\nrole = \"web\"\nhostz = [\"10.0.0.1\"]\n";
    let errors = AutumnConfig::validate_toml(typo, &schema);
    assert!(!errors.is_empty(), "a typo in a group must be flagged");
}

#[test]
fn deploy_group_hosts_keep_group_then_host_order() {
    let cfg = DeployConfig {
        groups: vec![
            group("web", &[" 10.0.0.1 ", "10.0.0.2"]),
            group("JOBS", &["10.0.0.3"]),
            group("critical", &["10.0.0.4"]),
        ],
        ..DeployConfig::default()
    };
    let hosts = cfg.group_hosts().unwrap();
    let pairs: Vec<(&str, &str)> = hosts
        .iter()
        .map(|h| (h.host.as_str(), h.role.as_str()))
        .collect();
    assert_eq!(
        pairs,
        [
            ("10.0.0.1", "web"),
            ("10.0.0.2", "web"),
            ("10.0.0.3", "worker"),
            ("10.0.0.4", "critical"),
        ]
    );
    assert!(cfg.validate().is_ok(), "{:?}", cfg.validate());
}

#[test]
fn deploy_group_hosts_refuse_a_bad_shape() {
    let cases: [(DeployConfig, &str); 7] = [
        (
            DeployConfig {
                host: Some("10.0.0.9".to_owned()),
                groups: vec![group("web", &["10.0.0.1"])],
                ..DeployConfig::default()
            },
            "mutually exclusive",
        ),
        (
            DeployConfig {
                hosts: vec!["10.0.0.9".to_owned()],
                groups: vec![group("web", &["10.0.0.1"])],
                ..DeployConfig::default()
            },
            "mutually exclusive",
        ),
        (
            DeployConfig {
                groups: vec![group(" ", &["10.0.0.1"])],
                ..DeployConfig::default()
            },
            "role is blank",
        ),
        (
            DeployConfig {
                groups: vec![group("Bad Role!", &["10.0.0.1"])],
                ..DeployConfig::default()
            },
            "invalid role",
        ),
        (
            DeployConfig {
                groups: vec![group("web", &[])],
                ..DeployConfig::default()
            },
            "no hosts",
        ),
        (
            DeployConfig {
                groups: vec![group("web", &["10.0.0.1", "  "])],
                ..DeployConfig::default()
            },
            "host 1 is blank",
        ),
        (
            DeployConfig {
                groups: vec![group("web", &["10.0.0.1"]), group("worker", &["10.0.0.1"])],
                ..DeployConfig::default()
            },
            "more than once",
        ),
    ];
    for (cfg, needle) in cases {
        let err = cfg.group_hosts().expect_err(needle);
        assert!(err.contains(needle), "want {needle:?}, got {err}");
        let err = cfg.validate().expect_err(needle);
        assert!(err.contains(needle), "validate: want {needle:?}, got {err}");
    }
}

#[test]
fn deploy_validate_rejects_host_and_hosts_set_together() {
    // With both set the rollout order is ambiguous. `AutumnConfig::validate` does
    // not call `DeployConfig::validate`; the CLI's `ResolvedFleet::resolve`
    // enforces this, and `DeployConfig::validate` mirrors its rules.
    let cfg = DeployConfig {
        host: Some("203.0.113.10".to_owned()),
        hosts: vec!["web-1.example.com".to_owned()],
        ..DeployConfig::default()
    };
    let err = cfg
        .validate()
        .expect_err("host + hosts together must be rejected");
    assert!(
        err.contains("[deploy] host") && err.contains("[deploy] hosts"),
        "the mutual-exclusion error must name BOTH keys so the operator knows \
             which one to delete, got: {err}"
    );
}

#[test]
fn deploy_validate_rejects_blank_and_duplicate_hosts_entries() {
    // A blank entry would resolve to a hostless SSH target mid-rollout. A
    // duplicate would deploy one machine twice: the second pass sees its own new
    // release as live and corrupts the blue/green previous-release chain.
    let blank = DeployConfig {
        hosts: vec!["web-1.example.com".to_owned(), "   ".to_owned()],
        ..DeployConfig::default()
    };
    let blank_err = blank
        .validate()
        .expect_err("a blank hosts entry must be rejected");
    assert!(
        blank_err.contains("hosts") && blank_err.contains('1'),
        "the blank-entry error must name `hosts` and the 0-based index, got: {blank_err}"
    );

    let duplicate = DeployConfig {
        hosts: vec![
            "web-1.example.com".to_owned(),
            " web-1.example.com ".to_owned(),
        ],
        ..DeployConfig::default()
    };
    let duplicate_err = duplicate
        .validate()
        .expect_err("a duplicate hosts entry must be rejected");
    assert!(
        duplicate_err.contains("web-1.example.com"),
        "the duplicate error must name the repeated value, got: {duplicate_err}"
    );

    let ok = DeployConfig {
        hosts: vec![
            "web-1.example.com".to_owned(),
            "web-2.example.com".to_owned(),
        ],
        ..DeployConfig::default()
    };
    assert!(
        ok.validate().is_ok(),
        "a well-formed fleet list must validate, got: {:?}",
        ok.validate()
    );
}

#[test]
fn env_override_materializes_deploy_from_hosts_only() {
    // `KEYS` in `apply_deploy_env_overrides` is the presence probe that gates the
    // whole `[deploy]` table. Without `AUTUMN_DEPLOY__HOSTS` in it, an env-only
    // fleet config silently produces no deploy section.
    let env = MockEnv::new().with(
        "AUTUMN_DEPLOY__HOSTS",
        "web-1.example.com,web-2.example.com",
    );
    let mut config = AutumnConfig::default();
    assert!(config.deploy.is_none());
    config.apply_env_overrides_with_env(&env);
    let deploy = config
        .deploy
        .expect("AUTUMN_DEPLOY__HOSTS alone must materialize the [deploy] table");
    assert_eq!(
        deploy.hosts,
        vec![
            "web-1.example.com".to_owned(),
            "web-2.example.com".to_owned(),
        ],
        "the CSV env value must parse into the ordered fleet list, got: {:?}",
        deploy.hosts
    );
    assert_eq!(deploy.host, None, "got: {:?}", deploy.host);
    assert_eq!(deploy.user, "root");
    assert_eq!(deploy.ssh_port, 22);
}

#[test]
fn env_override_hosts_replaces_the_whole_toml_list() {
    let mut config: AutumnConfig = toml::from_str(
        r#"
            [deploy]
            hosts = ["toml-1", "toml-2", "toml-3"]
            "#,
    )
    .expect("[deploy] hosts list should parse");
    let env = MockEnv::new().with("AUTUMN_DEPLOY__HOSTS", "env-1, env-2");
    config.apply_env_overrides_with_env(&env);
    let deploy = config.deploy.expect("deploy configured");
    assert_eq!(
        deploy.hosts,
        vec!["env-1".to_owned(), "env-2".to_owned()],
        "env must REPLACE the TOML fleet list (and trim each entry), got: {:?}",
        deploy.hosts
    );
}

#[test]
fn an_empty_deploy_hosts_env_override_behaves_as_unset() {
    // `AUTUMN_DEPLOY__HOSTS=` is what an unfilled CI or compose template emits.
    // Splitting it into `[""]` would give a non-empty fleet list, which trips the
    // host/hosts mutual-exclusion error for a project that only set `host`.
    for blank in ["", "   ", ",", " , "] {
        let mut config: AutumnConfig = toml::from_str(
            r#"
                [deploy]
                host = "203.0.113.10"
                "#,
        )
        .expect("[deploy] host should parse");
        let env = MockEnv::new().with("AUTUMN_DEPLOY__HOSTS", blank);
        config.apply_env_overrides_with_env(&env);
        let deploy = config.deploy.expect("deploy configured");
        assert!(
            deploy.hosts.is_empty(),
            "AUTUMN_DEPLOY__HOSTS={blank:?} must behave as unset, got: {:?}",
            deploy.hosts
        );
        assert_eq!(deploy.host.as_deref(), Some("203.0.113.10"));
        assert!(
            deploy.validate().is_ok(),
            "a blank fleet override must not trip the mutual-exclusion refusal, got: {:?}",
            deploy.validate()
        );
    }
}

#[test]
fn a_trailing_comma_in_the_deploy_hosts_env_override_is_tolerated() {
    // Generated env lists often carry a trailing or doubled comma. Blank segments
    // are dropped rather than refused as blank fleet entries.
    for (value, expected) in [
        ("10.0.0.1,10.0.0.2,", vec!["10.0.0.1", "10.0.0.2"]),
        ("10.0.0.1,,10.0.0.2", vec!["10.0.0.1", "10.0.0.2"]),
        (" 10.0.0.1 , 10.0.0.2 , ", vec!["10.0.0.1", "10.0.0.2"]),
    ] {
        let mut config = AutumnConfig::default();
        let env = MockEnv::new().with("AUTUMN_DEPLOY__HOSTS", value);
        config.apply_env_overrides_with_env(&env);
        let deploy = config.deploy.expect("deploy configured");
        assert_eq!(
            deploy.hosts,
            expected
                .iter()
                .map(|h| (*h).to_owned())
                .collect::<Vec<String>>(),
            "AUTUMN_DEPLOY__HOSTS={value:?} must drop blank segments, got: {:?}",
            deploy.hosts
        );
        assert!(
            deploy.validate().is_ok(),
            "a tolerated trailing comma must not refuse the fleet, got: {:?}",
            deploy.validate()
        );
    }
}

#[test]
fn a_deploy_host_env_override_clears_the_toml_groups() {
    for (key, value) in [
        ("AUTUMN_DEPLOY__HOST", "staging-1"),
        ("AUTUMN_DEPLOY__HOSTS", "a,b"),
    ] {
        let mut cfg: AutumnConfig =
            toml::from_str("[[deploy.groups]]\nrole = \"web\"\nhosts = [\"10.0.0.1\"]\n")
                .expect("groups parse");
        cfg.apply_env_overrides_with_env(&MockEnv::new().with(key, value));
        let deploy = cfg.deploy.expect("deploy configured");
        assert!(deploy.groups.is_empty(), "{key} must clear the groups");
        assert!(deploy.validate().is_ok(), "{:?}", deploy.validate());
    }
    let mut kept: AutumnConfig =
        toml::from_str("[[deploy.groups]]\nrole = \"web\"\nhosts = [\"10.0.0.1\"]\n")
            .expect("groups parse");
    kept.apply_env_overrides_with_env(&MockEnv::new().with("AUTUMN_DEPLOY__HOST", " "));
    assert_eq!(
        kept.deploy.expect("deploy").groups.len(),
        1,
        "a blank value keeps them"
    );
}

#[test]
fn a_non_empty_deploy_host_env_override_clears_the_toml_alternate_spelling() {
    // `host` and `hosts` are mutually exclusive, and env wins over TOML, so a
    // non-empty env spelling clears the other spelling from TOML.
    let mut fleet_over_scalar: AutumnConfig = toml::from_str(
        r#"
            [deploy]
            host = "203.0.113.10"
            "#,
    )
    .expect("[deploy] host should parse");
    fleet_over_scalar
        .apply_env_overrides_with_env(&MockEnv::new().with("AUTUMN_DEPLOY__HOSTS", "web-1,web-2"));
    let deploy = fleet_over_scalar.deploy.expect("deploy configured");
    assert_eq!(
        deploy.hosts,
        vec!["web-1".to_owned(), "web-2".to_owned()],
        "the env fleet list must win, got: {:?}",
        deploy.hosts
    );
    assert_eq!(
        deploy.host, None,
        "a non-empty AUTUMN_DEPLOY__HOSTS must CLEAR the TOML `host`, got: {:?}",
        deploy.host
    );
    assert!(
        deploy.validate().is_ok(),
        "env-over-TOML retarget must not trip mutual exclusion, got: {:?}",
        deploy.validate()
    );

    let mut scalar_over_fleet: AutumnConfig = toml::from_str(
        r#"
            [deploy]
            hosts = ["toml-1", "toml-2"]
            "#,
    )
    .expect("[deploy] hosts should parse");
    scalar_over_fleet
        .apply_env_overrides_with_env(&MockEnv::new().with("AUTUMN_DEPLOY__HOST", "single-1"));
    let deploy = scalar_over_fleet.deploy.expect("deploy configured");
    assert_eq!(deploy.host.as_deref(), Some("single-1"));
    assert!(
        deploy.hosts.is_empty(),
        "a non-empty AUTUMN_DEPLOY__HOST must CLEAR the TOML `hosts`, got: {:?}",
        deploy.hosts
    );
    assert!(
        deploy.validate().is_ok(),
        "env-over-TOML narrowing must not trip mutual exclusion, got: {:?}",
        deploy.validate()
    );
}

#[test]
fn two_conflicting_non_empty_deploy_host_env_overrides_are_still_refused() {
    // Env-over-TOML precedence does not pick a winner between two env vars. Both
    // spellings set in the environment is an operator error, so both survive and
    // validation refuses them.
    for toml_src in [
        "[deploy]\n",
        "[deploy]\nhost = \"toml-host\"\n",
        "[deploy]\nhosts = [\"toml-1\"]\n",
    ] {
        let mut config: AutumnConfig =
            toml::from_str(toml_src).expect("[deploy] table should parse");
        config.apply_env_overrides_with_env(
            &MockEnv::new()
                .with("AUTUMN_DEPLOY__HOST", "env-single")
                .with("AUTUMN_DEPLOY__HOSTS", "env-1,env-2"),
        );
        let deploy = config.deploy.expect("deploy configured");
        assert_eq!(
            deploy.host.as_deref(),
            Some("env-single"),
            "both env spellings must survive so the conflict is visible ({toml_src:?})"
        );
        assert_eq!(
            deploy.hosts,
            vec!["env-1".to_owned(), "env-2".to_owned()],
            "both env spellings must survive so the conflict is visible ({toml_src:?})"
        );
        assert!(
            deploy.validate().is_err(),
            "two conflicting NON-EMPTY env spellings must still be refused ({toml_src:?})",
        );
    }
}

#[test]
fn an_empty_deploy_host_env_override_never_clears_the_toml_alternate_spelling() {
    // An empty env value means unset, so it says nothing about the alternate
    // spelling and the TOML value stands.
    for blank in ["", "   ", ",", " , "] {
        let mut config: AutumnConfig = toml::from_str(
            r#"
                [deploy]
                host = "203.0.113.10"
                "#,
        )
        .expect("[deploy] host should parse");
        config.apply_env_overrides_with_env(&MockEnv::new().with("AUTUMN_DEPLOY__HOSTS", blank));
        let deploy = config.deploy.expect("deploy configured");
        assert_eq!(
            deploy.host.as_deref(),
            Some("203.0.113.10"),
            "AUTUMN_DEPLOY__HOSTS={blank:?} must not clear the TOML `host`"
        );
        assert!(deploy.hosts.is_empty());
    }

    for blank in ["", "   "] {
        let mut config: AutumnConfig = toml::from_str(
            r#"
                [deploy]
                hosts = ["toml-1", "toml-2"]
                "#,
        )
        .expect("[deploy] hosts should parse");
        config.apply_env_overrides_with_env(&MockEnv::new().with("AUTUMN_DEPLOY__HOST", blank));
        let deploy = config.deploy.expect("deploy configured");
        assert_eq!(
            deploy.hosts,
            vec!["toml-1".to_owned(), "toml-2".to_owned()],
            "AUTUMN_DEPLOY__HOST={blank:?} must not clear the TOML `hosts`"
        );
    }
    // A truly empty `AUTUMN_DEPLOY__HOST=` still clears the scalar itself.
    let mut config = AutumnConfig {
        deploy: Some(DeployConfig {
            host: Some("toml-host".to_owned()),
            ..DeployConfig::default()
        }),
        ..AutumnConfig::default()
    };
    config.apply_env_overrides_with_env(&MockEnv::new().with("AUTUMN_DEPLOY__HOST", ""));
    assert_eq!(config.deploy.expect("deploy configured").host, None);
}

// ── server.tls.client_auth (#1640) ────────────────────────────

#[test]
fn client_auth_absent_is_none_and_off() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [server.tls]
            cert_path = "cert.pem"
            key_path = "key.pem"
            "#,
    )
    .expect("server-only TLS should parse");
    let tls = config.server.tls.expect("tls configured");
    assert!(tls.client_auth.is_none());
    assert!(!tls.client_auth_active());
    assert!(tls.validate().is_ok());
}

#[test]
fn client_auth_parses_modes_and_paths() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [server.tls]
            cert_path = "cert.pem"
            key_path = "key.pem"

            [server.tls.client_auth]
            mode = "required"
            ca_bundle_path = "/etc/autumn/tls/client-ca.pem"
            crl_path = "/etc/autumn/tls/client-ca.crl.pem"
            required_paths = ["/internal/"]
            "#,
    )
    .expect("[server.tls.client_auth] should parse");
    let tls = config.server.tls.expect("tls configured");
    let ca = tls.client_auth.as_ref().expect("client_auth configured");
    assert_eq!(ca.mode, ClientAuthMode::Required);
    assert_eq!(
        ca.ca_bundle_path,
        Some(PathBuf::from("/etc/autumn/tls/client-ca.pem"))
    );
    assert_eq!(
        ca.crl_path,
        Some(PathBuf::from("/etc/autumn/tls/client-ca.crl.pem"))
    );
    assert_eq!(ca.required_paths, vec!["/internal/".to_owned()]);
    assert_eq!(ca.reload_interval_secs, 60);
    assert!(tls.client_auth_active());
    assert!(tls.validate().is_ok());
}

#[test]
fn client_auth_mode_defaults_to_off() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [server.tls]
            cert_path = "cert.pem"
            key_path = "key.pem"

            [server.tls.client_auth]
            "#,
    )
    .expect("an empty [server.tls.client_auth] should parse");
    let tls = config.server.tls.expect("tls configured");
    let ca = tls.client_auth.as_ref().expect("client_auth present");
    assert_eq!(ca.mode, ClientAuthMode::Off);
    // Present but off is still no handshake change.
    assert!(!tls.client_auth_active());
    assert!(tls.validate().is_ok());
}

#[test]
fn client_auth_requires_a_ca_bundle_when_enabled() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [server.tls]
            cert_path = "cert.pem"
            key_path = "key.pem"

            [server.tls.client_auth]
            mode = "optional"
            "#,
    )
    .expect("parse");
    let err = config
        .server
        .tls
        .expect("tls configured")
        .validate()
        .expect_err("client auth without a trust store is invalid");
    assert!(err.contains("ca_bundle_path"), "unhelpful message: {err}");
}

#[test]
fn client_auth_rejects_blank_paths() {
    let ca = ClientAuthConfig {
        mode: ClientAuthMode::Required,
        ca_bundle_path: Some(PathBuf::new()),
        ..ClientAuthConfig::default()
    };
    let err = ca
        .validate()
        .expect_err("a blank ca_bundle_path is invalid");
    assert!(err.contains("ca_bundle_path"), "unhelpful message: {err}");

    let ca = ClientAuthConfig {
        mode: ClientAuthMode::Required,
        ca_bundle_path: Some(PathBuf::from("ca.pem")),
        crl_path: Some(PathBuf::new()),
        ..ClientAuthConfig::default()
    };
    let err = ca.validate().expect_err("a blank crl_path is invalid");
    assert!(err.contains("crl_path"), "unhelpful message: {err}");
}

#[test]
fn client_auth_rejects_required_paths_when_mode_is_off() {
    // A listener that never requests a certificate would reject every request
    // to a route that requires one.
    let ca = ClientAuthConfig {
        required_paths: vec!["/internal/".to_owned()],
        ..ClientAuthConfig::default()
    };
    let err = ca
        .validate()
        .expect_err("required_paths with mode = off is invalid");
    assert!(err.contains("required_paths"), "unhelpful message: {err}");
}

#[test]
fn client_auth_rejects_relative_required_paths() {
    let ca = ClientAuthConfig {
        mode: ClientAuthMode::Optional,
        ca_bundle_path: Some(PathBuf::from("ca.pem")),
        required_paths: vec!["internal/".to_owned()],
        ..ClientAuthConfig::default()
    };
    let err = ca.validate().expect_err("a required_path must be rooted");
    assert!(err.contains("required_paths"), "unhelpful message: {err}");
}

#[test]
fn client_auth_rejects_noncanonical_required_paths() {
    // Requests are normalized before matching but the configured prefix is not,
    // so `/internal//` would protect less than it appears to.
    for bad in [
        "/internal//",
        "//internal",
        "/internal/./keys",
        "/internal/../admin",
    ] {
        let ca = ClientAuthConfig {
            mode: ClientAuthMode::Required,
            ca_bundle_path: Some(PathBuf::from("ca.pem")),
            required_paths: vec![bad.to_owned()],
            ..ClientAuthConfig::default()
        };
        let Err(err) = ca.validate() else {
            panic!("`{bad}` should be rejected");
        };
        assert!(err.contains("required_paths"), "unhelpful message: {err}");
    }

    for good in ["/internal", "/internal/", "/internal/keys", "/"] {
        let ca = ClientAuthConfig {
            mode: ClientAuthMode::Required,
            ca_bundle_path: Some(PathBuf::from("ca.pem")),
            required_paths: vec![good.to_owned()],
            ..ClientAuthConfig::default()
        };
        assert!(ca.validate().is_ok(), "`{good}` should be accepted");
    }
}

#[test]
fn client_auth_rejects_required_paths_the_matcher_cannot_match() {
    // A prefix that `clean_path` rewrites, or that holds a route template,
    // can never match a request path (#2706).
    for bad in [
        "/users/{id}",
        "/files/{*rest}",
        "/internal%2F",
        "/a/%2e%2e/b",
    ] {
        let ca = ClientAuthConfig {
            mode: ClientAuthMode::Required,
            ca_bundle_path: Some(PathBuf::from("ca.pem")),
            required_paths: vec![bad.to_owned()],
            ..ClientAuthConfig::default()
        };
        let Err(err) = ca.validate() else {
            panic!("`{bad}` should be rejected");
        };
        assert!(err.contains(bad), "message must name the entry: {err}");
    }
}

#[test]
fn client_auth_mode_requires_a_certificate_only_when_required() {
    assert!(!ClientAuthMode::Off.requests_certificate());
    assert!(ClientAuthMode::Optional.requests_certificate());
    assert!(ClientAuthMode::Required.requests_certificate());
    assert!(!ClientAuthMode::Optional.mandates_certificate());
    assert!(ClientAuthMode::Required.mandates_certificate());
}

// ── server.tls.acme (#1608) ───────────────────────────────────

fn tls_static(cert: Option<&str>, key: Option<&str>) -> TlsConfig {
    TlsConfig {
        cert_path: cert.map(PathBuf::from),
        key_path: key.map(PathBuf::from),
        reload_interval_secs: default_tls_reload_interval_secs(),
        handshake_timeout_secs: default_tls_handshake_timeout_secs(),
        acme: None,
        client_auth: None,
        key_exchange: KeyExchange::Hybrid,
    }
}

fn acme_cfg(domains: &[&str], email: &str) -> AcmeConfig {
    AcmeConfig {
        domains: domains.iter().map(|d| (*d).to_owned()).collect(),
        contact_email: email.to_owned(),
        directory: AcmeDirectory::Staging,
        cache_dir: default_acme_cache_dir(),
        http_challenge_port: default_acme_http_challenge_port(),
        renew_before_days: default_acme_renew_before_days(),
        ca_root_path: None,
        dns: None,
        custom_domains: None,
    }
}

#[test]
fn acme_parses_from_toml_with_defaults() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [server.tls.acme]
            domains = ["app.example.com"]
            contact_email = "ops@example.com"
            "#,
    )
    .expect("config with [server.tls.acme] should parse");
    let tls = config.server.tls.expect("tls configured");
    let acme = tls.acme.as_ref().expect("acme configured");
    assert_eq!(acme.domains, vec!["app.example.com".to_owned()]);
    assert_eq!(acme.contact_email, "ops@example.com");
    // Staging is the default so experiments do not hit production rate limits.
    assert_eq!(acme.directory, AcmeDirectory::Staging);
    assert_eq!(acme.cache_dir, PathBuf::from("config/acme"));
    assert_eq!(acme.http_challenge_port, 80);
    assert_eq!(acme.renew_before_days, 30);
    assert!(tls.validate().is_ok());
}

#[test]
fn acme_ca_root_path_defaults_to_unset_and_round_trips() {
    // Let's Encrypt's endpoints are publicly trusted, so no extra root is needed.
    let acme = acme_cfg(&["app.example.com"], "ops@example.com");
    assert_eq!(acme.ca_root_path, None);
    assert!(acme.validate().is_ok());

    let config: AutumnConfig = toml::from_str(
        r#"
            [server.tls.acme]
            domains = ["app.example.com"]
            contact_email = "ops@example.com"
            directory = { custom = { url = "https://pebble.test/dir" } }
            ca_root_path = "config/pebble-root.pem"
            "#,
    )
    .expect("ca_root_path should parse");
    let acme = config.server.tls.unwrap().acme.unwrap();
    assert_eq!(
        acme.ca_root_path,
        Some(PathBuf::from("config/pebble-root.pem"))
    );
    assert!(acme.validate().is_ok());
}

#[test]
fn acme_rejects_a_blank_ca_root_path() {
    // An empty path would otherwise fail every order at the TLS handshake, with a
    // far less actionable message.
    let mut acme = acme_cfg(&["app.example.com"], "ops@example.com");
    acme.ca_root_path = Some(PathBuf::new());
    let err = acme
        .validate()
        .expect_err("a blank ca_root_path is invalid");
    assert!(err.contains("ca_root_path"), "unhelpful message: {err}");
}

#[test]
fn acme_directory_custom_parses() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [server.tls.acme]
            domains = ["a.example.com"]
            contact_email = "ops@example.com"
            directory = { custom = { url = "https://pebble.test/dir" } }
            "#,
    )
    .expect("custom directory should parse");
    let acme = config.server.tls.unwrap().acme.unwrap();
    assert_eq!(
        acme.directory,
        AcmeDirectory::Custom {
            url: "https://pebble.test/dir".to_owned()
        }
    );
}

#[test]
fn validate_static_only_ok() {
    assert!(tls_static(Some("c.pem"), Some("k.pem")).validate().is_ok());
}

#[test]
fn validate_acme_only_ok() {
    let mut cfg = tls_static(None, None);
    cfg.acme = Some(acme_cfg(&["app.example.com"], "ops@example.com"));
    assert!(cfg.validate().is_ok());
}

#[test]
fn validate_both_static_and_acme_rejected() {
    let mut cfg = tls_static(Some("c.pem"), Some("k.pem"));
    cfg.acme = Some(acme_cfg(&["app.example.com"], "ops@example.com"));
    let err = cfg.validate().unwrap_err();
    assert!(err.contains("choose exactly one"), "got: {err}");
}

#[test]
fn validate_neither_static_nor_acme_rejected() {
    let err = tls_static(None, None).validate().unwrap_err();
    assert!(err.contains("exactly one of"), "got: {err}");
}

#[test]
fn validate_cert_without_key_rejected() {
    let err = tls_static(Some("c.pem"), None).validate().unwrap_err();
    assert!(err.contains("set together"), "got: {err}");
}

#[test]
fn validate_acme_empty_domains_rejected() {
    let mut cfg = tls_static(None, None);
    cfg.acme = Some(acme_cfg(&[], "ops@example.com"));
    let err = cfg.validate().unwrap_err();
    assert!(err.contains("at least one domain"), "got: {err}");
}

#[test]
fn validate_acme_empty_email_rejected() {
    let mut cfg = tls_static(None, None);
    cfg.acme = Some(acme_cfg(&["app.example.com"], "  "));
    let err = cfg.validate().unwrap_err();
    assert!(err.contains("contact_email"), "got: {err}");
}

#[test]
fn validate_acme_wildcard_domain_without_dns_provider_rejected() {
    let mut cfg = tls_static(None, None);
    cfg.acme = Some(acme_cfg(&["*.example.com"], "ops@example.com"));
    let err = cfg.validate().unwrap_err();
    assert!(err.contains("[server.tls.acme.dns]"), "got: {err}");
    assert!(err.contains("wildcard"), "got: {err}");
}

// A blank entry passes `domains.is_empty()` but would order a cert for an empty
// DNS identifier.
#[test]
fn validate_acme_blank_domain_entry_rejected() {
    let mut cfg = tls_static(None, None);
    cfg.acme = Some(acme_cfg(&[""], "ops@example.com"));
    let err = cfg.validate().unwrap_err();
    assert!(err.contains("blank entries"), "got: {err}");

    let mut cfg = tls_static(None, None);
    cfg.acme = Some(acme_cfg(&["   "], "ops@example.com"));
    let err = cfg.validate().unwrap_err();
    assert!(err.contains("blank entries"), "got: {err}");
}

// `autumn doctor` fails a malformed `http_challenge_port` / `renew_before_days`
// because typed deserialization rejects the same spellings at boot. If a lenient
// `deserialize_with` ever accepted `"30"`, doctor would fail a file that boots.
#[test]
fn acme_numeric_fields_reject_non_integer_toml_values() {
    for key in ["http_challenge_port", "renew_before_days"] {
        for bad in ["\"30\"", "30.5", "true", "-1", "4294967296"] {
            let src = format!(
                "[server.tls.acme]\ndomains = [\"app.example.com\"]\n\
                     contact_email = \"ops@example.com\"\n{key} = {bad}\n"
            );
            assert!(
                toml::from_str::<AutumnConfig>(&src).is_err(),
                "{key} = {bad} must fail to deserialize"
            );
        }
        let src = format!(
            "[server.tls.acme]\ndomains = [\"app.example.com\"]\n\
                 contact_email = \"ops@example.com\"\n{key} = 45\n"
        );
        assert!(
            toml::from_str::<AutumnConfig>(&src).is_ok(),
            "{key} = 45 must deserialize"
        );
    }
}

// The untrimmed domain is what is stored, so a padded entry would reach the CSR
// and the ACME `Identifier::Dns` order, which the CA rejects or mis-issues (#1874).
#[test]
fn validate_acme_whitespace_padded_domain_rejected() {
    for padded in [
        " app.example.com",
        "app.example.com ",
        "\tapp.example.com\n",
    ] {
        let mut cfg = tls_static(None, None);
        cfg.acme = Some(acme_cfg(&[padded], "ops@example.com"));
        let err = cfg
            .validate()
            .expect_err("a whitespace-padded domain must be rejected");
        assert!(
            err.contains("whitespace"),
            "message must name the problem: {err}"
        );
        assert!(
            err.contains(&format!("`{padded}`")),
            "message must echo the RAW padded entry, not only the trimmed \
                 spelling it suggests: {err}"
        );
        assert!(
            err.contains("`app.example.com`"),
            "message must name the trimmed spelling to use: {err}"
        );
    }

    let mut cfg = tls_static(None, None);
    cfg.acme = Some(acme_cfg(
        &["app.example.com", " www.example.com "],
        "ops@example.com",
    ));
    let err = cfg.validate().unwrap_err();
    assert!(
        err.contains("index 1"),
        "message must name the index: {err}"
    );

    let mut cfg = tls_static(None, None);
    cfg.acme = Some(acme_cfg(&["app.example.com"], "ops@example.com"));
    assert!(cfg.validate().is_ok(), "got: {:?}", cfg.validate());
}

// A whitespace-only entry is still reported as blank, and a padded wildcard as a
// wildcard, the deeper problem.
#[test]
fn validate_acme_padded_domain_rule_does_not_shadow_blank_or_wildcard() {
    let mut cfg = tls_static(None, None);
    cfg.acme = Some(acme_cfg(&["   "], "ops@example.com"));
    let err = cfg.validate().unwrap_err();
    assert!(err.contains("blank entries"), "got: {err}");

    let mut cfg = tls_static(None, None);
    cfg.acme = Some(acme_cfg(&[" *.example.com "], "ops@example.com"));
    let err = cfg.validate().unwrap_err();
    assert!(err.contains("wildcard"), "got: {err}");
    assert!(err.contains("[server.tls.acme.dns]"), "got: {err}");
}

// Port 0 binds an ephemeral port the HTTP-01 validator (always port 80) can never
// reach, so every issuance would fail while the process stays up.
#[test]
fn validate_acme_zero_http_challenge_port_rejected() {
    let mut cfg = tls_static(None, None);
    let mut acme = acme_cfg(&["app.example.com"], "ops@example.com");
    acme.http_challenge_port = 0;
    cfg.acme = Some(acme);
    let err = cfg.validate().unwrap_err();
    assert!(err.contains("http_challenge_port"), "got: {err}");
}

// A `renew_before_days` at or above the cert lifetime (~90 days for a public CA)
// keeps `needs_renewal` true after every renewal, so the hourly loop re-orders
// until the CA rate-limits the account.
#[test]
fn validate_acme_renew_before_days_at_or_above_cert_lifetime_rejected() {
    let mut cfg = tls_static(None, None);
    let mut acme = acme_cfg(&["app.example.com"], "ops@example.com");
    acme.renew_before_days = 100;
    cfg.acme = Some(acme);
    let err = cfg.validate().unwrap_err();
    assert!(err.contains("renew_before_days"), "got: {err}");
    assert!(err.contains("rate limits"), "got: {err}");

    // At exactly 90 the fresh cert is due for renewal the moment it is issued.
    let mut cfg = tls_static(None, None);
    let mut acme = acme_cfg(&["app.example.com"], "ops@example.com");
    acme.renew_before_days = 90;
    cfg.acme = Some(acme);
    assert!(
        cfg.validate().is_err(),
        "renew_before_days == 90 must be rejected"
    );

    let mut cfg = tls_static(None, None);
    let mut acme = acme_cfg(&["app.example.com"], "ops@example.com");
    acme.renew_before_days = 30;
    cfg.acme = Some(acme);
    assert!(cfg.validate().is_ok(), "got: {:?}", cfg.validate());

    let mut cfg = tls_static(None, None);
    let mut acme = acme_cfg(&["app.example.com"], "ops@example.com");
    acme.renew_before_days = 89;
    cfg.acme = Some(acme);
    assert!(cfg.validate().is_ok(), "got: {:?}", cfg.validate());
}

// ── DNS-01 / wildcard config surface (issue #1620) ───────────────────────

fn acme_dns_cfg(provider: AcmeDnsProvider) -> AcmeDnsConfig {
    AcmeDnsConfig {
        provider,
        credential: default_acme_dns_credential(),
        propagation_timeout_secs: default_acme_dns_propagation_timeout_secs(),
        poll_interval_secs: default_acme_dns_poll_interval_secs(),
        resolvers: default_acme_dns_resolvers(),
        command: Vec::new(),
    }
}

#[test]
fn acme_dns_section_parses_with_defaults() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [server.tls.acme]
            domains = ["myapp.com", "*.myapp.com"]
            contact_email = "ops@myapp.com"

            [server.tls.acme.dns]
            provider = "cloudflare"
            "#,
    )
    .expect("[server.tls.acme.dns] should parse");
    let tls = config.server.tls.expect("tls configured");
    let acme = tls.acme.as_ref().expect("acme configured");
    let dns = acme.dns.as_ref().expect("dns configured");
    assert_eq!(dns.provider, AcmeDnsProvider::Cloudflare);
    // The credential is a NAME in the encrypted credentials store, never a token.
    assert_eq!(dns.credential, "acme_dns");
    assert_eq!(dns.propagation_timeout_secs, 300);
    assert_eq!(dns.poll_interval_secs, 5);
    assert!(!dns.resolvers.is_empty());
    assert!(tls.validate().is_ok(), "got: {:?}", tls.validate());
}

#[test]
fn acme_dns_provider_names_round_trip() {
    for (spelling, expected) in [
        ("cloudflare", AcmeDnsProvider::Cloudflare),
        ("route53", AcmeDnsProvider::Route53),
        ("exec", AcmeDnsProvider::Exec),
    ] {
        let extra = if expected == AcmeDnsProvider::Exec {
            "\ncommand = [\"/usr/local/bin/dns-hook\"]"
        } else {
            ""
        };
        let src = format!(
            "[server.tls.acme]\ndomains = [\"*.myapp.com\"]\n\
                 contact_email = \"ops@myapp.com\"\n\
                 [server.tls.acme.dns]\nprovider = \"{spelling}\"{extra}\n"
        );
        let config: AutumnConfig =
            toml::from_str(&src).unwrap_or_else(|e| panic!("{spelling} should parse: {e}"));
        let acme = config.server.tls.unwrap().acme.unwrap();
        assert_eq!(acme.dns.as_ref().unwrap().provider, expected);
        assert!(acme.validate().is_ok(), "{spelling}: {:?}", acme.validate());
    }
}

// DNS provider tokens never live in plaintext `autumn.toml`. The section has no
// field for one, and `deny_unknown_fields` makes an attempt a load-time error
// rather than a silently ignored key.
#[test]
fn acme_dns_section_rejects_an_inline_secret() {
    for secret_key in [
        "api_token",
        "token",
        "secret_access_key",
        "access_key_id",
        "api_key",
    ] {
        let src = format!(
            "[server.tls.acme]\ndomains = [\"*.myapp.com\"]\n\
                 contact_email = \"ops@myapp.com\"\n\
                 [server.tls.acme.dns]\nprovider = \"cloudflare\"\n{secret_key} = \"s3cret\"\n"
        );
        let err = toml::from_str::<AutumnConfig>(&src)
            .err()
            .unwrap_or_else(|| panic!("{secret_key} in autumn.toml must be rejected"));
        let msg = err.to_string();
        assert!(
            msg.contains(secret_key),
            "the rejection must name the offending key: {msg}"
        );
    }
}

// Only DNS-01 can validate a wildcard identifier.
#[test]
fn validate_acme_wildcard_requires_a_dns_provider() {
    let mut cfg = tls_static(None, None);
    cfg.acme = Some(acme_cfg(&["*.myapp.com"], "ops@myapp.com"));
    let err = cfg
        .validate()
        .expect_err("a wildcard without [server.tls.acme.dns] must be rejected");
    assert!(err.contains("wildcard"), "got: {err}");
    assert!(
        err.contains("[server.tls.acme.dns]"),
        "the message must name the section that fixes it: {err}"
    );
    assert!(err.contains("DNS-01"), "got: {err}");

    let mut cfg = tls_static(None, None);
    let mut acme = acme_cfg(&["myapp.com", "*.myapp.com"], "ops@myapp.com");
    acme.dns = Some(acme_dns_cfg(AcmeDnsProvider::Cloudflare));
    cfg.acme = Some(acme);
    assert!(cfg.validate().is_ok(), "got: {:?}", cfg.validate());
}

// A malformed wildcard never reaches the CA as an opaque rejection.
#[test]
fn validate_acme_rejects_malformed_wildcards() {
    for bad in ["*", "*.", "*myapp.com", "app.*.myapp.com", "*.*.myapp.com"] {
        let mut cfg = tls_static(None, None);
        let mut acme = acme_cfg(&[bad], "ops@myapp.com");
        acme.dns = Some(acme_dns_cfg(AcmeDnsProvider::Cloudflare));
        cfg.acme = Some(acme);
        let err = cfg.validate().expect_err(&format!(
            "`{bad}` is not a usable wildcard and must be rejected"
        ));
        assert!(
            err.contains(bad),
            "the message must echo the offending entry `{bad}`: {err}"
        );
    }

    let mut cfg = tls_static(None, None);
    let mut acme = acme_cfg(&["*.myapp.com"], "ops@myapp.com");
    acme.dns = Some(acme_dns_cfg(AcmeDnsProvider::Cloudflare));
    cfg.acme = Some(acme);
    assert!(cfg.validate().is_ok(), "got: {:?}", cfg.validate());
}

#[test]
fn validate_acme_dns_exec_requires_a_command() {
    let mut cfg = tls_static(None, None);
    let mut acme = acme_cfg(&["*.myapp.com"], "ops@myapp.com");
    acme.dns = Some(acme_dns_cfg(AcmeDnsProvider::Exec));
    cfg.acme = Some(acme);
    let err = cfg
        .validate()
        .expect_err("provider = \"exec\" with no command must be rejected");
    assert!(err.contains("command"), "got: {err}");

    // A command on a non-exec provider would be silently ignored.
    let mut cfg = tls_static(None, None);
    let mut acme = acme_cfg(&["*.myapp.com"], "ops@myapp.com");
    let mut dns = acme_dns_cfg(AcmeDnsProvider::Cloudflare);
    dns.command = vec!["/usr/local/bin/dns-hook".to_owned()];
    acme.dns = Some(dns);
    cfg.acme = Some(acme);
    let err = cfg
        .validate()
        .expect_err("command on cloudflare is invalid");
    assert!(err.contains("command"), "got: {err}");
}

#[test]
fn validate_acme_dns_rejects_unusable_propagation_bounds() {
    // A zero timeout would fail every order before a record could ever appear.
    let mut acme = acme_cfg(&["*.myapp.com"], "ops@myapp.com");
    let mut dns = acme_dns_cfg(AcmeDnsProvider::Cloudflare);
    dns.propagation_timeout_secs = 0;
    acme.dns = Some(dns);
    let err = acme.validate().expect_err("zero timeout is invalid");
    assert!(err.contains("propagation_timeout_secs"), "got: {err}");

    // A zero poll interval would busy-loop the resolver.
    let mut acme = acme_cfg(&["*.myapp.com"], "ops@myapp.com");
    let mut dns = acme_dns_cfg(AcmeDnsProvider::Cloudflare);
    dns.poll_interval_secs = 0;
    acme.dns = Some(dns);
    let err = acme.validate().expect_err("zero poll interval is invalid");
    assert!(err.contains("poll_interval_secs"), "got: {err}");

    // A poll interval longer than the whole budget means exactly one probe.
    let mut acme = acme_cfg(&["*.myapp.com"], "ops@myapp.com");
    let mut dns = acme_dns_cfg(AcmeDnsProvider::Cloudflare);
    dns.poll_interval_secs = 600;
    dns.propagation_timeout_secs = 60;
    acme.dns = Some(dns);
    let err = acme.validate().expect_err("interval > timeout is invalid");
    assert!(err.contains("poll_interval_secs"), "got: {err}");
}

// An unbounded budget overflows `Instant::now() + Duration::from_secs(..)` and
// panics inside the renewal task, which then dies silently and the placeholder
// cert is served forever.
#[test]
fn validate_acme_dns_rejects_an_unbounded_propagation_timeout() {
    let mut acme = acme_cfg(&["*.myapp.com"], "ops@myapp.com");
    let mut dns = acme_dns_cfg(AcmeDnsProvider::Cloudflare);
    dns.propagation_timeout_secs = u64::MAX;
    acme.dns = Some(dns);
    let err = acme
        .validate()
        .expect_err("an unbounded propagation budget is invalid");
    assert!(err.contains("propagation_timeout_secs"), "got: {err}");

    let mut acme = acme_cfg(&["*.myapp.com"], "ops@myapp.com");
    let mut dns = acme_dns_cfg(AcmeDnsProvider::Cloudflare);
    dns.propagation_timeout_secs = MAX_ACME_DNS_PROPAGATION_TIMEOUT_SECS;
    acme.dns = Some(dns);
    assert!(acme.validate().is_ok(), "got: {:?}", acme.validate());
}

// `command[0]` is handed to the OS verbatim, so a blank or padded program
// would fail at order time with an opaque ENOENT rather than at boot.
#[test]
fn validate_acme_dns_rejects_an_unusable_exec_program() {
    for bad in [
        vec![String::new()],
        vec!["   ".to_owned(), "arg".to_owned()],
    ] {
        let mut acme = acme_cfg(&["*.myapp.com"], "ops@myapp.com");
        let mut dns = acme_dns_cfg(AcmeDnsProvider::Exec);
        dns.command = bad.clone();
        acme.dns = Some(dns);
        let err = acme
            .validate()
            .expect_err(&format!("`{bad:?}` is not a usable exec command"));
        assert!(err.contains("command"), "got: {err}");
    }

    let mut acme = acme_cfg(&["*.myapp.com"], "ops@myapp.com");
    let mut dns = acme_dns_cfg(AcmeDnsProvider::Exec);
    dns.command = vec![" /usr/local/bin/hook ".to_owned()];
    acme.dns = Some(dns);
    let err = acme.validate().expect_err("a padded program is invalid");
    assert!(err.contains("whitespace"), "got: {err}");
}

#[test]
fn validate_acme_dns_rejects_a_blank_or_unparseable_resolver() {
    let mut acme = acme_cfg(&["*.myapp.com"], "ops@myapp.com");
    let mut dns = acme_dns_cfg(AcmeDnsProvider::Cloudflare);
    dns.resolvers = Vec::new();
    acme.dns = Some(dns);
    let err = acme.validate().expect_err("no resolvers is invalid");
    assert!(err.contains("resolvers"), "got: {err}");

    let mut acme = acme_cfg(&["*.myapp.com"], "ops@myapp.com");
    let mut dns = acme_dns_cfg(AcmeDnsProvider::Cloudflare);
    dns.resolvers = vec!["not a resolver".to_owned()];
    acme.dns = Some(dns);
    let err = acme.validate().expect_err("garbage resolver is invalid");
    assert!(err.contains("resolvers"), "got: {err}");
}

#[test]
fn acme_dns_resolver_addresses_accept_bare_ips_and_explicit_ports() {
    let mut dns = acme_dns_cfg(AcmeDnsProvider::Cloudflare);
    dns.resolvers = vec!["1.1.1.1".to_owned(), "9.9.9.9:5353".to_owned()];
    let addrs = dns.resolver_addrs().expect("resolvers parse");
    assert_eq!(addrs[0].port(), 53, "a bare IP defaults to port 53");
    assert_eq!(addrs[1].port(), 5353);
}

#[test]
fn validate_acme_dns_rejects_a_blank_credential_reference() {
    for blank in ["", "   "] {
        let mut acme = acme_cfg(&["*.myapp.com"], "ops@myapp.com");
        let mut dns = acme_dns_cfg(AcmeDnsProvider::Cloudflare);
        dns.credential = blank.to_owned();
        acme.dns = Some(dns);
        let err = acme.validate().expect_err("a blank credential is invalid");
        assert!(err.contains("credential"), "got: {err}");
    }
}

// `autumn doctor` uses this to report a `tenancy.base_domain` the cert does not cover.
#[test]
fn san_covers_host_matches_rfc6125_wildcard_rules() {
    assert!(san_covers_host("myapp.com", "myapp.com"));
    assert!(
        san_covers_host("MyApp.COM", "myapp.com"),
        "case-insensitive"
    );
    assert!(!san_covers_host("myapp.com", "tenant1.myapp.com"));

    // A wildcard covers exactly one label.
    assert!(san_covers_host("*.myapp.com", "tenant1.myapp.com"));
    assert!(
        !san_covers_host("*.myapp.com", "a.b.myapp.com"),
        "a wildcard must not span a dot"
    );
    assert!(
        !san_covers_host("*.myapp.com", "myapp.com"),
        "a wildcard does not cover the apex"
    );
    assert!(!san_covers_host("*.myapp.com", "myapp.com.evil.com"));
    assert!(!san_covers_host("*.myapp.com", ""));

    // A trailing dot on the queried host is the same name.
    assert!(san_covers_host("*.myapp.com", "tenant1.myapp.com."));
}

#[test]
fn acme_config_covers_host_uses_every_san() {
    let acme = acme_cfg(&["myapp.com", "*.myapp.com"], "ops@myapp.com");
    assert!(acme.covers_host("myapp.com"));
    assert!(acme.covers_host("tenant42.myapp.com"));
    assert!(!acme.covers_host("other.example.com"));
    assert!(!acme.covers_host("deep.tenant42.myapp.com"));
}

#[test]
fn validate_acme_valid_domains_and_port_ok() {
    let mut cfg = tls_static(None, None);
    cfg.acme = Some(acme_cfg(
        &["app.example.com", "www.example.com"],
        "ops@example.com",
    ));
    assert!(cfg.validate().is_ok(), "got: {:?}", cfg.validate());
}

// ── server.capacity_contract (#1733) ───────────────────────────────

#[test]
fn server_config_defaults_capacity_contract_none() {
    let config = AutumnConfig::default();
    assert!(config.server.capacity_contract.is_none());
}

#[test]
fn capacity_contract_parses_from_toml() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [server]
            capacity_contract = "capacity.lock"
            "#,
    )
    .expect("config with server.capacity_contract should parse");
    assert_eq!(
        config.server.capacity_contract.as_deref(),
        Some("capacity.lock")
    );
}

#[test]
fn env_override_server_capacity_contract() {
    let env = MockEnv::new().with("AUTUMN_SERVER__CAPACITY_CONTRACT", "deploy/capacity.lock");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(
        config.server.capacity_contract.as_deref(),
        Some("deploy/capacity.lock")
    );
}

// ── server.admission (#3068) ─────────────────────────────────

#[test]
fn admission_defaults_change_nothing() {
    let a = AutumnConfig::default().server.admission;
    assert_eq!(a.mode, AdmissionMode::Static);
    assert_eq!(a.algorithm, AdmissionAlgorithm::Gradient2);
    assert!(!a.trust_criticality_header);
    assert_eq!(
        a.partition_shares().unwrap(),
        crate::admission::PartitionShares::default()
    );
}

#[test]
fn admission_parses_from_toml() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [server.admission]
            mode = "adaptive"
            algorithm = "vegas"
            min_limit = 4
            max_limit = 400
            initial_limit = 40
            latency_threshold_ms = 250
            trust_criticality_header = true
            [server.admission.partitions]
            default = 0.9
            sheddable = 0.4
            "#,
    )
    .expect("server.admission should parse");
    let a = &config.server.admission;
    assert_eq!(a.mode, AdmissionMode::Adaptive);
    assert_eq!(a.algorithm, AdmissionAlgorithm::Vegas);
    assert_eq!(
        (a.min_limit, a.max_limit, a.initial_limit),
        (4, Some(400), 40)
    );
    assert_eq!(a.latency_threshold_ms, 250);
    assert!(a.trust_criticality_header);
    let shares = a.partition_shares().unwrap();
    assert_eq!(
        shares.threshold(crate::admission::Criticality::Default, 100),
        90
    );
    assert_eq!(
        shares.threshold(crate::admission::Criticality::Sheddable, 100),
        40
    );
    config.validate().expect("valid admission config");
}

#[test]
fn admission_rejects_an_unknown_algorithm() {
    let err = toml::from_str::<AutumnConfig>(
        r#"
            [server.admission]
            algorithm = "hystrix"
            "#,
    );
    assert!(err.is_err());
}

#[test]
fn admission_env_overrides() {
    let env = MockEnv::new()
        .with("AUTUMN_SERVER__ADMISSION__MODE", "adaptive")
        .with("AUTUMN_SERVER__ADMISSION__ALGORITHM", "aimd")
        .with("AUTUMN_SERVER__ADMISSION__MIN_LIMIT", "2")
        .with("AUTUMN_SERVER__ADMISSION__MAX_LIMIT", "50")
        .with("AUTUMN_SERVER__ADMISSION__INITIAL_LIMIT", "10")
        .with("AUTUMN_SERVER__ADMISSION__LATENCY_THRESHOLD_MS", "99")
        .with("AUTUMN_SERVER__ADMISSION__TRUST_CRITICALITY_HEADER", "true")
        .with("AUTUMN_SERVER__ADMISSION__PARTITIONS__DEFAULT", "0.8")
        .with("AUTUMN_SERVER__ADMISSION__PARTITIONS__SHEDDABLE", "0.2");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    let a = &config.server.admission;
    assert_eq!(a.mode, AdmissionMode::Adaptive);
    assert_eq!(a.algorithm, AdmissionAlgorithm::Aimd);
    assert_eq!(
        (a.min_limit, a.max_limit, a.initial_limit),
        (2, Some(50), 10)
    );
    assert_eq!(a.latency_threshold_ms, 99);
    assert!(a.trust_criticality_header);
    assert!((a.partitions.default - 0.8).abs() < f64::EPSILON);
    assert!((a.partitions.sheddable - 0.2).abs() < f64::EPSILON);
}

#[cfg(feature = "http-client")]
#[test]
fn adaptive_throttle_parses_and_validates() {
    let config: AutumnConfig = toml::from_str(
        r"
            [http.client.adaptive_throttle]
            enabled = true
            k = 1.5
            window_secs = 60
            ",
    )
    .expect("adaptive_throttle should parse");
    let t = config.http.client.adaptive_throttle;
    assert!(t.enabled);
    assert!((t.k - 1.5).abs() < f64::EPSILON);
    assert_eq!(t.window_secs, 60);
    config.validate().expect("valid");
    assert!(
        !AutumnConfig::default()
            .http
            .client
            .adaptive_throttle
            .enabled
    );

    let mut bad = AutumnConfig::default();
    bad.http.client.adaptive_throttle.k = 0.5;
    assert!(bad.validate().is_err(), "k < 1");
    let mut bad = AutumnConfig::default();
    bad.http.client.adaptive_throttle.window_secs = 0;
    assert!(bad.validate().is_err(), "window 0");
}

#[test]
fn admission_validate_rejects_bad_bounds_and_shares() {
    let mut config = AutumnConfig::default();
    config.server.admission.min_limit = 0;
    assert!(config.validate().is_err(), "min_limit = 0");

    let mut config = AutumnConfig::default();
    config.server.admission.min_limit = 10;
    config.server.admission.max_limit = Some(5);
    assert!(config.validate().is_err(), "min_limit > max_limit");

    let mut config = AutumnConfig::default();
    config.server.admission.partitions.sheddable = 0.9;
    config.server.admission.partitions.default = 0.5;
    assert!(config.validate().is_err(), "sheddable > default");
}

// ── server.max_concurrent_requests (#1006) ────────────────────

#[test]
fn server_config_defaults_max_concurrent_requests_none() {
    let config = AutumnConfig::default();
    assert!(config.server.max_concurrent_requests.is_none());
}

#[test]
fn max_concurrent_requests_parses_from_toml() {
    let config: AutumnConfig = toml::from_str(
        r"
            [server]
            max_concurrent_requests = 64
            ",
    )
    .expect("config with server.max_concurrent_requests should parse");
    assert_eq!(config.server.max_concurrent_requests, Some(64));
}

#[test]
fn env_override_server_max_concurrent_requests() {
    let env = MockEnv::new().with("AUTUMN_SERVER__MAX_CONCURRENT_REQUESTS", "128");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.server.max_concurrent_requests, Some(128));
}

#[test]
fn env_override_invalid_max_concurrent_requests_ignored() {
    let env = MockEnv::new().with("AUTUMN_SERVER__MAX_CONCURRENT_REQUESTS", "not_a_number");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert!(config.server.max_concurrent_requests.is_none());
}

#[test]
fn env_override_empty_max_concurrent_requests_clears_to_none() {
    let env = MockEnv::new().with("AUTUMN_SERVER__MAX_CONCURRENT_REQUESTS", "");
    let mut config = AutumnConfig::default();
    config.server.max_concurrent_requests = Some(64);
    config.apply_env_overrides_with_env(&env);
    assert!(config.server.max_concurrent_requests.is_none());
}

// ── Log env override tests ───────────────────────────────────

#[test]
fn env_override_log_level() {
    let env = MockEnv::new().with("AUTUMN_LOG__LEVEL", "debug");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.log.level, "debug");
}

#[test]
fn env_override_log_format_json() {
    let env = MockEnv::new().with("AUTUMN_LOG__FORMAT", "Json");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.log.format, LogFormat::Json);
}

#[test]
fn env_override_log_format_pretty() {
    let env = MockEnv::new().with("AUTUMN_LOG__FORMAT", "Pretty");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.log.format, LogFormat::Pretty);
}

#[test]
fn env_override_invalid_log_format_ignored() {
    let env = MockEnv::new().with("AUTUMN_LOG__FORMAT", "yaml");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.log.format, LogFormat::Auto);
}

// ── Health env override tests ────────────────────────────────

#[test]
fn env_override_telemetry_fields() {
    let env = MockEnv::new()
        .with("AUTUMN_TELEMETRY__ENABLED", "true")
        .with("AUTUMN_TELEMETRY__SERVICE_NAME", "orders-api")
        .with("AUTUMN_TELEMETRY__SERVICE_NAMESPACE", "acme")
        .with("AUTUMN_TELEMETRY__SERVICE_VERSION", "1.2.3")
        .with("AUTUMN_TELEMETRY__ENVIRONMENT", "production")
        .with(
            "AUTUMN_TELEMETRY__OTLP_ENDPOINT",
            "http://otel-collector:4317",
        )
        .with("AUTUMN_TELEMETRY__PROTOCOL", "HTTP_PROTOBUF")
        .with("AUTUMN_TELEMETRY__STRICT", "true");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert!(config.telemetry.enabled);
    assert_eq!(config.telemetry.service_name, "orders-api");
    assert_eq!(config.telemetry.service_namespace.as_deref(), Some("acme"));
    assert_eq!(config.telemetry.service_version, "1.2.3");
    assert_eq!(config.telemetry.environment, "production");
    assert_eq!(
        config.telemetry.otlp_endpoint.as_deref(),
        Some("http://otel-collector:4317")
    );
    assert_eq!(config.telemetry.protocol, TelemetryProtocol::HttpProtobuf);
    assert!(config.telemetry.strict);
}

#[test]
fn env_override_telemetry_sample_ratio() {
    let env = MockEnv::new().with("AUTUMN_TELEMETRY__SAMPLE_RATIO", "0.25");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert!((config.telemetry.sample_ratio - 0.25).abs() < f64::EPSILON);

    let env = MockEnv::new().with("AUTUMN_TELEMETRY__SAMPLE_RATIO", "half");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert!((config.telemetry.sample_ratio - 1.0).abs() < f64::EPSILON);
}

#[test]
fn env_override_invalid_telemetry_protocol_ignored() {
    let env = MockEnv::new().with("AUTUMN_TELEMETRY__PROTOCOL", "zipkin");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.telemetry.protocol, TelemetryProtocol::Grpc);
}

#[test]
fn env_override_health_path() {
    let env = MockEnv::new().with("AUTUMN_HEALTH__PATH", "/healthz");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.health.path, "/healthz");
}

#[test]
fn env_override_probe_paths() {
    let env = MockEnv::new()
        .with("AUTUMN_HEALTH__LIVE_PATH", "/livez")
        .with("AUTUMN_HEALTH__READY_PATH", "/readyz")
        .with("AUTUMN_HEALTH__STARTUP_PATH", "/startupz");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.health.live_path, "/livez");
    assert_eq!(config.health.ready_path, "/readyz");
    assert_eq!(config.health.startup_path, "/startupz");
}

// ── Precedence test ──────────────────────────────────────────

#[test]
fn env_overrides_toml_values() {
    let env = MockEnv::new().with("AUTUMN_SERVER__PORT", "9999");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("autumn.toml");
    std::fs::write(&path, "[server]\nport = 4000\n").unwrap();
    let mut config = AutumnConfig::load_from(&path).unwrap();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.server.port, 9999); // env wins
}

// ── Validation tests ─────────────────────────────────────────

#[test]
fn validate_rejects_invalid_url_scheme() {
    let config = DatabaseConfig {
        url: Some("mysql://localhost/test".to_owned()),
        ..Default::default()
    };
    let result = config.validate();
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("must start with postgres://")
    );
}

#[test]
fn validate_accepts_postgres_url() {
    let config = DatabaseConfig {
        url: Some("postgres://localhost/test".to_owned()),
        ..Default::default()
    };
    assert!(config.validate().is_ok());
}

#[test]
fn validate_accepts_postgresql_url() {
    let config = DatabaseConfig {
        url: Some("postgresql://localhost/test".to_owned()),
        ..Default::default()
    };
    assert!(config.validate().is_ok());
}

#[test]
fn validate_accepts_no_url() {
    let config = DatabaseConfig::default();
    assert!(config.validate().is_ok());
}

#[test]
fn validate_accepts_keyword_value_connection_strings() {
    // The pool parses libpq keyword/value strings, including quoted values and
    // whitespace around `=`, so validation must accept them (#1585).
    for url in [
        "host=db user=app dbname=app",
        "host=db user=app sslmode=require",
        "host=db sslmode = require",
        "host=db password='p w' sslmode='verify-full'",
        "host=db password=https://looks-like-a-url sslmode=require",
    ] {
        let config = DatabaseConfig {
            url: Some(url.to_owned()),
            ..Default::default()
        };
        assert!(
            config.validate().is_ok(),
            "keyword/value string must validate: {url}"
        );
    }
    // primary_url and shard URLs accept the same forms.
    let config = DatabaseConfig {
        primary_url: Some("host=db user=app sslmode=require".to_owned()),
        ..Default::default()
    };
    assert!(config.validate().is_ok());
    let config = DatabaseConfig {
        primary_url: Some("postgres://db-control/app".to_owned()),
        shards: vec![ShardConfig {
            name: "s0".to_owned(),
            primary_url: "host=db-shard0 user=app dbname=app".to_owned(),
            replica_url: None,
            slots: None,
            primary_pool_size: None,
            replica_pool_size: None,
            replica_fallback: None,
        }],
        ..Default::default()
    };
    assert!(
        config.validate().is_ok(),
        "shard URLs accept the keyword form too: {:?}",
        config.validate()
    );
}

#[test]
fn validate_still_rejects_garbage_connection_strings() {
    for url in [
        "mysql://localhost/test",
        "mysql://localhost/test?a=b",
        "not a connection string",
        "localhost",
        "host=",
        "host='unterminated",
    ] {
        let config = DatabaseConfig {
            url: Some(url.to_owned()),
            ..Default::default()
        };
        let err = config
            .validate()
            .expect_err(&format!("garbage must be rejected: {url:?}"))
            .to_string();
        assert!(
            err.contains("must start with postgres:// or postgresql://"),
            "the error must stay clear about accepted forms, got: {err}"
        );
    }
}

// ── DatabaseBackend detection tests (issue #1614) ──────────────

#[test]
fn detect_backend_postgres_urls() {
    for url in [
        "postgres://localhost/app",
        "postgresql://user:pass@db:5432/app",
    ] {
        assert_eq!(
            DatabaseBackend::detect(url),
            Some(DatabaseBackend::Postgres),
            "{url} should detect as postgres"
        );
    }
}

#[test]
fn detect_backend_postgres_keyword_value() {
    assert_eq!(
        DatabaseBackend::detect("host=db user=app sslmode=require"),
        Some(DatabaseBackend::Postgres)
    );
}

#[test]
fn detect_backend_sqlite_schemes() {
    for url in [
        "sqlite:///var/lib/app.db", // canonical sqlite:// (absolute path)
        "sqlite://./relative.db",
        "sqlite::memory:",
        "sqlite:app.db", // shorter sqlite: form
        "file:app.db",   // file: form
    ] {
        assert_eq!(
            DatabaseBackend::detect(url),
            Some(DatabaseBackend::Sqlite),
            "{url} should detect as sqlite"
        );
    }
}

#[test]
fn detect_backend_bare_path_is_unrecognized() {
    // A bare path is indistinguishable from a typo'd URL, so SQLite needs an
    // explicit `sqlite:` or `file:` scheme.
    for target in ["/var/lib/app.db", "./app.db", "app.db", "C:\\db\\app.db"] {
        assert_eq!(
            DatabaseBackend::detect(target),
            None,
            "{target} must not be auto-detected as a backend"
        );
    }
}

#[test]
fn detect_backend_garbage_is_unrecognized() {
    for target in ["mysql://localhost/app", "not a connection string", "host="] {
        assert_eq!(DatabaseBackend::detect(target), None, "{target}");
    }
}

// ── SQLite config validation tests (issue #1614) ───────────────

#[test]
fn validate_accepts_sqlite_url() {
    let config = DatabaseConfig {
        url: Some("sqlite:///var/lib/app.db".to_owned()),
        ..Default::default()
    };
    assert!(
        config.validate().is_ok(),
        "a sqlite:// target must be accepted as valid config: {:?}",
        config.validate()
    );
}

#[test]
fn validate_accepts_sqlite_primary_url() {
    let config = DatabaseConfig {
        primary_url: Some("sqlite::memory:".to_owned()),
        ..Default::default()
    };
    assert!(config.validate().is_ok(), "{:?}", config.validate());
}

#[test]
fn validate_rejects_replica_url_on_sqlite() {
    let config = DatabaseConfig {
        primary_url: Some("sqlite:///var/lib/app.db".to_owned()),
        replica_url: Some("sqlite:///var/lib/replica.db".to_owned()),
        ..Default::default()
    };
    let err = config
        .validate()
        .expect_err("read replicas must be refused on sqlite")
        .to_string();
    assert!(
        err.contains("read replicas require the postgres backend"),
        "message must name the postgres requirement, got: {err}"
    );
}

#[test]
fn validate_rejects_shards_on_sqlite() {
    let config = DatabaseConfig {
        primary_url: Some("sqlite:///var/lib/app.db".to_owned()),
        shards: vec![ShardConfig {
            name: "s0".to_owned(),
            primary_url: "postgres://db-shard0/app".to_owned(),
            replica_url: None,
            slots: None,
            primary_pool_size: None,
            replica_pool_size: None,
            replica_fallback: None,
        }],
        ..Default::default()
    };
    let err = config
        .validate()
        .expect_err("shards must be refused on sqlite")
        .to_string();
    assert!(
        err.contains("database shards require the postgres backend"),
        "message must name the postgres requirement, got: {err}"
    );
}

fn fleet(mode: crate::fleet_layout::FleetMode) -> DatabaseFleetConfig {
    DatabaseFleetConfig {
        mode,
        root: "/var/lib/app/fleet".to_owned(),
        path: None,
        max_open: 16,
        max_resident_bytes: 0,
        pool_size: 2,
        create_on_demand: None,
        idle_close_secs: 300,
        restore_missing: false,
        ownership: None,
        replica_retention_after_delete: std::time::Duration::ZERO,
        restore_check_sample: 0,
        replication_workers: 4,
        replica_key: None,
        min_residency: std::time::Duration::from_secs(2),
        max_open_policy: FleetMaxOpenPolicy::Soft,
        mmap_size: 0,
        cache_size_kib: 0,
    }
}

fn fleet_db(fleet_config: DatabaseFleetConfig) -> DatabaseConfig {
    DatabaseConfig {
        url: Some("sqlite:///var/lib/app/control.db".to_owned()),
        fleet: Some(fleet_config),
        ..Default::default()
    }
}

#[test]
#[allow(
    clippy::literal_string_with_formatting_args,
    reason = "fleet path templates use {placeholders}"
)]
fn validate_accepts_a_fleet_on_a_sqlite_control_database() {
    use crate::fleet_layout::FleetMode;
    fleet_db(fleet(FleetMode::Tenant)).validate().unwrap();
    fleet_db(fleet(FleetMode::Slot)).validate().unwrap();
    let tenant = fleet(FleetMode::Tenant);
    assert_eq!(tenant.path_template(), "{bucket}/{tenant}.db");
    assert!(!tenant.effective_create_on_demand());
    let slot = fleet(FleetMode::Slot);
    assert_eq!(slot.path_template(), "{bucket}/slot-{slot}.db");
    assert!(slot.effective_create_on_demand());
}

#[test]
fn validate_rejects_a_fleet_without_a_sqlite_control_database() {
    use crate::fleet_layout::FleetMode;
    for url in [
        None,
        Some("postgres://db/app"),
        // In memory: framework state would vanish with the connection.
        Some("sqlite::memory:"),
        Some("sqlite:"),
        Some("sqlite://"),
        Some("file::memory:?cache=shared"),
        Some("sqlite:file:app?mode=memory&cache=shared"),
    ] {
        let config = DatabaseConfig {
            url: url.map(str::to_owned),
            fleet: Some(fleet(FleetMode::Tenant)),
            ..Default::default()
        };
        let err = config
            .validate()
            .expect_err("needs a file-backed sqlite control database")
            .to_string();
        assert!(err.contains("sqlite: control database"), "{url:?}: {err}");
    }
}

#[test]
fn percent_decoding_matches_sqlite_uri_paths() {
    assert_eq!(percent_decode_uri_path("/a/%66leet/b"), "/a/fleet/b");
    assert_eq!(percent_decode_uri_path("/a%2Fb"), "/a/b");
    assert_eq!(percent_decode_uri_path("/50%"), "/50%", "trailing % stays");
    assert_eq!(percent_decode_uri_path("/x%zz"), "/x%zz", "non-hex stays");
    assert_eq!(
        percent_decode_uri_path("/x%+1"),
        "/x%+1",
        "a sign is not hex"
    );
    assert_eq!(
        percent_decode_uri_path("/db%00tail"),
        "/db",
        "NUL ends the path"
    );
}

#[test]
fn validate_rejects_a_control_database_inside_the_fleet_root() {
    use crate::fleet_layout::FleetMode;
    // A tenant named `control` under `{tenant}.db` would open the control
    // database itself and migrate it as a tenant.
    for url in [
        "sqlite:///var/lib/app/control.db",
        "sqlite:///var/lib/app/./sub/../control.db",
        "sqlite:/var/lib/app/control.db?mode=rwc",
        "sqlite:file:/var/lib/app/control.db?cache=private",
        "sqlite:file:///var/lib/app/control.db",
    ] {
        let mut config = fleet_db(DatabaseFleetConfig {
            root: "/var/lib/app".to_owned(),
            path: Some("{tenant}.db".to_owned()),
            ..fleet(FleetMode::Tenant)
        });
        config.url = Some(url.to_owned());
        let err = config
            .validate()
            .expect_err("control database inside the fleet root")
            .to_string();
        assert!(err.contains("inside database.fleet.root"), "{url}: {err}");
    }
    // SQLite percent-decodes a `file:` URI path (and ends it at `?` or
    // `#`), so `%66leet` is `fleet`: the encoded spelling must not slip by.
    for url in [
        "file:/var/lib/app/%66leet/control.db",
        "sqlite:file:/var/lib/app/%66leet/control.db?mode=rwc",
        "sqlite:file:///var/lib/app/fleet/control.db#frag",
        // `localhost` is the local host's authority: an absolute path.
        "file://localhost/var/lib/app/fleet/control.db",
        "sqlite:file://LOCALHOST/var/lib/app/fleet/control.db",
    ] {
        let mut config = fleet_db(fleet(FleetMode::Tenant));
        config.url = Some(url.to_owned());
        let err = config
            .validate()
            .expect_err("decoded control path is inside the fleet root")
            .to_string();
        assert!(err.contains("inside database.fleet.root"), "{url}: {err}");
    }
    // Outside a `file:` URI, `?` is just a filename character: SQLite opens
    // `/srv/fleet?data/control.db`, inside a root named `/srv/fleet?data`.
    let mut literal = fleet_db(DatabaseFleetConfig {
        root: "/srv/fleet?data".to_owned(),
        ..fleet(FleetMode::Tenant)
    });
    literal.url = Some("sqlite:///srv/fleet?data/control.db".to_owned());
    let err = literal
        .validate()
        .expect_err("a literal `?` path inside the root")
        .to_string();
    assert!(err.contains("inside database.fleet.root"), "{err}");
    // Beside the root (the documented layout) is fine, and so is a sibling
    // whose name merely starts with the root's.
    fleet_db(fleet(FleetMode::Tenant)).validate().unwrap();
    let mut sibling = fleet_db(fleet(FleetMode::Tenant));
    sibling.url = Some("sqlite:///var/lib/app/fleet-control.db".to_owned());
    sibling.validate().unwrap();
}

#[test]
fn validate_rejects_a_fleet_alongside_shards_or_the_directory_router() {
    use crate::fleet_layout::FleetMode;
    let mut config = fleet_db(fleet(FleetMode::Slot));
    config.directory_shard_router = true;
    let err = config.validate().unwrap_err().to_string();
    assert!(err.contains("directory_shard_router"), "{err}");

    // Shards on sqlite are refused by the backend rule first; on a fleet
    // config the dedicated message must still be reachable through
    // `validate_fleet` itself.
    let mut config = fleet_db(fleet(FleetMode::Slot));
    config.shards = vec![shard("s0", "postgres://db-shard0/app")];
    assert!(config.validate().is_err());
    let err = config.validate_fleet().unwrap_err().to_string();
    assert!(err.contains("declare one or the other"), "{err}");
}

#[test]
fn validate_rejects_malformed_fleet_sections() {
    use crate::fleet_layout::FleetMode;
    type Mutate = fn(&mut DatabaseFleetConfig);
    let cases: [(&str, Mutate); 7] = [
        ("root", |f| f.root = "  ".to_owned()),
        ("not a database URL", |f| f.root = "sqlite:///x".to_owned()),
        ("{tenant}", |f| f.path = Some("{bucket}/all.db".to_owned())),
        ("..", |f| f.path = Some("../{tenant}.db".to_owned())),
        ("max_open", |f| f.max_open = 0),
        ("pool_size", |f| f.pool_size = 0),
        ("replica_retention_after_delete", |f| {
            f.replica_retention_after_delete = std::time::Duration::from_millis(30);
        }),
    ];
    for (needle, mutate) in cases {
        let mut section = fleet(FleetMode::Tenant);
        mutate(&mut section);
        let err = fleet_db(section).validate().unwrap_err().to_string();
        assert!(err.contains(needle), "expected {needle:?} in {err}");
    }
}

#[test]
fn fleet_env_overrides_create_and_adjust_the_section() {
    use crate::fleet_layout::FleetMode;
    let mut config = AutumnConfig::default();
    // MODE without ROOT does not create a half-configured fleet.
    config
        .apply_env_overrides_with_env(&MockEnv::new().with("AUTUMN_DATABASE__FLEET__MODE", "slot"));
    assert!(config.database.fleet.is_none());

    let env = MockEnv::new()
        .with("AUTUMN_DATABASE__FLEET__MODE", "tenant")
        .with("AUTUMN_DATABASE__FLEET__ROOT", "/data/fleet")
        .with("AUTUMN_DATABASE__FLEET__PATH", "{tenant}/main.db")
        .with("AUTUMN_DATABASE__FLEET__MAX_OPEN", "9")
        .with("AUTUMN_DATABASE__FLEET__POOL_SIZE", "1")
        .with("AUTUMN_DATABASE__FLEET__CREATE_ON_DEMAND", "true")
        .with("AUTUMN_DATABASE__FLEET__IDLE_CLOSE_SECS", "0")
        .with("AUTUMN_DATABASE__FLEET__MAX_RESIDENT_BYTES", "1048576")
        .with("AUTUMN_DATABASE__FLEET__RESTORE_MISSING", "true");
    config.apply_env_overrides_with_env(&env);
    let fleet = config.database.fleet.expect("env creates the fleet");
    assert_eq!(fleet.mode, FleetMode::Tenant);
    assert_eq!(fleet.root, "/data/fleet");
    assert_eq!(fleet.path_template(), "{tenant}/main.db");
    assert_eq!(fleet.max_open, 9);
    assert_eq!(fleet.pool_size, 1);
    assert!(fleet.effective_create_on_demand());
    assert_eq!(fleet.idle_close_secs, 0);
    assert_eq!(fleet.max_resident_bytes, 1_048_576);
    assert!(fleet.restore_missing);
    // Issue #3235: the defaults, then the overrides.
    assert_eq!(
        fleet.replica_retention_after_delete,
        std::time::Duration::ZERO
    );
    assert_eq!(fleet.restore_check_sample, 1);
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(
        &env.with(
            "AUTUMN_DATABASE__FLEET__REPLICA_RETENTION_AFTER_DELETE",
            "30d",
        )
        .with("AUTUMN_DATABASE__FLEET__RESTORE_CHECK_SAMPLE", "0"),
    );
    let fleet = config.database.fleet.expect("env creates the fleet");
    assert_eq!(
        fleet.replica_retention_after_delete,
        std::time::Duration::from_hours(30 * 24)
    );
    assert_eq!(fleet.restore_check_sample, 0);
}

#[test]
fn fleet_replication_workers_default_parse_and_validate() {
    let parse = |extra: &str| {
        toml::from_str::<AutumnConfig>(&format!(
            "[database]\nurl = \"sqlite:///var/lib/app/control.db\"\n\n\
                 [database.fleet]\nmode = \"tenant\"\nroot = \"/var/lib/app/fleet\"\n{extra}"
        ))
        .unwrap()
        .database
        .fleet
        .unwrap()
    };
    let fleet = parse("");
    assert_eq!(fleet.replication_workers, 4);
    assert!(fleet.validate().is_ok());
    assert_eq!(parse("replication_workers = 8").replication_workers, 8);
    for bad in [0, 65] {
        let error = parse(&format!("replication_workers = {bad}"))
            .validate()
            .unwrap_err()
            .to_string();
        assert!(error.contains("replication_workers"), "{error}");
    }
    let env = MockEnv::new()
        .with("AUTUMN_DATABASE__FLEET__MODE", "tenant")
        .with("AUTUMN_DATABASE__FLEET__ROOT", "/data/fleet")
        .with("AUTUMN_DATABASE__FLEET__REPLICATION_WORKERS", "2");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.database.fleet.unwrap().replication_workers, 2);
}

#[test]
fn fleet_replica_key_default_parse_validate_and_env() {
    let parse = |mode: &str, extra: &str| {
        toml::from_str::<AutumnConfig>(&format!(
            "[database]\nurl = \"sqlite:///var/lib/app/control.db\"\n\n\
                 [database.fleet]\nmode = \"{mode}\"\nroot = \"/var/lib/app/fleet\"\n{extra}"
        ))
        .unwrap()
        .database
        .fleet
        .unwrap()
    };
    let fleet = parse("tenant", "");
    assert_eq!(fleet.replica_key, None);
    assert_eq!(fleet.replica_key_template().unwrap(), None);
    let fleet = parse("tenant", "replica_key = \"legacy/tenants/{tenant}\"");
    assert!(fleet.validate().is_ok());
    assert_eq!(
        fleet
            .replica_key_template()
            .unwrap()
            .map(|t| t.as_str().to_owned()),
        Some("legacy/tenants/{tenant}".to_owned())
    );
    assert!(
        parse("slot", "replica_key = \"{base}/slots/{slot}\"")
            .validate()
            .is_ok()
    );
    for (mode, bad) in [
        ("tenant", "{base}/slots/{slot}"),
        ("slot", "{base}/tenants/{tenant}"),
        ("tenant", "{base}/{tenant}"),
        ("tenant", "{base}/generations/{tenant}"),
    ] {
        let error = parse(mode, &format!("replica_key = \"{bad}\""))
            .validate()
            .unwrap_err()
            .to_string();
        assert!(error.contains("database.fleet.replica_key"), "{error}");
    }
    let env = MockEnv::new()
        .with("AUTUMN_DATABASE__FLEET__MODE", "tenant")
        .with("AUTUMN_DATABASE__FLEET__ROOT", "/data/fleet")
        .with(
            "AUTUMN_DATABASE__FLEET__REPLICA_KEY",
            "{base}/tenants/{tenant}",
        );
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(
        config.database.fleet.unwrap().replica_key.as_deref(),
        Some("{base}/tenants/{tenant}")
    );
    let env = MockEnv::new()
        .with("AUTUMN_DATABASE__FLEET__MODE", "tenant")
        .with("AUTUMN_DATABASE__FLEET__ROOT", "/data/fleet")
        .with("AUTUMN_DATABASE__FLEET__REPLICA_KEY", "");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(
        config.database.fleet.unwrap().replica_key,
        None,
        "empty is the default"
    );
}

#[test]
fn database_sqlite_tuning_defaults_parse_and_env() {
    let db = DatabaseConfig::default();
    assert_eq!(db.mmap_size, 0, "mmap is off by default");
    assert_eq!(db.cache_size_kib, 0, "SQLite's own cache by default");
    assert_eq!(db.sqlite_tuning(), SqliteTuning::OFF);

    let config: AutumnConfig = toml::from_str(
        "[database]\nurl = \"sqlite:///var/lib/app/app.db\"\n\
             mmap_size = 268435456\ncache_size_kib = 65536\n",
    )
    .unwrap();
    assert_eq!(config.database.mmap_size, 268_435_456);
    assert_eq!(config.database.cache_size_kib, 65_536);
    assert_eq!(
        config.database.sqlite_tuning(),
        SqliteTuning {
            mmap_size: 268_435_456,
            cache_size_kib: 65_536,
        }
    );
    assert!(config.database.validate().is_ok());

    let env = MockEnv::new()
        .with("AUTUMN_DATABASE__MMAP_SIZE", "1073741824")
        .with("AUTUMN_DATABASE__CACHE_SIZE_KIB", "2048");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.database.mmap_size, 1_073_741_824);
    assert_eq!(config.database.cache_size_kib, 2048);

    // A negative or non-numeric value is ignored, so the value stays.
    for bad in ["-1", "lots", "1.5"] {
        let env = MockEnv::new()
            .with("AUTUMN_DATABASE__MMAP_SIZE", bad)
            .with("AUTUMN_DATABASE__CACHE_SIZE_KIB", bad);
        let mut config = AutumnConfig::default();
        config.apply_env_overrides_with_env(&env);
        assert_eq!(config.database.mmap_size, 0, "{bad}");
        assert_eq!(config.database.cache_size_kib, 0, "{bad}");
    }
    // A negative TOML value does not parse.
    assert!(toml::from_str::<AutumnConfig>("[database]\nmmap_size = -1\n").is_err());
}

#[test]
fn fleet_sqlite_tuning_defaults_parse_and_env() {
    let parse = |extra: &str| {
        toml::from_str::<AutumnConfig>(&format!(
            "[database]\nurl = \"sqlite:///var/lib/app/control.db\"\nmmap_size = 1048576\n\n\
                 [database.fleet]\nmode = \"tenant\"\nroot = \"/var/lib/app/fleet\"\n{extra}"
        ))
        .unwrap()
        .database
        .fleet
        .unwrap()
    };
    let fleet = parse("");
    // The control value does not reach the fleet.
    assert_eq!(fleet.mmap_size, 0);
    assert_eq!(fleet.cache_size_kib, 0);
    assert_eq!(fleet.sqlite_tuning(), SqliteTuning::OFF);
    let fleet = parse("mmap_size = 4194304\ncache_size_kib = 512");
    assert_eq!(
        fleet.sqlite_tuning(),
        SqliteTuning {
            mmap_size: 4_194_304,
            cache_size_kib: 512,
        }
    );
    assert!(fleet.validate().is_ok());

    let env = MockEnv::new()
        .with("AUTUMN_DATABASE__FLEET__MODE", "slot")
        .with("AUTUMN_DATABASE__FLEET__ROOT", "/data/fleet")
        .with("AUTUMN_DATABASE__FLEET__MMAP_SIZE", "8388608")
        .with("AUTUMN_DATABASE__FLEET__CACHE_SIZE_KIB", "256");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.database.mmap_size, 0, "the fleet key is separate");
    let fleet = config.database.fleet.expect("env creates the fleet");
    assert_eq!(fleet.mmap_size, 8_388_608);
    assert_eq!(fleet.cache_size_kib, 256);
}

#[test]
fn sqlite_tuning_values_sqlite_cannot_read_are_refused() {
    let db = |mmap_size: u64, cache_size_kib: u64| DatabaseConfig {
        url: Some("sqlite:///var/lib/app/app.db".to_owned()),
        mmap_size,
        cache_size_kib,
        ..Default::default()
    };
    // SQLite reads `mmap_size` as a signed 64-bit and `cache_size` as a
    // signed 32-bit integer. A 32-bit target also caps the map size.
    #[cfg(target_pointer_width = "64")]
    assert!(
        db(i64::MAX.unsigned_abs(), u64::from(i32::MAX.unsigned_abs()))
            .validate()
            .is_ok()
    );
    assert!(db(0, u64::from(i32::MAX.unsigned_abs())).validate().is_ok());
    let error = db(i64::MAX.unsigned_abs() + 1, 0)
        .validate()
        .unwrap_err()
        .to_string();
    assert!(error.contains("database.mmap_size"), "{error}");
    let error = db(0, u64::from(i32::MAX.unsigned_abs()) + 1)
        .validate()
        .unwrap_err()
        .to_string();
    assert!(error.contains("database.cache_size_kib"), "{error}");

    let mut fleet = toml::from_str::<AutumnConfig>(
        "[database.fleet]\nmode = \"slot\"\nroot = \"/data/fleet\"\n",
    )
    .unwrap()
    .database
    .fleet
    .unwrap();
    fleet.mmap_size = u64::MAX;
    let error = fleet.validate().unwrap_err().to_string();
    assert!(error.contains("database.fleet.mmap_size"), "{error}");
    fleet.mmap_size = 0;
    fleet.cache_size_kib = u64::MAX;
    let error = fleet.validate().unwrap_err().to_string();
    assert!(error.contains("database.fleet.cache_size_kib"), "{error}");
}

#[test]
fn mmap_address_space_is_capped_on_32_bit_targets_only() {
    const MIB: u64 = 1024 * 1024;
    // 64-bit: any value SQLite can read passes.
    assert!(check_mmap_address_space("database.mmap_size", u64::MAX, 64).is_ok());
    // 32-bit: the total must fit the budget.
    assert!(check_mmap_address_space("database.mmap_size", 1024 * MIB, 32).is_ok());
    let error = check_mmap_address_space("database.mmap_size", 1024 * MIB + 1, 32)
        .unwrap_err()
        .to_string();
    assert!(error.contains("database.mmap_size"), "{error}");
    assert!(error.contains("32-bit"), "{error}");
}

#[test]
fn mmap_reservation_caps_each_map_and_saturates() {
    const MIB: u64 = 1024 * 1024;
    assert_eq!(mmap_reservation(0, usize::MAX), 0);
    assert_eq!(mmap_reservation(100 * MIB, 10), 1000 * MIB);
    // SQLite maps at most `SQLITE_MAX_MMAP_SIZE` per connection.
    assert_eq!(mmap_reservation(1 << 40, 2), 2 * SQLITE_MAX_MMAP_SIZE);
    assert_eq!(mmap_reservation(u64::MAX, usize::MAX), u64::MAX);
}

#[test]
fn mmap_reservation_adds_the_control_database_and_the_fleet() {
    const MIB: u64 = 1024 * 1024;
    let mut config = toml::from_str::<AutumnConfig>(
        "[database]\nurl = \"sqlite:///var/lib/app/control.db\"\npool_size = 2\n\
             mmap_size = 268435456\n\n\
             [database.fleet]\nmode = \"slot\"\nroot = \"/data/fleet\"\n\
             max_open = 8\npool_size = 2\nmmap_size = 16777216\n",
    )
    .unwrap()
    .database;
    // 2 × 256 MiB for the control pool, 8 × 2 × 16 MiB for the fleet.
    assert_eq!(config.sqlite_mmap_reservation(), 512 * MIB + 256 * MIB);
    assert!(config.validate().is_ok());
    config.fleet = None;
    assert_eq!(config.sqlite_mmap_reservation(), 512 * MIB);
}

#[test]
fn mmap_connections_count_every_pool_and_every_fleet_database() {
    let db = DatabaseConfig {
        url: Some("sqlite:///var/lib/app/app.db".to_owned()),
        pool_size: 4,
        ..Default::default()
    };
    assert_eq!(db.sqlite_mmap_connections(), 4);
    let with_replica = DatabaseConfig {
        replica_url: Some("sqlite:///var/lib/app/app.db".to_owned()),
        replica_pool_size: Some(3),
        ..db
    };
    assert_eq!(with_replica.sqlite_mmap_connections(), 7);

    let mut fleet = toml::from_str::<AutumnConfig>(
        "[database.fleet]\nmode = \"slot\"\nroot = \"/data/fleet\"\nmax_open = 64\npool_size = 2\n",
    )
    .unwrap()
    .database
    .fleet
    .unwrap();
    assert_eq!(fleet.sqlite_mmap_connections(), 128);
    fleet.max_open = usize::MAX;
    assert_eq!(fleet.sqlite_mmap_connections(), usize::MAX, "saturates");
}

#[test]
fn fleet_min_residency_default_parse_and_env() {
    let parse = |extra: &str| {
        toml::from_str::<AutumnConfig>(&format!(
            "[database]\nurl = \"sqlite:///var/lib/app/control.db\"\n\n\
                 [database.fleet]\nmode = \"tenant\"\nroot = \"/var/lib/app/fleet\"\n{extra}"
        ))
        .unwrap()
        .database
        .fleet
        .unwrap()
    };
    assert_eq!(parse("").min_residency, std::time::Duration::from_secs(2));
    assert_eq!(
        parse("min_residency = \"500ms\"").min_residency,
        std::time::Duration::from_millis(500)
    );
    assert_eq!(
        parse("min_residency = \"0s\"").min_residency,
        std::time::Duration::ZERO
    );
    assert_eq!(
        parse("min_residency = 500").min_residency,
        std::time::Duration::from_millis(500),
        "a bare number is milliseconds"
    );
    let env = MockEnv::new()
        .with("AUTUMN_DATABASE__FLEET__MODE", "tenant")
        .with("AUTUMN_DATABASE__FLEET__ROOT", "/data/fleet")
        .with("AUTUMN_DATABASE__FLEET__MIN_RESIDENCY", "250ms");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(
        config.database.fleet.unwrap().min_residency,
        std::time::Duration::from_millis(250)
    );
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env.with("AUTUMN_DATABASE__FLEET__MIN_RESIDENCY", ""));
    assert_eq!(
        config.database.fleet.unwrap().min_residency,
        std::time::Duration::from_secs(2),
        "an empty value is the default"
    );
}

#[test]
fn fleet_max_open_policy_default_parse_and_env() {
    let parse = |extra: &str| {
        toml::from_str::<AutumnConfig>(&format!(
            "[database]\nurl = \"sqlite:///var/lib/app/control.db\"\n\n\
                 [database.fleet]\nmode = \"tenant\"\nroot = \"/var/lib/app/fleet\"\n{extra}"
        ))
    };
    let policy = |extra: &str| {
        parse(extra)
            .unwrap()
            .database
            .fleet
            .unwrap()
            .max_open_policy
    };
    assert_eq!(policy(""), FleetMaxOpenPolicy::Soft);
    assert_eq!(
        policy("max_open_policy = \"wait\""),
        FleetMaxOpenPolicy::Wait
    );
    assert_eq!(
        policy("max_open_policy = \"refuse\""),
        FleetMaxOpenPolicy::Refuse
    );
    assert!(parse("max_open_policy = \"hard\"").is_err());
    let env = MockEnv::new()
        .with("AUTUMN_DATABASE__FLEET__MODE", "tenant")
        .with("AUTUMN_DATABASE__FLEET__ROOT", "/data/fleet")
        .with("AUTUMN_DATABASE__FLEET__MAX_OPEN_POLICY", "refuse");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(
        config.database.fleet.unwrap().max_open_policy,
        FleetMaxOpenPolicy::Refuse
    );
}

#[test]
fn fleet_max_open_policy_names_round_trip() {
    for policy in [
        FleetMaxOpenPolicy::Soft,
        FleetMaxOpenPolicy::Wait,
        FleetMaxOpenPolicy::Refuse,
    ] {
        assert_eq!(policy.to_string(), policy.as_str());
        assert_eq!(
            format!(" {policy} ").parse::<FleetMaxOpenPolicy>(),
            Ok(policy)
        );
    }
    let error = "hard".parse::<FleetMaxOpenPolicy>().unwrap_err();
    assert!(
        error.contains("soft") && error.contains("refuse"),
        "{error}"
    );
    // An invalid env value is ignored: the default stays.
    let env = MockEnv::new()
        .with("AUTUMN_DATABASE__FLEET__MODE", "slot")
        .with("AUTUMN_DATABASE__FLEET__ROOT", "/data/fleet")
        .with("AUTUMN_DATABASE__FLEET__MAX_OPEN_POLICY", "hard");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(
        config.database.fleet.unwrap().max_open_policy,
        FleetMaxOpenPolicy::Soft
    );
}

#[test]
fn fleet_replica_lifecycle_keys_deserialize() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [database]
            url = "sqlite:///var/lib/app/control.db"

            [database.fleet]
            mode = "tenant"
            root = "/var/lib/app/fleet"
            replica_retention_after_delete = "30d"
            restore_check_sample = 3
            "#,
    )
    .unwrap();
    let fleet = config.database.fleet.unwrap();
    assert_eq!(
        fleet.replica_retention_after_delete,
        std::time::Duration::from_hours(30 * 24)
    );
    assert_eq!(fleet.restore_check_sample, 3);
}

#[test]
fn fleet_ownership_deserializes_and_validates() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [database]
            url = "sqlite:///var/lib/app/control.db"

            [database.fleet]
            mode = "slot"
            root = "/var/lib/app/fleet"

            [database.fleet.ownership]
            owner = "host-a"
            slots = ["0-8191", 9000]
            "#,
    )
    .unwrap();
    let ownership = config
        .database
        .fleet
        .as_ref()
        .and_then(|f| f.ownership.clone())
        .unwrap();
    assert_eq!(ownership.lease_secs, 30);
    assert_eq!(ownership.ranges().unwrap(), vec![(0, 8191), (9000, 9000)]);
    config.database.validate().unwrap();

    let every = FleetOwnershipConfig {
        owner: "a".to_owned(),
        slots: Vec::new(),
        lease_secs: 30,
    };
    assert_eq!(every.ranges().unwrap(), vec![(0, SLOT_COUNT - 1)]);
    let bad = |owner: &str, slots: &[&str], lease_secs| {
        let mut fleet = fleet(crate::fleet_layout::FleetMode::Slot);
        fleet.ownership = Some(FleetOwnershipConfig {
            owner: owner.to_owned(),
            slots: slots
                .iter()
                .map(|s| SlotSpec::Range((*s).to_owned()))
                .collect(),
            lease_secs,
        });
        fleet_db(fleet).validate().unwrap_err().to_string()
    };
    assert!(bad("", &[], 30).contains("owner"));
    assert!(bad("a", &["0-10", "10-20"], 30).contains("overlap"));
    assert!(bad("a", &["0-16384"], 30).contains("out of range"));
    assert!(bad("a", &["9-1"], 30).contains("inverted"));
    assert!(bad("a", &[], 2).contains("lease_secs"));
    assert!(bad("a", &[], 3601).contains("lease_secs"));
    assert!(bad(" a", &[], 30).contains("white space"));
}

#[test]
fn fleet_ownership_env_overrides_create_and_adjust_the_section() {
    let mut config = AutumnConfig::default();
    config.database.fleet = Some(fleet(crate::fleet_layout::FleetMode::Slot));
    config.apply_env_overrides_with_env(
        &MockEnv::new()
            .with("AUTUMN_DATABASE__FLEET__OWNERSHIP__OWNER", "host-b")
            .with("AUTUMN_DATABASE__FLEET__OWNERSHIP__SLOTS", "0-99, 200,")
            .with("AUTUMN_DATABASE__FLEET__OWNERSHIP__LEASE_SECS", "12"),
    );
    let ownership = config.database.fleet.unwrap().ownership.unwrap();
    assert_eq!(ownership.owner, "host-b");
    assert_eq!(ownership.ranges().unwrap(), vec![(0, 99), (200, 200)]);
    assert_eq!(ownership.lease_secs, 12);
}

#[test]
fn fleet_memory_budget_deserializes_from_toml() {
    let config: AutumnConfig = toml::from_str(
        r#"
            [database.fleet]
            mode = "slot"
            root = "/var/lib/app/fleet"
            max_resident_bytes = 536870912
            "#,
    )
    .unwrap();
    let fleet = config.database.fleet.as_ref().unwrap();
    assert_eq!(fleet.max_resident_bytes, 512 * 1024 * 1024);
}

#[test]
fn fleet_section_deserializes_from_toml() {
    use crate::fleet_layout::FleetMode;
    let config: AutumnConfig = toml::from_str(
        r#"
            [database]
            url = "sqlite:///var/lib/app/control.db"

            [database.fleet]
            mode = "slot"
            root = "/var/lib/app/fleet"
            "#,
    )
    .unwrap();
    let fleet = config.database.fleet.as_ref().unwrap();
    assert_eq!(fleet.mode, FleetMode::Slot);
    assert_eq!(fleet.max_open, 256);
    assert_eq!(fleet.pool_size, 2);
    assert_eq!(fleet.idle_close_secs, 300);
    assert_eq!(fleet.max_resident_bytes, 0, "no memory budget by default");
    config.database.validate().unwrap();
}

#[test]
fn validate_rejects_backend_mismatch_across_roles() {
    let config = DatabaseConfig {
        primary_url: Some("postgres://db-primary/app".to_owned()),
        replica_url: Some("sqlite:///var/lib/replica.db".to_owned()),
        ..Default::default()
    };
    let err = config
        .validate()
        .expect_err("mixed backends must be refused")
        .to_string();
    assert!(
        err.contains("database.replica_url")
            && err.contains("does not match the primary database backend"),
        "message must name the offending field and the mismatch, got: {err}"
    );
}

#[test]
fn validate_rejects_sqlite_primary_with_postgres_url() {
    // effective_primary_url() prefers primary_url, but the legacy `url` must
    // still agree on the backend.
    let config = DatabaseConfig {
        primary_url: Some("sqlite:///var/lib/app.db".to_owned()),
        url: Some("postgres://db-primary/app".to_owned()),
        ..Default::default()
    };
    let err = config
        .validate()
        .expect_err("mixed backends must be refused")
        .to_string();
    assert!(
        err.contains("database.url") && err.contains("does not match the primary database backend"),
        "got: {err}"
    );
}

#[test]
fn validate_postgres_app_with_replica_still_valid() {
    let config = DatabaseConfig {
        primary_url: Some("postgres://db-primary/app".to_owned()),
        replica_url: Some("postgres://db-replica/app".to_owned()),
        ..Default::default()
    };
    assert!(config.validate().is_ok(), "{:?}", config.validate());
}

// ── Profile tests ──────────────────────────────────────────

#[test]
fn resolve_profile_from_autumn_env() {
    let env = MockEnv::new().with("AUTUMN_ENV", "prod");
    let profile = resolve_profile(&env);
    assert_eq!(profile, "prod");
}

#[test]
fn resolve_profile_from_legacy_env() {
    let env = MockEnv::new().with("AUTUMN_PROFILE", "staging");
    let profile = resolve_profile(&env);
    assert_eq!(profile, "staging");
}

#[test]
fn resolve_profile_prefers_autumn_env_over_legacy_alias() {
    let env = MockEnv::new()
        .with("AUTUMN_ENV", "dev")
        .with("AUTUMN_PROFILE", "prod");
    let profile = resolve_profile(&env);
    assert_eq!(profile, "dev");
}

#[test]
fn resolve_profile_normalizes_production_alias() {
    let env = MockEnv::new().with("AUTUMN_ENV", "production");
    let profile = resolve_profile(&env);
    assert_eq!(profile, "prod");
}

#[test]
fn resolve_profile_normalizes_development_alias_with_whitespace() {
    let env = MockEnv::new().with("AUTUMN_ENV", "  development  ");
    let profile = resolve_profile(&env);
    assert_eq!(profile, "dev");
}

#[test]
fn resolve_profile_normalizes_uppercase_dev_and_prod() {
    let prod_env = MockEnv::new().with("AUTUMN_ENV", "PROD");
    let prod = resolve_profile(&prod_env);
    assert_eq!(prod, "prod");

    let dev_env = MockEnv::new().with("AUTUMN_ENV", "DEV");
    let dev = resolve_profile(&dev_env);
    assert_eq!(dev, "dev");
}

#[test]
fn resolve_profile_preserves_case_for_custom_profiles() {
    let env = MockEnv::new().with("AUTUMN_ENV", "QA");
    let profile = resolve_profile(&env);
    assert_eq!(profile, "QA");
}

#[test]
fn resolve_profile_auto_detect_debug() {
    let env = MockEnv::new().with("AUTUMN_IS_DEBUG", "1");
    let profile = resolve_profile(&env);
    assert_eq!(profile, "dev");
}

#[test]
fn resolve_profile_auto_detect_release() {
    let env = MockEnv::new().with("AUTUMN_IS_DEBUG", "0");
    let profile = resolve_profile(&env);
    assert_eq!(profile, "prod");
}

#[test]
fn resolve_profile_defaults_to_dev_when_no_signal_present() {
    let env = MockEnv::new();
    let profile = resolve_profile(&env);
    assert_eq!(profile, "dev");
}

#[test]
fn dev_profile_smart_defaults() {
    let defaults = profile_defaults_as_toml("dev");
    let toml_str = toml::to_string(&defaults).unwrap();
    let config: AutumnConfig = toml::from_str(&toml_str).unwrap();

    assert_eq!(config.log.level, "debug");
    assert_eq!(config.log.format, LogFormat::Pretty);
    assert_eq!(config.server.host, "127.0.0.1");
    assert_eq!(config.server.shutdown_timeout_secs, 1);
    assert_eq!(
        config.server.prestop_grace_secs, 0,
        "dev profile must set prestop_grace_secs = 0 so Ctrl-C is instant"
    );
    assert_eq!(config.telemetry.environment, "development");
    assert!(config.health.detailed);
    assert_eq!(config.cors.allowed_origins, vec!["*"]);
    assert!(
        config.security.trusted_proxies.trust_forwarded_headers,
        "dev profile must trust forwarded headers from loopback"
    );
    assert!(
        config
            .security
            .trusted_proxies
            .ranges
            .contains(&"127.0.0.0/8".to_owned()),
        "dev profile must include 127.0.0.0/8 as trusted proxy range"
    );
    assert!(
        config
            .security
            .trusted_proxies
            .ranges
            .contains(&"::1/128".to_owned()),
        "dev profile must include ::1/128 as trusted proxy range"
    );
}

#[test]
fn prod_profile_smart_defaults() {
    let defaults = profile_defaults_as_toml("prod");
    let toml_str = toml::to_string(&defaults).unwrap();
    let config: AutumnConfig = toml::from_str(&toml_str).unwrap();

    assert_eq!(config.log.level, "info");
    assert_eq!(config.log.format, LogFormat::Json);
    assert_eq!(config.server.host, "0.0.0.0");
    assert_eq!(config.server.shutdown_timeout_secs, 35);
    assert_eq!(config.telemetry.environment, "production");
    assert!(!config.health.detailed);
    assert!(
        config.security.headers.strict_transport_security,
        "prod profile must auto-enable Strict-Transport-Security"
    );
    assert_eq!(config.security.headers.x_frame_options, "DENY");
    assert!(config.security.headers.x_content_type_options);
    assert!(!config.security.headers.content_security_policy.is_empty());
}

#[test]
fn profile_shutdown_defaults_match_the_smart_defaults() {
    assert_eq!(profile_shutdown_defaults("dev"), (0, 1));
    assert_eq!(profile_shutdown_defaults("development"), (0, 1));
    assert_eq!(profile_shutdown_defaults(" dev "), (0, 1));
    assert_eq!(profile_shutdown_defaults("prod"), (5, 35));
    assert_eq!(profile_shutdown_defaults("production"), (5, 35));
    let server = ServerConfig::default();
    assert_eq!(
        profile_shutdown_defaults("staging"),
        (server.prestop_grace_secs, server.shutdown_timeout_secs)
    );
}

#[test]
fn dev_profile_does_not_auto_enable_hsts() {
    let defaults = profile_defaults_as_toml("dev");
    let toml_str = toml::to_string(&defaults).unwrap();
    let config: AutumnConfig = toml::from_str(&toml_str).unwrap();

    assert!(
        !config.security.headers.strict_transport_security,
        "dev profile must not force HSTS on (local http development)"
    );
}

#[test]
fn dev_profile_sends_the_session_cookie_over_plain_http() {
    let parse = |profile: &str| -> AutumnConfig {
        toml::from_str(&toml::to_string(&profile_defaults_as_toml(profile)).unwrap()).unwrap()
    };
    assert!(
        !parse("dev").session.secure,
        "dev serves plain http on localhost; a Secure cookie is not sent back"
    );
    assert!(parse("prod").session.secure);
    assert!(
        parse("staging").session.secure,
        "no profile default: secure"
    );

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("autumn.toml"), "[session]\nsecure = true\n").unwrap();
    let env = MockEnv::new()
        .with("AUTUMN_PROFILE", "dev")
        .with("AUTUMN_MANIFEST_DIR", dir.path().to_str().unwrap());
    let config = AutumnConfig::load_with_env(&env).unwrap();
    assert!(config.session.secure, "the app's own setting wins");
}

#[test]
fn custom_profile_no_smart_defaults() {
    let defaults = profile_defaults_as_toml("staging");
    assert_eq!(defaults, toml::Value::Table(toml::map::Map::new()));
}

#[test]
fn deep_merge_tables() {
    let mut base: toml::Value = toml::from_str(
        r#"
            [server]
            port = 3000
            host = "127.0.0.1"
            [database]
            pool_size = 10
            "#,
    )
    .unwrap();

    let overlay: toml::Value = toml::from_str(
        r#"
            [server]
            port = 8080
            [database]
            url = "postgres://localhost/test"
            "#,
    )
    .unwrap();

    deep_merge(&mut base, overlay);

    // Overlay value wins
    assert_eq!(base["server"]["port"], toml::Value::Integer(8080));
    // Base value preserved when not in overlay
    assert_eq!(
        base["server"]["host"],
        toml::Value::String("127.0.0.1".into())
    );
    // New key from overlay added
    assert_eq!(
        base["database"]["url"],
        toml::Value::String("postgres://localhost/test".into())
    );
    // Base key preserved
    assert_eq!(base["database"]["pool_size"], toml::Value::Integer(10));
}

#[test]
fn profile_toml_overrides_base_toml() {
    let dir = tempfile::tempdir().unwrap();
    let base_path = dir.path().join("autumn.toml");
    let dev_path = dir.path().join("autumn-dev.toml");

    std::fs::write(
        &base_path,
        r"
            [server]
            port = 3000
            [database]
            pool_size = 10
            ",
    )
    .unwrap();

    std::fs::write(
        &dev_path,
        r#"
            [database]
            url = "postgres://localhost/myapp_dev"
            "#,
    )
    .unwrap();

    let mut merged = toml::Value::Table(toml::map::Map::new());
    let base = load_raw_toml(&base_path).unwrap().unwrap();
    deep_merge(&mut merged, base);
    let profile = load_raw_toml(&dev_path).unwrap().unwrap();
    deep_merge(&mut merged, profile);

    let toml_str = toml::to_string(&merged).unwrap();
    let config: AutumnConfig = toml::from_str(&toml_str).unwrap();

    assert_eq!(config.server.port, 3000); // from base
    assert_eq!(config.database.pool_size, 10); // from base, preserved
    assert_eq!(
        config.database.url.as_deref(),
        Some("postgres://localhost/myapp_dev")
    ); // from profile
}

#[test]
fn inline_profile_section_overrides_base_toml() {
    let mut merged = toml::Value::Table(toml::map::Map::new());
    let base: toml::Value = toml::from_str(
        r#"
            [server]
            port = 3000

            [log]
            level = "info"

            [profile.dev.log]
            level = "debug"
            "#,
    )
    .unwrap();

    deep_merge(&mut merged, base.clone());
    let inline = profile_section_from_base_toml(&base, "dev").unwrap();
    deep_merge(&mut merged, inline);

    let toml_str = toml::to_string(&merged).unwrap();
    let config: AutumnConfig = toml::from_str(&toml_str).unwrap();
    assert_eq!(config.server.port, 3000);
    assert_eq!(config.log.level, "debug");
}

#[test]
fn levenshtein_basic() {
    assert_eq!(levenshtein("dev", "dev"), 0);
    assert_eq!(levenshtein("dev", "dve"), 2); // swap = 2 edits (del + ins)
    assert_eq!(levenshtein("prod", "prodd"), 1);
    assert_eq!(levenshtein("prod", "prd"), 1);
    assert_eq!(levenshtein("staging", "dev"), 7);
}

#[test]
fn env_override_health_detailed() {
    let env = MockEnv::new().with("AUTUMN_HEALTH__DETAILED", "true");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert!(config.health.detailed);
}

#[test]
fn env_overrides_health_dependency_checks() {
    let env = MockEnv::new()
        .with("AUTUMN_HEALTH__CACHE_TTL_MS", "250")
        .with("AUTUMN_HEALTH__PING_TIMEOUT_MS", "750")
        .with("AUTUMN_HEALTH__DB_READINESS", "false")
        .with("AUTUMN_HEALTH__REDIS_READINESS", "true");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(
        config.health.cache_ttl(),
        std::time::Duration::from_millis(250)
    );
    assert_eq!(
        config.health.ping_timeout(),
        std::time::Duration::from_millis(750)
    );
    assert!(!config.health.db_readiness);
    assert!(config.health.redis_readiness);
}

#[test]
fn health_dependency_checks_parse_from_toml() {
    let config: AutumnConfig =
        toml::from_str("[health]\ncache_ttl_ms = 0\nping_timeout_ms = 300\ndb_readiness = false\n")
            .expect("valid toml");
    assert_eq!(config.health.cache_ttl_ms, 0);
    assert_eq!(config.health.ping_timeout_ms, 300);
    assert!(!config.health.db_readiness);
    assert!(!config.health.redis_readiness);
}

#[test]
fn zero_ping_timeout_is_rejected() {
    let mut config = AutumnConfig::default();
    config.health.ping_timeout_ms = 0;
    let error = config.validate().expect_err("zero ping timeout");
    assert!(
        error.to_string().contains("health.ping_timeout_ms"),
        "{error}"
    );
}

#[test]
fn profile_name_accessor() {
    let mut config = AutumnConfig::default();
    assert!(config.profile_name().is_none());

    config.profile = Some("dev".to_owned());
    assert_eq!(config.profile_name(), Some("dev"));
}

// ── Mutant-hunting tests ────────────────────────────────────

#[test]
fn find_config_file_falls_back_to_cwd() {
    let env = MockEnv::new();
    let path = find_config_file_named("autumn.toml", &env);
    assert_eq!(path, PathBuf::from("autumn.toml"));
}

#[test]
fn find_config_file_uses_manifest_dir_when_file_exists() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("autumn.toml");
    std::fs::write(&config_path, "").unwrap();

    let env = MockEnv::new().with("AUTUMN_MANIFEST_DIR", dir.path().to_str().unwrap());
    let path = find_config_file_named("autumn.toml", &env);
    assert_eq!(path, config_path);
}

#[test]
fn find_config_file_falls_back_when_manifest_dir_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let env = MockEnv::new().with("AUTUMN_MANIFEST_DIR", dir.path().to_str().unwrap());
    let path = find_config_file_named("nonexistent.toml", &env);
    assert_eq!(path, PathBuf::from("nonexistent.toml"));
}

#[test]
fn resolve_profile_cli_flag_exact_match() {
    // The result depends on the test harness's CLI args, which cannot be
    // injected, so this only checks the call does not panic.
    let env = MockEnv::new();
    let profile = resolve_profile(&env);
    drop(profile);
}

#[test]
fn deep_merge_non_table_overlay_replaces_base() {
    // Merging happens only when both sides are tables, so a non-table overlay
    // leaves a table base unchanged.
    let mut base: toml::Value = toml::from_str("[server]\nport = 3000\n").unwrap();
    let overlay = toml::Value::String("not_a_table".into());

    deep_merge(&mut base, overlay);
    assert!(base.is_table());
    assert_eq!(base["server"]["port"], toml::Value::Integer(3000));
}

#[test]
fn deep_merge_when_base_not_table() {
    let mut base = toml::Value::String("original".into());
    let overlay: toml::Value = toml::from_str("[server]\nport = 3000\n").unwrap();

    deep_merge(&mut base, overlay);
    assert_eq!(base, toml::Value::String("original".into()));
}

#[test]
fn suggest_profile_close_match() {
    assert_eq!(suggest_profile("dve"), Some("dev"));
}

#[test]
fn suggest_profile_no_match_when_distant() {
    assert_eq!(suggest_profile("xyz"), None);
}

#[test]
fn suggest_profile_exact_known_profile() {
    assert_eq!(suggest_profile("dev"), Some("dev"));
    assert_eq!(suggest_profile("prod"), Some("prod"));
}

#[test]
fn suggest_profile_prd() {
    assert_eq!(suggest_profile("prd"), Some("prod"));
}

#[test]
fn warn_profile_typo_runs_without_panic() {
    warn_profile_typo("dve");
    warn_profile_typo("xyz");
}

#[test]
fn should_warn_missing_profile_file_custom_without_inline() {
    assert!(should_warn_missing_profile_file("staging", false));
}

#[test]
fn should_not_warn_missing_profile_file_custom_with_inline() {
    assert!(!should_warn_missing_profile_file("staging", true));
}

#[test]
fn should_not_warn_missing_profile_file_dev_or_prod() {
    assert!(!should_warn_missing_profile_file("dev", false));
    assert!(!should_warn_missing_profile_file("prod", false));
}

#[test]
fn levenshtein_threshold_in_warn_profile_typo() {
    assert!(levenshtein("dve", "dev") <= 2);
    assert!(levenshtein("xyz", "dev") > 2);
    assert!(levenshtein("xyz", "prod") > 2);
}

#[test]
fn env_override_cors_allowed_origins() {
    let env = MockEnv::new().with(
        "AUTUMN_CORS__ALLOWED_ORIGINS",
        "https://a.com, https://b.com",
    );
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(
        config.cors.allowed_origins,
        vec!["https://a.com", "https://b.com"]
    );
}

#[test]
fn env_override_cors_allow_credentials() {
    let env = MockEnv::new().with("AUTUMN_CORS__ALLOW_CREDENTIALS", "true");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert!(config.cors.allow_credentials);
}

#[test]
fn env_override_cors_max_age() {
    let env = MockEnv::new().with("AUTUMN_CORS__MAX_AGE_SECS", "3600");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.cors.max_age_secs, 3600);
}

#[test]
fn cors_validate_rejects_wildcard_with_credentials() {
    let mut config = AutumnConfig::default();
    config.cors.allowed_origins = vec!["*".to_owned()];
    config.cors.allow_credentials = true;

    let result = config.validate();
    match result {
        Err(ConfigError::Validation(msg)) => {
            assert!(
                msg.contains("allow_credentials") && msg.contains('*'),
                "message should mention credentials and wildcard, got: {msg}"
            );
        }
        other => panic!("expected ConfigError::Validation, got {other:?}"),
    }
}

#[test]
fn cors_validate_accepts_wildcard_without_credentials() {
    let mut config = AutumnConfig::default();
    config.cors.allowed_origins = vec!["*".to_owned()];
    config.cors.allow_credentials = false;
    assert!(config.validate().is_ok());
}

#[test]
fn cors_validate_accepts_explicit_origins_with_credentials() {
    let mut config = AutumnConfig::default();
    config.cors.allowed_origins = vec!["https://app.example.com".to_owned()];
    config.cors.allow_credentials = true;
    assert!(config.validate().is_ok());
}

#[test]
fn load_uses_profile_layering() {
    // Catches a `load` that returns `Ok(Default::default())`.
    let env = MockEnv::new().with("AUTUMN_PROFILE", "dev");

    let config = AutumnConfig::load_with_env(&env).unwrap();
    assert_eq!(config.profile.as_deref(), Some("dev"));
    assert_eq!(config.log.level, "debug"); // dev default
    assert_eq!(config.log.format, LogFormat::Pretty); // dev default
    assert!(config.health.detailed); // dev default
}

#[test]
fn load_custom_profile_without_toml_warns() {
    // A profile other than dev/prod with no autumn-{profile}.toml takes the
    // warn_profile_typo branch.
    let env = MockEnv::new().with("AUTUMN_PROFILE", "staging");

    let config = AutumnConfig::load_with_env(&env).unwrap();
    assert_eq!(config.profile.as_deref(), Some("staging"));
    // staging has no smart defaults.
    assert_eq!(config.server.port, 3000);
    assert_eq!(config.log.level, "info");
}

#[test]
fn load_dev_profile_no_profile_toml_no_warn() {
    // dev/prod without their profile TOML do not trigger warn_profile_typo.
    let env = MockEnv::new().with("AUTUMN_PROFILE", "dev");

    let config = AutumnConfig::load_with_env(&env).unwrap();
    assert_eq!(config.profile.as_deref(), Some("dev"));
}

#[test]
fn load_custom_profile_uses_inline_profile_without_legacy_file() {
    let dir = tempfile::tempdir().unwrap();
    let base_path = dir.path().join("autumn.toml");
    std::fs::write(
        &base_path,
        r"
            [server]
            port = 3000

            [profile.staging.server]
            port = 4100
            ",
    )
    .unwrap();

    let env = MockEnv::new()
        .with("AUTUMN_ENV", "staging")
        .with("AUTUMN_MANIFEST_DIR", dir.path().to_str().unwrap());

    let config = AutumnConfig::load_with_env(&env).unwrap();
    assert_eq!(config.profile.as_deref(), Some("staging"));
    assert_eq!(config.server.port, 4100);
}

#[test]
fn load_production_profile_reads_inline_profile_production_section() {
    let dir = tempfile::tempdir().unwrap();
    let base_path = dir.path().join("autumn.toml");
    std::fs::write(
        &base_path,
        r"
            [profile.production.server]
            port = 4200
            ",
    )
    .unwrap();

    let env = MockEnv::new()
        .with("AUTUMN_ENV", "production")
        .with("AUTUMN_MANIFEST_DIR", dir.path().to_str().unwrap());

    let config = AutumnConfig::load_with_env(&env).unwrap();
    assert_eq!(config.profile.as_deref(), Some("prod"));
    assert_eq!(config.server.port, 4200);
}

#[test]
fn load_production_profile_reads_legacy_autumn_production_toml() {
    let dir = tempfile::tempdir().unwrap();
    let production_path = dir.path().join("autumn-production.toml");
    std::fs::write(
        &production_path,
        r"
            [server]
            port = 4300
            ",
    )
    .unwrap();

    let env = MockEnv::new()
        .with("AUTUMN_ENV", "production")
        .with("AUTUMN_MANIFEST_DIR", dir.path().to_str().unwrap());

    let config = AutumnConfig::load_with_env(&env).unwrap();
    assert_eq!(config.profile.as_deref(), Some("prod"));
    assert_eq!(config.server.port, 4300);
}

#[test]
fn load_prod_prefers_autumn_prod_toml_before_production_alias() {
    let dir = tempfile::tempdir().unwrap();
    let prod_path = dir.path().join("autumn-prod.toml");
    let production_path = dir.path().join("autumn-production.toml");

    std::fs::write(
        &prod_path,
        r"
            [server]
            port = 4400
            ",
    )
    .unwrap();
    // Never read: `autumn-prod.toml` is chosen first.
    std::fs::write(&production_path, "[server\nport = 4500").unwrap();

    let env = MockEnv::new()
        .with("AUTUMN_ENV", "prod")
        .with("AUTUMN_MANIFEST_DIR", dir.path().to_str().unwrap());

    let config = AutumnConfig::load_with_env(&env).unwrap();
    assert_eq!(config.profile.as_deref(), Some("prod"));
    assert_eq!(config.server.port, 4400);
}

#[test]
fn load_production_prefers_autumn_production_toml_before_prod_alias() {
    let dir = tempfile::tempdir().unwrap();
    let prod_path = dir.path().join("autumn-prod.toml");
    let production_path = dir.path().join("autumn-production.toml");

    std::fs::write(
        &production_path,
        r"
            [server]
            port = 4500
            ",
    )
    .unwrap();
    // Never read: `autumn-production.toml` is chosen first.
    std::fs::write(&prod_path, "[server\nport = 4400").unwrap();

    let env = MockEnv::new()
        .with("AUTUMN_ENV", "production")
        .with("AUTUMN_MANIFEST_DIR", dir.path().to_str().unwrap());

    let config = AutumnConfig::load_with_env(&env).unwrap();
    assert_eq!(config.profile.as_deref(), Some("prod"));
    assert_eq!(config.server.port, 4500);
}

#[test]
fn load_from_io_error_is_not_swallowed() {
    // Reading a directory is an IO error other than NotFound on every platform.
    let dir = tempfile::tempdir().unwrap();
    let result = AutumnConfig::load_from(dir.path());
    assert!(result.is_err());
}

#[test]
fn load_raw_toml_missing_file_returns_none() {
    let result = load_raw_toml(Path::new("this_file_does_not_exist_12345.toml")).unwrap();
    assert!(result.is_none());
}

#[test]
fn load_raw_toml_directory_returns_io_error() {
    // Reading a directory is an IO error other than NotFound, so it must not
    // map to Ok(None).
    let dir = tempfile::tempdir().unwrap();
    let result = load_raw_toml(dir.path());
    assert!(result.is_err());
}

#[test]
fn load_raw_toml_valid_file_returns_some() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.toml");
    std::fs::write(&path, "[server]\nport = 3000\n").unwrap();
    let result = load_raw_toml(&path).unwrap();
    assert!(result.is_some());
    assert_eq!(
        result.unwrap()["server"]["port"],
        toml::Value::Integer(3000)
    );
}

#[test]
fn env_override_log_format_auto() {
    let env = MockEnv::new().with("AUTUMN_LOG__FORMAT", "Auto");
    let mut config = AutumnConfig::default();
    config.log.format = LogFormat::Json;
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.log.format, LogFormat::Auto);
}

#[test]
fn env_override_health_detailed_false() {
    let env = MockEnv::new().with("AUTUMN_HEALTH__DETAILED", "false");
    let mut config = AutumnConfig::default();
    config.health.detailed = true; // start true, override to false
    config.apply_env_overrides_with_env(&env);
    assert!(!config.health.detailed);
}

#[test]
fn env_override_health_detailed_zero() {
    let env = MockEnv::new().with("AUTUMN_HEALTH__DETAILED", "0");
    let mut config = AutumnConfig::default();
    config.health.detailed = true;
    config.apply_env_overrides_with_env(&env);
    assert!(!config.health.detailed);
}

#[test]
fn health_enabled_defaults_true() {
    assert!(HealthConfig::default().enabled);
}

#[test]
fn env_override_health_enabled_false() {
    let env = MockEnv::new().with("AUTUMN_HEALTH__ENABLED", "false");
    let mut config = AutumnConfig::default();
    assert!(config.health.enabled); // starts true (default)
    config.apply_env_overrides_with_env(&env);
    assert!(!config.health.enabled);
}

#[test]
fn cors_defaults() {
    let cors = CorsConfig::default();
    assert!(cors.allowed_origins.is_empty());
    assert_eq!(cors.allowed_methods.len(), 6);
    assert!(cors.allowed_methods.contains(&"GET".to_owned()));
    assert!(cors.allowed_headers.contains(&"Content-Type".to_owned()));
    assert!(!cors.allow_credentials);
    assert_eq!(cors.max_age_secs, 86400);
}

#[test]
fn cors_in_full_config_defaults() {
    let config = AutumnConfig::default();
    assert!(config.cors.allowed_origins.is_empty());
}

#[test]
fn actuator_defaults() {
    let config = ActuatorConfig::default();
    assert_eq!(config.prefix, "/actuator");
    assert!(!config.sensitive);
    // Independent of `sensitive`, so scraping works without exposing env/loggers.
    assert!(config.prometheus);
}

#[test]
fn actuator_prometheus_can_be_disabled_via_toml() {
    let toml = r"
            sensitive = false
            prometheus = false
        ";
    let config: ActuatorConfig = toml::from_str(toml).unwrap();
    assert!(!config.sensitive);
    assert!(!config.prometheus);
}

#[test]
fn actuator_prefix_in_full_config() {
    let config = AutumnConfig::default();
    assert_eq!(config.actuator.prefix, "/actuator");
}

#[test]
fn deep_merge_handles_deep_nesting() {
    let mut base = toml::Value::Table(toml::map::Map::new());
    let mut overlay = toml::Value::Table(toml::map::Map::new());

    let mut current_base = &mut base;
    let mut current_overlay = &mut overlay;

    for _ in 0..10_000 {
        if let toml::Value::Table(t) = current_base {
            t.insert("x".to_owned(), toml::Value::Table(toml::map::Map::new()));
            current_base = t.get_mut("x").unwrap();
        }
        if let toml::Value::Table(t) = current_overlay {
            t.insert("x".to_owned(), toml::Value::Table(toml::map::Map::new()));
            current_overlay = t.get_mut("x").unwrap();
        }
    }

    if let toml::Value::Table(t) = current_overlay {
        t.insert("y".to_owned(), toml::Value::Integer(42));
    }

    // Dropping a 10,000-deep table recurses, so this runs on a large stack and
    // leaks `base` rather than dropping it.
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(move || {
            deep_merge(&mut base, overlay);
            std::mem::forget(base);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn deep_merge_stops_at_max_depth() {
    let mut base = toml::Value::Table(toml::map::Map::new());
    let mut overlay = toml::Value::Table(toml::map::Map::new());

    let mut current_base = &mut base;
    let mut current_overlay = &mut overlay;

    for _ in 0..=MAX_MERGE_DEPTH {
        if let toml::Value::Table(t) = current_base {
            t.insert("x".to_owned(), toml::Value::Table(toml::map::Map::new()));
            current_base = t.get_mut("x").unwrap();
        }
        if let toml::Value::Table(t) = current_overlay {
            t.insert("x".to_owned(), toml::Value::Table(toml::map::Map::new()));
            current_overlay = t.get_mut("x").unwrap();
        }
    }

    if let toml::Value::Table(t) = current_overlay {
        t.insert("deep_value".to_owned(), toml::Value::Integer(123));
    }

    deep_merge(&mut base, overlay);

    let mut current_base_check = &base;
    for _ in 0..=MAX_MERGE_DEPTH {
        if let toml::Value::Table(t) = current_base_check {
            current_base_check = t.get("x").unwrap();
        }
    }

    if let toml::Value::Table(t) = current_base_check {
        assert!(
            !t.contains_key("deep_value"),
            "Value beyond MAX_MERGE_DEPTH should not be merged"
        );
    } else {
        panic!("Expected a table");
    }
}

// ── AUTUMN_SECURITY__FORBIDDEN_RESPONSE / __ALLOW_UNAUTHORIZED_REPOSITORY_API ──

#[test]
fn env_override_forbidden_response_403() {
    let env = MockEnv::new().with("AUTUMN_SECURITY__FORBIDDEN_RESPONSE", "403");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(
        config.security.forbidden_response,
        crate::authorization::ForbiddenResponse::Forbidden403
    );
}

#[test]
fn env_override_forbidden_response_404() {
    let env = MockEnv::new().with("AUTUMN_SECURITY__FORBIDDEN_RESPONSE", "404");
    let mut config = AutumnConfig::default();
    config.security.forbidden_response = crate::authorization::ForbiddenResponse::Forbidden403;
    config.apply_env_overrides_with_env(&env);
    assert_eq!(
        config.security.forbidden_response,
        crate::authorization::ForbiddenResponse::NotFound404
    );
}

#[test]
fn env_override_forbidden_response_invalid_keeps_existing() {
    let env = MockEnv::new().with("AUTUMN_SECURITY__FORBIDDEN_RESPONSE", "418");
    let mut config = AutumnConfig::default();
    config.security.forbidden_response = crate::authorization::ForbiddenResponse::Forbidden403;
    config.apply_env_overrides_with_env(&env);
    assert_eq!(
        config.security.forbidden_response,
        crate::authorization::ForbiddenResponse::Forbidden403
    );
}

#[test]
fn env_override_allow_unauthorized_repository_api() {
    let env = MockEnv::new().with("AUTUMN_SECURITY__ALLOW_UNAUTHORIZED_REPOSITORY_API", "true");
    let mut config = AutumnConfig::default();
    assert!(!config.security.allow_unauthorized_repository_api);
    config.apply_env_overrides_with_env(&env);
    assert!(config.security.allow_unauthorized_repository_api);
}

#[test]
fn env_override_allow_unauthorized_repository_api_false_overrides_toml_true() {
    let env = MockEnv::new().with(
        "AUTUMN_SECURITY__ALLOW_UNAUTHORIZED_REPOSITORY_API",
        "false",
    );
    let mut config = AutumnConfig::default();
    config.security.allow_unauthorized_repository_api = true;
    config.apply_env_overrides_with_env(&env);
    assert!(!config.security.allow_unauthorized_repository_api);
}

#[test]
fn env_override_csrf_token_scan_bytes() {
    let env = MockEnv::new().with("AUTUMN_SECURITY__CSRF__TOKEN_SCAN_BYTES", "8388608");
    let mut config = AutumnConfig::default();
    assert_eq!(config.security.csrf.token_scan_bytes, 2 * 1024 * 1024);
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.security.csrf.token_scan_bytes, 8_388_608);
}

#[test]
fn env_override_csrf_token_scan_bytes_invalid_is_ignored() {
    let env = MockEnv::new().with("AUTUMN_SECURITY__CSRF__TOKEN_SCAN_BYTES", "not-a-number");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.security.csrf.token_scan_bytes, 2 * 1024 * 1024);
}

// ── [openapi] config section tests ─────────────────────────────────────

#[test]
fn openapi_runtime_config_defaults_enabled() {
    let config = AutumnConfig::default();
    assert!(
        config.openapi_runtime.enabled,
        "[openapi] must default to enabled = true"
    );
    assert_eq!(
        config.openapi_runtime.path, "/openapi.json",
        "[openapi] must default to path = \"/openapi.json\""
    );
}

#[test]
fn openapi_runtime_config_can_be_disabled_via_toml() {
    let toml_str = "
[openapi]
enabled = false
";
    let config: AutumnConfig = toml::from_str(toml_str).unwrap();
    assert!(
        !config.openapi_runtime.enabled,
        "[openapi] enabled = false must deserialize correctly"
    );
}

#[test]
fn openapi_runtime_config_path_can_be_customized() {
    let toml_str = r#"
[openapi]
path = "/api-spec.json"
"#;
    let config: AutumnConfig = toml::from_str(toml_str).unwrap();
    assert_eq!(
        config.openapi_runtime.path, "/api-spec.json",
        "[openapi] path must deserialize correctly"
    );
}

#[test]
fn cache_env_overrides_fields() {
    let env = MockEnv::new()
        .with("AUTUMN_CACHE__BACKEND", "redis")
        .with("AUTUMN_CACHE__REDIS__URL", "redis://cache:6379/1")
        .with("AUTUMN_CACHE__REDIS__KEY_PREFIX", "myapp:cache");
    let mut config = AutumnConfig::default();

    config.apply_env_overrides_with_env(&env);

    assert!(config.cache.is_redis(), "backend should be redis");
    assert_eq!(
        config.cache.redis.url.as_deref(),
        Some("redis://cache:6379/1")
    );
    assert_eq!(config.cache.redis.key_prefix, "myapp:cache");
}

#[test]
fn cache_backend_from_env_value_invalid_is_none() {
    assert!(CacheBackend::from_env_value("postgres").is_none());
    assert!(CacheBackend::from_env_value("").is_none());
}

#[test]
fn scheduler_validate_rejects_zero_lease_ttl() {
    let cfg = SchedulerConfig {
        lease_ttl_secs: 0,
        ..SchedulerConfig::default()
    };
    assert!(cfg.validate().is_err(), "zero lease_ttl_secs must fail");
}

#[test]
fn scheduler_validate_rejects_empty_key_prefix() {
    let cfg = SchedulerConfig {
        key_prefix: "   ".to_owned(),
        ..SchedulerConfig::default()
    };
    assert!(cfg.validate().is_err(), "blank key_prefix must fail");
}

#[test]
fn scheduler_validate_ok_with_defaults() {
    assert!(SchedulerConfig::default().validate().is_ok());
}

#[test]
fn scheduler_resolved_replica_id_uses_explicit_value() {
    let cfg = SchedulerConfig {
        replica_id: Some("my-pod".to_owned()),
        ..SchedulerConfig::default()
    };
    assert_eq!(cfg.resolved_replica_id(), "my-pod");
}

#[test]
fn scheduler_resolved_replica_id_falls_back_to_pid() {
    let cfg = SchedulerConfig {
        replica_id: None,
        ..SchedulerConfig::default()
    };
    // FLY_MACHINE_ID and HOSTNAME may or may not be set in CI.
    assert!(!cfg.resolved_replica_id().is_empty());
}

#[cfg(feature = "mail")]
#[test]
fn mail_allow_in_process_deliver_later_in_production_is_overridable_via_env() {
    let env = MockEnv::new()
        .with(
            "AUTUMN_MAIL__ALLOW_IN_PROCESS_DELIVER_LATER_IN_PRODUCTION",
            "true",
        )
        .with("AUTUMN_MAIL__TRANSPORT", "smtp")
        .with("AUTUMN_MAIL__SMTP__HOST", "smtp.example.com");

    let mut config = AutumnConfig::default();
    config.apply_mail_env_overrides_with_env(&EnvOverrides::new(&env));

    assert!(
        config.mail.allow_in_process_deliver_later_in_production,
        "env var should set allow_in_process_deliver_later_in_production"
    );
}

#[cfg(feature = "mail")]
#[test]
fn mail_allow_in_process_deliver_later_in_production_defaults_false() {
    let env = MockEnv::new();
    let mut config = AutumnConfig::default();
    config.apply_mail_env_overrides_with_env(&EnvOverrides::new(&env));

    assert!(
        !config.mail.allow_in_process_deliver_later_in_production,
        "flag should default to false when env var is not set"
    );
}

#[cfg(feature = "mail")]
#[test]
fn mail_inline_css_is_overridable_via_env() {
    let env = MockEnv::new().with("AUTUMN_MAIL__INLINE_CSS", "true");

    let mut config = AutumnConfig::default();
    config.apply_mail_env_overrides_with_env(&EnvOverrides::new(&env));

    assert!(
        config.mail.inline_css,
        "AUTUMN_MAIL__INLINE_CSS=true should enable inline_css"
    );
}

#[cfg(feature = "mail")]
#[test]
fn mail_inline_css_defaults_false() {
    let env = MockEnv::new();
    let mut config = AutumnConfig::default();
    config.apply_mail_env_overrides_with_env(&EnvOverrides::new(&env));

    assert!(
        !config.mail.inline_css,
        "inline_css should default to false when env var is not set"
    );
}

// ── credentials integration ───────────────────────────────────────────

#[test]
fn config_credentials_empty_when_no_directory() {
    let env = MockEnv::new();
    let config = AutumnConfig::load_with_env(&env).unwrap();
    assert!(
        config.credentials().is_empty(),
        "existing apps without config/credentials/ must boot with an empty credentials store"
    );
}

#[test]
fn config_has_credentials_accessor() {
    let config = AutumnConfig::default();
    let _store = config.credentials();
}

#[test]
fn config_credentials_loaded_when_file_present() {
    use crate::credentials::{MasterKey, encrypt};
    use tempfile::TempDir;

    let tmp = TempDir::new().unwrap();
    let key = MasterKey::generate();
    let ct = encrypt(&key, b"stripe_key = \"sk_test_xyz\"\n");
    std::fs::create_dir_all(tmp.path().join("config/credentials")).unwrap();
    std::fs::write(tmp.path().join("config/credentials/dev.toml.enc"), &ct).unwrap();

    let env = MockEnv::new()
        .with("AUTUMN_MASTER_KEY", &key.to_hex())
        .with("AUTUMN_MANIFEST_DIR", tmp.path().to_str().unwrap());
    let config = AutumnConfig::load_with_env(&env).unwrap();
    let val: Option<String> = config.credentials().get("stripe_key");
    assert_eq!(val.as_deref(), Some("sk_test_xyz"));
}

#[cfg(feature = "oauth2")]
#[test]
fn config_resolves_oauth_credentials_by_convention() {
    use crate::credentials::{MasterKey, encrypt};
    use tempfile::TempDir;

    let tmp = TempDir::new().unwrap();
    let key = MasterKey::generate();
    let ct = encrypt(
            &key,
            b"oauth2_github_client_id = \"git-id-123\"\noauth2_github_client_secret = \"git-secret-456\"\n",
        );
    std::fs::create_dir_all(tmp.path().join("config/credentials")).unwrap();
    std::fs::write(tmp.path().join("config/credentials/dev.toml.enc"), &ct).unwrap();

    // The blank provider values are filled in from the credentials file.
    std::fs::create_dir_all(tmp.path().join("config")).unwrap();
    let config_toml = r#"
[auth.oauth2.github]
client_id = ""
client_secret = ""
authorize_url = "https://github.com/login/oauth/authorize"
token_url = "https://github.com/login/oauth/access_token"
redirect_uri = "http://localhost:3000/auth/github/callback"
"#;
    std::fs::write(tmp.path().join("autumn.toml"), config_toml).unwrap();

    let env = MockEnv::new()
        .with("AUTUMN_MASTER_KEY", &key.to_hex())
        .with("AUTUMN_MANIFEST_DIR", tmp.path().to_str().unwrap());
    let config = AutumnConfig::load_with_env(&env).unwrap();
    let github = config.auth.oauth2.providers.get("github").unwrap();
    assert_eq!(github.client_id, "git-id-123");
    assert_eq!(github.client_secret, "git-secret-456");
}

#[test]
fn config_fails_with_credentials_error_when_key_is_invalid() {
    use crate::credentials::encrypt;
    use tempfile::TempDir;

    let tmp = TempDir::new().unwrap();
    // The master key has the right length but is not hex.
    let bogus_key = "zz".repeat(32); // 64 chars but not valid hex
    let ct = encrypt(&crate::credentials::MasterKey::generate(), b"x = \"y\"\n");
    std::fs::create_dir_all(tmp.path().join("config/credentials")).unwrap();
    std::fs::write(tmp.path().join("config/credentials/dev.toml.enc"), &ct).unwrap();

    let env = MockEnv::new()
        .with("AUTUMN_MASTER_KEY", &bogus_key)
        .with("AUTUMN_MANIFEST_DIR", tmp.path().to_str().unwrap());
    let err = AutumnConfig::load_with_env(&env).unwrap_err();
    assert!(
        matches!(err, ConfigError::Credentials(_)),
        "bad master key should produce ConfigError::Credentials, got {err:?}"
    );
}

#[test]
fn test_parse_duration_str() {
    assert_eq!(
        parse_duration_str("500ms").unwrap(),
        std::time::Duration::from_millis(500)
    );
    assert_eq!(
        parse_duration_str("5s").unwrap(),
        std::time::Duration::from_secs(5)
    );
    assert_eq!(
        parse_duration_str("2m").unwrap(),
        std::time::Duration::from_secs(120)
    );
    assert_eq!(
        parse_duration_str("1h").unwrap(),
        std::time::Duration::from_secs(3600)
    );
    assert_eq!(
        parse_duration_str("1000").unwrap(),
        std::time::Duration::from_secs(1)
    );
    assert_eq!(
        parse_duration_str("30d").unwrap(),
        std::time::Duration::from_hours(30 * 24)
    );
    assert!(parse_duration_str("1x").is_err());
    assert!(parse_duration_str(&format!("{}d", u64::MAX)).is_err());
    assert!(parse_duration_str("abc").is_err());
    assert!(parse_duration_str("").is_err());
}

#[test]
fn test_database_config_duration_deserialization() {
    #[derive(Debug, Deserialize)]
    struct TestConfig {
        #[serde(deserialize_with = "deserialize_option_duration", default)]
        timeout: Option<std::time::Duration>,
        #[serde(deserialize_with = "deserialize_duration")]
        threshold: std::time::Duration,
    }

    let toml_str = r#"
            timeout = "2s"
            threshold = "100ms"
        "#;
    let parsed: TestConfig = toml::from_str(toml_str).unwrap();
    assert_eq!(parsed.timeout, Some(std::time::Duration::from_secs(2)));
    assert_eq!(parsed.threshold, std::time::Duration::from_millis(100));

    let toml_str_null = r#"
            threshold = "500"
        "#;
    let parsed_null: TestConfig = toml::from_str(toml_str_null).unwrap();
    assert_eq!(parsed_null.timeout, None);
    assert_eq!(parsed_null.threshold, std::time::Duration::from_millis(500));
}

// ── RequestTimeoutsConfig ──────────────────────────────────────────────

#[test]
fn request_timeouts_config_defaults_to_none() {
    let config = RequestTimeoutsConfig::default();
    assert!(config.request_timeout_ms.is_none());
}

#[test]
fn server_config_timeouts_defaults_to_disabled() {
    let config = ServerConfig::default();
    assert!(config.timeouts.request_timeout_ms.is_none());
}

#[test]
fn request_timeouts_config_can_be_set_via_toml() {
    let toml_str = "request_timeout_ms = 5000";
    let config: RequestTimeoutsConfig = toml::from_str(toml_str).unwrap();
    assert_eq!(config.request_timeout_ms, Some(5000));
}

#[test]
fn server_config_timeouts_deserialize_nested() {
    let toml_str = r#"
            port = 3000
            host = "127.0.0.1"
            shutdown_timeout_secs = 30
            prestop_grace_secs = 5

            [timeouts]
            request_timeout_ms = 15000
        "#;
    let config: ServerConfig = toml::from_str(toml_str).unwrap();
    assert_eq!(config.timeouts.request_timeout_ms, Some(15_000));
}

#[test]
fn prod_drain_window_is_request_timeout_plus_margin() {
    let defaults = profile_defaults_as_toml("prod");
    let config: AutumnConfig = toml::from_str(&toml::to_string(&defaults).unwrap()).unwrap();
    let timeout_secs = config.server.timeouts.request_timeout_ms.unwrap() / 1000;
    assert_eq!(
        config.server.shutdown_timeout_secs,
        timeout_secs + DRAIN_MARGIN_SECS
    );
    assert!(config.server.drain_window_warning().is_none());
}

#[test]
fn drain_window_shorter_than_request_timeout_is_flagged() {
    let mut server = ServerConfig::default();
    server.timeouts.request_timeout_ms = Some(30_000);
    server.shutdown_timeout_secs = 30;
    let warning = server
        .drain_window_warning()
        .expect("30 s drain, 30 s timeout");
    assert!(warning.contains("35"), "names the safe value: {warning}");

    server.shutdown_timeout_secs = 35;
    assert!(server.drain_window_warning().is_none());

    server.timeouts.request_timeout_ms = Some(30_001);
    assert!(server.drain_window_warning().is_some(), "rounds up to 36 s");
    server.shutdown_timeout_secs = 36;
    assert!(server.drain_window_warning().is_none());

    server.timeouts.request_timeout_ms = None;
    server.shutdown_timeout_secs = 1;
    assert!(
        server.drain_window_warning().is_none(),
        "no timeout, no risk"
    );
}

#[test]
fn accept_deadline_header_is_off_by_default_and_configurable() {
    assert!(!RequestTimeoutsConfig::default().accept_deadline_header);
    let config: ServerConfig =
        toml::from_str("[timeouts]\naccept_deadline_header = true\n").unwrap();
    assert!(config.timeouts.accept_deadline_header);

    let env = MockEnv::new().with("AUTUMN_SERVER__TIMEOUTS__ACCEPT_DEADLINE_HEADER", "true");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert!(config.server.timeouts.accept_deadline_header);
}

#[cfg(feature = "http-client")]
#[test]
fn http_client_deadline_header_and_retry_budget_defaults() {
    let config = HttpClientConfig::default();
    assert!(config.send_deadline_header);
    let budget = &config.retry_budget;
    assert!(budget.enabled);
    assert_eq!(budget.capacity, 500);
    assert_eq!(budget.transient_cost, 14);
    assert_eq!(budget.throttling_cost, 5);
    assert!((budget.retry_ratio - 0.1).abs() < f64::EPSILON);
}

#[cfg(feature = "http-client")]
#[test]
fn http_client_retry_budget_rejects_bad_values() {
    let mut config = AutumnConfig::default();
    assert!(config.validate().is_ok());
    config.http.client.retry_budget.retry_ratio = 1.5;
    assert!(config.validate().is_err());
    config.http.client.retry_budget.retry_ratio = f64::NAN;
    assert!(config.validate().is_err());
    config.http.client.retry_budget.retry_ratio = 0.1;
    config.http.client.retry_budget.transient_cost = 0;
    assert!(config.validate().is_err());
}

#[cfg(feature = "http-client")]
#[test]
fn a_disabled_retry_budget_is_not_validated() {
    let mut config = AutumnConfig::default();
    config.http.client.retry_budget.enabled = false;
    config.http.client.retry_budget.transient_cost = 0;
    config.http.client.retry_budget.throttling_cost = 0;
    config.http.client.retry_budget.retry_ratio = 2.0;
    assert!(config.validate().is_ok(), "{:?}", config.validate());
}

#[cfg(feature = "http-client")]
#[test]
fn http_client_retry_budget_parses_from_toml() {
    let config: HttpConfig = toml::from_str(
        "[client]\nsend_deadline_header = false\n\
             [client.retry_budget]\nenabled = false\ncapacity = 50\nretry_ratio = 0.2\n",
    )
    .unwrap();
    assert!(!config.client.send_deadline_header);
    assert!(!config.client.retry_budget.enabled);
    assert_eq!(config.client.retry_budget.capacity, 50);
    assert_eq!(config.client.retry_budget.transient_cost, 14);
    assert!((config.client.retry_budget.retry_ratio - 0.2).abs() < f64::EPSILON);
}

#[test]
fn autumn_config_server_timeouts_roundtrip() {
    let mut config = AutumnConfig::default();
    config.server.timeouts.request_timeout_ms = Some(20_000);
    assert_eq!(config.server.timeouts.request_timeout_ms, Some(20_000));
}

#[test]
fn server_timeouts_env_var_override() {
    struct FakeEnv(std::collections::HashMap<String, String>);
    impl Env for FakeEnv {
        fn var(&self, key: &str) -> Result<String, std::env::VarError> {
            self.0
                .get(key)
                .cloned()
                .ok_or(std::env::VarError::NotPresent)
        }
    }

    let mut config = AutumnConfig::default();
    let env = FakeEnv(
        [(
            "AUTUMN_SERVER__TIMEOUTS__REQUEST_TIMEOUT_MS".to_owned(),
            "8000".to_owned(),
        )]
        .into(),
    );
    config.apply_server_env_overrides_with_env(&EnvOverrides::new(&env));
    assert_eq!(config.server.timeouts.request_timeout_ms, Some(8000));
}

#[test]
fn prod_profile_sets_request_timeout_30s() {
    let defaults = profile_defaults_as_toml("prod");
    let toml_str = toml::to_string(&defaults).unwrap();
    let config: AutumnConfig = toml::from_str(&toml_str).unwrap();
    assert_eq!(
        config.server.timeouts.request_timeout_ms,
        Some(30_000),
        "prod profile must enable the 30-second request timeout by default"
    );
}

#[test]
fn dev_profile_leaves_request_timeout_disabled() {
    let defaults = profile_defaults_as_toml("dev");
    let toml_str = toml::to_string(&defaults).unwrap();
    let config: AutumnConfig = toml::from_str(&toml_str).unwrap();
    assert!(
        config.server.timeouts.request_timeout_ms.is_none(),
        "dev profile must not enable a request timeout by default"
    );
}

// ── [server.http] (issue #3065) ────────────────────────────────

#[test]
fn server_http_defaults_are_unset() {
    assert_eq!(
        AutumnConfig::default().server.http,
        HttpServerConfig::default()
    );
    let dev: AutumnConfig =
        toml::from_str(&toml::to_string(&profile_defaults_as_toml("dev")).unwrap()).unwrap();
    assert_eq!(dev.server.http, HttpServerConfig::default());
}

#[test]
fn prod_profile_sets_safe_server_http_limits() {
    let prod: AutumnConfig =
        toml::from_str(&toml::to_string(&profile_defaults_as_toml("prod")).unwrap()).unwrap();
    let http = prod.server.http;
    assert_eq!(http.header_read_timeout_ms, Some(10_000));
    assert_eq!(http.keep_alive_timeout_ms, Some(75_000));
    assert_eq!(http.max_header_bytes, Some(65_536));
    assert_eq!(http.http2_max_concurrent_streams, Some(100));
    assert_eq!(http.max_connections, Some(10_000));
}

#[test]
fn server_http_parses_from_toml() {
    let config: AutumnConfig = toml::from_str(
        r"
            [server.http]
            header_read_timeout_ms = 500
            keep_alive_timeout_ms = 900
            max_header_bytes = 16384
            http2_max_concurrent_streams = 8
            max_connections = 3
        ",
    )
    .unwrap();
    assert_eq!(
        config.server.http,
        HttpServerConfig {
            header_read_timeout_ms: Some(500),
            keep_alive_timeout_ms: Some(900),
            max_header_bytes: Some(16_384),
            http2_max_concurrent_streams: Some(8),
            max_connections: Some(3),
        }
    );
}

// ── #3057: prod protections ────────────────────────────────────────────

/// Load `autumn.toml` (body `toml`) under `profile` with extra env vars.
fn load_3057(profile: &str, toml: &str, vars: &[(&str, &str)]) -> AutumnConfig {
    try_load_3057(profile, toml, vars).expect("config loads")
}

fn try_load_3057(
    profile: &str,
    toml: &str,
    vars: &[(&str, &str)],
) -> Result<AutumnConfig, ConfigError> {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("autumn.toml"), toml).unwrap();
    let mut env: HashMap<String, String> = vars
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    env.insert("AUTUMN_ENV".to_owned(), profile.to_owned());
    env.insert(
        "AUTUMN_MANIFEST_DIR".to_owned(),
        temp.path().to_str().unwrap().to_owned(),
    );
    AutumnConfig::load_with_env(&FakeEnv(env))
}

#[test]
fn prod_profile_enables_strict_config() {
    assert!(load_3057("prod", "", &[]).server.strict_config);
    assert!(!load_3057("dev", "", &[]).server.strict_config);
}

#[test]
fn prod_profile_rejects_misspelled_timeout_key() {
    let toml = "[database]\nstatment_timeout = \"5s\"\n";
    let err = try_load_3057("prod", toml, &[]).expect_err("typo must fail in prod");
    assert!(format!("{err:?}").contains("statment_timeout"), "{err:?}");
    assert!(try_load_3057("dev", toml, &[]).is_ok());
}

#[test]
fn prod_strict_config_opt_out() {
    let toml = "[server]\nstrict_config = false\n[database]\nstatment_timeout = \"5s\"\n";
    assert!(!load_3057("prod", toml, &[]).server.strict_config);
    let toml = "[database]\nstatment_timeout = \"5s\"\n";
    let env = [("AUTUMN_SERVER__STRICT_CONFIG", "false")];
    assert!(!load_3057("prod", toml, &env).server.strict_config);
}

#[cfg(not(feature = "sqlite"))]
#[test]
fn prod_profile_sets_database_timeouts() {
    let config = load_3057("prod", "", &[]);
    assert_eq!(
        config.database.statement_timeout,
        Some(std::time::Duration::from_secs(30))
    );
    assert_eq!(
        config.database.idle_in_transaction_timeout,
        Some(std::time::Duration::from_secs(60))
    );
}

/// `SQLite` cannot enforce these timeouts and refuses to boot with one set.
#[cfg(feature = "sqlite")]
#[test]
fn prod_profile_leaves_database_timeouts_off_on_sqlite() {
    let config = load_3057("prod", "", &[]);
    assert_eq!(config.database.statement_timeout, None);
    assert_eq!(config.database.idle_in_transaction_timeout, None);
}

#[test]
fn dev_profile_leaves_database_timeouts_off() {
    let config = load_3057("dev", "", &[]);
    assert_eq!(config.database.statement_timeout, None);
    assert_eq!(config.database.idle_in_transaction_timeout, None);
}

#[test]
fn prod_database_timeouts_opt_out_via_toml() {
    let toml = "[database]\nstatement_timeout = \"0s\"\nidle_in_transaction_timeout = \"0s\"\n";
    let config = load_3057("prod", toml, &[]);
    assert_eq!(
        config.database.statement_timeout,
        Some(std::time::Duration::ZERO)
    );
    assert_eq!(
        config.database.idle_in_transaction_timeout,
        Some(std::time::Duration::ZERO)
    );
}

#[test]
fn server_http_env_overrides() {
    let env = MockEnv::new()
        .with("AUTUMN_SERVER__HTTP__HEADER_READ_TIMEOUT_MS", "1500")
        .with("AUTUMN_SERVER__HTTP__KEEP_ALIVE_TIMEOUT_MS", "2500")
        .with("AUTUMN_SERVER__HTTP__MAX_HEADER_BYTES", "9000")
        .with("AUTUMN_SERVER__HTTP__HTTP2_MAX_CONCURRENT_STREAMS", "7")
        .with("AUTUMN_SERVER__HTTP__MAX_CONNECTIONS", "42");
    let mut config = AutumnConfig::default();
    config.apply_server_env_overrides_with_env(&EnvOverrides::new(&env));
    assert_eq!(config.server.http.header_read_timeout_ms, Some(1500));
    assert_eq!(config.server.http.keep_alive_timeout_ms, Some(2500));
    assert_eq!(config.server.http.max_header_bytes, Some(9000));
    assert_eq!(config.server.http.http2_max_concurrent_streams, Some(7));
    assert_eq!(config.server.http.max_connections, Some(42));
}

#[test]
fn server_http_rejects_unusable_values() {
    let mut config = AutumnConfig::default();
    config.server.http.max_header_bytes = Some(1024);
    let err = config.validate().unwrap_err().to_string();
    assert!(err.contains("server.http.max_header_bytes"), "{err}");

    let mut config = AutumnConfig::default();
    config.server.http.http2_max_concurrent_streams = Some(0);
    let err = config.validate().unwrap_err().to_string();
    assert!(err.contains("http2_max_concurrent_streams"), "{err}");

    let mut config = AutumnConfig::default();
    config.server.http.max_connections = Some(usize::MAX);
    let err = config.validate().unwrap_err().to_string();
    assert!(err.contains("server.http.max_connections"), "{err}");

    let mut config = AutumnConfig::default();
    config.server.http.max_header_bytes = Some(HttpServerConfig::MIN_HEADER_BYTES);
    config.server.http.max_connections = Some(HttpServerConfig::MAX_CONNECTIONS);
    config.validate().unwrap();
}

// ── [realtime] (issue #3065) ───────────────────────────────────

#[test]
fn realtime_defaults_are_unset_outside_prod() {
    assert_eq!(AutumnConfig::default().realtime, RealtimeConfig::default());
    let dev: AutumnConfig =
        toml::from_str(&toml::to_string(&profile_defaults_as_toml("dev")).unwrap()).unwrap();
    assert_eq!(dev.realtime, RealtimeConfig::default());
}

#[test]
fn prod_profile_sets_safe_realtime_limits() {
    let prod: AutumnConfig =
        toml::from_str(&toml::to_string(&profile_defaults_as_toml("prod")).unwrap()).unwrap();
    assert_eq!(
        prod.realtime,
        RealtimeConfig {
            max_connections: None,
            max_message_bytes: Some(1_048_576),
            ping_interval_ms: Some(30_000),
            idle_timeout_ms: Some(120_000),
        }
    );
}

#[test]
fn database_timeouts_env_overrides() {
    let env = [
        ("AUTUMN_DATABASE__STATEMENT_TIMEOUT", "0"),
        ("AUTUMN_DATABASE__IDLE_IN_TRANSACTION_TIMEOUT", "15s"),
    ];
    let config = load_3057("prod", "", &env);
    assert_eq!(
        config.database.statement_timeout,
        Some(std::time::Duration::ZERO)
    );
    assert_eq!(
        config.database.idle_in_transaction_timeout,
        Some(std::time::Duration::from_secs(15))
    );
    // An empty value clears the setting.
    let env = [("AUTUMN_DATABASE__STATEMENT_TIMEOUT", "")];
    assert_eq!(load_3057("prod", "", &env).database.statement_timeout, None);
}

#[test]
fn migration_lock_defaults_apply_to_every_profile() {
    for profile in ["dev", "prod", "staging"] {
        let db = load_3057(profile, "", &[]).database;
        assert_eq!(
            db.migration_lock_timeout,
            std::time::Duration::from_secs(5),
            "{profile}"
        );
        assert_eq!(db.migration_lock_retries, 5, "{profile}");
    }
}

#[test]
fn migration_lock_opt_out() {
    let toml = "[database]\nmigration_lock_timeout = \"0s\"\nmigration_lock_retries = 0\n";
    let db = load_3057("prod", toml, &[]).database;
    assert_eq!(db.migration_lock_timeout, std::time::Duration::ZERO);
    assert_eq!(db.migration_lock_retries, 0);
    let env = [
        ("AUTUMN_DATABASE__MIGRATION_LOCK_TIMEOUT", "2s"),
        ("AUTUMN_DATABASE__MIGRATION_LOCK_RETRIES", "1"),
    ];
    let db = load_3057("prod", "", &env).database;
    assert_eq!(db.migration_lock_timeout, std::time::Duration::from_secs(2));
    assert_eq!(db.migration_lock_retries, 1);
    // An empty env value keeps the file value, as `autumn migrate` does.
    let toml = "[database]\nmigration_lock_timeout = \"0s\"\n";
    let env = [("AUTUMN_DATABASE__MIGRATION_LOCK_TIMEOUT", "")];
    let db = load_3057("prod", toml, &env).database;
    assert_eq!(db.migration_lock_timeout, std::time::Duration::ZERO);
}

#[test]
fn prod_profile_admission_default_is_pool_size_times_k() {
    let config = load_3057("prod", "[database]\npool_size = 20\n", &[]);
    assert_eq!(
        config.profile_admission_default(),
        Some(20 * PROD_REQUESTS_PER_POOL_CONNECTION)
    );
    // The primary role size wins over the shared default.
    let config = load_3057(
        "prod",
        "[database]\npool_size = 20\nprimary_pool_size = 9\n",
        &[],
    );
    assert_eq!(
        config.profile_admission_default(),
        Some(9 * PROD_REQUESTS_PER_POOL_CONNECTION)
    );
    // A small pool still gets the floor.
    let config = load_3057("prod", "[database]\nprimary_pool_size = 2\n", &[]);
    assert_eq!(
        config.profile_admission_default(),
        Some(PROD_MIN_ADMISSION_LIMIT)
    );
    assert_eq!(load_3057("dev", "", &[]).profile_admission_default(), None);
    assert_eq!(
        load_3057("staging", "", &[]).profile_admission_default(),
        None
    );
}

#[test]
fn realtime_env_overrides_and_validation() {
    let env = MockEnv::new()
        .with("AUTUMN_REALTIME__MAX_CONNECTIONS", "9")
        .with("AUTUMN_REALTIME__MAX_MESSAGE_BYTES", "4096")
        .with("AUTUMN_REALTIME__PING_INTERVAL_MS", "1000")
        .with("AUTUMN_REALTIME__IDLE_TIMEOUT_MS", "5000");
    let mut config = AutumnConfig::default();
    config.apply_realtime_env_overrides_with_env(&EnvOverrides::new(&env));
    assert_eq!(
        config.realtime,
        RealtimeConfig {
            max_connections: Some(9),
            max_message_bytes: Some(4096),
            ping_interval_ms: Some(1000),
            idle_timeout_ms: Some(5000),
        }
    );
    config.realtime.max_message_bytes = Some(0);
    let err = config.validate().unwrap_err().to_string();
    assert!(err.contains("realtime.max_message_bytes"), "{err}");
}

#[test]
fn prod_profile_admission_default_resolves_to_a_ceiling() {
    let config = load_3057("prod", "", &[]);
    let limit = crate::capacity::resolve_configured_admission_limit_with_default(
        config.server.max_concurrent_requests,
        config.server.capacity_contract.as_deref(),
        config.profile_admission_default(),
    );
    assert_eq!(
        limit,
        crate::capacity::AdmissionLimit::ProfileDefault(
            default_pool_size() * PROD_REQUESTS_PER_POOL_CONNECTION
        )
    );
}

#[test]
fn prod_admission_default_opt_out() {
    for (toml, env) in [
        ("[server]\nmax_concurrent_requests = 0\n", vec![]),
        ("", vec![("AUTUMN_SERVER__MAX_CONCURRENT_REQUESTS", "0")]),
    ] {
        let config = load_3057("prod", toml, &env);
        let limit = crate::capacity::resolve_configured_admission_limit_with_default(
            config.server.max_concurrent_requests,
            config.server.capacity_contract.as_deref(),
            config.profile_admission_default(),
        );
        assert_eq!(limit, crate::capacity::AdmissionLimit::Unlimited);
    }
}

#[test]
fn test_resilience_config_defaults() {
    let config = AutumnConfig::default();
    assert!(
        config
            .resilience
            .circuit_breaker
            .defaults
            .failure_ratio_threshold
            .is_none()
    );
}

#[test]
fn test_resilience_config_parsing() {
    let toml_str = r#"
            [resilience.circuit_breaker.defaults]
            failure_ratio_threshold = 0.6
            sample_window_secs = 20
            minimum_sample_count = 15
            open_duration_secs = 30
            half_open_trial_count = 5

            [resilience.circuit_breaker.hosts."api.github.com"]
            failure_ratio_threshold = 0.3
            open_duration_secs = 10
        "#;
    let config: AutumnConfig = toml::from_str(toml_str).unwrap();
    let cb = &config.resilience.circuit_breaker;
    assert_eq!(cb.defaults.failure_ratio_threshold, Some(0.6));
    assert_eq!(cb.defaults.sample_window_secs, Some(20));
    assert_eq!(cb.defaults.minimum_sample_count, Some(15));
    assert_eq!(cb.defaults.open_duration_secs, Some(30));
    assert_eq!(cb.defaults.half_open_trial_count, Some(5));

    let host_cb = cb.hosts.get("api.github.com").unwrap();
    assert_eq!(host_cb.failure_ratio_threshold, Some(0.3));
    assert_eq!(host_cb.open_duration_secs, Some(10));
    assert!(host_cb.sample_window_secs.is_none());
}

#[test]
fn test_resilience_config_env_overrides() {
    struct FakeEnv(std::collections::HashMap<String, String>);
    impl Env for FakeEnv {
        fn var(&self, key: &str) -> Result<String, std::env::VarError> {
            self.0
                .get(key)
                .cloned()
                .ok_or(std::env::VarError::NotPresent)
        }
    }

    let mut config = AutumnConfig::default();
    let env = FakeEnv(
        [(
            "AUTUMN_RESILIENCE__CIRCUIT_BREAKER__DEFAULTS__FAILURE_RATIO_THRESHOLD".to_owned(),
            "0.7".to_owned(),
        )]
        .into(),
    );
    config.apply_resilience_env_overrides_with_env(&EnvOverrides::new(&env));
    assert_eq!(
        config
            .resilience
            .circuit_breaker
            .defaults
            .failure_ratio_threshold,
        Some(0.7)
    );
}

#[test]
fn test_resilience_config_parses_slow_call_keys() {
    let toml_str = r#"
            [resilience.circuit_breaker.defaults]
            slow_call_duration_threshold_ms = 2500
            slow_call_rate_threshold = 0.4
            cancelled_call_outcome = "failure"

            [resilience.circuit_breaker.hosts."api.github.com"]
            slow_call_duration_threshold_ms = 0
        "#;
    let config: AutumnConfig = toml::from_str(toml_str).unwrap();
    let cb = &config.resilience.circuit_breaker;
    assert_eq!(cb.defaults.slow_call_duration_threshold_ms, Some(2500));
    assert_eq!(cb.defaults.slow_call_rate_threshold, Some(0.4));
    assert_eq!(
        cb.defaults.cancelled_call_outcome,
        Some(crate::circuit_breaker::CancelledCallOutcome::Failure)
    );
    let host_cb = cb.hosts.get("api.github.com").unwrap();
    assert_eq!(host_cb.slow_call_duration_threshold_ms, Some(0));
    assert!(host_cb.slow_call_rate_threshold.is_none());
}

#[test]
fn test_resilience_config_slow_call_env_overrides() {
    let env = MockEnv::new()
        .with(
            "AUTUMN_RESILIENCE__CIRCUIT_BREAKER__DEFAULTS__SLOW_CALL_DURATION_THRESHOLD_MS",
            "1500",
        )
        .with(
            "AUTUMN_RESILIENCE__CIRCUIT_BREAKER__DEFAULTS__SLOW_CALL_RATE_THRESHOLD",
            "0.25",
        )
        .with(
            "AUTUMN_RESILIENCE__CIRCUIT_BREAKER__DEFAULTS__CANCELLED_CALL_OUTCOME",
            "failure",
        );
    let mut config = AutumnConfig::default();
    config.apply_resilience_env_overrides_with_env(&EnvOverrides::new(&env));
    let defaults = &config.resilience.circuit_breaker.defaults;
    assert_eq!(defaults.slow_call_duration_threshold_ms, Some(1500));
    assert_eq!(defaults.slow_call_rate_threshold, Some(0.25));
    assert_eq!(
        defaults.cancelled_call_outcome,
        Some(crate::circuit_breaker::CancelledCallOutcome::Failure)
    );
}

#[test]
fn test_resilience_config_bad_cancelled_call_outcome_env_is_ignored() {
    let env = MockEnv::new().with(
        "AUTUMN_RESILIENCE__CIRCUIT_BREAKER__DEFAULTS__CANCELLED_CALL_OUTCOME",
        "drop",
    );
    let mut config = AutumnConfig::default();
    config.apply_resilience_env_overrides_with_env(&EnvOverrides::new(&env));
    assert!(
        config
            .resilience
            .circuit_breaker
            .defaults
            .cancelled_call_outcome
            .is_none()
    );
}

// ── Deprecation channel unit tests ────────────────────────────────────────

/// A tiny test-only registry so tests are independent of the real entries.
const TEST_REGISTRY: &[DeprecatedKey] = &[DeprecatedKey {
    path: "a.b.c",
    replacement: Some("a.b.d"),
    since: "0.1.0",
    remove_in: "1.0.0",
}];

fn merged_with_abc(value: toml::Value) -> toml::Table {
    let mut root = toml::Table::new();
    let mut b = toml::Table::new();
    b.insert("c".to_owned(), value);
    let mut a = toml::Table::new();
    a.insert("b".to_owned(), toml::Value::Table(b));
    root.insert("a".to_owned(), toml::Value::Table(a));
    root
}

#[test]
fn red_detect_from_toml_present_emits_finding() {
    let merged = merged_with_abc(toml::Value::Integer(1));
    let env = MockEnv::new(); // AUTUMN_A__B__C not set
    let findings = detect_deprecated_keys(&merged, &env, TEST_REGISTRY);
    assert_eq!(findings.len(), 1);
    let f = &findings[0];
    assert_eq!(f.path, "a.b.c");
    assert_eq!(f.replacement.as_deref(), Some("a.b.d"));
    assert_eq!(f.since, "0.1.0");
    assert_eq!(f.remove_in, "1.0.0");
    assert_eq!(f.source, DeprecationSource::Toml);
}

#[test]
fn red_detect_from_env_present_emits_finding() {
    let merged = toml::Table::new(); // no TOML key
    let env = MockEnv::new().with("AUTUMN_A__B__C", "val");
    let findings = detect_deprecated_keys(&merged, &env, TEST_REGISTRY);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].source, DeprecationSource::Env);
}

#[test]
fn red_detect_dedupe_toml_and_env_single_finding() {
    let merged = merged_with_abc(toml::Value::Boolean(true));
    let env = MockEnv::new().with("AUTUMN_A__B__C", "true");
    let findings = detect_deprecated_keys(&merged, &env, TEST_REGISTRY);
    assert_eq!(findings.len(), 1, "TOML+env should collapse to one finding");
    assert_eq!(findings[0].source, DeprecationSource::Both);
}

#[test]
fn red_detect_replacement_only_no_finding() {
    // Only the replacement key `a.b.d` is set.
    let mut merged = toml::Table::new();
    let mut b = toml::Table::new();
    b.insert("d".to_owned(), toml::Value::Integer(1)); // new key, not deprecated
    let mut a = toml::Table::new();
    a.insert("b".to_owned(), toml::Value::Table(b));
    merged.insert("a".to_owned(), toml::Value::Table(a));

    let env = MockEnv::new();
    let findings = detect_deprecated_keys(&merged, &env, TEST_REGISTRY);
    assert!(
        findings.is_empty(),
        "only replacement key set — no deprecation warning"
    );
}

#[test]
fn red_detect_absent_everywhere_no_finding() {
    let merged = toml::Table::new();
    let env = MockEnv::new();
    let findings = detect_deprecated_keys(&merged, &env, TEST_REGISTRY);
    assert!(findings.is_empty());
}

#[test]
fn red_env_var_name_mapping() {
    assert_eq!(
        deprecated_env_var_name("security.rate_limit.trusted_proxies"),
        "AUTUMN_SECURITY__RATE_LIMIT__TRUSTED_PROXIES"
    );
    assert_eq!(deprecated_env_var_name("a.b.c"), "AUTUMN_A__B__C");
}

#[test]
fn red_toml_path_non_table_mid_segment_not_present() {
    let mut root = toml::Table::new();
    root.insert("a".to_owned(), toml::Value::Integer(42)); // "a" is a leaf, not a table
    assert!(!toml_path_present(&root, "a.b.c"));
}

#[test]
fn red_schema_leaf_paths_includes_known_paths() {
    let leaves = AutumnConfig::schema_leaf_paths();
    assert!(
        leaves.contains("server.port"),
        "server.port must be a schema leaf"
    );
    assert!(
        leaves.contains("server.host"),
        "server.host must be a schema leaf"
    );
    assert!(
        leaves.contains("database.url"),
        "database.url must be a schema leaf"
    );
    // Root sections are also leaves of the root struct, alongside their child keys.
    assert!(
        leaves.contains("security"),
        "security must appear as a root-level leaf"
    );
    assert!(
        leaves.contains("session"),
        "session must appear as a root-level leaf"
    );
}

// ── ShardSlotAssignment / shards_auto_split / resolved_shard_assignments ──

#[test]
fn shards_auto_split_true_when_all_slots_none() {
    let config = DatabaseConfig {
        shards: vec![
            shard("a", "postgres://a/app"),
            shard("b", "postgres://b/app"),
        ],
        ..Default::default()
    };
    assert!(config.shards_auto_split());
}

#[test]
fn shards_auto_split_false_when_no_shards() {
    assert!(!DatabaseConfig::default().shards_auto_split());
}

#[test]
fn shards_auto_split_false_when_any_shard_declares_slots() {
    let config = DatabaseConfig {
        shards: vec![
            shard_with_slots("a", "postgres://a/app", &["0-8191"]),
            shard_with_slots("b", "postgres://b/app", &["8192-16383"]),
        ],
        ..Default::default()
    };
    assert!(!config.shards_auto_split());
}

#[test]
fn resolved_shard_assignments_two_shards() {
    let config = DatabaseConfig {
        shards: vec![
            shard("s0", "postgres://s0/app"),
            shard("s1", "postgres://s1/app"),
        ],
        ..Default::default()
    };
    let assignments = config
        .resolved_shard_assignments()
        .expect("two-shard auto-split should resolve");
    assert_eq!(assignments.len(), 2);
    assert_eq!(assignments[0].name, "s0");
    assert_eq!(assignments[0].ranges, "0-8191");
    assert_eq!(assignments[1].name, "s1");
    assert_eq!(assignments[1].ranges, "8192-16383");
}

#[test]
fn resolved_shard_assignments_three_shards() {
    let config = DatabaseConfig {
        shards: vec![
            shard("s0", "postgres://s0/app"),
            shard("s1", "postgres://s1/app"),
            shard("s2", "postgres://s2/app"),
        ],
        ..Default::default()
    };
    let assignments = config
        .resolved_shard_assignments()
        .expect("three-shard auto-split should resolve");
    assert_eq!(assignments.len(), 3);
    assert_eq!(assignments[0].ranges, "0-5461");
    assert_eq!(assignments[1].ranges, "5462-10922");
    assert_eq!(assignments[2].ranges, "10923-16383");
}

// ── check_stored_slot_map ──────────────────────────────────────────────────

fn assignment(name: &str, ranges: &str) -> ShardSlotAssignment {
    ShardSlotAssignment {
        name: name.to_owned(),
        ranges: ranges.to_owned(),
    }
}

#[test]
fn check_stored_slot_map_explicit_mode_always_ok() {
    // Even with a wildly different stored map, explicit mode is never blocked.
    let computed = vec![assignment("s0", "0-8191"), assignment("s1", "8192-16383")];
    let stored = vec![
        assignment("s0", "0-5460"),
        assignment("s1", "5461-10922"),
        assignment("s2", "10923-16383"),
    ];
    assert!(check_stored_slot_map(false, &computed, Some(&stored)).is_ok());
}

#[test]
fn check_stored_slot_map_first_boot_no_stored_ok() {
    let computed = vec![assignment("s0", "0-8191"), assignment("s1", "8192-16383")];
    assert!(check_stored_slot_map(true, &computed, None).is_ok());
}

#[test]
fn check_stored_slot_map_matching_map_ok() {
    let computed = vec![assignment("s0", "0-8191"), assignment("s1", "8192-16383")];
    // Order-insensitive: stored in reverse order still matches.
    let stored = vec![assignment("s1", "8192-16383"), assignment("s0", "0-8191")];
    assert!(check_stored_slot_map(true, &computed, Some(&stored)).is_ok());
}

#[test]
fn check_stored_slot_map_mismatch_two_to_three_shards_returns_err() {
    let computed = vec![
        assignment("s0", "0-5460"),
        assignment("s1", "5461-10922"),
        assignment("s2", "10923-16383"),
    ];
    let stored = vec![assignment("s0", "0-8191"), assignment("s1", "8192-16383")];
    let err = check_stored_slot_map(true, &computed, Some(&stored))
        .expect_err("3-shard auto-split vs 2-shard stored map must fail");
    assert!(err.contains("shard slot map mismatch"), "message: {err}");
    assert!(err.contains("3 shards"), "message: {err}");
    assert!(err.contains("2 shards"), "message: {err}");
}

#[test]
fn check_stored_slot_map_mismatch_shard_rename_returns_err() {
    let computed = vec![
        assignment("alpha", "0-8191"),
        assignment("beta", "8192-16383"),
    ];
    let stored = vec![assignment("s0", "0-8191"), assignment("s1", "8192-16383")];
    let err = check_stored_slot_map(true, &computed, Some(&stored))
        .expect_err("renamed shards must be detected as mismatch");
    assert!(err.contains("shard slot map mismatch"), "message: {err}");
    assert!(
        err.contains("alpha"),
        "message must name computed shards: {err}"
    );
    assert!(err.contains("s0"), "message must name stored shards: {err}");
}

// ── Process role (#1613) ────────────────────────────────────────────────

#[test]
fn process_role_default_is_combined() {
    assert_eq!(ProcessRole::default(), ProcessRole::Combined);
    assert_eq!(AutumnConfig::default().role, ProcessRole::Combined);
}

#[test]
fn process_role_from_env_value_accepts_aliases_case_insensitively() {
    for v in [
        "combined",
        "COMBINED",
        "  all ",
        "web_and_worker",
        "server_and_worker",
    ] {
        assert_eq!(
            ProcessRole::from_env_value(v),
            Some(ProcessRole::Combined),
            "{v}"
        );
    }
    for v in ["web", "Web", " SERVER ", "http"] {
        assert_eq!(
            ProcessRole::from_env_value(v),
            Some(ProcessRole::Web),
            "{v}"
        );
    }
    for v in ["worker", "WORKER", " jobs ", "worker_only"] {
        assert_eq!(
            ProcessRole::from_env_value(v),
            Some(ProcessRole::Worker),
            "{v}"
        );
    }
    for v in ["", "webby", "workers", "scheduler", "both"] {
        assert_eq!(ProcessRole::from_env_value(v), None, "{v}");
    }
}

#[test]
fn process_role_as_str_round_trips_through_from_env_value() {
    for role in [ProcessRole::Combined, ProcessRole::Web, ProcessRole::Worker] {
        assert_eq!(ProcessRole::from_env_value(role.as_str()), Some(role));
    }
}

#[test]
fn scheduler_backend_is_fleet_distributed_only_for_postgres() {
    assert!(!SchedulerBackend::InProcess.is_fleet_distributed());
    assert!(SchedulerBackend::Postgres.is_fleet_distributed());
}

#[test]
fn process_role_serves_http_and_runs_workers_truth_table() {
    assert!(ProcessRole::Combined.serves_http());
    assert!(ProcessRole::Combined.runs_workers());
    assert!(ProcessRole::Web.serves_http());
    assert!(!ProcessRole::Web.runs_workers());
    assert!(!ProcessRole::Worker.serves_http());
    assert!(ProcessRole::Worker.runs_workers());
}

/// Every built-in role. The `match` has no wildcard, so a new variant does
/// not compile until it is added here and to the table below.
fn every_process_role() -> [ProcessRole; 3] {
    let roles = [ProcessRole::Combined, ProcessRole::Web, ProcessRole::Worker];
    for role in roles {
        match role {
            ProcessRole::Combined | ProcessRole::Web | ProcessRole::Worker => {}
        }
    }
    roles
}

/// The subsystems each role ran before #3542, written out by hand.
/// The order is the field order of `RoleCapabilities`.
/// `maintenance` (#3545) is new. It takes the value of the other
/// background capabilities.
fn legacy_subsystems(role: ProcessRole) -> [bool; 9] {
    match role {
        ProcessRole::Combined => [true; 9],
        ProcessRole::Web => [true, false, false, false, false, false, false, false, false],
        ProcessRole::Worker => [false, true, true, true, true, true, true, true, true],
    }
}

#[test]
fn role_capabilities_table_matches_the_legacy_subsystems() {
    for role in every_process_role() {
        let caps = role.capabilities();
        let actual = [
            caps.serves_http,
            caps.job_workers,
            caps.scheduler,
            caps.outbox_relay,
            caps.commit_hooks,
            caps.fleet_relay,
            caps.restore_check,
            caps.retention,
            caps.maintenance,
        ];
        assert_eq!(actual, legacy_subsystems(role), "role {}", role.as_str());
    }
}

#[test]
fn role_capabilities_agree_with_the_legacy_predicates() {
    for role in every_process_role() {
        for &capability in Capability::ALL {
            let legacy = match capability {
                Capability::ServesHttp => role.serves_http(),
                _ => role.runs_workers(),
            };
            assert_eq!(
                role.runs(capability),
                legacy,
                "role {} capability {}",
                role.as_str(),
                capability.as_str()
            );
            assert_eq!(role.capabilities().runs(capability), legacy);
        }
    }
}

#[test]
fn capability_all_lists_each_variant_once_in_field_order() {
    // No wildcard: a new variant does not compile until it is named here.
    let field = |capability: Capability| match capability {
        Capability::ServesHttp => 0,
        Capability::JobWorkers => 1,
        Capability::Scheduler => 2,
        Capability::OutboxRelay => 3,
        Capability::CommitHooks => 4,
        Capability::FleetRelay => 5,
        Capability::RestoreCheck => 6,
        Capability::Retention => 7,
        Capability::Maintenance => 8,
    };
    let order: Vec<usize> = Capability::ALL.iter().map(|c| field(*c)).collect();
    assert_eq!(order, (0..Capability::ALL.len()).collect::<Vec<_>>());
}

#[test]
fn capability_names_are_stable_snake_case() {
    let names: Vec<&str> = Capability::ALL.iter().map(|c| c.as_str()).collect();
    assert_eq!(
        names,
        [
            "serves_http",
            "job_workers",
            "scheduler",
            "outbox_relay",
            "commit_hooks",
            "fleet_relay",
            "restore_check",
            "retention",
            "maintenance",
        ]
    );
    for &capability in Capability::ALL {
        assert_eq!(
            serde_json::to_value(capability).expect("serialize capability"),
            serde_json::Value::from(capability.as_str())
        );
        assert_eq!(capability.to_string(), capability.as_str());
    }
}

#[test]
fn role_capabilities_serialize_with_one_key_per_capability() {
    let json = serde_json::to_value(ProcessRole::Web.capabilities()).expect("serialize");
    let object = json.as_object().expect("an object");
    assert_eq!(object.len(), Capability::ALL.len());
    for &capability in Capability::ALL {
        assert_eq!(
            object[capability.as_str()],
            serde_json::Value::Bool(ProcessRole::Web.runs(capability)),
            "{}",
            capability.as_str()
        );
    }
}

#[test]
fn role_capabilities_enabled_lists_the_true_fields_in_order() {
    let enabled: Vec<Capability> = ProcessRole::Web.capabilities().enabled().collect();
    assert_eq!(enabled, [Capability::ServesHttp]);
    let enabled: Vec<Capability> = ProcessRole::Worker.capabilities().enabled().collect();
    assert_eq!(enabled, Capability::ALL[1..]);
    let enabled: Vec<Capability> = ProcessRole::Combined.capabilities().enabled().collect();
    assert_eq!(enabled, Capability::ALL);
}

#[test]
fn config_capabilities_follow_the_resolved_role() {
    let mut config = AutumnConfig::default();
    let caps = |config: &AutumnConfig| config.resolve_role().expect("built-in").capabilities();
    assert_eq!(caps(&config), ProcessRole::Combined.capabilities());
    for role in every_process_role() {
        config.role = role.into();
        assert_eq!(caps(&config), role.capabilities());
    }
}

#[test]
fn process_role_deserializes_from_toml() {
    let web: AutumnConfig = toml::from_str("role = \"web\"\n").expect("web role");
    assert_eq!(web.role, ProcessRole::Web);
    let worker: AutumnConfig = toml::from_str("role = \"worker\"\n").expect("worker role");
    assert_eq!(worker.role, ProcessRole::Worker);
    let combined: AutumnConfig = toml::from_str("role = \"combined\"\n").expect("combined role");
    assert_eq!(combined.role, ProcessRole::Combined);
    // Serde alias also works.
    let aliased: AutumnConfig = toml::from_str("role = \"all\"\n").expect("all alias");
    assert_eq!(aliased.role, ProcessRole::Combined);
    // Absent → default.
    let absent: AutumnConfig = toml::from_str("").expect("empty config");
    assert_eq!(absent.role, ProcessRole::Combined);
}

#[test]
fn split_role_requires_durable_backend_truth_table() {
    // Combined enqueues and drains in one process, so any backend works.
    assert!(!split_role_requires_durable_backend(
        ProcessRole::Combined,
        "local"
    ));
    assert!(!split_role_requires_durable_backend(
        ProcessRole::Combined,
        "postgres"
    ));
    // A split role is invalid on any backend that falls through to the
    // per-process local runtime: `local`, a typo, blank, or unknown.
    assert!(split_role_requires_durable_backend(
        ProcessRole::Web,
        "local"
    ));
    assert!(split_role_requires_durable_backend(
        ProcessRole::Worker,
        "local"
    ));
    assert!(split_role_requires_durable_backend(
        ProcessRole::Web,
        "postgresql"
    ));
    assert!(split_role_requires_durable_backend(ProcessRole::Web, ""));
    assert!(split_role_requires_durable_backend(
        ProcessRole::Web,
        "unknown"
    ));
    // The match is exact, as in `start_runtime`'s dispatch, so `LOCAL` is
    // no backend.
    assert!(split_role_requires_durable_backend(
        ProcessRole::Web,
        "LOCAL"
    ));
    assert!(!split_role_requires_durable_backend(
        ProcessRole::Web,
        "postgres"
    ));
    assert!(!split_role_requires_durable_backend(
        ProcessRole::Worker,
        "redis"
    ));
    // The SQLite queue is a table two processes on one host share, so it
    // backs a split role too (issue #1907).
    assert!(!split_role_requires_durable_backend(
        ProcessRole::Web,
        "sqlite"
    ));
    assert!(!split_role_requires_durable_backend(
        ProcessRole::Worker,
        "sqlite"
    ));
}

/// Issue #1907: a split role on the sqlite queue needs a FILE-backed
/// database. An in-memory target is private to each process, so the web
/// replica would enqueue where no worker can look.
#[test]
fn split_role_on_sqlite_requires_a_file_backed_database() {
    for url in [
        "sqlite::memory:",
        "sqlite://:memory:",
        ":memory:",
        "file::memory:",
        "file::memory:?cache=shared",
        "sqlite:file::memory:?cache=shared",
        "sqlite://app.db?mode=memory",
        // A bare scheme names no file: `normalize_sqlite_target` turns
        // both of these into `:memory:`.
        "sqlite://",
        "sqlite:",
    ] {
        assert!(
            is_in_memory_sqlite_target(url),
            "{url} must read as in-memory"
        );
        assert!(
            split_role_requires_file_backed_sqlite(ProcessRole::Web, "sqlite", Some(url)),
            "a split role on {url} must be refused"
        );
    }

    for url in ["sqlite:///var/lib/app.db", "sqlite://./app.db", "app.db"] {
        assert!(
            !is_in_memory_sqlite_target(url),
            "{url} must read as file-backed"
        );
        assert!(
            !split_role_requires_file_backed_sqlite(ProcessRole::Web, "sqlite", Some(url)),
            "a split role on {url} is valid"
        );
    }

    // The combined role shares nothing, so it is fine either way.
    assert!(!split_role_requires_file_backed_sqlite(
        ProcessRole::Combined,
        "sqlite",
        Some("sqlite::memory:")
    ));
    // Other backends do not answer to this rule.
    assert!(!split_role_requires_file_backed_sqlite(
        ProcessRole::Worker,
        "postgres",
        Some("sqlite::memory:")
    ));
    // No database configured fails earlier, with its own error.
    assert!(!split_role_requires_file_backed_sqlite(
        ProcessRole::Worker,
        "sqlite",
        None
    ));
}

/// Issue #1907: the single-host lease backend is selectable, aliased, and
/// reports itself as fleet-distributed.
#[test]
fn scheduler_backend_sqlite_is_selectable_and_fleet_distributed() {
    assert_eq!(
        SchedulerBackend::from_env_value("sqlite"),
        Some(SchedulerBackend::Sqlite)
    );
    assert_eq!(
        SchedulerBackend::from_env_value(" SINGLE_HOST "),
        Some(SchedulerBackend::Sqlite)
    );
    assert_eq!(SchedulerBackend::from_env_value("nonsense"), None);
    assert!(SchedulerBackend::Sqlite.is_fleet_distributed());
    assert!(!SchedulerBackend::InProcess.is_fleet_distributed());

    let config: AutumnConfig =
        toml::from_str("[scheduler]\nbackend = \"sqlite\"\n").expect("sqlite backend");
    assert_eq!(config.scheduler.backend, SchedulerBackend::Sqlite);
    let aliased: AutumnConfig =
        toml::from_str("[scheduler]\nbackend = \"single_host\"\n").expect("single_host alias");
    assert_eq!(aliased.scheduler.backend, SchedulerBackend::Sqlite);

    let env = MockEnv::new().with("AUTUMN_SCHEDULER__BACKEND", "sqlite");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.scheduler.backend, SchedulerBackend::Sqlite);
}

/// Issue #1907: `[jobs.sqlite]` carries the durable queue's knobs and
/// defaults to values an app never has to set.
#[test]
fn jobs_sqlite_section_parses_with_defaults() {
    let defaults = JobSqliteConfig::default();
    assert_eq!(defaults.visibility_timeout_ms, 30_000);
    assert_eq!(defaults.poll_interval_ms, 250);

    let config: AutumnConfig = toml::from_str(
        "[jobs]\nbackend = \"sqlite\"\n\n[jobs.sqlite]\nvisibility_timeout_ms = 5000\n\
             poll_interval_ms = 50\n",
    )
    .expect("sqlite job section");
    assert_eq!(config.jobs.backend, "sqlite");
    assert_eq!(config.jobs.sqlite.visibility_timeout_ms, 5_000);
    assert_eq!(config.jobs.sqlite.poll_interval_ms, 50);

    // Omitting the section keeps the defaults.
    let bare: AutumnConfig =
        toml::from_str("[jobs]\nbackend = \"sqlite\"\n").expect("bare jobs section");
    assert_eq!(bare.jobs.sqlite.visibility_timeout_ms, 30_000);
}

#[test]
fn autumn_role_env_override_sets_role() {
    let env = MockEnv::new().with("AUTUMN_ROLE", "worker");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.role, ProcessRole::Worker);

    let env = MockEnv::new().with("AUTUMN_ROLE", "  WEB ");
    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.role, ProcessRole::Web);
}

/// `apply_env_overrides_with_env` does not validate. An unknown value
/// leaves `role` as it is. The loaders reject it (#3541). A valid preset
/// name is applied: the loader checks that it is declared (#3543).
#[test]
fn apply_env_overrides_leaves_role_on_unknown_value() {
    let env = MockEnv::new().with("AUTUMN_ROLE", "non sense");
    let mut config = AutumnConfig {
        role: ProcessRole::Worker.into(),
        ..Default::default()
    };
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.role, ProcessRole::Worker);

    let mut config = AutumnConfig::default();
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.role, ProcessRole::Combined);

    let env = MockEnv::new().with("AUTUMN_ROLE", "critical");
    config.apply_env_overrides_with_env(&env);
    assert_eq!(config.role.as_str(), "critical");
}

// ── Unknown AUTUMN_ROLE fails the load (#3541) ──────────────────────────

/// The accepted spellings, in the order the error lists them.
const ROLE_SPELLINGS_3541: [&str; 10] = [
    "combined",
    "all",
    "web_and_worker",
    "server_and_worker",
    "web",
    "server",
    "http",
    "worker",
    "jobs",
    "worker_only",
];

/// An env with no config file and the given extra variables.
fn role_env_3541(dir: &std::path::Path, vars: &[(&str, &str)]) -> MockEnv {
    let mut env = MockEnv::new()
        .with("AUTUMN_ENV", "test")
        .with("AUTUMN_MANIFEST_DIR", dir.to_str().expect("utf-8 temp dir"));
    for (key, value) in vars {
        env = env.with(key, value);
    }
    env
}

#[test]
fn process_role_from_str_accepts_aliases() {
    assert_eq!("jobs".parse::<ProcessRole>(), Ok(ProcessRole::Worker));
    assert_eq!("server".parse::<ProcessRole>(), Ok(ProcessRole::Web));
    assert_eq!("all".parse::<ProcessRole>(), Ok(ProcessRole::Combined));
    assert_eq!(" WEB ".parse::<ProcessRole>(), Ok(ProcessRole::Web));
    for spelling in ROLE_SPELLINGS_3541 {
        assert!(spelling.parse::<ProcessRole>().is_ok(), "{spelling}");
    }
    assert_eq!(ProcessRole::ACCEPTED_VALUES, ROLE_SPELLINGS_3541.as_slice());
}

#[test]
fn process_role_from_str_error_names_value_and_accepted_spellings() {
    let err = "workers"
        .parse::<ProcessRole>()
        .expect_err("workers is unknown");
    assert_eq!(err.value(), "workers");
    let message = err.to_string();
    assert!(message.contains("\"workers\""), "{message}");
    for spelling in ROLE_SPELLINGS_3541 {
        assert!(message.contains(spelling), "{spelling} missing: {message}");
    }
    assert!("".parse::<ProcessRole>().is_err());
}

#[test]
fn process_role_parse_env_override_treats_blank_as_unset() {
    assert_eq!(ProcessRole::parse_env_override(""), Ok(None));
    assert_eq!(ProcessRole::parse_env_override("  "), Ok(None));
    assert_eq!(
        ProcessRole::parse_env_override("jobs"),
        Ok(Some(ProcessRole::Worker))
    );
    let err = ProcessRole::parse_env_override("workers").expect_err("unknown");
    assert_eq!(err.value(), "workers");
}

#[test]
fn autumn_role_env_unknown_value_fails_config_load() {
    let dir = tempfile::tempdir().expect("temp dir");
    let env = role_env_3541(dir.path(), &[("AUTUMN_ROLE", "workers")]);

    let err = AutumnConfig::load_with_env(&env).expect_err("unknown role must fail");
    assert!(matches!(err, ConfigError::Validation(_)), "{err:?}");
    let message = err.to_string();
    assert!(message.contains("AUTUMN_ROLE"), "{message}");
    assert!(message.contains("\"workers\""), "{message}");

    // The deploy CLI loader agrees.
    assert!(AutumnConfig::load_with_env_lenient_unknown_roots(&env).is_err());
}

#[test]
fn autumn_role_env_and_toml_reject_the_same_bad_value_alike() {
    let expected = "workers"
        .parse::<ProcessRole>()
        .expect_err("unknown")
        .to_string();

    let env_dir = tempfile::tempdir().expect("temp dir");
    let env = role_env_3541(env_dir.path(), &[("AUTUMN_ROLE", "workers")]);
    let env_err = AutumnConfig::load_with_env(&env)
        .expect_err("env must fail")
        .to_string();

    let toml_dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(toml_dir.path().join("autumn.toml"), "role = \"workers\"\n")
        .expect("write autumn.toml");
    let env = role_env_3541(toml_dir.path(), &[]);
    let toml_err = AutumnConfig::load_with_env(&env)
        .expect_err("toml must fail")
        .to_string();

    assert!(env_err.contains(&expected), "env: {env_err}");
    assert!(toml_err.contains(&expected), "toml: {toml_err}");

    // The same good value also gives the same role on both paths.
    let from_toml: AutumnConfig = toml::from_str("role = \" JOBS \"\n").expect("JOBS");
    let env = role_env_3541(env_dir.path(), &[("AUTUMN_ROLE", " JOBS ")]);
    let from_env = AutumnConfig::load_with_env(&env).expect("JOBS");
    assert_eq!(from_toml.role, ProcessRole::Worker);
    assert_eq!(from_env.role, from_toml.role);
}

/// The bug in #3541: a valid TOML role and a typo in the env. The load
/// must fail. It must not keep the TOML role or fall back to `combined`.
#[test]
fn autumn_role_env_typo_over_valid_toml_role_fails_load() {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(dir.path().join("autumn.toml"), "role = \"worker\"\n")
        .expect("write autumn.toml");
    let env = role_env_3541(dir.path(), &[("AUTUMN_ROLE", "workers")]);
    let err = AutumnConfig::load_with_env(&env).expect_err("typo must fail");
    assert!(err.to_string().contains("\"workers\""), "{err}");
}

#[test]
fn autumn_role_env_aliases_load() {
    let dir = tempfile::tempdir().expect("temp dir");
    for (value, role) in [
        ("jobs", ProcessRole::Worker),
        ("server", ProcessRole::Web),
        ("all", ProcessRole::Combined),
    ] {
        let env = role_env_3541(dir.path(), &[("AUTUMN_ROLE", value)]);
        let config = AutumnConfig::load_with_env(&env).expect(value);
        assert_eq!(config.role, role, "{value}");
    }
}

/// An empty `AUTUMN_ROLE=` is unset: the configured role stays.
#[test]
fn autumn_role_env_blank_keeps_configured_role() {
    let dir = tempfile::tempdir().expect("temp dir");
    for value in ["", "   "] {
        let env = role_env_3541(dir.path(), &[("AUTUMN_ROLE", value)]);
        let config = AutumnConfig::load_with_env(&env).expect("blank is unset");
        assert_eq!(config.role, ProcessRole::Combined, "{value:?}");
    }

    std::fs::write(dir.path().join("autumn.toml"), "role = \"web\"\n").expect("write autumn.toml");
    let env = role_env_3541(dir.path(), &[("AUTUMN_ROLE", "")]);
    let config = AutumnConfig::load_with_env(&env).expect("blank is unset");
    assert_eq!(config.role, ProcessRole::Web);
}

/// A TOML `role = ""` stays an error, as before.
#[test]
fn toml_blank_role_is_an_error() {
    assert!(toml::from_str::<AutumnConfig>("role = \"\"\n").is_err());
}

/// Each path of the `role` visitor: a plain string, a unit variant, and
/// the text for a wrong type.
#[test]
fn process_role_visitor_paths() {
    use serde::de::Visitor as _;
    let role = ProcessRoleVisitor
        .visit_str::<serde::de::value::Error>(" jobs ")
        .expect("plain string");
    assert_eq!(role, ProcessRole::Worker);
    let err = ProcessRoleVisitor
        .visit_str::<serde::de::value::Error>("workers")
        .expect_err("unknown");
    assert!(err.to_string().contains("\"workers\""), "{err}");

    assert_eq!(
        serde_json::from_str::<ProcessRole>("\"server\"").expect("json string"),
        ProcessRole::Web
    );
    let expected = &ProcessRoleVisitor as &dyn serde::de::Expected;
    assert_eq!(expected.to_string(), "a process role string");
}

/// The custom `role` parser must not stop the strict-config schema walk.
#[test]
fn schema_walk_reaches_fields_after_role() {
    let schema = AutumnConfig::get_schema_keys();
    let root = schema.get("").expect("root keys");
    for key in ["role", "roles", "auth", "security"] {
        assert!(root.contains(key), "{key} missing from schema root");
    }
}

// ── Named roles: `[roles.<name>]` presets (#3543) ─────────────────────

const ROLES_3543: &str = r#"
[jobs]
backend = "postgres"
pin = ["default"]
workers = 4

[roles.critical]
base = "worker"
pin = ["critical"]
scheduler = false
outbox_relay = false

[roles.cron]
base = "worker"
pin = []
scheduler = true

[roles.marketing]
base = "combined"
workers = 2
"#;

fn roles_config_3543(role: &str) -> AutumnConfig {
    let mut config: AutumnConfig = toml::from_str(ROLES_3543).expect("roles parse");
    config.role = role.parse().expect("role name");
    config
}

#[test]
fn named_role_parses_and_resolves() {
    let config = roles_config_3543("critical");
    assert_eq!(config.roles.len(), 3);
    let role = config.resolve_role().expect("critical resolves");
    assert_eq!(role.name(), "critical");
    assert_eq!(role.base(), ProcessRole::Worker);
    assert!(role.is_preset());
    assert!(!role.serves_http());
    let caps = role.capabilities();
    assert!(caps.job_workers);
    assert!(!caps.scheduler);
    assert!(!caps.outbox_relay);
    // Unset overrides keep the base default.
    assert!(caps.commit_hooks && caps.fleet_relay && caps.restore_check && caps.retention);
    assert_eq!(role.pin(), Some(["critical".to_owned()].as_slice()));
    assert_eq!(role.workers(), None);
}

#[test]
fn named_role_selected_from_toml_role_key() {
    let toml = format!("role = \"Critical\"\n{ROLES_3543}");
    let config: AutumnConfig = toml::from_str(&toml).expect("parse");
    assert_eq!(config.role.as_str(), "critical");
    assert_eq!(config.resolve_role().expect("resolve").name(), "critical");
}

/// `pin = []` in a preset drains no queue: the role runs no job workers.
#[test]
fn named_role_empty_pin_runs_no_job_workers() {
    let role = roles_config_3543("cron").resolve_role().expect("cron");
    assert!(!role.capabilities().job_workers);
    assert!(role.capabilities().scheduler);
    assert_eq!(role.pin(), None);
}

#[test]
fn named_role_jobs_config_overrides_pin_and_workers() {
    let config = roles_config_3543("critical");
    let role = config.resolve_role().expect("critical");
    let jobs = role.jobs_config(&config.jobs);
    assert_eq!(jobs.pin, vec!["critical".to_owned()]);
    assert_eq!(jobs.workers, 4, "unset workers keeps jobs.workers");

    let config = roles_config_3543("marketing");
    let role = config.resolve_role().expect("marketing");
    let jobs = role.jobs_config(&config.jobs);
    assert_eq!(
        jobs.pin,
        vec!["default".to_owned()],
        "unset pin keeps jobs.pin"
    );
    assert_eq!(jobs.workers, 2);
    assert!(role.serves_http());

    // A built-in role borrows the config as it is.
    let config = roles_config_3543("worker");
    let role = config.resolve_role().expect("worker");
    assert!(matches!(
        role.jobs_config(&config.jobs),
        std::borrow::Cow::Borrowed(_)
    ));
}

/// The built-in roles resolve exactly as before, with or without presets.
#[test]
fn builtin_roles_resolve_unchanged() {
    for base in [ProcessRole::Combined, ProcessRole::Web, ProcessRole::Worker] {
        let config = roles_config_3543(base.as_str());
        let role = config.resolve_role().expect("built-in");
        assert_eq!(role.name(), base.as_str());
        assert_eq!(role.base(), base);
        assert!(!role.is_preset());
        assert_eq!(role.capabilities(), base.capabilities());
        assert_eq!(role, Role::from(base));
        assert_eq!(config.role, base);
    }
    let role = AutumnConfig::default().resolve_role().expect("default");
    assert_eq!(role, Role::from(ProcessRole::Combined));
}

#[test]
fn builtin_role_names_cannot_be_redeclared() {
    for name in ProcessRole::ACCEPTED_VALUES {
        let toml = format!("[roles.{name}]\nbase = \"worker\"\n");
        let config: AutumnConfig = toml::from_str(&toml).expect("parse");
        let err = config.validate().expect_err(name).to_string();
        assert!(err.contains("reserved"), "{name}: {err}");
        assert!(err.contains(name), "{name}: {err}");
    }
}

#[test]
fn role_names_follow_the_grammar() {
    for bad in [
        "Critical",
        "1st",
        "-a",
        "a b",
        "a.b",
        "a/b",
        &"a".repeat(64),
    ] {
        let toml = format!("[roles.\"{bad}\"]\nbase = \"worker\"\n");
        let config: AutumnConfig = toml::from_str(&toml).expect("parse");
        let err = config.validate().expect_err(bad).to_string();
        assert!(err.contains("role name"), "{bad}: {err}");
    }
    for good in ["critical", "bulk-2", "eu_west", &"a".repeat(63)] {
        assert!(good.parse::<RoleName>().is_ok(), "{good}");
    }
    for bad in ["", " ", "a b", "a\"b", "1st"] {
        assert!(bad.parse::<RoleName>().is_err(), "{bad:?}");
    }
}

/// A preset can only turn a capability off. Its base is the ceiling.
#[test]
fn preset_cannot_enable_a_capability_its_base_lacks() {
    let config: AutumnConfig =
        toml::from_str("[roles.api]\nbase = \"web\"\nscheduler = true\n").expect("parse");
    let err = config
        .validate()
        .expect_err("web has no scheduler")
        .to_string();
    assert!(err.contains("api"), "{err}");
    assert!(err.contains("scheduler"), "{err}");
    assert!(err.contains("web"), "{err}");

    // Repeating the base default is fine.
    let config: AutumnConfig =
        toml::from_str("[roles.cron]\nbase = \"worker\"\nscheduler = true\n").expect("parse");
    config.validate().expect("worker runs the scheduler");
    let config: AutumnConfig =
        toml::from_str("[roles.api]\nbase = \"web\"\nscheduler = false\n").expect("parse");
    config.validate().expect("web off is off");
}

#[test]
fn preset_rejects_unknown_keys_and_serves_http() {
    for body in [
        "schedular = false",
        "serves_http = true",
        "[roles.x.jobs]\nbackend = \"redis\"",
    ] {
        let toml = format!("[roles.x]\nbase = \"worker\"\n{body}\n");
        assert!(toml::from_str::<AutumnConfig>(&toml).is_err(), "{body}");
    }
    // `base` is required.
    assert!(toml::from_str::<AutumnConfig>("[roles.x]\npin = [\"a\"]\n").is_err());
    // An unknown base is the #3541 error.
    let err = toml::from_str::<AutumnConfig>("[roles.x]\nbase = \"workers\"\n")
        .expect_err("bad base")
        .to_string();
    assert!(err.contains("\"workers\""), "{err}");
}

#[test]
fn preset_pin_and_workers_contradictions_fail() {
    type Check = fn(&RoleError) -> bool;
    let cases: [(&str, Check); 7] = [
        ("base = \"web\"\npin = [\"a\"]", |e| {
            matches!(e, RoleError::PinWithoutJobWorkers { .. })
        }),
        (
            "base = \"worker\"\njob_workers = false\npin = [\"a\"]",
            |e| matches!(e, RoleError::PinWithoutJobWorkers { .. }),
        ),
        ("base = \"worker\"\njob_workers = true\npin = []", |e| {
            matches!(e, RoleError::EmptyPinWithJobWorkers { .. })
        }),
        ("base = \"worker\"\npin = [\"\"]", |e| {
            matches!(e, RoleError::BlankPin { .. })
        }),
        ("base = \"worker\"\nworkers = 0", |e| {
            matches!(e, RoleError::ZeroWorkers { .. })
        }),
        ("base = \"web\"\nworkers = 2", |e| {
            matches!(e, RoleError::WorkersWithoutJobWorkers { .. })
        }),
        ("base = \"worker\"\npin = []\nworkers = 2", |e| {
            matches!(e, RoleError::WorkersWithoutJobWorkers { .. })
        }),
    ];
    for (body, is_expected) in cases {
        let config: AutumnConfig = toml::from_str(&format!("[roles.x]\n{body}\n")).expect(body);
        let err = validate_role_presets(&config.roles).expect_err(body);
        assert!(is_expected(&err), "{body}: {err:?}");
        assert!(err.to_string().starts_with("[roles.x]: "), "{body}: {err}");
        assert!(config.validate().is_err(), "{body}");
    }
}

#[test]
fn undeclared_role_name_fails_and_lists_declared_roles() {
    let config = roles_config_3543("critcal");
    let err = config.resolve_role().expect_err("typo").to_string();
    let builtin = "critcal"
        .parse::<ProcessRole>()
        .expect_err("unknown")
        .to_string();
    assert!(err.contains(&builtin), "{err}");
    for declared in ["critical", "cron", "marketing"] {
        assert!(err.contains(declared), "{declared}: {err}");
    }
    assert!(config.validate().is_err());

    let none = AutumnConfig {
        role: "critical".parse().expect("name"),
        ..AutumnConfig::default()
    };
    let err = none
        .resolve_role()
        .expect_err("nothing declared")
        .to_string();
    assert!(err.contains("no roles are declared"), "{err}");
}

/// An undeclared TOML `role` fails the load even when `AUTUMN_ROLE` is
/// valid, as a bad built-in does (#3541).
#[test]
fn undeclared_toml_role_fails_under_valid_env() {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(dir.path().join("autumn.toml"), "role = \"wrker\"\n")
        .expect("write autumn.toml");
    let env = role_env_3541(dir.path(), &[("AUTUMN_ROLE", "worker")]);
    let err = AutumnConfig::load_with_env(&env)
        .expect_err("bad TOML role")
        .to_string();
    assert!(
        err.starts_with("role: ") || err.contains(" role: "),
        "{err}"
    );
    assert!(err.contains("\"wrker\""), "{err}");
}

#[test]
fn autumn_role_env_selects_a_named_role() {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(dir.path().join("autumn.toml"), ROLES_3543).expect("write autumn.toml");
    let env = role_env_3541(dir.path(), &[("AUTUMN_ROLE", " CRON ")]);
    let config = AutumnConfig::load_with_env(&env).expect("cron loads");
    assert_eq!(config.role.as_str(), "cron");
    assert_eq!(config.resolve_role().expect("cron").name(), "cron");

    let env = role_env_3541(dir.path(), &[("AUTUMN_ROLE", "critcal")]);
    let err = AutumnConfig::load_with_env(&env)
        .expect_err("typo")
        .to_string();
    assert!(err.contains("AUTUMN_ROLE"), "{err}");
    assert!(err.contains("critical"), "lists declared roles: {err}");

    // A grammar error fails before the overrides, as #3541 does.
    let env = role_env_3541(dir.path(), &[("AUTUMN_ROLE", "a b")]);
    let err = AutumnConfig::load_with_env(&env)
        .expect_err("grammar")
        .to_string();
    assert!(err.contains("AUTUMN_ROLE"), "{err}");
}

#[test]
fn role_name_compares_with_process_role_and_round_trips() {
    let name: RoleName = ProcessRole::Web.into();
    assert_eq!(name, ProcessRole::Web);
    assert_eq!(name.builtin(), Some(ProcessRole::Web));
    assert_eq!(
        "server".parse::<RoleName>().expect("alias"),
        ProcessRole::Web
    );
    let named: RoleName = "critical".parse().expect("named");
    assert_eq!(named.builtin(), None);
    assert_ne!(named, ProcessRole::Worker);
    assert_eq!(named.to_string(), "critical");
    assert_eq!(RoleName::default(), ProcessRole::Combined);
    assert_eq!(RoleName::parse_env_override("  ").expect("blank"), None);
    assert_eq!(
        serde_json::from_str::<RoleName>("\"Bulk\"")
            .expect("json")
            .as_str(),
        "bulk"
    );
    // The table form of a unit variant still loads (#3541).
    let config: AutumnConfig = toml::from_str("[role.web]\n").expect("table form");
    assert_eq!(config.role, ProcessRole::Web);
}

/// The scheduler `replica_id` of a preset starts with its name.
#[test]
fn scheduler_replica_id_prefix_for_named_role() {
    let unset = SchedulerConfig::default();
    let bare = unset.resolved_replica_id();
    assert_eq!(
        unset.resolved_replica_id_for(&Role::from(ProcessRole::Worker)),
        bare
    );
    let role = roles_config_3543("critical")
        .resolve_role()
        .expect("critical");
    assert_eq!(
        unset.resolved_replica_id_for(&role),
        format!("critical-{bare}")
    );

    let explicit = SchedulerConfig {
        replica_id: Some("pod-7".to_owned()),
        ..SchedulerConfig::default()
    };
    assert_eq!(explicit.resolved_replica_id_for(&role), "pod-7");
}

/// `[jobs.fleet] tiers` derived from the presets that run job workers.
#[test]
fn fleet_tiers_derive_from_presets() {
    let config = roles_config_3543("combined");
    let tiers = derive_fleet_tiers(&config.roles, &config.jobs.pin).expect("valid");
    // critical: its pin. cron: no job workers. marketing: jobs.pin.
    assert_eq!(
        tiers,
        vec![vec!["critical".to_owned()], vec!["default".to_owned()]]
    );
    assert!(
        derive_fleet_tiers(&std::collections::BTreeMap::new(), &[])
            .expect("empty")
            .is_empty()
    );

    // A bad preset is an error, not a silently shorter list.
    let mut bad = config.roles;
    bad.insert("worker".to_owned(), RolePreset::new(ProcessRole::Worker));
    assert!(matches!(
        derive_fleet_tiers(&bad, &[]),
        Err(RoleError::Reserved { .. })
    ));
}

/// A `combined` preset with no job workers enqueues and does not drain,
/// so the split-role checks treat it as `web`.
#[test]
fn guard_base_treats_a_non_draining_combined_preset_as_web() {
    let resolve = |body: &str| {
        let config: AutumnConfig =
            toml::from_str(&format!("role = \"x\"\n[roles.x]\n{body}\n")).expect(body);
        config.resolve_role().expect(body)
    };
    assert_eq!(
        resolve("base = \"combined\"").guard_base(),
        ProcessRole::Combined
    );
    assert_eq!(
        resolve("base = \"combined\"\njob_workers = false").guard_base(),
        ProcessRole::Web
    );
    assert_eq!(
        resolve("base = \"combined\"\npin = []").guard_base(),
        ProcessRole::Web
    );
    assert_eq!(
        resolve("base = \"worker\"\npin = []").guard_base(),
        ProcessRole::Worker
    );
    assert_eq!(resolve("base = \"web\"").guard_base(), ProcessRole::Web);
    for base in [ProcessRole::Combined, ProcessRole::Web, ProcessRole::Worker] {
        let role = Role::from(base);
        assert_eq!(role.guard_base(), base);
        // `PartialEq` works in both directions.
        assert_eq!(base, role);
        assert_eq!(role, base);
    }
}

/// Every base, every override and every `pin` shape, against the rules
/// `verification/role_presets.rs` proves.
#[test]
fn preset_capabilities_match_the_model() {
    const STATES: [Option<bool>; 3] = [None, Some(false), Some(true)];
    let background = &Capability::ALL[1..];
    let pins = [None, Some(Vec::new()), Some(vec!["q".to_owned()])];
    let mut checked = 0_usize;
    for base in [ProcessRole::Combined, ProcessRole::Web, ProcessRole::Worker] {
        let base_caps = base.capabilities();
        for combo in 0..STATES
            .len()
            .pow(u32::try_from(background.len()).expect("small"))
        {
            for pin in &pins {
                let mut preset = RolePreset::new(base);
                preset.pin.clone_from(pin);
                let mut rest = combo;
                for &capability in background {
                    let state = STATES[rest % STATES.len()];
                    rest /= STATES.len();
                    match capability {
                        Capability::JobWorkers => preset.job_workers = state,
                        Capability::Scheduler => preset.scheduler = state,
                        Capability::OutboxRelay => preset.outbox_relay = state,
                        Capability::CommitHooks => preset.commit_hooks = state,
                        Capability::FleetRelay => preset.fleet_relay = state,
                        Capability::RestoreCheck => preset.restore_check = state,
                        Capability::Retention => preset.retention = state,
                        Capability::Maintenance => preset.maintenance = state,
                        Capability::ServesHttp => unreachable!("not a background capability"),
                    }
                }
                let caps = preset.capabilities();
                // Within the base, and the base decides HTTP.
                assert_eq!(caps.serves_http, base_caps.serves_http);
                for &capability in Capability::ALL {
                    assert!(!caps.runs(capability) || base_caps.runs(capability));
                }
                let above = background
                    .iter()
                    .any(|&c| preset.override_for(c) == Some(true) && !base_caps.runs(c));
                let result = preset.validate("tier");
                let pin_conflict = match preset.pin.as_deref() {
                    Some([]) => preset.job_workers == Some(true),
                    Some(_) => !caps.job_workers,
                    None => false,
                };
                assert_eq!(
                    result.is_ok(),
                    !above && !pin_conflict,
                    "{preset:?}: {result:?}"
                );
                if above {
                    assert!(
                        matches!(result, Err(RoleError::AboveBase { .. })),
                        "{preset:?}"
                    );
                }
                if result.is_ok() {
                    // A valid preset gets each override it sets.
                    for &capability in background {
                        if let Some(wanted) = preset.override_for(capability) {
                            assert_eq!(caps.runs(capability), wanted, "{preset:?}");
                        }
                    }
                    assert_eq!(
                        caps.job_workers,
                        preset.pin.as_ref().is_none_or(|p| !p.is_empty())
                            && preset.job_workers != Some(false)
                            && base_caps.job_workers
                    );
                }
                if combo == 0 && pin.is_none() {
                    assert_eq!(caps, base_caps, "a preset with no overrides is its base");
                }
                checked += 1;
            }
        }
    }
    assert_eq!(checked, 3 * 3_usize.pow(8) * 3);
}

// ── Plugin capabilities: `[roles.<name>] capabilities` (#3545) ───────

fn preset_from(toml_text: &str) -> RolePreset {
    toml::from_str(toml_text).expect("preset parses")
}

#[test]
fn preset_capabilities_parse_and_reach_the_role() {
    let preset = preset_from(
        "base = \"worker\"\ncapabilities = { \"harvest.worker\" = false, \"media.reaper\" = true }",
    );
    assert_eq!(preset.validate("cron"), Ok(()));
    let role = Role::from_preset("cron", &preset);
    assert_eq!(
        role.plugin_capability_override("harvest.worker"),
        Some(false)
    );
    assert_eq!(role.plugin_capability_override("media.reaper"), Some(true));
    assert_eq!(role.plugin_capability_override("other.thing"), None);
    assert_eq!(
        role.plugin_capabilities().collect::<Vec<_>>(),
        [("harvest.worker", false), ("media.reaper", true)]
    );
    // A built-in role sets no plugin capability.
    assert_eq!(
        Role::from(ProcessRole::Worker)
            .plugin_capabilities()
            .count(),
        0
    );
}

#[test]
fn preset_capabilities_refuse_a_built_in_name() {
    let preset = preset_from("base = \"worker\"\ncapabilities = { scheduler = false }");
    let error = preset.validate("cron").expect_err("built-in key");
    assert!(
        matches!(error, RoleError::BuiltinInCapabilities { ref capability, .. } if capability == "scheduler"),
        "{error:?}"
    );
    assert!(
        error.to_string().contains("top-level key `scheduler"),
        "{error}"
    );
}

#[test]
fn preset_capabilities_refuse_an_invalid_name() {
    for key in [
        "harvest",
        "Harvest.worker",
        "harvest.",
        "1harvest.worker",
        "harvest worker",
    ] {
        let preset = preset_from(&format!(
            "base = \"worker\"\ncapabilities = {{ \"{key}\" = false }}"
        ));
        let error = preset.validate("cron").expect_err(key);
        assert!(
            matches!(error, RoleError::InvalidCapabilityName { .. }),
            "{key}: {error:?}"
        );
    }
}

#[test]
fn capability_name_grammar() {
    for name in [
        "harvest.worker",
        "media.room_reaper",
        "a.b",
        "my-plugin.loop-2",
    ] {
        assert!(is_valid_capability_name(name), "{name}");
    }
    let long = format!("a.{}", "b".repeat(62));
    for name in [
        "",
        "harvest",
        ".worker",
        "harvest.",
        "Harvest.worker",
        "h w.x",
        long.as_str(),
    ] {
        assert!(!is_valid_capability_name(name), "{name}");
    }
    for capability in Capability::ALL {
        assert!(!is_valid_capability_name(capability.as_str()));
    }
}

#[test]
fn unknown_preset_key_still_fails_the_load() {
    let error = toml::from_str::<RolePreset>("base = \"worker\"\nharvest_worker = false")
        .expect_err("unknown key");
    assert!(error.to_string().contains("unknown field"), "{error}");
}

// ── Route groups: `[roles.<name>] mount` (#3544) ──────────────────────

const MOUNT_3544: &str = r#"
[roles.marketing]
base = "web"
mount = ["marketing"]

[roles.service]
base = "combined"
mount = ["service", "app"]

[roles.api]
base = "web"

[roles.bulk]
base = "worker"
"#;

fn mount_config_3544(role: &str) -> AutumnConfig {
    let mut config: AutumnConfig = toml::from_str(MOUNT_3544).expect("mount parses");
    config.role = role.parse().expect("role name");
    config
}

#[test]
fn mount_selects_the_groups_a_role_serves() {
    let role = mount_config_3544("marketing")
        .resolve_role()
        .expect("marketing resolves");
    assert_eq!(role.mount(), Some(["marketing".to_owned()].as_slice()));
    assert!(role.mounts_group("marketing"));
    assert!(!role.mounts_group("service"));
    assert!(!role.mounts_group(crate::route::RouteGroup::DEFAULT_NAME));
}

#[test]
fn a_role_without_mount_mounts_every_group() {
    for name in ["api", "combined", "web"] {
        let role = mount_config_3544(name).resolve_role().expect("resolves");
        assert_eq!(role.mount(), None, "{name}");
        assert!(role.mounts_group("marketing"), "{name}");
        assert!(role.mounts_group("anything"), "{name}");
    }
}

#[test]
fn a_role_that_serves_no_http_mounts_no_group() {
    for name in ["bulk", "worker"] {
        let role = mount_config_3544(name).resolve_role().expect("resolves");
        assert!(!role.mounts_group("marketing"), "{name}");
    }
}

#[test]
fn mount_on_a_worker_base_is_rejected() {
    let mut preset = RolePreset::new(ProcessRole::Worker);
    preset.mount = Some(vec!["marketing".to_owned()]);
    assert!(matches!(
        preset.validate("bulk"),
        Err(RoleError::MountWithoutHttp { .. })
    ));
}

#[test]
fn empty_and_blank_mount_are_rejected() {
    let mut preset = RolePreset::new(ProcessRole::Web);
    preset.mount = Some(Vec::new());
    assert!(matches!(
        preset.validate("site"),
        Err(RoleError::EmptyMount { .. })
    ));
    preset.mount = Some(vec!["marketing".to_owned(), " ".to_owned()]);
    assert!(matches!(
        preset.validate("site"),
        Err(RoleError::BlankMount { .. })
    ));
}

#[test]
fn mount_error_stops_the_load() {
    let toml = "[roles.bulk]\nbase = \"worker\"\nmount = [\"marketing\"]\n";
    let config: AutumnConfig = toml::from_str(toml).expect("parses");
    let err = config.validate().expect_err("worker base with mount");
    assert!(err.to_string().contains("mount"), "{err}");
}

/// A group is fleet-mounted when some HTTP preset mounts it. A preset
/// without `mount` mounts every group.
#[test]
fn groups_mounted_by_no_preset_lists_uncovered_groups() {
    let narrow: AutumnConfig = toml::from_str(
        "[roles.marketing]\nbase = \"web\"\nmount = [\"marketing\"]\n\
             [roles.bulk]\nbase = \"worker\"\n",
    )
    .expect("parses");
    let groups = ["app", "marketing", "service"].map(str::to_owned);
    assert_eq!(
        groups_mounted_by_no_preset(&narrow.roles, &groups),
        vec!["app".to_owned(), "service".to_owned()]
    );
    // A preset without `mount` covers every group.
    let wide = mount_config_3544("combined");
    assert!(groups_mounted_by_no_preset(&wide.roles, &groups).is_empty());
    // No HTTP preset at all: the built-in roles serve every group, and the
    // check has nothing to compare.
    let none: AutumnConfig = toml::from_str("[roles.bulk]\nbase = \"worker\"\n").expect("parses");
    assert!(groups_mounted_by_no_preset(&none.roles, &groups).is_empty());
}

/// Strict config accepts `mount` and `[route_groups]`, and rejects an
/// unknown `[route_groups]` key.
#[test]
fn strict_config_accepts_mount_and_route_groups() {
    let schema = AutumnConfig::get_schema_keys();
    let toml = format!(
        "{MOUNT_3544}\n[route_groups]\ndeclared = [\"marketing\"]\nmanifest = \"routes.json\"\n"
    );
    let errors = AutumnConfig::validate_toml(&toml, &schema);
    assert!(errors.is_empty(), "{errors:?}");
    let bad = toml::from_str::<AutumnConfig>("[route_groups]\ngroups = [\"a\"]\n");
    assert!(bad.is_err(), "route_groups denies unknown keys");
}

/// Runtime twin of `verification/route_groups.rs`: every base, every
/// `mount` shape, every group.
#[test]
fn mount_matches_the_model() {
    let mounts = [
        None,
        Some(Vec::new()),
        Some(vec!["a".to_owned()]),
        Some(vec!["a".to_owned(), "b".to_owned()]),
    ];
    for base in [ProcessRole::Combined, ProcessRole::Web, ProcessRole::Worker] {
        for mount in &mounts {
            let mut preset = RolePreset::new(base);
            preset.mount.clone_from(mount);
            let valid = preset.validate("tier").is_ok();
            let model_valid = mount
                .as_ref()
                .is_none_or(|groups| base.serves_http() && !groups.is_empty());
            assert_eq!(valid, model_valid, "{preset:?}");
            if !valid {
                continue;
            }
            let role = Role::from_preset("tier", &preset);
            for group in ["a", "b", "c"] {
                let model = base.serves_http()
                    && mount.as_ref().is_none_or(|m| m.iter().any(|g| g == group));
                assert_eq!(role.mounts_group(group), model, "{preset:?} {group}");
                assert_eq!(preset.mounts_group(group), model, "{preset:?} {group}");
            }
        }
    }
}

/// Strict config does not flag the keys of a preset.
#[test]
fn strict_config_accepts_role_presets() {
    let schema = AutumnConfig::get_schema_keys();
    let errors = AutumnConfig::validate_toml(ROLES_3543, &schema);
    assert!(errors.is_empty(), "{errors:?}");
}
