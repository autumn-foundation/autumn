//! The `deploy up` driver.

use super::proxy::ProxyController;

use super::alerts::{emit_fleet_halted_alert, fleet_halted};
use super::bake_compensate::{BakeStep, bake_host, compensate_fleet};
use super::fleet_refusals::{
    fleet_auto_migrate_warning, fleet_shared_backend_warning, refuse_media_fleet,
    refuse_sqlite_fleet, refuse_tls_fleet,
};
use super::output::{check_media_host_preflight, media_binary_install_ops, provision_media_host};
use super::plan::{push_role_env_op, render_app_unit};
use super::resolved::ResolvedDeployConfig;
use super::resolved_fleet::is_single_host_deploy;
use super::types::{DEPLOY_HOST_MISSING_DETAIL, DeployError};
use super::up::{FleetUpInput, HostProbeState, probe_host_for_up};
use super::{bake, exec, fleet};

/// Drive the rollout: probe every host, plan, then replace the hosts ONE AT A TIME
/// (issue #1621, AC-2/AC-3/AC-4).
///
/// The executor factory is injected (generic, never `dyn`, and with no `Send`/`Sync`
/// bound) so a test can drive the whole loop — probe, plan, per-host execute — with
/// one scripted fake per host. Production hands it an `SshExecutor` per target.
///
/// Structure that is load-bearing rather than stylistic:
///
/// - **Every host is probed before ANY host is mutated.** All the fail-closed
///   refusals live in that phase, so a drifted host in position 3 refuses the whole
///   rollout with hosts 1 and 2 untouched.
/// - **Each host's ops are executed by their OWN `execute_*` call.** Two hosts' op
///   vectors are never concatenated: `execute_with_teardown` resolves the
///   auto-rollback boundary with the FIRST matching label, so a flat vector would
///   classify every later host's pre-flip failure as post-boundary and silently
///   disable teardown.
/// - **A failure HALTS the rollout, then compensates** (issue #1621, §4.6/§4.7).
///   Hosts after the failing one are never touched, and the hosts that already cut
///   over are rolled back in reverse order so the fleet converges on ONE version —
///   binaries only; a migration that already ran is never undone. The one exception
///   is a post-boundary HOUSEKEEPING failure (`record-proxy-options`, `drain-old`,
///   `prune`): the host is live and healthy on the new release, so the rollout
///   warns, marks it degraded, and CONTINUES. For a failed `drain-old`, the
///   driver retries one time. It continues only when the old slot stopped
///   (#2279). A rollout whose only failures are housekeeping therefore succeeds
///   (`Ok`) with degraded hosts named in the state table — rolling a whole fleet
///   back because an `rm -rf` of old release dirs failed would be a
///   self-inflicted outage.
///
/// **N = 1 is exempt from all of it.** A single-host config takes the pre-#1621
/// path verbatim: the raw executor error, no fleet vocabulary, no state table, no
/// compensation (there is no other host to converge with, and its own boundary
/// teardown already ran). That is AC-1, and it is why the `single` branches below
/// are not cosmetic. One exception (#2276): when the binaries went back after
/// `migrate`, the error gets one schema note ([`fleet::single_host_schema_note`]).
#[allow(clippy::too_many_lines)]
pub(super) fn run_up_with<E, P, F>(
    input: &FleetUpInput<'_, P>,
    make_executor: F,
) -> Result<(), DeployError>
where
    E: exec::DeployExecutor,
    P: ProxyController,
    F: Fn(&ResolvedDeployConfig) -> Result<E, DeployError>,
{
    let fleet = input.fleet;
    // Single means the config declares one host. A `--only`-narrowed fleet is not single:
    // see [`FleetUpInput::configured_host_count`].
    let single = is_single_host_deploy(fleet, input.configured_host_count);
    let total = fleet.hosts.len();

    // ── FLEET-WIDE FAIL-CLOSED REFUSALS ──────────────────────────────────────
    // These topologies cannot be deployed safely, so refuse before any executor is built.
    refuse_sqlite_fleet(input.configured_host_count, input.db.sqlite)
        .map_err(DeployError::Config)?;
    refuse_media_fleet(input.configured_host_count, input.media_cfg.enabled)
        .map_err(DeployError::Config)?;
    // `first()`, not `[0]`: an empty `hosts` must surface as the missing-host config error,
    // never as an index panic.
    let shared = fleet
        .hosts
        .first()
        .ok_or_else(|| DeployError::Config(DEPLOY_HOST_MISSING_DETAIL.to_owned()))?;
    refuse_tls_fleet(input.configured_host_count, shared.tls_enabled)
        .map_err(DeployError::Config)?;
    // A warning, not a refusal: hosts racing to auto-migrate at boot is a hazard, not a
    // certainty, and refusing would break an existing single-host user's scale-up.
    if let Some(warning) = fleet_auto_migrate_warning(
        input.configured_host_count,
        input.db.auto_migrate,
        input.db.auto_migrate_in_production,
    ) {
        eprintln!("\u{26A0}\u{FE0F}  {warning}\n");
    }
    // Also a warning: the in-process job queue and scheduler are the defaults and are
    // correct on one host.
    if let Some(warning) = fleet_shared_backend_warning(
        input.configured_host_count,
        input.jobs_backend,
        input.scheduler_in_process,
    ) {
        eprintln!("\u{26A0}\u{FE0F}  {warning}\n");
    }

    // One executor per host, reused for that host's read-only probe and its execution.
    let executors = fleet
        .hosts
        .iter()
        .map(&make_executor)
        .collect::<Result<Vec<E>, DeployError>>()?;

    // MediaMTX host preflight (#1974): read-only checks before the app deploy, so a bad media
    // host fails with nothing written. Provisioning (config, unit, restart) waits until the
    // app cutover succeeds, so a rolled-back deploy never touches the MediaMTX unit.
    //
    // A media-enabled fleet is refused above, so with media on the config declares exactly
    // one host and `executors[0]` is it. With media off this is a no-op.
    check_media_host_preflight(input.media_cfg, input.ffmpeg_bin, &executors[0])?;

    // ── ALL-HOSTS PROBE (read-only, serial, rollout order) ───────────────────
    // Nothing in the fleet is mutated by this phase.
    let probes = fleet
        .hosts
        .iter()
        .zip(&executors)
        .map(|(cfg, executor)| probe_host_for_up(cfg, input, executor))
        .collect::<Result<Vec<HostProbeState>, DeployError>>()?;

    let modes: Vec<fleet::HostMode> = probes.iter().map(|probe| probe.mode).collect();
    let plan = fleet::plan_fleet(fleet, &modes).map_err(|e| DeployError::Config(e.to_string()))?;

    if !single {
        for line in fleet::fleet_rollout_lines(&plan, input.release_id) {
            eprintln!("{line}");
        }
        eprintln!();
    }

    // ── EXECUTION (serial, one host at a time, rollout order) ────────────────
    let mut outcomes = vec![fleet::HostOutcome::Untouched; total];
    // Degraded hosts are recorded outside `outcomes`: compensation can overwrite a degraded
    // host's outcome, and a failed `record-proxy-options`, which fails its next deploy
    // closed, must still be reported.
    let mut degraded: Vec<(String, &'static str)> = Vec::new();
    // Set when the rollout stops. Compensation runs after the loop, from the final per-host
    // outcomes.
    let mut halt: Option<(String, &'static str)> = None;
    for (index, host_plan) in plan.hosts.iter().enumerate() {
        let cfg = &fleet.hosts[index];
        let state = &probes[index];
        let executor = &executors[index];

        let release_dir = format!("{}/{}", cfg.releases_dir(), input.release_id);
        let unit = render_app_unit(
            cfg,
            &release_dir,
            state.slots.candidate_port,
            state.slots.candidate_slot,
        );
        let mut ops = fleet::host_ops(
            host_plan,
            &fleet::HostOpsInput {
                cfg,
                proxy: input.proxy,
                unit: &unit,
                env_file: input.env_file,
                binary_local: input.binary,
                manifests: input.manifests,
                release_id: input.release_id,
                slots: &state.slots,
                reregister_options: &state.reregister_options,
            },
        );
        push_role_env_op(&mut ops, &release_dir, cfg.role.as_deref());
        // Repair a drifted live-slot marker before the cutover's record-previous-release reads
        // it. Use `state.slots.public_port`, the port the live release actually binds (the
        // old port across a `server.port` move, #2073), not `input.public_port`.
        if state.repair {
            ops.insert(
                0,
                exec::live_slot_marker_repair_op(
                    cfg,
                    state.slots.live_slot,
                    state.slots.public_port,
                ),
            );
        }
        // Install the MediaMTX binary (#1974); empty when media is off. It only adds a file at
        // an empty path, so it is safe before cutover. Each insert goes in front, so the
        // final order is proxy install, MediaMTX install, marker repair, deploy ops.
        ops.splice(0..0, media_binary_install_ops(input.media_cfg));
        // Host preparation (#1607): install a missing reverse-proxy binary first, since every
        // later op needs it. Doing it here, not in the read-only probe, keeps every host
        // untouched until all are graded and makes a failed install an ordinary pre-cutover
        // failure.
        if state.needs_proxy_install {
            eprintln!(
                "{}host preparation: {}",
                if single {
                    String::new()
                } else {
                    format!("host {}: ", host_plan.host)
                },
                input.proxy.binary_install_note(),
            );
            let install = input.proxy.binary_install_ops().unwrap_or_default();
            ops.splice(0..0, install);
        }
        // A first-deploy teardown also unlinks `current` and clears the live-slot marker. Left
        // behind, they send the next `deploy up` down the redeploy path with nothing serving.
        let teardown = match host_plan.mode {
            // The failure boundary is the health-gated `proxy-route` op, so on failure the
            // route was never established and there is nothing to deregister (#2270).
            fleet::HostMode::First => {
                exec::first_deploy_teardown_ops(cfg, input.release_id, &state.slots)
            }
            fleet::HostMode::Redeploy => {
                exec::candidate_teardown_ops(cfg, input.release_id, &state.slots)
            }
        };

        if single {
            eprintln!(
                "Deploying release {} to {} ({})\u{2026}\n",
                input.release_id, host_plan.host, state.banner,
            );
        } else {
            eprintln!(
                "[{}/{total} {}] deploying release {} ({})\u{2026}",
                index + 1,
                host_plan.host,
                input.release_id,
                state.banner,
            );
        }

        let result = match host_plan.mode {
            fleet::HostMode::First => {
                exec::execute_first_deploy(input.checks, &ops, &teardown, executor)
            }
            fleet::HostMode::Redeploy => {
                exec::execute_redeploy(input.checks, &ops, &teardown, executor)
            }
        };

        match result {
            Ok(()) => {
                // The cutover landed on the old public port, so a `server.port` change
                // (#2073) moves the proxy's public listener now, after the old release
                // drained. It is its own failure boundary, rolling back to `old_port`.
                if let Some(mv) = state.port_move {
                    let options = input.proxy.proxy_service_options();
                    let rebind_ops = exec::public_port_rebind_ops(
                        cfg,
                        input.proxy,
                        input.release_id,
                        state.slots.candidate_port,
                        &options,
                        mv.new_port,
                    );
                    let rollback_ops = exec::public_port_rebind_ops(
                        cfg,
                        input.proxy,
                        input.release_id,
                        state.slots.candidate_port,
                        &options,
                        mv.old_port,
                    );
                    if let Err(rebind_err) = exec::execute_public_port_rebind(
                        &rebind_ops,
                        &rollback_ops,
                        mv.old_port,
                        mv.new_port,
                        executor,
                    ) {
                        if single {
                            // A rolled-back rebind still serves the new release
                            // on the old port, so it bakes first.
                            if matches!(rebind_err, exec::PublicPortRebindError::RolledBack { .. })
                                && let BakeStep::Fail(bake_error) = bake_host(
                                    input,
                                    index,
                                    single,
                                    host_plan,
                                    cfg,
                                    &state.slots,
                                    executor,
                                )
                            {
                                eprintln!("\u{26A0}\u{FE0F}  {rebind_err}");
                                return Err(bake_error);
                            }
                            return Err(DeployError::Exec(rebind_err.to_string()));
                        }
                        match rebind_err {
                            // Live and reachable at the old port: a traffic-healthy
                            // degradation, so the rollout continues as for any other
                            // post-cutover housekeeping failure.
                            exec::PublicPortRebindError::RolledBack { .. } => {
                                outcomes[index] = fleet::HostOutcome::Degraded {
                                    label: "public-port-rebind",
                                };
                                degraded.push((host_plan.host.clone(), "public-port-rebind"));
                                eprintln!(
                                    "\u{26A0}\u{FE0F}  [{}/{total} {}] serving {} \u{2014} \
                                     {rebind_err}\n",
                                    index + 1,
                                    host_plan.host,
                                    input.release_id,
                                );
                                // The host serves the new release, so it bakes too.
                                if matches!(
                                    bake_host(
                                        input,
                                        index,
                                        single,
                                        host_plan,
                                        cfg,
                                        &state.slots,
                                        executor
                                    ),
                                    BakeStep::Halt | BakeStep::Fail(_)
                                ) {
                                    outcomes[index] = fleet::HostOutcome::LiveOnNew {
                                        failed_step: bake::BAKE_LABEL,
                                    };
                                    halt = Some((host_plan.host.clone(), bake::BAKE_LABEL));
                                    break;
                                }
                                continue;
                            }
                            // The public bind is unknown, so the host may be unreachable. It
                            // must not be reported `Degraded` ("traffic is fine") or
                            // compensated by a proxy-flip rollback aimed at a proxy that may
                            // not be listening. Mark it `Manual` and halt.
                            exec::PublicPortRebindError::RollbackFailed { .. } => {
                                outcomes[index] = fleet::HostOutcome::Manual {
                                    reason: fleet::MANUAL_PUBLIC_PORT_UNKNOWN,
                                };
                                eprintln!(
                                    "\n\u{274C} rollout halted at {} (`public-port-rebind`) \
                                     \u{2014} the remaining hosts were not touched \u{2014} \
                                     {rebind_err}\n",
                                    host_plan.host,
                                );
                                halt = Some((host_plan.host.clone(), "public-port-rebind"));
                                break;
                            }
                        }
                    }
                }
                // The post-cutover bake (#3069).
                match bake_host(input, index, single, host_plan, cfg, &state.slots, executor) {
                    BakeStep::Continue => {}
                    BakeStep::Fail(error) => return Err(error),
                    BakeStep::Halt => {
                        outcomes[index] = fleet::HostOutcome::LiveOnNew {
                            failed_step: bake::BAKE_LABEL,
                        };
                        halt = Some((host_plan.host.clone(), bake::BAKE_LABEL));
                        break;
                    }
                }
                outcomes[index] = fleet::HostOutcome::Serving;
                if !single {
                    if host_plan.migrate == exec::MigrateStep::Run {
                        eprintln!("\u{26A0}\u{FE0F}  {}", fleet::FLEET_SCHEMA_MOVED_NOTE);
                    }
                    eprintln!(
                        "\u{2705} [{}/{total} {}] serving {}\n",
                        index + 1,
                        host_plan.host,
                        input.release_id,
                    );
                }
            }
            Err(err) => {
                // A single host keeps the plain error: no fleet vocabulary, no
                // degrade-and-continue, no compensation. If the binaries went back after
                // `migrate`, add the schema note (#2276); the fleet classifier decides that.
                outcomes[index] = fleet::classify_host_outcome(&err);
                if single {
                    // A housekeeping failure leaves the new release serving, so it
                    // bakes first. A failed bake is the error that matters.
                    if matches!(outcomes[index], fleet::HostOutcome::Degraded { .. })
                        && let BakeStep::Fail(bake_error) =
                            bake_host(input, index, single, host_plan, cfg, &state.slots, executor)
                    {
                        eprintln!("\u{26A0}\u{FE0F}  {err}");
                        return Err(bake_error);
                    }
                    let message = fleet::single_host_schema_note(&plan, &outcomes).map_or_else(
                        || err.to_string(),
                        |note| format!("{err}\n\u{26A0}\u{FE0F}  {note}"),
                    );
                    return Err(DeployError::Exec(message));
                }
                let failed_step = fleet::failed_step_label(&err);
                // #2279: a live old slot runs workers and the scheduler, so work runs twice.
                // Retry once. Continue only on a proven stop.
                if matches!(
                    outcomes[index],
                    fleet::HostOutcome::Degraded { label } if label == fleet::DRAIN_OLD_LABEL
                ) {
                    let prefix = format!("[{}/{total} {}]", index + 1, host_plan.host);
                    let old_slot = match exec::retry_drain_old(cfg, state.slots.live_slot, executor)
                    {
                        Ok(old_slot) => old_slot,
                        Err(retry_err) => {
                            eprintln!("\u{26A0}\u{FE0F}  {prefix} the retry failed: {retry_err}");
                            exec::OldSlotState::Unreadable
                        }
                    };
                    outcomes[index] = fleet::drain_old_outcome(old_slot);
                    if old_slot == exec::OldSlotState::Stopped {
                        eprintln!(
                            "\u{26A0}\u{FE0F}  {prefix} `{}` failed, but the retry stopped and \
                             disabled the old slot.",
                            fleet::DRAIN_OLD_LABEL,
                        );
                    } else {
                        eprintln!(
                            "\u{26A0}\u{FE0F}  {prefix} serving {} \u{2014} but `{}` failed \
                             AFTER the cutover: {}.",
                            input.release_id,
                            fleet::DRAIN_OLD_LABEL,
                            fleet::OLD_SLOT_MAY_RUN_NOTE,
                        );
                    }
                }
                // Post-boundary housekeeping: the new release is serving and only bookkeeping
                // failed. Warn, record it and keep rolling rather than cause an outage over a
                // failed `rm -rf`.
                if let fleet::HostOutcome::Degraded { label } = outcomes[index] {
                    degraded.push((host_plan.host.clone(), label));
                    // Only a missing `shared/proxy-options` marker makes the next
                    // deploy refuse this host.
                    let refusal = if label == "record-proxy-options" {
                        ", which will refuse it"
                    } else {
                        ""
                    };
                    eprintln!(
                        "\u{26A0}\u{FE0F}  [{}/{total} {}] serving {} \u{2014} but `{label}` \
                         failed AFTER the cutover. Traffic is healthy, so the rollout \
                         continues; repair this host (a redeploy does) before the next \
                         deploy{refusal}.\n",
                        index + 1,
                        host_plan.host,
                        input.release_id,
                    );
                    // The host serves the new release, so it bakes too.
                    if matches!(
                        bake_host(input, index, single, host_plan, cfg, &state.slots, executor),
                        BakeStep::Halt | BakeStep::Fail(_)
                    ) {
                        outcomes[index] = fleet::HostOutcome::LiveOnNew {
                            failed_step: bake::BAKE_LABEL,
                        };
                        halt = Some((host_plan.host.clone(), bake::BAKE_LABEL));
                        break;
                    }
                    continue;
                }
                eprintln!(
                    "\n\u{274C} rollout halted at {} (`{failed_step}`) \u{2014} the remaining \
                     hosts were not touched.\n",
                    host_plan.host,
                );
                halt = Some((host_plan.host.clone(), failed_step));
                break;
            }
        }
    }

    if let Some((failed_host, failed_step)) = halt {
        if input.auto_rollback {
            compensate_fleet(input, &plan, &probes, &executors, &mut outcomes);
        }
        // Print after compensation, so the table shows where the fleet actually is, even when
        // compensation failed and the operator has no other source of truth.
        for line in fleet::fleet_summary_lines(&plan, &outcomes, input.release_id) {
            eprintln!("{line}");
        }
        let error = fleet_halted(&plan, &outcomes, &degraded, failed_host, failed_step);
        // Best-effort alert (#2267). It does not change `error`.
        if let DeployError::FleetHalted(ref halt) = error {
            emit_fleet_halted_alert(halt, input.app_name, input.profile);
        }
        return Err(error);
    }

    // Every host is committed to the new release and no rollback path is left. Provision the
    // MediaMTX unit only now, so a failed app deploy never wrote or restarted it (#1974). A
    // media-enabled fleet is refused above, so `executors[0]` is the only host here.
    {
        let executor = &executors[0];
        provision_media_host(input.media_cfg, executor)?;
    }

    if single {
        eprintln!("\n\u{2705} Deploy complete. Roll back with `autumn deploy rollback`.");
    } else {
        for line in fleet::fleet_summary_lines(&plan, &outcomes, input.release_id) {
            eprintln!("{line}");
        }
        // A degraded host is live and healthy, so this is a success, but the line still
        // counts degraded hosts: a missing `record-proxy-options` fails the next deploy. On a
        // `--only` run `total` is the selected count, so the line must not claim the whole
        // fleet.
        eprintln!(
            "{}",
            fleet::fleet_completion_line(
                input.release_id,
                total,
                input.configured_host_count,
                degraded.len(),
            )
        );
    }
    Ok(())
}
