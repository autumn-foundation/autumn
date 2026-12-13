//! Compute the migration plan: compare the baseline tables with the
//! desired schema.

use std::collections::{BTreeMap, BTreeSet};

use autumn_schema_core::{Backend, Column, ColumnType, Index, SqliteAffinity, Table};

use crate::schema::parse::ParsedSchema;
use crate::schema::table_ref::{FkTables, fk_points_at, fk_target_in};

use super::render::serial_kinds_conflict;
use super::sqlite_rebuild::describe_foreign_key;
use super::{DiffError, DiffOptions, MigrationPlan, SchemaChange, apply_table_schemas};

/// Pure structural diff: `desired − baseline` → [`MigrationPlan`]. NEVER refuses,
/// NEVER does IO. Applies the module's conservatism suppressions and
/// managed-table scoping.
///
/// `desired` is the whole [`ParsedSchema`] (tables **and** diagnostics) because
/// the diagnostics drive the enum-skipped-column suppression (a column the parser
/// skipped must not be diffed as a drop).
///
/// `opts` is accepted for API stability; refusal is [`guard_plan`]'s job, so the
/// pure diff does not consult it.
///
/// [`guard_plan`]: super::guard::guard_plan
#[must_use]
pub fn diff_schema(baseline: &[Table], desired: &ParsedSchema, opts: DiffOptions) -> MigrationPlan {
    let backend = plan_backend(baseline, desired);
    // `#[renamed_from]` hints: emit the renames first, then diff the renamed
    // baseline so a renamed table or column is not a drop + add.
    let mut changes = crate::schema::rename::rename_changes(baseline, desired);
    let renamed = crate::schema::rename::renamed_baseline(baseline, &changes);
    let baseline = renamed.as_slice();

    let baseline_by_name: BTreeMap<&str, &Table> =
        baseline.iter().map(|t| (t.name.as_str(), t)).collect();
    let desired_by_name: BTreeMap<&str, &Table> = desired
        .tables
        .iter()
        .map(|t| (t.name.as_str(), t))
        .collect();
    // The tables of each side. They give the schema of a bare foreign key
    // target on that side. On the model side, a model table replaces a
    // baseline table with the same name.
    let fk_tables = FkTables {
        baseline: baseline_by_name.clone(),
        desired: baseline_by_name
            .iter()
            .chain(&desired_by_name)
            .map(|(name, t)| (*name, *t))
            .collect(),
    };

    let mut names: Vec<&str> = baseline_by_name
        .keys()
        .chain(desired_by_name.keys())
        .copied()
        .collect();
    names.sort_unstable();
    names.dedup();

    for name in names {
        match (baseline_by_name.get(name), desired_by_name.get(name)) {
            // Present on both sides — diff only Autumn-managed tables.
            (Some(base), Some(want)) => {
                if want.managed {
                    diff_table(base, want, desired, &fk_tables, opts, backend, &mut changes);
                }
            }
            // Desired only — create it if Autumn owns it. If the parser skipped any of the
            // model's fields, the `CREATE TABLE` would omit columns the model still queries,
            // so emit a refusal marker instead.
            (None, Some(want)) => {
                if want.managed {
                    let skipped = skipped_columns(&want.name, desired);
                    if skipped.is_empty() {
                        changes.push(SchemaChange::CreateTable((*want).clone()));
                    } else {
                        changes.push(SchemaChange::CreateTableBlockedBySkippedField {
                            table: want.name.clone(),
                            fields: skipped.into_iter().collect(),
                        });
                    }
                }
            }
            // Baseline only — drop it only if Autumn ever owned it.
            (Some(base), None) => {
                if base.managed {
                    changes.push(SchemaChange::DropTable((*base).clone()));
                }
            }
            (None, None) => unreachable!("name came from one of the two maps"),
        }
    }

    detect_inbound_fk_blocks(baseline, desired, &mut changes);
    detect_fk_type_change_blocks(baseline, desired, &mut changes);
    apply_table_schemas(baseline, desired, backend, &mut changes);

    MigrationPlan { backend, changes }
}

/// Post-pass: for every dropped table, flag any table that still holds a foreign
/// key referencing it. Such a `DROP TABLE` is unappliable (PG rejects it and this
/// engine has no `DropForeignKey`), so a non-emittable
/// [`SchemaChange::DropTableBlockedByInboundFk`] marker is appended for
/// [`guard_plan`] to refuse.
///
/// Two referencer sources are scanned: the **baseline** side (a retained table
/// whose pre-existing FK targets a dropped table) and the **desired** side (a new
/// table, or a retained table with a newly-added FK column, referencing a dropped
/// table — the case the baseline scan cannot see, e.g. drop `users` while adding
/// `posts.author_id #[references(table = "users")]`). A dropped table is absent
/// from `desired`, so a self-referential FK and an FK from a co-dropped table are
/// excluded structurally on the desired side; the baseline scan excludes a
/// referencer that is itself being dropped — either way those constraints go away
/// with their table. The baseline scan additionally excludes a referencing
/// **column** that is itself being dropped in the same plan: `up_ordered` emits
/// every `DropColumn` (which removes the FK constraint) before every `DropTable`,
/// so dropping `posts.user_id` *and* `users` together is valid SQL and must not be
/// over-refused (a common combined cleanup). Markers are deduplicated (a
/// pre-existing FK on a retained table appears on both sides) and, via the
/// `BTreeSet`, deterministically sorted by (dropped, referencing table,
/// referencing column).
///
/// [`guard_plan`]: super::guard::guard_plan
pub(super) fn detect_inbound_fk_blocks(
    baseline: &[Table],
    desired: &ParsedSchema,
    changes: &mut Vec<SchemaChange>,
) {
    let dropped: BTreeMap<&str, &Table> = changes
        .iter()
        .filter_map(|c| match c {
            SchemaChange::DropTable(t) => Some((t.name.as_str(), t)),
            _ => None,
        })
        .collect();
    if dropped.is_empty() {
        return;
    }
    let dropped_target = |fk_table: &str| fk_target_in(fk_table, &dropped);

    // (table, column) pairs dropped in this plan. `up_ordered` emits every `DropColumn` before
    // every `DropTable`, so their FK constraints are gone before the target table is dropped.
    let dropped_columns: BTreeSet<(&str, &str)> = changes
        .iter()
        .filter_map(|c| match c {
            SchemaChange::DropColumn { table, column } => {
                Some((table.as_str(), column.name.as_str()))
            }
            _ => None,
        })
        .collect();

    // (dropped table, referencing table, referencing column); BTreeSet dedups the
    // baseline/desired overlap and keeps the emission order deterministic.
    let mut blocks: BTreeSet<(String, String, String)> = BTreeSet::new();

    // Baseline side: a retained table whose baseline FK targets a dropped table.
    for table in baseline {
        // A referencer that is itself being dropped takes its FK with it.
        if dropped.contains_key(table.name.as_str()) {
            continue;
        }
        for column in &table.columns {
            // A referencing column dropped in this plan takes its FK with it.
            if dropped_columns.contains(&(table.name.as_str(), column.name.as_str())) {
                continue;
            }
            if let Some(fk) = &column.references
                && let Some(target) = dropped_target(&fk.table)
            {
                blocks.insert((
                    target.qualified_name(),
                    table.name.clone(),
                    column.name.clone(),
                ));
            }
        }
    }

    // Desired side: a managed new-or-retained table whose FK targets a dropped
    // table (only managed desired tables emit any SQL). Dropped tables are absent
    // from `desired`, so self-references and co-dropped referencers never appear.
    for table in &desired.tables {
        if !table.managed {
            continue;
        }
        for column in &table.columns {
            if let Some(fk) = &column.references
                && let Some(target) = dropped_target(&fk.table)
            {
                blocks.insert((
                    target.qualified_name(),
                    table.name.clone(),
                    column.name.clone(),
                ));
            }
        }
    }

    changes.extend(
        blocks
            .into_iter()
            .map(|(table, referencing_table, referencing_column)| {
                SchemaChange::DropTableBlockedByInboundFk {
                    table,
                    referencing_table,
                    referencing_column,
                }
            }),
    );
}

/// Post-pass: for every `AlterColumnType` change, flag it when the column
/// participates in a foreign-key constraint this engine cannot drop and recreate.
/// Postgres rejects `ALTER COLUMN ... TYPE` on a column bound by an FK — whether
/// the column is the **referencing** column (its own `references` is set) or the
/// **referenced key** (another table's FK targets it) — so the bare
/// `ALTER COLUMN ... TYPE` this engine would emit is unappliable. A non-emittable
/// [`SchemaChange::AlterColumnTypeBlockedByFk`] marker is appended for
/// [`guard_plan`] to refuse (no override). This composes on top of the
/// [`DiffError::NonImplicitTypeConversion`] guard: that guard already refuses
/// non-implicit casts, and this one additionally refuses the implicit widenings
/// (`int4`→`int8`, `float4`→`float8`) it allows, whenever the column is FK-bound.
///
/// The FK scan mirrors [`detect_inbound_fk_blocks`]: baseline retained tables and
/// managed desired tables are both scanned for a referencing column so a
/// pre-existing or newly-declared FK constraint is seen either way. `AlterColumnType`
/// is only produced for a both-present managed table, so the altered column's own
/// table is always retained.
///
/// [`guard_plan`]: super::guard::guard_plan
pub(super) fn detect_fk_type_change_blocks(
    baseline: &[Table],
    desired: &ParsedSchema,
    changes: &mut Vec<SchemaChange>,
) {
    let type_changes: BTreeSet<(&str, &str)> = changes
        .iter()
        .filter_map(|c| match c {
            SchemaChange::AlterColumnType { table, column, .. } => {
                Some((table.as_str(), column.as_str()))
            }
            _ => None,
        })
        .collect();
    if type_changes.is_empty() {
        return;
    }

    let mut blocks: BTreeSet<(String, String)> = BTreeSet::new();
    for &(table, column) in &type_changes {
        if column_participates_in_fk(table, column, baseline, desired) {
            blocks.insert((table.to_owned(), column.to_owned()));
        }
    }

    changes.extend(
        blocks
            .into_iter()
            .map(|(table, column)| SchemaChange::AlterColumnTypeBlockedByFk { table, column }),
    );
}

/// True when `table.column` participates in a foreign-key constraint — either as
/// the **referencing** column (it carries a `references`, baseline or desired) or
/// as the **referenced key** (some other table's FK targets `table.column`). Both
/// the baseline (existing constraints) and the managed desired tables (declared
/// constraints) are scanned, so a constraint that is present in the database, or
/// that the plan adds, both count. Used only to decide the FK-bound type-change
/// refusal, so it is deliberately conservative.
pub(super) fn column_participates_in_fk(
    table: &str,
    column: &str,
    baseline: &[Table],
    desired: &ParsedSchema,
) -> bool {
    // Referencing side: the altered column itself carries an FK, in the baseline
    // (the constraint exists in the DB) or the desired managed table.
    let is_referencing = baseline
        .iter()
        .filter(|t| t.name == table)
        .flat_map(|t| &t.columns)
        .chain(
            desired
                .tables
                .iter()
                .filter(|t| t.managed && t.name == table)
                .flat_map(|t| &t.columns),
        )
        .any(|c| c.name == column && c.references.is_some());
    if is_referencing {
        return true;
    }

    // Referenced side: any baseline table, or any managed desired table, whose FK
    // targets `table.column`. If the table is not found, return true: the type
    // change is then refused.
    let Some(target) = desired
        .tables
        .iter()
        .find(|t| t.managed && t.name == table)
        .or_else(|| baseline.iter().find(|t| t.name == table))
    else {
        return true;
    };
    baseline
        .iter()
        .flat_map(|t| &t.columns)
        .chain(
            desired
                .tables
                .iter()
                .filter(|t| t.managed)
                .flat_map(|t| &t.columns),
        )
        .any(|c| {
            c.references
                .as_ref()
                .is_some_and(|fk| fk.column == column && fk_points_at(&fk.table, target))
        })
}

/// Diff a table present on both sides (already known Autumn-managed on the
/// desired side), pushing column / index / check changes.
pub(super) fn diff_table(
    base: &Table,
    want: &Table,
    desired: &ParsedSchema,
    fk_tables: &FkTables<'_>,
    opts: DiffOptions,
    backend: Backend,
    changes: &mut Vec<SchemaChange>,
) {
    // A primary-key change is refused wholesale: emit only the marker and skip the rest of
    // this table. Switching the PK between plain `BIGINT` and `BIGSERIAL` (the [`SerialKind`]
    // marker) counts too: it creates or drops an owned sequence, out of scope here.
    if base.primary_key != want.primary_key || serial_kinds_conflict(base, want) {
        changes.push(SchemaChange::PrimaryKeyChange {
            table: want.name.clone(),
        });
        return;
    }

    let base_cols: BTreeMap<&str, &Column> =
        base.columns.iter().map(|c| (c.name.as_str(), c)).collect();
    let want_col_names: std::collections::BTreeSet<&str> =
        want.columns.iter().map(|c| c.name.as_str()).collect();

    // A baseline column the parser skipped is present but unmodelled, so it is never dropped.
    let skipped = skipped_columns(&want.name, desired);

    // Adds and same-name alters, in desired declared order.
    for want_col in &want.columns {
        match base_cols.get(want_col.name.as_str()) {
            None => changes.push(SchemaChange::AddColumn {
                table: want.name.clone(),
                column: want_col.clone(),
            }),
            Some(base_col) => {
                diff_column(
                    &want.name, base_col, want_col, fk_tables, opts, backend, changes,
                );
            }
        }
    }

    // Drops, in baseline declared order — suppressing parser-skipped columns.
    for base_col in &base.columns {
        if !want_col_names.contains(base_col.name.as_str())
            && !skipped.contains(base_col.name.as_str())
        {
            changes.push(SchemaChange::DropColumn {
                table: want.name.clone(),
                column: base_col.clone(),
            });
        }
    }

    diff_indexes(&want.name, base, want, &skipped, opts, backend, changes);
    diff_checks(&want.name, base, want, changes);
}

/// Diff a single same-named column (keyed on name, never position).
/// Whether two column types are equivalent for drift purposes on `backend`.
///
/// On **Postgres** this is exact [`ColumnType`] equality — `INTEGER` vs `BIGINT`
/// (int4 vs int8) is a genuine, distinct type change that must still diff —
/// with one deliberate exception: [`Attachment`](ColumnType::Attachment) and
/// [`Json`](ColumnType::Json) both render `JSONB`, and Postgres introspection
/// cannot tell them apart (`from_pg_introspection` always resolves a raw
/// `jsonb` column to `Attachment` — see its doc comment, issue #1341).
/// Comparing them by exact equality would report a permanent, spurious
/// `Attachment -> Json` (or the reverse) type change — and a needless
/// `ALTER COLUMN ... TYPE JSONB` — on every diff of a model that has a `json`
/// field, even though the physical column never changed. This exception
/// applies on both backends (checked before the backend branch below), since
/// it is about introspection ambiguity, not `SQLite`'s declared-type
/// collapsing.
///
/// On **`SQLite`** the emitter renders several distinct IR types to the same
/// declared type (`Int32`/`Int64`/`Bool` → `INTEGER`, `Float32`/`Float64` →
/// `REAL`, `Text`/`Uuid`/`Timestamp`/`TimestampTz`/`Decimal`/`Attachment`/`Json`/`Enum` →
/// `TEXT`, `Bytes` → `BLOB`), and a pull cannot recover the original variant — so
/// comparing by exact `ColumnType` would report a spurious type change (and a
/// table-recreate) for every `bool`/`i32`/`f32`/plain-`Timestamp` column on every
/// pull. Instead they are compared by [`SqliteAffinity`] class, so a matching
/// model↔pull round-trips CLEAN while a genuine class change (e.g. `INTEGER`→`TEXT`)
/// still drifts. An [`Opaque`](ColumnType::Opaque) type (a verbatim, pull-only type
/// with no clean class) or the ambiguous [`Numeric`](SqliteAffinity::Numeric)
/// catch-all falls back to exact equality so distinct verbatim types are never
/// conflated. Beyond the `Attachment`/`Json` exception above, this rule is
/// strictly `SQLite`-gated and never affects the pg lane. Two
/// [`Decimal`](ColumnType::Decimal)s with a different precision or scale are not
/// equivalent: their `SQLite` `CHECK`s are different (issue #2598).
pub(super) fn column_types_equivalent(
    base: &ColumnType,
    want: &ColumnType,
    backend: Backend,
) -> bool {
    if base == want {
        return true;
    }
    if matches!(
        (base, want),
        (ColumnType::Decimal { .. }, ColumnType::Decimal { .. })
    ) {
        return false;
    }
    if matches!(
        (base, want),
        (ColumnType::Attachment, ColumnType::Json) | (ColumnType::Json, ColumnType::Attachment)
    ) {
        return true;
    }
    if backend != Backend::Sqlite {
        return false;
    }
    // An Opaque (verbatim, pull-only) type must match exactly, never by affinity.
    if matches!(base, ColumnType::Opaque { .. }) || matches!(want, ColumnType::Opaque { .. }) {
        return false;
    }
    let base_class = base.sqlite_affinity();
    // Only the four unambiguous storage classes collapse; the NUMERIC catch-all needs exact
    // equality, which already failed above.
    base_class == want.sqlite_affinity() && base_class != SqliteAffinity::Numeric
}

pub(super) fn diff_column(
    table: &str,
    base: &Column,
    want: &Column,
    fk_tables: &FkTables<'_>,
    opts: DiffOptions,
    backend: Backend,
    changes: &mut Vec<SchemaChange>,
) {
    if !column_types_equivalent(&base.ty, &want.ty, backend) {
        changes.push(SchemaChange::AlterColumnType {
            table: table.to_owned(),
            column: want.name.clone(),
            from: base.ty.clone(),
            to: want.ty.clone(),
        });
    }

    match (base.nullable, want.nullable) {
        (true, false) => changes.push(SchemaChange::SetNotNull {
            table: table.to_owned(),
            column: want.name.clone(),
        }),
        (false, true) => changes.push(SchemaChange::DropNotNull {
            table: table.to_owned(),
            column: want.name.clone(),
        }),
        _ => {}
    }

    // A desired `None` default is unknown and retained, never a DropDefault.
    if let Some(to) = &want.default
        && base.default.as_ref() != Some(to)
    {
        changes.push(SchemaChange::SetDefault {
            table: table.to_owned(),
            column: want.name.clone(),
            to: to.clone(),
            from: base.default.clone(),
        });
    }

    // A desired `None` FK is unknown and retained, never a DropForeignKey. The column exists
    // on both sides, so an added FK cannot be emitted safely: the parser cannot see a
    // generated `#[belongs_to(...)]` FK, so a baseline `None` may hide an existing
    // `<table>_<column>_fkey`, and a changed FK has no `DropForeignKey` to clear the old
    // constraint. Both are refused through markers. A new FK column is an `AddColumn` with
    // inline `REFERENCES` and never reaches here.
    if let Some(fk) = &want.references {
        match &base.references {
            None => changes.push(SchemaChange::AddForeignKeyToExistingColumn {
                table: table.to_owned(),
                column: want.name.clone(),
            }),
            Some(existing) if fk_tables.same_foreign_key(existing, fk) => {}
            Some(existing) => changes.push(SchemaChange::ForeignKeyChange {
                table: table.to_owned(),
                column: want.name.clone(),
                from: describe_foreign_key(existing),
                to: describe_foreign_key(fk),
            }),
        }
    }

    // Identity clauses are compared only in an authoritative diff (doctor's drift check,
    // `pull --dry-run`), where both sides are introspected. The model parser cannot express
    // one, so in a model diff a desired `identity: None` is unknown; comparing it would refuse
    // every model against an identity-column DB.
    if opts.definitions_authoritative && base.identity != want.identity {
        changes.push(SchemaChange::IdentityChange {
            table: table.to_owned(),
            column: want.name.clone(),
        });
    }
    // `Column.unique` is not diffed. On Postgres a single-column unique is also an `Index`,
    // so `diff_indexes` reports it. On SQLite an inline `col TEXT UNIQUE` is not modeled
    // (#1975, see `introspect::sqlite::collapse_indexes`).
}

/// Diff a table's indexes by name. A same-named index whose shape changed is a
/// drop-then-add (neither is destructive — an index drops no rows).
///
/// A `DropIndex` is **suppressed** when the baseline index references ANY column in
/// `skipped` (a parser-skipped column, per [`skipped_columns`]): the parser never
/// saw the column, so it never saw the column's indexes either — their absence from
/// the desired side is a parser gap, not proof the index was removed. Dropping such
/// an index would silently lose a constraint (e.g. a UNIQUE index → duplicate data
/// becomes possible) the same way an unsuppressed `DropColumn` would lose the
/// column. This mirrors the `DropColumn` suppression in [`diff_table`]. A composite
/// index touching even one skipped column is suppressed whole, since the parser
/// cannot authoritatively say it was removed.
/// Whether two same-named indexes are equivalent for drift purposes. When either
/// carries a raw `definition` (an expression/partial index preserved verbatim by
/// introspection), they are compared by that canonical `pg_get_indexdef` text and
/// `unique` — the `columns` list is only a partial, display-oriented view of such
/// an index. Otherwise (ordinary column indexes) they compare by `columns` +
/// `unique`, identical to the pre-`definition` behavior.
pub(super) fn indexes_equivalent(a: &Index, b: &Index) -> bool {
    if a.definition.is_some() || b.definition.is_some() {
        a.definition == b.definition && a.unique == b.unique
    } else {
        a.columns == b.columns && a.unique == b.unique
    }
}

/// Whether `index` depends on column `col` — i.e. dropping `col` via
/// `ALTER TABLE … DROP COLUMN` would leave the index referencing a missing column
/// (so the index must be dropped/pruned first).
///
/// **Postgres**: dependency is EXACT `columns` membership. For a retained
/// (`definition`-carrying) expression/partial/constraint-owned index `columns` is
/// the **exact `pg_depend` dependent-column set** captured by introspection (key,
/// expression-referenced, AND predicate columns — the same set Postgres cascades on
/// a `DROP COLUMN`), so a text scan is unnecessary and deliberately avoided (it would
/// false-positive on a column name that merely appears in a string literal, e.g. a
/// partial index `WHERE kind = 'email'` while dropping an unrelated `email` column).
///
/// **`SQLite`**: a retained partial/expression index records only its KEY columns in
/// `columns` (its WHERE-predicate / key-expression columns are NOT captured there —
/// `SQLite`'s catalog exposes no `pg_depend` equivalent), so exact `columns`
/// membership misses a predicate/expression column. To avoid emitting an
/// invalid `DROP COLUMN` that orphans such an index, the verbatim `definition` is
/// **word-bounded token-scanned** for `col`: any occurrence counts as a dependency,
/// so the index is pruned before the column drop. This is the conservative
/// over-include-is-safe direction (a false positive from a string literal at worst
/// prunes an index that a rebuild would recreate anyway — never invalid SQL).
///
/// Both `project_plan_target` (snapshot projection) and [`emit_down_sql_pg`] use this
/// single test so they cannot drift.
///
/// [`emit_down_sql_pg`]: super::emit::emit_down_sql_pg
pub fn index_depends_on_column(index: &Index, col: &str, backend: Backend) -> bool {
    if index.columns.iter().any(|c| c == col) {
        return true;
    }
    if backend == Backend::Sqlite
        && let Some(def) = &index.definition
    {
        return definition_references_column(def, col);
    }
    false
}

/// Whether the verbatim index `definition` references the identifier `col` as a
/// **word-bounded** token (case-insensitive; word chars are `[A-Za-z0-9_]`), so a
/// quoted `"col"`, a bare `col`, or `col` inside an expression/predicate matches, but
/// a longer identifier that merely contains it (`col_backup`, `old_col`) does not.
pub(super) fn definition_references_column(definition: &str, col: &str) -> bool {
    if col.is_empty() {
        return false;
    }
    let hay = definition.to_ascii_lowercase();
    let needle = col.to_ascii_lowercase();
    let hb = hay.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut from = 0;
    while let Some(rel) = hay[from..].find(&needle) {
        let start = from + rel;
        let end = start + needle.len();
        let before_ok = start == 0 || !is_word(hb[start - 1]);
        let after_ok = end == hb.len() || !is_word(hb[end]);
        if before_ok && after_ok {
            return true;
        }
        from = start + 1;
    }
    false
}

///
/// ## Unmodellable (expression/partial) indexes
///
/// An [`Index`] carrying a raw `definition` (an expression or partial index,
/// preserved verbatim by `schema pull` introspection) **cannot be produced by the
/// model parser** — `#[indexed]`/`#[unique]` only ever yield
/// `Index { definition: None, .. }`. So in a *model diff*
/// (`opts.definitions_authoritative == false`) a baseline `definition` index is an
/// adopted construct the desired side is simply unable to describe, and it is
/// **retained** — never `DropIndex`'d or replaced — exactly like an
/// unmanaged/adopted table. This retention is independent of `allow_destructive`:
/// the declarative tool never drops what it cannot express. In an *introspection
/// diff* (`opts.definitions_authoritative == true`, from
/// [`compute_db_schema_drift`](crate::schema::doctor::compute_db_schema_drift) and
/// `pull --dry-run`) BOTH sides are complete introspections, so a `definition`
/// index IS authoritative and a dropped/changed one is reported as real drift via
/// [`indexes_equivalent`]. Plain (`definition: None`) indexes are diffed
/// identically in both modes — a model may always ADD a brand-new plain index.
///
/// ## Model `#[unique]` satisfied by an existing unique index (brownfield adoption)
///
/// In a *model diff* only, a desired UNIQUE index whose name is absent from the
/// baseline is nonetheless treated as **already satisfied** when the baseline
/// carries some `unique` index (under ANY name — including a `definition`-carrying
/// constraint index a brownfield `UNIQUE` produced, e.g. `accounts_email_key`)
/// over the **exact same column set** ([`baseline_unique_index_covers`]). This is
/// the brownfield-adoption case: the user pulls `email TEXT UNIQUE`, then writes
/// the natural model `Account { id, email }` with `#[unique]` on `email`. The
/// parser emits `idx_accounts_email_unique` (a differently-named unique index over
/// `{email}`); without this recognition `diff_indexes` would emit a redundant
/// `AddIndex`, which `guard_plan`'s dedup refusal would then reject on a populated
/// table — leaving the user unable to keep the annotation. Instead the desired
/// unique index is suppressed (no `AddIndex`, and no `DropIndex` for the retained
/// baseline index), so the model resolves to a clean, empty diff. Uniqueness must
/// match: a desired unique index over `{email}` is NOT satisfied by a baseline
/// *non-unique* index over `{email}` (it still emits `AddIndex`). Authoritative
/// diffs are unaffected — a brownfield constraint index shares its name on both
/// introspected sides and already matches by name, so real drift stays intact.
/// Whether the baseline table already carries a `unique` index whose covered
/// column set is **exactly** `want_columns` (order-insensitive) — used only in the
/// model-diff path to recognize that a desired `#[unique]` index is already
/// enforced by a differently-named brownfield constraint/unique index.
///
/// ## Why exact **key**-set-equality on a FULL, NON-PARTIAL index
///
/// Only a baseline unique index that actually enforces table-wide uniqueness of the
/// desired columns may suppress the `AddIndex`. Two catalog shapes look like they
/// cover the set but do **not**, and are deliberately rejected:
///
/// - A **partial** unique index (`… ON t(email) WHERE …`) enforces uniqueness only
///   for rows matching its predicate — duplicates can exist outside it — so it does
///   NOT guarantee the model's table-wide `#[unique] email`. Rejected via
///   [`Index::is_partial`].
/// - An **expression** unique index (`UNIQUE (lower(email))`) enforces uniqueness of
///   the *expression*, not the column, so it does NOT guarantee `#[unique] email`
///   either. Introspection records an expression index with an EMPTY
///   [`Index::key_columns`], which is rejected.
///
/// The comparison is therefore against the index's real **key** columns
/// ([`Index::key_columns`]), which excludes a covering index's non-key `INCLUDE`
/// columns — so `UNIQUE(a) INCLUDE(b)` (key `{a}`) satisfies `#[unique] a` but not
/// `#[unique] {a, b}`. For a plain simple index introspection leaves `key_columns`
/// empty (its key columns are exactly [`Index::columns`]); such a `definition`-less
/// index falls back to comparing `columns`. A `definition`-carrying index with an
/// empty `key_columns` is an expression index (or an older snapshot we cannot vouch
/// for) and never satisfies — the conservative direction (emit the `AddIndex`), not
/// a wrongful suppression.
pub(super) fn baseline_unique_index_covers(base: &Table, want_columns: &[String]) -> bool {
    let want_set: BTreeSet<&str> = want_columns.iter().map(String::as_str).collect();
    // A single-column `column.unique` enforces uniqueness on its own. SQLite folds an inline
    // `col TEXT UNIQUE` auto-index into this flag rather than an `Index` (its name cannot be
    // created or dropped, see `introspect::sqlite::collapse_indexes`). On Postgres the
    // constraint also yields a unique index, so this check is redundant there.
    if want_columns.len() == 1
        && base
            .columns
            .iter()
            .any(|c| c.unique && c.name == want_columns[0])
    {
        return true;
    }
    base.indexes.iter().any(|idx| {
        if !idx.unique || idx.is_partial {
            return false;
        }
        // Key columns: `key_columns` when recorded; else a plain index's `columns`. A
        // `definition` index with no key columns is an expression key and is rejected.
        let key: BTreeSet<&str> = if !idx.key_columns.is_empty() {
            idx.key_columns.iter().map(String::as_str).collect()
        } else if idx.definition.is_none() {
            idx.columns.iter().map(String::as_str).collect()
        } else {
            return false;
        };
        key == want_set
    })
}

/// The single suppression predicate shared by **both** [`diff_indexes`] branches
/// (the same-name match and the desired-only `AddIndex`), so they can never
/// drift: a desired UNIQUE index is already satisfied — and may be suppressed —
/// only when SOME baseline index provides **full** coverage, i.e. a non-partial,
/// non-expression unique index over exactly its key columns (see
/// [`baseline_unique_index_covers`]). A non-unique desired index is never
/// suppressed by this rule, and a merely same-named baseline index that is
/// partial, an expression index (empty key columns), or keyed on a different
/// column set does **not** count as coverage.
pub(super) fn baseline_satisfies_desired_unique(base: &Table, want_idx: &Index) -> bool {
    want_idx.unique && baseline_unique_index_covers(base, &want_idx.columns)
}

/// The full (non-partial) unique KEY column set of `idx`, or `None` when `idx` is not
/// a vouchable full-unique index (non-unique, partial, or an expression key with no
/// recorded key columns). Mirrors the key resolution in
/// [`baseline_unique_index_covers`].
pub(super) fn full_unique_key_columns(idx: &Index) -> Option<BTreeSet<&str>> {
    if !idx.unique || idx.is_partial {
        return None;
    }
    if !idx.key_columns.is_empty() {
        Some(idx.key_columns.iter().map(String::as_str).collect())
    } else if idx.definition.is_none() {
        Some(idx.columns.iter().map(String::as_str).collect())
    } else {
        None
    }
}

/// Whether a baseline-only index `base_idx` (in a MODEL diff) is the covering index
/// for a desired `#[unique]` requirement whose own `AddIndex` was suppressed as
/// already-satisfied — i.e. the SAME uniqueness enforced under a DIFFERENT name (a
/// pulled `accounts_email_uq` vs the model's `idx_accounts_email_unique`). Such an
/// index must be RETAINED: dropping it would remove the only enforcement while the
/// model's matching `AddIndex` stays suppressed. The symmetric counterpart to
/// [`baseline_satisfies_desired_unique`] (which suppresses the add side).
pub(super) fn base_index_covers_suppressed_model_unique(
    base: &Table,
    base_idx: &Index,
    want: &Table,
) -> bool {
    let Some(base_key) = full_unique_key_columns(base_idx) else {
        return false;
    };
    want.indexes.iter().any(|w| {
        // A same-named desired index is matched by name, so only a differently-named
        // desired unique over the same key set counts.
        w.unique
            && !base.indexes.iter().any(|b| b.name == w.name)
            && full_unique_key_columns(w).is_some_and(|wk| wk == base_key)
    })
}

pub(super) fn diff_indexes(
    table: &str,
    base: &Table,
    want: &Table,
    skipped: &BTreeSet<String>,
    opts: DiffOptions,
    backend: Backend,
    changes: &mut Vec<SchemaChange>,
) {
    let base_by_name: BTreeMap<&str, &Index> =
        base.indexes.iter().map(|i| (i.name.as_str(), i)).collect();
    let want_by_name: BTreeMap<&str, &Index> =
        want.indexes.iter().map(|i| (i.name.as_str(), i)).collect();
    // Columns this diff drops. SQLite rejects `DROP COLUMN` on a column an index uses, so such
    // an index, even a retained one, is dropped first (`DropIndex` is ordered before
    // `DropColumn`).
    let want_col_names: BTreeSet<&str> = want.columns.iter().map(|c| c.name.as_str()).collect();
    let dropped_columns: Vec<&str> = base
        .columns
        .iter()
        .map(|c| c.name.as_str())
        .filter(|n| !want_col_names.contains(n) && !skipped.contains(*n))
        .collect();

    for want_idx in &want.indexes {
        match base_by_name.get(want_idx.name.as_str()) {
            None => {
                // In a model diff, a desired unique index already enforced by a baseline
                // unique index under another name is satisfied. An `AddIndex` would be
                // redundant and `guard_plan` would refuse it on a populated table. Authoritative
                // diffs skip this: a brownfield constraint index matches by name there.
                if !opts.definitions_authoritative
                    && baseline_satisfies_desired_unique(base, want_idx)
                {
                    continue;
                }
                changes.push(SchemaChange::AddIndex {
                    table: table.to_owned(),
                    index: want_idx.clone(),
                });
            }
            Some(base_idx) => {
                // Either side has a `definition`. In an introspection diff both sides are
                // authoritative, so the pair falls through to the equivalence check.
                let involves_definition =
                    base_idx.definition.is_some() || want_idx.definition.is_some();
                if involves_definition && !opts.definitions_authoritative {
                    // Model diff: the model cannot express the definition, so the baseline
                    // index is retained (the drop loop skips names still in `want`). If it
                    // does not fully cover a desired unique index (partial, expression, or
                    // other columns), add the desired index alongside it.
                    if want_idx.unique && !baseline_satisfies_desired_unique(base, want_idx) {
                        changes.push(SchemaChange::AddIndex {
                            table: table.to_owned(),
                            index: want_idx.clone(),
                        });
                    }
                    continue;
                }
                if !indexes_equivalent(base_idx, want_idx) {
                    changes.push(SchemaChange::DropIndex {
                        table: table.to_owned(),
                        index: (*base_idx).clone(),
                    });
                    changes.push(SchemaChange::AddIndex {
                        table: table.to_owned(),
                        index: want_idx.clone(),
                    });
                }
            }
        }
    }

    for base_idx in &base.indexes {
        if want_by_name.contains_key(base_idx.name.as_str())
            || base_idx.columns.iter().any(|c| skipped.contains(c))
        {
            continue;
        }
        // SQLite rejects `DROP COLUMN` while an index uses the column, so drop that index first,
        // overriding retention below; the down leg recreates it after the column. Postgres
        // cascade-drops it and restores it on rollback via `retained_indexes_depending_on_any`;
        // an explicit `DropIndex` there would double-drop.
        let orphaned_by_column_drop = backend == Backend::Sqlite
            && dropped_columns
                .iter()
                .any(|c| index_depends_on_column(base_idx, c, backend));
        // In a model diff, retain an index the model cannot express (a `definition`), or one
        // that enforces a model `#[unique]` whose `AddIndex` was suppressed: dropping it would
        // remove the only enforcement. Introspection diffs match by name and retain neither.
        let retain = !opts.definitions_authoritative
            && !orphaned_by_column_drop
            && (base_idx.definition.is_some()
                || base_index_covers_suppressed_model_unique(base, base_idx, want));
        if retain {
            continue;
        }
        changes.push(SchemaChange::DropIndex {
            table: table.to_owned(),
            index: base_idx.clone(),
        });
    }
}

/// Diff a table's checks — **add only** (rule A: a baseline-only check is never
/// dropped, because the parser cannot fabricate enum checks and so cannot prove
/// the check was removed).
pub(super) fn diff_checks(
    table: &str,
    base: &Table,
    want: &Table,
    changes: &mut Vec<SchemaChange>,
) {
    for want_check in &want.checks {
        if !base.checks.iter().any(|c| c == want_check) {
            changes.push(SchemaChange::AddCheck {
                table: table.to_owned(),
                check: want_check.clone(),
            });
        }
    }
}

/// The set of column names the parser skipped for `table` (rule E): a
/// [`SchemaDiagnostic`](crate::schema::parse::SchemaDiagnostic) whose resolved
/// table name equals `table` contributes its field name. Such a baseline column
/// is "present but unmodelled" and must not be diffed as a drop.
///
/// The match is on the diagnostic's resolved `table` (the `#[model(table =
/// "...")]` override or the convention name), recorded at parse time — never a
/// re-derivation of the convention name from `model`, which would miss a custom
/// table name and let a real baseline column be diffed as a data-losing drop.
pub(super) fn skipped_columns(
    table: &str,
    desired: &ParsedSchema,
) -> std::collections::BTreeSet<String> {
    desired
        .diagnostics
        .iter()
        .filter(|d| d.table == table)
        .map(|d| d.field.clone())
        .collect()
}

/// Infer the plan's backend from the (provider-locked) tables. The caller
/// guarantees both sides share a backend via `ensure_backend_matches`; defaulting
/// to Postgres only matters for the (backendless) empty-vs-empty case.
pub(super) fn plan_backend(baseline: &[Table], desired: &ParsedSchema) -> Backend {
    desired
        .tables
        .first()
        .or_else(|| baseline.first())
        .map_or(Backend::Postgres, |t| t.backend)
}

// ---------------------------------------------------------------------------
// Policy guard
// ---------------------------------------------------------------------------

/// The refusal for the first [`SchemaChange::ForeignKeyChange`] in `plan`.
pub(super) fn foreign_key_change_error(plan: &MigrationPlan) -> Option<DiffError> {
    plan.changes.iter().find_map(|c| match c {
        SchemaChange::ForeignKeyChange {
            table,
            column,
            from,
            to,
        } => Some(DiffError::ForeignKeyChange {
            table: table.clone(),
            column: column.clone(),
            from: from.clone(),
            to: to.clone(),
        }),
        _ => None,
    })
}
