//! `autumn doctor` — first-run environment diagnostics.
//!
//! Runs a set of checks against the local environment and project configuration,
//! reports each as ✅/⚠️/❌ with a one-line remediation hint, and exits with
//! code 0 (all clear) or 1 (any failure detected).

#[cfg(test)]
use autumn_web::config::ProcessRole;

// ── Signing secret validation constants (mirrored from autumn-web) ────────────

/// Minimum byte length for a valid production signing secret.
const SIGNING_SECRET_MIN_LEN: usize = 32;

/// Known demo / template values that must never reach production.
const SIGNING_SECRET_DEMO_VALUES: &[&str] = &[
    "changeme",
    "change_me",
    "change-me",
    "secret",
    "supersecret",
    "super-secret",
    "super_secret",
    "your-secret-here",
    "your_secret_here",
    "insert-secret-here",
    "replace-this",
    "replace_me",
    "todo",
    "fixme",
    "example",
    "placeholder",
    "dev_only",
    "dev-only",
    "test_secret",
    "test-secret",
    "test",
    "password",
];

/// Known top-level keys in a valid `autumn.toml`.
#[cfg(test)]
const KNOWN_TOML_SECTIONS: &[&str] = &[
    "server",
    "database",
    "log",
    "telemetry",
    "health",
    "actuator",
    "cors",
    "session",
    "jobs",
    "auth",
    "security",
    "i18n",
    "storage",
    "backup",
    "mail",
    "profile",
    "compression",
];

mod acme_checks;
mod acme_preflight;
mod alert_sources;
mod alerts_mail;
mod client_auth;
mod config_checks;
mod config_values;
mod custom_domains;
mod db_checks;
mod edge;

#[cfg(test)]
use self::db_checks::check_table_boundaries;
#[cfg(test)]
use self::db_checks::check_table_boundaries_impl;
#[cfg(test)]
use self::db_checks::database_roles_verdict;
#[cfg(test)]
use self::media::DoctorTask;
#[cfg(test)]
use self::media::media_check_result;
#[cfg(test)]
use self::media::media_doctor_tasks;
#[cfg(test)]
use self::media::media_ssh_target;
mod http3_iroh;
mod local_checks;
mod mail_sources;
mod media;
mod ops_checks;
mod platform;
mod plugins_deps;
mod report;
mod role_sources;
mod runner;
mod runtime_sources;
mod source_scans;
mod toml_sources;
mod topology;
mod types;

pub use self::config_values::{boot_problems_in, run_config_load};
pub use self::edge::resolve_edge_capsule_bin;
pub use self::local_checks::{
    AutumnWebDependency, autumn_web_declarations_at, validate_toml_content,
    workspace_dependency_for,
};
#[cfg(test)]
pub use self::platform::DaemonServiceReport;
#[cfg(test)]
pub use self::platform::check_daemon_service_impl;
#[cfg(test)]
pub use self::platform::check_platform_support_impl;
#[cfg(test)]
pub use self::plugins_deps::check_dependencies_impl;
#[cfg(test)]
pub use self::report::compute_summary;
#[cfg(test)]
pub use self::report::exit_code;
#[cfg(test)]
pub use self::report::format_check_line;
#[cfg(test)]
pub use self::report::to_json_output;
pub use self::runner::run;
#[cfg(test)]
pub use self::types::CheckResult;
#[cfg(test)]
pub use self::types::CheckStatus;
pub use self::types::DoctorOptions;
#[cfg(test)]
mod daemon_service_tests;
#[cfg(test)]
mod media_doctor_tests;
#[cfg(test)]
mod platform_support_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod database_roles_tests;

#[cfg(test)]
mod table_boundaries_tests;
