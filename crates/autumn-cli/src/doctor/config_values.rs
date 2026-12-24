//! The config values boot refuses, and the `AUTUMN_*` values it ignores.
//!
//! The `autumn_toml` check reads key names. This one reads values, and it
//! asks the loader the app boots with instead of repeating its rules: each
//! profile loads in a child `autumn` process ([`run_config_load`]), and the
//! parent grades the error it returned and the lines it wrote to stderr. A
//! child keeps those lines out of doctor's own output, and a new rule in the
//! loader needs no change here. A config that loads then goes through the
//! checks boot makes after the load ([`boot_checks`]).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

use autumn_web::config::{AutumnConfig, ConfigError};
use autumn_web::reexports::tracing;
use serde::{Deserialize, Serialize};

use self::boot_checks::{BootFindings, boot_findings, refused_in_other_rows};
use super::types::{CheckResult, CheckStatus};
use crate::deploy::canonicalize_deploy_profile;

mod boot_checks;

const NAME: &str = "config_values";

/// The hidden subcommand the parent starts. Same name as in `Commands`.
const LOAD_COMMAND: &str = "config-load";

/// Why a load failed, as far as the grading cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum LoadErrorKind {
    /// A file is unreadable, is not TOML, or holds a value of the wrong type.
    /// No environment variable can repair it.
    File,
    /// The encrypted credentials did not open. The key often exists only on
    /// the server.
    Credentials,
    /// Any other refusal. It can depend on the environment.
    Validation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct LoadError {
    pub kind: LoadErrorKind,
    pub message: String,
}

impl From<&ConfigError> for LoadError {
    fn from(error: &ConfigError) -> Self {
        let kind = match error {
            ConfigError::Io(_) | ConfigError::Parse(_) => LoadErrorKind::File,
            ConfigError::Credentials(_) => LoadErrorKind::Credentials,
            _ => LoadErrorKind::Validation,
        };
        Self {
            kind,
            // The key path is on a line of its own; a doctor row is one line.
            message: error.to_string().trim_end().replace("\nin `", " in `"),
        }
    }
}

/// What the child prints on stdout.
#[derive(Debug, Serialize, Deserialize)]
struct LoadReport {
    error: Option<LoadError>,
    refused: Vec<String>,
    doubtful: Vec<String>,
    /// Refusals that doctor grades in a row of their own.
    other_rows: Vec<String>,
}

/// One profile's load.
#[derive(Debug)]
pub(super) struct ProfileLoad {
    pub profile: String,
    /// Whether this is the profile the current environment selects.
    pub active: bool,
    pub error: Option<LoadError>,
    /// Values that load and then stop the boot.
    pub refused: Vec<String>,
    /// Values that stop the boot, unless the app's code replaces the part they
    /// configure.
    pub doubtful: Vec<String>,
    /// `AUTUMN_*` values the loader dropped, in its own words.
    pub ignored: Vec<String>,
}

/// Every profile the config files declare, by canonical name.
///
/// `files` are the profiles of the `autumn-<profile>.toml` files. The loader
/// reads one file per profile and prefers the spelling the operator selected,
/// so when `autumn-prod.toml` and `autumn-production.toml` both exist, both
/// spellings stay: each reads its own file. The same goes for `dev`.
pub(super) fn declared_profiles(
    base: &toml::Table,
    files: impl IntoIterator<Item = String>,
) -> BTreeSet<String> {
    let files: BTreeSet<String> = files.into_iter().collect();
    let mut declared: BTreeSet<String> = base
        .get("profile")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flat_map(toml::Table::keys)
        .chain(&files)
        .map(|name| canonicalize_deploy_profile(name))
        .collect();
    for (short, long) in [("prod", "production"), ("dev", "development")] {
        if files.contains(short) && files.contains(long) {
            declared.insert(long.to_owned());
        }
    }
    declared
}

/// The name in `declared` that the active profile's load covers.
///
/// `selected` is the spelling in `AUTUMN_ENV`, `canonical` its profile.
pub(super) fn active_profile(
    declared: &BTreeSet<String>,
    canonical: &str,
    selected: &str,
) -> String {
    let selected = selected.to_ascii_lowercase();
    if matches!(selected.as_str(), "production" | "development") && declared.contains(&selected) {
        selected
    } else {
        canonical.to_owned()
    }
}

/// The lines of the loader's stderr that say it dropped an `AUTUMN_*` value.
pub(super) fn ignored_values(stderr: &str) -> Vec<String> {
    stderr
        .lines()
        .map(str::trim)
        .filter(|line| line.contains("AUTUMN_") && line.contains("ignoring"))
        .map(|line| line.strip_prefix("Warning: ").unwrap_or(line).to_owned())
        .collect()
}

/// Grade the loads (pure).
///
/// The active profile is graded on everything. Another profile is graded on
/// its files alone: its secrets are normally not in this environment, so a
/// validation error there proves nothing.
pub(super) fn grade_config_values(loads: &[ProfileLoad]) -> CheckResult {
    let mut refused = Vec::new();
    let mut locked = Vec::new();
    for load in loads {
        let Some(error) = &load.error else { continue };
        let line = format!("profile {}: {}", load.profile, error.message);
        match error.kind {
            LoadErrorKind::File => refused.push(line),
            LoadErrorKind::Validation if load.active => refused.push(line),
            LoadErrorKind::Credentials if load.active => locked.push(line),
            LoadErrorKind::Validation | LoadErrorKind::Credentials => {}
        }
    }
    let active = || loads.iter().filter(|load| load.active);
    refused.extend(active().flat_map(|load| {
        load.refused
            .iter()
            .map(|finding| format!("profile {}: {finding}", load.profile))
    }));
    let doubtful: Vec<String> = active().flat_map(|load| load.doubtful.clone()).collect();
    let ignored: Vec<String> = active().flat_map(|load| load.ignored.clone()).collect();

    let (status, hint) = if !refused.is_empty() {
        (
            CheckStatus::Fail,
            "Fix the value: the app stops at boot with this error",
        )
    } else if !ignored.is_empty() {
        (
            CheckStatus::Warn,
            "Fix or unset the value: boot drops an environment value it cannot read and keeps \
             the one from autumn.toml or the default",
        )
    } else if !doubtful.is_empty() {
        (
            CheckStatus::Warn,
            "Fix the value: boot does not run with it as written",
        )
    } else if !locked.is_empty() {
        (
            CheckStatus::Warn,
            "Set AUTUMN_MASTER_KEY to check the values here; without the key the app stops at boot",
        )
    } else {
        let profiles: Vec<&str> = loads.iter().map(|load| load.profile.as_str()).collect();
        return CheckResult {
            name: NAME,
            status: CheckStatus::Pass,
            detail: Some(format!("boot accepts the values ({})", profiles.join(", "))),
            hint: None,
        };
    };
    let findings = [refused, ignored, doubtful, locked].concat();
    CheckResult {
        name: NAME,
        status,
        detail: Some(findings.join("; ")),
        hint: Some(hint),
    }
}

/// Load every declared profile and grade the result.
pub(super) fn check_config_values(active: &str, declared: BTreeSet<String>) -> CheckResult {
    let others = declared.into_iter().filter(|name| name != active);
    let loads = std::iter::once((active.to_owned(), true))
        .chain(others.map(|name| (name, false)))
        .map(|(profile, active)| load_in_child(profile, active))
        .collect::<std::io::Result<Vec<_>>>();
    match loads {
        Ok(loads) => grade_config_values(&loads),
        Err(error) => CheckResult {
            name: NAME,
            status: CheckStatus::Warn,
            detail: Some(format!("could not load the config to check it: {error}")),
            hint: Some("Run `autumn doctor` again; report it if it repeats"),
        },
    }
}

fn load_in_child(profile: String, active: bool) -> std::io::Result<ProfileLoad> {
    let mut command = Command::new(std::env::current_exe()?);
    // The active profile keeps the environment as it is, spelling included.
    if !active {
        command.env("AUTUMN_ENV", &profile);
    }
    let (report, ignored) = run_load(&mut command)?;
    Ok(ProfileLoad {
        profile,
        active,
        error: report.error,
        refused: report.refused,
        doubtful: report.doubtful,
        ignored,
    })
}

/// The variables a child needs to start at all. `LLVM_PROFILE_FILE` tells an
/// instrumented build where to write its counters.
const PROCESS_ENV: [&str; 6] = [
    "PATH",
    "HOME",
    "SYSTEMROOT",
    "LD_LIBRARY_PATH",
    "DYLD_LIBRARY_PATH",
    "LLVM_PROFILE_FILE",
];

/// Why the app stops at boot when its config is the files in `dir` and its
/// environment is `env`. Nothing else in this process's environment counts.
pub fn boot_problems_in(
    dir: &Path,
    env: &BTreeMap<String, String>,
) -> std::io::Result<Vec<String>> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .current_dir(dir)
        .env_clear()
        .envs(
            PROCESS_ENV
                .iter()
                .filter_map(|key| Some((key, std::env::var_os(key)?))),
        )
        .envs(env)
        .env("AUTUMN_MANIFEST_DIR", dir);
    let (report, _) = run_load(&mut command)?;
    Ok(report
        .error
        .map(|error| error.message)
        .into_iter()
        .chain(report.refused)
        .chain(report.other_rows)
        .chain(report.doubtful)
        .collect())
}

/// Run `autumn config-load` in the environment of `command`. Returns its
/// report and the values it dropped.
fn run_load(command: &mut Command) -> std::io::Result<(LoadReport, Vec<String>)> {
    let output = command
        .arg(LOAD_COMMAND)
        // The `autumn_toml` check reports unknown keys. This CLI is built
        // without some of the app's features, so a strict load here would
        // also refuse keys that the app knows.
        .env("AUTUMN_SERVER__STRICT_CONFIG", "false")
        .output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let report = serde_json::from_slice(&output.stdout).map_err(|_| {
        std::io::Error::other(format!(
            "`autumn {LOAD_COMMAND}` ended with {} and no report: {}",
            output.status,
            stderr.trim()
        ))
    })?;
    Ok((report, ignored_values(&stderr)))
}

/// Run `autumn config-load`: load the config and check it as the app does, and
/// print the outcome as JSON.
pub fn run_config_load() {
    // The loader reports some dropped values through `tracing` only. A
    // subscriber can be set once per process, and this process sets no other.
    let _ = tracing::subscriber::set_global_default(WarnToStderr);
    let (error, findings, other_rows) = match AutumnConfig::load_lenient_unknown_roots() {
        Ok(config) => (None, boot_findings(&config), refused_in_other_rows(&config)),
        Err(error) => (
            Some(LoadError::from(&error)),
            BootFindings::default(),
            Vec::new(),
        ),
    };
    let report = LoadReport {
        error,
        refused: findings.refused,
        doubtful: findings.doubtful,
        other_rows,
    };
    println!("{}", serde_json::json!(report));
}

/// Writes the message of each `WARN` event to stderr.
struct WarnToStderr;

impl tracing::Subscriber for WarnToStderr {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() <= tracing::Level::WARN
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        event.record(&mut MessageToStderr);
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

struct MessageToStderr;

impl tracing::field::Visit for MessageToStderr {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            eprintln!("{value:?}");
        }
    }
}

#[cfg(test)]
mod tests;
