//! `deploy rollback`.

use super::proxy::ProxyController;
use autumn_web::config::AutumnConfig;

use super::db_target::with_sqlite_data_contract;
use super::plan::build_rollback_plan;
use super::preflight_run::{collect_fleet_preflight, report_preflight};
use super::resolved::{ResolvedDeployConfig, ssh_executor};
use super::resolved_fleet::{PreflightCheck, ResolvedFleet};
use super::types::{DEPLOY_HOST_MISSING_DETAIL, DeployError};
use super::{exec, fleet, proxy};

/// Perform a real on-demand rollback (issue #1607, Slice 3, AC-4).
///
/// Loads config via the same dotenv-aware path and runs the same preflight as
/// `up`, aborting before touching the server on any failure. It then resolves the
/// previous release on the target ([`exec::resolve_rollback_target`]) — failing
/// loudly and non-zero via [`exec::DeployExecError::NoPreviousRelease`] when
/// there is nothing to roll back to — and drives [`exec::rollback_ops`]: bring the
/// previous slot's unit back up, flip the proxy back to it, repoint `current`, and
/// re-probe `/ready`.
/// `hosts` is the ordered target list, already narrowed by `--only` (issue #1621).
/// With more than one entry this becomes a FLEET rollback: every host, in strict
/// REVERSE declaration order, best-effort-continue. With one entry (or none — a
/// config with no target still flows into the preflight report) it is the
/// pre-#1621 single-host path verbatim.
pub(super) fn run_rollback(
    config: &AutumnConfig,
    resolved: &ResolvedDeployConfig,
    hosts: &[String],
    configured_host_count: usize,
) -> Result<(), DeployError> {
    eprintln!("\u{1F342} autumn deploy rollback\n");

    // Same SQLite data-file contract as `up` (#1909): a release deployed before the data file
    // moved into `shared/` is re-linked at it rather than starting on an empty database.
    let resolved = &with_sqlite_data_contract(resolved, config);

    // The rollback targets, in declaration order. A single-host config resolves to a
    // one-host fleet holding `resolved`.
    let fleet = ResolvedFleet::from_targets(resolved, hosts);
    // Decided once, for both the preflight gate and the driver branch. `is_single()`, not
    // `is_single_host_deploy`: rolling back one host, even a `--only` narrowing, is a
    // single-host rollback with no second host to converge with.
    let fleet_rollback = !fleet.is_single();

    // The same preflight as `up`, before any remote call, so an unreachable host is reported
    // before any host is touched. The gate is narrower than `up`'s: see
    // [`blocking_rollback_failures`].
    let checks = collect_fleet_preflight(config, &fleet, configured_host_count);
    let failed = report_preflight(&checks);
    if blocking_rollback_failures(&checks, fleet_rollback) > 0 {
        return Err(DeployError::PreflightFailed(failed));
    }
    if failed > 0 {
        eprintln!(
            "\u{26A0}\u{FE0F}  {failed} host(s) above did not answer the reachability probe. A \
             ROLLBACK continues without them \u{2014} stopping would leave the hosts that ARE \
             reachable on the release you are leaving \u{2014} but each is reported as NOT \
             rolled back and this command still exits non-zero.\n"
        );
    }

    // Descriptive, not a dry-run gate. These are the steps each host runs.
    eprintln!("Rollback steps:");
    for (i, step) in build_rollback_plan(resolved).iter().enumerate() {
        eprintln!("  {}. [{}] {}", i + 1, step.label, step.description);
    }
    eprintln!();

    let public_port = config.server.port;
    let proxy = proxy::KamalProxyController::new(resolved.readiness_timeout_secs)
        .with_tls_host(resolved.tls_host.clone());

    if fleet_rollback {
        return run_fleet_rollback_with(&checks, &fleet, &proxy, public_port, ssh_executor);
    }

    // A hostless fleet is a config error, not an index panic (#2274).
    let single = fleet
        .hosts
        .first()
        .ok_or_else(|| DeployError::Config(DEPLOY_HOST_MISSING_DETAIL.to_owned()))?;
    let executor = ssh_executor(single)?;

    let rollback_target = exec::resolve_rollback_target(single, public_port, &executor)
        .map_err(|e| DeployError::Exec(e.to_string()))?;
    eprintln!(
        "Rolling back {} to {} ({})\u{2026}\n",
        single.host.as_deref().unwrap_or_default(),
        rollback_target.release_dir,
        rollback_target.slot,
    );

    let ops = exec::rollback_ops(single, &proxy, &rollback_target);
    // A failure at or before the health-gated flip disables the slot it restarted, leaving
    // the original release serving. No marker is written until after the flip.
    let teardown = exec::rollback_teardown_ops(single, &rollback_target);
    exec::execute_rollback(&checks, &ops, &teardown, &executor)
        .map_err(|e| DeployError::Exec(e.to_string()))?;

    eprintln!("\n\u{2705} Rollback complete.");
    Ok(())
}

/// The grader name a per-host reachability row carries. Kept as one constant so
/// the rollback gate below and the skip it implies can never key on different
/// spellings than [`grade_ssh_reachability`] emits.
///
/// [`grade_ssh_reachability`]: super::graders::grade_ssh_reachability
pub(super) const SSH_REACHABILITY_CHECK: &str = "ssh_reachability";

/// Whether a preflight check is a PER-HOST reachability row of a real fleet
/// (issue #1621): the grader name plus a scope, which
/// [`collect_fleet_preflight`] attaches only for a fleet of more than one host.
pub(super) fn is_per_host_reachability(check: &PreflightCheck) -> bool {
    check.name == SSH_REACHABILITY_CHECK && check.scope.is_some()
}

/// How many preflight failures must ABORT a fleet rollback before it touches
/// anything (issue #1621, §3.2).
///
/// `deploy up` refuses the whole rollout if any host fails — AC-7 — because a
/// rollout is a CHANGE, and starting one against a fleet it cannot finish is how a
/// fleet ends up mixed. A rollback is the opposite kind of command: it is recovery,
/// its documented contract is best-effort-continue
/// ([`run_fleet_rollback_with`]), and the host that stopped answering SSH is very
/// often the reason the operator is rolling back at all. Refusing to move the
/// healthy majority off a bad release because one host is dead leaves MORE hosts on
/// the release being abandoned — the exact outcome that contract exists to prevent.
///
/// So exactly one class is downgraded to a reported, non-blocking row: a per-host
/// `ssh_reachability` failure in a real fleet. It is still printed by
/// [`report_preflight`], that host is still skipped and reported as NOT rolled back,
/// and the command still exits non-zero via [`DeployError::FleetRollbackFailed`].
///
/// Everything else keeps the hard gate. A project-wide grader describes the release
/// being rolled back TO rather than one host's reachability, and a SINGLE-host
/// rollback keeps the pre-#1621 gate verbatim (AC-1) — which is what
/// `fleet_rollback` is for: the softening only makes sense when
/// [`run_fleet_rollback_with`] is the code that actually runs, because only it
/// skips-and-reports the unreachable host. The single-host path would sail past the
/// gate straight into an SSH it already knows will fail, so for it EVERY failure
/// blocks, exactly as before #1621. (Pre-#1621 this fell out of the rows being
/// unscoped; since a `--only`-narrowed run now scopes its rows for attribution, the
/// gate keys on the path instead of inferring it.)
pub(super) fn blocking_rollback_failures(checks: &[PreflightCheck], fleet_rollback: bool) -> usize {
    checks
        .iter()
        .filter(|check| check.blocking() && !(fleet_rollback && is_per_host_reachability(check)))
        .count()
}

/// Roll EVERY host in `fleet` back to its previous release, newest first (issue
/// #1621, §3.2).
///
/// The executor factory is injected (generic, never `dyn`, no `Send`/`Sync` bound)
/// so the whole loop is unit-testable against one scripted fake per host.
///
/// Three deliberate differences from the rollout driver, all following from the
/// fact that a rollback is a RECOVERY action rather than a change:
///
/// 1. **Reverse declaration order.** The rollout replaces hosts front to back, so
///    the hosts at the back have been on the new release for the shortest time;
///    undoing them first shrinks the mixed window from the newest end and mirrors
///    the compensation order exactly.
/// 2. **Best-effort continue, never halt.** A host that fails does not stop the
///    others: stopping would leave MORE hosts on the release the operator is trying
///    to leave. Every failure is recorded and reported — never swallowed.
/// 3. **No previous release is not fatal — to the OTHER hosts.** A host that has
///    never been redeployed (or was just added to the fleet) has no marker to roll
///    back to. It is reported as a SKIP rather than as a failed rollback, and it
///    never stops the rest of the fleet.
///
/// **Exit semantics (deliberate):** the command succeeds only when EVERY host
/// rolled back. A host that failed and a host that had nothing to roll back to are
/// distinguished in the table and in the operator's remedy, but both exit non-zero,
/// because the contract of a fleet rollback is that the FLEET returns to its
/// previous release — and a fleet where one host could not follow the others is
/// mixed. Reporting that as success is how a mixed fleet survives an incident
/// unnoticed.
pub(super) fn run_fleet_rollback_with<E, P, F>(
    checks: &[PreflightCheck],
    fleet: &ResolvedFleet,
    proxy: &P,
    public_port: u16,
    make_executor: F,
) -> Result<(), DeployError>
where
    E: exec::DeployExecutor,
    P: ProxyController,
    F: Fn(&ResolvedDeployConfig) -> Result<E, DeployError>,
{
    let total = fleet.hosts.len();
    // One executor per host, built up front: a host with no SSH target is a config error
    // caught before anything is flipped.
    let executors = fleet
        .hosts
        .iter()
        .map(&make_executor)
        .collect::<Result<Vec<E>, DeployError>>()?;

    let names: Vec<String> = fleet
        .hosts
        .iter()
        .map(|cfg| cfg.host.clone().unwrap_or_default())
        .collect();
    eprintln!(
        "Rolling {total} hosts back to their previous release, ONE AT A TIME, NEWEST FIRST \
         (the reverse of `[deploy] hosts` order):\n"
    );

    // The loop overwrites every slot, so this seed value is never observed.
    let mut outcomes = vec![fleet::RollbackOutcome::NoPreviousRelease; total];
    for index in (0..total).rev() {
        let cfg = &fleet.hosts[index];
        let host = names[index].as_str();
        eprintln!("[{}/{total} {host}] rolling back\u{2026}", index + 1);
        // Drop other hosts' reachability rows: another host's failed row would abort this
        // host's `execute_rollback` (see `blocking_rollback_failures`).
        let host_checks: Vec<PreflightCheck> = checks
            .iter()
            .filter(|check| {
                !is_per_host_reachability(check) || check.scope.as_deref() == Some(host)
            })
            .cloned()
            .collect();
        outcomes[index] = if host_checks.iter().any(PreflightCheck::blocking) {
            // Reported, never probed: probing a host that failed a TCP connect would only
            // stall the hosts queued behind it.
            eprintln!(
                "\u{274C} [{host}] did not answer the preflight reachability probe \u{2014} \
                 this host was NOT rolled back. The remaining hosts still are."
            );
            fleet::RollbackOutcome::Failed {
                failed_step: SSH_REACHABILITY_CHECK,
            }
        } else {
            rollback_one_host(
                &host_checks,
                cfg,
                proxy,
                public_port,
                host,
                &executors[index],
            )
        };
        eprintln!();
    }

    for line in fleet::fleet_rollback_summary_lines(&names, &outcomes) {
        eprintln!("{line}");
    }

    let rolled_back = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, fleet::RollbackOutcome::RolledBack))
        .count();
    // Non-zero unless every host came back: a half-rolled-back fleet is mixed and must not
    // report success.
    if rolled_back < total {
        return Err(DeployError::FleetRollbackFailed {
            not_rolled_back: total - rolled_back,
            total,
        });
    }
    eprintln!("\n\u{2705} Fleet rollback complete \u{2014} all {total} hosts restored.");
    Ok(())
}

/// Roll ONE host back to its previous release for a fleet-wide rollback.
///
/// Uses the UNCHANGED on-demand primitives ([`exec::resolve_rollback_target`] →
/// [`exec::rollback_ops`] → [`exec::execute_rollback`], with the same
/// [`exec::rollback_teardown_ops`]), so a fleet rollback is literally N single-host
/// rollbacks and can never drift from the one the operator runs by hand.
///
/// Returns an outcome instead of an error because the caller continues past a
/// failure: the report is the aggregate, and nothing here is swallowed. Only the
/// `&'static str` step LABEL is printed — never the driver's message, which can
/// carry remote output.
pub(super) fn rollback_one_host<E, P>(
    checks: &[PreflightCheck],
    cfg: &ResolvedDeployConfig,
    proxy: &P,
    public_port: u16,
    host: &str,
    executor: &E,
) -> fleet::RollbackOutcome
where
    E: exec::DeployExecutor,
    P: ProxyController,
{
    let target = match exec::resolve_rollback_target(cfg, public_port, executor) {
        Ok(target) => target,
        Err(exec::DeployExecError::NoPreviousRelease) => {
            eprintln!(
                "\u{26A0}\u{FE0F}  [{host}] no previous release recorded \u{2014} nothing to \
                 roll back to on this host; it keeps serving what it is serving now."
            );
            return fleet::RollbackOutcome::NoPreviousRelease;
        }
        Err(err) => {
            let failed_step = fleet::failed_step_label(&err);
            eprintln!(
                "\u{274C} [{host}] could not resolve the previous release (`{failed_step}`) \
                 \u{2014} this host was NOT rolled back. The remaining hosts still are."
            );
            return fleet::RollbackOutcome::Failed { failed_step };
        }
    };
    eprintln!(
        "  \u{2192} {host} returns to {} ({})",
        target.release_dir, target.slot,
    );

    let ops = exec::rollback_ops(cfg, proxy, &target);
    // Same teardown as the on-demand rollback: a failure at or before the health-gated flip
    // disables the slot it restarted, so the host keeps serving what it served before.
    let teardown = exec::rollback_teardown_ops(cfg, &target);
    match exec::execute_rollback(checks, &ops, &teardown, executor) {
        Ok(()) => fleet::RollbackOutcome::RolledBack,
        Err(err) => {
            let failed_step = fleet::failed_step_label(&err);
            eprintln!(
                "\u{274C} [{host}] the rollback FAILED at `{failed_step}` \u{2014} this host \
                 was not restored. The remaining hosts still are."
            );
            fleet::RollbackOutcome::Failed { failed_step }
        }
    }
}
