//! Why an `autumn migrate` command failed.
//!
//! Each message is the text the command prints last, so `main` can print it
//! and exit with [`MigrateError`]'s code.

use std::fmt::Write as _;
use std::path::PathBuf;

use autumn_web::migrate::MigrationError;

use super::DIESEL_CLI_INSTALL_STEPS;
use crate::exit::Exit;

/// A failed `autumn migrate` command.
#[derive(Debug, thiserror::Error)]
pub enum MigrateError {
    /// The command printed why it failed, and exits 1.
    #[error("the failure is printed above")]
    AlreadyReported,
    /// A project-root `.env` exists but cannot be read or parsed.
    #[error("  \u{274C} .env: {0}")]
    Dotenv(#[from] autumn_web::dotenv::DotenvError),
    /// No database URL is set in the environment or in `autumn.toml`.
    #[error(
        "\u{2717} No database URL found.\n  Set database.primary_url (or database.url) in \
         autumn.toml, or set AUTUMN_DATABASE__PRIMARY_URL / AUTUMN_DATABASE__URL / DATABASE_URL."
    )]
    NoDatabaseUrl,
    /// The configured databases cannot be migrated together.
    #[error("{0}")]
    Topology(String),
    /// The migrations directory is missing, or the command cannot use it.
    #[error("\u{2717} {0}")]
    MigrationsDir(String),
    /// The `diesel` CLI is not on `PATH`.
    #[error("\u{2717} diesel CLI not found on PATH.\n{}", DIESEL_CLI_INSTALL_STEPS)]
    DieselCliMissing,
    /// The maintenance flag file cannot be written.
    #[error("\u{274C} Failed to enable maintenance mode: {0}")]
    EnableMaintenance(#[source] std::io::Error),
    /// `migrate baseline --force` failed on one target.
    #[error("\u{274C} Re-baseline failed for {label}: {source}")]
    Rebaseline {
        /// The target, such as `control` or `shard:eu`.
        label: String,
        /// Why.
        source: MigrationError,
    },
    /// `migrate baseline` failed on one target.
    #[error("\u{274C} Baseline failed for {label}: {source}")]
    Baseline {
        /// The target.
        label: String,
        /// Why.
        source: MigrationError,
    },
    /// `migrate check` cannot read the migrations.
    #[error("\u{2717} Migration safety check failed: {0}")]
    SafetyCheck(String),
    /// `migrate check` found a migration that is unsafe for a rolling deploy.
    #[error(
        "\u{2717} One or more migrations contain operations that are unsafe for a live rolling \
         deploy.\n  Review the findings above, apply the expand/contract pattern where \
         needed,\n  or coordinate a maintenance window before deploying these migrations."
    )]
    UnsafeForRollingDeploy,
    /// `migrate down --to` names a version that is not applied.
    #[error(
        "\u{2717} Version {0} is not a currently applied user migration.\n  Check `autumn \
         migrate status` to see the applied user migrations."
    )]
    NotApplied(String),
    /// `migrate down` in production without `--yes-i-mean-prod`.
    #[error(
        "\u{2717} Production profile detected.\n  Rolling back migrations in production \
         requires explicit confirmation.\n  Re-run with --yes-i-mean-prod to proceed."
    )]
    ProductionNeedsConfirmation,
    /// Planned rollback migrations that have no executable `down.sql`.
    #[error("{}", missing_down_message(.0))]
    MissingDown(Vec<String>),
    /// Planned rollback migrations that revert a `CONCURRENTLY` index inside
    /// a transaction.
    #[error("{}", concurrent_in_transaction_message(.0))]
    ConcurrentInTransaction(Vec<String>),
    /// The rollback plan of one target cannot be read.
    #[error("\u{2717} Could not preflight rollback for {label}: {source}")]
    Preflight {
        /// The target.
        label: String,
        /// Why.
        source: MigrationError,
    },
    /// The targets would roll back different versions.
    #[error("{}", divergent_plans_message(.0))]
    DivergentPlans(Vec<(String, Vec<String>)>),
    /// A rollback failed on one target.
    #[error("{}", rollback_failed_message(label, source, *maintenance_on))]
    RollbackFailed {
        /// The target.
        label: String,
        /// Why.
        source: MigrationError,
        /// Whether maintenance mode is still on.
        maintenance_on: bool,
    },
    /// The pending framework migrations cannot be listed.
    #[error("\u{2717} Failed to check framework migration status: {0}")]
    FrameworkStatus(#[source] MigrationError),
    /// `diesel migration list` exited non-zero.
    #[error("\n\u{2717} Failed to check migration status for {}.", .0.display())]
    StatusFailed(PathBuf),
    /// `diesel migration list` could not start.
    #[error("\u{2717} Failed to run diesel migration list for {}: {source}", dir.display())]
    StatusSpawn {
        /// The migrations directory.
        dir: PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// `migrate new` got a name that is not `snake_case`. Exits 2.
    #[error("error: {0}")]
    BadName(String),
    /// `migrate new` could not create the migration.
    #[error("error: {0}")]
    New(String),
    /// A config source exists but cannot be used.
    #[error("{}", .0.report_line())]
    Config(#[from] ConfigError),
}

/// A config source that exists but cannot be used: an `autumn.toml` (or
/// profile overlay) that cannot be read or parsed, a `.env` that does not
/// parse, or a malformed `[[database.shards]]` entry.
///
/// The runtime refuses each of these, so the CLI refuses them too rather
/// than resolve a different database than the app would.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// A config file exists but cannot be read.
    #[error("Failed to read {}: {source}", path.display())]
    Read {
        /// The file.
        path: PathBuf,
        /// Why the read failed.
        #[source]
        source: std::io::Error,
    },
    /// A config file is not valid TOML.
    #[error("Failed to parse {}: {source}", path.display())]
    Parse {
        /// The file.
        path: PathBuf,
        /// Why the parse failed.
        #[source]
        source: toml::de::Error,
    },
    /// A project `.env` exists but cannot be read or parsed.
    #[error(".env: {0}")]
    Dotenv(#[from] autumn_web::dotenv::DotenvError),
    /// A `[[database.shards]]` entry is malformed.
    #[error("{0}")]
    Shard(String),
}

impl ConfigError {
    /// The line the CLI prints for this error, with its marker.
    #[must_use]
    pub fn report_line(&self) -> String {
        match self {
            Self::Dotenv(error) => format!("  \u{274C} .env: {error}"),
            other => format!("\u{2717} {other}"),
        }
    }
}

impl From<ConfigError> for Exit {
    fn from(error: ConfigError) -> Self {
        Self::failure(error.report_line())
    }
}

impl From<MigrateError> for Exit {
    fn from(error: MigrateError) -> Self {
        match error {
            MigrateError::AlreadyReported => Self::silent(1),
            MigrateError::BadName(_) => Self::failure(error.to_string()).with_code(2),
            other => Self::failure(other.to_string()),
        }
    }
}

fn missing_down_message(names: &[String]) -> String {
    let mut out = String::from(
        "\u{2717} The following migration(s) have no executable down.sql and cannot be reverted:",
    );
    for name in names {
        let _ = write!(out, "\n    \u{2022} {name}");
    }
    out.push_str("\n  Add a down.sql to each migration before running `autumn migrate down`.");
    out
}

fn concurrent_in_transaction_message(names: &[String]) -> String {
    let mut out = String::from(
        "\u{2717} The following migration(s) revert a `CONCURRENTLY` index but do not set \
         `run_in_transaction = false` and cannot be reverted safely:",
    );
    for name in names {
        let _ = write!(out, "\n    \u{2022} {name}");
    }
    out.push_str(
        "\n  `PostgreSQL` rejects `CONCURRENTLY` index operations inside a transaction, so the \
         revert would fail partway through. Add `run_in_transaction = false` to each \
         migration's metadata.toml before running `autumn migrate down`.",
    );
    out
}

fn divergent_plans_message(plans: &[(String, Vec<String>)]) -> String {
    let mut out = String::from(
        "\u{2717} Refusing to roll back: target rollback plans diverge.\n  Each target's plan \
         is computed from its own applied history, and they differ \u{2014}\n  likely because a \
         previous multi-target migrate failed partway. Rolling back now\n  would leave targets \
         at different schema versions (or drop a migration's objects\n  from a lagging target \
         while keeping them on others).",
    );
    for (label, plan) in plans {
        if plan.is_empty() {
            let _ = write!(out, "\n    \u{2022} {label}: nothing to roll back");
        } else {
            let _ = write!(out, "\n    \u{2022} {label}: {}", plan.join(", "));
        }
    }
    out.push_str(
        "\n  Reconcile the targets first (`autumn migrate status` per target), then re-run\n  \
         scoped with --shard <name> or --control-only to roll back one target at a time.",
    );
    out
}

fn rollback_failed_message(label: &str, source: &MigrationError, maintenance_on: bool) -> String {
    let mut out = format!("\n\u{2717} Rollback failed for {label}: {source}");
    if maintenance_on {
        out.push_str(
            "\n  \u{26A0}\u{FE0F}  Maintenance mode left ON for safety. Investigate, then run \
             `autumn maintenance off` to re-open traffic.",
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn already_reported_exits_1_with_nothing_more_to_print() {
        let exit = Exit::from(MigrateError::AlreadyReported);
        assert_eq!(exit.code(), 1);
        assert_eq!(exit.message(), None);
    }

    #[test]
    fn a_bad_name_exits_2() {
        let exit = Exit::from(MigrateError::BadName("'X' is not snake_case".to_owned()));
        assert_eq!(exit.code(), 2);
        assert_eq!(exit.message(), Some("error: 'X' is not snake_case"));
    }

    #[test]
    fn other_errors_exit_1_with_their_message() {
        let exit = Exit::from(MigrateError::NotApplied("20990101000000".to_owned()));
        assert_eq!(exit.code(), 1);
        assert_eq!(
            exit.message(),
            Some(
                "\u{2717} Version 20990101000000 is not a currently applied user migration.\n  \
                 Check `autumn migrate status` to see the applied user migrations."
            )
        );
    }

    #[test]
    fn list_messages_name_each_migration_on_its_own_line() {
        let names = vec!["a_one".to_owned(), "b_two".to_owned()];
        let missing = MigrateError::MissingDown(names.clone()).to_string();
        assert!(missing.contains("\n    \u{2022} a_one\n    \u{2022} b_two\n  Add a down.sql"));
        let concurrent = MigrateError::ConcurrentInTransaction(names).to_string();
        assert!(concurrent.contains("\n    \u{2022} b_two\n  `PostgreSQL` rejects"));
    }

    #[test]
    fn divergent_plans_list_each_target() {
        let message = MigrateError::DivergentPlans(vec![
            ("control".to_owned(), vec!["2".to_owned(), "1".to_owned()]),
            ("shard:eu".to_owned(), Vec::new()),
        ])
        .to_string();
        assert!(message.starts_with("\u{2717} Refusing to roll back"));
        assert!(message.contains("\n    \u{2022} control: 2, 1\n"));
        assert!(message.contains("\n    \u{2022} shard:eu: nothing to roll back\n"));
        assert!(message.ends_with("to roll back one target at a time."));
    }

    #[test]
    fn a_failed_rollback_names_maintenance_only_when_it_is_on() {
        let failed = |maintenance_on| MigrateError::RollbackFailed {
            label: "control".to_owned(),
            source: MigrationError::Migration("boom".to_owned()),
            maintenance_on,
        };
        let off = failed(false).to_string();
        assert!(off.starts_with("\n\u{2717} Rollback failed for control: "));
        assert!(!off.contains("Maintenance"));
        assert!(
            failed(true)
                .to_string()
                .contains("Maintenance mode left ON")
        );
    }

    #[test]
    fn status_errors_name_the_directory() {
        let dir = PathBuf::from("migrations");
        assert_eq!(
            MigrateError::StatusFailed(dir.clone()).to_string(),
            "\n\u{2717} Failed to check migration status for migrations."
        );
        let spawn = MigrateError::StatusSpawn {
            dir,
            source: std::io::Error::other("no diesel"),
        };
        assert_eq!(
            spawn.to_string(),
            "\u{2717} Failed to run diesel migration list for migrations: no diesel"
        );
    }

    #[test]
    fn the_missing_diesel_cli_message_carries_the_install_steps() {
        let message = MigrateError::DieselCliMissing.to_string();
        assert!(message.starts_with("\u{2717} diesel CLI not found on PATH.\n"));
        assert!(message.ends_with(DIESEL_CLI_INSTALL_STEPS));
    }
}
