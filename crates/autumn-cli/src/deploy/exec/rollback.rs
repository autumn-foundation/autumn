//! Teardown and rollback op sequences.

use super::super::ResolvedDeployConfig;
use super::super::proxy::ProxyController;

use super::error::DeployExecError;
use super::execute::readiness_poll_shell;
use super::markers::{PrevMarkerFallback, commit_markers_command, loopback_upstream};
use super::ops::{DeployOp, FileContents, RemoteCommand};
use super::slots::{
    LAST_DEPLOY_ROLLED_BACK, LAST_DEPLOY_TORN_DOWN, SLOT_BLUE, SLOT_GREEN, SlotPlan,
    canonical_slot, live_slot_marker, other_slot, previous_release_marker,
    record_last_deploy_fragment, slot_app_port, slot_unit_name, unit_service_word,
};
use super::sqlite_data::{sqlite_data_dir_guard_op, sqlite_data_link_op};
use super::ssh::{DeployExecutor, shell_quote};

/// Ops that tear down a failed candidate so a retry starts clean (Slice 3,
/// AC-4). The candidate slot unit is stopped and disabled and its release dir is
/// removed; the old release and the proxy's upstream are left untouched.
///
/// Pure — `release_id` and the [`SlotPlan`] are injected. Both ops are
/// best-effort by construction (`|| true` on the unit teardown so a
/// never-enabled/half-started unit doesn't fail the cleanup), and they are also
/// driven through [`run_teardown`], which swallows executor errors — so a flaky
/// cleanup can never mask the real deploy failure. Removing the release dir means
/// a re-run uploads a fresh copy rather than reusing a half-written one.
///
/// It deliberately does NOT touch the [`last_deploy_marker`], unlike
/// [`first_deploy_teardown_ops`]. A torn-down CANDIDATE leaves the PREVIOUS release
/// serving and never moved traffic, so the marker's existing record still describes
/// the release that is actually live; rewriting it would report a change that never
/// happened and erase the true one.
///
/// [`run_teardown`]: super::run::run_teardown
/// [`last_deploy_marker`]: super::slots::last_deploy_marker
#[must_use]
pub fn candidate_teardown_ops(
    cfg: &ResolvedDeployConfig,
    release_id: &str,
    plan: &SlotPlan,
) -> Vec<DeployOp> {
    let candidate_unit = slot_unit_name(&cfg.service_name, plan.candidate_slot);
    let release_dir = format!("{}/{release_id}", cfg.releases_dir());
    vec![
        DeployOp::Run(RemoteCommand::new(
            "teardown-candidate-unit",
            format!(
                "systemctl disable --now {} || true",
                unit_service_word(&candidate_unit)
            ),
        )),
        DeployOp::Run(RemoteCommand::new(
            "teardown-candidate-dir",
            format!("rm -rf {}", shell_quote(&release_dir)),
        )),
    ]
}

/// Teardown for a failed FIRST deploy (Slice 3). A first deploy has no previous
/// release, so on a pre-go-live failure the just-created state must be undone
/// COMPLETELY — otherwise the next `deploy up` sees the leftover `current`
/// symlink and live-slot marker that [`first_deploy_ops`] created and wrongly
/// takes the redeploy path with nothing actually serving.
///
/// This is the redeploy [`candidate_teardown_ops`] (stop+disable the candidate
/// slot unit, remove its release dir) PLUS removal of the markers first-deploy
/// created: the `current` symlink and the live-slot marker (and the
/// previous-release marker for good measure — first deploy clears rather than
/// writes it, but `rm -f` is harmless). Every op is best-effort (`rm -f` never
/// fails on a missing path) and driven through [`run_teardown`], which swallows
/// executor errors so a flaky cleanup can never mask the real deploy failure.
///
/// **It also records `torn down` in the [`last_deploy_marker`]** (issue #1621,
/// AC-6). A first deploy writes `deployed` into that marker as part of
/// [`record_proxy_options`], so a host the fleet driver compensates with this
/// teardown — `HostOutcome::CompensatedTeardown`, i.e. nothing installed — would
/// otherwise keep reporting `last deploy: deployed <ts>` in `deploy status` with no
/// release on it at all. That is a wrong value in the column an operator reads
/// first while triaging a halted rollout.
///
/// The marker is REWRITTEN rather than deleted, deliberately. An absent marker
/// renders `last deploy: ?`, which is also what a host that was never deployed (or
/// whose marker write failed) shows — so clearing it would erase precisely the fact
/// triage needs: this host WAS taken back down, on purpose, at this time. The
/// alternative loses information; this one adds it, and `mode: not deployed` plus
/// the `DRIFT_HOST_NOT_DEPLOYED` reason already sit beside it in the same row.
///
/// Two safety properties, both load-bearing: the record is the LAST op, so an
/// earlier failure stops [`run_ops`] before the marker is rewritten and the host
/// keeps its previous — still true — record; and the write is the same advisory
/// `{ … || true; }` fragment the cutover uses, so it can never turn a clean
/// compensation into `HostOutcome::CompensationFailed`.
///
/// This must NOT be used for a redeploy: the redeploy teardown deliberately
/// leaves the old release's `current`/live-slot markers intact because that old
/// release is still serving.
///
/// Builds ONLY the app-teardown chain — never the proxy route. The fleet
/// compensation case (issue #2270) removes the route as its OWN, separate step
/// after this succeeds; see
/// [`compensate_teardown`](super::super::bake_compensate::compensate_teardown) for why: folding
/// it in here would let a transport failure on the route step (which carries no
/// op label at all) masquerade as an ordinary op failure earlier in this chain,
/// when in truth every op here would already have succeeded.
///
/// [`first_deploy_ops`]: super::deploy_ops::first_deploy_ops
/// [`run_teardown`]: super::run::run_teardown
/// [`last_deploy_marker`]: super::slots::last_deploy_marker
/// [`record_proxy_options`]: super::markers::record_proxy_options
/// [`run_ops`]: super::run::run_ops
#[must_use]
pub fn first_deploy_teardown_ops(
    cfg: &ResolvedDeployConfig,
    release_id: &str,
    plan: &SlotPlan,
) -> Vec<DeployOp> {
    let mut ops = candidate_teardown_ops(cfg, release_id, plan);
    ops.push(DeployOp::Run(RemoteCommand::new(
        "teardown-current-symlink",
        format!("rm -f {}", shell_quote(&cfg.current_symlink())),
    )));
    ops.push(DeployOp::Run(RemoteCommand::new(
        "teardown-slot-markers",
        format!(
            "rm -f {} {}",
            shell_quote(&live_slot_marker(cfg)),
            shell_quote(&previous_release_marker(cfg)),
        ),
    )));
    // Correct the last-deploy marker the first deploy already wrote, so a host with nothing
    // installed never reports a successful deploy. Last and advisory; see this function's doc
    // comment.
    ops.push(DeployOp::Run(RemoteCommand::new(
        "teardown-last-deploy",
        record_last_deploy_fragment(cfg, LAST_DEPLOY_TORN_DOWN),
    )));
    ops
}

/// The previous release an on-demand rollback repoints to, resolved from the
/// target by [`resolve_rollback_target`].
///
/// In the blue/green scheme the previous release ran on the slot recorded in the
/// previous-release marker (the slot NOT currently live; it was drained, not
/// deleted, as long as pruning kept it). Rolling back therefore means bringing
/// that slot's unit back up and flipping the proxy to its port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackTarget {
    /// Absolute release dir the `current` symlink is repointed at.
    pub release_dir: String,
    /// Slot the previous release runs on (the slot NOT currently live).
    pub slot: &'static str,
    /// Loopback port the previous release binds.
    pub port: u16,
}

/// Probe the target to resolve the previous release for an on-demand rollback.
///
/// Reads the explicit **previous-release marker** (`shared/previous-release`),
/// written whenever `current` was last repointed to a different release (a
/// redeploy cutover or a prior rollback). The marker stores the previous release's
/// absolute dir, the slot it runs on, AND the loopback port it actually listens on
/// as `{dir}\t{slot}\t{port}`, so all three are always consistent — unlike the old
/// mtime scan, which broke after an
/// A→B→rollback→A→deploy-C history (the mtime-newest non-current dir is B, but the
/// true prior-live release is A). Returns [`DeployExecError::NoPreviousRelease`]
/// when the marker is absent or empty (a first deploy clears it, and a deployment
/// predating this marker simply has none), so the caller fails loudly with a
/// non-zero status instead of destroying anything.
///
/// # Errors
///
/// Returns [`DeployExecError::NoPreviousRelease`] when there is nothing to roll
/// back to, or the executor's error if the probe command cannot run.
pub fn resolve_rollback_target(
    cfg: &ResolvedDeployConfig,
    public_port: u16,
    exec: &impl DeployExecutor,
) -> Result<RollbackTarget, DeployExecError> {
    // Prints `prev:<abs-dir>\t<slot>\t<port>` from the previous-release marker, or `none` when it
    // is absent or empty. All three fields come from one marker line, so they cannot disagree.
    let shell = format!(
        "prev=$(cat {marker} 2>/dev/null); \
         if [ -z \"$prev\" ]; then printf 'none'; else printf 'prev:%s' \"$prev\"; fi",
        marker = shell_quote(&previous_release_marker(cfg)),
    );
    let out = exec.run(&RemoteCommand::new("resolve-previous", shell))?;
    let stdout = out.stdout.trim();
    let Some(rest) = stdout.strip_prefix("prev:") else {
        return Err(DeployExecError::NoPreviousRelease);
    };
    let mut parts = rest.splitn(3, '\t');
    let release_dir = parts.next().unwrap_or_default().trim().to_owned();
    if release_dir.is_empty() {
        return Err(DeployExecError::NoPreviousRelease);
    }
    // The marker records the previous release's own slot, so no `other_slot` inference is needed.
    let slot = canonical_slot(parts.next().unwrap_or(SLOT_BLUE).trim());
    // Use the port persisted in the marker, not `slot_app_port(server.port, slot)`, which is wrong
    // if `server.port` changed since. An older 2-field marker falls back to the derived port.
    let port = parts
        .next()
        .and_then(|p| p.trim().parse::<u16>().ok())
        .unwrap_or_else(|| slot_app_port(public_port, slot));
    Ok(RollbackTarget {
        release_dir,
        slot,
        port,
    })
}

/// Build the ordered on-demand ROLLBACK sequence (Slice 3, AC-4).
///
/// Pure — the [`RollbackTarget`] is resolved up front by
/// [`resolve_rollback_target`] and injected for determinism. The previous unit is
/// brought back up on its slot BEFORE the flip because the proxy flip is
/// health-gated (`kamal-proxy deploy` blocks on the target's `/ready`) and would
/// time out against a stopped upstream. The sequence:
///
/// 1. re-render the target release's slot unit from the persisted marker (its dir +
///    port), so rollback never restarts a slot unit an earlier failed redeploy
///    clobbered (a slot's unit is per-slot and gets overwritten to point at a new
///    candidate on any redeploy reusing that slot),
/// 2. `systemctl daemon-reload` so the restart below loads the freshly written unit,
/// 3. bring the previous release's slot unit back up (it was drained on the last
///    cutover, not deleted),
/// 4. health-gated proxy flip back to the previous release's loopback port,
/// 5. record the previous-release marker as the release we roll back FROM (the
///    current live release: its dir + the former-live slot), BEFORE `current`
///    moves off it, so a subsequent rollback returns to it,
/// 6. repoint `current` at the previous release,
/// 7. record the live slot marker (now the previous slot),
/// 8. bounded `/ready` re-probe to confirm the rollback is healthy,
/// 9. drain (disable) the slot the rollback flipped traffic AWAY from — the slot
///    that was live before the rollback (`other_slot(target.slot)`).
///
/// Step 9 restores the invariant "only the live slot runs" (symmetric with
/// [`cutover_ops`]'s `drain-old`). Without it the just-rolled-back slot's former
/// peer keeps running its old binary and the next deploy would reuse that
/// still-running slot as its idle candidate. The slot-START ops now force a
/// `restart` (not `enable --now`), so a still-active slot is relaunched onto the
/// newly uploaded release rather than serving a stale binary — but draining here
/// is still correct: it keeps the invariant and avoids two slots running at once.
/// It runs after the `/ready` re-probe so the old slot is never torn down until
/// the rolled-back release is confirmed healthy (the same confirm-before-drain
/// ordering cutover uses).
///
/// The caller runs [`resolve_rollback_target`] first, so its `resolve-previous`
/// probe precedes these ops in the recorded sequence.
///
/// [`cutover_ops`]: super::deploy_ops::cutover_ops
#[must_use]
pub fn rollback_ops(
    cfg: &ResolvedDeployConfig,
    proxy: &impl ProxyController,
    target: &RollbackTarget,
) -> Vec<DeployOp> {
    let previous_unit = slot_unit_name(&cfg.service_name, target.slot);
    let previous_unit_path = format!("/etc/systemd/system/{previous_unit}.service");
    // Re-render the target slot's unit from the marker's dir and port rather than trust the unit on
    // disk. A redeploy that reused this slot and failed before the flip leaves the unit pointing at
    // its removed candidate dir, and `restart-previous` would relaunch that instead of the previous
    // release.
    let target_unit =
        super::super::render_app_unit(cfg, &target.release_dir, target.port, target.slot);
    // The former-live slot; `target.slot` is the slot we roll back to.
    let rolled_back_unit = slot_unit_name(&cfg.service_name, other_slot(target.slot));
    // Fallback port for the former-live slot, used only when its live-slot marker predates the port
    // field: `target.port` is `slot_app_port(public, target.slot)`, so recover the public port and
    // re-derive the other slot's port.
    let public_port = target
        .port
        .saturating_sub(if target.slot == SLOT_GREEN { 2 } else { 1 });
    let former_live_fallback_port = slot_app_port(public_port, other_slot(target.slot));
    let mut ops = Vec::new();
    // Re-link the target at the shared SQLite data file (#1909) before its unit starts: a release
    // deployed before the file moved to `shared/` would otherwise boot against a fresh, empty
    // database.
    ops.extend(sqlite_data_dir_guard_op(cfg).map(DeployOp::Run));
    ops.extend(sqlite_data_link_op(cfg, &target.release_dir).map(DeployOp::Run));
    ops.extend([
        // Written before the restart; see `target_unit` above.
        DeployOp::WriteFile {
            label: "write-target-unit",
            contents: FileContents::Plain(target_unit),
            remote_path: previous_unit_path,
            mode: Some(0o644),
        },
        // `restart` below loads the on-disk unit, so reload the one just written.
        DeployOp::Run(RemoteCommand::new(
            "daemon-reload",
            "systemctl daemon-reload",
        )),
        // `restart`, not `enable --now`: the previous slot may still run a stale process, which
        // `enable --now` would not relaunch, and the health-gated flip would then target it.
        DeployOp::Run(RemoteCommand::new(
            "restart-previous",
            format!(
                "systemctl enable {unit} && systemctl restart {unit}",
                unit = unit_service_word(&previous_unit)
            ),
        )),
        // Health-gated: the previous unit must pass /ready before the proxy swaps traffic to it.
        proxy.flip_op(&cfg.service_name, &loopback_upstream(target.port)),
        // Commit the markers in one round-trip after the flip, as in cutover (#1938). It records
        // the release rolled back from (its dir and `other_slot(target.slot)`) as the previous
        // release, repoints `current` to the target, then records the target's live slot. Each
        // marker is written via temp file plus `mv`.
        DeployOp::Run(commit_markers_command(
            cfg,
            &target.release_dir,
            target.slot,
            target.port,
            PrevMarkerFallback {
                slot: other_slot(target.slot),
                port: former_live_fallback_port,
            },
            LAST_DEPLOY_ROLLED_BACK,
        )),
        DeployOp::Run(RemoteCommand::new(
            "readiness-gate",
            readiness_poll_shell(target.port, cfg.readiness_timeout_secs),
        )),
        // Disable the slot that was live before the rollback so only the live slot runs. Mirrors
        // cutover's `drain-old`.
        DeployOp::Run(RemoteCommand::new(
            "drain-rolled-back-slot",
            format!(
                "systemctl disable --now {}",
                unit_service_word(&rolled_back_unit)
            ),
        )),
    ]);
    ops
}

/// Teardown for an on-demand rollback that fails AT OR BEFORE the health-gated
/// flip (Slice 3). [`rollback_ops`]'s `restart-previous` brought the previous
/// slot's unit back up, but a step at or before `proxy-flip` failed (e.g. the
/// previous release never passes `/ready`), so traffic never moved and the
/// ORIGINAL release is still serving. This disables the slot the rollback just
/// restarted (`{service}-{target.slot}.service`), restoring the invariant "only
/// the live slot runs" and leaving the original release untouched.
///
/// It does NOT remove the target's release dir — that is a real, retained release
/// (a rollback target), not a half-written candidate, so it must survive for a
/// future rollback. This cleanup is PURE: the single `commit-markers` op in
/// [`rollback_ops`] (which records previous-release, repoints `current`, and
/// records live-slot) runs strictly AFTER the flip, so a pre-/at-flip failure has
/// touched no marker. Best-effort by construction
/// (`|| true` so a never-started unit doesn't fail the cleanup) and driven through
/// [`run_teardown`], which swallows executor errors so a flaky cleanup can never
/// mask the real rollback failure.
///
/// [`run_teardown`]: super::run::run_teardown
#[must_use]
pub fn rollback_teardown_ops(cfg: &ResolvedDeployConfig, target: &RollbackTarget) -> Vec<DeployOp> {
    let restarted_unit = slot_unit_name(&cfg.service_name, target.slot);
    vec![DeployOp::Run(RemoteCommand::new(
        "teardown-rollback-slot",
        format!(
            "systemctl disable --now {} || true",
            unit_service_word(&restarted_unit)
        ),
    ))]
}
