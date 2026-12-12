//! Arguments of `migrate`.

use clap::Subcommand;

use crate::migrate;

/// Subcommands for `autumn migrate`.
#[derive(Subcommand)]
pub enum MigrateCommands {
    /// Show migration status (applied and pending)
    Status,
    /// Run a production-safety preflight check on all migration SQL files.
    ///
    /// Classifies every `up.sql` and `down.sql` in the migrations directory
    /// into one of: safe, potentially-blocking, destructive, irreversible,
    /// data-backfill, or manual-review-required.
    ///
    /// Exits with code 0 when all migrations are safe for a rolling deploy.
    /// Exits with code 1 and prints a detailed report when any unsafe or
    /// unclassified operations are detected.
    ///
    /// Does not require a database connection — safe to run in CI before deploy.
    ///
    /// # Example
    ///
    ///   autumn migrate check
    #[command(verbatim_doc_comment)]
    Check,
    /// Revert the most recently applied user migration(s).
    ///
    /// Executes each migration's `down.sql` in reverse chronological order and
    /// removes its record from `__diesel_schema_migrations`.
    ///
    /// Framework-owned migrations (the ones Autumn ships internally) are
    /// **never** rolled back by this command — they are forward-only by design.
    ///
    /// # Examples
    ///
    ///   # Revert the most recently applied migration (default --steps 1):
    ///   autumn migrate down
    ///
    ///   # Revert the last 3 applied user migrations:
    ///   autumn migrate down --steps 3
    ///
    ///   # Revert until VERSION is the latest applied:
    ///   autumn migrate down --to 20260101000000
    ///
    ///   # Required when the active profile is prod/production:
    ///   autumn migrate down --yes-i-mean-prod
    #[command(verbatim_doc_comment)]
    Down {
        /// Number of user migrations to revert in newest-first order (default: 1).
        ///
        /// Mutually exclusive with --to.
        #[arg(long, value_name = "N", conflicts_with = "to")]
        steps: Option<usize>,
        /// Revert user migrations until VERSION is the latest applied.
        ///
        /// VERSION must be a currently applied *user* migration (fails cleanly
        /// otherwise). Framework migrations are forward-only and cannot be used
        /// as a boundary. Mutually exclusive with --steps.
        #[arg(long, value_name = "VERSION", conflicts_with = "steps")]
        to: Option<String>,
        /// Required when the active profile is prod or production.
        ///
        /// Without this flag the command exits non-zero with a clear message
        /// before touching the database.
        #[arg(long)]
        yes_i_mean_prod: bool,
    },
    /// Record content hashes for applied migrations (issue #1203).
    ///
    /// Content hashes (SHA-256 of each migration's `up.sql`) live in the
    /// `autumn_migration_checksums` table and are validated before every
    /// `autumn migrate` run so a migration that was edited after being
    /// applied fails loudly instead of silently forking the schema.
    ///
    /// # Examples
    ///
    ///   # Backfill hashes for legacy migrations applied before the checksum
    ///   # table existed. Idempotent — safe to re-run.
    ///   autumn migrate baseline
    ///
    ///   # Escape hatch: overwrite one version's stored hash with the current
    ///   # on-disk hash. Use ONLY when you deliberately edited an applied
    ///   # migration and accept that other environments running the previous
    ///   # content will now report a mismatch.
    ///   autumn migrate baseline --force 20260101000000
    #[command(verbatim_doc_comment)]
    Baseline {
        /// Re-baseline the checksum for a single applied version, overwriting
        /// whatever hash is currently recorded. The escape hatch for a
        /// deliberate edit. Without this flag, `baseline` only records
        /// hashes for applied migrations that don't already have one.
        #[arg(long = "force", value_name = "VERSION")]
        force: Option<String>,
    },
    /// Create `migrations/<version>_<name>/{up,down}.sql` with a version
    /// that will not collide with any migration this checkout can see.
    ///
    /// Diesel records applied migrations BY VERSION (the leading
    /// `YYYYMMDDHHMMSS` directory prefix). When two directories share one
    /// version, a fresh database runs exactly one of them and records the
    /// version as done — the other is skipped forever, with no error
    /// anywhere. This picks a version free across the working tree, every
    /// local and remote-tracking git branch, and this CLI's own compiled-in
    /// framework migrations — never before the latest version already
    /// claimed anywhere it can see.
    ///
    /// Does not touch the database. Prints the created directory's path.
    ///
    /// # Example
    ///
    ///   autumn migrate new add_widget_archived_at
    #[command(verbatim_doc_comment)]
    #[allow(clippy::doc_markdown)]
    New {
        /// `snake_case` name for the migration (no leading digit — the CLI
        /// treats everything up to the first `_` as part of the version).
        name: String,
    },
    /// Fail when a migration version this checkout introduces is already
    /// claimed by a different directory elsewhere.
    ///
    /// The CI-time backstop for `autumn migrate new`: checks the working
    /// tree's migration versions against the repository's default branch,
    /// every other pushed branch, and this CLI's own compiled-in framework
    /// migrations. Reports a collision only when this checkout's working
    /// tree is one of the colliding directories — a collision between two
    /// other branches is real but is that branch's own gate to fail on.
    ///
    /// Requires the full branch history (`git fetch --all` or
    /// `actions/checkout` with `fetch-depth: 0`); degrades to a working-tree-
    /// only check with a loud warning otherwise. Does not require a database
    /// connection.
    ///
    /// # Example
    ///
    ///   autumn migrate check-collisions
    #[command(verbatim_doc_comment, name = "check-collisions")]
    CheckCollisions,
}

impl MigrateCommands {
    /// Translate a database-targeting subcommand into the `migrate` module's
    /// action. `new` and `check-collisions` have no database target and are
    /// dispatched before this is called.
    pub fn into_action(self) -> migrate::MigrateAction {
        match self {
            Self::Status => migrate::MigrateAction::Status,
            Self::Check => migrate::MigrateAction::Check,
            Self::Down {
                steps,
                to,
                yes_i_mean_prod,
            } => migrate::MigrateAction::Down(migrate::DownArgs {
                steps,
                to,
                yes_i_mean_prod,
            }),
            Self::Baseline { force } => migrate::MigrateAction::Baseline(migrate::BaselineArgs {
                force_version: force,
            }),
            Self::New { .. } | Self::CheckCollisions => {
                unreachable!("migrate new/check-collisions are dispatched before into_action")
            }
        }
    }
}
