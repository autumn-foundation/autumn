//! Profile, proxy, signing secret, trusted host and TLS resolution.

#[cfg(feature = "tls")]
use super::client_auth::CLIENT_CA_EXPIRY_WARN_DAYS;
use super::client_auth::ClientAuthDoctorData;
use super::config_checks::{ProxyConflictData, TlsDoctorData};
use super::toml_sources::{
    get_merged_toml_table_runtime, get_merged_toml_table_runtime_with, read_autumn_toml_table,
    resolve_config_path_manifest_aware,
};
use super::types::DoctorDeprecation;

pub(super) fn first_env<F>(env_var: &F, keys: &[&str]) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    keys.iter().find_map(|key| {
        env_var(key)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    })
}

pub(super) fn first_toml_string(database: Option<&toml::Table>, keys: &[&str]) -> Option<String> {
    let database = database?;
    keys.iter().find_map(|key| {
        database
            .get(*key)
            .and_then(toml::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(std::borrow::ToOwned::to_owned)
    })
}

pub(super) fn parse_config_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Resolves the active profile names the runtime would load.
///
/// Returns `(canonical, selected_input, profiles)`:
/// - `canonical` — normalized name (`"prod"` / `"dev"` / custom)
/// - `selected_input` — the raw env-var value (used by `override_file_lookup_names`
///   to pick the right `autumn-{name}.toml` spelling when both exist)
/// - `profiles` — `[alias, canonical]` list for inline `[profile.{name}]` merging
pub(super) fn resolve_active_profiles() -> (String, String, Vec<String>) {
    let raw_profile = std::env::var("AUTUMN_ENV")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| std::env::var("AUTUMN_PROFILE").ok())
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_default();
    let raw_trimmed = raw_profile.trim().to_owned();
    // As the runtime's `normalize_profile_name`: built-in aliases match case-insensitively, custom
    // names keep their case (AUTUMN_ENV=QA loads [profile.QA], not [profile.qa]).
    let canonical = if raw_trimmed.eq_ignore_ascii_case("production")
        || raw_trimmed.eq_ignore_ascii_case("prod")
    {
        "prod".to_owned()
    } else if raw_trimmed.eq_ignore_ascii_case("development")
        || raw_trimmed.eq_ignore_ascii_case("dev")
        || raw_trimmed.is_empty()
    {
        "dev".to_owned()
    } else {
        raw_trimmed.clone()
    };
    // As the runtime's `profile_lookup_names`: the long alias ("production") loads first, then the
    // canonical name ("prod"), whichever spelling the env var used.
    let alias = match canonical.as_str() {
        "prod" => Some("production".to_owned()),
        "dev" => Some("development".to_owned()),
        _ => None,
    };
    let profiles: Vec<String> = alias
        .into_iter()
        .chain(std::iter::once(canonical.clone()))
        .collect();
    (canonical, raw_trimmed, profiles)
}

pub(super) fn resolve_proxy_conflict_data() -> ProxyConflictData {
    // As at runtime, only the first existing override file loads, so a stale
    // autumn-production.toml does not shadow autumn-prod.toml.
    let (canonical, selected, _profiles) = resolve_active_profiles();
    let table = get_merged_toml_table_runtime(&canonical, &selected);

    let parse_csv_env = |var: &str| -> Option<Vec<String>> {
        std::env::var(var).ok().map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(std::borrow::ToOwned::to_owned)
                .collect()
        })
    };
    let parse_bool_env = |var: &str| -> Option<bool> {
        std::env::var(var)
            .ok()
            .map(|v| matches!(v.trim(), "true" | "1"))
    };

    let security = table.get("security");
    let tp_section = security.and_then(|s| s.get("trusted_proxies"));
    let rl_section = security.and_then(|s| s.get("rate_limit"));

    let toml_csv = |section: Option<&toml::Value>, key: &str| -> Vec<String> {
        section
            .and_then(|s| s.get(key))
            .and_then(toml::Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(toml::Value::as_str)
                    .map(std::borrow::ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    let toml_bool = |section: Option<&toml::Value>, key: &str| -> bool {
        section
            .and_then(|s| s.get(key))
            .and_then(toml::Value::as_bool)
            .unwrap_or(false)
    };

    ProxyConflictData {
        new_ranges: parse_csv_env("AUTUMN_SECURITY__TRUSTED_PROXIES__RANGES")
            .unwrap_or_else(|| toml_csv(tp_section, "ranges")),
        new_trust_fwd: parse_bool_env("AUTUMN_SECURITY__TRUSTED_PROXIES__TRUST_FORWARDED_HEADERS")
            .unwrap_or_else(|| toml_bool(tp_section, "trust_forwarded_headers")),
        new_hops: std::env::var("AUTUMN_SECURITY__TRUSTED_PROXIES__TRUSTED_HOPS")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .or_else(|| {
                tp_section
                    .and_then(|s| s.get("trusted_hops"))
                    .and_then(toml::Value::as_integer)
                    .and_then(|v| u32::try_from(v).ok())
            }),
        old_ranges: parse_csv_env("AUTUMN_SECURITY__RATE_LIMIT__TRUSTED_PROXIES")
            .unwrap_or_else(|| toml_csv(rl_section, "trusted_proxies")),
        old_trust_fwd: parse_bool_env("AUTUMN_SECURITY__RATE_LIMIT__TRUST_FORWARDED_HEADERS")
            .unwrap_or_else(|| toml_bool(rl_section, "trust_forwarded_headers")),
    }
}

/// Resolve which deprecated config keys are currently set in this project.
///
/// Uses [`autumn_web::config::detect_deprecated_keys_for`], which seeds the same
/// profile-default base layer the runtime loader applies before merging the
/// file table — so doctor evaluates the *same* layered config the runtime would
/// load (a key set only in a profile default is still detected).
pub(super) fn resolve_deprecations() -> Vec<DoctorDeprecation> {
    use autumn_web::config::{OsEnv, deprecated_config_keys, detect_deprecated_keys_for};

    let (canonical, selected, _profiles) = resolve_active_profiles();
    // As at runtime, only the first existing autumn-{profile}.toml loads, never both spellings.
    let file_table = get_merged_toml_table_runtime(&canonical, &selected);

    detect_deprecated_keys_for(&canonical, &file_table, &OsEnv, deprecated_config_keys())
        .into_iter()
        .map(|f| DoctorDeprecation {
            path: f.path,
            replacement: f.replacement,
            since: f.since,
            remove_in: f.remove_in,
        })
        .collect()
}

/// Resolve the rate-limit key strategy from config/env.
///
/// Priority:
/// 1. `AUTUMN_SECURITY__RATE_LIMIT__KEY_STRATEGY` env var
/// 2. `[security.rate_limit] key_strategy` in `autumn.toml`
pub(super) fn resolve_rate_limit_key_strategy() -> String {
    if let Ok(val) = std::env::var("AUTUMN_SECURITY__RATE_LIMIT__KEY_STRATEGY")
        && !val.is_empty()
    {
        return val;
    }
    std::fs::read_to_string("autumn.toml")
        .ok()
        .and_then(|c| toml::from_str::<toml::Table>(&c).ok())
        .and_then(|t| {
            t.get("security")
                .and_then(|s| s.get("rate_limit"))
                .and_then(|rl| rl.get("key_strategy"))
                .and_then(toml::Value::as_str)
                .filter(|v| !v.is_empty())
                .map(std::borrow::ToOwned::to_owned)
        })
        .unwrap_or_default()
}

/// Detect whether an auth extractor is mounted (i.e. `[auth]` section exists
/// and is not explicitly disabled).
pub(super) fn resolve_auth_extractor_mounted() -> bool {
    if let Ok(val) = std::env::var("AUTUMN_AUTH__ENABLED") {
        return !val.trim().eq_ignore_ascii_case("false");
    }
    std::fs::read_to_string("autumn.toml")
        .ok()
        .and_then(|c| toml::from_str::<toml::Table>(&c).ok())
        .is_some_and(|t| {
            // [auth] section present and not explicitly disabled.
            t.get("auth").is_some_and(|auth| {
                auth.get("enabled")
                    .and_then(toml::Value::as_bool)
                    .unwrap_or(true) // enabled by default when section exists
            })
        })
}

pub(super) fn resolve_optional_signing_secret() -> Option<String> {
    if let Ok(val) = std::env::var("AUTUMN_SECURITY__SIGNING_SECRET")
        && !val.is_empty()
    {
        return Some(val);
    }
    std::fs::read_to_string("autumn.toml")
        .ok()
        .and_then(|c| toml::from_str::<toml::Table>(&c).ok())
        .and_then(|t| {
            t.get("security")
                .and_then(|s| s.get("signing_secret"))
                .and_then(|ss| ss.get("secret"))
                .and_then(toml::Value::as_str)
                .filter(|v| !v.is_empty())
                .map(std::borrow::ToOwned::to_owned)
        })
}

/// Resolve the signing secret the deploy preflight should grade, from the SAME
/// merged active-profile runtime table used for the deploy config and DB URL
/// (base autumn.toml + `[profile.<env>]` + `autumn-<env>.toml`), env first. A
/// secret supplied only in an active profile
/// (`[profile.<env>].security.signing_secret` / `autumn-<env>.toml`) is invisible
/// to the raw top-level `autumn.toml` that [`resolve_optional_signing_secret`]
/// reads, so a raw-table lookup would report it MISSING even though
/// `AutumnConfig::load()` and `autumn deploy check` see it. Never returns/prints
/// the value except to the (secret-safe) grader. Env-var precedence matches the
/// runtime loader.
pub(super) fn resolve_deploy_signing_secret(
    merged: &toml::Table,
    env: &dyn autumn_web::config::Env,
) -> Option<String> {
    if let Ok(val) = env.var("AUTUMN_SECURITY__SIGNING_SECRET")
        && !val.is_empty()
    {
        return Some(val);
    }
    merged
        .get("security")
        .and_then(|s| s.get("signing_secret"))
        .and_then(|ss| ss.get("secret"))
        .and_then(toml::Value::as_str)
        .filter(|v| !v.is_empty())
        .map(std::borrow::ToOwned::to_owned)
}

/// Resolve the `previous_secrets` rotation entries the deploy preflight should
/// grade, from the SAME merged active-profile runtime table used for the current
/// signing secret. `previous_secrets` has no env override in the runtime loader
/// (only `AUTUMN_SECURITY__SIGNING_SECRET` sets the current secret), so it is
/// read from the merged table alone — matching what `AutumnConfig::load()` and
/// `autumn deploy check` see. Never returns/prints the values except to the
/// (secret-safe) grader.
///
/// Returns `Err` on a MALFORMED value — a non-array `previous_secrets` or an
/// array with any non-string element — to mirror `AutumnConfig::load()`, which
/// deserializes this field as `Vec<String>` and hard-fails on the same shapes.
/// An absent key yields `Ok(vec![])`. Empty strings are NOT rejected here
/// (`load()` accepts them; production value-validation is downstream in the
/// grader).
pub(super) fn resolve_deploy_previous_signing_secrets(
    merged: &toml::Table,
) -> Result<Vec<String>, String> {
    let Some(value) = merged
        .get("security")
        .and_then(|s| s.get("signing_secret"))
        .and_then(|ss| ss.get("previous_secrets"))
    else {
        return Ok(vec![]);
    };
    let Some(arr) = value.as_array() else {
        return Err("previous_secrets must be an array of strings".into());
    };
    let mut out = Vec::with_capacity(arr.len());
    for (i, elem) in arr.iter().enumerate() {
        let Some(s) = elem.as_str() else {
            return Err(format!("previous_secrets[{i}] must be a string"));
        };
        out.push(s.to_owned());
    }
    Ok(out)
}

/// Whether any enabled runtime feature requires a configured database pool at
/// startup, resolved from the merged active-profile runtime table (env first).
/// Mirrors the exact backend conditions the runtime enforces:
/// - `jobs.backend = "postgres"` → `job::start_postgres_runtime` requires a pool.
/// - `scheduler.backend = "postgres"` → `scheduler::coordinator_from_config`
///   requires a pool.
/// - `jobs.backend = "sqlite"` / `scheduler.backend = "sqlite"` → the durable
///   `SQLite` queue and lease table live in the app's own database, so both
///   require a pool too (issue #1907).
///
/// Cache, channels, and idempotency have only in-memory/Redis backends (no
/// Postgres variant), so they never require a DB pool.
pub(super) fn resolve_deploy_db_backed_runtime(
    merged: &toml::Table,
    env: &dyn autumn_web::config::Env,
) -> bool {
    let env_var = |key: &str| env.var(key).ok().filter(|value| !value.is_empty());

    let jobs = merged.get("jobs").and_then(toml::Value::as_table);
    let jobs_db_backed = matches!(
        first_env(&env_var, &["AUTUMN_JOBS__BACKEND"])
            .or_else(|| first_toml_string(jobs, &["backend"]))
            .as_deref()
            .map(str::trim),
        Some("postgres" | "sqlite")
    );

    let scheduler = merged.get("scheduler").and_then(toml::Value::as_table);
    let scheduler_db_backed = first_env(&env_var, &["AUTUMN_SCHEDULER__BACKEND"])
        .or_else(|| first_toml_string(scheduler, &["backend"]))
        .as_deref()
        .and_then(autumn_web::config::SchedulerBackend::from_env_value)
        .is_some_and(|backend| {
            matches!(
                backend,
                autumn_web::config::SchedulerBackend::Postgres
                    | autumn_web::config::SchedulerBackend::Sqlite
            )
        });

    jobs_db_backed || scheduler_db_backed
}

pub(super) fn resolve_trusted_hosts() -> Vec<String> {
    if let Ok(val) = std::env::var("AUTUMN_SECURITY__TRUSTED_HOSTS__HOSTS") {
        return val
            .split(',')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(std::borrow::ToOwned::to_owned)
            .collect();
    }
    let table = read_autumn_toml_table().unwrap_or_default();
    let profile = std::env::var("AUTUMN_ENV")
        .ok()
        .or_else(|| std::env::var("AUTUMN_PROFILE").ok())
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();

    let parse_hosts = |root: &toml::Table| {
        root.get("security")
            .and_then(|s| s.get("trusted_hosts"))
            .and_then(|th| th.get("hosts"))
            .and_then(toml::Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(toml::Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                    .map(std::borrow::ToOwned::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };

    if !profile.is_empty()
        && let Some(profile_table) = table
            .get("profile")
            .and_then(|v| v.get(&profile))
            .and_then(toml::Value::as_table)
    {
        let profile_hosts = parse_hosts(profile_table);
        if !profile_hosts.is_empty() {
            return profile_hosts;
        }
    }

    parse_hosts(&table)
}

/// Every env var the runtime recognizes as configuring `[server.tls]`: the
/// cert/key paths plus the tuning knobs. This is the ONLY set that counts as
/// "TLS configured via the environment", kept in lockstep with the keys
/// `apply_server_env_overrides_with_env` reads in `autumn-web`'s config loader
/// (`CERT_PATH`, `KEY_PATH`, `RELOAD_INTERVAL_SECS`, `HANDSHAKE_TIMEOUT_SECS`).
///
/// Detection is deliberately restricted to exactly these keys rather than a
/// broad `AUTUMN_SERVER__TLS__*` prefix scan: an unrelated or mistyped var such
/// as `AUTUMN_SERVER__TLS__ENABLED` does NOT make the runtime materialize
/// `[server.tls]`, so that process serves plain HTTP. Treating it as configured
/// would make `autumn doctor --strict` fail on a missing cert/key for exactly
/// the deployment the server itself accepts. The recognized tuning vars
/// (`RELOAD_INTERVAL_SECS`/`HANDSHAKE_TIMEOUT_SECS`) DO materialize the table, so
/// they must still count.
///
/// Doctor scans these through the profile-aware dotenv overlay (an
/// [`Env`](autumn_web::config::Env), which exposes only `var(key)` lookups, not
/// iteration) so a TLS deployment supplied through `.env`/`.env.<profile>` — or
/// through the real process env, which the overlay layers on top of — is
/// detected.
pub(super) const TLS_ENV_VAR_NAMES: [&str; 4] = [
    "AUTUMN_SERVER__TLS__CERT_PATH",
    "AUTUMN_SERVER__TLS__KEY_PATH",
    "AUTUMN_SERVER__TLS__RELOAD_INTERVAL_SECS",
    "AUTUMN_SERVER__TLS__HANDSHAKE_TIMEOUT_SECS",
];

/// Whether any `[server.tls]` env var is present in `env` (including a
/// tuning-only var). Reads through the passed [`Env`](autumn_web::config::Env), so a var supplied only
/// via the `.env`/`.env.<profile>` overlay counts — the runtime materializes an
/// (otherwise-empty) `[server.tls]` table for it, so doctor must grade it rather
/// than emit a false Pass. Presence of any [`TLS_ENV_VAR_NAMES`] key marks
/// configured; an unrecognized `AUTUMN_SERVER__TLS__*` var does not.
pub(super) fn any_tls_env_var_set_in(env: &dyn autumn_web::config::Env) -> bool {
    TLS_ENV_VAR_NAMES.iter().any(|name| env.var(name).is_ok())
}

/// Pure core of [`resolve_tls_paths`]: decide the resolved cert/key paths from
/// already-extracted sources, so it can be graded in tests without mutating the
/// process environment. `env_*` win over `toml_*` (matching the runtime).
///
/// TLS is "configured" — and therefore worth grading — when the `[server.tls]`
/// section is present OR any recognized [`TLS_ENV_VAR_NAMES`] var is set. A
/// configured deployment missing a cert/key yields `Some((empty, empty))` so the
/// caller reports an actionable "must set both" failure rather than silently
/// skipping.
pub(super) fn resolve_tls_paths_from_sources(
    tls_section_present: bool,
    toml_cert: Option<String>,
    toml_key: Option<String>,
    env_cert: Option<String>,
    env_key: Option<String>,
    any_tls_env: bool,
) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let cert = env_cert.or(toml_cert);
    let key = env_key.or(toml_key);

    if !(tls_section_present || any_tls_env) {
        return None;
    }

    Some((
        std::path::PathBuf::from(cert.unwrap_or_default()),
        std::path::PathBuf::from(key.unwrap_or_default()),
    ))
}

/// Resolve the configured `[server.tls]` cert/key paths, honoring env-var
/// overrides and the active profile's merged config, exactly as the runtime
/// loads them. Returns `None` when TLS is not configured at all.
///
/// The `AUTUMN_SERVER__TLS__*` vars are read through the SAME profile-aware
/// dotenv overlay the sibling checks use (`os_env_with_dotenv_for_profile`), so
/// a cert/key or tuning var supplied via `.env`/`.env.<profile>` — which the
/// runtime loads via `TomlEnvConfigLoader` and would boot a TLS listener from —
/// is visible to doctor instead of being reported as not-configured.
///
/// The merged TOML is resolved through [`resolve_config_path_manifest_aware`],
/// so a `[server.tls]` section present only in the `AUTUMN_MANIFEST_DIR` config
/// (where an installed app keeps `autumn.toml`) is graded, rather than being
/// reported as not-configured because doctor read the CWD instead.
pub(super) fn resolve_tls_paths() -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let (canonical, selected, _) = resolve_active_profiles();
    let merged = get_merged_toml_table_runtime_with(
        &canonical,
        &selected,
        resolve_config_path_manifest_aware,
    );
    let tls = merged
        .get("server")
        .and_then(toml::Value::as_table)
        .and_then(|s| s.get("tls"))
        .and_then(toml::Value::as_table);

    // The profile-aware `.env` overlay: the OS env wins and `.env`/`.env.<profile>` fill keys it
    // lacks. A malformed `.env` falls back to the bare OS env.
    let denv: Box<dyn autumn_web::config::Env> =
        match autumn_web::dotenv::os_env_with_dotenv_for_profile(&canonical) {
            Ok(e) => Box::new(e),
            Err(_) => Box::new(autumn_web::config::OsEnv),
        };

    // Keep empty values: the runtime applies a set-but-empty override as an empty `PathBuf` over
    // the TOML path and fails at startup, so doctor must resolve to the same empty path.
    let env_cert = denv.var("AUTUMN_SERVER__TLS__CERT_PATH").ok();
    let env_key = denv.var("AUTUMN_SERVER__TLS__KEY_PATH").ok();

    let toml_cert = tls
        .and_then(|t| t.get("cert_path"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned);
    let toml_key = tls
        .and_then(|t| t.get("key_path"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned);

    // Only a recognized `[server.tls]` env var (`TLS_ENV_VAR_NAMES`) counts, so a mistyped one such
    // as `AUTUMN_SERVER__TLS__ENABLED` does not fail `--strict` on a plain-HTTP config.
    let any_tls_env = any_tls_env_var_set_in(denv.as_ref());

    resolve_tls_paths_from_sources(
        tls.is_some(),
        toml_cert,
        toml_key,
        env_cert,
        env_key,
        any_tls_env,
    )
}

/// Whether the static `cert_path` / `key_path` KEYS are PRESENT — set in the
/// merged runtime `[server.tls]` TOML or as an env override — regardless of
/// whether the value is empty.
///
/// This mirrors [`autumn_web::config::TlsConfig::validate`], which keys the
/// static-vs-ACME XOR on `cert_path.is_some()` / `key_path.is_some()`: an
/// explicitly-present-but-empty path is `Some("")` at runtime, hence PRESENT.
/// Doctor must gate the XOR on presence, not non-emptiness, or a
/// `[server.tls.acme]` config paired with `cert_path = ""` (or an empty env
/// override) collapses to "absent" and wrongly passes as ACME-only, when the
/// runtime rejects it as a mixed static+ACME config.
pub(super) fn resolve_static_tls_presence() -> (bool, bool) {
    let (canonical, selected, _) = resolve_active_profiles();
    let merged = get_merged_toml_table_runtime(&canonical, &selected);
    let tls = merged
        .get("server")
        .and_then(toml::Value::as_table)
        .and_then(|s| s.get("tls"))
        .and_then(toml::Value::as_table);
    // The same dotenv overlay as `resolve_tls_paths()`: the runtime applies cert/key overrides from
    // `.env`/`.env.<profile>`, and one alongside `[server.tls.acme]` is a mixed static+ACME config
    // it rejects at boot. A malformed `.env` falls back to the bare OS env.
    let denv: Box<dyn autumn_web::config::Env> =
        match autumn_web::dotenv::os_env_with_dotenv_for_profile(&canonical) {
            Ok(e) => Box::new(e),
            Err(_) => Box::new(autumn_web::config::OsEnv),
        };
    let (cert_env, key_env) = static_tls_env_presence_in(denv.as_ref());
    static_tls_presence_from(tls, cert_env, key_env)
}

/// Whether the static `[server.tls]` cert/key env OVERRIDES are PRESENT in `env`
/// (injectable for tests). A set-but-empty value counts as present, mirroring the
/// runtime's `env.var(..).ok()` (an empty override is `Some("")`, a clearing
/// override). Fed the profile-aware dotenv overlay by [`resolve_static_tls_presence`]
/// so a cert/key supplied via `.env`/`.env.<profile>` is detected.
pub(super) fn static_tls_env_presence_in(env: &dyn autumn_web::config::Env) -> (bool, bool) {
    (
        env.var("AUTUMN_SERVER__TLS__CERT_PATH").is_ok(),
        env.var("AUTUMN_SERVER__TLS__KEY_PATH").is_ok(),
    )
}

/// Pure core of [`resolve_static_tls_presence`] (injectable for tests): the
/// `cert_path` / `key_path` keys are present when set in the `[server.tls]` TOML
/// table OR supplied as an env override, independent of an empty value.
pub(super) fn static_tls_presence_from(
    tls: Option<&toml::Table>,
    cert_env_present: bool,
    key_env_present: bool,
) -> (bool, bool) {
    let cert_present = tls.is_some_and(|t| t.contains_key("cert_path")) || cert_env_present;
    let key_present = tls.is_some_and(|t| t.contains_key("key_path")) || key_env_present;
    (cert_present, key_present)
}

/// Resolve `[server.tls]` into the graded [`TlsDoctorData`] for [`check_tls_impl`].
///
/// Offline only: reads `autumn.toml` and the referenced cert/key files, never
/// boots a server or touches the network. When the CLI is built without the
/// `tls` feature the certificate cannot be inspected, so a configured section
/// reports [`TlsDoctorData::FeatureDisabled`] rather than being silently dropped.
///
/// [`check_tls_impl`]: super::config_checks::check_tls_impl
pub(super) fn resolve_tls_doctor_data() -> TlsDoctorData {
    let Some((cert, key)) = resolve_tls_paths() else {
        return TlsDoctorData::NotConfigured;
    };

    if cert.as_os_str().is_empty() || key.as_os_str().is_empty() {
        return TlsDoctorData::Invalid {
            detail: "[server.tls] must set both cert_path and key_path".to_owned(),
        };
    }

    #[cfg(feature = "tls")]
    {
        let now = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        )
        .unwrap_or(i64::MAX);
        match autumn_web::tls::inspect_leaf(&cert, &key, now) {
            Ok(inspection) => TlsDoctorData::Healthy {
                not_yet_valid: inspection.is_not_yet_valid(now),
                expired: inspection.is_expired(now),
                days_until_expiry: inspection.days_until_expiry(now),
            },
            Err(e) => TlsDoctorData::Invalid {
                detail: e.to_string(),
            },
        }
    }
    #[cfg(not(feature = "tls"))]
    {
        let _ = (cert, key);
        TlsDoctorData::FeatureDisabled
    }
}

/// Resolve `[server.tls.client_auth]` into the graded [`ClientAuthDoctorData`].
///
/// Offline only: reads the merged runtime `autumn.toml` and the referenced
/// bundle/CRL, never boots a server or touches the network. `client_auth` is
/// read from the same merged, profile-layered table the sibling ACME check
/// uses, so a section supplied only by an active profile is graded rather than
/// reported as absent.
///
/// Unlike `cert_path`/`key_path`, these keys have no env-var override — the
/// sibling `[server.tls.acme]` sub-table has none either — so the merged TOML
/// is the whole story.
pub(super) fn resolve_client_auth_doctor_data(tls: Option<&toml::Table>) -> ClientAuthDoctorData {
    let section = match tls.and_then(|t| t.get("client_auth")) {
        None => return ClientAuthDoctorData::NotConfigured,
        Some(toml::Value::Table(section)) => section,
        // Present but not a table (`client_auth = "required"`). The schema check validates key
        // names, not value types, and the runtime refuses to deserialize this, so it must fail.
        Some(other) => {
            return ClientAuthDoctorData::Invalid {
                detail: format!(
                    "[server.tls] client_auth must be a table (a `[server.tls.client_auth]` \
                     section); found {other}"
                ),
            };
        }
    };

    // An absent `mode` defaults to `off`, as serde does. A present but unsupported value
    // (`mode = 1`, `mode = "requred"`) fails to deserialize at runtime, so it fails here too.
    let mode = match section.get("mode") {
        None => "off".to_owned(),
        Some(value) => match value.as_str() {
            Some(m @ ("off" | "optional" | "required")) => m.to_owned(),
            _ => {
                return ClientAuthDoctorData::Invalid {
                    detail: format!(
                        "[server.tls.client_auth] mode must be one of \"off\", \"optional\" or \
                         \"required\"; found {value}"
                    ),
                };
            }
        },
    };
    if let Some(detail) = client_auth_key_shape_error(section) {
        return ClientAuthDoctorData::Invalid { detail };
    }
    let required_path_count = section
        .get("required_paths")
        .and_then(toml::Value::as_array)
        .map_or(0, Vec::len);

    if mode == "off" {
        // `ClientAuthConfig::validate` refuses required paths with mode off at boot.
        if required_path_count > 0 {
            return ClientAuthDoctorData::Invalid {
                detail: "[server.tls.client_auth] lists required_paths but mode = \"off\", so no \
                         certificate is ever requested and those routes would reject every \
                         request"
                    .to_owned(),
            };
        }
        return ClientAuthDoctorData::ModeOff;
    }

    let bundle = section
        .get("ca_bundle_path")
        .and_then(toml::Value::as_str)
        .unwrap_or_default();
    if bundle.is_empty() {
        return ClientAuthDoctorData::Invalid {
            detail: format!(
                "[server.tls.client_auth] mode = \"{mode}\" needs ca_bundle_path — the PEM \
                 bundle of client CAs to verify against"
            ),
        };
    }
    let crl = section
        .get("crl_path")
        .and_then(toml::Value::as_str)
        .filter(|p| !p.is_empty());

    // Run the runtime's own checks. Then doctor and startup always agree.
    let validated = toml::Value::Table(section.clone())
        .try_into::<autumn_web::config::ClientAuthConfig>()
        .map_err(|e| e.to_string())
        .and_then(|c| c.validate());
    if let Err(detail) = validated {
        return ClientAuthDoctorData::Invalid { detail };
    }

    grade_client_auth_trust_store(mode, bundle, crl, required_path_count)
}

/// The first `[server.tls.client_auth]` key whose value has the wrong shape.
///
/// Serde refuses each of these, so the app does not start. A key that is
/// present but malformed must not read as absent. The detail names the key and
/// the offending value.
pub(super) fn client_auth_key_shape_error(section: &toml::Table) -> Option<String> {
    let bad = |key: &str, want: &str, value: &toml::Value| {
        Some(format!(
            "[server.tls.client_auth] {key} must be {want}; found {value}"
        ))
    };
    if let Some(value) = section.get("required_paths") {
        let all_strings = value
            .as_array()
            .is_some_and(|a| a.iter().all(toml::Value::is_str));
        if !all_strings {
            return bad("required_paths", "an array of path-prefix strings", value);
        }
    }
    if let Some(value) = section.get("crl_path")
        && value.as_str().is_none_or(|p| p.trim().is_empty())
    {
        return bad("crl_path", "a non-empty string path", value);
    }
    if let Some(value) = section.get("ca_bundle_path")
        && !value.is_str()
    {
        return bad("ca_bundle_path", "a string path", value);
    }
    if let Some(value) = section.get("reload_interval_secs")
        && value.as_integer().is_none_or(|n| n < 0)
    {
        return bad("reload_interval_secs", "a non-negative integer", value);
    }
    None
}

/// Read the CA bundle and any CRL, and grade what they hold.
///
/// Split out of [`resolve_client_auth_doctor_data`], which parses the TOML.
/// This half does the file I/O.
pub(super) fn grade_client_auth_trust_store(
    mode: String,
    bundle: &str,
    crl: Option<&str>,
    required_path_count: usize,
) -> ClientAuthDoctorData {
    #[cfg(feature = "tls")]
    {
        let now = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        )
        .unwrap_or(i64::MAX);
        let cas = match autumn_web::tls::client_auth::inspect_client_ca_bundle(
            std::path::Path::new(bundle),
        ) {
            Ok(cas) => cas,
            Err(e) => {
                return ClientAuthDoctorData::Invalid {
                    detail: e.to_string(),
                };
            }
        };
        let (crl_stale, crl_coverage_gaps) = match crl {
            Some(path) => {
                let path = std::path::Path::new(path);
                let inspection = match autumn_web::tls::client_auth::inspect_crl(path) {
                    Ok(inspection) => inspection,
                    Err(e) => {
                        return ClientAuthDoctorData::Invalid {
                            detail: e.to_string(),
                        };
                    }
                };
                // A CRL set that covers only some of the bundle's CAs makes the runtime refuse to
                // boot (#2706). Both files already loaded above, so this only compares names.
                let gaps = match autumn_web::tls::client_auth::crl_coverage_gaps(
                    std::path::Path::new(bundle),
                    path,
                ) {
                    Ok(gaps) => gaps,
                    Err(e) => {
                        return ClientAuthDoctorData::Invalid {
                            detail: e.to_string(),
                        };
                    }
                };
                (Some(inspection.is_stale(now)), gaps)
            }
            None => (None, Vec::new()),
        };

        let expired_cas: Vec<String> = cas
            .iter()
            .filter(|ca| ca.is_expired(now))
            .map(|ca| ca.subject.clone())
            .collect();
        let near_expiry_cas: Vec<(String, i64)> = cas
            .iter()
            .filter(|ca| !ca.is_expired(now))
            .map(|ca| (ca.subject.clone(), ca.days_until_expiry(now)))
            .filter(|(_, days)| *days <= CLIENT_CA_EXPIRY_WARN_DAYS)
            .collect();

        ClientAuthDoctorData::Healthy {
            mode,
            expired_cas,
            near_expiry_cas,
            ca_count: cas.len(),
            crl_stale,
            crl_coverage_gaps,
            required_path_count,
        }
    }
    #[cfg(not(feature = "tls"))]
    {
        let _ = (mode, bundle, crl, required_path_count);
        ClientAuthDoctorData::FeatureDisabled
    }
}
