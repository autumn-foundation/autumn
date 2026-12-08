//! Emit the up and down SQL for a plan.

use std::collections::{BTreeMap, BTreeSet};

use autumn_schema_core::{Backend, ColumnType, Index, Table};

use crate::schema::parse::ParsedSchema;

use super::compute::index_depends_on_column;
use super::order::{is_rename, up_ordered};
use super::render::{bare_name, emit_change_down, emit_change_up, index_sql};
use super::sqlite_rebuild::{RebuildLeg, emit_sqlite_rebuild, join_groups};
use super::{EmitError, MigrationPlan, SchemaChange};

/// Full desired + baseline table shapes, keyed by table name.
///
/// The `SQLite` table-recreate path needs a table's complete shape (all columns,
/// PK, checks, indexes), which the per-change [`SchemaChange`] deltas don't carry,
/// so the schema-aware [`emit_up_sql_with_context`] / [`emit_down_sql_with_context`]
/// entry points thread it in. Postgres never rebuilds and so ignores it.
#[derive(Debug, Clone, Default)]
pub struct SchemaContext {
    /// Desired (post-migration) tables, by name — the "new shape" for an up rebuild.
    pub desired: BTreeMap<String, Table>,
    /// Baseline (pre-migration) tables, by name — the "new shape" for a down rebuild.
    pub baseline: BTreeMap<String, Table>,
    /// `(table, column)` of each decimal column that the parser skipped (a bad
    /// `#[decimal_shape]`, issue #2598). A `SQLite` rebuild of its table refuses.
    pub skipped_decimals: BTreeSet<(String, String)>,
}

impl SchemaContext {
    /// Build a context from the desired + baseline table lists (as passed to
    /// [`diff_schema`]).
    ///
    /// [`diff_schema`]: super::compute::diff_schema
    #[must_use]
    pub fn from_tables(desired: &[Table], baseline: &[Table]) -> Self {
        Self {
            desired: desired
                .iter()
                .map(|t| (t.name.clone(), t.clone()))
                .collect(),
            baseline: baseline
                .iter()
                .map(|t| (t.name.clone(), t.clone()))
                .collect(),
            skipped_decimals: BTreeSet::new(),
        }
    }

    /// Record the decimal columns that the parser skipped in `desired` (issue
    /// #2598). The rebuild cannot write their `CHECK`.
    #[must_use]
    pub fn with_skipped_decimals(mut self, desired: &ParsedSchema) -> Self {
        self.skipped_decimals = desired
            .diagnostics
            .iter()
            .filter(|d| {
                matches!(
                    ColumnType::from_rust_type(&d.rust_type),
                    Some(ColumnType::Decimal { .. })
                )
            })
            .map(|d| (d.table.clone(), d.field.clone()))
            .collect();
        self
    }
}

/// Render the plan's forward SQL without a schema context.
///
/// Sufficient for Postgres and the portable `SQLite` subset. If the plan needs a
/// `SQLite` table rebuild, prefer [`emit_up_sql_with_context`].
///
/// # Errors
///
/// Returns [`EmitError::SqliteRebuildUnsupported`] when a `SQLite` `ALTER`-family
/// change needs a table rebuild but no shape context was supplied, or
/// [`EmitError::CyclicTableDependencies`] on an unorderable new-table FK cycle.
// Public API without a context; within this crate only the tests call it.
#[allow(dead_code)]
pub fn emit_up_sql(plan: &MigrationPlan) -> Result<String, EmitError> {
    emit_up_sql_with_context(plan, &SchemaContext::default())
}

/// Render the plan's reverse SQL without a schema context.
///
/// # Errors
///
/// See [`emit_up_sql`].
#[allow(dead_code)]
pub fn emit_down_sql(plan: &MigrationPlan) -> Result<String, EmitError> {
    emit_down_sql_with_context(plan, &SchemaContext::default())
}

/// Render the plan's forward SQL, using `ctx` for any `SQLite` table rebuild.
///
/// Postgres emits the per-change `ALTER`-family statements directly; `SQLite`
/// coalesces every `ALTER`-family change on a table into a single table-recreate
/// block built from `ctx.desired`.
///
/// # Errors
///
/// Returns [`EmitError::SqliteRebuildUnsupported`] when a rebuild is required but
/// the table's desired/baseline shape is missing from `ctx`, or
/// [`EmitError::CyclicTableDependencies`] on an unorderable new-table FK cycle.
pub fn emit_up_sql_with_context(
    plan: &MigrationPlan,
    ctx: &SchemaContext,
) -> Result<String, EmitError> {
    match plan.backend {
        Backend::Postgres => emit_up_sql_pg(plan),
        Backend::Sqlite => emit_up_sql_sqlite(plan, ctx),
    }
}

/// Render the plan's reverse SQL, using `ctx` for any `SQLite` table rebuild.
///
/// # Errors
///
/// See [`emit_up_sql_with_context`].
pub fn emit_down_sql_with_context(
    plan: &MigrationPlan,
    ctx: &SchemaContext,
) -> Result<String, EmitError> {
    match plan.backend {
        Backend::Postgres => emit_down_sql_pg(plan, ctx),
        Backend::Sqlite => emit_down_sql_sqlite(plan, ctx),
    }
}

/// The Postgres forward path: one statement group per change, canonical up-order,
/// groups blank-line separated. Unchanged from the pg-first slice.
pub(super) fn emit_up_sql_pg(plan: &MigrationPlan) -> Result<String, EmitError> {
    let ordered = up_ordered(&plan.changes)?;
    let mut groups = create_schema_statements(&ordered);
    for change in ordered {
        let sql = emit_change_up(change, plan.backend)?;
        let sql = sql.trim_end();
        if !sql.is_empty() {
            groups.push(sql.to_owned());
        }
    }
    Ok(join_groups(&groups))
}

/// One `CREATE SCHEMA IF NOT EXISTS` per schema that a new table uses, in first-use order.
pub(super) fn create_schema_statements(ordered: &[&SchemaChange]) -> Vec<String> {
    let mut seen: Vec<&str> = Vec::new();
    for change in ordered {
        if let SchemaChange::CreateTable(t) = change
            && let Some(schema) = t.schema.as_deref()
            && !seen.contains(&schema)
        {
            seen.push(schema);
        }
    }
    seen.into_iter()
        .map(|s| format!("CREATE SCHEMA IF NOT EXISTS {s};"))
        .collect()
}

/// The Postgres reverse path: changes reversed and individually inverted, with
/// `-- irreversible:` markers where data cannot round-trip.
///
/// A `DropColumn` on a column covered by a RETAINED (`definition`-carrying)
/// baseline index — the expression/partial/constraint-owned indexes `schema pull`
/// preserves and the model diff never `DropIndex`'s — cascade-drops that index in
/// Postgres along with the column (the up path is a bare `ALTER TABLE … DROP
/// COLUMN`, never a failing `DROP INDEX` on a constraint-backed index). So after
/// re-adding the column the down path must recreate each such index from its
/// verbatim `definition`, else rollback silently loses the uniqueness/index. This
/// needs the baseline shapes carried in `ctx`; ordinary model-managed indexes are
/// restored via their own `DropIndex → AddIndex` inversion and are skipped here.
///
/// Recreation is **delayed and deduped**: a retained index can depend on more than
/// one dropped column (e.g. a partial index
/// `... ON t (lower(email)) WHERE tenant_id IS NOT NULL` when the model drops BOTH
/// `email` and `tenant_id`). Recreating it inline after re-adding only the *first*
/// dependent column would (a) fail — the other dependent column is still absent, so
/// Postgres rejects the `CREATE INDEX` — and (b) re-emit the same `CREATE INDEX`
/// again for the second column. So the down path first emits ALL the column
/// re-adds (and every other reversed change), then recreates each cascade-dropped
/// retained index EXACTLY ONCE, keyed by `(table, index name)`, after all of its
/// dropped columns have been restored.
pub(super) fn emit_down_sql_pg(
    plan: &MigrationPlan,
    ctx: &SchemaContext,
) -> Result<String, EmitError> {
    let mut ordered = up_ordered(&plan.changes)?;
    ordered.reverse();
    let mut groups = Vec::new();
    // Columns this migration drops, per table: a retained index is recreated only after all
    // of its dropped columns are back.
    let mut dropped_by_table: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    // The reversed renames run last, after the retained-index recreations below:
    // those use the new (renamed) names.
    let mut renames = Vec::new();
    for change in ordered {
        let sql = emit_change_down(change, plan.backend)?;
        let sql = sql.trim_end();
        if !sql.is_empty() {
            if is_rename(change) {
                renames.push(sql.to_owned());
            } else {
                groups.push(sql.to_owned());
            }
        }
        if let SchemaChange::DropColumn { table, column } = change {
            dropped_by_table
                .entry(table.clone())
                .or_default()
                .insert(column.name.clone());
        }
    }
    // All column re-adds are emitted; recreate each cascade-dropped retained index once.
    for (table, dropped) in &dropped_by_table {
        for idx in retained_indexes_depending_on_any(ctx, table, dropped) {
            groups.push(index_sql(table, idx).trim_end().to_owned());
        }
    }
    groups.extend(renames);
    Ok(join_groups(&groups))
}

/// The RETAINED (`definition`-carrying) baseline indexes of `table` whose
/// dependent-column set intersects `dropped_columns` — the
/// expression/partial/constraint-owned indexes Postgres cascade-drops when ANY of
/// those columns is dropped and that carry no `DropIndex` in the plan, so the down
/// migration must recreate them verbatim. Each qualifying index appears once (the
/// baseline lists each index once), so a retained index depending on two dropped
/// columns is returned — and thus recreated — exactly once. Returns empty when the
/// table is absent from `ctx.baseline` (e.g. context-free emit).
pub(super) fn retained_indexes_depending_on_any<'a>(
    ctx: &'a SchemaContext,
    table: &str,
    dropped_columns: &BTreeSet<String>,
) -> Vec<&'a Index> {
    // `table` may be `schema.table`; the context is keyed by bare name.
    ctx.baseline
        .get(bare_name(table))
        .map_or_else(Vec::new, |t| {
            t.indexes
                .iter()
                .filter(|i| {
                    i.definition.is_some()
                        && dropped_columns
                            .iter()
                            // Postgres-only rollback path: exact `columns` membership.
                            .any(|c| index_depends_on_column(i, c, Backend::Postgres))
                })
                .collect()
        })
}

/// The change kinds whose `SQLite` realisation is a full table recreate: the
/// `ALTER`-family Postgres would express as `ALTER COLUMN` / `ADD CHECK` /
/// `ADD CONSTRAINT`, none of which `SQLite` supports.
pub(super) fn sqlite_rebuild_tables(changes: &[SchemaChange]) -> BTreeSet<String> {
    changes
        .iter()
        .filter_map(|c| match c {
            SchemaChange::AlterColumnType { table, .. }
            | SchemaChange::DropNotNull { table, .. }
            | SchemaChange::SetDefault { table, .. }
            | SchemaChange::AddCheck { table, .. }
            | SchemaChange::AddForeignKey { table, .. } => Some(table.clone()),
            _ => None,
        })
        .collect()
}

/// The sorted, de-duplicated column names of every
/// [`SchemaChange::AlterColumnTypeBlockedByFk`] marker in `changes` that targets
/// `table`. Non-empty only when this table's `SQLite` rebuild is (partly) driven
/// by an FK-bound type change — the trigger for the FK type-consistency advisory.
pub(super) fn fk_type_change_columns(changes: &[&SchemaChange], table: &str) -> Vec<String> {
    changes
        .iter()
        .filter_map(|c| match c {
            SchemaChange::AlterColumnTypeBlockedByFk { table: t, column } if t == table => {
                Some(column.clone())
            }
            _ => None,
        })
        .collect::<BTreeSet<String>>()
        .into_iter()
        .collect()
}

/// The table a change targets, for rebuild-membership tests.
pub(super) const fn change_table_name(change: &SchemaChange) -> &str {
    match change {
        SchemaChange::CreateTable(t) | SchemaChange::DropTable(t) => t.name.as_str(),
        SchemaChange::RenameTable { to, .. } => to.as_str(),
        SchemaChange::RenameColumn { table, .. }
        | SchemaChange::RenameIndex { table, .. }
        | SchemaChange::RenameConflict { table, .. }
        | SchemaChange::TableSchemaConflict { table, .. }
        | SchemaChange::AddColumn { table, .. }
        | SchemaChange::DropColumn { table, .. }
        | SchemaChange::AlterColumnType { table, .. }
        | SchemaChange::SetNotNull { table, .. }
        | SchemaChange::DropNotNull { table, .. }
        | SchemaChange::SetDefault { table, .. }
        | SchemaChange::AddForeignKey { table, .. }
        | SchemaChange::AddIndex { table, .. }
        | SchemaChange::DropIndex { table, .. }
        | SchemaChange::AddCheck { table, .. }
        | SchemaChange::PrimaryKeyChange { table }
        | SchemaChange::ForeignKeyChange { table, .. }
        | SchemaChange::IdentityChange { table, .. }
        | SchemaChange::DropTableBlockedByInboundFk { table, .. }
        | SchemaChange::AlterColumnTypeBlockedByFk { table, .. }
        | SchemaChange::AddForeignKeyToExistingColumn { table, .. }
        | SchemaChange::CreateTableBlockedBySkippedField { table, .. } => table.as_str(),
    }
}

/// The `SQLite` forward path. Every `ALTER`-family change on a table is coalesced
/// into a single table-recreate block (emitted once, at the first change touching
/// that table); all of that table's other changes are folded into the recreate,
/// which already targets its full desired shape. Non-rebuild tables emit through
/// the portable per-change path unchanged.
pub(super) fn emit_up_sql_sqlite(
    plan: &MigrationPlan,
    ctx: &SchemaContext,
) -> Result<String, EmitError> {
    let ordered = up_ordered(&plan.changes)?;
    let rebuild = sqlite_rebuild_tables(&plan.changes);
    let mut emitted: BTreeSet<String> = BTreeSet::new();
    let mut groups = Vec::new();
    for change in &ordered {
        let table = change_table_name(change);
        // A rename runs as its own statement, before (up) or after (down) any
        // rebuild: the rebuild copies columns by their new names.
        if rebuild.contains(table) && !is_rename(change) {
            if emitted.insert(table.to_owned()) {
                let block = emit_sqlite_rebuild(table, ctx, &ordered, RebuildLeg::Up)?;
                let block = block.trim_end();
                if !block.is_empty() {
                    groups.push(block.to_owned());
                }
            }
            continue;
        }
        let sql = emit_change_up(change, plan.backend)?;
        let sql = sql.trim_end();
        if !sql.is_empty() {
            groups.push(sql.to_owned());
        }
    }
    Ok(join_groups(&groups))
}

/// The `SQLite` reverse path: the mirror of [`emit_up_sql_sqlite`], with each
/// rebuild block rolled back to the table's baseline shape.
pub(super) fn emit_down_sql_sqlite(
    plan: &MigrationPlan,
    ctx: &SchemaContext,
) -> Result<String, EmitError> {
    let mut ordered = up_ordered(&plan.changes)?;
    ordered.reverse();
    let rebuild = sqlite_rebuild_tables(&plan.changes);
    let mut emitted: BTreeSet<String> = BTreeSet::new();
    let mut groups = Vec::new();
    for change in &ordered {
        let table = change_table_name(change);
        // A rename runs as its own statement, before (up) or after (down) any
        // rebuild: the rebuild copies columns by their new names.
        if rebuild.contains(table) && !is_rename(change) {
            if emitted.insert(table.to_owned()) {
                let block = emit_sqlite_rebuild(table, ctx, &ordered, RebuildLeg::Down)?;
                let block = block.trim_end();
                if !block.is_empty() {
                    groups.push(block.to_owned());
                }
            }
            continue;
        }
        let sql = emit_change_down(change, plan.backend)?;
        let sql = sql.trim_end();
        if !sql.is_empty() {
            groups.push(sql.to_owned());
        }
    }
    Ok(join_groups(&groups))
}
