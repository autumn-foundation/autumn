//! `AUTUMN_*` environment overrides and their parsers.

use std::cell::RefCell;

use super::database::DatabaseFleetConfig;
use super::deploy::DeployConfig;
use super::env::Env;
use super::error::ConfigError;
use super::loader::parse_duration_str;

/// The `AUTUMN_*` keys that set a security control: a whole section by its
/// prefix, or one key by its full name.
///
/// To drop a bad value here would leave a weaker control than the operator
/// asked for, so the loaders refuse it, as they do in `autumn.toml` (#4065).
const SECURITY_KEYS: [&str; 11] = [
    "AUTUMN_SERVER__TLS__",
    "AUTUMN_SECURITY__",
    "AUTUMN_AUTH__",
    "AUTUMN_SESSION__",
    "AUTUMN_CORS__",
    "AUTUMN_BOT_PROTECTION__",
    "AUTUMN_TENANCY__",
    "AUTUMN_CLUSTER__",
    "AUTUMN_IROH__",
    "AUTUMN_ACTUATOR__SENSITIVE",
    "AUTUMN_MAIL__SMTP__TLS",
];

/// The environment that one pass of overrides reads, and the security values
/// that the pass could not read.
pub struct EnvOverrides<'a> {
    env: &'a dyn Env,
    refused: RefCell<Vec<String>>,
}

impl Env for EnvOverrides<'_> {
    fn var(&self, key: &str) -> Result<String, std::env::VarError> {
        self.env.var(key)
    }
}

impl<'a> EnvOverrides<'a> {
    pub const fn new(env: &'a dyn Env) -> Self {
        Self {
            env,
            refused: RefCell::new(Vec::new()),
        }
    }

    /// Report a value that did not parse. The caller keeps the old one.
    ///
    /// A security key is held for [`finish`](Self::finish). Any other key gets
    /// a warning, and so does a blank value, which is an unfilled template
    /// slot. The warning goes to stderr because the config loads before a
    /// `tracing` subscriber exists.
    pub fn invalid(&self, key: &str, value: &str, reason: impl std::fmt::Display) {
        let message = format!("{key}={value:?} is not valid ({reason})");
        let is_security = SECURITY_KEYS.iter().any(|known| key.starts_with(known));
        if is_security && !value.trim().is_empty() {
            self.refused.borrow_mut().push(message);
        } else {
            eprintln!("Warning: {message}, ignoring");
        }
    }

    /// End the pass.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Validation`] that names every refused security value.
    pub(super) fn finish(self) -> Result<(), ConfigError> {
        let refused = self.refused.into_inner();
        if refused.is_empty() {
            Ok(())
        } else {
            Err(ConfigError::Validation(refused.join("; ")))
        }
    }

    /// End the pass for a caller that cannot fail: warn instead.
    pub(super) fn finish_with_warnings(self) {
        for message in self.refused.into_inner() {
            eprintln!("Warning: {message}, ignoring");
        }
    }
}

/// Apply `AUTUMN_DEPLOY__*` environment overrides to an optional deploy config.
///
/// `[deploy]` is a top-level optional section. This materializes it from the
/// environment when any of its keys are set (seeding the documented defaults if
/// the section was absent/`None`), so a CI/VPS deploy can keep the target host
/// out of `autumn.toml` and drive it entirely through `AUTUMN_DEPLOY__*`. Env
/// overrides win over any TOML-provided values.
///
/// Shared by [`AutumnConfig::load`] and `autumn doctor`'s deploy preflight so
/// both surfaces resolve the identical deploy target (host, `ssh_port`, …) for the
/// same environment + profile + TOML.
// Public for autumn-cli's deploy preflight; not a stable API.
#[doc(hidden)]
pub fn apply_deploy_env_overrides(deploy: &mut Option<DeployConfig>, env: &dyn Env) {
    // Presence probe: unless one of these is set, no `[deploy]` table is materialized and an
    // env-only config is silently skipped. Every key parsed below must be listed.
    const KEYS: [&str; 18] = [
        "AUTUMN_DEPLOY__HOST",
        "AUTUMN_DEPLOY__HOSTS",
        "AUTUMN_DEPLOY__USER",
        "AUTUMN_DEPLOY__SSH_PORT",
        "AUTUMN_DEPLOY__APP_NAME",
        "AUTUMN_DEPLOY__APP_DIR",
        "AUTUMN_DEPLOY__SERVICE_NAME",
        "AUTUMN_DEPLOY__READINESS_TIMEOUT_SECS",
        "AUTUMN_DEPLOY__KEEP_RELEASES",
        "AUTUMN_DEPLOY__PROFILE",
        "AUTUMN_DEPLOY__TLS__ENABLED",
        "AUTUMN_DEPLOY__TLS__HOST",
        "AUTUMN_DEPLOY__INSTALL_PROXY",
        "AUTUMN_DEPLOY__BAKE__DURATION_SECS",
        "AUTUMN_DEPLOY__BAKE__INTERVAL_SECS",
        "AUTUMN_DEPLOY__BAKE__MIN_REQUESTS",
        "AUTUMN_DEPLOY__BAKE__MAX_ERROR_RATE",
        "AUTUMN_DEPLOY__BAKE__MAX_P99_MS",
    ];
    if !KEYS.iter().any(|key| env.var(key).is_ok()) {
        return;
    }
    let env = &EnvOverrides::new(env);
    let deploy = deploy.get_or_insert_with(DeployConfig::default);
    // `host` and `hosts` are mutually exclusive (#1621), so a non-empty env spelling clears the
    // TOML alternate below; env wins over TOML. A value blank after trimming (an unfilled
    // template slot such as `AUTUMN_DEPLOY__HOSTS=,`) never clears the other spelling.
    let env_set_host = env
        .var("AUTUMN_DEPLOY__HOST")
        .is_ok_and(|value| !value.trim().is_empty());
    let env_set_hosts = env
        .var("AUTUMN_DEPLOY__HOSTS")
        .is_ok_and(|value| value.split(',').any(|entry| !entry.trim().is_empty()));
    parse_env_option_string(env, "AUTUMN_DEPLOY__HOST", &mut deploy.host);
    // Replaces the whole TOML list. Blank segments are dropped, so `AUTUMN_DEPLOY__HOSTS=` means
    // unset and a stray comma is tolerated; duplicates are rejected by the CLI.
    parse_env_csv(env, "AUTUMN_DEPLOY__HOSTS", &mut deploy.hosts);
    // Env retargeting a single host as a fleet (or back) is an override, not a conflict. With
    // both env spellings set the order is ambiguous, so both survive and
    // `DeployConfig::validate` rejects them.
    if env_set_hosts && !env_set_host {
        deploy.host = None;
    } else if env_set_host && !env_set_hosts {
        deploy.hosts.clear();
    }
    // An env target also wins over `[[deploy.groups]]`. Groups have no env
    // override.
    if env_set_host || env_set_hosts {
        deploy.groups.clear();
    }
    parse_env_string(env, "AUTUMN_DEPLOY__USER", &mut deploy.user);
    parse_env(env, "AUTUMN_DEPLOY__SSH_PORT", &mut deploy.ssh_port);
    parse_env_option_string(env, "AUTUMN_DEPLOY__APP_NAME", &mut deploy.app_name);
    parse_env_option_string(env, "AUTUMN_DEPLOY__APP_DIR", &mut deploy.app_dir);
    parse_env_option_string(env, "AUTUMN_DEPLOY__SERVICE_NAME", &mut deploy.service_name);
    parse_env(
        env,
        "AUTUMN_DEPLOY__READINESS_TIMEOUT_SECS",
        &mut deploy.readiness_timeout_secs,
    );
    parse_env(
        env,
        "AUTUMN_DEPLOY__KEEP_RELEASES",
        &mut deploy.keep_releases,
    );
    parse_env_string(env, "AUTUMN_DEPLOY__PROFILE", &mut deploy.profile);
    // Opt-in TLS for the deploy-managed proxy (#1969).
    parse_env_bool(env, "AUTUMN_DEPLOY__TLS__ENABLED", &mut deploy.tls.enabled);
    parse_env_option_string(env, "AUTUMN_DEPLOY__TLS__HOST", &mut deploy.tls.host);
    // Lets CI deploying to pre-provisioned hosts skip host preparation (#1607).
    parse_env_bool(
        env,
        "AUTUMN_DEPLOY__INSTALL_PROXY",
        &mut deploy.install_proxy,
    );
    // Post-cutover bake (#3069).
    let bake = &mut deploy.bake;
    parse_env(
        env,
        "AUTUMN_DEPLOY__BAKE__DURATION_SECS",
        &mut bake.duration_secs,
    );
    parse_env(
        env,
        "AUTUMN_DEPLOY__BAKE__INTERVAL_SECS",
        &mut bake.interval_secs,
    );
    parse_env(
        env,
        "AUTUMN_DEPLOY__BAKE__MIN_REQUESTS",
        &mut bake.min_requests,
    );
    parse_env_option(
        env,
        "AUTUMN_DEPLOY__BAKE__MAX_ERROR_RATE",
        &mut bake.max_error_rate,
    );
    parse_env_option(env, "AUTUMN_DEPLOY__BAKE__MAX_P99_MS", &mut bake.max_p99_ms);
}

/// The replica lifecycle keys of `[database.fleet]` (issue #3235).
pub(super) fn apply_fleet_replica_env_overrides(
    fleet: &mut DatabaseFleetConfig,
    env: &EnvOverrides,
) {
    let mut retention = Some(fleet.replica_retention_after_delete);
    parse_env_option_duration(
        env,
        "AUTUMN_DATABASE__FLEET__REPLICA_RETENTION_AFTER_DELETE",
        &mut retention,
    );
    fleet.replica_retention_after_delete = retention.unwrap_or_default();
    parse_env(
        env,
        "AUTUMN_DATABASE__FLEET__RESTORE_CHECK_SAMPLE",
        &mut fleet.restore_check_sample,
    );
    parse_env(
        env,
        "AUTUMN_DATABASE__FLEET__REPLICATION_WORKERS",
        &mut fleet.replication_workers,
    );
    parse_env_option_string(
        env,
        "AUTUMN_DATABASE__FLEET__REPLICA_KEY",
        &mut fleet.replica_key,
    );
    parse_env(
        env,
        "AUTUMN_DATABASE__FLEET__MMAP_SIZE",
        &mut fleet.mmap_size,
    );
    parse_env(
        env,
        "AUTUMN_DATABASE__FLEET__CACHE_SIZE_KIB",
        &mut fleet.cache_size_kib,
    );
}

/// The reason for a value that did not parse as `T`, by the type's short name.
fn expected_type<T>() -> String {
    let name = std::any::type_name::<T>();
    format!("expected {}", name.rsplit("::").next().unwrap_or(name))
}

/// [`parse_env`] for a type whose error lists the accepted values.
pub(super) fn parse_env_choice<T: std::str::FromStr<Err: std::fmt::Display>>(
    env: &EnvOverrides,
    key: &str,
    target: &mut T,
) {
    if let Ok(val) = env.var(key) {
        match val.parse::<T>() {
            Ok(v) => *target = v,
            Err(e) => env.invalid(key, &val, e),
        }
    }
}

/// Parse an environment variable into a typed target. A value that does not
/// parse goes to [`EnvOverrides::invalid`].
pub(super) fn parse_env<T: std::str::FromStr>(env: &EnvOverrides, key: &str, target: &mut T) {
    if let Ok(val) = env.var(key) {
        match val.parse::<T>() {
            Ok(v) => *target = v,
            Err(_) => env.invalid(key, &val, expected_type::<T>()),
        }
    }
}

pub(super) fn parse_env_option_string(env: &dyn Env, key: &str, target: &mut Option<String>) {
    if let Ok(val) = env.var(key) {
        *target = if val.is_empty() { None } else { Some(val) };
    }
}

/// Secret-aware variant of [`parse_env_option_string`]: an empty (after
/// trimming) value clears the target, otherwise the trimmed value is wrapped in
/// a [`secrecy::SecretString`] so it is redacted from `Debug` and zeroized on
/// drop.
pub(super) fn parse_env_option_secret(
    env: &dyn Env,
    key: &str,
    target: &mut Option<secrecy::SecretString>,
) {
    if let Ok(val) = env.var(key) {
        let trimmed = val.trim();
        *target = if trimmed.is_empty() {
            None
        } else {
            Some(secrecy::SecretString::from(trimmed.to_owned()))
        };
    }
}

pub(super) fn parse_env_option<T: std::str::FromStr>(
    env: &EnvOverrides,
    key: &str,
    target: &mut Option<T>,
) {
    if let Ok(val) = env.var(key) {
        if val.is_empty() {
            *target = None;
        } else {
            match val.parse::<T>() {
                Ok(v) => *target = Some(v),
                Err(_) => env.invalid(key, &val, expected_type::<T>()),
            }
        }
    }
}

/// Parse a duration env var (`"30s"`, `"500ms"`, or bare milliseconds).
/// An empty value clears the target.
pub(super) fn parse_env_option_duration(
    env: &EnvOverrides,
    key: &str,
    target: &mut Option<std::time::Duration>,
) {
    if let Ok(val) = env.var(key) {
        let val = val.trim();
        if val.is_empty() {
            *target = None;
        } else {
            match parse_duration_str(val) {
                Ok(d) => *target = Some(d),
                Err(e) => env.invalid(key, val, e),
            }
        }
    }
}

pub(super) fn parse_env_string(env: &dyn Env, key: &str, target: &mut String) {
    if let Ok(val) = env.var(key) {
        *target = val;
    }
}

/// Read `AUTUMN_JOBS__BACKEND`. A blank value keeps the configured backend.
/// `JobConfig::validate_backend` refuses an unknown one.
pub(super) fn parse_env_job_backend(env: &EnvOverrides, target: &mut String) {
    if let Ok(val) = env.var("AUTUMN_JOBS__BACKEND") {
        if val.trim().is_empty() {
            env.invalid(
                "AUTUMN_JOBS__BACKEND",
                &val,
                "expected local, postgres, redis or sqlite",
            );
        } else {
            *target = val;
        }
    }
}

pub(super) fn parse_env_bool(env: &EnvOverrides, key: &str, target: &mut bool) {
    if let Ok(val) = env.var(key) {
        match val.as_str() {
            "true" | "1" => *target = true,
            "false" | "0" => *target = false,
            _ => env.invalid(key, &val, "expected true/false"),
        }
    }
}

pub(super) fn parse_env_option_bool(env: &EnvOverrides, key: &str, target: &mut Option<bool>) {
    if let Ok(val) = env.var(key) {
        match val.as_str() {
            "true" | "1" => *target = Some(true),
            "false" | "0" => *target = Some(false),
            _ => env.invalid(key, &val, "expected true/false"),
        }
    }
}

/// CSV env override for a list key. A blank segment is not a list entry.
///
/// * `KEY=` clears the list. A CI or compose template writes that for a value
///   that is not filled in yet.
/// * A trailing or doubled comma is ignored.
///
/// Use [`parse_env_csv_allow_list`] for a key whose empty list allows everything.
pub(super) fn parse_env_csv(env: &dyn Env, key: &str, target: &mut Vec<String>) {
    if let Ok(val) = env.var(key) {
        *target = val
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(ToOwned::to_owned)
            .collect();
    }
}

/// [`parse_env_csv`] for an allow-list whose empty value means "allow all".
///
/// A value with no entries must not turn the check off, so it becomes one blank
/// entry. That entry matches nothing, and the list allows nothing.
pub(super) fn parse_env_csv_allow_list(env: &dyn Env, key: &str, target: &mut Vec<String>) {
    if env.var(key).is_err() {
        return;
    }
    parse_env_csv(env, key, target);
    if target.is_empty() {
        eprintln!(
            "Warning: {key} is set but has no entries, so it allows nothing. \
             Unset it to use the configured list"
        );
        target.push(String::new());
    }
}
