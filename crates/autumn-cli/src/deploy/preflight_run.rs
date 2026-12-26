//! Preflight collection and reporting.

use autumn_web::config::AutumnConfig;
use std::path::Path;

use super::db_target::resolve_writable_db_url;
use super::graders::{
    grade_database_url, grade_migrate_check_for, grade_signing_secret, grade_ssh_reachability,
};
use super::host_config::check_host_config;
use super::output::build_env_file;
use super::release_files::{grade_group_roles, locate_manifest_uploads, manifest_preflight_notice};
use super::resolved::{ResolvedDeployConfig, canonicalize_deploy_profile};
use super::resolved_fleet::{PreflightCheck, ResolvedFleet, is_single_host_deploy};
use super::sqlite_data::grade_sqlite_data_persistence;
use super::types::{DeployError, MIGRATIONS_DIR, SSH_PROBE_TIMEOUT};

/// Collect all preflight graders for the resolved config against the loaded
/// runtime configuration.
///
/// Exactly ONE of the four graders is host-specific (`ssh_reachability`); the
/// other three grade the project, not the target. The split is made explicit by
/// [`collect_project_preflight`] so a fleet can run the host grader per host and
/// the project graders once ([`collect_fleet_preflight`]) without re-deriving —
/// and so a single-host run keeps this exact order and text.
pub(super) fn collect_preflight(
    config: &AutumnConfig,
    resolved: &ResolvedDeployConfig,
) -> Vec<PreflightCheck> {
    let mut checks = vec![grade_ssh_reachability(
        resolved.host.as_deref(),
        resolved.ssh_port,
        SSH_PROBE_TIMEOUT,
    )];
    checks.extend(collect_project_preflight(config, resolved));
    checks
}

/// The preflight graders that are fleet-wide by nature: they grade the project's
/// signing secret, database URL and pending migrations, none of which vary per
/// host. A fleet runs these ONCE (issue #1621, AC-7).
pub(super) fn collect_project_preflight(
    config: &AutumnConfig,
    resolved: &ResolvedDeployConfig,
) -> Vec<PreflightCheck> {
    // Any connection URL marks the app as database-backed, so a missing writable URL fails
    // preflight. A DB-free app (no URLs, no shards, no migrations) passes.
    let database_configured = config.database.url.is_some()
        || config.database.primary_url.is_some()
        || config.database.replica_url.is_some()
        || config.database.has_shards();
    let mut checks = vec![
        // Grade against the profile the host boots under (`resolved.profile`, default `prod`),
        // not the local CLI profile, so a weak secret fails here rather than at boot on the
        // host.
        grade_signing_secret(
            config.security.signing_secret.secret.as_deref(),
            &config.security.signing_secret.previous_secrets,
            // `resolved.profile` keeps the raw spelling for `AUTUMN_ENV`; canonicalize it for
            // grading so `PROD` or ` production ` gets the production rules.
            is_production_profile(Some(&canonicalize_deploy_profile(&resolved.profile))),
        ),
        grade_database_url(
            resolve_writable_db_url(&config.database),
            Path::new(MIGRATIONS_DIR),
            database_configured,
            requires_database_pool(config),
        ),
        // Detect the backend from the target-profile config, which includes `.env.<profile>`,
        // so a project that is SQLite in prod and Postgres in dev gets SQLite rules.
        grade_migrate_check_for(
            resolve_writable_db_url(&config.database)
                .and_then(autumn_web::config::DatabaseBackend::detect)
                .unwrap_or(autumn_web::config::DatabaseBackend::Postgres),
            Path::new(MIGRATIONS_DIR),
        ),
    ];
    // Only a SQLite app gets this row.
    checks.extend(grade_sqlite_data_persistence(
        resolve_writable_db_url(&config.database),
        resolved,
    ));
    checks
}

/// Preflight for a whole fleet: `ssh_reachability` **per host**, then the three
/// project-wide graders **once** (issue #1621, AC-7).
///
/// A single-host fleet returns exactly [`collect_preflight`]'s vector, so its
/// report is byte-identical to pre-#1621 (AC-1). For a real fleet each per-host row
/// additionally carries [`PreflightCheck::scope`], so `report_preflight` can render
/// `✅ ssh_reachability (web-2): …` without the grader NAME — a `doctor --json`
/// contract — ever becoming host-specific.
///
/// **No fleet grader ever returns `deferred`** (plan §5.3, pinned by
/// `no_fleet_preflight_grader_returns_deferred`): `report_preflight` treats deferred
/// as a non-blocking warning while doctor maps it to a hard `Fail`, so a deferring
/// fleet grader would make `doctor --strict` reject a config `deploy check` accepts.
/// These graders pass or they fail.
///
/// The probes run SERIALLY here: they are a bounded TCP connect each, the report
/// must come out in declaration order, and threading them would put a `Sync` bound
/// on machinery the `RefCell`-based recording fake cannot satisfy. Parallelising
/// the pure TCP graders is a later, isolated change.
pub(super) fn collect_fleet_preflight(
    config: &AutumnConfig,
    fleet: &ResolvedFleet,
    configured_host_count: usize,
) -> Vec<PreflightCheck> {
    let Some(shared) = fleet.hosts.first() else {
        // Unreachable today: `from_targets` keeps a `None`-host entry, so an unconfigured
        // `[deploy]` reports `ssh_reachability` below (#2274). Still return a failing check:
        // callers abort on the failure count, and zero checks would let the run reach
        // `fleet.hosts[0]` and panic.
        return vec![grade_ssh_reachability(None, 0, SSH_PROBE_TIMEOUT)];
    };
    if is_single_host_deploy(fleet, configured_host_count) {
        return collect_preflight(config, shared);
    }
    let mut checks: Vec<PreflightCheck> = fleet
        .hosts
        .iter()
        .map(|cfg| {
            grade_ssh_reachability(cfg.host.as_deref(), cfg.ssh_port, SSH_PROBE_TIMEOUT)
                // Only a real fleet reaches here; the single-host branch returned above.
                .scoped(cfg.host.clone())
        })
        .collect();
    checks.extend(collect_project_preflight(config, shared));
    checks
}

/// The preflight of `deploy up` and `deploy check`: [`collect_fleet_preflight`]
/// plus `deploy_group_roles`. A rollback does not run the role check: it
/// starts a release with the role file that release shipped with.
pub(super) fn collect_rollout_preflight(
    config: &AutumnConfig,
    fleet: &ResolvedFleet,
    configured_host_count: usize,
) -> Vec<PreflightCheck> {
    let mut checks = collect_fleet_preflight(config, fleet, configured_host_count);
    checks.extend(grade_group_roles(config, fleet));
    checks
}

/// Whether the active profile is production, matching the exact rule the app boot
/// path uses in `fail_fast_on_invalid_signing_secret`
/// (`matches!(config.profile.as_deref(), Some("prod" | "production"))`).
#[must_use]
// `pub(crate)`: used by `doctor`. clippy flags it as redundant (private module,
// bin-only crate).
#[allow(clippy::redundant_pub_crate)]
pub fn is_production_profile(profile: Option<&str>) -> bool {
    matches!(profile, Some("prod" | "production"))
}

/// Whether any enabled runtime feature requires a configured Postgres pool at
/// startup, mirroring the exact backend conditions the runtime enforces:
/// - `jobs.backend = "postgres"` → `job::start_postgres_runtime` calls
///   `state.pool().ok_or(...)` and errors without a pool.
/// - `scheduler.backend = "postgres"` → `scheduler::coordinator_from_config`
///   calls `state.pool().ok_or(...)` and errors without a pool.
/// - `jobs.backend = "sqlite"` / `scheduler.backend = "sqlite"` → the durable
///   `SQLite` queue and the lease table live in the app's own database, so both
///   error without a pool too (issue #1907).
///
/// Cache, channels, and idempotency have only in-memory/Redis backends (no
/// database variant), so they never require a DB pool and are deliberately not
/// included here.
#[must_use]
pub(super) fn requires_database_pool(config: &AutumnConfig) -> bool {
    matches!(config.jobs.backend.as_str(), "postgres" | "sqlite")
        || matches!(
            config.scheduler.backend,
            autumn_web::config::SchedulerBackend::Postgres
                | autumn_web::config::SchedulerBackend::Sqlite
        )
}

/// The label a preflight line leads with: the stable grader name, plus the fleet
/// host in parentheses when the check is scoped (issue #1621, plan §5.2).
///
/// Pure so the fleet rendering rule is testable without capturing stderr. An
/// unscoped check (every check in a single-host deploy, and every project-wide
/// grader in a fleet) renders as the bare name — byte-identical to pre-#1621.
pub(super) fn preflight_label(check: &PreflightCheck) -> String {
    check.scope.as_ref().map_or_else(
        || check.name.to_owned(),
        |scope| format!("{} ({scope})", check.name),
    )
}

/// Print each preflight check as a pass/fail line and return the failure count.
/// Shared by `check` and `up` so both surfaces report graders identically.
pub(super) fn report_preflight(checks: &[PreflightCheck]) -> usize {
    let mut failed = 0_usize;
    for check in checks {
        let label = preflight_label(check);
        if check.passed {
            eprintln!("\u{2705} {label}: {}", check.detail);
        } else if check.deferred {
            // Verified by the service at runtime, so it warns and never aborts the deploy.
            eprintln!("\u{26A0}\u{FE0F}  {label}: {}", check.detail);
            if let Some(hint) = check.hint {
                eprintln!("   \u{2192} {hint}");
            }
        } else {
            failed += 1;
            eprintln!("\u{274C} {label}: {}", check.detail);
            if let Some(hint) = check.hint {
                eprintln!("   \u{2192} {hint}");
            }
        }
    }
    eprintln!();
    failed
}

/// Refuse the rollout if any preflight check failed (issue #1621, AC-7).
///
/// `run_up` calls this right after `collect_fleet_preflight`, before it
/// builds any executor. A failing host stops the rollout before it
/// touches a server. Split into its own function so a test can drive
/// this exact decision with no disk and no network (issue #2269).
pub(super) fn refuse_if_preflight_failed(checks: &[PreflightCheck]) -> Result<(), DeployError> {
    let failed = report_preflight(checks);
    if failed > 0 {
        return Err(DeployError::PreflightFailed(failed));
    }
    Ok(())
}

/// Run the preflight over EVERY configured host and report it (issue #1621, AC-7).
///
/// `hosts` is the ordered target list from [`deploy_host_list`]. With more than one
/// entry the per-host `ssh_reachability` grader runs once per host — so an
/// unreachable host in position 3 is named before any host is touched — and the
/// three project-wide graders run once. With at most one entry this is the
/// pre-#1621 single-host report verbatim, down to the absent `scope` suffix (AC-1;
/// proved by `deploy_check_output_is_identical_for_host_and_a_single_entry_hosts_list`).
///
/// Also prints the same config-manifest notice `deploy up` prints (#1952
/// check/up parity) — a confirmation naming the manifest(s) that will be
/// uploaded, or a loud warning when there is no local `autumn.toml` at all.
/// Purely informational: it is not one of the graded `checks` and never
/// affects the failure count or exit code.
///
/// [`deploy_host_list`]: super::resolved::deploy_host_list
pub(super) fn run_check(
    config: &AutumnConfig,
    resolved: &ResolvedDeployConfig,
    hosts: &[String],
    configured_host_count: usize,
) -> Result<(), DeployError> {
    eprintln!("\u{1F342} autumn deploy check\n");

    let fleet = ResolvedFleet::from_targets(resolved, hosts);
    let mut checks = collect_rollout_preflight(config, &fleet, configured_host_count);
    let manifests = locate_manifest_uploads(resolved);
    checks.push(check_host_config(
        resolved,
        &fleet,
        &build_env_file(config, resolved),
        &manifests,
    ));
    let failed = report_preflight(&checks);

    // Print the manifest notice `up` prints (#1952), so `check` catches a missing
    // autumn.toml before `up` runs. Informational: it does not affect `failed`.
    eprintln!("{}", manifest_preflight_notice(&manifests));

    if failed == 0 {
        let warnings = checks.iter().filter(|check| check.deferred).count();
        if warnings == 0 {
            eprintln!("\u{2705} All {} preflight check(s) passed.", checks.len());
        } else {
            eprintln!(
                "\u{2705} No preflight check failed; {warnings} of {} gave a warning.",
                checks.len()
            );
        }
        Ok(())
    } else {
        eprintln!(
            "\u{274C} {failed} of {} preflight check(s) failed.",
            checks.len()
        );
        Err(DeployError::PreflightFailed(failed))
    }
}
