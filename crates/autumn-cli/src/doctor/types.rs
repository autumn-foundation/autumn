//! Check results, statuses, options and the `Check` trait.

use serde::Serialize;

/// Result status for a single diagnostic check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
}

/// Result of a single diagnostic check.
#[derive(Debug, Clone, Serialize)]
pub struct CheckResult {
    /// Short identifier for this check.
    pub name: &'static str,
    pub status: CheckStatus,
    /// Human-readable detail (what was found, or what went wrong).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// One-line remediation hint shown on warn/fail.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<&'static str>,
}

/// Aggregate counts across all checks.
#[derive(Debug, Clone, Serialize)]
pub struct Summary {
    pub passed: usize,
    pub warned: usize,
    pub failed: usize,
}

/// Options parsed from CLI flags.
#[derive(Clone, Copy)]
pub struct DoctorOptions {
    /// Emit machine-readable JSON instead of human text.
    pub json: bool,
    /// Treat warnings as failures (exit 1).
    pub strict: bool,
    /// Run active network probes (ACME preflight: port reachability, DNS
    /// pointing here). Off by default so `autumn doctor` stays offline and
    /// non-flaky; opt in with `--online` / `--preflight`.
    pub online: bool,
}

/// Extension point: implement this trait to add custom checks.
#[allow(dead_code)]
pub trait Check {
    fn run(&self) -> CheckResult;
}

/// A deprecated config key detected in the project's resolved configuration.
/// Used as input to [`check_deprecated_keys_impl`].
///
/// [`check_deprecated_keys_impl`]: super::config_checks::check_deprecated_keys_impl
#[derive(Debug, Clone)]
pub struct DoctorDeprecation {
    pub path: String,
    pub replacement: Option<String>,
    pub since: String,
    pub remove_in: String,
}

/// One plugin's wiring state, as `autumn doctor` can see it from the project's
/// `Cargo.toml`, `src/main.rs`, and (best effort) its migration history.
/// Input to [`check_plugin_residue_impl`] (issue #1631).
///
/// [`check_plugin_residue_impl`]: super::plugins_deps::check_plugin_residue_impl
// Four independent facts, each read from a different place; an enum would have to enumerate
// their combinations.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone)]
pub struct PluginWiring {
    /// The plugin's crate name.
    pub crate_name: String,
    /// Whether this is a community `autumn-plugin-*` crate. `plugin add` is
    /// dependency-only for those BY DESIGN — it never writes their mount — so
    /// "run `autumn plugin add` to finish the install" is wrong advice for
    /// them, and the finding has to say something else.
    pub community: bool,
    /// Whether `[dependencies]` declares it.
    pub dependency: bool,
    /// Whether anything in the app's sources looks like a mount of it —
    /// including a bare `<Name>Plugin::new(` with no crate path, which is
    /// enough to stop this check nagging about a plugin that IS wired.
    pub mount: bool,
    /// Whether a mount names the plugin's fully-qualified type path. Only this
    /// proves the app is reaching into *this* crate; a bare constructor could
    /// be the app's own same-named type, which is why the "mounted but not
    /// declared, so this does not compile" failure needs the stronger signal.
    pub mount_qualified: bool,
    /// Migration versions this plugin declares that the database still records
    /// as applied. Only meaningful when the plugin is otherwise gone; empty
    /// whenever the migration history could not be read.
    pub orphaned_migrations: Vec<String>,
}
