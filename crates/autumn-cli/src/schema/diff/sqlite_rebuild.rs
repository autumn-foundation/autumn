//! The `SQLite` table rebuild for changes that `ALTER TABLE` cannot make.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use autumn_schema_core::{Backend, ColumnType, ForeignKey, ForeignKeyAction, IdKind, Index, Table};

use super::compute::{column_types_equivalent, index_depends_on_column};
use super::emit::{SchemaContext, change_table_name, fk_type_change_columns};
use super::render::{index_sql, render_create_table_body, single_pk_column};
use super::{EmitError, SchemaChange};

/// Which leg a `SQLite` rebuild renders — governs the target shape and the leading
/// marker.
#[derive(Debug, Clone, Copy)]
pub(super) enum RebuildLeg {
    /// Rebuild to the post-migration shape (`ctx.baseline` + diff deltas).
    Up,
    /// Rebuild back to the baseline shape (`ctx.baseline`).
    Down,
}

/// Render the `SQLite` table-recreate block for `table` on the given leg, drawing
/// the target and source shapes from `ctx` and, on the up leg, the plan's own
/// `changes`.
///
/// The block `CREATE`s a `{table}__autumn_new` staging table with the target shape,
/// copies the columns common to both shapes, drops the old table, renames the
/// staging table into place, recreates the target shape's indexes, and validates
/// referential integrity — all wrapped in `PRAGMA foreign_keys` toggles.
///
/// The **up** leg's target shape is the rich baseline table with this table's
/// explicit diff deltas folded in ([`baseline_with_changes_applied`]) — **not** the
/// parser's partial `ctx.desired` table — so any baseline facet the parser cannot
/// see (a non-convention default, a skipped `CHECK`/enum, an association foreign
/// key) survives a rebuild triggered by an unrelated change. The **down** leg
/// targets the baseline shape directly and copies from the actual post-migration
/// shape (`baseline` + this table's diff deltas — the same value the up leg builds
/// as its target), **not** the parser's partial `ctx.desired`, so a
/// retained-but-parser-invisible column is copied back on rollback rather than
/// dropped. Both legs take the decimal precision and scale from `ctx.desired`
/// ([`with_desired_decimal_shapes`]), so the decimal `CHECK` stays.
pub(super) fn emit_sqlite_rebuild(
    table: &str,
    ctx: &SchemaContext,
    changes: &[&SchemaChange],
    leg: RebuildLeg,
) -> Result<String, EmitError> {
    // A real table named `{table}__autumn_new` would be clobbered by the rebuild's
    // CREATE/RENAME, so refuse.
    let staging = format!("{table}__autumn_new");
    if ctx.desired.contains_key(&staging) || ctx.baseline.contains_key(&staging) {
        return Err(EmitError::SqliteRebuildUnsupported {
            table: table.to_owned(),
            kind: "table rebuild",
            reason: format!(
                "staging table name `{staging}` collides with an existing table; \
                 rename the model to free that name"
            ),
        });
    }
    if let Some((child, action)) = rebuild_fires_child_action(table, ctx) {
        return Err(EmitError::SqliteRebuildUnsupported {
            table: table.to_owned(),
            kind: "table rebuild",
            reason: format!(
                "`{child}` references it with ON DELETE {}. The migration runs in a \
                 transaction, where `PRAGMA foreign_keys=OFF` has no effect, so the \
                 rebuild's DROP TABLE would change the rows of `{child}`. Write this \
                 change as a manual migration",
                action.sql()
            ),
        });
    }
    // A missing desired table is an error. Neither leg copies columns from the
    // desired table. The desired table supplies only the decimal precision and
    // scale.
    let desired = ctx
        .desired
        .get(table)
        .ok_or_else(|| missing_rebuild_shape(table, "desired"))?;
    let baseline = ctx
        .baseline
        .get(table)
        .ok_or_else(|| missing_rebuild_shape(table, "baseline"))?;
    let post_migration = baseline_with_changes_applied(baseline, changes, table);
    // #2598: a decimal column that the parser skipped has no desired precision
    // and scale. A `CHECK` from the baseline values can be wrong, and a `TEXT`
    // baseline gives no `CHECK`, so refuse.
    if let Some(column) = post_migration.columns.iter().find(|c| {
        ctx.skipped_decimals
            .contains(&(table.to_owned(), c.name.clone()))
            || (matches!(c.ty, ColumnType::Decimal { .. })
                && !desired.columns.iter().any(|d| d.name == c.name))
    }) {
        return Err(EmitError::SqliteRebuildUnsupported {
            table: table.to_owned(),
            kind: "table rebuild",
            reason: format!(
                "the model does not give the precision and scale of the decimal column \
                 `{}`, so the rebuild cannot write its `CHECK`. Correct the \
                 `#[decimal_shape]` of the field, or write this change as a manual migration",
                column.name
            ),
        });
    }
    let fk_cols = fk_type_change_columns(changes, table);
    match leg {
        // Target: the baseline with this table's deltas applied, so facets the parser cannot
        // see survive. Source: the existing (baseline) table.
        RebuildLeg::Up => {
            let mut new_shape = post_migration;
            let mut added = with_desired_decimal_shapes(&mut new_shape, desired);
            added.extend(decimal_type_changes(changes, table, leg));
            Ok(render_sqlite_rebuild(
                table, &new_shape, baseline, leg, &fk_cols, &added,
            ))
        }
        // Target: the baseline. Source: the post-migration table, not `ctx.desired`, which
        // lacks parser-skipped columns; copying from it would lose their data on rollback.
        RebuildLeg::Down => {
            let mut old_shape = baseline.clone();
            let mut added = with_desired_decimal_shapes(&mut old_shape, desired);
            added.extend(decimal_type_changes(changes, table, leg));
            Ok(render_sqlite_rebuild(
                table,
                &old_shape,
                &post_migration,
                leg,
                &fk_cols,
                &added,
            ))
        }
    }
}

/// A foreign key as SQL, for example `users(id) ON DELETE CASCADE`.
pub(super) fn describe_foreign_key(fk: &ForeignKey) -> String {
    format!("{}({}){}", fk.table, fk.column, fk.action_clauses())
}

/// The first column in `ctx` whose foreign key to `table` deletes or changes
/// rows on delete (`CASCADE`, `SET NULL`, `SET DEFAULT`). A rebuild drops
/// `table`, so it would fire that action. This includes a self-reference: the
/// staging table's rows reference the old table too.
pub(super) fn rebuild_fires_child_action(
    table: &str,
    ctx: &SchemaContext,
) -> Option<(String, ForeignKeyAction)> {
    ctx.baseline
        .values()
        .chain(ctx.desired.values())
        .flat_map(|t| t.columns.iter().map(move |c| (t, c)))
        .find_map(|(t, c)| {
            let fk = c.references.as_ref().filter(|fk| fk.table == table)?;
            match fk.on_delete? {
                ForeignKeyAction::Restrict => None,
                action => Some((format!("{}.{}", t.name, c.name), action)),
            }
        })
}

/// Apply the table's own plan changes to its baseline shape, preserving every
/// baseline facet the diff did not explicitly change (parser-invisible defaults,
/// `CHECK`s, and so on) — the `SQLite` recreate's "new shape" for the up leg.
///
/// The slice-2 parser is deliberately partial (see the module header): it cannot
/// see a non-convention `#[default]`, some `CHECK`/enum facets, or an association
/// foreign key, and this engine has no `DropDefault` / `DropCheck` /
/// `DropForeignKey` variant. Rebuilding the whole table from the raw `ctx.desired`
/// (partial) shape would therefore silently drop any baseline facet the parser
/// could not observe. Folding the explicit diff deltas into the rich baseline
/// clone instead leaves every unchanged baseline facet intact, upholding the
/// engine's "never destroy parser-invisible state" invariant that the Postgres
/// per-change `ALTER` path already honours.
///
/// Only changes whose table is `table` are folded in; anything else (including the
/// non-emittable guard markers) is ignored.
pub(super) fn baseline_with_changes_applied(
    baseline: &Table,
    changes: &[&SchemaChange],
    table: &str,
) -> Table {
    let mut shape = baseline.clone();
    for change in changes {
        if change_table_name(change) != table {
            continue;
        }
        match change {
            SchemaChange::AddColumn { column, .. } => shape.columns.push(column.clone()),
            SchemaChange::DropColumn { column, .. } => {
                shape.columns.retain(|c| c.name != column.name);
                shape.primary_key.retain(|n| n != &column.name);
                // Prune every index on the dropped column, including one that uses it only
                // in its `definition`, so the rebuild never recreates an orphaned index.
                shape
                    .indexes
                    .retain(|i| !index_depends_on_column(i, &column.name, Backend::Sqlite));
            }
            SchemaChange::AlterColumnType { column, to, .. } => {
                if let Some(c) = shape.columns.iter_mut().find(|c| &c.name == column) {
                    c.ty = to.clone();
                }
            }
            SchemaChange::DropNotNull { column, .. } => {
                if let Some(c) = shape.columns.iter_mut().find(|c| &c.name == column) {
                    c.nullable = true;
                }
            }
            SchemaChange::SetNotNull { column, .. } => {
                if let Some(c) = shape.columns.iter_mut().find(|c| &c.name == column) {
                    c.nullable = false;
                }
            }
            SchemaChange::SetDefault { column, to, .. } => {
                if let Some(c) = shape.columns.iter_mut().find(|c| &c.name == column) {
                    c.default = Some(to.clone());
                }
            }
            SchemaChange::AddCheck { check, .. } => shape.checks.push(check.clone()),
            SchemaChange::AddForeignKey {
                column,
                foreign_key,
                ..
            } => {
                if let Some(c) = shape.columns.iter_mut().find(|c| &c.name == column) {
                    c.references = Some(foreign_key.clone());
                }
            }
            SchemaChange::AddIndex { index, .. } => shape.indexes.push(index.clone()),
            SchemaChange::DropIndex { index, .. } => {
                shape.indexes.retain(|i| i.name != index.name);
            }
            _ => {}
        }
    }
    shape
}

/// Copy the desired decimal precision and scale into a `SQLite` rebuild table,
/// for each baseline column that lost its decimal type (issue #2598).
///
/// The renderer builds the decimal `CHECK` from the precision and scale.
/// `--dev-url` and `schema pull` read a decimal column as `TEXT`. Without this
/// function, a rebuild removes the `CHECK`. A baseline decimal keeps its
/// precision and scale: a different value is a type change in the plan. A
/// column with a different storage class keeps its baseline type: that is a
/// real type change too.
///
/// Returns the names of the columns it changes. The rebuild writes a new
/// `CHECK` for each of them.
pub(super) fn with_desired_decimal_shapes(shape: &mut Table, desired: &Table) -> Vec<String> {
    let mut changed = Vec::new();
    for column in &mut shape.columns {
        if let Some(want) = desired.columns.iter().find(|c| c.name == column.name)
            && matches!(want.ty, ColumnType::Decimal { .. })
            && !matches!(column.ty, ColumnType::Decimal { .. })
            && column_types_equivalent(&column.ty, &want.ty, Backend::Sqlite)
        {
            column.ty = want.ty.clone();
            changed.push(column.name.clone());
        }
    }
    changed
}

/// The columns of `table` with a type change to a decimal in the `leg` target:
/// `to` for the up leg, `from` for the down leg (issue #2598). The rebuild
/// writes a new decimal `CHECK` for each.
pub(super) fn decimal_type_changes(
    changes: &[&SchemaChange],
    table: &str,
    leg: RebuildLeg,
) -> Vec<String> {
    changes
        .iter()
        .filter_map(|change| match change {
            SchemaChange::AlterColumnType {
                table: t,
                column,
                from,
                to,
            } if t == table
                && matches!(
                    if matches!(leg, RebuildLeg::Up) {
                        to
                    } else {
                        from
                    },
                    ColumnType::Decimal { .. }
                ) =>
            {
                Some(column.clone())
            }
            _ => None,
        })
        .collect()
}

/// The [`EmitError::SqliteRebuildUnsupported`] for a rebuild whose `which`
/// (`"desired"` / `"baseline"`) table shape is absent from the context.
pub(super) fn missing_rebuild_shape(table: &str, which: &'static str) -> EmitError {
    EmitError::SqliteRebuildUnsupported {
        table: table.to_owned(),
        kind: "table rebuild",
        reason: format!(
            "the {which} table shape is unavailable — call \
             emit_up_sql_with_context / emit_down_sql_with_context with a \
             SchemaContext populated from the desired and baseline tables"
        ),
    }
}

/// Render the recreate block: staging `CREATE`, `INSERT .. SELECT` of the columns
/// common to both shapes (in `new_shape` order), `DROP`, `RENAME`, index recreate,
/// and the integrity check. `leg` only prepends the down-leg irreversibility marker.
pub(super) fn render_sqlite_rebuild(
    table: &str,
    new_shape: &Table,
    source_shape: &Table,
    leg: RebuildLeg,
    fk_type_change_cols: &[String],
    new_decimal_checks: &[String],
) -> String {
    let new_table = format!("{table}__autumn_new");
    let source_cols: BTreeSet<&str> = source_shape
        .columns
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    let common: Vec<&str> = new_shape
        .columns
        .iter()
        .map(|c| c.name.as_str())
        .filter(|n| source_cols.contains(n))
        .collect();
    let col_list = common.join(", ");

    let mut out = String::new();
    if matches!(leg, RebuildLeg::Down) {
        let _ = writeln!(
            out,
            "-- irreversible: a SQLite table rebuild rolled back to the prior shape may not restore data lost by a narrowing type change or dropped column"
        );
    }
    let _ = writeln!(
        out,
        "-- autumn: SQLite table rebuild for `{table}` — ALTER-family changes require a full table recreate."
    );
    let _ = writeln!(
        out,
        "-- Transaction semantics: this migration must run inside a single transaction (diesel wraps each"
    );
    let _ = writeln!(
        out,
        "-- migration in one). NOTE: `PRAGMA foreign_keys` is a no-op inside a transaction, so the harness"
    );
    let _ = writeln!(
        out,
        "-- must ensure foreign-key enforcement is disabled around the migration."
    );
    let _ = writeln!(
        out,
        "-- autumn-safety: this recreate copies columns and re-creates indexes only. DROP TABLE drops the table's TRIGGERS (not restored here); VIEWS that reference the table are not dropped and may be left dangling or block the rename — re-create triggers and repair dependent views in a manual migration."
    );
    let _ = writeln!(
        out,
        "-- autumn-safety: `PRAGMA foreign_key_check` below only REPORTS violation rows (it does not raise); the recreate copies existing values verbatim and introduces no new orphans, but the migration runner must inspect the pragma's output to treat any pre-existing orphan as an error."
    );
    push_rebuild_advisories(&mut out, fk_type_change_cols, new_decimal_checks);
    // Preserve the AUTOINCREMENT high-water mark when both the source and target single PK
    // are `BigSerial`: `DROP TABLE` discards the `sqlite_sequence` row, and a later insert
    // could reuse a deleted id.
    //
    // The source must be AUTOINCREMENT too: SQLite creates `sqlite_sequence` lazily, so on a
    // database with no AUTOINCREMENT table yet the capture SELECT would fail.
    let preserve_seq = matches!(single_pk_column(source_shape), Some((_, IdKind::BigSerial)))
        && matches!(single_pk_column(new_shape), Some((_, IdKind::BigSerial)));

    let _ = writeln!(out, "PRAGMA foreign_keys=OFF;");
    if preserve_seq {
        let _ = writeln!(
            out,
            "-- preserve the AUTOINCREMENT high-water mark so IDs issued-then-deleted are never reused"
        );
        let _ = writeln!(
            out,
            "CREATE TEMP TABLE _autumn_seq_{table} AS SELECT seq FROM sqlite_sequence WHERE name = '{table}';"
        );
    }
    out.push_str(&render_create_table_body(
        &new_table,
        new_shape,
        Backend::Sqlite,
    ));
    let _ = writeln!(out, "INSERT INTO {new_table} ({col_list})");
    let _ = writeln!(out, "    SELECT {col_list} FROM {table};");
    let _ = writeln!(out, "DROP TABLE {table};");
    // With `legacy_alter_table=OFF` (the default), `RENAME` rewrites dependent views and
    // aborts because the dropped table no longer resolves. The emitter cannot see views, so
    // it always sets the pragma. Unlike `foreign_keys`, it works inside a transaction
    // (see `sqlite_rebuild_survives_dependent_view`).
    let _ = writeln!(out, "PRAGMA legacy_alter_table=ON;");
    let _ = writeln!(out, "ALTER TABLE {new_table} RENAME TO {table};");
    let _ = writeln!(out, "PRAGMA legacy_alter_table=OFF;");
    let mut indexes: Vec<&Index> = new_shape.indexes.iter().collect();
    indexes.sort_by(|a, b| a.name.cmp(&b.name));
    for index in indexes {
        let _ = writeln!(out, "{}", index_sql(table, index));
    }
    if preserve_seq {
        let _ = writeln!(
            out,
            "UPDATE sqlite_sequence SET seq = (SELECT seq FROM _autumn_seq_{table})\n    WHERE name = '{table}' AND (SELECT seq FROM _autumn_seq_{table}) IS NOT NULL;"
        );
        let _ = writeln!(
            out,
            "INSERT INTO sqlite_sequence (name, seq)\n    SELECT '{table}', (SELECT seq FROM _autumn_seq_{table})\n    WHERE (SELECT seq FROM _autumn_seq_{table}) IS NOT NULL\n      AND NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = '{table}');"
        );
        let _ = writeln!(out, "DROP TABLE _autumn_seq_{table};");
    }
    let _ = writeln!(out, "PRAGMA foreign_key_check;");
    let _ = writeln!(out, "PRAGMA foreign_keys=ON;");
    out
}

/// Write the optional `-- autumn-safety:` lines of a `SQLite` rebuild.
pub(super) fn push_rebuild_advisories(
    out: &mut String,
    fk_type_change_cols: &[String],
    new_decimal_checks: &[String],
) {
    // SQLite does not check that an FK column's new type still matches the referenced key.
    if !fk_type_change_cols.is_empty() {
        let cols = fk_type_change_cols.join(", ");
        let _ = writeln!(
            out,
            "-- autumn-safety: foreign-key column(s) {cols} have their type changed by this recreate; SQLite does not enforce that they still match the referenced key's type, so ensure the referenced column stays type-compatible (Postgres rejects this change outright, which is why it is emitted only for SQLite)."
        );
    }
    // #2598: the table can have rows that a new decimal `CHECK` rejects.
    if !new_decimal_checks.is_empty() {
        let cols = new_decimal_checks.join(", ");
        let _ = writeln!(
            out,
            "-- autumn-safety: this recreate writes a new decimal CHECK for column(s) {cols}. If a row does not agree with the CHECK, the copy fails. Correct the rows first."
        );
    }
}

/// Join statement groups with a blank line and a trailing newline (empty for an
/// empty plan).
pub(super) fn join_groups(groups: &[String]) -> String {
    if groups.is_empty() {
        return String::new();
    }
    let mut out = groups.join("\n\n");
    out.push('\n');
    out
}
