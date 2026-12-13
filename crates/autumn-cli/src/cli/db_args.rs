//! Arguments of `db`.

use clap::Subcommand;

use crate::db;

use super::run_helpers::RETENTION_DATASET_KEYS;

/// Subcommands for `autumn db`.
#[derive(Subcommand)]
pub enum DbCommands {
    /// Create the configured database (idempotent: a no-op notice if it exists).
    Create {
        /// Resolve the connection through a profile overlay. When omitted, the
        /// profile is selected from `AUTUMN_ENV` (preferred) or the legacy
        /// `AUTUMN_PROFILE`, matching the app's runtime precedence.
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
    },
    /// Drop the configured database (idempotent if already absent).
    ///
    /// Refuses to run outside the `dev`/`test` profile unless `--force` is
    /// passed. Credentials are never printed.
    #[command(verbatim_doc_comment)]
    Drop {
        /// Resolve the connection through a profile overlay (see `db create`).
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
        /// Allow the drop against a non-dev/test (e.g. production) profile.
        #[arg(long)]
        force: bool,
    },
    /// Drop → create → migrate → seed, in that order, as a single command.
    ///
    /// Stops and exits non-zero if any step fails, naming the failed step. The
    /// seed step is skipped (with a notice) when `src/bin/seed.rs` is absent.
    /// Refuses to run outside the `dev`/`test` profile unless `--force` is set.
    #[command(verbatim_doc_comment)]
    Reset {
        /// Resolve the connection through a profile overlay (see `db create`).
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
        /// Allow the reset against a non-dev/test (e.g. production) profile.
        #[arg(long)]
        force: bool,
    },
    /// Scaffold Autumn models from an existing database (read-only introspection).
    ///
    /// Connects to the resolved primary database (the same way `autumn migrate`
    /// does) and emits, for each selected table, a `#[model]` struct in
    /// `src/models/`, a `diesel::table!` entry in `src/schema.rs`, and the
    /// `pub mod` aggregator line — using the same file-emission machinery as
    /// `autumn generate`. No migration is written and no data is touched.
    ///
    /// # Examples
    ///
    ///   # Pull every table:
    ///   autumn db pull
    ///
    ///   # Pull specific tables, also emitting repositories:
    ///   autumn db pull posts comments --with-repository
    #[command(verbatim_doc_comment)]
    Pull {
        /// Tables to pull. When omitted, every non-system table is pulled.
        #[arg(value_name = "TABLE")]
        tables: Vec<String>,
        /// Resolve the connection through a profile overlay (see `db create`).
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
        /// Also emit a `#[repository(Model)]` trait per table.
        #[arg(long)]
        with_repository: bool,
        /// Print the planned actions without writing any files.
        #[arg(long)]
        dry_run: bool,
        /// Overwrite existing model/repository files instead of erroring.
        #[arg(long)]
        force: bool,
    },
    /// Back up the configured database(s) to a timestamped, compressed artifact.
    ///
    /// Captures the control database plus every configured shard (or a single
    /// `--shard`), resolving the connection exactly like `autumn migrate`. The
    /// default `custom` format is compressed and integrity-checked with
    /// `pg_restore --list` before success is reported; a partial/empty artifact
    /// is removed and the command exits non-zero. For managed-Postgres apps the
    /// bundled `pg_dump`/`pg_restore` are used — no externally installed tools.
    ///
    /// Artifacts are written to `<dir>/<profile>/<timestamp>/` (default
    /// `./backups`), each run self-described by a `manifest.json`.
    ///
    /// # Scheduling recipe
    ///
    /// cron (daily 02:00, keep 7):
    ///
    ///   0 2 * * *  cd /srv/myapp && AUTUMN_ENV=prod autumn db backup --keep 7
    ///
    /// systemd timer:
    ///
    ///   # myapp-backup.service
    ///   `[Service]`
    ///   Type=oneshot
    ///   Environment=AUTUMN_ENV=prod
    ///   WorkingDirectory=/srv/myapp
    ///   ExecStart=/usr/local/bin/autumn db backup --keep 7
    ///
    ///   # myapp-backup.timer
    ///   `[Timer]`
    ///   OnCalendar=*-*-* 02:00:00
    ///   Persistent=true
    ///   `[Install]`
    ///   WantedBy=timers.target
    // The scheduling recipe above is shell/unit-file text shown verbatim in
    // `--help`; backticking every `KEY=value` token would leak into that output.
    #[allow(clippy::doc_markdown)]
    #[command(verbatim_doc_comment)]
    Backup {
        /// Resolve the connection through a profile overlay (see `db create`).
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
        /// Directory to write backup run directories under (default: `./backups`).
        #[arg(long, value_name = "DIR")]
        dir: Option<std::path::PathBuf>,
        /// Artifact format: `custom` (compressed, default) or `plain` (SQL text).
        #[arg(long, value_name = "FORMAT", default_value = "custom")]
        format: String,
        /// Retention: keep only the newest N run directories, pruning older ones
        /// after a successful backup so a schedule can't fill the disk.
        #[arg(long, value_name = "N")]
        keep: Option<usize>,
        /// Back up only this shard (by configured name), mirroring `migrate --shard`.
        #[arg(long, value_name = "NAME", conflicts_with = "control_only")]
        shard: Option<String>,
        /// Back up only the control database (skip shards).
        #[arg(long)]
        control_only: bool,
        /// After local verification + prune, upload the run to the configured
        /// offsite destination ([backup.offsite]) and verify each remote object
        /// (issue #1619). Also enabled by backup.offsite.auto_upload = true.
        #[arg(long)]
        upload: bool,
    },
    /// Restore the configured database(s) from a backup artifact.
    ///
    /// ARTIFACT is a backup run directory (with `manifest.json`) or a single
    /// `.dump`/`.sql` file. Every artifact's integrity is verified before any
    /// database is touched, and the restore is gated by the same production
    /// guard as `autumn db drop` (refuses non-dev/test profiles without `--force`).
    #[command(verbatim_doc_comment)]
    Restore {
        /// Path to the backup run directory or artifact file to restore — or an
        /// offsite reference `offsite:<profile>/<timestamp|latest>` (see
        /// `--offsite`).
        #[arg(value_name = "ARTIFACT")]
        artifact: std::path::PathBuf,
        /// Resolve the connection through a profile overlay (see `db create`).
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
        /// Allow the restore against a non-dev/test (e.g. production) profile.
        #[arg(long)]
        force: bool,
        /// Restore only this shard from the artifact.
        #[arg(long, value_name = "NAME")]
        shard: Option<String>,
        /// Restore from the offsite destination: interpret ARTIFACT as
        /// `<profile>/<timestamp|latest>` and download the run before restoring
        /// (issue #1619). An `offsite:` prefix on ARTIFACT implies this.
        #[arg(long)]
        offsite: bool,
    },
    /// Anonymize a database (or a backup artifact) for non-production use.
    ///
    /// Rewrites every PII-classified column with deterministic, constraint-valid
    /// fake values so a production copy is safe on a laptop or a shared staging
    /// box. Classification is fail-closed: `#[encrypted]` model columns and
    /// tables registered with the GDPR anonymize strategy are classified
    /// automatically, everything else must be declared in `scrub.toml`, and a
    /// column that is neither PII nor explicitly `safe` aborts the scrub — so a
    /// newly added column can never silently pass through with real data.
    ///
    /// Refuses to run outside the `dev`/`test` profile without `--force`, the
    /// same guard as `autumn db drop`.
    ///
    /// Works on Postgres and `SQLite` targets. `--sample` is Postgres-only.
    ///
    /// # Examples
    ///
    ///   # Refresh staging from a production backup:
    ///   `AUTUMN_ENV=staging` autumn db scrub --artifact backups/prod/latest-run --force
    ///
    ///   # Prove the classification is complete (CI):
    ///   autumn db scrub --check
    #[command(verbatim_doc_comment)]
    Scrub {
        /// Resolve the connection through a profile overlay (see `db create`).
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
        /// Restore this backup run directory (or artifact file) into the
        /// resolved database(s) before scrubbing.
        #[arg(long, value_name = "ARTIFACT")]
        artifact: Option<std::path::PathBuf>,
        /// After a successful scrub, write a fresh (scrubbed) backup run here.
        #[arg(long, value_name = "DIR")]
        output: Option<std::path::PathBuf>,
        /// Path to the PII declaration file (default: `./scrub.toml`).
        #[arg(long, value_name = "PATH")]
        config: Option<std::path::PathBuf>,
        /// Classify only: report the plan (or the unclassified columns) and
        /// write nothing. Exits non-zero when any column is unclassified.
        #[arg(long, conflicts_with_all = ["artifact", "output", "dry_run"])]
        check: bool,
        /// Print the exact SQL the scrub would run and write nothing.
        #[arg(long, conflicts_with_all = ["artifact", "output"])]
        dry_run: bool,
        /// Allow the scrub against a non-dev/test (e.g. production) profile.
        #[arg(long)]
        force: bool,
        /// Allow writing over the database an artifact's own (non-dev/test)
        /// profile config file declares. Separate from `--force`, which the
        /// staging drill always passes.
        #[arg(long)]
        allow_source_overwrite: bool,
        /// Emit a referentially-intact SUBSET instead of the whole copy.
        ///
        /// Roots the subset on this many rows of TABLE — `--sample users=1%` or
        /// `--sample users=500` — and repeats for more than one root. Every row
        /// the selected roots relate to is carried along, so every foreign key
        /// still resolves, and the subset is scrubbed in the same pass.
        /// Per-table `always_include` / `never_include` rules live in
        /// `[sample]` in `scrub.toml`.
        ///
        /// The amount applies PER TARGET: with shards configured,
        /// `--sample users=500` selects up to 500 rows from each database.
        /// After a successful run every subsetted table is rewritten with
        /// `VACUUM (FULL, ANALYZE)`, which takes an exclusive lock and needs
        /// room for a second copy of the table while it runs.
        #[arg(long, value_name = "TABLE=COUNT|PERCENT%")]
        sample: Vec<String>,
        /// The seed `--sample` derives its row selection from. The same seed
        /// against the same source data reproduces the identical subset, so a
        /// teammate can rebuild the exact rows that exhibit a bug.
        #[arg(long, value_name = "N", default_value_t = 0, requires = "sample")]
        seed: u64,
    },
    /// Report, dry-run, or enforce the retention policy for framework-owned data.
    ///
    /// Autumn creates and fills persistent stores your app never asked for —
    /// the job queue and its tracking records, idempotency replay records,
    /// sticky experiment assignments, webhook replay markers, sessions, audit
    /// archives. This reports every one of them: the retention window in
    /// effect, which setting produced it, how it is enforced, and how many
    /// rows are eligible for purge right now. Sweeps run on Postgres and `SQLite`.
    ///
    /// Windows are declared in the `[retention]` section of `autumn.toml` and
    /// are enforced automatically on a recurring in-process sweep — this
    /// command is for inspecting the policy and for running it on demand, not
    /// a cron replacement.
    ///
    /// Runs your application binary (compiling it first if needed) so the
    /// report reflects the app's own resolved config, GDPR legal holds, and
    /// audit sinks.
    ///
    /// # Examples
    ///
    ///   # What is kept, and how much is eligible right now:
    ///   autumn db retention
    ///
    ///   # What a sweep would delete, without deleting it:
    ///   autumn db retention --dry-run
    ///
    ///   # Enforce the policy now, for one dataset:
    ///   autumn db retention --purge --dataset `job_history`
    #[command(verbatim_doc_comment)]
    Retention {
        /// Package to run (for workspaces).
        #[arg(short, long)]
        package: Option<String>,
        /// Binary target to run (for packages with multiple bin targets).
        #[arg(long, value_name = "BIN")]
        bin: Option<String>,
        /// Profile forwarded to the app binary via `AUTUMN_ENV`.
        #[arg(long, default_value = "dev")]
        profile: String,
        /// Restrict to one dataset. Rejected up front if it is not one of the
        /// framework-owned dataset keys, so a typo cannot silently sweep
        /// nothing.
        #[arg(long, value_name = "DATASET", value_parser = RETENTION_DATASET_KEYS)]
        dataset: Option<String>,
        /// Report what a sweep would remove, without removing anything.
        #[arg(long, conflicts_with = "purge")]
        dry_run: bool,
        /// Enforce the configured policy immediately.
        ///
        /// Deletes data. Against a non-dev/test profile this additionally
        /// requires `--force`, the same guard `autumn db drop` and
        /// `autumn db scrub` apply.
        #[arg(long)]
        purge: bool,
        /// Allow `--purge` against a non-dev/test (e.g. production) profile.
        #[arg(long)]
        force: bool,
        /// Print the raw JSON report instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Inspect the offsite backup destination ([backup.offsite], issue #1619).
    #[command(subcommand)]
    Offsite(OffsiteCommands),
    /// Restore, inspect or verify a continuously replicated `SQLite` database.
    ///
    /// `[replication]` ships this app's `SQLite` write-ahead log to an offsite
    /// destination as it is written (issue #1628). These commands are the other
    /// half: rebuilding the database on a fresh machine that has nothing but
    /// this binary, autumn.toml and the destination credentials.
    ///
    /// # Examples
    ///
    ///   # Fresh box, latest replicated state:
    ///   autumn db replica restore --profile prod
    ///
    ///   # Point-in-time, over the existing database:
    ///   autumn db replica restore --timestamp 2026-09-02T14:29:00Z --force --overwrite
    ///
    ///   # How fresh is the replica right now?
    ///   autumn db replica status
    #[command(subcommand, verbatim_doc_comment)]
    Replica(ReplicaCommands),
    /// Print or apply the database grants of each boundary role.
    ///
    /// Reads `boundaries.toml` and the live catalog. A boundary with a
    /// `role` gets its own tables and its `may_read` / `may_write`
    /// exceptions. Every other privilege of that role on a table, sequence
    /// or schema is revoked. All statements run in one transaction.
    ///
    /// Examples:
    ///   autumn db grants              # print the SQL
    ///   autumn db grants --apply      # run it, after `autumn migrate`
    ///   autumn db grants --json       # the plan, per role
    #[command(verbatim_doc_comment)]
    Grants {
        /// Resolve the connection through a profile overlay (see `db create`).
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
        /// The boundary config.
        #[arg(long, value_name = "PATH", default_value = "boundaries.toml")]
        config: std::path::PathBuf,
        /// Run the statements against the database.
        #[arg(long)]
        apply: bool,
        /// Print the plan as JSON instead of SQL.
        #[arg(long)]
        json: bool,
    },
}

/// Subcommands for `autumn db offsite` (issue #1619).
#[derive(Subcommand)]
pub enum OffsiteCommands {
    /// List offsite backups for the active profile (timestamp, size, files).
    List {
        /// Resolve the destination under a profile overlay (see `db create`).
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
    },
}

/// Subcommands of `autumn db replica` (issue #1628).
#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum ReplicaCommands {
    /// Rebuild the database from the replica, optionally at a point in time.
    ///
    /// Verifies the whole chain before anything is written: a hole in the
    /// segment sequence, a payload whose digest does not match, or a rebuilt
    /// database that fails `PRAGMA integrity_check` is refused rather than
    /// restored. Gated by the same production guard as `autumn db restore`, and
    /// overwriting an existing database always needs `--force`.
    #[command(verbatim_doc_comment)]
    Restore {
        /// Resolve the destination under a profile overlay (see `db create`).
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
        /// Restore to this RFC 3339 instant instead of the latest state.
        #[arg(long, value_name = "RFC3339")]
        timestamp: Option<String>,
        /// Write the database here instead of the configured database.url.
        ///
        /// A restore to an explicit path writes nothing the app uses, so it is
        /// not subject to the production guard (the overwrite guard still applies).
        #[arg(long, value_name = "PATH")]
        output: Option<std::path::PathBuf>,
        /// Allow the restore against a non-dev/test (e.g. production) profile.
        #[arg(long)]
        force: bool,
        /// Allow replacing a database file that already exists.
        ///
        /// Separate from `--force`, which is about the profile: a drill that
        /// always passes `--force` must not silently also destroy a database.
        #[arg(long)]
        overwrite: bool,
    },
    /// Report the replica's current generation, segment count and lag.
    Status {
        /// Resolve the destination under a profile overlay (see `db create`).
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
        /// Print the report as JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Prove the replica restorable by restoring it into a scratch directory.
    Verify {
        /// Resolve the destination under a profile overlay (see `db create`).
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
    },
}

impl ReplicaCommands {
    /// Translate the parsed CLI shape into the `db::replica` command.
    pub fn into_command(self) -> db::replica::ReplicaCommand {
        match self {
            Self::Restore {
                profile,
                timestamp,
                output,
                force,
                overwrite,
            } => db::replica::ReplicaCommand::Restore {
                profile,
                timestamp,
                output,
                force,
                overwrite,
            },
            Self::Status { profile, json } => db::replica::ReplicaCommand::Status { profile, json },
            Self::Verify { profile } => db::replica::ReplicaCommand::Verify { profile },
        }
    }
}

impl DbCommands {
    /// Translate a lifecycle subcommand (`create`/`drop`/`reset`) into the `db`
    /// module's command and the optional profile override the connection should
    /// be resolved under. `pull`/`backup`/`restore`/`scrub` are dispatched
    /// separately (they do not map onto [`db::DbCommand`]).
    pub fn into_command(self) -> (db::DbCommand, Option<String>) {
        match self {
            Self::Create { profile } => (db::DbCommand::Create, profile),
            Self::Drop { profile, force } => (db::DbCommand::Drop { force }, profile),
            Self::Reset { profile, force } => (db::DbCommand::Reset { force }, profile),
            Self::Pull { .. }
            | Self::Backup { .. }
            | Self::Restore { .. }
            | Self::Scrub { .. }
            | Self::Retention { .. }
            | Self::Offsite(_)
            | Self::Replica(_)
            | Self::Grants { .. } => {
                unreachable!(
                    "db pull/backup/restore/scrub/retention/offsite/replica/grants are \
                     dispatched before into_command"
                )
            }
        }
    }
}
