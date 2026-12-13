//! Preflight graders, shared with `autumn doctor`.

use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::time::Duration;

use super::resolved_fleet::PreflightCheck;
use super::types::{DEPLOY_HOST_MISSING_DETAIL, DEPLOY_HOST_MISSING_HINT};

// ── Preflight graders ────────────────────────────────────────────────────────

/// The preflight graders BOTH `autumn deploy check` and `autumn doctor` run, in
/// the order `deploy check` reports them (issue #1621, plan §5.5).
///
/// This is the **single shared source** for the parity invariant that the two
/// surfaces grade the same things. Doctor's own operator-visible check names are
/// mechanically this list with a `deploy_` prefix — see
/// [`DOCTOR_PREFLIGHT_GRADERS`] and the test that pins the derivation.
///
/// `ssh_reachability` is the only PER-HOST grader: a fleet emits one row per host
/// (distinguished by [`PreflightCheck::scope`]) and the other three once, because
/// they grade the project, not the target.
#[allow(clippy::redundant_pub_crate)]
// Not `#[cfg(test)]`: this is the shared source the parity tests check both surfaces
// against, so a test-only copy would invite a third, unchecked list.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const PREFLIGHT_GRADERS: [&str; 4] = [
    "ssh_reachability",
    "signing_secret",
    "database_url",
    "migrate_check",
];

/// `autumn doctor`'s names for [`PREFLIGHT_GRADERS`], in the same order.
///
/// These strings are an operator-visible `doctor --json` contract, so they are
/// spelled out literally (a `const fn` concat is not available for `&'static str`)
/// and pinned against [`PREFLIGHT_GRADERS`] by
/// `doctor_deploy_check_names_are_the_shared_grader_names_prefixed`. The doctor
/// branch indexes THIS array rather than repeating the literals, so a rename can
/// only happen in one place.
///
/// Two doctor deploy checks are deliberately NOT here: `deploy_config` (a
/// doctor-only config-load guard) and `deploy_host` (the OFFLINE host-presence
/// grader, which exists because doctor grades a deploy target without `--online`;
/// `deploy check` subsumes it into `ssh_reachability`, which reports the identical
/// missing-host detail and hint).
#[allow(clippy::redundant_pub_crate)]
pub const DOCTOR_PREFLIGHT_GRADERS: [&str; 4] = [
    "deploy_ssh_reachability",
    "deploy_signing_secret",
    "deploy_database_url",
    "deploy_migrate_check",
];

/// Grade that a deploy target host is configured — a pure, OFFLINE check with no
/// network I/O. This is deliberately split out from [`grade_ssh_reachability`]
/// (which performs a TCP probe) so `autumn doctor` can validate host presence
/// unconditionally — even without `--online` — while keeping the actual TCP
/// connect behind `--online`. A `[deploy]` table with a missing/blank `host`
/// makes `autumn deploy check` fail immediately, so `doctor` must fail on it too
/// rather than green-lighting a config the deploy path rejects.
#[must_use]
pub fn grade_deploy_host_present(host: Option<&str>) -> PreflightCheck {
    match host.map(str::trim).filter(|h| !h.is_empty()) {
        Some(_) => PreflightCheck::pass("deploy_host", "deploy target host is configured"),
        None => PreflightCheck::fail(
            "deploy_host",
            DEPLOY_HOST_MISSING_DETAIL,
            DEPLOY_HOST_MISSING_HINT,
        ),
    }
}

/// Grade that at least one deploy target is configured, across BOTH host
/// spellings (issue #1621) — the fleet sibling of [`grade_deploy_host_present`].
///
/// `hosts` is the validated, ordered list from [`deploy_host_list`]. Used by
/// `autumn doctor`, whose `deploy_host` check must grade a `[deploy] hosts` fleet
/// rather than reporting "no target host configured" because the scalar `host` is
/// unset.
///
/// The empty and single-host cases produce **byte-identical** detail/hint to
/// [`grade_deploy_host_present`], so single-server doctor output is unchanged; only
/// a real fleet gets the extra host enumeration. That enumeration lives in the
/// DETAIL text rather than in per-host check names because `CheckResult.name` is an
/// operator-visible `doctor --json` key (plan §5.2).
///
/// [`deploy_host_list`]: super::resolved::deploy_host_list
#[must_use]
pub fn grade_deploy_hosts_present(hosts: &[String]) -> PreflightCheck {
    match hosts {
        // Delegate so these shapes match the single-host grader exactly.
        [] => grade_deploy_host_present(None),
        [only] => grade_deploy_host_present(Some(only)),
        many => PreflightCheck::pass(
            "deploy_host",
            format!(
                "{} deploy target hosts configured, in rollout order: {}",
                many.len(),
                many.join(", ")
            ),
        ),
    }
}

/// Probe SSH reachability for EVERY configured host and aggregate the result into
/// ONE check (issue #1621) — the shape `autumn doctor` needs.
///
/// `deploy check` reports one `ssh_reachability` row per host (distinguished by
/// [`PreflightCheck::scope`]); doctor cannot, because its `CheckResult.name` is a
/// `&'static str` `--json` key that must stay stable and unique. So doctor grades
/// the same hosts with the same grader and folds the per-host outcomes into the
/// detail text: the NAME set stays identical between the two surfaces (the parity
/// invariant, plan §5.5) while the fleet detail is not lost.
///
/// A single-host list delegates straight through, so its detail/hint are
/// byte-identical to pre-#1621. The check fails when ANY host is unreachable — a
/// rollout touches all of them.
#[must_use]
pub fn grade_fleet_ssh_reachability(
    hosts: &[String],
    ssh_port: u16,
    timeout: Duration,
) -> PreflightCheck {
    match hosts {
        [] => grade_ssh_reachability(None, ssh_port, timeout),
        [only] => grade_ssh_reachability(Some(only.as_str()), ssh_port, timeout),
        many => {
            let graded: Vec<(&str, PreflightCheck)> = many
                .iter()
                .map(|host| {
                    (
                        host.as_str(),
                        grade_ssh_reachability(Some(host.as_str()), ssh_port, timeout),
                    )
                })
                .collect();
            let unreachable: Vec<&str> = graded
                .iter()
                .filter(|(_, check)| !check.passed)
                .map(|(host, _)| *host)
                .collect();
            if unreachable.is_empty() {
                PreflightCheck::pass(
                    "ssh_reachability",
                    format!(
                        "SSH port reachable on all {} fleet hosts: {}",
                        many.len(),
                        many.join(", ")
                    ),
                )
            } else {
                PreflightCheck::fail(
                    "ssh_reachability",
                    format!(
                        "cannot reach {} of {} fleet hosts on port {ssh_port}: {}",
                        unreachable.len(),
                        many.len(),
                        unreachable.join(", ")
                    ),
                    "Confirm the server is up, the SSH port is open, and any firewall allows your IP",
                )
            }
        }
    }
}

/// Grade SSH reachability: a bounded, non-interactive TCP connect to the SSH
/// port. This slice does not shell out to `ssh` (that lands with real remote
/// execution) — an honest "the port is reachable" probe is sufficient here.
///
/// The missing-host case reuses the same detail/hint as the offline
/// [`grade_deploy_host_present`] grader so the two surfaces stay consistent.
#[must_use]
pub fn grade_ssh_reachability(
    host: Option<&str>,
    ssh_port: u16,
    timeout: Duration,
) -> PreflightCheck {
    let Some(host) = host.map(str::trim).filter(|h| !h.is_empty()) else {
        return PreflightCheck::fail(
            "ssh_reachability",
            DEPLOY_HOST_MISSING_DETAIL,
            DEPLOY_HOST_MISSING_HINT,
        );
    };

    let addrs = match (host, ssh_port).to_socket_addrs() {
        Ok(addrs) => addrs.collect::<Vec<_>>(),
        Err(e) => {
            return PreflightCheck::fail(
                "ssh_reachability",
                format!("could not resolve {host}:{ssh_port}: {e}"),
                "Check that `[deploy] host` is a resolvable hostname or a valid IP address",
            );
        }
    };

    if addrs.is_empty() {
        return PreflightCheck::fail(
            "ssh_reachability",
            format!("{host}:{ssh_port} resolved to no addresses"),
            "Check that `[deploy] host` is a resolvable hostname or a valid IP address",
        );
    }

    // Try every resolved address: a dual-stack host may list first an address family this
    // client cannot reach. Fail only when all fail, reporting the last error.
    let mut last_err = None;
    for addr in &addrs {
        match TcpStream::connect_timeout(addr, timeout) {
            Ok(_) => {
                return PreflightCheck::pass(
                    "ssh_reachability",
                    format!("SSH port reachable at {host}:{ssh_port}"),
                );
            }
            Err(e) => last_err = Some(e),
        }
    }

    let detail = last_err.map_or_else(
        || format!("cannot reach {host}:{ssh_port}"),
        |e| format!("cannot reach {host}:{ssh_port}: {e}"),
    );
    PreflightCheck::fail(
        "ssh_reachability",
        detail,
        "Confirm the server is up, the SSH port is open, and any firewall allows your IP",
    )
}

/// Grade signing-secret presence and, in production, strength. Never prints the
/// secret value.
///
/// In a non-production profile a present, non-empty secret is enough. In a
/// production profile the app boot path runs
/// [`autumn_web::security::validate_signing_secret`] and *exits* on a
/// missing/too-short/known-demo secret, so preflight reuses that exact validator
/// to reject the same values here — otherwise `deploy check` would greenlight a
/// release that immediately fails to boot (or ships a known demo secret).
///
/// The app boot path (`fail_fast_on_invalid_signing_secret`) also validates every
/// `previous_secrets` rotation entry with the same validator and exits if any is
/// weak, so preflight validates them too: a strong current secret paired with a
/// `previous_secrets = ["changeme"]` entry would otherwise pass `deploy check`
/// and then fail to boot. The rejection message names the offending rotation
/// entry by position without printing its value.
#[must_use]
pub fn grade_signing_secret(
    secret: Option<&str>,
    previous_secrets: &[String],
    is_production: bool,
) -> PreflightCheck {
    let Some(value) = secret.map(str::trim).filter(|s| !s.is_empty()) else {
        return PreflightCheck::fail(
            "signing_secret",
            "no signing secret configured",
            "Set AUTUMN_SECURITY__SIGNING_SECRET (generate with `openssl rand -hex 32`)",
        );
    };

    if is_production {
        // The same validator as app boot. Do not format the error: its `Display` includes the
        // secret for `KnownWeakValue`.
        use autumn_web::security::{SigningSecretError, validate_signing_secret};
        if let Err(error) = validate_signing_secret(Some(value), true) {
            let detail = match error {
                SigningSecretError::MissingInProduction => {
                    "signing secret is required in production".to_owned()
                }
                SigningSecretError::TooShort { actual, required } => format!(
                    "signing secret is too short ({actual} bytes, minimum {required}) for production"
                ),
                SigningSecretError::KnownWeakValue(_) => {
                    "signing secret is a known demo/template value not allowed in production"
                        .to_owned()
                }
            };
            return PreflightCheck::fail(
                "signing_secret",
                detail,
                "Set a strong AUTUMN_SECURITY__SIGNING_SECRET (generate with `openssl rand -hex 32`)",
            );
        }

        // App boot rejects a weak rotation secret too. Positions are 1-based; values are never
        // printed.
        for (index, previous) in previous_secrets.iter().enumerate() {
            if let Err(error) = validate_signing_secret(Some(previous.as_str()), true) {
                let position = index + 1;
                let detail = match error {
                    SigningSecretError::MissingInProduction => format!(
                        "previous (rotation) signing secret #{position} is empty and not allowed in production"
                    ),
                    SigningSecretError::TooShort { actual, required } => format!(
                        "previous (rotation) signing secret #{position} is too short ({actual} bytes, minimum {required}) for production"
                    ),
                    SigningSecretError::KnownWeakValue(_) => format!(
                        "previous (rotation) signing secret #{position} is a known demo/template value not allowed in production"
                    ),
                };
                return PreflightCheck::fail(
                    "signing_secret",
                    detail,
                    "Remove or rotate out the weak entry in security.signing_secret.previous_secrets (each must be as strong as the current secret)",
                );
            }
        }
    }

    PreflightCheck::pass("signing_secret", "signing secret is configured")
}

/// Grade database-URL presence. Never prints the URL (it may embed credentials).
///
/// The URL is only *required* when the app is database-backed — any of:
/// - a migrations directory exists (the same presence check [`grade_migrate_check`]
///   uses, so the two graders agree), or
/// - a `[database]` section is configured, or
/// - a DB-backed runtime feature is enabled (`db_backed_runtime`) — e.g.
///   `jobs.backend = "postgres"` or `scheduler.backend = "postgres"`, whose
///   startup paths (`job::start_postgres_runtime` /
///   `scheduler::coordinator_from_config`) require a configured pool.
///
/// A zero-dependency, daemon-style app with none of these has nothing to connect
/// to, so the grader passes with a "no database configured" note instead of
/// failing preflight unconditionally.
#[must_use]
pub fn grade_database_url(
    url: Option<&str>,
    migrations_dir: &Path,
    database_configured: bool,
    db_backed_runtime: bool,
) -> PreflightCheck {
    match url.map(str::trim).filter(|u| !u.is_empty()) {
        Some(_) => PreflightCheck::pass("database_url", "database URL is configured"),
        None if !migrations_dir.exists() && !database_configured && !db_backed_runtime => {
            PreflightCheck::pass(
                "database_url",
                "no database configured (nothing to connect to)",
            )
        }
        None => PreflightCheck::fail(
            "database_url",
            "no writable database URL: this app is database-backed (migrations, a \
             `[database]` section, or a Postgres-backed runtime feature such as \
             `jobs.backend`/`scheduler.backend`) and needs a primary/control \
             (`database.primary_url`) or shard-primary URL; `database.replica_url` \
             alone is not a writable target",
            "Set database.primary_url (or database.url) in autumn.toml, or AUTUMN_DATABASE__URL",
        ),
    }
}

/// Grade `migrate check`: reuse the migration safety classifier and fail when a
/// pending migration is unsafe for a live rolling deploy. A project with no
/// migrations directory passes (there is nothing to check).
///
/// Detects the backend from the ambient profile. `autumn deploy` calls
/// [`grade_migrate_check_for`] with the DEPLOY TARGET profile's backend instead
/// (issue #1906 review); this form is for `autumn doctor`, which reports on the
/// project as it stands locally.
#[must_use]
pub fn grade_migrate_check(migrations_dir: &Path) -> PreflightCheck {
    // The app's own backend, so SQLite migrations are judged by SQLite's dialect. The
    // offline detector never reads `.env` and never exits, which `doctor --json` needs.
    grade_migrate_check_for(
        crate::generate::detect_backend_offline(Path::new("."), None),
        migrations_dir,
    )
}

/// [`grade_migrate_check`] against an explicit `backend`, so the grader is
/// testable without a project on disk.
#[must_use]
pub fn grade_migrate_check_for(
    backend: autumn_web::config::DatabaseBackend,
    migrations_dir: &Path,
) -> PreflightCheck {
    if !migrations_dir.exists() {
        return PreflightCheck::pass(
            "migrate_check",
            "no migrations directory (nothing to check)",
        );
    }

    match crate::migrate::check_migrations_in_dir_for(backend, migrations_dir) {
        Ok(reports) => {
            let unsafe_names: Vec<&str> = reports
                .iter()
                .filter(|r| crate::migrate::safety::has_unsafe_findings(&r.up))
                .map(|r| r.name.as_str())
                .collect();
            if unsafe_names.is_empty() {
                PreflightCheck::pass(
                    "migrate_check",
                    format!("{} migration(s) safe for a rolling deploy", reports.len()),
                )
            } else {
                PreflightCheck::fail(
                    "migrate_check",
                    format!(
                        "migration(s) unsafe for a rolling deploy: {}",
                        unsafe_names.join(", ")
                    ),
                    "Run `autumn migrate check` and apply the expand/contract pattern before deploying",
                )
            }
        }
        Err(e) => PreflightCheck::fail(
            "migrate_check",
            format!("could not scan migrations: {e}"),
            "Run `autumn migrate check` to see the full report",
        ),
    }
}
