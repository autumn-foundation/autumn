//! Refuse a plan that would lose data or fail on the database.

use std::collections::{BTreeMap, BTreeSet};

use autumn_schema_core::{Backend, ColumnType};

use crate::schema::table_ref::named_schema;

use super::compute::foreign_key_change_error;
use super::render::fk_constraint_name;
use super::{DestructiveOp, DiffError, DiffOptions, MigrationPlan, SchemaChange};

/// Policy guard, run AFTER [`diff_schema`] by the command. Refuses a plan that is
/// structurally computable but unsafe to emit unless permitted.
///
/// Guard order (most specific / most dangerous first, so the user sees the most
/// actionable message): **`PrimaryKeyChange` → `ForeignKeyChange` →
/// `PossibleRename` → `Destructive`**. `--allow-destructive` overrides the rename
/// and destructive tiers; a primary-key change and a foreign-key retarget have no
/// override.
///
/// # Errors
///
/// Returns a [`DiffError`] describing the first refusal; `Ok(())` for an
/// emittable plan (including the empty no-op plan).
///
/// [`diff_schema`]: super::compute::diff_schema
pub fn guard_plan(plan: &MigrationPlan, opts: DiffOptions) -> Result<(), DiffError> {
    // 0. An unsafe `#[renamed_from]` hint or table schema — no override.
    find_rename_conflict(plan).map_or(Ok(()), Err)?;
    find_table_schema_conflict(plan).map_or(Ok(()), Err)?;

    // 1. Primary-key change — no override.
    if let Some(table) = plan.changes.iter().find_map(|c| match c {
        SchemaChange::PrimaryKeyChange { table } => Some(table.clone()),
        _ => None,
    }) {
        return Err(DiffError::PrimaryKeyChange { table });
    }

    // 2. Foreign-key change — no override (there is no safe drop+recreate).
    if let Some(err) = foreign_key_change_error(plan) {
        return Err(err);
    }

    // 2a. Identity-generation change — no override (needs ADD/DROP/SET GENERATED). Only an
    //     authoritative diff produces it.
    if let Some(err) = find_identity_change_block(plan) {
        return Err(err);
    }

    // 2b. Foreign key added to a pre-existing column — no override. The DB may already carry
    //     the `<table>_<column>_fkey` constraint, so `ADD CONSTRAINT` could collide.
    if let Some((table, column)) = plan.changes.iter().find_map(|c| match c {
        SchemaChange::AddForeignKeyToExistingColumn { table, column } => {
            Some((table.clone(), column.clone()))
        }
        _ => None,
    }) {
        return Err(DiffError::AddForeignKeyToPreexistingColumn { table, column });
    }

    // 2c. Create of a table whose model has parser-skipped fields — no override. The DDL
    //     would omit columns the model queries.
    if let Some((table, fields)) = plan.changes.iter().find_map(|c| match c {
        SchemaChange::CreateTableBlockedBySkippedField { table, fields } => {
            Some((table.clone(), fields.clone()))
        }
        _ => None,
    }) {
        return Err(DiffError::CreateTableWithSkippedField { table, fields });
    }

    // 3. Drop of a table a retained table still references — no override (even
    //    --allow-destructive cannot break another table's integrity).
    if let Some(err) = find_inbound_fk_block(plan) {
        return Err(err);
    }

    // 4. Non-implicit column type conversion (pg) — no override; it needs a `USING` clause.
    if let Some(err) = find_non_implicit_conversion(plan) {
        return Err(err);
    }

    // 4b. Column type change on an FK-bound column — no override. PG rejects `ALTER COLUMN
    //     ... TYPE` on either end of an FK and there is no drop+recreate path for the
    //     constraint. Catches even the implicit widenings guard 4 allows.
    if let Some(err) = find_fk_type_change_block(plan) {
        return Err(err);
    }

    // 4c. Generated identifier over Postgres's 63-byte limit, or a duplicate — no override.
    //     PG silently truncates long names, which can then collide on apply.
    if let Some(err) = find_identifier_limit_violation(plan) {
        return Err(err);
    }

    // 5. Possible rename — overridable. Checked before the required-column guard so a
    //    rename-shaped drop+add reports the `#[renamed_from]` advice, not "add a default".
    if !opts.allow_destructive
        && let Some(err) = find_possible_rename(plan)
    {
        return Err(err);
    }

    // 6. Required column (NOT NULL, no default) added to an existing table — no override.
    //    It fails on any non-empty table and there is no backfill value. Guards 6-6c are not
    //    destructive, so they run before the `allow_destructive` short-circuit. A brand-new
    //    `CreateTable` is empty and never matches.
    if let Some((table, column)) = plan.changes.iter().find_map(|c| match c {
        SchemaChange::AddColumn { table, column }
            if !column.nullable && column.default.is_none() =>
        {
            Some((table.clone(), column.name.clone()))
        }
        _ => None,
    }) {
        return Err(DiffError::RequiredColumnWithoutDefault { table, column });
    }

    // 6b. `SET NOT NULL` on an existing nullable column — no override. It fails on any
    //     existing NULL and there is no backfill value.
    if let Some((table, column)) = plan.changes.iter().find_map(|c| match c {
        SchemaChange::SetNotNull { table, column } => Some((table.clone(), column.clone())),
        _ => None,
    }) {
        return Err(DiffError::SetNotNullRequiresBackfill { table, column });
    }

    // 6c. Unique index on columns that all pre-existed — no override. It fails on any
    //     existing duplicate. An index touching a newly added (all-NULL) column is safe.
    if let Some(err) = find_unique_index_requires_dedup(plan) {
        return Err(err);
    }

    if opts.allow_destructive {
        return Ok(());
    }

    // 7. Destructive drops.
    let destructive_ops: Vec<DestructiveOp> = plan
        .changes
        .iter()
        .filter_map(|c| match c {
            SchemaChange::DropTable(t) => Some(DestructiveOp::Table(t.name.clone())),
            SchemaChange::DropColumn { table, column } => Some(DestructiveOp::Column {
                table: table.clone(),
                column: column.name.clone(),
            }),
            _ => None,
        })
        .collect();
    if !destructive_ops.is_empty() {
        let summary = destructive_ops
            .iter()
            .map(|op| match op {
                DestructiveOp::Table(t) => format!("DROP TABLE {t}"),
                DestructiveOp::Column { table, column } => {
                    format!("DROP COLUMN {table}.{column}")
                }
            })
            .collect::<Vec<_>>()
            .join("; ");
        return Err(DiffError::Destructive {
            summary,
            ops: destructive_ops,
        });
    }

    Ok(())
}

/// The [`DiffError::TableSchema`] refusal for the first
/// [`SchemaChange::TableSchemaConflict`] marker in `plan`, if any.
pub(super) fn find_table_schema_conflict(plan: &MigrationPlan) -> Option<DiffError> {
    plan.changes.iter().find_map(|c| match c {
        SchemaChange::TableSchemaConflict { table, reason } => Some(DiffError::TableSchema {
            table: table.clone(),
            reason: reason.clone(),
        }),
        _ => None,
    })
}

/// The [`DiffError::RenameConflict`] refusal for the first
/// [`SchemaChange::RenameConflict`] marker in `plan`, if any.
pub(super) fn find_rename_conflict(plan: &MigrationPlan) -> Option<DiffError> {
    plan.changes.iter().find_map(|c| match c {
        SchemaChange::RenameConflict { table, reason } => Some(DiffError::RenameConflict {
            table: table.clone(),
            reason: reason.clone(),
        }),
        _ => None,
    })
}

/// The [`DiffError::IdentityChange`] refusal for the first
/// [`SchemaChange::IdentityChange`] marker in `plan`, if any.
pub(super) fn find_identity_change_block(plan: &MigrationPlan) -> Option<DiffError> {
    plan.changes.iter().find_map(|c| match c {
        SchemaChange::IdentityChange { table, column } => Some(DiffError::IdentityChange {
            table: table.clone(),
            column: column.clone(),
        }),
        _ => None,
    })
}

/// The [`DiffError::DropTableInboundReference`] refusal for the first
/// [`SchemaChange::DropTableBlockedByInboundFk`] marker in `plan`, if any.
pub(super) fn find_inbound_fk_block(plan: &MigrationPlan) -> Option<DiffError> {
    plan.changes.iter().find_map(|c| match c {
        SchemaChange::DropTableBlockedByInboundFk {
            table,
            referencing_table,
            referencing_column,
        } => Some(DiffError::DropTableInboundReference {
            table: table.clone(),
            referencing_table: referencing_table.clone(),
            referencing_column: referencing_column.clone(),
        }),
        _ => None,
    })
}

/// The [`DiffError::TypeChangeOnForeignKeyColumn`] refusal for the first
/// [`SchemaChange::AlterColumnTypeBlockedByFk`] marker in `plan`, if any.
/// Postgres-only: on `SQLite` an FK-bound type change is safely expressed by the
/// table-recreate path (the plan still carries the real `AlterColumnType`
/// alongside the blocked marker, and the rebuild applies it while preserving the
/// inline `REFERENCES`), so the guard stays out of the `SQLite` boundary.
pub(super) fn find_fk_type_change_block(plan: &MigrationPlan) -> Option<DiffError> {
    if plan.backend != Backend::Postgres {
        return None;
    }
    plan.changes.iter().find_map(|c| match c {
        SchemaChange::AlterColumnTypeBlockedByFk { table, column } => {
            Some(DiffError::TypeChangeOnForeignKeyColumn {
                table: table.clone(),
                column: column.clone(),
            })
        }
        _ => None,
    })
}

/// The [`DiffError::UniqueIndexRequiresDedup`] refusal for the first unique
/// `AddIndex` in `plan` whose indexed columns ALL pre-existed on the table — none
/// is a column being added in this same plan.
///
/// An `AddIndex` is produced by [`diff_indexes`] only for a both-present
/// (pre-existing) table; a brand-new table's indexes ride inline on its
/// [`SchemaChange::CreateTable`] and never reach this path — so a unique
/// `AddIndex` already implies the table pre-exists and may hold rows. It is unsafe
/// (existing rows may contain duplicates that fail `CREATE UNIQUE INDEX`) UNLESS
/// at least one indexed column is newly added in this plan (an `AddColumn`): a
/// new column is NULL in every existing row, and Postgres treats NULLs as
/// distinct in a unique index, so the existing rows cannot conflict.
///
/// [`diff_indexes`]: super::compute::diff_indexes
pub(super) fn find_unique_index_requires_dedup(plan: &MigrationPlan) -> Option<DiffError> {
    let added: BTreeSet<(&str, &str)> = plan
        .changes
        .iter()
        .filter_map(|c| match c {
            SchemaChange::AddColumn { table, column } => {
                Some((table.as_str(), column.name.as_str()))
            }
            _ => None,
        })
        .collect();
    plan.changes.iter().find_map(|c| match c {
        SchemaChange::AddIndex { table, index } if index.unique => {
            let touches_new_column = index
                .columns
                .iter()
                .any(|col| added.contains(&(table.as_str(), col.as_str())));
            (!touches_new_column).then(|| DiffError::UniqueIndexRequiresDedup {
                table: table.clone(),
                index: index.name.clone(),
            })
        }
        _ => None,
    })
}

/// Postgres's identifier byte limit (`NAMEDATALEN - 1`). Names longer than this are
/// silently truncated on apply.
pub(super) const PG_MAX_IDENTIFIER_BYTES: usize = 63;

/// The identifiers this engine generates for a plan, in change order: the
/// `{table}_{column}_fkey` FK-constraint name for each [`SchemaChange::AddForeignKey`]
/// (rendered as `ADD CONSTRAINT` up / `DROP CONSTRAINT` down, both from this same
/// derivation), and every index name emitted as a top-level `CREATE INDEX` — the
/// [`SchemaChange::AddIndex`] index name plus each index on a [`SchemaChange::CreateTable`].
/// These are exactly the names Postgres would truncate to 63 bytes.
pub(super) fn generated_identifiers(plan: &MigrationPlan) -> Vec<(String, String)> {
    // `(schema, name)`: two relations of one name can live in two schemas. The
    // schema is empty for a table in the default schema.
    let schema_of = |table: &str| {
        table
            .rsplit_once('.')
            .map(|(schema, _)| schema.to_owned())
            .unwrap_or_default()
    };
    let mut names = Vec::new();
    for change in &plan.changes {
        match change {
            SchemaChange::AddForeignKey { table, column, .. } => {
                // Bounded by `bounded_pg_identifier`, like the emitters, so it never trips
                // the length guard.
                names.push((schema_of(table), fk_constraint_name(table, column)));
            }
            SchemaChange::AddIndex { table, index }
            | SchemaChange::RenameIndex { table, index, .. } => {
                names.push((schema_of(table), index.name.clone()));
            }
            SchemaChange::CreateTable(table) => {
                let schema = named_schema(table).unwrap_or_default().to_owned();
                names.extend(
                    table
                        .indexes
                        .iter()
                        .map(|i| (schema.clone(), i.name.clone())),
                );
            }
            _ => {}
        }
    }
    names
}

/// `name` truncated to at most `max` bytes, on a UTF-8 char boundary.
pub(super) fn truncate_to_bytes(name: &str, max: usize) -> &str {
    if name.len() <= max {
        return name;
    }
    let mut end = max;
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

/// `name` truncated to Postgres's 63-byte identifier limit, on a UTF-8 char boundary
/// (PG truncates by byte; generated names are ASCII, but stay codepoint-safe anyway).
pub(super) fn truncate_pg_identifier(name: &str) -> &str {
    truncate_to_bytes(name, PG_MAX_IDENTIFIER_BYTES)
}

/// A short, deterministic 8-hex-char digest of `raw`, for collision-resistant
/// identifier suffixing.
///
/// Uses a hand-rolled FNV-1a 64-bit hash (fully specified, dependency-free) rather
/// than `DefaultHasher`, whose output is not guaranteed stable across Rust versions —
/// this schema emitter must derive the same suffix on every toolchain, and the up and
/// down renderers must agree.
pub(super) fn short_identifier_hash(raw: &str) -> String {
    let digest = fnv1a_64(raw.as_bytes());
    format!("{digest:016x}")[..8].to_owned()
}

/// FNV-1a 64-bit hash of `bytes` (offset basis `0xcbf29ce484222325`, prime
/// `0x100000001b3`), fully specified so the digest is deterministic everywhere.
pub(super) const fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let prime: u64 = 0x0000_0100_0000_01b3;
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(prime);
        i += 1;
    }
    hash
}

/// A Postgres-safe (`≤ 63`-byte) identifier for `raw`.
///
/// Returns `raw` unchanged when it already fits, so short names — the common case —
/// are byte-stable. An over-limit name is truncated and suffixed with
/// `_<8-hex-hash>` of the **full untruncated** name, yielding a deterministic,
/// collision-resistant identifier that always fits. Applied only to
/// engine-generated FK-constraint names (safe to rename), never to parser-provided
/// index names.
pub(super) fn bounded_pg_identifier(raw: &str) -> String {
    if raw.len() <= PG_MAX_IDENTIFIER_BYTES {
        return raw.to_owned();
    }
    let hash = short_identifier_hash(raw);
    // suffix is "_" + 8 hex chars = 9 bytes; leave room for it within the 63 limit.
    let head_budget = PG_MAX_IDENTIFIER_BYTES - (hash.len() + 1);
    let head = truncate_to_bytes(raw, head_budget);
    format!("{head}_{hash}")
}

/// The [`DiffError::GeneratedIdentifierTooLong`] refusal when the plan generates an
/// FK-constraint or index identifier over Postgres's 63-byte limit, two distinct
/// generated names that collide after truncation to 63 bytes, or two generated names
/// that are *exactly* identical. Postgres-only — `SQLite` does not truncate identifiers
/// to a short limit, so the truncation hazard does not apply there (an exact-duplicate
/// relation name would still be rejected, but the parser only produces the colliding
/// `idx_<table>_<field>_unique` shape for a Postgres plan).
pub(super) fn find_identifier_limit_violation(plan: &MigrationPlan) -> Option<DiffError> {
    if plan.backend != Backend::Postgres {
        return None;
    }
    // A rename target comes from the models, so it has no length limit there.
    if let Some(name) = plan.changes.iter().find_map(|c| match c {
        SchemaChange::RenameTable { to, .. } | SchemaChange::RenameColumn { to, .. }
            if to.len() > PG_MAX_IDENTIFIER_BYTES =>
        {
            Some(to.clone())
        }
        _ => None,
    }) {
        return Some(DiffError::GeneratedIdentifierTooLong { name });
    }
    let mut by_truncated: BTreeMap<(String, String), String> = BTreeMap::new();
    for (schema, name) in generated_identifiers(plan) {
        // PG would truncate it silently. This also catches every collision between
        // distinct names after truncation, since one of them must be over the limit.
        if name.len() > PG_MAX_IDENTIFIER_BYTES {
            return Some(DiffError::GeneratedIdentifierTooLong { name });
        }
        // Every name here fits, so this fires on an exact duplicate (a `#[unique] foo` field
        // and a `foo_unique` field both yield `idx_<table>_foo_unique`), which PG rejects as
        // a duplicate relation. Do not skip the `prev == name` case: it is the hazard.
        if by_truncated
            .insert(
                (schema, truncate_pg_identifier(&name).to_owned()),
                name.clone(),
            )
            .is_some()
        {
            return Some(DiffError::GeneratedIdentifierTooLong { name });
        }
    }
    None
}

/// The [`DiffError::PossibleRename`] refusal for the first both-present table that
/// both dropped and added column(s) — the ambiguous drop+add that might be a
/// rename. Grouped in a `BTreeMap` so the reported table is deterministic
/// (sorted). The caller only consults this when `--allow-destructive` is off.
pub(super) fn find_possible_rename(plan: &MigrationPlan) -> Option<DiffError> {
    let mut per_table: BTreeMap<String, (Vec<String>, Vec<String>)> = BTreeMap::new();
    for change in &plan.changes {
        match change {
            SchemaChange::DropColumn { table, column } => {
                per_table
                    .entry(table.clone())
                    .or_default()
                    .0
                    .push(column.name.clone());
            }
            SchemaChange::AddColumn { table, column } => {
                per_table
                    .entry(table.clone())
                    .or_default()
                    .1
                    .push(column.name.clone());
            }
            _ => {}
        }
    }
    per_table
        .into_iter()
        .find(|(_, (dropped, added))| !dropped.is_empty() && !added.is_empty())
        .map(|(table, (dropped, added))| DiffError::PossibleRename {
            table,
            dropped,
            added,
        })
}

/// The [`DiffError::NonImplicitTypeConversion`] refusal for the first
/// non-implicit `AlterColumnType` in `plan`, if any. Postgres-only: on `SQLite`
/// every `AlterColumnType` is realised by the table-recreate path (which restates
/// the whole column shape, so an implicit-vs-explicit cast distinction does not
/// apply), so the classifier stays out of the `SQLite` boundary.
pub(super) fn find_non_implicit_conversion(plan: &MigrationPlan) -> Option<DiffError> {
    if plan.backend != Backend::Postgres {
        return None;
    }
    plan.changes.iter().find_map(|c| match c {
        SchemaChange::AlterColumnType {
            table,
            column,
            from,
            to,
        } if !is_implicit_pg_type_cast(from, to) => Some(DiffError::NonImplicitTypeConversion {
            table: table.clone(),
            column: column.clone(),
            from: from.sql_type(plan.backend),
            to: to.sql_type(plan.backend),
        }),
        _ => None,
    })
}

/// True when PG casts `from` → `to` **implicitly**, without a `USING`
/// clause — the only type changes this slice renders as a bare
/// `ALTER COLUMN ... TYPE`. Deliberately conservative: only the lossless numeric
/// widenings PG auto-casts (`int4` → `int8`, `float4` → `float8`). Every other
/// pair (e.g. `TEXT` → `INTEGER`/`UUID`, `BOOLEAN` → `INTEGER`, `NUMERIC`
/// narrowing) needs a manual `USING` migration and is refused by [`guard_plan`].
/// The IR does not distinguish `TEXT` from a `VARCHAR` family, so no string
/// widening pair exists to admit here.
pub(super) const fn is_implicit_pg_type_cast(from: &ColumnType, to: &ColumnType) -> bool {
    matches!(
        (from, to),
        (ColumnType::Int32, ColumnType::Int64) | (ColumnType::Float32, ColumnType::Float64)
    )
}

// ---------------------------------------------------------------------------
// SQL emission (pg + sqlite)
// ---------------------------------------------------------------------------
