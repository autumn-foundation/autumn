//! Facts read from the live Postgres catalog.

use std::collections::{BTreeMap, BTreeSet};

use diesel::connection::SimpleConnection as _;
use diesel::{Connection as _, PgConnection, RunQueryDsl as _, sql_query};

use crate::db::quote_literal;

use super::config::ScrubConfig;
use super::error::ScrubError;
use super::guard::parsed_db_name;
use super::purge::probe_table_names;
use super::report::{MV_REFRESH_CLOSURE, rules_reaching, triggers_reaching};
use super::sample;

/// Where a connection actually landed, as the server itself reports it.
///
/// Both `None` over a Unix socket, where Postgres has no address or port to
/// report. Held as strings because they only ever go back into SQL as literals.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerEndpoint {
    /// `current_database()`, asked of the target itself rather than parsed out
    /// of its URL. libpq defaults an omitted database name to the user name,
    /// which defaults to the OS user — rules this command would have to
    /// reimplement to guess, and did not: a URI with no database silently
    /// emitted no guard at all, leaving 19 destructive statements unprotected.
    /// The connection already knows the answer.
    pub database: String,
    /// `inet_server_addr()`, e.g. `10.0.0.2/32`. `None` over a Unix socket.
    pub address: Option<String>,
    /// `inet_server_port()`. `None` over a Unix socket.
    pub port: Option<String>,
    /// The cluster's `system_identifier`, from `pg_control_system()`.
    ///
    /// Address and port are `None` for EVERY Unix-socket connection, so two
    /// socket clusters holding the same database name are indistinguishable by
    /// them — measured, both reported `<null>/<null>` while their identifiers
    /// differed. This one is generated at initdb, survives the socket path, and
    /// is readable by an ordinary `LOGIN` role (verified against a non-superuser
    /// on `PostgreSQL` 16.13).
    ///
    /// It does NOT distinguish a cluster from a physical copy of itself: a
    /// replica, or a promoted staging clone, carries the identifier of the
    /// cluster it was cloned from. Hence the three fields below.
    pub system_identifier: Option<String>,
    /// `current_setting('port')` — the port the SERVER is configured on.
    ///
    /// Not the same question as `inet_server_port()`, which is the port this
    /// client reached and is NULL over a Unix socket. This one answers over a
    /// socket too (verified: 5433 and 5434 read back from two socket-only
    /// clusters), and unlike `data_directory` it is readable by an ordinary
    /// `LOGIN` role, so it discriminates even where the scrub role cannot
    /// examine restricted settings.
    pub server_port: Option<String>,
    /// `data_directory`, or `None` where the role may not read it.
    ///
    /// The value a physical clone cannot share with its origin while both run on
    /// the same machine: two postmasters cannot hold one data directory. It is
    /// restricted to `pg_read_all_settings`, so it is read out of `pg_settings`
    /// rather than with `current_setting` — that view omits the row entirely for
    /// a role without the privilege, and the scalar subquery yields NULL instead
    /// of raising `permission denied to examine ...`, which `current_setting`
    /// does raise, `missing_ok` or not (that flag covers unknown parameters, not
    /// forbidden ones). Verified both ways on `PostgreSQL` 16.13.
    pub data_directory: Option<String>,
}

/// Which SQL dialect the plan's statements are written in.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    /// `PostgreSQL`: `md5`, `ctid`, `"public".` qualification.
    #[default]
    Postgres,
    /// `SQLite`: `autumn_sha256`, `rowid`, unqualified names.
    Sqlite,
}

/// Everything about one live database that the pure classifier cannot read from
/// the schema IR, gathered in a single connection.
///
/// The IR [`crate::schema::introspect`] produces is shaped for *migration
/// diffing*, not for "is it safe to rewrite this column": it records only
/// outgoing single-column foreign keys, drops generated/identity semantics, and
/// says nothing about row-level security, triggers, partitions, materialized
/// views, or schemas outside `public`. Every one of those decides whether an
/// `UPDATE` this command emits succeeds, silently under-applies, or leaks — so
/// they are probed here rather than assumed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DatabaseFacts {
    /// The dialect the plan's SQL is written in. Defaults to Postgres.
    pub dialect: Dialect,
    /// `SQLite` tables that have a `rowid` and a primary key that can be
    /// `NULL`. Such a table can hold several rows with a `NULL` key, so the row
    /// key falls back to `rowid`. Empty on Postgres.
    pub rowid_tables: BTreeSet<String>,
    /// The name that reads a rowid table's hidden row id. A user column can
    /// shadow `rowid`, `_rowid_` or `oid`. `None` means all three are shadowed.
    /// A table not listed uses `rowid`. Empty on Postgres.
    pub rowid_aliases: BTreeMap<String, Option<&'static str>>,
    /// Every column on either side of any foreign key, all components of a
    /// composite key included, as `(table, column)`. Rewriting any of them
    /// breaks referential integrity (or is silently cascaded into a child).
    pub foreign_key_columns: BTreeSet<(String, String)>,
    /// Columns named by a `CHECK` constraint. A fabricated value has no way to
    /// satisfy an arbitrary predicate, so these are refused rather than guessed.
    pub checked_columns: BTreeSet<(String, String)>,
    /// Generated / `GENERATED ALWAYS AS IDENTITY` columns. Postgres refuses to
    /// `UPDATE` them at all, and they are derived data that a scrub of their
    /// source columns already covers.
    pub generated_columns: BTreeSet<(String, String)>,
    /// Columns covered by ANY unique index — composite and partial included.
    /// Broader than the IR's single-column `unique` flag, which is the right
    /// question for a migration diff and the wrong one for "can this rewrite
    /// collide".
    pub unique_columns: BTreeSet<(String, String)>,
    /// Columns read by a unique index's expression or predicate. Injectivity on
    /// a column's own value does not survive an arbitrary expression: every
    /// scrubbed address starts `scrubbed+`, so `UNIQUE (left(email, 1))` collides.
    pub unique_expression_columns: BTreeSet<(String, String)>,
    /// Columns named by an exclusion constraint, which is not `indisunique`.
    pub exclusion_columns: BTreeSet<(String, String)>,
    /// Columns covered by a `NULLS NOT DISTINCT` unique index, where more than
    /// one `NULL` is itself a uniqueness violation.
    pub nulls_not_distinct_columns: BTreeSet<(String, String)>,
    /// Tables that are partitions, each mapped to the top-level table it
    /// belongs to. Their rows are rewritten through that parent, so planning
    /// them again double-updates — and the mapping also says whose role decides
    /// whether a key declared on a leaf can be ignored.
    pub partitions: BTreeMap<String, String>,
    /// Partition-key columns, keyed by the top-level table. A rewrite through
    /// the parent moves each row to the partition its new key belongs to: it
    /// aborts when none exists, and collapses the table into one when one does.
    pub partition_key_columns: BTreeSet<(String, String)>,
    /// Tables whose row-level security binds the connected role. Such a role
    /// silently updates only the rows its policies expose — a fail-open a scrub
    /// cannot tolerate. A superuser, a `BYPASSRLS` role and an unforced owner
    /// are not bound, so their tables are absent.
    pub rls_tables: BTreeSet<String>,
    /// Legacy `INHERITS` children as `child (inherits parent)`, sorted. Empty
    /// for a declaratively partitioned schema, which the sample does model.
    pub legacy_inheritance: Vec<String>,
    /// Tables carrying user-defined triggers, which can copy pre-scrub values
    /// into another table mid-scrub.
    pub triggered_tables: BTreeSet<String>,
    /// The address and port the connection actually reached, as the server
    /// reports them. Both `None` over a Unix socket. The dry run's target guard
    /// compares these so a retained connection to a different host holding the
    /// same database name cannot pass for the intended one.
    pub endpoint: ServerEndpoint,
    /// The connection's `session_replication_role`. Anything but `origin`
    /// inverts which triggers and rules fire, so the hazard checks below would
    /// be answering for a session the run is not in.
    pub replication_role: String,
    /// The subset of those whose triggers fire on `DELETE`. The run's emptying
    /// pass is its last write, so a trigger here fires after every rewrite and
    /// can put pre-scrub values into a table already scrubbed.
    pub delete_triggered_tables: BTreeSet<String>,
    /// The materialized views the run refreshes, in dependency order (sources
    /// before dependents), so refreshing them in sequence never re-derives from
    /// stale data. Drawn from the `MV_REFRESH_CLOSURE` set, not from every view:
    /// one left `WITH NO DATA` that nothing populated reads is not refreshed.
    pub materialized_views: Vec<String>,
    /// That same closure, enumerated flat.
    ///
    /// The ordered list above is built by a recursive walk that stops at a depth
    /// cap, so a view past it is absent from that list — and the size report
    /// measures over this set. Measuring the ordered list instead let the report
    /// announce a laptop-sized result while an unmeasured view still held the
    /// disk. A view that is not refreshed still occupies its heap, so honest
    /// measurement enumerates them all; refresh ORDER is a separate question and
    /// keeps its own list. It has to be drawn from the same closure the ordered
    /// list is, though: the unreachable-view refusal compares the two, so a view
    /// present in only one of them reads as one the walk could not reach.
    pub all_materialized_views: Vec<String>,
    /// EVERY materialized view in `public` that was unpopulated when the run
    /// probed it — not only the closure members among them.
    ///
    /// Each gets a `REFRESH ... WITH NO DATA` as the transaction's last view
    /// statement, which does two jobs. A closure member was populated only so a
    /// dependent could be rebuilt from it, and this puts it back. A view outside
    /// the closure was skipped, and this closes the race that skipping opened:
    /// probing runs on its own connection before the apply transaction, the
    /// locks that transaction takes are `SHARE ROW EXCLUSIVE` on base tables and
    /// none at all on a view, and `REFRESH MATERIALIZED VIEW` needs only
    /// `ACCESS SHARE` on the tables it reads. Measured on `PostgreSQL` 16.13: a
    /// concurrent session refreshed a skipped view mid-scrub without waiting,
    /// and the run committed with `users` scrubbed to 2 rows and the view
    /// holding all 200 original addresses. Emptying it under the `ACCESS
    /// EXCLUSIVE` this statement takes serialises that session behind the
    /// commit, after which it can only re-derive from scrubbed rows.
    ///
    /// It costs nothing that skipping saved: `REFRESH ... WITH NO DATA` does not
    /// run the view's query. Measured on a view defined as `SELECT 1/0`, it
    /// succeeds where a plain `REFRESH` raises `division by zero`.
    pub unpopulated_views: Vec<String>,
    /// `view via function` for every materialized view whose definition calls a
    /// non-system function that records no relation dependency of its own.
    ///
    /// Opacity is read from `prosqlbody`, which holds the parsed body of a
    /// `BEGIN ATOMIC` function and is NULL for everything else — a string
    /// literal, `plpgsql`, or C. That is the property itself, where "records no
    /// relation dependency" was only a proxy for it, and a wrong one: a tracked
    /// wrapper that merely calls another tracked function records no relation of
    /// its own, and was refused although `fn_reach` can follow it all the way to
    /// the table. Measured — `view -> wrap_fn() -> inner_fn() -> z_source`, every
    /// body `BEGIN ATOMIC`, refused as `via wrap_fn`.
    ///
    /// `prosqlbody` is `PostgreSQL` 14, so it is probed for with
    /// `has_catalog_column` like every other version-specific catalog fact
    /// here. Reading it unguarded broke every scrub on an older server with
    /// `column p.prosqlbody does not exist` — the testcontainer default is
    /// `postgres:11-alpine`. On a server without it the answer is "every
    /// function reached from a view", not "none": before 14 no SQL body is
    /// parsed into the catalog, so none of them can be followed.
    ///
    /// Read over the views this run will actually EVALUATE — `needed`, not every
    /// materialized view. A standalone view left `WITH NO DATA` only ever gets
    /// `REFRESH ... WITH NO DATA`, which provably never runs its query
    /// (measured on a view defined `SELECT 1/0`, where it succeeds), so an
    /// opaque function in its definition can hide nothing. Refusing on it
    /// blocked a whole valid scrub.
    ///
    /// And only through `_RETURN` rules, the ones that DEFINE a view. A base
    /// table reached from a view can carry unrelated DML rules, and a `REFRESH`
    /// is a `SELECT`: measured, an `ON INSERT` rule on `users` calling a
    /// `plpgsql` function refused the run as `a_view via log_it`, for a rule
    /// the refresh can never fire.
    ///
    /// Read over every relation REACHABLE from a materialized view, not only the
    /// views themselves: the walk crosses ordinary views, so a function called by
    /// one of those is just as invisible and just as able to reorder the
    /// refresh. And over every function in the `fn_reach` closure, not only the
    /// one a rule names directly — a tracked function can call an opaque one,
    /// and the outer function's own relation dependency would otherwise vouch
    /// for a body nothing can see into.
    pub untraceable_view_functions: Vec<String>,
    /// `view via function` for every view this run refreshes whose definition
    /// calls a catalog function that reads relations named in a string.
    ///
    /// These record no dependency at all — not an opaque body the walk could
    /// refuse for, but nothing to walk. `table_to_xml` is excluded: its
    /// `regclass` argument is recorded like any other relation reference
    /// (measured, `pg_class -> users`), so its order is derivable.
    pub views_reading_by_name: Vec<String>,
    /// Non-system schemas other than `public` that hold base tables. The whole
    /// classification universe is `public`-only, so these are refused.
    pub other_schemas: BTreeSet<String>,
    /// Framework-owned tables present that the classification never sees.
    pub framework_tables: Vec<String>,
    /// Every column of every `public` table, read from `pg_attribute`.
    ///
    /// A role can hold privileges on some columns of a table but not others, and
    /// `information_schema.columns` (what introspection reads) omits the ones it
    /// cannot see — so the table would classify, the visible columns would be
    /// rewritten, and the hidden PII would survive.
    pub public_columns: BTreeSet<(String, String)>,
    /// Every base table in `public`, read from `pg_class`.
    ///
    /// Introspection enumerates through `information_schema.tables`, which shows
    /// only what the connecting role has some privilege on — so a table the
    /// scrub role cannot see would silently drop out of the classified universe
    /// and be reported clean. `pg_class` shows them all, and the difference is
    /// a refusal.
    pub public_base_tables: BTreeSet<String>,
    /// Every materialized view in `public` as `name:oid:populated`. The drift check
    /// compares it, because the refresh list is fixed at probe time.
    pub public_materialized_views: BTreeSet<String>,
    /// Every user trigger and rule by identity. The drift check compares it.
    pub trigger_identities: BTreeSet<String>,
    /// Every foreign key in `public`, whole constraints rather than the loose
    /// columns above: `--sample` walks this graph to decide which rows a subset
    /// must carry for every reference to resolve.
    pub foreign_keys: Vec<sample::ForeignKeyConstraint>,
}

/// A single `n` count column, for the promised-empty verification.
#[derive(diesel::QueryableByName)]
pub(super) struct RowCount {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    pub(super) n: i64,
}

/// A single `name` column.
#[derive(diesel::QueryableByName)]
pub(super) struct NameRow {
    #[diesel(sql_type = diesel::sql_types::Text)]
    name: String,
}

/// A `(table, column)` pair.
#[derive(diesel::QueryableByName)]
pub(super) struct PairRow {
    #[diesel(sql_type = diesel::sql_types::Text)]
    tbl: String,
    #[diesel(sql_type = diesel::sql_types::Text)]
    col: String,
}

/// One whole foreign key constraint, both key lists rendered as unit-separated
/// column names (a separator no identifier can contain).
#[derive(diesel::QueryableByName)]
pub(super) struct ConstraintRow {
    #[diesel(sql_type = diesel::sql_types::Text)]
    name: String,
    #[diesel(sql_type = diesel::sql_types::Text)]
    child: String,
    /// The key's columns in key order, as an array rather than a joined
    /// string: a Postgres identifier may contain any character, so no separator
    /// is safe to split on afterwards.
    #[diesel(sql_type = diesel::sql_types::Array<diesel::sql_types::Text>)]
    child_cols: Vec<String>,
    #[diesel(sql_type = diesel::sql_types::Text)]
    parent: String,
    #[diesel(sql_type = diesel::sql_types::Array<diesel::sql_types::Text>)]
    parent_cols: Vec<String>,
    /// True for `MATCH FULL`, whose composite NULL rule differs from the
    /// default `MATCH SIMPLE`.
    #[diesel(sql_type = diesel::sql_types::Bool)]
    match_full: bool,
    /// True when Postgres cloned this constraint onto a partition from its
    /// partitioned parent. The parent's own constraint covers the same rows, so
    /// a clone must not be walked or verified a second time — while a key
    /// declared directly on a partition is NOT a clone and must not be dropped.
    #[diesel(sql_type = diesel::sql_types::Bool)]
    cloned: bool,
}

/// A `(tbl, col)` probe read as a map rather than a set of pairs.
pub(super) fn pair_rows(
    sql: &str,
    conn: &mut PgConnection,
) -> Result<BTreeMap<String, String>, ScrubError> {
    let rows: Vec<PairRow> = sql_query(sql)
        .load(conn)
        .map_err(|e| ScrubError::Sql(e.to_string()))?;
    Ok(rows.into_iter().map(|r| (r.tbl, r.col)).collect())
}

/// Every `(partitioned table, key column)` pair, at any depth.
///
/// A plain key is read from `partattrs`. An expression key records no column
/// there (and `pg_depend` holds none), so the key definition is matched by whole
/// word instead. The escape uses `chr(92)`, so it does not depend on
/// `standard_conforming_strings`.
pub(super) const PARTITION_KEY_COLUMNS: &str = "SELECT rel.relname AS tbl, att.attname AS col \
     FROM pg_partitioned_table p \
     JOIN pg_class rel ON rel.oid = p.partrelid \
     JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public' \
     JOIN pg_attribute att ON att.attrelid = p.partrelid \
       AND att.attnum > 0 AND NOT att.attisdropped \
     WHERE att.attnum = ANY (p.partattrs::int2[]) \
        OR (0 = ANY (p.partattrs::int2[]) AND pg_get_partkeydef(p.partrelid) ~ ( \
             '(^|[^[:alnum:]_])' \
             || regexp_replace(quote_ident(att.attname), '([^[:alnum:]_])', \
             chr(92) || chr(92) || chr(92) || '1', 'g') \
             || '($|[^[:alnum:]_])'))";

/// Move each sub-partitioned table's key columns onto its root table.
pub(super) fn fold_into_parent(
    keys: impl IntoIterator<Item = (String, String)>,
    partitions: &BTreeMap<String, String>,
) -> BTreeSet<(String, String)> {
    keys.into_iter()
        .map(|(table, column)| (partitions.get(&table).cloned().unwrap_or(table), column))
        .collect()
}

pub(super) fn pair_set(rows: Vec<PairRow>) -> BTreeSet<(String, String)> {
    rows.into_iter().map(|r| (r.tbl, r.col)).collect()
}

/// Open a connection for a probe, mapping failure to a credential-safe error.
pub(super) fn probe_connection(
    url: &str,
    label: &str,
    what: &str,
) -> Result<PgConnection, ScrubError> {
    let mut conn = PgConnection::establish(url).map_err(|_| ScrubError::Introspect {
        label: label.to_owned(),
        detail: format!(
            "could not connect to database {:?} to {what}",
            parsed_db_name(url)
        ),
    })?;
    // Pinned on the probe connection too: every catalog question runs here before any
    // transaction opens, and a `search_path` naming `pg_catalog` after `public` lets an
    // application object (a `public.current_setting`, say) shadow a built-in.
    conn.batch_execute("SET search_path = pg_catalog, public")
        .map_err(|e| ScrubError::Introspect {
            label: label.to_owned(),
            detail: format!("could not pin the search path to {what}: {e}"),
        })?;
    Ok(conn)
}

/// Whether a system catalog has a given column on this server.
///
/// The catalog grows with each Postgres release — `attgenerated` arrives in 12,
/// `indnkeyatts` in 11, `indnullsnotdistinct` in 15 — and a scrub that only ran
/// on the newest server would be useless. Each version-specific fact is probed
/// for first and degrades to "no such thing on this server", which is the
/// correct answer: a release without generated columns has none to skip.
pub(super) fn has_catalog_column(
    conn: &mut PgConnection,
    relation: &str,
    column: &str,
) -> Result<bool, ScrubError> {
    let rows: Vec<NameRow> = sql_query(format!(
        "SELECT 'yes' AS name FROM pg_attribute \
         WHERE attrelid = {}::regclass AND attname = {} AND NOT attisdropped",
        quote_literal(relation),
        quote_literal(column)
    ))
    .load(conn)
    .map_err(|e| ScrubError::Sql(e.to_string()))?;
    Ok(!rows.is_empty())
}

/// Tables in `public` whose row-level security restricts the connected role.
///
/// RLS only binds a role the table's policies apply to. A superuser and a
/// `BYPASSRLS` role skip it; so does the table owner, unless the table is
/// `FORCE ROW LEVEL SECURITY`. Refusing those would make the documented remedy
/// ("connect as the owner") a dead end. `current_user` is the role RLS checks.
pub(super) const RLS_RESTRICTED_TABLES: &str = "SELECT rel.relname AS name FROM pg_class rel \
     JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public' \
     WHERE rel.relrowsecurity \
       AND NOT COALESCE((SELECT r.rolsuper OR r.rolbypassrls FROM pg_roles r \
                         WHERE r.rolname = current_user), false) \
       AND NOT (pg_has_role(current_user, rel.relowner, 'USAGE') \
                AND NOT rel.relforcerowsecurity)";

/// Every base table in `public`, foreign tables included.
pub(super) const PUBLIC_BASE_TABLES: &str = "SELECT rel.relname AS name FROM pg_class rel \
     JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public' \
     WHERE rel.relkind IN ('r', 'p', 'f')";

/// Every user trigger and rewrite rule on a `public` relation, by identity:
/// name, event bits and enabled state. A table-name set cannot see a second
/// trigger added to a table that already has one.
pub(super) const TRIGGER_IDENTITIES: &str = "SELECT rel.relname || ':trigger:' || t.tgname || ':' || t.tgtype::text \
         || ':' || t.tgenabled::text || ':' || md5(pg_get_triggerdef(t.oid)) AS name \
     FROM pg_trigger t \
     JOIN pg_class rel ON rel.oid = t.tgrelid \
     JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public' \
     WHERE NOT t.tgisinternal \
     UNION ALL \
     SELECT rel.relname || ':rule:' || r.rulename || ':' || r.ev_type::text \
         || ':' || r.ev_enabled::text || ':' || md5(pg_get_ruledef(r.oid)) AS name \
     FROM pg_rewrite r \
     JOIN pg_class rel ON rel.oid = r.ev_class \
     JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public' \
     WHERE r.rulename <> '_RETURN'";

/// Generated and `GENERATED ALWAYS` identity columns, read through `to_jsonb` so
/// the same text runs on servers that lack `attgenerated` (before 12). A column
/// that stops being generated mid-run is an ordinary column holding real values.
pub(super) const GENERATED_COLUMNS: &str = "SELECT rel.relname AS tbl, att.attname AS col \
     FROM pg_attribute att \
     JOIN pg_class rel ON rel.oid = att.attrelid \
     JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public' \
     WHERE att.attnum > 0 AND NOT att.attisdropped \
       AND (coalesce(to_jsonb(att)->>'attgenerated', '') <> '' \
            OR to_jsonb(att)->>'attidentity' = 'a')";

/// Every materialized view in `public`, by name, OID and population state, and
/// every ordinary view in any user schema by definition hash. The refresh list and its order are
/// drawn from the probe. A view created, recreated (new OID), or replaced in
/// place would keep stale rows or reorder the refreshes.
pub(super) const PUBLIC_MATVIEWS: &str = "SELECT rel.relname || ':' || rel.oid::text || ':' || rel.relispopulated::text AS name \
     FROM pg_class rel \
     JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public' \
     WHERE rel.relkind = 'm' \
     UNION ALL \
     SELECT ns.nspname || '.' || rel.relname || ':view:' || md5(pg_get_viewdef(rel.oid)) AS name \
     FROM pg_class rel \
     JOIN pg_namespace ns ON ns.oid = rel.relnamespace \
       AND ns.nspname <> 'information_schema' AND ns.nspname !~ '^pg_' \
     WHERE rel.relkind = 'v'";

/// Every live column of those tables.
pub(super) const PUBLIC_COLUMNS: &str = "SELECT rel.relname AS tbl, att.attname AS col \
     FROM pg_attribute att \
     JOIN pg_class rel ON rel.oid = att.attrelid \
     JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public' \
     WHERE rel.relkind IN ('r', 'p', 'f') AND att.attnum > 0 AND NOT att.attisdropped";

/// Compare the facts the plan was built from with what this connection sees now.
///
/// Covers the names the plan classified, and the hazards the refusals read: the
/// RLS set and the trigger and rule sets. A migration that lands between the
/// probe and the locks must not leave a stale answer behind.
pub(super) fn live_schema_drift(
    conn: &mut PgConnection,
    facts: &DatabaseFacts,
) -> Result<Vec<String>, diesel::result::Error> {
    let names = |conn: &mut PgConnection, sql: &str| -> Result<BTreeSet<String>, _> {
        Ok::<_, diesel::result::Error>(
            sql_query(sql)
                .load::<NameRow>(conn)?
                .into_iter()
                .map(|r| r.name)
                .collect(),
        )
    };
    let tables = names(conn, PUBLIC_BASE_TABLES)?;
    let columns = pair_set(sql_query(PUBLIC_COLUMNS).load::<PairRow>(conn)?);
    let mut drift = schema_drift(
        (&facts.public_base_tables, &facts.public_columns),
        (&tables, &columns),
    );
    let generated = pair_set(sql_query(GENERATED_COLUMNS).load::<PairRow>(conn)?);
    drift.extend(
        generated
            .symmetric_difference(&facts.generated_columns)
            .map(|(t, c)| format!("{t}.{c} (generated state changed)")),
    );
    let mut triggered = names(conn, &triggers_reaching(""))?;
    triggered.extend(names(conn, &rules_reaching(""))?);
    let mut delete_triggered = names(conn, &triggers_reaching("AND (t.tgtype & 8) <> 0 "))?;
    delete_triggered.extend(names(conn, &rules_reaching("AND r.ev_type = '4' "))?);
    for (label, before, after) in [
        (
            "row-level security",
            &facts.rls_tables,
            names(conn, RLS_RESTRICTED_TABLES)?,
        ),
        (
            "materialized view",
            &facts.public_materialized_views,
            names(conn, PUBLIC_MATVIEWS)?,
        ),
        (
            "trigger or rule",
            &facts.trigger_identities,
            names(conn, TRIGGER_IDENTITIES)?,
        ),
        ("triggers or rules", &facts.triggered_tables, triggered),
        (
            "DELETE triggers or rules",
            &facts.delete_triggered_tables,
            delete_triggered,
        ),
    ] {
        drift.extend(
            after
                .symmetric_difference(before)
                .map(|t| format!("{t} ({label} changed)")),
        );
    }
    drift.sort();
    Ok(drift)
}

/// List the tables and columns that differ between two snapshots, sorted.
pub(super) fn schema_drift(
    before: (&BTreeSet<String>, &BTreeSet<(String, String)>),
    after: (&BTreeSet<String>, &BTreeSet<(String, String)>),
) -> Vec<String> {
    let mut drift: Vec<String> = Vec::new();
    drift.extend(
        after
            .0
            .difference(before.0)
            .map(|t| format!("{t} (table added)")),
    );
    drift.extend(
        before
            .0
            .difference(after.0)
            .map(|t| format!("{t} (table dropped)")),
    );
    drift.extend(
        after
            .1
            .difference(before.1)
            .map(|(t, c)| format!("{t}.{c} (column added)")),
    );
    drift.extend(
        before
            .1
            .difference(after.1)
            .map(|(t, c)| format!("{t}.{c} (column dropped)")),
    );
    drift.sort();
    drift
}

/// Gather every catalog fact the plan validation needs.
// One catalog read per fact; splitting it would scatter related SQL across helpers.
#[allow(clippy::too_many_lines)]
pub(super) fn probe_database_facts(
    url: &str,
    label: &str,
    config: &ScrubConfig,
) -> Result<DatabaseFacts, ScrubError> {
    let mut conn = probe_connection(url, label, "inspect its catalog")?;

    // ── Foreign keys: BOTH sides, every component ───────────────────────────
    // `pg_constraint.conkey`/`confkey` are arrays; `unnest` covers composite
    // keys, which the IR (first component, referencing side only) cannot.
    let foreign_key_columns = pair_set(
        sql_query(
            "SELECT rel.relname AS tbl, att.attname AS col \
             FROM pg_constraint c \
             JOIN pg_class rel ON rel.oid = c.conrelid \
             JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public' \
             CROSS JOIN LATERAL unnest(c.conkey) AS k(attnum) \
             JOIN pg_attribute att ON att.attrelid = rel.oid AND att.attnum = k.attnum \
             WHERE c.contype = 'f' \
             UNION \
             SELECT frel.relname AS tbl, fatt.attname AS col \
             FROM pg_constraint c \
             JOIN pg_class frel ON frel.oid = c.confrelid \
             JOIN pg_namespace fns ON fns.oid = frel.relnamespace AND fns.nspname = 'public' \
             CROSS JOIN LATERAL unnest(c.confkey) AS fk(attnum) \
             JOIN pg_attribute fatt ON fatt.attrelid = frel.oid AND fatt.attnum = fk.attnum \
             WHERE c.contype = 'f'",
        )
        .load(&mut conn)
        .map_err(|e| ScrubError::Sql(e.to_string()))?,
    );

    // ── Foreign keys as whole constraints ───────────────────────────────────
    // `--sample` needs whole constraints, in key order with both sides paired, to know which
    // rows travel together.
    let cloned = if has_catalog_column(&mut conn, "pg_constraint", "conparentid")? {
        "c.conparentid <> 0"
    } else {
        "false"
    };
    let constraint_rows: Vec<ConstraintRow> = sql_query(format!(
        "SELECT c.conname AS name, rel.relname AS child, frel.relname AS parent, \
         (SELECT array_agg(att.attname::text ORDER BY k.ord) \
          FROM unnest(c.conkey) WITH ORDINALITY AS k(attnum, ord) \
          JOIN pg_attribute att ON att.attrelid = c.conrelid AND att.attnum = k.attnum) \
         AS child_cols, \
         (SELECT array_agg(att.attname::text ORDER BY k.ord) \
          FROM unnest(c.confkey) WITH ORDINALITY AS k(attnum, ord) \
          JOIN pg_attribute att ON att.attrelid = c.confrelid AND att.attnum = k.attnum) \
         AS parent_cols, \
         {cloned} AS cloned, \
         c.confmatchtype = 'f' AS match_full \
         FROM pg_constraint c \
         JOIN pg_class rel ON rel.oid = c.conrelid \
         JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public' \
         JOIN pg_class frel ON frel.oid = c.confrelid \
         JOIN pg_namespace fns ON fns.oid = frel.relnamespace AND fns.nspname = 'public' \
         WHERE c.contype = 'f'"
    ))
    .load(&mut conn)
    .map_err(|e| ScrubError::Sql(e.to_string()))?;
    let foreign_keys: Vec<sample::ForeignKeyConstraint> = constraint_rows
        .into_iter()
        .filter(|row| !row.cloned)
        .map(|row| sample::ForeignKeyConstraint {
            name: row.name,
            child_table: row.child,
            child_columns: row.child_cols,
            parent_table: row.parent,
            parent_columns: row.parent_cols,
            match_full: row.match_full,
        })
        .collect();

    // ── CHECK-constrained columns ───────────────────────────────────────────
    let checked_columns = pair_set(
        sql_query(
            "SELECT rel.relname AS tbl, att.attname AS col \
             FROM pg_constraint c \
             JOIN pg_class rel ON rel.oid = c.conrelid \
             JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public' \
             CROSS JOIN LATERAL unnest(c.conkey) AS k(attnum) \
             JOIN pg_attribute att ON att.attrelid = rel.oid AND att.attnum = k.attnum \
             WHERE c.contype = 'c'",
        )
        .load(&mut conn)
        .map_err(|e| ScrubError::Sql(e.to_string()))?,
    );

    // ── Generated / identity-always columns ─────────────────────────────────
    let mut generated_predicates: Vec<&str> = Vec::new();
    if has_catalog_column(&mut conn, "pg_attribute", "attgenerated")? {
        generated_predicates.push("att.attgenerated <> ''");
    }
    if has_catalog_column(&mut conn, "pg_attribute", "attidentity")? {
        generated_predicates.push("att.attidentity = 'a'");
    }
    let generated_columns = if generated_predicates.is_empty() {
        BTreeSet::new()
    } else {
        pair_set(
            sql_query(format!(
                "SELECT rel.relname AS tbl, att.attname AS col \
                 FROM pg_attribute att \
                 JOIN pg_class rel ON rel.oid = att.attrelid \
                 JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public' \
                 WHERE att.attnum > 0 AND NOT att.attisdropped AND ({})",
                generated_predicates.join(" OR ")
            ))
            .load(&mut conn)
            .map_err(|e| ScrubError::Sql(e.to_string()))?,
        )
    };

    // ── Uniqueness, the write-side question ─────────────────────────────────
    // Any unique index counts, composite and partial included; the IR's `unique` flag is
    // single-column only. `indkey` is an `int2vector`, so it is matched with `= ANY(...)`.
    // The `[0:indnkeyatts-1]` slice skips a covering index's `INCLUDE` columns; before
    // Postgres 11 (no `indnkeyatts`) every `indkey` entry is a key column.
    let key_slice = if has_catalog_column(&mut conn, "pg_index", "indnkeyatts")? {
        "i.indkey[0:i.indnkeyatts-1]"
    } else {
        "i.indkey"
    };
    let unique_columns = pair_set(
        sql_query(format!(
            "SELECT rel.relname AS tbl, att.attname AS col \
             FROM pg_index i \
             JOIN pg_class rel ON rel.oid = i.indrelid \
             JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public' \
             JOIN pg_attribute att ON att.attrelid = rel.oid \
             AND att.attnum = ANY({key_slice}) \
             WHERE i.indisunique AND att.attnum > 0"
        ))
        .load(&mut conn)
        .map_err(|e| ScrubError::Sql(e.to_string()))?,
    );

    // Columns a unique index reads that `indkey` does not name: an expression index
    // (`left(email, 1)` collapses every token onto one character) or a partial index's
    // predicate (rewriting it changes which rows the index covers). No strategy is unique
    // over an expression, so these get their own set and every strategy is refused.
    //
    // `pg_depend` cannot tell these from key columns, so match `varattno N` in the stored
    // node trees, as `PARTITION_KEY_COLUMNS` does. `varattno 0` is a whole-row reference.
    let unique_expression_columns = pair_set(
        sql_query(
            "SELECT rel.relname AS tbl, att.attname AS col \
             FROM pg_index i \
             JOIN pg_class rel ON rel.oid = i.indrelid \
             JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public' \
             JOIN pg_attribute att ON att.attrelid = rel.oid \
               AND att.attnum > 0 AND NOT att.attisdropped \
             WHERE i.indisunique \
               AND (i.indexprs IS NOT NULL OR i.indpred IS NOT NULL) \
               AND (coalesce(i.indexprs::text, '') || ' ' || coalesce(i.indpred::text, '')) \
                   ~ ('[^[:alnum:]_]varattno (0|' || att.attnum || ')[^0-9]')",
        )
        .load(&mut conn)
        .map_err(|e| ScrubError::Sql(e.to_string()))?,
    );

    // An exclusion constraint index is `indisexclusion`, not `indisunique`, so
    // the probes above miss it. Count its plain columns (`indkey`) and the
    // columns its expressions and predicate read (`pg_depend` and the node
    // trees, as for the unique probe above).
    let exclusion_columns = pair_set(
        sql_query(format!(
            "SELECT rel.relname AS tbl, att.attname AS col \
             FROM pg_index i \
             JOIN pg_class rel ON rel.oid = i.indrelid \
             JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public' \
             JOIN pg_attribute att ON att.attrelid = rel.oid \
             AND att.attnum = ANY({key_slice}) \
             WHERE i.indisexclusion AND att.attnum > 0 \
             UNION \
             SELECT rel.relname, att.attname \
             FROM pg_index i \
             JOIN pg_class rel ON rel.oid = i.indrelid \
             JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public' \
             JOIN pg_depend d ON d.objid = i.indexrelid AND d.refobjid = i.indrelid \
             JOIN pg_attribute att ON att.attrelid = rel.oid AND att.attnum = d.refobjsubid \
             WHERE i.indisexclusion AND d.refobjsubid > 0 \
             UNION \
             SELECT rel.relname, att.attname \
             FROM pg_index i \
             JOIN pg_class rel ON rel.oid = i.indrelid \
             JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public' \
             JOIN pg_attribute att ON att.attrelid = rel.oid \
               AND att.attnum > 0 AND NOT att.attisdropped \
             WHERE i.indisexclusion \
               AND (coalesce(i.indexprs::text, '') || ' ' || coalesce(i.indpred::text, '')) \
                   ~ ('[^[:alnum:]_]varattno (0|' || att.attnum || ')[^0-9]')"
        ))
        .load(&mut conn)
        .map_err(|e| ScrubError::Sql(e.to_string()))?,
    );

    // `NULLS NOT DISTINCT` (Postgres 15+) makes a second NULL a violation, so `null` is not
    // unique-safe there.
    let nulls_not_distinct_columns =
        if has_catalog_column(&mut conn, "pg_index", "indnullsnotdistinct")? {
            pair_set(
                sql_query(format!(
                    "SELECT rel.relname AS tbl, att.attname AS col \
                 FROM pg_index i \
                 JOIN pg_class rel ON rel.oid = i.indrelid \
                 JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public' \
                 JOIN pg_attribute att ON att.attrelid = rel.oid \
                 AND att.attnum = ANY({key_slice}) \
                 WHERE i.indisunique AND i.indnullsnotdistinct AND att.attnum > 0"
                ))
                .load(&mut conn)
                .map_err(|e| ScrubError::Sql(e.to_string()))?,
            )
        } else {
            BTreeSet::new()
        };

    // ── Table-level facts ───────────────────────────────────────────────────
    let names = |q: &str, conn: &mut PgConnection| -> Result<Vec<String>, ScrubError> {
        let rows: Vec<NameRow> = sql_query(q)
            .load(conn)
            .map_err(|e| ScrubError::Sql(e.to_string()))?;
        Ok(rows.into_iter().map(|r| r.name).collect())
    };

    // Each partition mapped to its top-level table: a key declared on a leaf is harmless
    // only when the run empties that leaf's whole tree, and only the mapping shows that.
    let partitions: BTreeMap<String, String> =
        if has_catalog_column(&mut conn, "pg_class", "relispartition")? {
            pair_rows(
                "WITH RECURSIVE up AS ( \
               SELECT rel.oid, rel.oid AS leaf FROM pg_class rel \
               JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public' \
               WHERE rel.relispartition AND rel.relkind IN ('r', 'p', 'f') \
               UNION ALL \
               SELECT i.inhparent, up.leaf FROM pg_inherits i JOIN up ON up.oid = i.inhrelid \
             ) \
             SELECT DISTINCT leafrel.relname AS tbl, rootrel.relname AS col \
             FROM up \
             JOIN pg_class leafrel ON leafrel.oid = up.leaf \
             JOIN pg_class rootrel ON rootrel.oid = up.oid \
             WHERE NOT rootrel.relispartition",
                &mut conn,
            )?
        } else {
            BTreeMap::new()
        };

    // A partition-only constraint still fires when the `UPDATE` reaches the partition through
    // its parent, and the plan only looks at the parent, so fold each fact onto the root.
    let foreign_key_columns = fold_into_parent(foreign_key_columns, &partitions);
    let checked_columns = fold_into_parent(checked_columns, &partitions);
    let unique_columns = fold_into_parent(unique_columns, &partitions);
    let unique_expression_columns = fold_into_parent(unique_expression_columns, &partitions);
    let exclusion_columns = fold_into_parent(exclusion_columns, &partitions);
    let nulls_not_distinct_columns = fold_into_parent(nulls_not_distinct_columns, &partitions);

    // Partition-key columns. `partattrs` holds `0` for an expression key. For
    // those tables, match the column names in the key definition. An over-match
    // refuses a non-key column, which is safe. Sub-partition keys fold into the
    // root, because a rewrite through the root moves rows across them.
    let partition_key_columns: BTreeSet<(String, String)> =
        if has_catalog_column(&mut conn, "pg_class", "relispartition")? {
            let rows = pair_set(
                sql_query(PARTITION_KEY_COLUMNS)
                    .load(&mut conn)
                    .map_err(|e| ScrubError::Sql(e.to_string()))?,
            );
            fold_into_parent(rows, &partitions)
        } else {
            BTreeSet::new()
        };

    // Declarative partitions are `pg_inherits` children too; the sample models them through
    // the parent. What is left is legacy `INHERITS`, which it cannot model.
    let legacy_inheritance: Vec<String> = {
        let partition_filter = if has_catalog_column(&mut conn, "pg_class", "relispartition")? {
            "AND NOT child.relispartition"
        } else {
            ""
        };
        let rows: Vec<NameRow> = sql_query(format!(
            "SELECT child.relname || ' (inherits ' || parent.relname || ')' AS name \
             FROM pg_inherits i \
             JOIN pg_class child ON child.oid = i.inhrelid \
             JOIN pg_namespace cns ON cns.oid = child.relnamespace AND cns.nspname = 'public' \
             JOIN pg_class parent ON parent.oid = i.inhparent \
             JOIN pg_namespace pns ON pns.oid = parent.relnamespace AND pns.nspname = 'public' \
             WHERE child.relkind IN ('r', 'p', 'f') {partition_filter}"
        ))
        .load(&mut conn)
        .map_err(|e| ScrubError::Sql(e.to_string()))?;
        let mut names: Vec<String> = rows.into_iter().map(|r| r.name).collect();
        names.sort();
        names
    };

    let rls_tables = names(RLS_RESTRICTED_TABLES, &mut conn)?
        .into_iter()
        .collect();

    // Tables with any user-defined trigger or rule, for the warning: both run code on a write
    // that can copy a row elsewhere, and a `DO INSTEAD` rule can stop the sample's `DELETE`.
    // `triggers_reaching` also builds the `DELETE`-only set below, so the two cannot drift.
    let mut triggered_tables: BTreeSet<String> = names(&triggers_reaching(""), &mut conn)?
        .into_iter()
        .collect();
    triggered_tables.extend(names(&rules_reaching(""), &mut conn)?);
    // Read rather than pinned: `session_replication_role` needs privileges an
    // ordinary scrub role does not have — measured, a non-superuser cannot set
    // it even to its own default — so `SET LOCAL` would break every unprivileged
    // run to close a hazard only a privileged one can create.
    let replication_role = names(
        "SELECT pg_catalog.current_setting('session_replication_role') AS name",
        &mut conn,
    )?
    .into_iter()
    .next()
    .unwrap_or_else(|| "origin".to_owned());

    // The endpoint this connection reached, for the dry run's target guard. The database
    // name alone is not enough: shards often share it, so a retained connection to one shard
    // answers `current_database()` like the intended one. Read from the server rather than
    // the URL, since `inet_server_addr()` reports an address, not a hostname. NULL over a
    // Unix socket.
    let (address, port) = pair_rows(
        "SELECT coalesce(pg_catalog.inet_server_addr()::text, '') AS tbl, \
         coalesce(pg_catalog.inet_server_port()::text, '') AS col",
        &mut conn,
    )?
    .into_iter()
    .next()
    .unwrap_or_default();
    // A value the target may not answer for. Errors and NULLs (coalesced to '') both become
    // `None`, which the guard compares as NULL.
    let optional = |query: &str, conn: &mut PgConnection| -> Option<String> {
        names(query, conn)
            .ok()
            .and_then(|rows| rows.into_iter().next())
            .filter(|value| !value.is_empty())
    };
    let setting_of = |parameter: &str| {
        format!(
            "SELECT coalesce((SELECT setting FROM pg_catalog.pg_settings \
             WHERE name = {}), '') AS name",
            quote_literal(parameter),
        )
    };
    let endpoint = ServerEndpoint {
        database: names("SELECT pg_catalog.current_database() AS name", &mut conn)?
            .into_iter()
            .next()
            .unwrap_or_default(),
        address: (!address.is_empty()).then_some(address),
        port: (!port.is_empty()).then_some(port),
        system_identifier: optional(
            "SELECT system_identifier::text AS name FROM pg_catalog.pg_control_system()",
            &mut conn,
        ),
        server_port: optional(
            "SELECT pg_catalog.current_setting('port') AS name",
            &mut conn,
        ),
        // Through `pg_settings`: `current_setting` raises for a role without
        // `pg_read_all_settings`, while the view just omits the row, so the guard loses this
        // discriminator rather than the run.
        data_directory: optional(&setting_of("data_directory"), &mut conn),
    };

    // Tables where a `DELETE` runs code: `tgtype` bit 3 is the DELETE trigger event, and
    // `ev_type` `4` a DELETE rule. A rule fires only on the relation the statement names, not
    // on a partition or inheritance child, so rules need no walk up `pg_inherits`.
    let mut delete_triggered_tables: BTreeSet<String> =
        names(&triggers_reaching("AND (t.tgtype & 8) <> 0 "), &mut conn)?
            .into_iter()
            .collect();
    delete_triggered_tables.extend(names(&rules_reaching("AND r.ev_type = '4' "), &mut conn)?);

    // `m` counts too: a materialized view in another schema keeps its own copy of the PII,
    // and the refresh pass only reaches `public`.
    let other_schemas = names(
        "SELECT DISTINCT ns.nspname AS name FROM pg_class rel \
         JOIN pg_namespace ns ON ns.oid = rel.relnamespace \
         WHERE rel.relkind IN ('r', 'p', 'f', 'm') \
         AND ns.nspname NOT IN ('public', 'information_schema') \
         AND ns.nspname NOT LIKE 'pg\\_%'",
        &mut conn,
    )?
    .into_iter()
    .collect();

    // Materialized views in dependency order, so a view is refreshed after the views it
    // reads. Restricted to the `MV_REFRESH_CLOSURE` closure.
    let materialized_views = names(
        &format!(
            "{MV_REFRESH_CLOSURE}, depth AS ( \
                 SELECT oid, 0 AS lvl FROM needed \
                 WHERE oid NOT IN (SELECT dependent FROM nedge) \
                 UNION ALL \
                 SELECT e.dependent, d.lvl + 1 FROM nedge e JOIN depth d ON d.oid = e.source \
                 WHERE d.lvl < 32 \
             ) \
             SELECT rel.relname AS name \
             FROM (SELECT oid, max(lvl) AS lvl FROM depth GROUP BY oid) o \
             JOIN pg_class rel ON rel.oid = o.oid ORDER BY o.lvl, rel.relname"
        ),
        &mut conn,
    )?;

    // The same closure, flat and without the walk's depth cap: the size report measures it,
    // and the unreachable-view refusal compares it against the ordered list.
    let all_materialized_views = names(
        &format!(
            "{MV_REFRESH_CLOSURE} \
             SELECT rel.relname AS name FROM needed n \
             JOIN pg_class rel ON rel.oid = n.oid ORDER BY rel.relname"
        ),
        &mut conn,
    )?;

    // Views whose order cannot be derived: a refusal, so not part of the closure query.
    // Checked over every relation reachable from a materialized view, since `reach` walks
    // through ordinary views and a function they call is just as invisible.
    //
    // `prosqlbody` holds the parsed body of a `BEGIN ATOMIC` function and is NULL for a string
    // literal, `plpgsql` or C. It arrived in PostgreSQL 14; before that no body is parsed into
    // the catalog, so every reached function is untraceable.
    //
    // Aggregates are exempt: the row is a bodiless shell, and the functions it runs are
    // separate `pg_proc` rows the closure already reaches. Window functions are not exempt.
    let opaque_body = if has_catalog_column(&mut conn, "pg_proc", "prosqlbody")? {
        "p.prokind <> 'a' AND p.prosqlbody IS NULL"
    } else {
        "p.prokind <> 'a'"
    };
    let untraceable_view_functions = names(
        &format!(
            "{MV_REFRESH_CLOSURE}, node AS ( \
                 SELECT oid AS root, oid AS relation FROM needed \
                 UNION \
                 SELECT h.dependent, h.source FROM reach h \
                 JOIN needed nd ON nd.oid = h.dependent \
             ) \
             SELECT DISTINCT root.relname || ' via ' || p.proname AS name \
             FROM node n \
             JOIN pg_class root ON root.oid = n.root \
             JOIN viewrule rw ON rw.ev_class = n.relation \
             JOIN fn_reach fr ON fr.rule = rw.oid \
             JOIN pg_proc p ON p.oid = fr.fn \
             JOIN pg_namespace pn ON pn.oid = p.pronamespace \
             WHERE pn.nspname NOT IN ('pg_catalog', 'information_schema') \
               AND {opaque_body} \
             ORDER BY name"
        ),
        &mut conn,
    )?;

    // Views that read relations named in a string, which records no dependency at all.
    // Detected from the rule's parsed tree rather than its SQL text, so a column or literal
    // that merely spells the name does not trip it.
    let views_reading_by_name = names(
        &format!(
            "{MV_REFRESH_CLOSURE}, node AS ( \
                 SELECT oid AS root, oid AS relation FROM needed \
                 UNION \
                 SELECT h.dependent, h.source FROM reach h \
                 JOIN needed nd ON nd.oid = h.dependent \
             ) \
             SELECT DISTINCT root.relname || ' via ' || p.proname AS name \
             FROM node n \
             JOIN pg_class root ON root.oid = n.root \
             JOIN viewrule rw ON rw.ev_class = n.relation \
             JOIN pg_rewrite rr ON rr.oid = rw.oid \
             JOIN pg_proc p ON p.proname IN ( \
                     'query_to_xml', 'query_to_xmlschema', 'query_to_xml_and_xmlschema', \
                     'schema_to_xml', 'schema_to_xmlschema', 'schema_to_xml_and_xmlschema', \
                     'database_to_xml', 'database_to_xmlschema', \
                     'database_to_xml_and_xmlschema') \
             JOIN pg_namespace pn ON pn.oid = p.pronamespace AND pn.nspname = 'pg_catalog' \
             WHERE rr.ev_action ~ (':funcid ' || p.oid || '\\y') \
             ORDER BY name"
        ),
        &mut conn,
    )?;

    // Every unpopulated view, not only closure members: this list closes a race as well as
    // restoring a state. See `DatabaseFacts::unpopulated_views`.
    let unpopulated_views = names(
        "SELECT rel.relname AS name FROM pg_class rel \
         JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public' \
         WHERE rel.relkind = 'm' AND NOT rel.relispopulated ORDER BY rel.relname",
        &mut conn,
    )?;

    // ── Framework-owned tables (read from pg_class, not information_schema,
    //    which hides tables the connecting role has no privilege on) ─────────
    let wanted = probe_table_names(config)
        .iter()
        .map(|t| quote_literal(t))
        .collect::<Vec<_>>()
        .join(", ");
    let framework_tables = names(
        &format!(
            "SELECT rel.relname AS name FROM pg_class rel \
             JOIN pg_namespace ns ON ns.oid = rel.relnamespace AND ns.nspname = 'public' \
             WHERE rel.relkind IN ('r', 'p') AND rel.relname IN ({wanted}) \
             ORDER BY rel.relname"
        ),
        &mut conn,
    )?;

    // `PUBLIC_BASE_TABLES` includes foreign tables: introspection reads only `BASE TABLE`, so
    // a foreign table pointing at production would otherwise go unclassified.
    let public_base_tables = names(PUBLIC_BASE_TABLES, &mut conn)?.into_iter().collect();
    let public_materialized_views = names(PUBLIC_MATVIEWS, &mut conn)?.into_iter().collect();
    let trigger_identities = names(TRIGGER_IDENTITIES, &mut conn)?.into_iter().collect();

    let public_columns = pair_set(
        sql_query(PUBLIC_COLUMNS)
            .load(&mut conn)
            .map_err(|e| ScrubError::Sql(e.to_string()))?,
    );

    Ok(DatabaseFacts {
        dialect: Dialect::Postgres,
        rowid_tables: BTreeSet::new(),
        rowid_aliases: BTreeMap::new(),
        foreign_key_columns,
        checked_columns,
        generated_columns,
        unique_columns,
        unique_expression_columns,
        exclusion_columns,
        nulls_not_distinct_columns,
        partitions,
        partition_key_columns,
        rls_tables,
        legacy_inheritance,
        triggered_tables,
        endpoint,
        replication_role,
        delete_triggered_tables,
        materialized_views,
        all_materialized_views,
        unpopulated_views,
        untraceable_view_functions,
        views_reading_by_name,
        other_schemas,
        framework_tables,
        public_columns,
        public_base_tables,
        public_materialized_views,
        trigger_identities,
        foreign_keys,
    })
}
