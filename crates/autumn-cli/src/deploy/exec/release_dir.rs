//! Release-dir and old-slot probes.

use super::super::ResolvedDeployConfig;
use super::super::proxy::{ProxyCompatFailure, ProxyController};

use super::error::DeployExecError;
use super::ops::RemoteCommand;
use super::slots::{slot_unit_name, unit_service_word};
use super::ssh::{DeployExecutor, shell_quote};

/// Sentinel [`probe_release_dir`] prints when `{releases_dir}/{release_id}` already
/// exists on the host.
pub(super) const RELEASE_DIR_PRESENT: &str = "present";

/// Sentinel [`probe_release_dir`] prints when the release dir is free.
pub(super) const RELEASE_DIR_ABSENT: &str = "absent";

/// Whether this run's release dir already exists on a host (issue #1621, §4.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseDirState {
    /// The release dir is free — the normal case.
    Absent,
    /// The release dir already exists: a previous run of THIS release id already
    /// wrote into it. Refused (see [`probe_release_dir`]).
    Present,
    /// The probe printed neither sentinel, so the dir's state cannot be proved.
    /// **Fails closed** — the collision below is destructive and silent.
    Unreadable,
}

/// Read-only probe: does `{releases_dir}/{release_id}` already exist on this host?
/// (issue #1621, §4.9.)
///
/// `release_id` is a UTC timestamp with **one-second granularity**
/// (`default_release_id`), and exactly ONE id is minted per fleet run. A fast
/// retry within the same second therefore re-uses the id and would upload a NEW
/// binary into the release dir `shared/previous-release` still points at — so the
/// host's "previous release" would hold the new binary and a rollback would roll
/// *forward*, silently. There is no marker that can detect this after the fact,
/// so the deploy refuses up front, before anything is written.
///
/// It is deliberately its OWN round-trip rather than a fifth section on
/// [`probe_deploy_state`]: that probe's shell is pinned by exact-content tests and
/// its sections are all about the *live* release, while this one is about the
/// *candidate* dir and must fail closed rather than degrade to `Absent`.
///
/// # Errors
///
/// Returns the executor's error if the probe command cannot run.
///
/// [`probe_deploy_state`]: super::probe::probe_deploy_state
pub fn probe_release_dir(
    cfg: &ResolvedDeployConfig,
    release_id: &str,
    exec: &impl DeployExecutor,
) -> Result<ReleaseDirState, DeployExecError> {
    let release_dir = format!("{}/{release_id}", cfg.releases_dir());
    probe_dir_state("probe-release-dir", &release_dir, exec)
}

/// Read-only probe: does the release dir a fleet compensation is about to roll a
/// host back TO still exist? (issue #1621, §4.7.)
///
/// The same `[ -d … ]` shell as [`probe_release_dir`] under a DISTINCT label, so a
/// tape can tell the two apart and the strict test fake can require it to be
/// scripted. It is a separate call rather than a flag because it asks the opposite
/// question about the opposite directory: the deploy refuses when this run's
/// candidate dir is PRESENT, while compensation refuses when the rollback target is
/// ABSENT.
///
/// It exists because `prune` runs per host and hosts with divergent deploy history
/// legitimately retain different sets: `resolve_rollback_target` can name a dir a
/// later prune already removed. Rolling back to it anyway would write a slot unit
/// whose `ExecStart` points nowhere, start it successfully as far as systemd is
/// concerned, and then fail the readiness gate — POST-boundary, with no teardown,
/// turning a one-host incident into a two-host one. Missing → the caller declines
/// the automatic rollback and reports the host.
///
/// # Errors
///
/// Returns the executor's error if the probe command cannot run.
pub fn probe_rollback_target_dir(
    release_dir: &str,
    exec: &impl DeployExecutor,
) -> Result<ReleaseDirState, DeployExecError> {
    probe_dir_state("probe-rollback-target", release_dir, exec)
}

/// Sentinel [`retry_drain_old`] prints when the old slot unit is stopped and
/// disabled.
pub(super) const OLD_SLOT_STOPPED: &str = "stopped";

/// Sentinel [`retry_drain_old`] prints for all other unit states.
pub(super) const OLD_SLOT_NOT_STOPPED: &str = "not-stopped";

/// The state of the old slot unit after [`retry_drain_old`] (issue #2279).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OldSlotState {
    /// The unit is loaded, `inactive` or `failed`, and `disabled`. No old process
    /// runs, and none starts at boot.
    Stopped,
    /// The unit can run now or at boot (`active`, `deactivating`, `enabled`, …).
    NotStopped,
    /// The output is not a known sentinel. This proves nothing.
    Unreadable,
}

/// Retry a failed `drain-old` one time, then read the old slot unit (issue
/// #2279).
///
/// The old slot runs job workers and the scheduler. If it runs, work runs two
/// times. The check reads each property with its own `systemctl show`, because
/// one call does not keep the order of the properties:
///
/// - `LoadState=loaded`: a unit that is not found also shows `inactive`.
/// - `ActiveState` is `inactive` or `failed`: `is-active` is false while the
///   unit is `deactivating`.
/// - `UnitFileState=disabled`: an enabled unit starts again at boot.
///
/// # Errors
///
/// Returns the executor's error if the command cannot run.
pub fn retry_drain_old(
    cfg: &ResolvedDeployConfig,
    live_slot: &str,
    exec: &impl DeployExecutor,
) -> Result<OldSlotState, DeployExecError> {
    let unit = unit_service_word(&slot_unit_name(&cfg.service_name, live_slot));
    let shell = format!(
        "unit={unit}; \
         systemctl disable --now \"$unit\" >/dev/null 2>&1; \
         state=\"$(systemctl show --property=LoadState \"$unit\" 2>/dev/null) \
         $(systemctl show --property=ActiveState \"$unit\" 2>/dev/null) \
         $(systemctl show --property=UnitFileState \"$unit\" 2>/dev/null)\"; \
         case \"$state\" in \
         'LoadState=loaded ActiveState=inactive UnitFileState=disabled'|\
         'LoadState=loaded ActiveState=failed UnitFileState=disabled') \
         printf '%s' '{OLD_SLOT_STOPPED}' ;; \
         *) printf '%s' '{OLD_SLOT_NOT_STOPPED}' ;; esac"
    );
    let out = exec.run(&RemoteCommand::new("drain-old-retry", shell))?;
    Ok(match out.stdout.trim() {
        OLD_SLOT_STOPPED => OldSlotState::Stopped,
        OLD_SLOT_NOT_STOPPED => OldSlotState::NotStopped,
        _ => OldSlotState::Unreadable,
    })
}

/// The shared read-only `[ -d … ]` directory probe behind [`probe_release_dir`] and
/// [`probe_rollback_target_dir`]: two printf sentinels, nothing else, and any other
/// capture fails closed to [`ReleaseDirState::Unreadable`] (an empty capture is the
/// exact trap every other probe in this file degrades on).
pub(super) fn probe_dir_state(
    label: &'static str,
    dir: &str,
    exec: &impl DeployExecutor,
) -> Result<ReleaseDirState, DeployExecError> {
    let shell = format!(
        "if [ -d {dir} ]; then printf '%s' '{RELEASE_DIR_PRESENT}'; \
         else printf '%s' '{RELEASE_DIR_ABSENT}'; fi",
        dir = shell_quote(dir),
    );
    let out = exec.run(&RemoteCommand::new(label, shell))?;
    Ok(match out.stdout.trim() {
        RELEASE_DIR_PRESENT => ReleaseDirState::Present,
        RELEASE_DIR_ABSENT => ReleaseDirState::Absent,
        // Fail closed: an unexpected capture cannot prove the dir's state.
        _ => ReleaseDirState::Unreadable,
    })
}

/// Run the controller's compat probe once and return its raw verdict.
///
/// `Ok(None)` means the controller declares no probe (nothing to check and no
/// remote command run). The outer `Result` is the TRANSPORT result — an ssh that
/// could not run at all — kept separate from the verdict so a caller can react to
/// "no binary" without conflating it with "the host is unreachable".
pub(super) fn run_proxy_compat_probe(
    proxy: &impl ProxyController,
    exec: &impl DeployExecutor,
) -> Result<Option<Result<(), ProxyCompatFailure>>, DeployExecError> {
    let Some(probe) = proxy.compat_probe() else {
        // No declared probe (e.g. a Caddy controller): nothing to guard.
        return Ok(None);
    };
    let out = exec.run(&probe.command)?;
    // The probe folds stderr into stdout via `2>&1`; assess both defensively so a
    // stderr-only capture (a different executor) is still classified correctly.
    let combined = if out.stderr.trim().is_empty() {
        out.stdout
    } else {
        format!("{}\n{}", out.stdout, out.stderr)
    };
    Ok(Some(probe.assess(&combined)))
}
