//! Execution with teardown on failure.

use super::super::PreflightCheck;

use super::error::DeployExecError;
use super::execute::TeardownKind;
use super::ops::DeployOp;
use super::run::{run_one, run_teardown};
use super::ssh::DeployExecutor;

/// Shared driver for the deploy entrypoints: gate on preflight, then run `ops`
/// one at a time; if a step fails at or before `boundary_label` run `teardown`
/// (best-effort — its own errors are swallowed so they can't mask the real
/// failure) and surface the honest rollback error named by `kind`. A failure
/// after the boundary is returned verbatim (the candidate is already live).
pub(super) fn execute_with_teardown(
    checks: &[PreflightCheck],
    ops: &[DeployOp],
    teardown: &[DeployOp],
    boundary_label: &str,
    kind: TeardownKind,
    exec: &impl DeployExecutor,
) -> Result<(), DeployExecError> {
    // Only blocking failures abort; a deferred check is resolved in the service's own runtime.
    let failed = checks.iter().filter(|c| c.blocking()).count();
    if failed > 0 {
        return Err(DeployExecError::PreflightAborted { failed });
    }
    // The go-live op (flip/route) is the point of no return: a failure at or
    // before it means traffic never moved, so tearing the candidate down is safe.
    let boundary = ops.iter().position(|op| op.label() == boundary_label);
    for (index, op) in ops.iter().enumerate() {
        if let Err(source) = run_one(op, exec) {
            match boundary {
                // Past a known boundary traffic has moved, so nothing may be torn down. Attribute
                // the error to the running op: several executor errors carry no label, and
                // post-cutover policy is decided per op (#1621).
                Some(b) if index > b => {
                    return Err(DeployExecError::PostCutover {
                        failed_step: op.label(),
                        source: Box::new(source),
                    });
                }
                // Boundary not found: the candidate may be live, so never tear down. Surface the
                // raw error without claiming a side of the cutover.
                None => return Err(source),
                // At or before a known boundary: teardown is safe.
                Some(_) => {}
            }
            eprintln!(
                "  \u{2717} {} failed — {}\u{2026}",
                op.label(),
                kind.cleanup_note()
            );
            run_teardown(teardown, exec);
            let failed_step = op.label();
            let source = Box::new(source);
            return Err(match kind {
                TeardownKind::PreviousStillServing => DeployExecError::CandidateRolledBack {
                    failed_step,
                    source,
                },
                TeardownKind::NoPreviousRelease => DeployExecError::FirstDeployTornDown {
                    failed_step,
                    source,
                },
                TeardownKind::RollbackFailed => DeployExecError::RollbackFailed {
                    failed_step,
                    source,
                },
            });
        }
    }
    Ok(())
}
