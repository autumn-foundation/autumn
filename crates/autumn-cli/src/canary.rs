//! `autumn canary` — drive canary rollback / promotion at the framework level.
//!
//! Autumn does not own the load-balancer traffic split (that stays a platform
//! concern). These commands drive the framework primitives a canary controller
//! depends on:
//!
//! - `autumn canary rollback` writes a flag file
//!   (`tmp/autumn-canary-rollback.json`) that a running canary replica polls.
//!   On seeing it, the replica flips `/ready` to 503, drains in-flight
//!   requests, and exits cleanly — no manual `SIGTERM` required.
//! - `autumn canary promote` removes the flag file (clears any pending
//!   rollback) and prints the platform step needed to shift traffic to 100 %.
//! - `autumn canary status` reports whether a rollback is currently pending.
//!
//! The flag file lives inside the replica's working directory, so a controller
//! targets a specific canary container (e.g. `fly ssh console --machine <id>`
//! or `kubectl exec <canary-pod>`). Only a replica in the canary cohort obeys
//! it: `AUTUMN_CANARY=true`, or `AUTUMN_DEPLOY_VERSION=canary`.

use std::path::{Path, PathBuf};

use crate::exit::Exit;

use autumn_web::canary::{CANARY_ROLLBACK_FLAG_FILE, CanaryState, RollbackSignal};

/// Options for `autumn canary rollback`.
pub struct RollbackOptions<'a> {
    pub reason: Option<&'a str>,
    pub requested_by: Option<&'a str>,
    /// Override the default flag file path (used in tests).
    pub flag_file: Option<&'a Path>,
}

fn resolved_flag_path(override_: Option<&Path>) -> PathBuf {
    override_.map_or_else(|| PathBuf::from(CANARY_ROLLBACK_FLAG_FILE), Path::to_owned)
}

/// Trigger a canary rollback: write the flag file and print confirmation.
pub fn run_rollback(opts: &RollbackOptions<'_>) -> Result<(), Exit> {
    let path = resolved_flag_path(opts.flag_file);
    let signal = RollbackSignal {
        reason: opts.reason.map(str::to_owned),
        requested_by: opts.requested_by.map(str::to_owned),
    };

    match CanaryState::write_rollback_flag(&path, &signal) {
        Ok(()) => {
            eprintln!("\u{1F342} Canary ROLLBACK signalled");
            eprintln!("   Flag file: {}", path.display());
            if let Some(reason) = &signal.reason {
                eprintln!("   Reason:    {reason}");
            }
            if let Some(by) = &signal.requested_by {
                eprintln!("   By:        {by}");
            }
            eprintln!();
            eprintln!("   The canary replica will flip /ready to 503, drain, and exit");
            eprintln!("   within ~500 ms. Reset platform traffic weight to 0% for the");
            eprintln!("   canary, then redeploy stable.");
            eprintln!("   Only a replica with AUTUMN_CANARY=true or");
            eprintln!("   AUTUMN_DEPLOY_VERSION=canary obeys the flag.");
        }
        Err(e) => {
            return Err(Exit::failure(format!(
                "\u{274C} Failed to write canary rollback flag: {e}"
            )));
        }
    }
    Ok(())
}

/// Signal a rollback for a command that has already found the canary
/// slower. Returns `code` when the flag is written, else reports the
/// failure and returns its exit code.
pub fn rollback_or_report(opts: &RollbackOptions<'_>, code: i32) -> i32 {
    run_rollback(opts).map_or_else(Exit::report, |()| code)
}

/// Promote the canary: clear any pending rollback flag and print guidance.
pub fn run_promote(flag_file: Option<&Path>) -> Result<(), Exit> {
    let path = resolved_flag_path(flag_file);
    match CanaryState::remove_rollback_flag(&path) {
        Ok(removed) => {
            eprintln!("\u{1F342} Canary PROMOTE");
            if removed {
                eprintln!("   Cleared a pending rollback flag.");
            } else {
                eprintln!("   No rollback was pending.");
            }
            eprintln!();
            eprintln!("   Framework state is clear. Shift platform traffic to 100% for the");
            eprintln!("   new version (e.g. `fly scale` / set machine weight, or relabel the");
            eprintln!("   Kubernetes Service selector) to complete the promotion.");
        }
        Err(e) => {
            return Err(Exit::failure(format!(
                "\u{274C} Failed to clear canary rollback flag: {e}"
            )));
        }
    }
    Ok(())
}

/// Report whether a rollback is currently pending.
pub fn run_status(flag_file: Option<&Path>) -> Result<(), Exit> {
    let path = resolved_flag_path(flag_file);
    match CanaryState::load_rollback_flag(&path) {
        Ok(Some(signal)) => {
            eprintln!("\u{1F342} Canary status: ROLLBACK PENDING");
            if let Some(reason) = &signal.reason {
                eprintln!("   Reason: {reason}");
            }
            if let Some(by) = &signal.requested_by {
                eprintln!("   By:     {by}");
            }
        }
        Ok(None) => {
            eprintln!("\u{1F342} Canary status: no rollback pending");
        }
        Err(e) => {
            return Err(Exit::failure(format!(
                "\u{274C} Failed to read canary rollback flag: {e}"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollback_writes_flag_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("canary-rollback.json");
        run_rollback(&RollbackOptions {
            reason: Some("p99 latency exceeded"),
            requested_by: Some("ci-controller"),
            flag_file: Some(&path),
        })
        .expect("the flag file is writable");
        assert!(path.exists());
        let signal = CanaryState::load_rollback_flag(&path).unwrap().unwrap();
        assert_eq!(signal.reason.as_deref(), Some("p99 latency exceeded"));
        assert_eq!(signal.requested_by.as_deref(), Some("ci-controller"));
    }

    #[test]
    fn promote_removes_flag_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("canary-rollback.json");
        CanaryState::write_rollback_flag(&path, &RollbackSignal::default()).unwrap();
        run_promote(Some(&path)).expect("the flag file is writable");
        assert!(!path.exists());
    }

    #[test]
    fn promote_is_noop_when_not_pending() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("canary-rollback.json");
        // Must not panic when no flag exists.
        run_promote(Some(&path)).expect("the flag file is writable");
        assert!(!path.exists());
    }

    #[test]
    fn status_reads_pending_flag() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("canary-rollback.json");
        // No flag → no panic.
        run_status(Some(&path)).expect("the flag file is readable");
        // With flag → no panic.
        CanaryState::write_rollback_flag(
            &path,
            &RollbackSignal {
                reason: Some("manual".into()),
                requested_by: None,
            },
        )
        .unwrap();
        run_status(Some(&path)).expect("the flag file is readable");
    }

    #[test]
    fn each_command_fails_with_exit_1_when_the_flag_path_is_blocked() {
        let tmp = tempfile::TempDir::new().unwrap();
        // A directory where the flag file should be: every platform refuses
        // to write, read or remove it as a file.
        let path = tmp.path().join("canary-rollback.json");
        std::fs::create_dir(&path).unwrap();

        let rollback = run_rollback(&RollbackOptions {
            reason: None,
            requested_by: None,
            flag_file: Some(&path),
        })
        .expect_err("a directory is not a file");
        assert_eq!(rollback.code(), 1);
        assert!(
            rollback
                .to_string()
                .starts_with("\u{274C} Failed to write canary rollback flag: "),
            "{rollback}"
        );

        let promote = run_promote(Some(&path)).expect_err("a directory is not a file");
        assert!(
            promote
                .to_string()
                .starts_with("\u{274C} Failed to clear canary rollback flag: "),
            "{promote}"
        );

        let status = run_status(Some(&path)).expect_err("a directory is not a file");
        assert!(
            status
                .to_string()
                .starts_with("\u{274C} Failed to read canary rollback flag: "),
            "{status}"
        );
    }

    #[test]
    fn rollback_or_report_returns_the_given_code_or_the_failure_code() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("canary-rollback.json");
        let opts = RollbackOptions {
            reason: None,
            requested_by: None,
            flag_file: Some(&path),
        };
        assert_eq!(rollback_or_report(&opts, 3), 3);
        assert!(path.exists());

        let unreachable = tmp.path().join("blocked.json");
        std::fs::create_dir(&unreachable).unwrap();
        let opts = RollbackOptions {
            flag_file: Some(&unreachable),
            ..opts
        };
        assert_eq!(rollback_or_report(&opts, 3), 1);
    }
}
