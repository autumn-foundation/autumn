//! Arguments of `fleet` and `shard`.

use clap::Subcommand;

use crate::fleet;

/// Subcommands of `autumn fleet` (issue #3232).
#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum FleetCommands {
    /// Show every database on disk: name, size and path.
    List {
        /// Resolve the config under a profile overlay (see `db create`).
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
        /// Also read each file: the identity row, the latest applied app
        /// migration and the number of pending app migrations.
        #[arg(long)]
        open: bool,
        /// Write JSON to stdout instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Apply pending migrations from `migrations/` and `migrations-shards/`
    /// to every database.
    ///
    /// Each database also gets the framework tables a fleet database gets at
    /// boot. `migrations-control/` is for the control database only, so it
    /// is not applied. Plugin migrations are not applied: run the app once
    /// with `AUTUMN_MIGRATE=1` for them. A failure on one database does not
    /// stop the others. The command exits non-zero when one or more fail.
    Migrate {
        /// Resolve the config under a profile overlay (see `db create`).
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
        /// The number of databases to migrate at the same time.
        #[arg(long, value_name = "N", default_value_t = 8,
              value_parser = clap::value_parser!(u16).range(1..))]
        concurrency: u16,
        /// Migrate only this database (`tenant:<id>` or `slot:<nnnnn>`).
        #[arg(long, value_name = "KEY")]
        key: Option<String>,
    },
    /// Copy one database to a new file (`VACUUM INTO`). Writes can continue
    /// during the copy.
    Backup {
        /// Resolve the config under a profile overlay (see `db create`).
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
        /// The database: `tenant:<id>` or `slot:<nnnnn>`.
        #[arg(value_name = "KEY")]
        key: String,
        /// The path of the new file. It must not exist.
        #[arg(value_name = "DEST")]
        dest: std::path::PathBuf,
    },
    /// Copy a database file into the fleet as KEY, for example a backup.
    ///
    /// Copies SOURCE with `VACUUM INTO`, checks its integrity and identity row,
    /// applies `migrations/` and the framework tables, then publishes it.
    /// Refused when KEY already has a file, and with
    /// `[database.fleet.ownership]` on. SOURCE does not change.
    Import {
        /// Resolve the config under a profile overlay (see `db create`).
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
        /// The database: `tenant:<id>` or `slot:<nnnnn>`.
        #[arg(value_name = "KEY")]
        key: String,
        /// The file to copy in.
        #[arg(value_name = "SOURCE")]
        source: std::path::PathBuf,
    },
    /// Remove one database file and its sidecars.
    ///
    /// With `[replication]` on, also remove its replica, or keep it for
    /// `database.fleet.replica_retention_after_delete`. Refused when another
    /// process has the file open.
    Delete {
        /// Resolve the config under a profile overlay (see `db create`).
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
        /// The database: `tenant:<id>` or `slot:<nnnnn>`.
        #[arg(value_name = "KEY")]
        key: String,
        /// Confirm the deletion. Required on every profile.
        #[arg(long)]
        force: bool,
    },
    /// Rebuild one database from its `[replication]` replica, or replace it
    /// with a local file.
    ///
    /// From the replica, it verifies the chain before it replaces the file,
    /// as `autumn db replica restore` does. With `--from`, it replaces the
    /// file with a local backup, and replication is not needed. Refused when
    /// another process has the file open.
    Restore {
        /// Resolve the config under a profile overlay (see `db create`).
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
        /// The database: `tenant:<id>` or `slot:<nnnnn>`.
        #[arg(value_name = "KEY")]
        key: String,
        /// Restore to this RFC 3339 instant instead of the latest state.
        #[arg(long, value_name = "RFC3339", conflicts_with = "from")]
        timestamp: Option<String>,
        /// Restore from this local file (a `fleet backup`) instead of the
        /// replica. Replication is not needed. The command applies pending
        /// migrations to the copy.
        #[arg(long, value_name = "FILE")]
        from: Option<std::path::PathBuf>,
        /// With `--from`: accept a backup of another key, and write this key
        /// into its identity row.
        #[arg(long, requires = "from")]
        allow_rekey: bool,
        /// With `--from`: restore a deleted key. This purges the replica of
        /// the deleted database and drops its tombstone.
        #[arg(long, requires = "from")]
        clear_tombstone: bool,
        /// Confirm the replacement. Required on every profile.
        #[arg(long)]
        force: bool,
    },
    /// Run one SQL query over the replicas of every tenant (the lake).
    ///
    /// Restores each live tenant from `[replication]` into a private scratch
    /// directory, copies its tables into one `SQLite` file with an
    /// `_autumn_tenant` column, and runs `SQL_FILE` on it. Writes CSV: NULL is
    /// empty, a blob is hex. Deleted tenants are skipped: their tombstone rows
    /// come from the control database. It never opens the fleet root, so it
    /// runs on a host with no volume.
    Lake {
        /// Resolve the config under a profile overlay (see `db create`).
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
        /// A file with one SELECT, WITH or VALUES statement. `-` reads stdin.
        #[arg(value_name = "SQL_FILE")]
        sql: std::path::PathBuf,
        /// Write the CSV to this file instead of stdout. It must not exist.
        #[arg(long, value_name = "FILE")]
        out: Option<std::path::PathBuf>,
        /// Also keep the lake as a `SQLite` file. It must not exist. It holds
        /// the rows of every tenant.
        #[arg(long, value_name = "FILE")]
        keep: Option<std::path::PathBuf>,
        /// Restore each tenant to its newest state at or before this RFC 3339
        /// instant. Each tenant is consistent on its own; tenants are not
        /// taken at one common instant.
        #[arg(long, value_name = "RFC3339")]
        timestamp: Option<String>,
        /// The number of tenants to restore at the same time. Each one needs
        /// scratch space for a restored file.
        #[arg(long, value_name = "N", default_value_t = 4,
              value_parser = clap::value_parser!(u16).range(1..))]
        concurrency: u16,
        /// Load only this table. Repeat for more.
        #[arg(long = "table", value_name = "TABLE")]
        tables: Vec<String>,
        /// Make the scratch directory under DIR (default: the system
        /// temporary directory). It must exist and not be under the fleet root.
        #[arg(long, value_name = "DIR")]
        scratch: Option<std::path::PathBuf>,
        /// Skip a tenant whose restore fails, and report it. By default it
        /// fails the command.
        #[arg(long)]
        skip_failed: bool,
        /// Read deleted tenants from the tombstone markers in object storage
        /// only, and do not open the control database. A delete whose marker
        /// is not written yet is then not seen.
        #[arg(long)]
        markers_only: bool,
    },
}

impl FleetCommands {
    /// Translate the parsed CLI shape into the `fleet` command.
    pub fn into_command(self) -> fleet::FleetCommand {
        match self {
            Self::List {
                profile,
                open,
                json,
            } => fleet::FleetCommand::List {
                profile,
                open,
                json,
            },
            Self::Migrate {
                profile,
                concurrency,
                key,
            } => fleet::FleetCommand::Migrate {
                profile,
                concurrency: usize::from(concurrency),
                key,
            },
            Self::Backup { profile, key, dest } => {
                fleet::FleetCommand::Backup { profile, key, dest }
            }
            Self::Import {
                profile,
                key,
                source,
            } => fleet::FleetCommand::Import {
                profile,
                key,
                source,
            },
            Self::Delete {
                profile,
                key,
                force,
            } => fleet::FleetCommand::Delete {
                profile,
                key,
                force,
            },
            Self::Restore {
                profile,
                key,
                timestamp,
                from,
                allow_rekey,
                clear_tombstone,
                force,
            } => fleet::FleetCommand::Restore {
                profile,
                key,
                timestamp,
                from,
                allow_rekey,
                clear_tombstone,
                force,
            },
            Self::Lake {
                profile,
                sql,
                out,
                keep,
                timestamp,
                concurrency,
                tables,
                scratch,
                skip_failed,
                markers_only,
            } => fleet::FleetCommand::Lake {
                profile,
                sql,
                out,
                keep,
                timestamp,
                concurrency: usize::from(concurrency),
                tables,
                scratch,
                skip_failed,
                markers_only,
            },
        }
    }
}

/// Subcommands for `autumn shard`.
#[derive(clap::Args)]
pub struct ShardCommands {
    #[command(subcommand)]
    pub command: ShardSubcommand,
}

#[derive(Subcommand)]
pub enum ShardSubcommand {
    /// Move a set of tenants' rows from one configured shard to another.
    ///
    /// Resolves --from / --to by their `[[database.shards]]` names (honoring
    /// --profile and env, like `autumn migrate`), copies the rows, verifies
    /// counts + a content checksum, and deletes the source rows only with
    /// --confirm. It never edits routing — copy & verify, re-route the tenant
    /// (pin it in the directory router), then re-run with --confirm to delete.
    ///
    /// # Example
    ///
    ///   autumn shard move-slot --from shard0 --to shard1 \
    ///     --table bookmarks --tenant acme
    ///   # …pin acme to shard1 (directory router), deploy, then:
    ///   autumn shard move-slot --from shard0 --to shard1 \
    ///     --table bookmarks --tenant acme --confirm
    #[command(verbatim_doc_comment)]
    MoveSlot {
        /// Source shard name (a `[[database.shards]]` entry).
        #[arg(long, value_name = "SHARD")]
        from: String,
        /// Destination shard name.
        #[arg(long, value_name = "SHARD")]
        to: String,
        /// Table holding the tenant data to move.
        #[arg(long, value_name = "TABLE")]
        table: String,
        /// Column holding the tenant/routing key. Default: `tenant_id`.
        #[arg(long, value_name = "COLUMN", default_value = "tenant_id")]
        key_column: String,
        /// Primary-key column whose `BIGSERIAL`/identity sequence is advanced on
        /// the destination after the copy (PK values are copied as-is).
        /// Default: `id`.
        #[arg(long, value_name = "COLUMN", default_value = "id")]
        id_column: String,
        /// Tenant key to move (repeat for several).
        #[arg(long = "tenant", value_name = "KEY", required = true)]
        tenants: Vec<String>,
        /// Delete the source rows after a successful, verified copy.
        #[arg(long)]
        confirm: bool,
        /// Resolve shard URLs through a profile overlay (like `autumn migrate`).
        /// When omitted, the profile is selected from `AUTUMN_ENV` (preferred)
        /// or the legacy `AUTUMN_PROFILE`, matching the app's runtime precedence.
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
    },
}
