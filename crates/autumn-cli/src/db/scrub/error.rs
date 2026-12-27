//! Errors `autumn db scrub` reports.

use super::{SCRUB_CONFIG_FILE, sample};

// ─── Errors ─────────────────────────────────────────────────────────────────

/// Failure modes for `autumn db scrub`. `Display` is credential-safe: no variant
/// ever embeds a resolved URL (only a parsed host/port/db), matching the rest of
/// the `db` command family.
#[derive(Debug)]
pub enum ScrubError {
    /// A config source exists but cannot be used.
    ConfigFile(crate::migrate::ConfigError),
    /// One or more columns are neither PII-classified nor explicitly declared
    /// safe. The scrub refuses rather than let real data through (AC #3).
    Unclassified {
        /// `table.column`, sorted.
        columns: Vec<String>,
    },
    /// The declaration names a table or column the database does not have —
    /// the config has rotted away from the schema.
    StaleConfig {
        /// `table` or `table.column`, sorted.
        entries: Vec<String>,
    },
    /// A column is declared both `safe` and PII in the same table.
    Contradiction {
        /// `table.column`, sorted.
        columns: Vec<String>,
    },
    /// A `safe` declaration tried to un-classify an `#[encrypted]` column.
    SafeOverridesEncrypted {
        /// `table.column`, sorted.
        columns: Vec<String>,
    },
    /// PII was declared on a primary-, foreign- or partition-key column. A scrub
    /// may not rewrite these.
    PiiOnKeyColumn {
        /// `table.column`, sorted.
        columns: Vec<String>,
    },
    /// No replacement can be derived from the column's type alone.
    NoAutoStrategy {
        /// The column name.
        column: String,
        /// The unsupported type, rendered for humans.
        detail: String,
    },
    /// The `null` strategy was declared on a `NOT NULL` column.
    NullOnNotNull {
        /// `table.column`.
        column: String,
    },
    /// A strategy that yields the same value for every row was declared on a
    /// `UNIQUE` column.
    NonUniqueStrategy {
        /// `table.column`.
        column: String,
        /// The offending strategy name.
        strategy: &'static str,
    },
    /// A strategy cannot produce a value of the column's type.
    StrategyTypeMismatch {
        /// The column name.
        column: String,
        /// The offending strategy name.
        strategy: &'static str,
        /// The column type, rendered for humans.
        detail: String,
    },
    /// A length-bounded column is too narrow to hold a per-row-unique fake.
    ColumnTooNarrow {
        /// The column name.
        column: String,
        /// The column's character limit.
        limit: usize,
        /// Characters the strategy's fixed affixes already consume.
        overhead: usize,
        /// Token characters the column must still have room for.
        floor: usize,
    },
    /// The replacement envelope of an `#[encrypted]` column is longer than its
    /// bounded column.
    EncryptedEnvelopeTooLong {
        /// `table.column`.
        column: String,
        /// The column's character limit.
        limit: usize,
        /// Characters the envelope takes.
        needed: usize,
    },
    /// A declaration tried to write plaintext into an `#[encrypted]` column.
    PlaintextIntoEncrypted {
        /// Each entry is `table.column` plus the strategy that was declared.
        columns: Vec<String>,
    },
    /// A PII column is covered by a `CHECK` constraint, which no fabricated
    /// value can be proven to satisfy.
    CheckConstrainedColumn {
        /// `table.column`.
        column: String,
    },
    /// A PII column is an operand of a constraint no per-row token can be
    /// shown to keep satisfied: a unique index expression or predicate, or an
    /// exclusion constraint.
    IndexOperandColumn {
        /// `table.column`.
        column: String,
        /// What the column is an operand of.
        kind: &'static str,
    },
    /// The schema changed between classification and the apply transaction, so
    /// the plan no longer covers every column.
    SchemaChanged {
        /// What changed, sorted.
        entries: Vec<String>,
    },
    /// The target holds `#[encrypted]` columns but no encryption key could be
    /// resolved, so a valid replacement envelope cannot be produced.
    EncryptionKeyUnavailable {
        /// The profile whose credentials were read.
        profile: String,
        /// A credential-safe reason.
        detail: String,
    },
    /// Neither the model source nor the declaration says which columns are
    /// `#[encrypted]`, so the scrub cannot tell them apart from plain text.
    EncryptedMetadataUnavailable,
    /// `public` holds base tables the connecting role cannot see, so they never
    /// reached the classifier.
    InaccessibleTables {
        /// The table names, sorted.
        tables: Vec<String>,
    },
    /// The target has base tables outside `public`, which the classification
    /// universe does not cover.
    UnsupportedSchemas {
        /// The schema names, sorted.
        schemas: Vec<String>,
    },
    /// The target uses legacy `INHERITS` table inheritance, which the sample
    /// cannot model: a statement naming the parent silently reaches the child.
    LegacyInheritance {
        /// `child (inherits parent)` descriptions, sorted.
        tables: Vec<String>,
    },
    /// The connection is in a `session_replication_role` other than `origin`,
    /// where `ENABLE REPLICA` triggers and rules fire and ordinary ones do not
    /// — inverting the enablement rule every hazard check here is built on.
    ReplicaSessionRole {
        /// The role the connection reports.
        role: String,
    },
    /// `--dry-run` cannot print a connection boundary for a target, because its
    /// connection string is in keyword form and no password can be removed from
    /// that with certainty. Without the boundary the printed script would run
    /// this target's destructive plan against whatever database the pasting
    /// session happens to be connected to.
    UnprintableTarget {
        /// The target labels, sorted.
        targets: Vec<String>,
    },
    /// `--dry-run` cannot print a runnable script because the plan rewrites an
    /// `#[encrypted]` column, and that rewrite has no SQL form: the replacement
    /// is an AEAD envelope sealed per row under the target's key, which cannot
    /// be printed without printing the key.
    ///
    /// The script is withheld whole rather than printed with the one statement
    /// missing. A printed stream is pasted into an interactive psql, and there
    /// is no marker that stops one: measured on psql 16.13, a `RAISE EXCEPTION`
    /// aborts its own transaction only — the `COMMIT` below it clears the
    /// aborted state, and every later statement, including the next target's
    /// `\connect` and its deletes, runs for real.
    UnprintableEncryptedRewrite {
        /// The columns that cannot be printed, as `target: table.column`, sorted.
        columns: Vec<String>,
    },
    /// `--dry-run` cannot print a runnable script for a profile the command
    /// refuses to scrub without `--force`.
    ///
    /// The script is executable and its `\connect` names the protected target,
    /// so printing it hands over exactly the run the profile guard exists to
    /// stop — and the password is removed on purpose, which `.pgpass` supplies.
    UnprintableProductionTarget {
        /// The refused profile.
        profile: String,
    },
    /// The materialized-view dependency walk did not reach every view, so the
    /// run cannot refresh them all — and an unrefreshed view keeps the rows it
    /// selected before the scrub.
    UnrefreshableViews {
        /// The views the walk never reached, sorted.
        views: Vec<String>,
    },
    /// `--dry-run` cannot print a guard that distinguishes this target from a
    /// physical clone of it: the connection is over a Unix socket (so the
    /// address and port are NULL) and the role cannot read `data_directory`,
    /// which is the only value a clone does not share.
    UnprintableAmbiguousTarget {
        /// The target labels, sorted.
        targets: Vec<String>,
    },
    /// A materialized view's definition calls a function whose body `PostgreSQL`
    /// does not track, so the run cannot know which views it reads and cannot
    /// order the refresh around it.
    UntraceableViewFunction {
        /// `view via function`, sorted.
        views: Vec<String>,
    },
    /// `--dry-run` cannot prove the reconnect for a target whose connection
    /// string leaves the port to libpq: psql resolves it from `PGPORT` (or the
    /// 5432 default) at PASTE time, which need not be what it resolved when the
    /// run planned.
    UnprintablePortlessTarget {
        /// The target labels, sorted.
        targets: Vec<String>,
    },
    /// `--dry-run` cannot print a runnable script for a target whose connection
    /// string states `hostaddr`. It selects the endpoint independently of
    /// `host`, and psql exposes no variable reporting it, so the reconnect proof
    /// cannot tell two such targets apart.
    UnprintableHostaddrTarget {
        /// The target labels, sorted.
        targets: Vec<String>,
    },
    /// A materialized view this run refreshes reads relations named in a STRING
    /// the server executes at runtime, so the catalog records no dependency on
    /// them and the refresh order cannot be derived.
    ViewReadsRelationsByName {
        /// `view via function`, sorted.
        views: Vec<String>,
    },
    /// `--dry-run` cannot print a runnable script for a target whose connection
    /// string names more than one endpoint. Which member libpq picks is decided
    /// per connection, so the counts baked into the script and the session that
    /// pastes it need not be the same database.
    UnprintableMultiHostTarget {
        /// The target labels, sorted.
        targets: Vec<String>,
    },
    /// A table this run promises to empty carries a user-defined trigger or
    /// rewrite rule that fires on `DELETE`. That emptying pass is the run's LAST
    /// write, so anything it writes lands after every rewrite and is never
    /// verified.
    EmptyingTriggerLeak {
        /// The table names, sorted.
        tables: Vec<String>,
    },
    /// The target has row-level security on a table this run reads or writes —
    /// a rewrite, an emptying `DELETE`, the sample's own reads, or an endpoint
    /// of the foreign key re-count.
    RowLevelSecurity {
        /// The table names, sorted.
        tables: Vec<String>,
    },
    /// `[tables.<t>]` declares a framework-owned table, which the column
    /// classification never sees.
    FrameworkTableDeclared {
        /// The table names, sorted.
        tables: Vec<String>,
    },
    /// `[framework] purge` names a table whose contents the database needs.
    PurgeSchemaBookkeeping {
        /// The table names, sorted.
        tables: Vec<String>,
    },
    /// The declaration file could not be read or parsed.
    Config {
        /// The path that failed.
        path: String,
        /// A human-readable reason.
        detail: String,
    },
    /// An app source file could not be read or parsed while scanning for
    /// `#[encrypted]` columns / GDPR registrations.
    SourceScan {
        /// A human-readable reason (carries the offending path).
        detail: String,
    },
    /// A `ModelRegistration::anonymize(...)` call was found whose table name is
    /// not a string literal, so the scanner cannot classify it. Refused rather
    /// than ignored — an unreadable registration must not look like an absent
    /// one.
    UnresolvableAnonymize {
        /// The call as written, for the developer to find it.
        detail: String,
    },
    /// The database could not be introspected or connected to. Carries only the
    /// parsed host/port/db, never the credentials.
    Introspect {
        /// The target label (`control` / `shard:<name>`).
        label: String,
        /// A credential-safe reason.
        detail: String,
    },
    /// A scrub statement failed. The message comes from the server.
    Sql(String),
    /// The configured targets mix `SQLite` and Postgres databases. One run
    /// cannot apply both safely, so nothing is written.
    MixedBackends,
    /// A flag or schema feature has no `SQLite` form. Refused, never ignored.
    UnsupportedOnSqlite {
        /// What is unsupported.
        what: &'static str,
        /// The tables or columns involved, or a short reason.
        detail: String,
    },
    /// The scrub was refused because the active profile is production and
    /// `--force` was not supplied.
    ProductionRefused {
        /// The effective profile name.
        profile: String,
    },
    /// The write target is the database a profile's **config file** declares —
    /// the artifact's own source — so the scrub would overwrite it.
    OverwritesConfiguredTarget {
        /// The profile whose config names this database.
        profile: String,
        /// The database name (never a URL).
        database: String,
    },
    /// `[framework] purge` names a table that is not framework-owned. Emptying a
    /// user table is never something a scrub does implicitly.
    PurgeNotFrameworkTable {
        /// The offending table names, sorted.
        tables: Vec<String>,
    },
    /// `[framework] purge` names one of the two ledger tables without the other.
    /// A mark outlives the revisions it names by design, so emptying either
    /// alone leaves `ledger_verify` accusing every ledgered record (issue #2323).
    PurgeLedgerTablesUnpaired {
        /// The ledger table that was named.
        listed: String,
        /// The ledger table that must be named alongside it.
        missing: String,
    },
    /// A backup/restore step (artifact restore, `--output` re-dump) failed.
    Backup(Box<crate::db::backup::BackupError>),
    /// The `--sample` subset could not be resolved or verified (issue #1636).
    Sample(Box<sample::SampleError>),
}

impl std::fmt::Display for ScrubError {
    // One actionable message per variant; splitting the match would scatter the error copy.
    #[allow(clippy::too_many_lines)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConfigFile(error) => write!(f, "{error}"),
            Self::Unclassified { columns } => write!(
                f,
                "{} column(s) are neither PII-classified nor declared safe, so the scrub \
                 cannot prove they carry no real data:\n{}\n  \
                 Declare each one in {SCRUB_CONFIG_FILE} — under [tables.<table>.pii] to \
                 replace it, or in `safe` to keep it verbatim.",
                columns.len(),
                bullet_list(columns),
            ),
            Self::StaleConfig { entries } => write!(
                f,
                "{SCRUB_CONFIG_FILE} names {} table(s)/column(s) the database does not have:\n{}\n  \
                 The declaration has drifted from the schema — remove or rename the stale \
                 entries (a renamed column must be re-declared under its new name).",
                entries.len(),
                bullet_list(entries),
            ),
            Self::Contradiction { columns } => write!(
                f,
                "{} column(s) are declared both `safe` and PII in {SCRUB_CONFIG_FILE}:\n{}\n  \
                 Pick one.",
                columns.len(),
                bullet_list(columns),
            ),
            Self::SafeOverridesEncrypted { columns } => write!(
                f,
                "{} column(s) carry #[encrypted] in the model but are declared `safe` in \
                 {SCRUB_CONFIG_FILE}:\n{}\n  \
                 An at-rest-encrypted column is PII by construction and cannot be declared \
                 safe. Remove the `safe` entry (or drop #[encrypted] from the model if the \
                 column really is not sensitive).",
                columns.len(),
                bullet_list(columns),
            ),
            Self::PiiOnKeyColumn { columns } => write!(
                f,
                "{} column(s) are primary, foreign or partition keys but declared PII:\n{}\n  \
                 Rewriting a key column would break referential integrity or move rows \
                 between partitions. Declare these columns `safe`; an `#[encrypted]` one \
                 then keeps its ciphertext. For a foreign key, scrub the referenced \
                 table's own PII columns.",
                columns.len(),
                bullet_list(columns),
            ),
            Self::NoAutoStrategy { column, detail } => write!(
                f,
                "No replacement can be derived for {column:?} from its type ({detail}).\n  \
                 Declare an explicit strategy for it under [tables.<table>.pii] in \
                 {SCRUB_CONFIG_FILE} (for example `= \"redact\"`), or declare the column \
                 `safe`."
            ),
            Self::NullOnNotNull { column } => write!(
                f,
                "{column:?} is NOT NULL, so the `null` strategy would violate the column \
                 constraint.\n  Use `redact` (or another value-producing strategy) instead."
            ),
            Self::NonUniqueStrategy { column, strategy } => write!(
                f,
                "{column:?} is UNIQUE, but the `{strategy}` strategy writes the same value \
                 into every row and would violate the unique constraint.\n  \
                 Use a per-row-unique strategy (`redact`, `email`, `name`, `uuid`, `bytes`)."
            ),
            Self::StrategyTypeMismatch {
                column,
                strategy,
                detail,
            } => write!(
                f,
                "The `{strategy}` strategy cannot produce a value for {column:?} ({detail}).\n  \
                 Pick a strategy that matches the column type."
            ),
            Self::ColumnTooNarrow {
                column,
                limit,
                overhead,
                floor,
            } => write!(
                f,
                "{column:?} holds at most {limit} characters, but the chosen strategy needs \
                 {overhead} for its fixed text plus at least {floor} more for a per-row token.\n  \
                 Strategies by fixed overhead: `phone` (5), `name` (9), `redact` (11), \
                 `email` (25). Pick one that fits, use `null` if the column is nullable, \
                 widen the column, or declare it `safe`."
            ),
            Self::EncryptedEnvelopeTooLong {
                column,
                limit,
                needed,
            } => write!(
                f,
                "{column:?} holds at most {limit} characters, but the encrypted replacement \
                 takes {needed}.\n  \
                 Widen the column, or declare it `safe` to keep its ciphertext."
            ),
            Self::PlaintextIntoEncrypted { columns } => write!(
                f,
                "{} column(s) carry #[encrypted] in the model but {SCRUB_CONFIG_FILE} declares a \
                 plaintext strategy for them:\n{}\n  \
                 Writing a plain string into an at-rest-encrypted column makes every later read \
                 of that row fail as malformed ciphertext. An #[encrypted] column is \
                 re-encrypted automatically — remove the declaration, or use `null` if the \
                 column is nullable.",
                columns.len(),
                bullet_list(columns),
            ),
            Self::CheckConstrainedColumn { column } => write!(
                f,
                "{column:?} is covered by a CHECK constraint, so no fabricated value can be \
                 proven to satisfy it (a closed-set column reaches the database as TEXT plus a \
                 CHECK, which is why the type alone does not reveal this).\n  \
                 Declare the column `safe` if the constraint means it holds no free-form PII, \
                 or drop the constraint on the copy before scrubbing."
            ),
            Self::IndexOperandColumn { column, kind } => write!(
                f,
                "{column:?} is an operand of {kind}. No per-row value can be shown to keep \
                 that constraint true: a value that is unique alone can still collide \
                 after the expression or predicate.\n  \
                 Declare the column `safe` if it holds no free-form PII, or drop the \
                 constraint on the copy before scrubbing."
            ),
            Self::SchemaChanged { entries } => write!(
                f,
                "The schema changed while the scrub ran:\n{}\n  \
                 The plan used an earlier snapshot and may not cover every column. \
                 Nothing was written. Run the command again.",
                bullet_list(entries),
            ),
            Self::EncryptionKeyUnavailable { profile, detail } => write!(
                f,
                "This database has #[encrypted] columns, but no encryption key could be resolved \
                 for the {profile:?} profile: {detail}\n  \
                 A scrub must write a VALID ciphertext envelope into an encrypted column — a \
                 plaintext replacement would make every later read of that row fail. Provide the \
                 target's `active_record_encryption` credentials (`autumn credentials edit`), or \
                 declare those columns `null` in {SCRUB_CONFIG_FILE} if they are nullable."
            ),
            Self::EncryptedMetadataUnavailable => write!(
                f,
                "No `src/` tree was found, so the scrub cannot tell which columns are \
                 #[encrypted].\n  \
                 This matters: an unrecognised encrypted column declared \
                 `safe` keeps its production ciphertext, and one given a plaintext strategy \
                 becomes permanently unreadable. Run the scrub from the project root (where \
                 `src/` lives), or name them — with their mode — in {SCRUB_CONFIG_FILE}:\n    \
                 [tables.users.encrypted]\n    api_token = \"randomized\"\n    \
                 email = \"deterministic\"\n  \
                 An app with no encrypted columns at all still needs one empty \
                 `[tables.<any>.encrypted]` section to say so deliberately."
            ),
            Self::InaccessibleTables { tables } => write!(
                f,
                "{} table(s) exist in `public` but could not be read by the connecting \
                 role:\n{}\n  \
                 They never reached the classifier, so the scrub cannot claim they carry no \
                 PII — and it will not rewrite them either. Connect as a role that can see \
                 every table (the owner, or one with the needed privileges).",
                tables.len(),
                bullet_list(tables),
            ),
            Self::UnsupportedSchemas { schemas } => write!(
                f,
                "This database has base tables in {} schema(s) outside `public`:\n{}\n  \
                 The classification universe is `public`-only, so a scrub cannot prove those \
                 tables carry no PII and refuses rather than reporting a completeness it did \
                 not check. Scrub those schemas separately, or drop them from the copy.",
                schemas.len(),
                bullet_list(schemas),
            ),
            Self::LegacyInheritance { tables } => write!(
                f,
                "This database uses legacy table inheritance on {} table(s):\n{}\n  \
                 Unlike a declarative partition, an inheritance child is an ordinary table \
                 that the sample plans separately — while `DELETE FROM parent` and \
                 `SELECT ... FROM parent` reach its rows too, because they are not written \
                 `ONLY parent`. Parent and child would then select rows independently and \
                 delete each other's, and the run would report a success it cannot stand \
                 behind. Sample a copy without the inheritance, or drop the child tables \
                 from it.",
                tables.len(),
                bullet_list(tables),
            ),
            Self::UnprintableTarget { targets } => write!(
                f,
                "`--dry-run` cannot print a runnable script for {} target(s):\n{}\n  \
                 Each block it prints is destructive, and the `\\connect` line above it \
                 is what points psql at the right database. These targets are configured \
                 with a keyword-form connection string (`host=... password=...`), which \
                 cannot be printed with its password removed for certain — libpq allows \
                 whitespace around the `=` and quoted values with escapes — or with a \
                 connection-string parameter this command does not recognise, which it \
                 refuses to print rather than guess about (`password_free_conninfo` \
                 allowlists known-non-secret keywords and strips known credentials; \
                 anything else fails closed). A script without the boundary does not fail: \
                 it runs this target's plan against whichever database the pasting session \
                 is already on, which in a multi-target stream is the previous target. \
                 Configure the target as a URI (`postgres://user@host/db`), or run without \
                 `--dry-run`.",
                targets.len(),
                bullet_list(targets),
            ),
            Self::UntraceableViewFunction { views } => write!(
                f,
                "{} materialized view(s) read through a function this run cannot \
                 follow:\n{}\n  \
                 Refresh order is taken from the dependency graph `PostgreSQL` records, \
                 and it records nothing about what a function whose body it cannot \
                 parse reads — a string literal, `plpgsql`, or C. Measured on `a_report -> bridge_fn() -> z_source`: \
                 `pg_depend` holds `a_report -> pg_proc(bridge_fn)` and the function \
                 holds NO relation dependency at all, so the two views sorted by name, \
                 `a_report` refreshed FIRST from a `z_source` still holding pre-scrub \
                 rows, and the run reported success with `users` at 2 rows, 0 original \
                 addresses in the base tables and in `z_source`, and all 200 still in \
                 `a_report`. A `BEGIN ATOMIC` body IS tracked and is followed normally. \
                 Rewrite the function with `BEGIN ATOMIC`, inline its query into the \
                 view, or drop the view and rebuild it after the run.",
                views.len(),
                bullet_list(views),
            ),
            Self::ViewReadsRelationsByName { views } => write!(
                f,
                "{} materialized view(s) read relations named in a string the server \
                 executes:\n{}\n  \
                 `query_to_xml` takes its query as text, and `schema_to_xml` and \
                 `database_to_xml` take no relation argument at all, so PostgreSQL \
                 records no dependency on anything they read — measured, a view \
                 defined `SELECT query_to_xml('SELECT email FROM z_source', …)` records \
                 only itself. Refresh order comes from those dependencies, so the views \
                 sorted by name instead: measured, the dependent refreshed FIRST from a \
                 stale source and kept all 200 pre-scrub addresses under a reported \
                 success. Nothing in the catalog can recover the edge, so it is refused \
                 rather than ordered around a gap. `table_to_xml` is fine and not \
                 refused: its `regclass` argument IS recorded. Name the relation in the \
                 view's own query, or take the view out of the database this run \
                 scrubs.",
                views.len(),
                bullet_list(views),
            ),
            Self::UnprintableMultiHostTarget { targets } => write!(
                f,
                "`--dry-run` cannot print a runnable script for {} target(s):\n{}\n  \
                 Their connection strings name more than one endpoint, and libpq chooses \
                 a member per connection — measured on 16.13, 20 connections with \
                 `load_balance_hosts=random` split 7/13 across two members. The run sizes \
                 the sample on one connection and the pasted script runs on another, so \
                 the root `LIMIT` need not describe the database it lands on: measured \
                 against a two-member URI whose first member held 200 rows and whose \
                 second held none, ten dry runs printed `LIMIT 2` six times and `LIMIT 0` \
                 four times, and `LIMIT 0` selects no root rows at all, so the delete pass \
                 empties the table instead of sampling it. The endpoint proof cannot \
                 separate the members either — it has to accept any of them, which is the \
                 discriminator it exists for. Name one endpoint \
                 (`postgres://user@host:5432/db`), or run without `--dry-run`, where the \
                 command sizes and writes on the one connection it holds.",
                targets.len(),
                bullet_list(targets),
            ),
            Self::UnprintableHostaddrTarget { targets } => write!(
                f,
                "`--dry-run` cannot print a runnable script for {} target(s):\n{}\n  \
                 Something other than `host` and `port` chooses their endpoint — \
                 `hostaddr` in the connection string, `PGHOSTADDR` in the environment, \
                 or a service file named by `service=` or `PGSERVICE`. All three were \
                 measured reaching 127.0.0.1 through `host=not-a-real-host.example`, a \
                 name that does not resolve at all, with psql still reporting \
                 `HOST=not-a-real-host.example`. psql exposes no `:HOSTADDR` to pin \
                 instead: `\\echo [:HOSTADDR]` prints the name back unexpanded. So two \
                 targets sharing a host, port and database name but reaching different \
                 servers are indistinguishable to the reconnect proof, which is the one \
                 thing it exists to tell apart — and a pasting session brings its own \
                 environment, so what this run resolved need not be what it resolves. \
                 Name the endpoint in `host` (`postgres://user@10.0.0.7:5432/db`) with \
                 no `hostaddr`, `service`, `PGHOSTADDR` or `PGSERVICE` in play, or run \
                 without `--dry-run`, where the command holds its own connection and \
                 never has to prove which one it is.",
                targets.len(),
                bullet_list(targets),
            ),
            Self::UnprintablePortlessTarget { targets } => write!(
                f,
                "`--dry-run` cannot print a runnable script for {} target(s):\n{}\n  \
                 Their connection strings name a host but no port, so psql resolves one \
                 when the script is pasted — from `PGPORT`, or 5432 — and that need not \
                 be what libpq resolved while this run planned. The block's proof that \
                 `\\connect` reached the intended endpoint would then have to accept ANY \
                 port for that host, which is the discriminator it exists for: measured, \
                 the same URI resolves to 5433 under `PGPORT=5433` and to 5432 without \
                 it, two different servers. Embedding the port this run resolved is not \
                 an option either — libpq's own resolution can come from a service file \
                 this command does not read. State the port in the connection string \
                 (`postgres://user@host:5432/db`), or run without `--dry-run`, where the \
                 command holds its own connection and never has to prove which one it \
                 is.",
                targets.len(),
                bullet_list(targets),
            ),
            Self::UnprintableEncryptedRewrite { columns } => write!(
                f,
                "`--dry-run` cannot print a runnable script: {} column(s) are \
                 #[encrypted]:\n{}\n  \
                 The scrub replaces each of these with an AEAD envelope sealed per row \
                 under the target's key, so there is no SQL text for it that does not \
                 embed the key. Printing the rest and omitting these is worse than \
                 printing nothing: the script is meant to be pasted into psql, and \
                 nothing in a pasted stream can stop it partway — an aborted \
                 transaction ends at the next `COMMIT`, after which the following \
                 target's `\\connect` and its DELETEs run for real. So the whole \
                 script is withheld, not just the statements that cannot be written. \
                 The plan above is complete and accurate — run `autumn db scrub` \
                 without --dry-run to apply it.",
                columns.len(),
                bullet_list(columns),
            ),
            Self::UnprintableProductionTarget { profile } => write!(
                f,
                "`--dry-run` cannot print a runnable script for the {profile:?} profile.\n  \
                 A scrub REWRITES data in place, and this command refuses to run against \
                 {profile:?} without `--force`. The script it prints is executable and its \
                 `\\connect` line names that same database — with the password removed on \
                 purpose, which is what `.pgpass` is for — so printing it would hand over \
                 the run the profile guard exists to stop. The plan above is complete and \
                 accurate; add `--force` to print the script too, or point `--profile` at a \
                 staging target.",
            ),
            Self::UnrefreshableViews { views } => write!(
                f,
                "{} materialized view(s) cannot be refreshed in dependency order:\n{}\n  \
                 The run refreshes views so each is rebuilt from scrubbed data, and it \
                 orders them by walking `pg_depend`. That walk stops at a fixed depth, so \
                 a chain longer than it leaves these views unreached — and a view that is \
                 not refreshed keeps the rows it selected BEFORE the scrub, including the \
                 values the run just removed from the tables it reads. Measured on a \
                 36-deep chain: 33 views refreshed, `users` left with 0 original \
                 addresses, and the deepest view still holding all 200. Refusing is the \
                 only honest answer until the walk covers the whole graph — shorten the \
                 chain, or drop the views this run cannot reach and rebuild them after \
                 it.",
                views.len(),
                bullet_list(views),
            ),
            Self::UnprintableAmbiguousTarget { targets } => write!(
                f,
                "`--dry-run` cannot print a runnable script for {} target(s):\n{}\n  \
                 These are reached over a Unix socket, where the server reports no \
                 address and no port — and nothing else it reports identifies the \
                 instance either. A physical copy carries its origin's \
                 `system_identifier`; the configured port is shared by two clusters on \
                 different socket directories; and `data_directory` is server-LOCAL, so \
                 two containers each answering `/var/lib/postgresql/data` match on it \
                 while being different databases. Every value the guard can ask for is \
                 either cloned or container-local, so a printed block cannot tell this \
                 target from a copy of it — and `\\connect` keeps the PREVIOUS connection \
                 when it fails. Measured on two clusters sharing port 5433: the clone's \
                 script pasted at its origin passed the guard, committed, and took the \
                 ORIGIN from 200 users to 25. Connect over TCP, where the address and \
                 port identify the endpoint and two clones cannot hold the same pair, or \
                 run without --dry-run — the command opens its own connection and cannot \
                 be on the wrong database.",
                targets.len(),
                bullet_list(targets),
            ),
            Self::ReplicaSessionRole { role } => write!(
                f,
                "This connection runs with `session_replication_role = {role}`, not `origin`.\n  \
                 That inverts which hooks fire: a trigger or rule marked `ENABLE REPLICA` runs \
                 and an ordinary one does not, so every check here that asks whether a `DELETE` \
                 can execute code is answering for the wrong session. A replica-only archive \
                 trigger on a table this run empties would copy the rows it removes into a \
                 table nothing verifies, past a refusal that never saw it. Connect without \
                 `options=-c session_replication_role=...`, or reset it before scrubbing.",
            ),
            Self::EmptyingTriggerLeak { tables } => write!(
                f,
                "{} table(s) this run empties carry a user-defined trigger or rewrite rule \
                 that fires on `DELETE`:\n{}\n  \
                 Emptying them is the LAST thing the run writes \u{2014} it has to be, because a \
                 trigger on a scrubbed table can otherwise re-fill them with the very PII \
                 being removed. Anything attached to a `DELETE` on one of them therefore runs \
                 after every column rewrite, and can copy the rows it is removing into an \
                 ordinary table that has already been scrubbed. Nothing downstream can catch \
                 that: the run verifies these tables are empty, not where their triggers and \
                 rules wrote. On the copy, `ALTER TABLE ... DISABLE TRIGGER ...` or \
                 `DROP RULE ... ON ...` before scrubbing.",
                tables.len(),
                bullet_list(tables),
            ),
            Self::RowLevelSecurity { tables } => write!(
                f,
                "{} table(s) this run reads or writes have row-level security that binds the \
                 connected role:\n{}\n  \
                 A role that does not bypass RLS sees only the rows its policies expose, and \
                 every phase then reports a success it cannot stand behind: an `UPDATE` \
                 rewrites part of the PII, a `DELETE` reports a table emptied that is not, and \
                 the foreign key re-count misses the very orphan it exists to find. \
                 Connect as a superuser, a BYPASSRLS role, or the table owner (the owner is \
                 still bound when the table is FORCE ROW LEVEL SECURITY).",
                tables.len(),
                bullet_list(tables),
            ),
            Self::FrameworkTableDeclared { tables } => write!(
                f,
                "{SCRUB_CONFIG_FILE} declares {} framework-owned table(s) under [tables.*]:\n{}\n  \
                 Framework-owned tables are deliberately outside the column classification \
                 (exactly as `autumn db pull` and `autumn schema pull` skip them), so a \
                 per-column declaration for them has no effect. Use \
                 `[framework] purge = [...]` to empty one instead.",
                tables.len(),
                bullet_list(tables),
            ),
            Self::PurgeSchemaBookkeeping { tables } => write!(
                f,
                "[framework] purge in {SCRUB_CONFIG_FILE} names {} table(s) that hold schema \
                 bookkeeping, not app payloads:\n{}\n  \
                 Emptying them would make the copy un-migratable or un-routable. Remove them \
                 from `purge`.",
                tables.len(),
                bullet_list(tables),
            ),
            Self::Config { path, detail } => write!(f, "Cannot read {path}: {detail}"),
            Self::SourceScan { detail } => write!(
                f,
                "Could not scan the app source for PII annotations: {detail}"
            ),
            Self::UnresolvableAnonymize { detail } => write!(
                f,
                "A GDPR anonymize registration names a table this scanner cannot resolve: \
                 {detail}\n  `autumn db scrub` reads `ModelRegistration::anonymize(\"...\")` \
                 with a string-literal table name. Use a literal there, or declare the \
                 table's columns explicitly in {SCRUB_CONFIG_FILE}."
            ),
            Self::Introspect { label, detail } => {
                write!(f, "Could not read the schema of {label}: {detail}")
            }
            Self::Sql(message) => write!(f, "{message}"),
            Self::MixedBackends => write!(
                f,
                "The configured databases mix SQLite and Postgres targets.\n  \
                 One scrub run cannot apply both safely. Nothing was written. Scrub them \
                 in separate runs, one backend each."
            ),
            Self::UnsupportedOnSqlite { what, detail } => write!(
                f,
                "{what} is not supported for SQLite targets: {detail}\n  \
                 Nothing was written."
            ),
            Self::ProductionRefused { profile } => write!(
                f,
                "Refusing to scrub the {profile:?} profile database.\n  \
                 A scrub REWRITES data in place — running it against production would \
                 destroy the real values. Point --profile at your staging/dev target, or \
                 re-run with --force if you really mean it."
            ),
            Self::OverwritesConfiguredTarget { profile, database } => write!(
                f,
                "Refusing to scrub {database:?}: it is the database the {profile:?} profile's \
                 config file declares.\n  \
                 The scrub would overwrite the source the artifact was taken from. Point the \
                 target at a separate staging database, or re-run with \
                 --allow-source-overwrite if that really is what you mean."
            ),
            Self::PurgeNotFrameworkTable { tables } => write!(
                f,
                "[framework] purge in {SCRUB_CONFIG_FILE} names {} table(s) that are not \
                 framework-owned:\n{}\n  \
                 `purge` empties a table outright and only accepts framework-owned names \
                 (`autumn_*` / `_autumn*`, plus the framework's unprefixed tables). Declare \
                 a user table's columns under [tables.<table>.pii] instead.",
                tables.len(),
                bullet_list(tables),
            ),
            Self::PurgeLedgerTablesUnpaired { listed, missing } => write!(
                f,
                "[framework] purge in {SCRUB_CONFIG_FILE} names {listed:?} but not \
                 {missing:?}.\n  \
                 The ledger's two tables are emptied together or not at all: a high-water \
                 mark is built to outlive the revisions it names, so a copy holding one \
                 without the other makes `ledger_verify` report every ledgered record as \
                 tampered — and, with the marks kept, makes the write path refuse every \
                 subsequent write. Add {missing:?} to `purge`, or remove {listed:?}."
            ),
            Self::Backup(e) => write!(f, "{e}"),
            Self::Sample(e) => write!(f, "{e}"),
        }
    }
}

impl From<sample::SampleError> for ScrubError {
    fn from(e: sample::SampleError) -> Self {
        Self::Sample(Box::new(e))
    }
}

impl From<crate::db::backup::BackupError> for ScrubError {
    fn from(e: crate::db::backup::BackupError) -> Self {
        Self::Backup(Box::new(e))
    }
}

/// Render a sorted list as indented bullets for a multi-line error message.
pub(super) fn bullet_list(items: &[String]) -> String {
    items
        .iter()
        .map(|item| format!("    - {item}"))
        .collect::<Vec<_>>()
        .join("\n")
}

impl From<crate::migrate::ConfigError> for ScrubError {
    fn from(error: crate::migrate::ConfigError) -> Self {
        Self::ConfigFile(error)
    }
}
