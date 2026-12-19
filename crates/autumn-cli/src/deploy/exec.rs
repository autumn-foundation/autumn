//! Injectable remote-execution layer for `autumn deploy` (issue #1607, Slices 1–3).
//!
//! This module turns the dry-run deploy plan into REAL execution behind an
//! injectable [`DeployExecutor`], so the command-construction and execution paths
//! are unit-testable without a live host.
//!
//! ## What is real here
//!
//! - **First deploy (Slice 1, proxy-fronted in Slice 2):** [`first_deploy_ops`]
//!   installs the reverse proxy on the public port, stands the initial release up
//!   on a PRIVATE loopback slot port, and routes the proxy at it — so a later
//!   redeploy has a live upstream to flip away from.
//! - **Zero-downtime redeploy (Slice 2, AC-2/AC-3):** [`cutover_ops`] is the pure,
//!   ordered cutover sequence: upload → write the candidate's env (0600) + unit on
//!   a SEPARATE loopback port → start the candidate (old release keeps serving) →
//!   run pending migrations BEFORE cutover → bounded `/ready` gate on the
//!   candidate → health-gated proxy flip old→candidate → promote `current` → drain
//!   the old release → prune. Because [`run_ops`] stops at the first failure, a
//!   failed migration or a readiness timeout aborts BEFORE the flip with the old
//!   release still serving (AC-3 / AC-2 safety).
//! - **Blue/green slots:** the candidate always takes the slot the live release is
//!   NOT using (see [`SlotPlan`]), so the candidate never binds the live port and
//!   the two releases run side by side across the cutover.
//! - **Execution:** [`run_ops`] / [`execute_first_deploy`] / [`execute_redeploy`]
//!   iterate the ops and drive a [`DeployExecutor`]; the `execute_*` entrypoints
//!   refuse to run if any preflight check failed (AC-6 fail-fast). [`DeployMode`]
//!   / [`probe_deploy_state`] pick first-vs-redeploy from a remote probe.
//! - **Rollback (Slice 3, AC-4):** two forms are real. On a failed redeploy gate
//!   (migrate or readiness — anything at or before the health-gated flip) traffic
//!   never moved, so [`execute_redeploy`] AUTO-rolls-back: it drives
//!   [`candidate_teardown_ops`] (stop + disable the candidate slot unit, remove
//!   its release dir), leaves the proxy on the still-serving old release, and
//!   fails with [`DeployExecError::CandidateRolledBack`]. On demand,
//!   [`resolve_rollback_target`] finds the previous release and [`rollback_ops`] /
//!   [`execute_rollback`] bring its slot back up, flip the proxy to it, repoint
//!   `current`, and re-probe `/ready`; with no previous release the resolve fails
//!   with [`DeployExecError::NoPreviousRelease`] and nothing destructive runs. A
//!   FIRST deploy has no previous release, so a pre-go-live failure tears the
//!   candidate down and fails with [`DeployExecError::FirstDeployTornDown`].
//! - **Proxy:** the kamal-proxy CLI lives entirely in
//!   [`KamalProxyController`](super::proxy::KamalProxyController); the cutover
//!   orchestration here talks only to the [`ProxyController`] trait, so a Caddy
//!   controller could replace it without touching this file.
//! - **Real ssh/scp:** [`SshExecutor`] shells out to the system `ssh`/`scp`
//!   binaries via [`std::process::Command`] (no ssh crate is pulled in). The argv
//!   builders [`ssh_argv`]/[`scp_argv`] are pure functions.
//! - **Secret redaction:** the env-file contents travel as a [`Secret`] whose
//!   `Debug`/`Display` are redacted, and secrets are only ever written to a
//!   `0600` file — never placed on a command line or into an error message. The
//!   migrate one-shot sources secrets via a systemd `EnvironmentFile`, not argv.
//!
//! ## What is deferred (NOT implemented in this slice)
//!
//! - The **CI end-to-end container harness** that exercises the real `ssh` path
//!   against a live container — actually driving a rollback over ssh end-to-end —
//!   is Slice 4; live ssh is not exercised by these unit tests.
//! - A **Caddy** [`ProxyController`] — kamal-proxy
//!   is the confirmed proxy; Caddy is only the documented swappable alternative.
//!
//! The migrate step is fully real: the one-shot runs the uploaded release with
//! `AUTUMN_MIGRATE=1`, which the app runtime honors (alongside its other
//! env-gated one-shot modes such as `AUTUMN_BUILD_STATIC=1`) by applying pending
//! embedded migrations with the same locked applier a normal boot uses and
//! exiting 0/non-zero WITHOUT starting the server — so a failed migration aborts
//! before cutover (AC-3).
//!
//! [`ssh_argv`]: ssh::ssh_argv
//! [`scp_argv`]: ssh::scp_argv
//! [`ProxyController`]: super::proxy::ProxyController

pub use super::ssh_ident::{SshHost, SshUser};

mod deploy_ops;
mod error;
mod execute;
mod execute_teardown;
mod host_status;
mod markers;
mod migrate;
mod ops;
mod probe;
mod proxy_readiness;
mod public_port_rebind;
mod release_dir;
mod rollback_ops;
mod run;
mod slots;
mod sqlite_data;
mod ssh;
mod ssh_executor;

pub use self::deploy_ops::{cutover_ops, first_deploy_ops};
pub use self::error::DeployExecError;
pub use self::execute::{execute_first_deploy, execute_redeploy, execute_rollback};
pub use self::host_status::{
    HostStatusProbe, MaintenanceFlagSource, MaintenanceStatus, probe_host_status,
    probe_live_maintenance_flag,
};
pub use self::migrate::failed_before_migrating;
pub use self::ops::{DeployOp, FileContents, ManifestUpload, RemoteCommand, Secret};
pub use self::probe::{
    DeployMode, InstalledProxyPort, ProxyOptionsMarker, ProxyServiceOptions, PublicPortMove,
    probe_deploy_state, release_id_from_dir,
};
pub use self::proxy_readiness::{
    ProxyProvisioning, ProxyReadiness, assess_proxy_readiness, live_slot_marker_repair_op,
    reconcile_live_slot,
};
pub use self::public_port_rebind::{
    PublicPortRebindError, execute_public_port_rebind, public_port_rebind_ops,
};
pub use self::release_dir::{
    OldSlotState, ReleaseDirState, probe_release_dir, probe_rollback_target_dir, retry_drain_old,
};
pub use self::rollback_ops::{
    candidate_teardown_ops, first_deploy_teardown_ops, resolve_rollback_target, rollback_ops,
    rollback_teardown_ops,
};
pub use self::run::run_ops;
pub use self::slots::{
    LastDeploy, MigrateStep, SLOT_BLUE, SLOT_GREEN, SlotPlan, slot_app_port, slot_unit_name,
    unit_service_word,
};
pub use self::ssh::{DeployExecutor, SshTarget, shell_quote};
pub use self::ssh_executor::SshExecutor;

// Names only doc links in other deploy modules read.
#[cfg(doc)]
pub use self::migrate::PRE_MIGRATE_LABELS;
#[cfg(doc)]
pub use self::sqlite_data::sqlite_data_link_op;

// Names only the deploy test suites read.
#[cfg(test)]
pub use self::ops::CommandOutput;
#[cfg(test)]
pub use self::proxy_readiness::LIVE_SLOT_REPAIR_LABEL;
#[cfg(test)]
pub use self::slots::{LAST_DEPLOY_DEPLOYED, LAST_DEPLOY_TORN_DOWN};

/// The recording executor fake, shared across the deploy module's test suites.
///
/// Lives outside `mod tests` (and is `pub(crate)`) so the fleet rollout driver's
/// tests can drive N of these — one per host — against the SAME fake as the
/// single-host op-sequence tests, instead of growing a third near-duplicate copy
/// (issue #1621, plan §9.2). `#[cfg(test)]`, so nothing here reaches a release
/// build.
#[cfg(test)]
// `deploy` is private in this bin-only crate, so clippy calls `pub(crate)` redundant; it documents
// the intended crate-internal visibility.
#[allow(clippy::redundant_pub_crate)]
pub(crate) mod test_support;

#[cfg(test)]
mod tests;
