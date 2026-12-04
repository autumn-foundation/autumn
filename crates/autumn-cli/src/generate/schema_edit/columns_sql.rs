//! SQL for migrations that add, remove or encrypt columns.

use std::fmt::Write as _;

use autumn_web::config::DatabaseBackend;

use crate::generate::GenerateError;
use crate::generate::dsl::{Field, FieldConstraints, FieldKind};
use crate::generate::prior_index::PriorIndex;

use super::create_sql::{column_check_suffix, unique_index_name, unique_index_sql};
use super::existing_schema_columns;

/// Result of inferring a migration shape from its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationShape {
    /// `AddXxxYyyToZZZ` — emit `ALTER TABLE … ADD COLUMN` per field.
    AddColumns { table: String },
    /// `RemoveXxxYyyFromZZZ` — emit `ALTER TABLE … DROP COLUMN` per field.
    RemoveColumns { table: String },
    /// `AddSearchTo<Table>` or `AddSearchableTo<Table>` or `AddSearchVectorTo<Table>`
    AddSearch { table: String },
    /// `Encrypt<Columns>On<Table>` — convert existing plaintext column(s) to
    /// at-rest encrypted (#805). Emits a documented offline-backfill migration
    /// and a rollback that restores plaintext from ciphertext given the keys.
    EncryptColumns { table: String, columns: Vec<String> },
    /// Anything else — emit empty `up.sql` / `down.sql` files.
    Empty,
}

/// Inspect a migration name (`PascalCase` from the CLI) and decide what shape
/// of SQL to emit.
#[must_use]
pub fn detect_migration_shape(pascal_name: &str) -> MigrationShape {
    if let Some(rest) = pascal_name.strip_prefix("AddSearchTo")
        && rest.chars().next().is_some_and(char::is_uppercase)
    {
        return MigrationShape::AddSearch {
            table: normalize_table_name(rest),
        };
    }
    if let Some(rest) = pascal_name.strip_prefix("AddSearchableTo")
        && rest.chars().next().is_some_and(char::is_uppercase)
    {
        return MigrationShape::AddSearch {
            table: normalize_table_name(rest),
        };
    }
    if let Some(rest) = pascal_name.strip_prefix("AddSearchVectorTo")
        && rest.chars().next().is_some_and(char::is_uppercase)
    {
        return MigrationShape::AddSearch {
            table: normalize_table_name(rest),
        };
    }

    if let Some(rest) = pascal_name.strip_prefix("Encrypt")
        && rest.chars().next().is_some_and(char::is_uppercase)
        && let Some((cols, table)) = split_on_keyword(rest, "On")
    {
        // One column per encryption migration (`EncryptApiTokenOnAccounts`); authors can edit
        // the emitted file to backfill more.
        return MigrationShape::EncryptColumns {
            table: normalize_table_name(&table),
            columns: vec![crate::generate::naming::pascal_to_snake(&cols)],
        };
    }

    if let Some(rest) = pascal_name.strip_prefix("Add")
        && let Some((_, table)) = split_on_keyword(rest, "To")
    {
        return MigrationShape::AddColumns {
            table: normalize_table_name(&table),
        };
    }
    if let Some(rest) = pascal_name.strip_prefix("Remove")
        && let Some((_, table)) = split_on_keyword(rest, "From")
    {
        return MigrationShape::RemoveColumns {
            table: normalize_table_name(&table),
        };
    }
    MigrationShape::Empty
}

/// Snake-case the supplied table name, pluralising it if it isn't already
/// plural. `Posts` → `posts`; `Post` → `posts`.
pub(super) fn normalize_table_name(table_pascal: &str) -> String {
    let snake = crate::generate::naming::pascal_to_snake(table_pascal);
    if snake.ends_with('s') {
        snake
    } else {
        crate::generate::naming::pluralize(&snake)
    }
}

/// Split `XxxYyy<keyword>Zzz` into (`XxxYyy`, `Zzz`) where `<keyword>` is
/// `"To"` or `"From"` and starts a new `PascalCase` chunk.
pub(super) fn split_on_keyword(s: &str, keyword: &str) -> Option<(String, String)> {
    let mut idx = 0;
    while let Some(found) = s[idx..].find(keyword) {
        let abs = idx + found;
        // The keyword must start a `PascalCase` chunk: preceded by a lowercase letter, a digit
        // or the start of the string, and followed by an uppercase letter.
        let prev_ok = abs == 0
            || s.as_bytes()[abs - 1].is_ascii_lowercase()
            || s.as_bytes()[abs - 1].is_ascii_digit();
        let after_idx = abs + keyword.len();
        let after_ok = s
            .as_bytes()
            .get(after_idx)
            .is_some_and(u8::is_ascii_uppercase);
        if prev_ok && after_ok {
            return Some((s[..abs].to_owned(), s[after_idx..].to_owned()));
        }
        idx = abs + 1;
    }
    None
}

/// `fields`, extended with a placeholder [`Field`] per column `table`
/// already declares in `existing_schema` (see [`existing_schema_columns`])
/// that isn't already in `fields`. Only `name` is meaningful on the
/// placeholders — [`unique_index_name`]'s collision check is the only thing
/// that consumes this combined list, and it only ever looks at `.name`.
pub(super) fn fields_with_existing_schema_columns(
    fields: &[Field],
    existing_schema: &str,
    table: &str,
) -> Vec<Field> {
    let mut combined = fields.to_vec();
    for name in existing_schema_columns(existing_schema, table) {
        if !combined.iter().any(|f| f.name == name) {
            combined.push(Field {
                name,
                kind: FieldKind::String,
                nullable: false,
                variants: Vec::new(),
                unique: false,
                constraints: FieldConstraints::default(),
                state_machine: None,
            });
        }
    }
    combined
}

/// SQL for adding columns to a table.
///
/// Prepends an `autumn-safety` comment for `NOT NULL` columns that have no
/// `DEFAULT` — those require a backfill or a default before the constraint can
/// be added safely on a live table.
///
/// `existing_schema` is `src/schema.rs`'s current content (or `""` if
/// unavailable) — passed through to [`fields_with_existing_schema_columns`]
/// so a `unique` field's index name can't collide with a plain index on some
/// other, already-existing column from an earlier migration (issue #1032
/// review follow-up).
// Test-only Postgres wrapper; production calls `add_columns_up_sql_for`. Postgres never
// rejects, so this unwraps.
#[cfg(test)]
#[must_use]
pub fn add_columns_up_sql(table: &str, fields: &[Field], existing_schema: &str) -> String {
    add_columns_up_sql_for(DatabaseBackend::Postgres, table, fields, existing_schema)
        .expect("Postgres ADD COLUMN generation never rejects")
}

/// `add_columns_up_sql` for a specific database `backend` (issue #1614). The
/// Postgres path stays byte-for-byte identical; the `SQLite` path emits
/// `SQLite`-valid column types via [`crate::generate::dsl::Field::sql_column_type_for`].
///
/// # Errors
/// Returns a generate-time rejection (issue #1614 AC #4) when the `backend` is
/// `SQLite` and a `NOT NULL` column has no default: `SQLite` rejects
/// `ALTER TABLE … ADD COLUMN … NOT NULL` without a `DEFAULT` once the table has
/// rows, so the migration would fail to apply. `generate migration Add…To…`
/// has no way to attach a column default, so every `NOT NULL` added column is
/// rejected on `SQLite` — the user must make the field nullable (or move it
/// into the table's `CREATE TABLE`, where `NOT NULL` is fine on `SQLite`). The
/// Postgres path never rejects and stays byte-for-byte identical.
pub fn add_columns_up_sql_for(
    backend: DatabaseBackend,
    table: &str,
    fields: &[Field],
    existing_schema: &str,
) -> Result<String, GenerateError> {
    let collision_fields = fields_with_existing_schema_columns(fields, existing_schema, table);
    let mut out = String::new();
    for f in fields {
        // A `position` column cannot be retrofit here: `NOT NULL` with no backfill would give
        // every existing row the same value and break the contiguous `0..len-1` invariant.
        if f.kind.is_position() {
            return Err(GenerateError::Config(format!(
                "cannot add `position` column `{}` to table `{table}` via `generate migration \
                 Add...To...`: an existing table's rows would all need a contiguous `0..len-1` \
                 backfill, which this codegen path does not generate. Add the `position` field \
                 when first scaffolding the model (`generate model`/`generate scaffold`), or \
                 hand-write a migration that adds the column and backfills it with \
                 `ROW_NUMBER() OVER (...) - 1` before making it NOT NULL.",
                f.name
            )));
        }
        // SQLite rejects `ADD COLUMN … NOT NULL` without a DEFAULT (#1614), and this path carries
        // no per-field default, so such a column is refused at generate time.
        //
        // Two columns default themselves, backfilling existing rows in one statement, so they need
        // neither the blocking-safety banner nor the SQLite refusal: `lock_version` takes
        // `DEFAULT 0` (#1318; `New{Model}` never names it, so a bare NOT NULL would fail every
        // INSERT), and `{translatable}` takes `'{}'` (#1384).
        let lock_version_default = crate::generate::model::is_lock_version_column(f);
        let inherent_default = f.sql_default();
        let has_default = lock_version_default || inherent_default.is_some();
        if backend == DatabaseBackend::Sqlite && !f.nullable && !has_default {
            return Err(crate::generate::sqlite_add_not_null_without_default_error(
                table, &f.name,
            ));
        }
        if !f.nullable && !has_default {
            let _ = writeln!(
                out,
                "-- autumn-safety: potentially-blocking \
                 -- add a DEFAULT or backfill existing rows before enforcing NOT NULL"
            );
        }
        let _ = write!(
            out,
            "ALTER TABLE {table} ADD COLUMN {} {} {}",
            f.name,
            f.sql_column_type_for(backend),
            f.sql_nullability()
        );
        if lock_version_default {
            out.push_str(" DEFAULT 0");
        } else if let Some(default) = inherent_default {
            let _ = write!(out, " DEFAULT {default}");
        }
        if let Some(target) = f.reference_table() {
            let _ = write!(out, " REFERENCES {target}(id)");
        }
        if let Some(check) = column_check_suffix(f, backend) {
            let _ = write!(out, " {check}");
        }
        out.push_str(";\n");
        // A `unique` field's own unique index covers lookups, so a unique reference gets no plain
        // auto-index (#1032).
        if f.kind.is_reference() && !f.unique {
            // Postgres drops this index with the column. SQLite refuses to drop an indexed column,
            // so `add_columns_down_sql_for` drops `idx_<table>_<col>` first.
            let _ = writeln!(
                out,
                "CREATE INDEX idx_{table}_{} ON {table} ({});",
                f.name, f.name
            );
        }
        if f.unique {
            // As above: SQLite needs an explicit DROP INDEX in `add_columns_down_sql_for`.
            out.push_str(&unique_index_sql(table, &f.name, &collision_fields));
        }
    }
    Ok(out)
}

/// `down.sql` companion to [`add_columns_up_sql`]. Postgres-default wrapper
/// retained for the test suite; production calls the backend-aware
/// [`add_columns_down_sql_for`].
#[cfg(test)]
#[must_use]
pub fn add_columns_down_sql(table: &str, fields: &[Field]) -> String {
    add_columns_down_sql_for(DatabaseBackend::Postgres, table, fields, "")
}

/// `add_columns_down_sql` for a specific database `backend` (issue #1614).
///
/// On `SQLite`, [`add_columns_up_sql_for`] emits a `CREATE INDEX` for an added
/// nullable `references` field or a `unique` field, but `SQLite` refuses to
/// `DROP COLUMN` while an index still references it (`cannot drop column: used
/// in an index`). So on the `SQLite` path this emits `DROP INDEX <name>;` for
/// each index the up path created for a field, **before** its `DROP COLUMN`,
/// reusing the exact index-name derivation the up path used (`idx_<table>_<col>`
/// for a plain `references` index, [`unique_index_name`] for a `unique` index).
///
/// Postgres cascades index drops with the column automatically, so its output
/// stays byte-for-byte identical to the legacy `DROP COLUMN`-only rollback (no
/// explicit `DROP INDEX`). `existing_schema` mirrors [`add_columns_up_sql_for`]
/// so a `unique` field's index name matches the one the up path generated.
#[must_use]
pub fn add_columns_down_sql_for(
    backend: DatabaseBackend,
    table: &str,
    fields: &[Field],
    existing_schema: &str,
) -> String {
    let collision_fields = fields_with_existing_schema_columns(fields, existing_schema, table);
    let mut out = String::new();
    for f in fields.iter().rev() {
        // SQLite: drop the up path's index first. Only nullable fields reach here, and the up
        // path indexes exactly a `unique` field or a non-unique `references` field.
        if backend == DatabaseBackend::Sqlite {
            if f.unique {
                let name = unique_index_name(table, &f.name, &collision_fields);
                let _ = writeln!(out, "DROP INDEX {name};");
            } else if f.kind.is_reference() {
                let _ = writeln!(out, "DROP INDEX idx_{table}_{};", f.name);
            }
        }
        let _ = writeln!(out, "ALTER TABLE {table} DROP COLUMN {};", f.name);
    }
    out
}

/// Document why bounded `VARCHAR(n)` columns must be widened to `TEXT` before an
/// encryption backfill, and emit the `ALTER … TYPE TEXT` statements per column.
pub(super) fn write_widen_bounded_columns_note(out: &mut String, table: &str, columns: &[String]) {
    let _ = writeln!(
        out,
        "-- The envelope is base64 text. An UNBOUNDED `TEXT` column needs no type"
    );
    let _ = writeln!(
        out,
        "-- change, but a BOUNDED `VARCHAR(n)` column almost certainly does: the"
    );
    let _ = writeln!(
        out,
        "-- envelope adds a 20-byte header + 16-byte GCM tag and is then base64-"
    );
    let _ = writeln!(
        out,
        "-- encoded (~1.37x), so e.g. a VARCHAR(255) value can grow past 255 chars"
    );
    let _ = writeln!(
        out,
        "-- and the backfill (or later writes) will fail with a length violation."
    );
    let _ = writeln!(
        out,
        "-- Widen bounded columns to TEXT (or a sufficiently larger limit) FIRST:"
    );
    for col in columns {
        let _ = writeln!(
            out,
            "--      ALTER TABLE {table} ALTER COLUMN {col} TYPE TEXT;"
        );
    }
}

/// `up.sql` for converting plaintext column(s) to at-rest encrypted (#805).
///
/// Encrypted values are stored as a base64 AES-256-GCM envelope. An unbounded
/// `TEXT` column needs no type change, but a bounded `VARCHAR(n)` column must be
/// widened first (the envelope is larger than the plaintext), so the scaffold
/// emits the `ALTER … TYPE TEXT` statements. The actual encryption of existing
/// rows is an **offline backfill** that needs the application's key ring, so it
/// runs as a one-off task rather than raw SQL. This file documents the procedure
/// and serves as the migration record.
#[must_use]
pub fn encrypt_columns_up_sql(table: &str, columns: &[String]) -> String {
    let mut out = String::with_capacity(1024);
    let _ = writeln!(
        out,
        "-- autumn-safety: backfill \
         -- run the offline encryption backfill BEFORE deploying readers that \
         expect ciphertext"
    );
    let _ = writeln!(out, "--");
    let _ = writeln!(
        out,
        "-- Convert plaintext column(s) on `{table}` to at-rest encryption (#805)."
    );
    write_widen_bounded_columns_note(&mut out, table, columns);
    let _ = writeln!(out, "--");
    let _ = writeln!(out, "-- 1. Configure keys (once). The salt is required:");
    let _ = writeln!(out, "--      autumn credentials edit");
    let _ = writeln!(out, "--      [active_record_encryption]");
    let _ = writeln!(
        out,
        "--      primary_key         = \"<openssl rand -hex 32>\""
    );
    let _ = writeln!(
        out,
        "--      key_derivation_salt = \"<openssl rand -hex 16>\""
    );
    let _ = writeln!(
        out,
        "--      # deterministic_key = \"<openssl rand -hex 32>\"  # for deterministic / versioned_ciphertext"
    );
    let _ = writeln!(out, "--");
    let _ = writeln!(
        out,
        "-- 2. Backfill BEFORE adding `#[encrypted]` to the model field. Once the"
    );
    let _ = writeln!(
        out,
        "--    attribute is present the column's reader decrypts on load, so any"
    );
    let _ = writeln!(
        out,
        "--    still-plaintext row would fail with a malformed-envelope error."
    );
    let _ = writeln!(
        out,
        "--    Run a one-off task over a TEMPORARY plaintext model (no `#[encrypted]`)"
    );
    let _ = writeln!(
        out,
        "--    that reads each row's plaintext and writes the envelope produced by"
    );
    let _ = writeln!(
        out,
        "--    autumn_web::encryption::encrypt_text(<mode>, &plaintext), where <mode> is"
    );
    let _ = writeln!(
        out,
        "--    Mode::Deterministic for columns you will deploy as"
    );
    let _ = writeln!(
        out,
        "--    `#[encrypted(deterministic)]` (so existing rows are found by equality"
    );
    let _ = writeln!(out, "--    lookups) and Mode::Randomized otherwise:");
    for col in columns {
        let _ = writeln!(
            out,
            "--      UPDATE {table} SET {col} = <encrypt_text({col})>;"
        );
    }
    let _ = writeln!(out, "--");
    let _ = writeln!(
        out,
        "-- 3. Only after every row is ciphertext, add `#[encrypted]` to the field"
    );
    let _ = writeln!(out, "--    and deploy the encrypted reader.");
    let _ = writeln!(out, "--");
    let _ = writeln!(
        out,
        "-- Take a backup first: a row encrypted with a lost key is unrecoverable."
    );
    out
}

/// `down.sql` companion to [`encrypt_columns_up_sql`]: restore plaintext from
/// ciphertext, given the keys.
#[must_use]
pub fn encrypt_columns_down_sql(table: &str, columns: &[String]) -> String {
    let mut out = String::with_capacity(512);
    let _ = writeln!(
        out,
        "-- Rollback: restore plaintext from ciphertext on `{table}` (#805)."
    );
    let _ = writeln!(
        out,
        "-- Run a one-off task that decrypts each row with the configured keys via"
    );
    let _ = writeln!(
        out,
        "-- autumn_web::encryption::decrypt_text(&envelope) and writes plaintext back:"
    );
    for col in columns {
        let _ = writeln!(out, "--      UPDATE {table} SET {col} = <decrypt({col})>;");
    }
    let _ = writeln!(
        out,
        "-- Then remove the `#[encrypted]` attribute from the model field."
    );
    out
}

/// SQL for removing columns from a table (Postgres default).
///
/// Retained as a Postgres-default convenience wrapper for the test suite; the
/// backend-aware [`remove_columns_up_sql_for`] is what production calls.
#[cfg(test)]
#[must_use]
pub fn remove_columns_up_sql(table: &str, fields: &[Field]) -> String {
    remove_columns_up_sql_for(DatabaseBackend::Postgres, table, fields, "", &[])
}

/// `remove_columns_up_sql` for a specific database `backend` (issue #1614).
///
/// Prepends an `autumn-safety` comment for each `DROP COLUMN` to make the
/// rolling-deploy risk visible at a glance and machine-parseable by
/// `autumn migrate check`.
///
/// On `SQLite`, the generator auto-creates an index named `idx_<table>_<col>`
/// for both a plain scaffold `--index <col>` field and a `references` field
/// (matching [`add_columns_up_sql_for`] /
/// [`create_table_sql_with_metadata_and_id`]), and a uniquely-named index for a
/// `unique` field ([`unique_index_name`]), and `SQLite` refuses to `DROP COLUMN`
/// while an index still references it (`cannot drop column: used in an index`).
/// The DSL/schema can't tell after the fact whether a removed column carried a
/// plain `--index`, so on the `SQLite` path this emits
/// `DROP INDEX IF EXISTS idx_<table>_<col>;` **unconditionally** before each
/// `DROP COLUMN` (`IF EXISTS` makes it a safe no-op for a column that was never
/// indexed, and the name is deterministic for both plain `--index` and
/// `references` fields), plus `DROP INDEX IF EXISTS <unique_index_name>;` for a
/// `unique` field — the same shape as the rollback path
/// ([`add_columns_down_sql_for`]), here on the forward `RemoveColumns` path.
/// Postgres cascades index drops with the column, so its output stays
/// byte-for-byte identical (no explicit `DROP INDEX`).
///
/// `existing_schema` mirrors [`add_columns_down_sql_for`] so a `unique` field's
/// index name matches the one the up path generated.
///
/// `prior_indexes` (issue #1906) are the table's already-existing indexes, from
/// [`crate::generate::prior_index::scan_prior_indexes`]. `SQLite` refuses
/// `DROP COLUMN` while ANY index names the column, and the conventional
/// `idx_<table>_<col>` guess above cannot reach a composite, partial,
/// expression or hand-named index an earlier migration created. Each prior
/// index that names a removed column gets its own `DROP INDEX IF EXISTS`.
/// Postgres cascades index drops with the column, so it ignores `prior_indexes`
/// and its output stays byte-for-byte identical.
///
/// [`create_table_sql_with_metadata_and_id`]: super::create_sql::create_table_sql_with_metadata_and_id
#[must_use]
pub fn remove_columns_up_sql_for(
    backend: DatabaseBackend,
    table: &str,
    fields: &[Field],
    existing_schema: &str,
    prior_indexes: &[PriorIndex],
) -> String {
    let collision_fields = fields_with_existing_schema_columns(fields, existing_schema, table);
    let mut out = String::new();
    // Every index name already dropped, normalized. Two removed columns can
    // share one composite index; drop it once.
    let mut dropped: Vec<String> = Vec::new();
    for f in fields {
        let _ = writeln!(
            out,
            "-- autumn-safety: destructive \
             -- old replicas that reference this column will fail until restarted; \
             use expand/contract"
        );
        // SQLite refuses `DROP COLUMN` on an indexed column. A plain `--index` and a `references`
        // auto-index share the name `idx_<table>_<col>`, and the schema cannot tell whether either
        // exists, so drop it with `IF EXISTS` unconditionally, plus the `unique` index. Names come
        // from the helpers the ADD and CREATE paths use.
        if backend == DatabaseBackend::Sqlite {
            let mut names = vec![format!("idx_{table}_{}", f.name)];
            if f.unique {
                names.push(unique_index_name(table, &f.name, &collision_fields));
            }
            names.extend(
                prior_indexes
                    .iter()
                    .filter(|i| i.covers(&f.name))
                    .map(|i| i.name.clone()),
            );
            for name in names {
                let key = index_name_key(&name);
                if dropped.contains(&key) {
                    continue;
                }
                dropped.push(key);
                let _ = writeln!(out, "DROP INDEX IF EXISTS {name};");
            }
        }
        let _ = writeln!(out, "ALTER TABLE {table} DROP COLUMN {};", f.name);
    }
    out
}

/// Comparison key for an index name: unquoted and lowercased, so a scanned
/// `"idx_posts_title"` matches the generator's own `idx_posts_title`.
pub(super) fn index_name_key(name: &str) -> String {
    name.trim().trim_matches('"').to_lowercase()
}

/// `down.sql` companion to [`remove_columns_up_sql`]. Restores a `references`
/// field's `REFERENCES <table>(id)` constraint and automatic index (see
/// [`create_table_sql_with_metadata_and_id`]/[`add_columns_up_sql`]) — a
/// bare re-added column would silently drop the foreign-key relationship and
/// its lookup index on rollback (issue #1026). Likewise restores an `enum{…}`
/// field's `CHECK` constraint (issue #1030), and a `unique` field's `CREATE
/// UNIQUE INDEX` (issue #1032) — otherwise the closed set / uniqueness
/// constraint would silently stop being enforced after a rollback.
///
/// `existing_schema` is `src/schema.rs`'s current content (or `""` if
/// unavailable) — see [`add_columns_up_sql`]'s matching doc comment for why.
// Test-only Postgres wrapper; production calls `remove_columns_down_sql_for`. Postgres
// never rejects, so this unwraps.
#[cfg(test)]
#[must_use]
pub fn remove_columns_down_sql(table: &str, fields: &[Field], existing_schema: &str) -> String {
    remove_columns_down_sql_for(
        DatabaseBackend::Postgres,
        table,
        fields,
        existing_schema,
        &[],
    )
    .expect("Postgres ADD COLUMN generation never rejects")
}

/// `remove_columns_down_sql` for a specific database `backend` (issue #1614).
/// The Postgres path stays byte-for-byte identical; the `SQLite` path restores
/// the dropped column with a `SQLite`-valid type via
/// [`crate::generate::dsl::Field::sql_column_type_for`].
///
/// # Errors
/// Returns a generate-time rejection (issue #1614 AC #4) when the `backend` is
/// `SQLite` and a re-added column is `NOT NULL` with no default. The rollback
/// (`down.sql`) of a "remove columns" migration regenerates
/// `ALTER TABLE … ADD COLUMN …` to restore the dropped columns, and `SQLite`
/// rejects that DDL for a `NOT NULL` column without a `DEFAULT` once the table
/// has rows — the identical limit the forward path
/// ([`add_columns_up_sql_for`]) guards. This path carries no per-field default,
/// so every `NOT NULL` re-added column is rejected on `SQLite`; nullable
/// re-added columns are unaffected. The Postgres path never rejects and stays
/// byte-for-byte identical.
///
/// `prior_indexes` (issue #1906) are the indexes the up path dropped. This
/// re-creates each one that named a removed column, after the columns are back:
/// an index cannot reference a column that does not exist yet. Without it a
/// `migrate down` would leave the table missing indexes it had before. Ignored
/// on Postgres, whose output stays byte-for-byte identical. A prior index with
/// the same name as a regenerated index replaces it and keeps its own `UNIQUE`.
pub fn remove_columns_down_sql_for(
    backend: DatabaseBackend,
    table: &str,
    fields: &[Field],
    existing_schema: &str,
    prior_indexes: &[PriorIndex],
) -> Result<String, GenerateError> {
    let collision_fields = fields_with_existing_schema_columns(fields, existing_schema, table);
    let mut out = String::new();
    // Index names re-created below. A prior index repeating one is not emitted again: SQLite
    // fails the rollback with "index <name> already exists".
    let mut own_indexes: Vec<String> = Vec::new();
    // A prior index on a removed column keeps its own definition (it can be
    // UNIQUE). It replaces a regenerated index of the same name.
    let scanned: Vec<String> = if backend == DatabaseBackend::Sqlite {
        prior_indexes
            .iter()
            .filter(|i| fields.iter().any(|f| i.covers(&f.name)))
            .map(|i| index_name_key(&i.name))
            .collect()
    } else {
        Vec::new()
    };
    for f in fields.iter().rev() {
        // SQLite rejects `ADD COLUMN … NOT NULL` without a DEFAULT (#1614), as in
        // `add_columns_up_sql_for`. `{translatable}` carries its own `'{}'` default (#1384).
        let inherent_default = f.sql_default();
        if backend == DatabaseBackend::Sqlite && !f.nullable && inherent_default.is_none() {
            return Err(crate::generate::sqlite_add_not_null_without_default_error(
                table, &f.name,
            ));
        }
        let _ = write!(
            out,
            "ALTER TABLE {table} ADD COLUMN {} {} {}",
            f.name,
            f.sql_column_type_for(backend),
            f.sql_nullability()
        );
        if let Some(default) = inherent_default {
            let _ = write!(out, " DEFAULT {default}");
        }
        if let Some(target) = f.reference_table() {
            let _ = write!(out, " REFERENCES {target}(id)");
        }
        if let Some(check) = column_check_suffix(f, backend) {
            let _ = write!(out, " {check}");
        }
        out.push_str(";\n");
        // A unique reference gets only its unique index, as in `add_columns_up_sql_for`.
        if f.kind.is_reference() && !f.unique {
            let key = index_name_key(&format!("idx_{table}_{}", f.name));
            if !scanned.contains(&key) {
                let _ = writeln!(
                    out,
                    "CREATE INDEX idx_{table}_{} ON {table} ({});",
                    f.name, f.name
                );
                own_indexes.push(key);
            }
        }
        if f.unique {
            let key = index_name_key(&unique_index_name(table, &f.name, &collision_fields));
            if !scanned.contains(&key) {
                out.push_str(&unique_index_sql(table, &f.name, &collision_fields));
                own_indexes.push(key);
            }
        }
    }
    // Re-create the prior indexes the up path dropped, after every column is
    // back. Skips a name this function already emitted, and dedupes the scan
    // itself: two removed columns can share one composite index.
    if backend == DatabaseBackend::Sqlite {
        for index in prior_indexes
            .iter()
            .filter(|i| fields.iter().any(|f| i.covers(&f.name)))
        {
            let key = index_name_key(&index.name);
            if own_indexes.contains(&key) {
                continue;
            }
            own_indexes.push(key);
            let _ = writeln!(out, "{}", index.create_sql);
        }
    }
    Ok(out)
}
