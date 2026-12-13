//! Bake steps and fleet compensation.

use super::proxy::ProxyController;

use super::output::provision_media_host;
use super::resolved::ResolvedDeployConfig;
use super::types::{
    BAKE_FROZEN, BAKE_ROLLBACK_FAILED, BAKE_ROLLBACK_REFUSED, BAKE_ROLLED_BACK, DeployError,
};
use super::up::{FleetUpInput, HostProbeState};
use super::{bake, exec, fleet};

/// What the rollout does after one host's bake (#3069).
pub(super) enum BakeStep {
    /// No bake, or the bake passed.
    Continue,
    /// A fleet host breached: halt and compensate.
    Halt,
    /// A single host breached; this is the deploy's error.
    Fail(DeployError),
}

/// Bake one host that serves the new release (#3069).
///
/// A first deploy does not bake: it has no previous release to return to. A
/// single host is rolled back here. A fleet host returns [`BakeStep::Halt`],
/// and the fleet compensation rolls it back with the others.
pub(super) fn bake_host<E, P>(
    input: &FleetUpInput<'_, P>,
    index: usize,
    single: bool,
    host_plan: &fleet::HostPlan,
    cfg: &ResolvedDeployConfig,
    slots: &exec::SlotPlan,
    executor: &E,
) -> BakeStep
where
    E: exec::DeployExecutor,
    P: ProxyController,
{
    let Some(policy) = input.bake else {
        return BakeStep::Continue;
    };
    let prefix = if single {
        String::new()
    } else {
        format!(
            "[{}/{} {}] ",
            index + 1,
            input.fleet.hosts.len(),
            host_plan.host
        )
    };
    if matches!(host_plan.mode, fleet::HostMode::First) {
        eprintln!("{prefix}bake skipped: a first deploy has no previous release to roll back to.");
        return BakeStep::Continue;
    }
    let unit = exec::slot_unit_name(&cfg.service_name, slots.candidate_slot);
    let target = bake::BakeTarget {
        port: slots.candidate_port,
        metrics_path: input.metrics_path,
        host_header: input.bake_host,
        unit: &unit,
    };
    let breach = match bake::run(policy, &target, executor, &mut |line| {
        eprintln!("{prefix}{line}");
    }) {
        bake::BakeOutcome::Passed { responses, judged } => {
            if judged {
                eprintln!("{prefix}bake passed ({responses} responses).");
            } else {
                eprintln!(
                    "\u{26A0}\u{FE0F}  {prefix}bake passed with no verdict: {responses} \
                     responses is fewer than {}.",
                    policy.min_requests
                );
            }
            return BakeStep::Continue;
        }
        bake::BakeOutcome::Breached(breach) => breach,
    };
    eprintln!("\n\u{274C} {prefix}bake failed: {breach}\n");
    if !single {
        return BakeStep::Halt;
    }
    let result = if input.auto_rollback {
        match compensate_rollback(cfg, input, slots.public_port, executor) {
            fleet::HostOutcome::CompensatedRollback => BAKE_ROLLED_BACK,
            fleet::HostOutcome::Manual { .. } => BAKE_ROLLBACK_REFUSED,
            _ => BAKE_ROLLBACK_FAILED,
        }
    } else {
        BAKE_FROZEN
    };
    let schema_note = (result == BAKE_ROLLED_BACK && host_plan.migrate == exec::MigrateStep::Run)
        .then_some(fleet::SINGLE_HOST_SCHEMA_AHEAD_NOTE);
    if result != BAKE_ROLLED_BACK
        && let Err(error) = provision_media_host(input.media_cfg, executor)
    {
        // The new release still serves, so it still needs its media host.
        eprintln!("\u{26A0}\u{FE0F}  {error}");
    }
    BakeStep::Fail(DeployError::BakeFailed {
        host: host_plan.host.clone(),
        reason: breach.to_string(),
        result,
        schema_note,
    })
}

/// Compensate a halted rollout: undo every host that is already on the new release,
/// in strict REVERSE rollout order (issue #1621, §4.7, AC-3).
///
/// Three rules are load-bearing:
///
/// 1. **Best-effort CONTINUE.** A failed rollback on host j does not stop host j-1.
///    Stopping would leave MORE hosts on the new release — a bigger mixed fleet,
///    which is the harm AC-3 names.
/// 2. **Never swallowed.** Each host's result is recorded into its outcome slot and
///    reported. This deliberately does NOT reuse [`exec::run_ops`]'s teardown
///    sibling `run_teardown`, whose `let _ = …` is right for cleanup that must not
///    mask a real failure and actively dangerous at fleet scale.
/// 3. **Binaries only.** [`exec::rollback_ops`] and
///    [`exec::first_deploy_teardown_ops`] contain no `migrate` op by construction,
///    so a migration that already ran stays applied. The summary says so out loud.
///
/// Nothing here is new machinery: a redeploy host is compensated with exactly the
/// on-demand `autumn deploy rollback` primitives, and a completed FIRST deploy with
/// the first-deploy teardown (it has no previous release to return to).
pub(super) fn compensate_fleet<E, P>(
    input: &FleetUpInput<'_, P>,
    plan: &fleet::FleetPlan,
    probes: &[HostProbeState],
    executors: &[E],
    outcomes: &mut [fleet::HostOutcome],
) where
    E: exec::DeployExecutor,
    P: ProxyController,
{
    let modes: Vec<fleet::HostMode> = plan.hosts.iter().map(|host| host.mode).collect();
    let actions = fleet::fleet_rollback_set(outcomes, &modes);
    if actions.is_empty() {
        return;
    }

    eprintln!(
        "\u{21A9}\u{FE0F}  Compensating {} host(s) in reverse rollout order \u{2014} BINARIES \
         only; a migration that already ran is NOT rolled back.\n",
        actions.len(),
    );
    for action in actions {
        let index = match action {
            fleet::RollbackAction::Rollback(index)
            | fleet::RollbackAction::Teardown(index)
            | fleet::RollbackAction::Manual(index, _) => index,
        };
        let cfg = &input.fleet.hosts[index];
        let host = plan.hosts[index].host.as_str();
        outcomes[index] = match action {
            fleet::RollbackAction::Rollback(_) => {
                eprintln!(
                    "\u{21A9}\u{FE0F}  [{host}] rolling back to the previous release\u{2026}"
                );
                compensate_rollback(
                    cfg,
                    input,
                    probes[index].slots.public_port,
                    &executors[index],
                )
            }
            fleet::RollbackAction::Teardown(_) => {
                eprintln!(
                    "\u{21A9}\u{FE0F}  [{host}] removing this run's first deploy \
                     (no previous release to return to)\u{2026}"
                );
                compensate_teardown(cfg, input, &probes[index].slots, &executors[index])
            }
            fleet::RollbackAction::Manual(_, reason) => {
                for line in fleet::manual_recovery_lines(cfg, reason) {
                    eprintln!("{line}");
                }
                // An ambiguous-marker host already describes itself more precisely
                // than "manual" does; keep the specific state.
                if matches!(outcomes[index], fleet::HostOutcome::AmbiguousMarkers) {
                    fleet::HostOutcome::AmbiguousMarkers
                } else {
                    fleet::HostOutcome::Manual { reason }
                }
            }
        };
        eprintln!();
    }
}

/// Roll ONE host back to its previous release, with the target-dir precheck
/// (issue #1621, §4.7).
///
/// Every refusal fails CLOSED to [`fleet::HostOutcome::Manual`]: the host stays on
/// the new release and is reported, which is strictly better than flipping it at a
/// release dir we cannot prove exists — that failure lands post-boundary, with no
/// teardown, turning one broken host into two.
///
/// `public_port` is the host's effective public port for this run
/// ([`exec::SlotPlan::public_port`]): the port before a `server.port` move. A
/// legacy two-field marker derives the previous slot's port from it, and the
/// previous release was deployed under that port, not the new one.
pub(super) fn compensate_rollback<E, P>(
    cfg: &ResolvedDeployConfig,
    input: &FleetUpInput<'_, P>,
    public_port: u16,
    executor: &E,
) -> fleet::HostOutcome
where
    E: exec::DeployExecutor,
    P: ProxyController,
{
    let target = match exec::resolve_rollback_target(cfg, public_port, executor) {
        Ok(target) => target,
        // No previous release recorded: a first deploy clears the marker, and older hosts
        // never had one.
        Err(exec::DeployExecError::NoPreviousRelease) => {
            return manual_outcome(cfg, fleet::MANUAL_NO_PREVIOUS_RELEASE);
        }
        // The probe itself could not run: we know nothing, so we change nothing.
        Err(_) => {
            return manual_outcome(cfg, fleet::MANUAL_ROLLBACK_TARGET_UNPROVABLE);
        }
    };
    match exec::probe_rollback_target_dir(&target.release_dir, executor) {
        Ok(exec::ReleaseDirState::Present) => {}
        Ok(exec::ReleaseDirState::Absent) => {
            return manual_outcome(cfg, fleet::MANUAL_ROLLBACK_TARGET_MISSING);
        }
        Ok(exec::ReleaseDirState::Unreadable) | Err(_) => {
            return manual_outcome(cfg, fleet::MANUAL_ROLLBACK_TARGET_UNPROVABLE);
        }
    }

    let ops = exec::rollback_ops(cfg, input.proxy, &target);
    // Same teardown as the on-demand rollback: a failure at or before the health-gated flip
    // disables the slot it restarted, so the host keeps serving what it served before
    // compensation started.
    let teardown = exec::rollback_teardown_ops(cfg, &target);
    match exec::execute_rollback(input.checks, &ops, &teardown, executor) {
        Ok(()) => fleet::HostOutcome::CompensatedRollback,
        Err(err) => {
            let failed_step = fleet::failed_step_label(&err);
            eprintln!(
                "\u{274C} [{}] the compensating rollback FAILED at `{failed_step}` \u{2014} this \
                 host is still on {}. The remaining hosts are still compensated.",
                cfg.host.as_deref().unwrap_or_default(),
                input.release_id,
            );
            fleet::HostOutcome::CompensationFailed { failed_step }
        }
    }
}

/// Remove ONE host's just-completed FIRST deploy (issue #1621, §4.7).
///
/// A first deploy has no `shared/previous-release` marker, so there is nothing to
/// roll back to. The honest compensation is the first-deploy teardown: stop the
/// slot unit, remove this run's release dir, clear the `current` symlink and
/// slot markers, and record `torn down` — [`exec::first_deploy_teardown_ops`],
/// unchanged since #1621. This leaves the host in the nothing-installed state
/// that makes the next `deploy up` correctly take the First path again.
///
/// Driven through [`exec::run_ops`], not `run_teardown`: at fleet scale a silently
/// swallowed cleanup failure is how a host ends up half-removed with nobody told.
///
/// The proxy route is removed as its OWN, SEPARATE step, only once the app
/// teardown above has fully SUCCEEDED (issue #2270), so its public port refuses
/// connections instead of answering 502. Splitting it out like this — rather
/// than folding it into the same op list — is deliberate: a transport failure
/// (the local `ssh` launch itself dying) carries NO op label at all, so if the
/// route removal shared a list with the app teardown, that shape of failure
/// could never be told apart from one on an EARLIER, not-yet-attempted step.
/// Run alone, ANY failure here — a real remote error or a labelless transport
/// one — can only mean one thing: the app is confirmed gone (the first call
/// already returned `Ok`) and only the route is in question. That is reported
/// as its own outcome, [`fleet::HostOutcome::CompensatedTeardownRouteFailed`],
/// never the generic [`fleet::HostOutcome::CompensationFailed`] ("still on the
/// new release, roll it back" — untrue here, and impossible: a first deploy has
/// no previous release to roll back to).
pub(super) fn compensate_teardown<E, P>(
    cfg: &ResolvedDeployConfig,
    input: &FleetUpInput<'_, P>,
    slots: &exec::SlotPlan,
    executor: &E,
) -> fleet::HostOutcome
where
    E: exec::DeployExecutor,
    P: ProxyController,
{
    let app_ops = exec::first_deploy_teardown_ops(cfg, input.release_id, slots);
    if let Err(err) = exec::run_ops(&app_ops, executor) {
        let failed_step = fleet::failed_step_label(&err);
        eprintln!(
            "\u{274C} [{}] removing the first deploy FAILED at `{failed_step}` \u{2014} this \
             host is still on {}. The remaining hosts are still compensated.",
            cfg.host.as_deref().unwrap_or_default(),
            input.release_id,
        );
        return fleet::HostOutcome::CompensationFailed { failed_step };
    }

    let deregister = input.proxy.deregister_op(&cfg.service_name);
    match exec::run_ops(&[deregister], executor) {
        Ok(()) => fleet::HostOutcome::CompensatedTeardown,
        Err(err) => {
            let failed_step = fleet::failed_step_label(&err);
            eprintln!(
                "\u{26A0}\u{FE0F}  [{}] removed the first deploy, but its proxy route removal \
                 FAILED at `{failed_step}` \u{2014} its public port may still answer 502 until it \
                 is redeployed or the route is removed by hand.",
                cfg.host.as_deref().unwrap_or_default(),
            );
            fleet::HostOutcome::CompensatedTeardownRouteFailed { failed_step }
        }
    }
}

/// Decline the automatic rollback for one host, print the by-hand recovery block,
/// and record the reason.
pub(super) fn manual_outcome(
    cfg: &ResolvedDeployConfig,
    reason: &'static str,
) -> fleet::HostOutcome {
    for line in fleet::manual_recovery_lines(cfg, reason) {
        eprintln!("{line}");
    }
    fleet::HostOutcome::Manual { reason }
}
