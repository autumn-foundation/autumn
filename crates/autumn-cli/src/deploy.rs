//! `autumn deploy` — push-button, zero-downtime deploys to a VPS (issue #1607).
//!
//! This slice implements the locally-verifiable spine of the command:
//!
//! - **`check`** runs a preflight (SSH reachability, signing secret, database
//!   URL, and a `migrate check`) and reports pass/fail, exiting non-zero if any
//!   grader fails.
//! - **`plan`** renders the systemd service unit and the ordered zero-downtime
//!   rollout plan as a pure dry-run — it touches nothing remote.
//! - **`up`** performs a REAL deploy: it runs the same preflight as `check`
//!   (aborting before touching the server if anything fails), then drives the
//!   ordered host-prep + first-deploy or zero-downtime cutover sequence against
//!   an injectable executor (the real one shells out to system `ssh`/`scp`), with
//!   auto-rollback of the candidate on a pre-cutover failure. See [`exec`].
//! - **`rollback`** performs a REAL on-demand rollback (Slice 3, AC-4): it
//!   resolves the previous release on the target, flips the proxy back to it,
//!   repoints `current`, and re-probes `/ready` — failing loudly when there is no
//!   previous release to roll back to.
//!
//! Only the CI end-to-end harness that exercises rollback over real ssh against a
//! container remains (Slice 4). The plan/unit generators here are pure functions
//! so they can be unit-tested without a server, and the preflight graders are
//! shared with `autumn doctor`.

mod bake;
pub mod exec;
// `fleet` stays private: every item is `pub(crate)` and only `deploy` uses it.
mod fleet;
pub mod media;
pub mod proxy;
mod ssh_ident;

mod alerts;
mod bake_compensate;
mod db_target;
mod entry;
mod fleet_refusals;
mod graders;
mod host_config;
mod maintenance;
mod output;
mod plan;
mod preflight_run;
mod public_port;
mod release_files;
mod resolved;
mod resolved_fleet;
mod rollback;
mod runtime_config;
mod sqlite_data;
mod status;
mod types;
mod up;
mod up_with;

pub use self::db_target::deploy_profile_env_overlay;
pub use self::db_target::resolve_project_name;
pub use self::graders::DOCTOR_PREFLIGHT_GRADERS;
pub use self::preflight_run::is_production_profile;
pub use self::resolved::canonicalize_deploy_profile;
pub use self::resolved::deploy_host_list;
use self::resolved::is_dir_char;
use self::resolved::is_safe_word;
pub use self::resolved::resolve_deploy_names;
pub use self::resolved::trimmed_deploy_profile;

pub use self::entry::run;
pub use self::graders::{
    grade_database_url, grade_deploy_hosts_present, grade_fleet_ssh_reachability,
    grade_migrate_check, grade_signing_secret,
};
pub use self::plan::render_app_unit;
pub use self::resolved::ResolvedDeployConfig;
pub use self::resolved_fleet::{PreflightCheck, ResolvedFleet};
pub use self::types::{DeployAction, DeployOptions, MaintenanceOnArgs};
// Test code in this module's older children and in `migrate.rs` reaches
// these through `crate::deploy`.
#[cfg(test)]
pub use self::graders::grade_migrate_check_for;
#[cfg(test)]
pub use self::plan::build_deploy_plan;
#[cfg(test)]
pub use self::resolved::SqliteDataPlacement;
#[cfg(test)]
pub use self::sqlite_data::{SqliteDataFile, classify_sqlite_data_file};
#[cfg(test)]
mod tests;
