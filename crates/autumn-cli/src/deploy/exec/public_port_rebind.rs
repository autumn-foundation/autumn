//! Live public-port rebind.

use super::super::ResolvedDeployConfig;
use super::super::proxy::ProxyController;

use super::error::DeployExecError;
use super::markers::loopback_upstream;
use super::ops::DeployOp;
use super::probe::ProxyServiceOptions;
use super::run::{run_one, run_ops};
use super::ssh::DeployExecutor;

/// Per-deploy scratch path for [`execute_public_port_rebind`]'s content-hash
/// snapshot (Option C, issue #2073) — distinct from [`proxy_unit_snapshot_path`]
/// so the phase-4 rebind never shares a scratch file with the cutover's own
/// durability-refresh snapshot, even though both run sequentially in one deploy.
///
/// [`proxy_unit_snapshot_path`]: super::markers::proxy_unit_snapshot_path
pub(super) fn public_port_rebind_snapshot_path(release_id: &str) -> String {
    format!("/tmp/autumn-kamal-proxy-portmove-{release_id}.sha256")
}

/// Build the ops that (re)bind kamal-proxy's public HTTP listener to
/// `target_public_port` and re-register the now-live release at `live_port`
/// (Option C phase 4, issue #2073).
///
/// Reuses [`ProxyController::refresh_installed_ops`] — the same content-hash-gated
/// restart-and-reregister the reboot-durability upgrade (#2070) uses — since
/// moving `--http-port` is just another unit content change from that
/// mechanism's point of view. [`execute_public_port_rebind`] calls this TWICE:
/// once forward, to the new public port, and — only on failure — again, to the
/// old public port, to roll back.
#[must_use]
pub fn public_port_rebind_ops(
    cfg: &ResolvedDeployConfig,
    proxy: &impl ProxyController,
    release_id: &str,
    live_port: u16,
    reregister_options: &ProxyServiceOptions,
    target_public_port: u16,
) -> Vec<DeployOp> {
    proxy.refresh_installed_ops(
        target_public_port,
        &cfg.service_name,
        &loopback_upstream(live_port),
        &public_port_rebind_snapshot_path(release_id),
        reregister_options,
    )
}

/// How [`execute_public_port_rebind`] (Option C phase 4, issue #2073) ended when
/// moving the public port did not simply succeed.
///
/// Distinct from [`DeployExecError`] because this phase runs strictly AFTER a
/// successful [`execute_redeploy`]: the release has already gone live, so a
/// failure here can never mean "never served" the way most `DeployExecError`
/// variants do. Both variants carry the OLD and NEW port so an operator-facing
/// message never has to re-derive which is which.
///
/// [`execute_redeploy`]: super::execute::execute_redeploy
#[derive(Debug, thiserror::Error)]
pub enum PublicPortRebindError {
    /// The move to `new_port` failed and rolling back to `old_port` succeeded —
    /// the release is still live, reachable at `old_port`. The public port did
    /// not move; retry the change alone in a separate deploy.
    #[error(
        "server.port could not be moved from {old_port} to {new_port} (`{failed_step}` \
         failed: {source}) — rolled back, and the release is still live and reachable at \
         {old_port}. Retry the port change alone in a separate deploy."
    )]
    RolledBack {
        /// The port the release is still reachable at.
        old_port: u16,
        /// The port the move to which failed.
        new_port: u16,
        /// Label of the step that failed.
        failed_step: &'static str,
        /// The underlying failure (its `Display` is already redacted).
        #[source]
        source: Box<DeployExecError>,
    },
    /// The move to `new_port` failed AND rolling back to `old_port` also failed.
    /// The proxy's public bind on this host is now unknown — this needs a human,
    /// not a retry.
    #[error(
        "server.port move from {old_port} to {new_port} failed (`{failed_step}`: {source}) \
         AND the rollback to {old_port} ALSO failed ({rollback_source}) — the proxy's public \
         bind on this host is now UNKNOWN. Check `systemctl status kamal-proxy` and \
         `kamal-proxy list` on the host by hand before retrying."
    )]
    RollbackFailed {
        /// The port the rollback tried, and failed, to restore.
        old_port: u16,
        /// The port the original move tried to reach.
        new_port: u16,
        /// Label of the step that failed.
        failed_step: &'static str,
        /// The move's underlying failure (its `Display` is already redacted).
        #[source]
        source: Box<DeployExecError>,
        /// The rollback attempt's own underlying failure.
        rollback_source: Box<DeployExecError>,
    },
}

/// Execute Option C's phase 4 (issue #2073): move kamal-proxy's public listener
/// from `old_port` to `new_port`, run strictly AFTER [`execute_redeploy`] has
/// already put the new release live on `old_port` — phases 1-3 (standing the
/// candidate up on a non-colliding loopback port, the health-gated flip, and
/// draining the old release) are unchanged and already committed by the time this
/// runs.
///
/// This is its own failure boundary, deliberately separate from
/// [`execute_with_teardown`]'s: the release is ALREADY live, so nothing here is
/// ever torn down. A step failure instead rolls the proxy back to `old_port`
/// (`rollback`) and reports which of the two outcomes landed — see
/// [`PublicPortRebindError`].
///
/// # Errors
///
/// Returns [`PublicPortRebindError::RolledBack`] when the move failed and the
/// rollback to `old_port` succeeded, or [`PublicPortRebindError::RollbackFailed`]
/// when the rollback itself failed too.
///
/// [`execute_redeploy`]: super::execute::execute_redeploy
/// [`execute_with_teardown`]: super::execute_teardown::execute_with_teardown
pub fn execute_public_port_rebind(
    ops: &[DeployOp],
    rollback: &[DeployOp],
    old_port: u16,
    new_port: u16,
    exec: &impl DeployExecutor,
) -> Result<(), PublicPortRebindError> {
    for op in ops {
        if let Err(source) = run_one(op, exec) {
            let failed_step = op.label();
            eprintln!(
                "  \u{2717} {failed_step} failed \u{2014} rolling the public port back to \
                 {old_port}\u{2026}"
            );
            return match run_ops(rollback, exec) {
                Ok(()) => Err(PublicPortRebindError::RolledBack {
                    old_port,
                    new_port,
                    failed_step,
                    source: Box::new(source),
                }),
                Err(rollback_source) => Err(PublicPortRebindError::RollbackFailed {
                    old_port,
                    new_port,
                    failed_step,
                    source: Box::new(source),
                    rollback_source: Box::new(rollback_source),
                }),
            };
        }
    }
    Ok(())
}
