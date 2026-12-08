//! Render one change, table, column or index as SQL.

use std::fmt::Write as _;

use autumn_schema_core::{
    Backend, Column, ColumnDefault, ColumnType, IdKind, Index, SerialKind, Table,
};

use super::compute::full_unique_key_columns;
use super::guard::bounded_pg_identifier;
use super::{EmitError, SchemaChange};

/// Render a single change's forward SQL.
pub(super) fn emit_change_up(change: &SchemaChange, backend: Backend) -> Result<String, EmitError> {
    match change {
        SchemaChange::RenameTable { from, to } => {
            Ok(format!("ALTER TABLE {from} RENAME TO {to};\n"))
        }
        SchemaChange::RenameColumn { table, from, to } => Ok(format!(
            "ALTER TABLE {table} RENAME COLUMN {from} TO {to};\n"
        )),
        SchemaChange::RenameIndex { table, from, index } => {
            Ok(emit_rename_index(table, from, index, backend))
        }
        SchemaChange::CreateTable(table) => Ok(emit_create_table(table, backend)),
        SchemaChange::DropTable(table) => Ok(format!(
            "-- autumn-safety: this DROP TABLE is not checked against generated \
             #[belongs_to(...)] association foreign keys, which the offline snapshot cannot see; \
             if a retained table has an invisible association FK to `{0}`, this will fail to apply \
             -- verify with schema introspection or drop the FK manually first\n\
             DROP TABLE {1};\n",
            table.name,
            table.qualified_name()
        )),
        SchemaChange::AddColumn { table, column } => emit_add_column(table, column, backend),
        SchemaChange::DropColumn { table, column } => Ok(format!(
            "ALTER TABLE {table} DROP COLUMN {};\n",
            column.name
        )),
        SchemaChange::AlterColumnType {
            table, column, to, ..
        } => {
            require_pg(backend, "AlterColumnType")?;
            Ok(format!(
                "ALTER TABLE {table} ALTER COLUMN {column} TYPE {};\n",
                to.sql_type(backend)
            ))
        }
        SchemaChange::SetNotNull { table, column } => {
            require_pg(backend, "SetNotNull")?;
            Ok(format!(
                "-- autumn-safety: potentially-blocking -- existing NULLs must be backfilled first\n\
                 ALTER TABLE {table} ALTER COLUMN {column} SET NOT NULL;\n"
            ))
        }
        SchemaChange::DropNotNull { table, column } => {
            require_pg(backend, "DropNotNull")?;
            Ok(format!(
                "ALTER TABLE {table} ALTER COLUMN {column} DROP NOT NULL;\n"
            ))
        }
        SchemaChange::SetDefault {
            table, column, to, ..
        } => {
            require_pg(backend, "SetDefault")?;
            Ok(format!(
                "ALTER TABLE {table} ALTER COLUMN {column} SET DEFAULT {};\n",
                default_sql(to, backend)
            ))
        }
        SchemaChange::AddIndex { table, index } => Ok(format!("{}\n", index_sql(table, index))),
        SchemaChange::DropIndex { table, index } => {
            Ok(format!("DROP INDEX {};\n", index_ref(table, &index.name)))
        }
        SchemaChange::AddCheck { table, check } => {
            require_pg(backend, "AddCheck")?;
            Ok(check.name.as_ref().map_or_else(
                || format!("ALTER TABLE {table} ADD CHECK ({});\n", check.expression),
                |name| {
                    format!(
                        "ALTER TABLE {table} ADD CONSTRAINT {name} CHECK ({});\n",
                        check.expression
                    )
                },
            ))
        }
        SchemaChange::AddForeignKey {
            table,
            column,
            foreign_key,
        } => {
            require_pg(backend, "AddForeignKey")?;
            let constraint = fk_constraint_name(table, column);
            Ok(format!(
                "ALTER TABLE {table} ADD CONSTRAINT {constraint} \
                 FOREIGN KEY ({column}) REFERENCES {}({}){};\n",
                foreign_key.table,
                foreign_key.column,
                foreign_key.action_clauses()
            ))
        }
        // Non-emittable markers: the guard refuses them first. Render nothing, never panic.
        SchemaChange::RenameConflict { .. }
        | SchemaChange::TableSchemaConflict { .. }
        | SchemaChange::PrimaryKeyChange { .. }
        | SchemaChange::ForeignKeyChange { .. }
        | SchemaChange::IdentityChange { .. }
        | SchemaChange::DropTableBlockedByInboundFk { .. }
        | SchemaChange::AlterColumnTypeBlockedByFk { .. }
        | SchemaChange::AddForeignKeyToExistingColumn { .. }
        | SchemaChange::CreateTableBlockedBySkippedField { .. } => Ok(String::new()),
    }
}

/// Undo `ALTER TABLE from RENAME TO to`. `from` may carry the schema; `to` is
/// bare, so the new table is found in the same schema.
pub(super) fn rename_table_down(from: &str, to: &str) -> String {
    format!(
        "ALTER TABLE {} RENAME TO {};\n",
        index_ref(from, to),
        bare_name(from)
    )
}

/// Render a single change's reverse SQL, with an `-- irreversible:` / `-- manual:`
/// marker where the round-trip is not clean.
pub(super) fn emit_change_down(
    change: &SchemaChange,
    backend: Backend,
) -> Result<String, EmitError> {
    match change {
        SchemaChange::RenameTable { from, to } => Ok(rename_table_down(from, to)),
        SchemaChange::RenameColumn { table, from, to } => Ok(format!(
            "ALTER TABLE {table} RENAME COLUMN {to} TO {from};\n"
        )),
        SchemaChange::RenameIndex { table, from, index } => {
            let old = crate::schema::rename::renamed_index(index, from).unwrap_or_else(|| {
                let mut old = index.clone();
                old.name.clone_from(from);
                old
            });
            Ok(emit_rename_index(table, &index.name, &old, backend))
        }
        SchemaChange::CreateTable(table) => Ok(format!("DROP TABLE {};\n", table.qualified_name())),
        SchemaChange::DropTable(table) => {
            let recreate = emit_create_table(table, backend);
            Ok(format!(
                "-- irreversible: table data dropped by this migration cannot be restored\n\
                 {recreate}"
            ))
        }
        SchemaChange::AddColumn { table, column } => Ok(format!(
            "ALTER TABLE {table} DROP COLUMN {};\n",
            column.name
        )),
        SchemaChange::DropColumn { table, column } => {
            let readd = emit_add_column(table, column, backend)?;
            Ok(format!(
                "-- irreversible: column data dropped by this migration cannot be restored\n\
                 {readd}"
            ))
        }
        SchemaChange::AlterColumnType {
            table,
            column,
            from,
            ..
        } => {
            require_pg(backend, "AlterColumnType")?;
            Ok(format!(
                "-- irreversible: a narrowing type change may have lost data; review before rolling back\n\
                 ALTER TABLE {table} ALTER COLUMN {column} TYPE {};\n",
                from.sql_type(backend)
            ))
        }
        SchemaChange::SetNotNull { table, column } => {
            require_pg(backend, "SetNotNull")?;
            Ok(format!(
                "ALTER TABLE {table} ALTER COLUMN {column} DROP NOT NULL;\n"
            ))
        }
        SchemaChange::DropNotNull { table, column } => {
            require_pg(backend, "DropNotNull")?;
            Ok(format!(
                "-- potentially-blocking: rolling back re-adds NOT NULL; existing NULL rows will block it\n\
                 ALTER TABLE {table} ALTER COLUMN {column} SET NOT NULL;\n"
            ))
        }
        SchemaChange::SetDefault {
            table,
            column,
            from,
            ..
        } => {
            require_pg(backend, "SetDefault")?;
            Ok(from.as_ref().map_or_else(
                || format!("ALTER TABLE {table} ALTER COLUMN {column} DROP DEFAULT;\n"),
                |d| {
                    format!(
                        "ALTER TABLE {table} ALTER COLUMN {column} SET DEFAULT {};\n",
                        default_sql(d, backend)
                    )
                },
            ))
        }
        SchemaChange::AddIndex { table, index } => {
            Ok(format!("DROP INDEX {};\n", index_ref(table, &index.name)))
        }
        SchemaChange::DropIndex { table, index } => Ok(format!("{}\n", index_sql(table, index))),
        SchemaChange::AddCheck { table, check } => Ok(check.name.as_ref().map_or_else(
            || "-- manual: unnamed CHECK cannot be auto-dropped\n".to_owned(),
            |name| format!("ALTER TABLE {table} DROP CONSTRAINT {name};\n"),
        )),
        SchemaChange::AddForeignKey { table, column, .. } => {
            let constraint = fk_constraint_name(table, column);
            Ok(format!(
                "ALTER TABLE {table} DROP CONSTRAINT {constraint};\n"
            ))
        }
        SchemaChange::RenameConflict { .. }
        | SchemaChange::TableSchemaConflict { .. }
        | SchemaChange::PrimaryKeyChange { .. }
        | SchemaChange::ForeignKeyChange { .. }
        | SchemaChange::IdentityChange { .. }
        | SchemaChange::DropTableBlockedByInboundFk { .. }
        | SchemaChange::AlterColumnTypeBlockedByFk { .. }
        | SchemaChange::AddForeignKeyToExistingColumn { .. }
        | SchemaChange::CreateTableBlockedBySkippedField { .. } => Ok(String::new()),
    }
}

/// Guard the pg-only `ALTER`-family renderers: `SQLite` needs slice 5's
/// table-rebuild, so it is an explicit unsupported error here.
pub(super) const fn require_pg(backend: Backend, kind: &'static str) -> Result<(), EmitError> {
    match backend {
        Backend::Postgres => Ok(()),
        Backend::Sqlite => Err(EmitError::UnsupportedOnBackend { kind, backend }),
    }
}

/// Rename index `from` to `index.name`. Postgres uses `ALTER INDEX`. `SQLite`
/// has no index rename, so it drops the index and creates it again. The data
/// already satisfies the index, so this is safe.
pub(super) fn emit_rename_index(
    table: &str,
    from: &str,
    index: &Index,
    backend: Backend,
) -> String {
    match backend {
        Backend::Postgres => format!(
            "ALTER INDEX {} RENAME TO {};\n",
            index_ref(table, from),
            index.name
        ),
        Backend::Sqlite => format!("DROP INDEX {from};\n{}\n", index_sql(table, index)),
    }
}

/// Render a `CREATE TABLE` (reconstructing a single int/uuid PK via
/// [`IdKind::pk_sql`] so `BIGSERIAL` / `gen_random_uuid()` are not lost), followed
/// by one `CREATE [UNIQUE] INDEX` per index (name-sorted).
///
/// A `CREATE TABLE` is always renderable (the portable `SQLite` subset covers it),
/// so this is infallible.
pub(super) fn emit_create_table(table: &Table, backend: Backend) -> String {
    let qualified = table.qualified_name();
    let mut out = render_create_table_body(&qualified, table, backend);

    // Indexes, name-sorted for determinism.
    let mut indexes: Vec<&Index> = table.indexes.iter().collect();
    indexes.sort_by(|a, b| a.name.cmp(&b.name));
    for index in indexes {
        let _ = writeln!(out, "{}", index_sql(&qualified, index));
    }
    out
}

/// Render just the `CREATE TABLE {name} (…columns/PK/checks…);` statement (no index
/// `CREATE`s) for `table`'s shape, under an arbitrary `name`.
///
/// Split out of [`emit_create_table`] so the `SQLite` table-rebuild path can emit
/// the `{table}__autumn_new` staging table (whose indexes are recreated separately,
/// after the rename). [`emit_create_table`] recomposes this body plus its indexes,
/// so its output is unchanged.
pub(super) fn render_create_table_body(name: &str, table: &Table, backend: Backend) -> String {
    let single_pk = single_pk_column(table);
    let mut lines: Vec<String> = Vec::with_capacity(table.columns.len() + 2);

    for col in &table.columns {
        if let Some((pk_col, kind)) = &single_pk
            && pk_col.name == col.name
        {
            lines.push(format!("    {} {}", col.name, kind.pk_sql(backend)));
        } else {
            // Inline `UNIQUE` only when no unique index already covers the column (the
            // SQLite inline-`UNIQUE` fold), so a model `#[unique]` is not emitted twice.
            let render_unique = col.unique && !column_covered_by_unique_index(table, &col.name);
            lines.push(format!(
                "    {}",
                render_column_def(col, backend, render_unique)
            ));
        }
    }

    // Composite / exotic PK: a trailing table-level clause, columns rendered
    // normally above.
    if single_pk.is_none() && !table.primary_key.is_empty() {
        lines.push(format!(
            "    PRIMARY KEY ({})",
            table.primary_key.join(", ")
        ));
    }

    // Table-level checks (rare — the parser emits none today).
    for check in &table.checks {
        match &check.name {
            Some(cname) => lines.push(format!(
                "    CONSTRAINT {cname} CHECK ({})",
                check.expression
            )),
            None => lines.push(format!("    CHECK ({})", check.expression)),
        }
    }

    format!("CREATE TABLE {name} (\n{}\n);\n", lines.join(",\n"))
}

/// Render an `ALTER TABLE … ADD COLUMN`, mirroring the generator's house
/// convention for the `-- autumn-safety` comment on a `NOT NULL`-without-default
/// column.
///
/// **Index ownership:** this renderer emits **only** the column, never a
/// `CREATE INDEX`. A reference column's auto-index (`idx_<table>_<column>`) is
/// folded into the parser's table index set, so it arrives as its own
/// [`SchemaChange::AddIndex`] and is rendered by [`index_sql`] exactly once. If
/// `ADD COLUMN` also rendered the index inline it would be created twice and the
/// migration would fail. `diff_indexes`/`AddIndex` (and, for a brand-new table,
/// [`emit_create_table`]) is the single owner of index creation.
pub(super) fn emit_add_column(
    table: &str,
    column: &Column,
    backend: Backend,
) -> Result<String, EmitError> {
    // `SQLite` rejects `ADD COLUMN … NOT NULL` without a DEFAULT.
    if backend == Backend::Sqlite && !column.nullable && column.default.is_none() {
        return Err(EmitError::UnsupportedOnBackend {
            kind: "AddColumn (NOT NULL without a default on SQLite)",
            backend,
        });
    }

    let mut out = String::new();
    if !column.nullable && column.default.is_none() {
        let _ = writeln!(
            out,
            "-- autumn-safety: potentially-blocking -- add a DEFAULT or backfill existing rows before enforcing NOT NULL"
        );
    }
    let _ = writeln!(
        out,
        "ALTER TABLE {table} ADD COLUMN {};",
        // Never inline UNIQUE: a model `#[unique]` column arrives with its own `AddIndex`.
        render_column_def(column, backend, false)
    );
    Ok(out)
}

/// Render a column definition body: `{name} {type} {NOT NULL|NULL} [REFERENCES
/// t(c) [ON DELETE a] [ON UPDATE a]] [DEFAULT d] [CHECK (…)]`. Shared by `CREATE
/// TABLE` (non-PK columns) and `ADD COLUMN`. The `CHECK` is the `SQLite` decimal
/// `CHECK` only.
pub(super) fn render_column_def(column: &Column, backend: Backend, render_unique: bool) -> String {
    let mut def = format!(
        "{} {} {}",
        column.name,
        column.ty.sql_type(backend),
        nullability(column.nullable)
    );
    // Rendered only for the SQLite inline-`UNIQUE` fold, which has no covering `Index`. A
    // model `#[unique]` field has a covering `Index`, so the caller passes `false`.
    if render_unique {
        def.push_str(" UNIQUE");
    }
    if let Some(fk) = &column.references {
        let _ = write!(
            def,
            " REFERENCES {}({}){}",
            fk.table,
            fk.column,
            fk.action_clauses()
        );
    }
    if let Some(default) = &column.default {
        let _ = write!(def, " DEFAULT {}", default_sql(default, backend));
    }
    // #2598: a `SQLite` decimal is `TEXT`. A `CHECK` enforces its precision and
    // scale. The generator uses the same builder, so the two lanes write the
    // same `CHECK`.
    if backend == Backend::Sqlite
        && let ColumnType::Decimal { precision, scale } = column.ty
    {
        let check = crate::generate::schema_edit::sqlite_decimal_check(
            &column.name,
            u32::from(precision),
            u32::from(scale),
        );
        let _ = write!(def, " {check}");
    }
    def
}

/// Whether some unique, non-partial `Index` in `table` keys on **exactly** the single
/// column `col` — i.e. the column's uniqueness is already owned by a separate index,
/// so it must NOT also be rendered as an inline `UNIQUE` (double-emit).
pub(super) fn column_covered_by_unique_index(table: &Table, col: &str) -> bool {
    table
        .indexes
        .iter()
        .any(|idx| full_unique_key_columns(idx).is_some_and(|k| k.len() == 1 && k.contains(col)))
}

/// `CREATE [UNIQUE] INDEX {name} ON {table} ({cols});`.
///
/// When the index carries a raw `definition` (an expression/partial index
/// preserved verbatim by introspection), that full `pg_get_indexdef` statement is
/// emitted verbatim — with exactly one trailing `;` appended, since
/// `pg_get_indexdef` output has none — instead of reconstructing a
/// `CREATE INDEX … (columns)` form that cannot express the expression/predicate.
pub(super) fn index_sql(table: &str, index: &Index) -> String {
    if let Some(def) = &index.definition {
        let def = def.trim_end().trim_end_matches(';');
        return format!("{def};");
    }
    let unique = if index.unique { "UNIQUE " } else { "" };
    format!(
        "CREATE {unique}INDEX {} ON {table} ({});",
        index.name,
        index.columns.join(", ")
    )
}

/// The name of the constraint for the foreign key on `table.column`. The
/// schema is not part of it.
pub(super) fn fk_constraint_name(table: &str, column: &str) -> String {
    bounded_pg_identifier(&format!("{}_{column}_fkey", bare_name(table)))
}

/// The table part of a possibly qualified `schema.table`.
pub fn bare_name(table: &str) -> &str {
    table.rsplit_once('.').map_or(table, |(_, name)| name)
}

/// An index name, qualified with the schema of `table` when it has one. An
/// index lives in the schema of its table.
pub(super) fn index_ref(table: &str, index: &str) -> String {
    table.rsplit_once('.').map_or_else(
        || index.to_owned(),
        |(schema, _)| format!("{schema}.{index}"),
    )
}

/// The nullability clause for a column.
pub(super) const fn nullability(nullable: bool) -> &'static str {
    if nullable { "NULL" } else { "NOT NULL" }
}

/// Render a column default to SQL for `backend` (`Now` → `NOW()` on Postgres,
/// `CURRENT_TIMESTAMP` on `SQLite`; `Sql(s)` verbatim).
pub(super) fn default_sql(default: &ColumnDefault, backend: Backend) -> String {
    match default {
        ColumnDefault::Now => match backend {
            Backend::Postgres => "NOW()".to_owned(),
            Backend::Sqlite => "CURRENT_TIMESTAMP".to_owned(),
        },
        // `SQLite` takes an expression default only inside parentheses, and its
        // catalog returns this one without them.
        ColumnDefault::Sql(sql)
            if backend == Backend::Sqlite
                && sql.trim() == autumn_schema_core::SQLITE_UUID_V4_SQL =>
        {
            format!("({})", sql.trim())
        }
        ColumnDefault::Sql(sql) => sql.clone(),
    }
}

/// The single-column primary key column and its reconstructed [`IdKind`], if the
/// table has exactly one PK column that is an int/uuid id.
///
/// The IR does not store `IdKind` on `Table` (a `BigSerial` PK is a
/// `Column { ty: Int64, primary_key: true, default: None }`), so naively emitting
/// it as `BIGINT` would silently drop auto-increment. This mirrors the
/// generator + parser conventions to recover it. Returns `None` for a composite
/// PK or a non-int/uuid PK → the caller falls back to a table-level `PRIMARY KEY
/// (…)` clause.
pub(super) fn single_pk_column(table: &Table) -> Option<(&Column, IdKind)> {
    if table.primary_key.len() != 1 {
        return None;
    }
    let name = &table.primary_key[0];
    let column = table.columns.iter().find(|c| &c.name == name)?;
    pk_kind_for(column).map(|kind| (column, kind))
}

/// The [`SerialKind`] marker of a table's single-column primary key, or `None` for
/// a composite PK, no PK, a UUID single PK, or a legacy/unknown snapshot (the marker
/// predates the field). A plain integer PK carries `Some(Plain)`; an owned-sequence
/// id carries `Some(Serial)`/`Some(BigSerial)`. Used by [`serial_kinds_conflict`] /
/// [`diff_table`] to detect a plain-int-PK ↔ serial-PK id-generation change (which
/// is refused like any other primary-key change) while a legacy `None` never drifts.
///
/// [`diff_table`]: super::compute::diff_table
pub(super) fn single_pk_serial(table: &Table) -> Option<SerialKind> {
    if table.primary_key.len() != 1 {
        return None;
    }
    let name = &table.primary_key[0];
    table.columns.iter().find(|c| &c.name == name)?.serial
}

/// Whether the two tables' single-column-PK [`SerialKind`] markers CONFLICT — i.e.
/// both sides carry an **explicit** marker and they differ.
///
/// The marker is three-state: `None` is *unknown* (a snapshot written before the
/// field existed — serde default — or a non-integer/composite PK), while
/// `Some(_)` is an explicit introspected/parsed id-generation strategy. A conflict
/// is flagged ONLY when both sides are `Some(_)` and differ, so:
///   * a legacy snapshot (`None`) vs the parser's `Some(BigSerial)` → NO drift
///     (backward-compatibility: an existing project's pre-marker snapshot keeps
///     round-tripping clean instead of a spurious refused primary-key change);
///   * a fresh `BIGSERIAL` pull (`Some(BigSerial)`) vs model `Some(BigSerial)` →
///     no drift;
///   * a genuine plain-`BIGINT`-PK pull (`Some(Plain)`) vs model `Some(BigSerial)`
///     → drift (fidelity preserved).
pub(super) fn serial_kinds_conflict(base: &Table, want: &Table) -> bool {
    matches!(
        (single_pk_serial(base), single_pk_serial(want)),
        (Some(a), Some(b)) if a != b
    )
}

/// Derive the id-generation strategy for a single-column PK:
///   `Int64` PK, no default                      → `BigSerial`
///   `Int32` PK, `nextval(...)` default           → `Serial` (a brownfield `SERIAL` id)
///   `Uuid`  PK, `gen_random_uuid()` default      → `Uuid`
/// Any other PK column → `None` (rendered normally with a table-level clause).
///
/// The `Int32`/`Serial` case only ever arises for a **brownfield-introspected**
/// table: the model DSL never produces an int4 PK, so this cannot conflict with a
/// model diff. Introspection deliberately preserves the `nextval(...)` default on an
/// int4 PK (see `introspect::normalize_serial_pk_default`) precisely so it is
/// recognized here and recreated as `SERIAL PRIMARY KEY` (auto-increment) rather
/// than a plain `INTEGER PRIMARY KEY`. An int4 PK with NO default falls through to
/// `None` → a plain integer PK (no auto-increment), which is correct.
///
/// The `Uuid` convention is likewise **default-gated**: the `IdKind::Uuid` shape
/// renders `UUID PRIMARY KEY DEFAULT gen_random_uuid()`, so it is only applied when
/// the pulled column's stored default is *exactly* that convention (the value the
/// model parser records — see `parse::convention_default` — so the round-trip stays
/// clean). A brownfield UUID PK whose default is a different expression (e.g.
/// `uuid_generate_v4()`) or is absent entirely falls through to `None`: it renders
/// as an ordinary `UUID` column preserving its real default (or lack of one), with
/// its primary key expressed via the trailing table-level `PRIMARY KEY (col)` clause
/// — so recreation (e.g. the down migration for a dropped table) never silently
/// swaps its UUID-generation behavior for `gen_random_uuid()` or adds a default
/// where none existed.
pub(super) fn pk_kind_for(column: &Column) -> Option<IdKind> {
    // An introspected `Plain` PK has no sequence; rendering it as `BIGSERIAL`/`AUTOINCREMENT`
    // on a rebuild or `DropTable` rollback would fabricate auto-increment. `None` renders a
    // plain column plus a table-level `PRIMARY KEY (col)`. A legacy `None` marker keeps the
    // `BigSerial` reconstruction below.
    if column.serial == Some(SerialKind::Plain) {
        return None;
    }
    match &column.ty {
        ColumnType::Int64 if column.default.is_none() => Some(IdKind::BigSerial),
        ColumnType::Int32 if is_nextval_default(column) => Some(IdKind::Serial),
        ColumnType::Uuid if is_convention_uuid_default(column) => Some(IdKind::Uuid),
        // `SQLite` introspection reads the generated UUID key as `TEXT`. Its
        // default is the one marker that tells it from a plain text key.
        ColumnType::Text if is_sqlite_uuid_default(column) => Some(IdKind::Uuid),
        _ => None,
    }
}

/// Whether a UUID primary-key column's stored default is *exactly* the Autumn model
/// convention `gen_random_uuid()` (Postgres) or the `SQLite` `randomblob` v4
/// expression — the value `parse::convention_default` records for
/// a UUID `#[id]` and the string introspection preserves verbatim
/// (`normalize_default` keeps it as-is). Only then may the DDL emitter collapse the
/// column into the `IdKind::Uuid` shape (`UUID PRIMARY KEY DEFAULT
/// gen_random_uuid()`); a UUID PK with any other default — or none — is rendered as an
/// ordinary column so its true generation behavior is never silently rewritten.
pub(super) fn is_convention_uuid_default(column: &Column) -> bool {
    matches!(
        &column.default,
        Some(ColumnDefault::Sql(sql))
            if sql.trim() == "gen_random_uuid()"
                || sql.trim() == autumn_schema_core::SQLITE_UUID_V4_SQL
    )
}

/// Whether a column's default is exactly the `SQLite` `randomblob` v4 UUID
/// expression (issue #2555).
pub(super) fn is_sqlite_uuid_default(column: &Column) -> bool {
    matches!(
        &column.default,
        Some(ColumnDefault::Sql(sql)) if sql.trim() == autumn_schema_core::SQLITE_UUID_V4_SQL
    )
}

/// Whether a column's default is a `nextval(...)` sequence default (a `SERIAL`
/// auto-increment default), which the DDL emitter reconstructs by suppressing the
/// explicit default and rendering the `SERIAL`/`BIGSERIAL` keyword instead.
pub(super) fn is_nextval_default(column: &Column) -> bool {
    matches!(
        &column.default,
        Some(ColumnDefault::Sql(sql)) if sql.trim_start().to_ascii_lowercase().starts_with("nextval(")
    )
}

// ---------------------------------------------------------------------------
// Human-readable summary
// ---------------------------------------------------------------------------
