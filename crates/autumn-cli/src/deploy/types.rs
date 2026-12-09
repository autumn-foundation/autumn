//! Deploy errors, actions and options.

use std::time::Duration;

use super::fleet;

/// Bounded timeout for the SSH-reachability preflight probe. Kept short so the
/// check fails fast on an unreachable host instead of hanging on a dropped SYN.
pub(super) const SSH_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Default migrations directory scanned by the `migrate check` preflight grader.
pub(super) const MIGRATIONS_DIR: &str = "migrations";

/// Detail shown when no deploy target host is configured. Shared by the offline
/// host-present grader and the online SSH-reachability probe so `autumn deploy
/// check` and `autumn doctor` report the missing-host case identically.
pub(super) const DEPLOY_HOST_MISSING_DETAIL: &str = "no target host configured";

/// Remediation hint for a missing/blank `[deploy] host`. Shared so every surface
/// (offline `doctor`, online `deploy check`) points at the same fix.
///
/// #1621 EXTENDED this text with the fleet spelling rather than replacing it: the
/// literal substring `` `[deploy] host` `` is asserted by
/// `deploy_check_fails_fast_without_host` and quoted in operator runbooks, so it
/// must survive verbatim.
pub(super) const DEPLOY_HOST_MISSING_HINT: &str = "Set `[deploy] host` in autumn.toml to your server's SSH-reachable address \
     (or `[deploy] hosts = [\"<address>\", …]` to deploy a fleet)";

/// [`DeployError::BakeFailed`]: the host was rolled back.
pub const BAKE_ROLLED_BACK: &str = "The host was rolled back to the previous release.";

/// [`DeployError::BakeFailed`]: the automatic rollback did not finish.
pub const BAKE_ROLLBACK_FAILED: &str = "The automatic rollback did not finish, so the host can \
     still run the new release. Run `autumn deploy rollback`.";

/// [`DeployError::BakeFailed`]: the rollback target was not safe to use.
pub const BAKE_ROLLBACK_REFUSED: &str = "The automatic rollback was not safe, so the host still \
     runs the new release. Follow the recovery steps above.";

/// [`DeployError::BakeFailed`]: `--no-rollback` left the new release live.
pub const BAKE_FROZEN: &str = "--no-rollback is set, so the new release still serves. Run \
     `autumn deploy rollback` to roll back.";

/// Errors surfaced by `autumn deploy`.
#[derive(Debug, thiserror::Error)]
pub enum DeployError {
    /// The project configuration could not be loaded.
    #[error("failed to load configuration: {0}")]
    Config(String),

    /// `deploy` was invoked on a platform where it is not supported natively
    /// (issue #1616). Its own variant rather than [`Self::Config`]: nothing is
    /// wrong with the configuration, and prefixing this message with "failed to
    /// load configuration" would send the operator to the wrong file.
    #[error("{0}")]
    UnsupportedPlatform(String),

    /// One or more preflight graders failed.
    #[error(
        "preflight failed: {0} check(s) did not pass — resolve the issues above and re-run \
         `autumn deploy check`"
    )]
    PreflightFailed(usize),

    /// The release binary to upload was not found on disk.
    #[error("release binary not found at {0} — run `autumn build --embed` first")]
    BinaryMissing(String),

    /// Remote execution of the first deploy failed.
    #[error("deploy execution failed: {0}")]
    Exec(String),

    /// The post-cutover bake found a breach on a one-host deploy (issue #3069).
    ///
    /// A fleet reports a bake breach as [`Self::FleetHalted`] with the step
    /// `bake`. `result` is one of [`BAKE_ROLLED_BACK`], [`BAKE_ROLLBACK_FAILED`],
    /// [`BAKE_ROLLBACK_REFUSED`] or [`BAKE_FROZEN`].
    #[error(
        "the bake failed on {host}: {reason}. {result}{}",
        .schema_note.map_or_else(String::new, |note| format!(" Note: {note}"))
    )]
    BakeFailed {
        /// The host.
        host: String,
        /// The breach.
        reason: String,
        /// What the deploy did about it.
        result: &'static str,
        /// Set when a migration ran: the rollback restored binaries only.
        schema_note: Option<&'static str>,
    },

    /// A multi-host rollout stopped mid-fleet (issue #1621, AC-3).
    ///
    /// **Boxed deliberately.** The payload is seven fields (160 bytes) and
    /// `DeployError` is the `Err` type of essentially every function in this
    /// module, so inlining it would make each of ~30 `Result`s carry the halt
    /// report on its happy path — which `clippy::result_large_err` (armed by the
    /// workspace's `-D warnings` gate) refuses, correctly. One allocation on the
    /// rarest path is the right trade.
    #[error("{0}")]
    FleetHalted(Box<FleetHalt>),

    /// A fleet-wide `deploy rollback` did not restore every host (issue #1621).
    ///
    /// Unlike [`Self::FleetHalted`] this is not a partial-state report: a fleet
    /// rollback is **best-effort-continue**, so every host was attempted and the
    /// per-host table printed above it is the detail. Two counts are all this
    /// carries — never a host-specific string built from a driver error.
    ///
    /// Returned when ANY host was left un-rolled-back — its rollback failed, or it
    /// had no previous release to return to. Partial success is failure here: the
    /// contract is that the FLEET returns to its previous release, and a fleet where
    /// one host could not follow the others is mixed.
    #[error(
        "fleet rollback incomplete: {not_rolled_back} of {total} host(s) were not rolled back \
         — see the per-host table above. A host with no previous release recorded cannot be \
         rolled back; deploy the intended release to it explicitly, or retry one host with \
         `autumn deploy rollback --only <host>`"
    )]
    FleetRollbackFailed {
        /// Hosts left un-rolled-back (failed, or nothing to roll back to).
        not_rolled_back: usize,
        /// Hosts attempted.
        total: usize,
    },

    /// `deploy status --strict` found drift (issue #1621, AC-6).
    ///
    /// Carries no payload: the status table printed above IS the report, and this
    /// error exists so drift is alertable from cron — the default (non-`--strict`)
    /// status never fails on drift.
    #[error(
        "fleet drift detected — the status table above names each host and reason \
         (`--strict` exits non-zero on drift so it can be alerted on)"
    )]
    DriftDetected,

    /// A fleet `deploy maintenance on|off` did not reach every host (issue #1621,
    /// AC-5).
    ///
    /// Best-effort-and-aggregate: every host was attempted, the per-host table
    /// above names the ones that DID change (they are deliberately NOT reversed —
    /// that would reopen the window the operator is closing), and this carries
    /// only counts — never a host-derived string.
    #[error(
        "fleet maintenance {verb} incomplete: {failed} of {total} host(s) failed — the \
         table above names the hosts that DID change, so they can be reversed by hand \
         if the fleet must stay consistent"
    )]
    FleetMaintenanceFailed {
        /// Which verb was fanned out (`"on"` / `"off"`).
        verb: &'static str,
        /// Hosts whose change failed.
        failed: usize,
        /// Hosts attempted.
        total: usize,
    },
}

/// The partial-fleet state a halted rollout leaves behind (issue #1621, AC-3).
///
/// Every field is a host name or a `&'static str` op label — never a shell line, a
/// remote path, or a formatted driver error (a failed migration's source can embed
/// the database URL). The lists describe the FINAL state, after any automatic
/// compensation: a host whose rollback failed stays in `still_on_new`, which is the
/// whole point of reporting them.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "fleet rollout halted at {failed_host} during `{failed_step}` — the remaining hosts were \
     not touched, and any migration that already ran was NOT rolled back (automatic \
     compensation restores binaries only)"
)]
pub struct FleetHalt {
    /// Host the rollout stopped on.
    pub failed_host: String,
    /// Label of the step that failed on it.
    pub failed_step: &'static str,
    /// Hosts whose previous release is serving again — either their own
    /// pre-boundary teardown or the fleet's compensating rollback.
    pub rolled_back: Vec<String>,
    /// Hosts left with nothing installed — either a torn-down first-deploy
    /// candidate or a first deploy the fleet compensated away.
    pub torn_down: Vec<String>,
    /// Hosts left running the NEW release, in rollout order.
    pub still_on_new: Vec<String>,
    /// Hosts that cut over but whose post-cutover housekeeping failed, with the
    /// step label. Recorded even when the host was later compensated, because the
    /// debris (an unwritten `shared/proxy-options` marker in particular) outlives
    /// the rollback and fails the NEXT deploy closed.
    pub degraded: Vec<(String, &'static str)>,
    /// Hosts whose first deploy was torn down, but whose proxy route removal
    /// failed (issue #2270), with the step label. Also present in `torn_down`
    /// (the app really is gone), but named here TOO so an API caller or an
    /// alert built from this struct — not just the console table — can tell a
    /// clean compensation apart from one whose public port may still answer
    /// 502 until it is redeployed or the route is removed by hand.
    pub route_removal_failed: Vec<(String, &'static str)>,
    /// Hosts the fleet deliberately did NOT roll back, with the reason.
    pub manual: Vec<(String, &'static str)>,
}

impl FleetHalt {
    /// The risk that the failed step leaves, when the step label alone does not
    /// name it (issue #2279). A `drain-old` halt has a risk only while the host
    /// is still on the new release. A rollback leaves one slot running.
    #[must_use]
    pub fn risk(&self) -> Option<&'static str> {
        (self.failed_step == fleet::DRAIN_OLD_LABEL
            && self.still_on_new.contains(&self.failed_host))
        .then_some(fleet::OLD_SLOT_MAY_RUN_NOTE)
    }
}

/// Which `autumn deploy` subcommand to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeployAction {
    /// Run the preflight and report pass/fail.
    Check,
    /// Print the systemd unit and the ordered deploy plan (dry-run).
    Plan,
    /// Run the preflight, then perform a REAL on-demand rollback over SSH.
    Rollback,
    /// Run the preflight, then perform a REAL first deploy over SSH.
    Up,
    /// Report every configured host's state, read-only (issue #1621, AC-6).
    Status,
    /// Turn maintenance mode ON across every configured host (issue #1621, AC-5).
    ///
    /// The flags travel in [`DeployOptions::maintenance`] so this enum stays
    /// fieldless and `Copy`.
    MaintenanceOn,
    /// Turn maintenance mode OFF across every configured host (issue #1621, AC-5).
    MaintenanceOff,
}

/// The `autumn deploy maintenance on` flags (issue #1621, AC-5).
///
/// Exactly the flag set of the existing local `autumn maintenance on`, because the
/// two write the SAME wire format — `autumn_web::maintenance::MaintenanceConfig` —
/// and an operator who knows one must not have to learn the other. This is a plain
/// owned mirror of `MaintenanceOnOptions` (which borrows, and carries a test-only
/// path override that has no meaning for a remote host).
///
/// Carried in [`DeployOptions`] rather than as a [`DeployAction`] payload so the
/// action enum stays fieldless and `Copy`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MaintenanceOnArgs {
    /// Human-readable message shown in the 503 body.
    pub message: Option<String>,
    /// CIDR blocks / IPs whose requests bypass the gate.
    pub allow_ips: Vec<String>,
    /// Let GET/HEAD/OPTIONS through while blocking writes.
    pub readonly: bool,
    /// `(header name, expected value)` that bypasses the gate.
    pub bypass_header: Option<(String, String)>,
}

/// Flags that modify a [`DeployAction`] (issue #1621, plan §3.1).
///
/// Carried **beside** the action rather than inside it: [`DeployAction`] is a
/// fieldless `Copy` enum matched 1:1 by `run_deploy_command`, and giving its
/// variants payloads would ripple into every call site and test for no gain. This
/// struct is also the natural home for the later fleet flags (`--json`,
/// `--strict`, the maintenance verb) and, in Phase 2, `--role` — so it derives
/// [`Default`] and every construction site outside the CLI uses
/// `..DeployOptions::default()`, making each addition a non-event.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeployOptions {
    /// Restrict the command to these hosts, a subset of `[deploy] hosts` (the
    /// repeatable `--only`). Empty means the whole configured fleet.
    ///
    /// A **repair lever, not a convenience**: narrowing a rollout is how an
    /// operator ends up with a mixed fleet on purpose, so the CLI says so out
    /// loud whenever this excludes a configured host.
    pub only: Vec<String>,
    /// Halt and FREEZE a failed rollout instead of compensating it (`--no-rollback`).
    ///
    /// The hosts that already cut over are left exactly as they are for
    /// inspection, and named in the state table. See [`FleetUpInput::auto_rollback`].
    ///
    /// [`FleetUpInput::auto_rollback`]: super::up::FleetUpInput::auto_rollback
    pub no_rollback: bool,
    /// `deploy status --json`: emit the stable machine-readable report (the repo's
    /// skills are a first-class consumer) instead of the table.
    pub json: bool,
    /// `deploy status --strict`: exit non-zero when ANY drift is detected, so
    /// drift is alertable from cron. The default status always exits 0 (it is a
    /// report, not a judgement).
    pub strict: bool,
    /// The `deploy maintenance on` flags. `Some` only for
    /// [`DeployAction::MaintenanceOn`]; `None` everywhere else (including
    /// `MaintenanceOff`, which takes no flags).
    pub maintenance: Option<MaintenanceOnArgs>,
    /// `deploy up --bake-secs`: the bake time, over `[deploy.bake]
    /// duration_secs`. `Some(0)` turns the bake off (issue #3069).
    pub bake_secs: Option<u64>,
}
