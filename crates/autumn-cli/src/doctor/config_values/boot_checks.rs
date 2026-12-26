//! The checks boot makes on a config that loaded.
//!
//! The loader accepts more than the app does: the app checks the loaded
//! config again before it serves. Those checks end the app's process, so this
//! module calls the validators behind them. A rule with no public validator
//! is repeated here.
//!
//! An app can have other cargo features than this CLI. A rule that depends on
//! a feature the CLI lacks is left out, so a finding is never about the CLI.

use std::collections::BTreeSet;
use std::panic::{AssertUnwindSafe, catch_unwind};

use autumn_web::AppState;
use autumn_web::actuator::actuator_router;
use autumn_web::config::{AutumnConfig, IdempotencyBackend, split_role_requires_durable_backend};
use autumn_web::redis_tls;
use autumn_web::reexports::axum;
use autumn_web::security::validate_signing_secret;

use crate::doctor::config_checks::check_trusted_hosts_impl;
use crate::doctor::types::CheckStatus;

/// What boot does with a config that loaded.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct BootFindings {
    /// Boot stops, whatever the app's code does.
    pub refused: Vec<String>,
    /// Boot stops, unless the app's code replaces the part.
    pub doubtful: Vec<String>,
}

/// Run every check. All findings are kept, though boot stops at the first.
pub(super) fn boot_findings(config: &AutumnConfig) -> BootFindings {
    let profile = config.profile.as_deref();
    let is_production = matches!(profile, Some("prod" | "production"));
    let refused = [
        tenancy(config),
        config
            .validate_push()
            .err()
            .map(|error| format!("[push]: {error}")),
        previous_secrets(config, is_production),
        idempotency_in_memory(config, is_production),
        submit_token_in_memory(config, is_production),
        idempotency_redis_url(config),
        framework_paths(config),
    ];
    let session = config.session.backend_plan(profile).err().map(|error| {
        format!("{error}: boot stops, unless the app sets its own store with `with_session_store`")
    });
    let storage = config.storage.backend_plan(profile).err().map(|error| {
        format!("{error}: boot stops, unless the app sets its own store with `with_blob_store`")
    });
    BootFindings {
        refused: refused.into_iter().flatten().collect(),
        doubtful: [session, storage, idempotency_database(config)]
            .into_iter()
            .flatten()
            .collect(),
    }
}

/// The refusals that doctor grades in rows of their own, `trusted_hosts` and
/// `process_role_backend`, for a caller that has no such rows.
pub(super) fn refused_in_other_rows(config: &AutumnConfig) -> Vec<String> {
    let is_production = matches!(config.profile.as_deref(), Some("prod" | "production"));
    let hosts = check_trusted_hosts_impl(&config.security.trusted_hosts.hosts, is_production);
    let hosts = (hosts.status == CheckStatus::Fail).then(|| {
        "security.trusted_hosts.hosts is empty: production needs the host names the app serves"
            .to_owned()
    });
    let role = config.resolve_role().ok().and_then(|role| {
        let backend = config.jobs.backend.as_str();
        split_role_requires_durable_backend(role.guard_base(), backend).then(|| {
            format!(
                "role {:?} on jobs.backend = {backend:?}: a split role needs a queue that other \
                 processes share",
                config.role.as_str()
            )
        })
    });
    [hosts, role].into_iter().flatten().collect()
}

fn tenancy(config: &AutumnConfig) -> Option<String> {
    // The CLI has no `jwt` feature. The app has it by default.
    if config.tenancy.source == "jwt" {
        return None;
    }
    config
        .validate_tenancy_source()
        .err()
        .map(|error| error.to_string())
}

/// The current secret has a row of its own, `signing_secret`.
fn previous_secrets(config: &AutumnConfig, is_production: bool) -> Option<String> {
    let secrets = &config.security.signing_secret.previous_secrets;
    secrets.iter().enumerate().find_map(|(index, secret)| {
        let error = validate_signing_secret(Some(secret), is_production).err()?;
        Some(format!(
            "security.signing_secret.previous_secrets[{index}]: {error}"
        ))
    })
}

fn idempotency_in_memory(config: &AutumnConfig, is_production: bool) -> Option<String> {
    let idempotency = &config.idempotency;
    (is_production
        && idempotency.enabled == Some(true)
        && idempotency.backend == IdempotencyBackend::Memory
        && !idempotency.allow_memory_in_production)
        .then(|| {
            "idempotency.backend = \"memory\" is refused in production: set \
             idempotency.backend = \"redis\" or idempotency.allow_memory_in_production = true"
                .to_owned()
        })
}

/// Whether the process mounts the app's routes. A `worker` mounts only the
/// probes and the actuator, so it opens no store for a request.
fn serves_http(config: &AutumnConfig) -> bool {
    config.resolve_role().is_ok_and(|role| role.serves_http())
}

/// Submit tokens are on, and the process takes form submissions.
fn guards_submits(config: &AutumnConfig) -> bool {
    config.security.submit_token.enabled && serves_http(config)
}

fn submit_token_in_memory(config: &AutumnConfig, is_production: bool) -> Option<String> {
    let token = &config.security.submit_token;
    // An inherited `memory` only logs a warning at boot.
    (is_production && guards_submits(config) && token.backend == Some(IdempotencyBackend::Memory))
        .then(|| {
            "security.submit_token.backend = \"memory\" is refused in production: set it to \
             \"redis\", or remove it to use idempotency.backend"
                .to_owned()
        })
}

/// The key that makes boot open an idempotency store on `backend`.
///
/// Submit tokens are on by default and use `idempotency.backend` unless they
/// have their own, so that key counts when `[idempotency]` is off too.
fn idempotency_store_key(
    config: &AutumnConfig,
    backend: IdempotencyBackend,
) -> Option<&'static str> {
    let idempotency = &config.idempotency;
    let token = &config.security.submit_token;
    let guards_submits = guards_submits(config);
    if idempotency.backend == backend
        && (idempotency.enabled == Some(true) || (guards_submits && token.backend.is_none()))
    {
        Some("idempotency.backend")
    } else if guards_submits && token.backend == Some(backend) {
        Some("security.submit_token.backend")
    } else {
        None
    }
}

/// With `[idempotency]` on, boot refuses a blank URL in every role. Only a
/// role that serves HTTP opens the store and parses the URL.
fn idempotency_redis_url(config: &AutumnConfig) -> Option<String> {
    let key = idempotency_store_key(config, IdempotencyBackend::Redis)?;
    let url = config.idempotency.redis.url.as_deref().unwrap_or_default();
    if url.trim().is_empty() {
        return Some(format!(
            "{key} = \"redis\" needs a URL in idempotency.redis.url"
        ));
    }
    if !serves_http(config) {
        return None;
    }
    redis_tls::open_client(url)
        .err()
        .map(|error| format!("idempotency.redis.url: {error}"))
}

fn idempotency_database(config: &AutumnConfig) -> Option<String> {
    let key = idempotency_store_key(config, IdempotencyBackend::Database)?;
    (serves_http(config) && config.database.effective_primary_url().is_none()).then(|| {
        format!(
            "{key} = \"database\" and no database is configured: boot stops, unless the app \
             brings its own pool"
        )
    })
}

/// Mount the probe and actuator paths on a router as the app does.
///
/// axum panics on a path it cannot mount and on a second handler for one
/// path. Its rules have no other public form.
fn framework_paths(config: &AutumnConfig) -> Option<String> {
    let health = &config.health;
    let prefix = actuator_prefix(&config.actuator.prefix);
    let actuator = format!("{prefix}/health");
    let probes = [
        ("health.live_path", &health.live_path),
        ("health.ready_path", &health.ready_path),
        ("health.startup_path", &health.startup_path),
        ("health.path", &health.path),
    ];
    let mut seen = BTreeSet::new();
    let paths = probes
        .into_iter()
        // Two probes can share a path: the first one answers.
        .filter(|(_, path)| health.enabled && seen.insert(*path))
        .chain([("actuator.prefix", &actuator)]);

    let mut router = axum::Router::<()>::new();
    for (key, path) in paths {
        match mount(router, path) {
            Ok(next) => router = next,
            Err(reason) => return Some(format!("{key} (path {path:?}): {reason}")),
        }
    }
    probes
        .into_iter()
        .find(|(_, path)| health.enabled && actuator_serves(config, &prefix, path))
        .map(|(key, path)| format!("{key} (path {path:?}): the actuator has this path"))
}

/// Mount a `GET` handler on `path`, or give axum's reason why it cannot.
fn mount<S>(router: axum::Router<S>, path: &str) -> Result<axum::Router<S>, String>
where
    S: Clone + Send + Sync + 'static,
{
    let handler = axum::routing::get(|| std::future::ready(()));
    catch_unwind(AssertUnwindSafe(|| router.route(path, handler))).map_err(|panic| {
        panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).to_owned()))
            .unwrap_or_else(|| "the path cannot be mounted".to_owned())
    })
}

/// Whether the actuator answers `GET` on `path`.
///
/// The public router has the endpoints under `/actuator`, so the path is
/// tried there under the same suffix.
fn actuator_serves(config: &AutumnConfig, prefix: &str, path: &str) -> bool {
    let Some(suffix) = path
        .strip_prefix(prefix)
        .filter(|suffix| suffix.starts_with('/'))
    else {
        return false;
    };
    // That router always has the scrape endpoint. The app's has it when
    // `actuator.prometheus` is on.
    if suffix == "/prometheus" && !config.actuator.prometheus {
        return false;
    }
    let actuator = actuator_router::<AppState>(config.actuator.sensitive);
    mount(actuator, &format!("/actuator{suffix}")).is_err()
}

/// The prefix as the app reads it: `ops`, `/ops` and `/ops/` are one prefix,
/// and `/` is none.
fn actuator_prefix(prefix: &str) -> String {
    let prefix = prefix.trim().trim_end_matches('/');
    if prefix.is_empty() || prefix.starts_with('/') {
        prefix.to_owned()
    } else {
        format!("/{prefix}")
    }
}

#[cfg(test)]
mod tests;
