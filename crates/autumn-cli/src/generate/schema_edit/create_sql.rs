//! SQL for a `CREATE TABLE` migration: the table, its indexes, its checks
//! and its position triggers.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use sha2::{Digest, Sha256};

use autumn_web::config::DatabaseBackend;

use crate::generate::dsl::{EncryptedMode, Field, FieldKind, IdType};

/// Build the full SQL for `up.sql` of a `CREATE TABLE` migration with optional
/// defaults, plain (non-unique) `--index` columns, and `unique`-marked
/// columns (their own `CREATE UNIQUE INDEX`, see [`unique_index_sql`]),
/// honouring the caller-supplied `id_type`.
/// For `Uuid`, prepends a comment documenting the index-locality trade-off and
/// the `UUIDv7` upgrade path.
#[cfg_attr(
    not(test),
    allow(
        dead_code,
        reason = "kept as the Postgres entry point; only tests call it"
    )
)]
#[must_use]
pub fn create_table_sql_with_metadata_and_id(
    table: &str,
    fields: &[Field],
    indexes: &BTreeSet<String>,
    defaults: &BTreeMap<String, String>,
    id_type: IdType,
) -> String {
    create_table_sql_with_metadata_and_id_for(
        DatabaseBackend::Postgres,
        table,
        fields,
        indexes,
        defaults,
        id_type,
    )
}

/// [`create_table_sql_with_metadata_and_id`] for a specific database `backend`
/// (`SQLite` foundation, issue #1614).
///
/// The Postgres path is byte-for-byte identical to the historical output. The
/// `SQLite` path swaps in `SQLite`-valid column types (via
/// [`crate::generate::dsl::Field::sql_column_type_for`] and
/// [`crate::generate::dsl::IdType::pk_sql_for`]) and the `SQLite` `created_at` default
/// (`TEXT ... DEFAULT CURRENT_TIMESTAMP` rather than Postgres's `TIMESTAMP ...
/// DEFAULT NOW()`, which `SQLite` lacks). `CHECK` constraints, `REFERENCES`, and
/// `CREATE INDEX` are portable and unchanged. Every DSL field kind maps to a
/// working `SQLite` column type, so nothing is rejected at generate time here
/// (see [`crate::generate::dsl::FieldKind::sqlite_sql_type`]).
#[must_use]
pub fn create_table_sql_with_metadata_and_id_for(
    backend: DatabaseBackend,
    table: &str,
    fields: &[Field],
    indexes: &BTreeSet<String>,
    defaults: &BTreeMap<String, String>,
    id_type: IdType,
) -> String {
    let mut sql = String::with_capacity(fields.len() * 64 + indexes.len() * 96 + 256);
    if let Some(comment) = id_type.migration_comment_for(backend) {
        sql.push_str(comment);
        sql.push('\n');
    }
    if let Some(comment) = encrypted_columns_comment(fields) {
        sql.push_str(&comment);
    }
    let _ = writeln!(sql, "CREATE TABLE {table} (");
    let _ = write!(sql, "    id {}", id_type.pk_sql_for(backend));
    for f in fields {
        sql.push_str(",\n");
        let _ = write!(
            sql,
            "    {} {} {}",
            f.name,
            f.sql_column_type_for(backend),
            f.sql_nullability()
        );
        if let Some(target) = f.reference_table() {
            let _ = write!(sql, " REFERENCES {target}(id)");
        }
        // An explicit `--default` wins; otherwise the field kind's own storage default
        // (`{translatable}` starts as `'{}'`, #1384).
        if let Some(default) = defaults
            .get(&f.name)
            .map(String::as_str)
            .or_else(|| f.sql_default())
        {
            let _ = write!(sql, " DEFAULT {default}");
        }
        if let Some(check) = column_check_suffix(f, backend) {
            let _ = write!(sql, " {check}");
        }
    }
    // SQLite has no timestamp type and no `NOW()`, so it stores ISO-8601 text defaulted to
    // `CURRENT_TIMESTAMP`.
    match backend {
        DatabaseBackend::Postgres => {
            sql.push_str(",\n    created_at TIMESTAMP NOT NULL DEFAULT NOW()\n);\n");
        }
        DatabaseBackend::Sqlite => {
            sql.push_str(",\n    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP\n);\n");
        }
    }
    let unique_fields: BTreeSet<&str> = fields
        .iter()
        .filter(|f| f.unique)
        .map(|f| f.name.as_str())
        .collect();
    // A `position` field (#1358) is never unique and gets its own index below.
    let position_fields: BTreeSet<&str> = fields
        .iter()
        .filter(|f| f.kind.is_position())
        .map(|f| f.name.as_str())
        .collect();
    // Every `references` field is indexed (Rails' `add_reference`) on top of `--index` fields. One
    // sorted set keeps the output deterministic and dedups a reference also passed via `--index`.
    let mut index_fields = indexes.clone();
    for f in fields {
        if f.kind.is_reference() {
            index_fields.insert(f.name.clone());
        }
    }
    // A `unique` field's `CREATE UNIQUE INDEX` already covers lookups, so it gets no redundant
    // plain index (#1032).
    index_fields.retain(|name| {
        !unique_fields.contains(name.as_str()) && !position_fields.contains(name.as_str())
    });
    for field_name in &index_fields {
        let _ = writeln!(
            sql,
            "CREATE INDEX idx_{table}_{field_name} ON {table} ({field_name});"
        );
    }
    for field_name in &unique_fields {
        sql.push_str(&unique_index_sql(table, field_name, fields));
    }
    // A `position` field is always indexed (#1358): ordering by it is the column's purpose.
    // When scoped, the index is `(scope, position)`, since every query filters by scope first.
    for f in fields {
        if f.kind.is_position() {
            match f.constraints.scope.as_deref() {
                Some(scope) => {
                    let _ = writeln!(
                        sql,
                        "CREATE INDEX idx_{table}_{scope}_{position} ON {table} ({scope}, {position});",
                        position = f.name
                    );
                }
                None => {
                    let _ = writeln!(
                        sql,
                        "CREATE INDEX idx_{table}_{position} ON {table} ({position});",
                        position = f.name
                    );
                }
            }
        }
    }
    sql
}

/// Backend-aware `up.sql` triggers that maintain a `position` field's
/// contiguous `0..len-1` ordering (issue #1358): assign the next value on
/// insert, compact the remaining rows' positions on delete — hard delete
/// always, plus soft-delete (a `deleted_at` transition from `NULL` to
/// non-`NULL`) when `fields` declares a `deleted_at` column (the `--soft-delete`
/// virtual field `generate::model` appends — see `append_soft_delete_field`)
/// — append a RESTORED row (the reverse `deleted_at` transition, reachable
/// from the scaffold's Trash page) to the end of its live sequence — and,
/// for a scoped position field, compact the old scope and re-append at the
/// end of the new one when an ordinary `UPDATE` reassigns the scope FK
/// (e.g. dragging a Kanban card to a different board).
///
/// Implemented as database triggers rather than application-level repository
/// hooks so the invariant holds for **every** insert/delete path (the
/// generated repository, raw SQL, an admin panel, a seed script) — not just
/// the one Rust code path that happens to run it. The column's migration
/// `DEFAULT 0` (see `generate::model`'s auto-inserted default) is a
/// placeholder only: `Postgres` corrects it before the row is ever written
/// (`BEFORE INSERT`, mutating `NEW` directly — cheaper than a follow-up
/// `UPDATE`); `SQLite` triggers cannot mutate `NEW`, so its `AFTER INSERT`
/// trigger corrects the just-inserted row with a single `UPDATE ... WHERE
/// id = new.id`, still inside the same statement/transaction, so the
/// placeholder is never visible outside it. The `restore` trigger mirrors
/// this exactly (same advisory lock, same append-at-the-end `MAX + 1`
/// read), just keyed off the `deleted_at` transition instead of `INSERT`.
///
/// Compaction only shifts still-live rows (`deleted_at IS NULL` on the
/// soft-delete branch) — a restored row does not get its old position
/// back (some other, still-live row may since have taken it); it is
/// appended fresh at the end of its scope's live sequence instead, like
/// any other row re-entering the live set. One statement that
/// removes several rows of a list leaves no gap either.
///
/// Returns an empty string when `fields` has no `position` column (the
/// common case), so a model without one gets byte-identical migration output.
///
/// Known limitation (Codex review, issue #1358): the function/trigger names
/// this emits (`{table}_{position}_assign`, `_compact`, `_compact_soft`,
/// `_rescope`, each with a `_trg` trigger-name counterpart) are NOT given
/// [`unique_index_name`]'s truncate-and-hash treatment for Postgres's
/// 63-byte (`NAMEDATALEN - 1`) identifier limit — a `table`/`position` pair
/// long enough to make two of these names collide on truncation would fail
/// the migration with a duplicate-object error (or, for the two trigger
/// names, install one that shadows the other on the same table) rather
/// than a clear "name too long" message. Applying the same treatment here
/// would need the identical scheme reproduced bit-for-bit in
/// `autumn-macros`' `position_impl_methods`, whose `move_to` embeds the
/// SAME `{table}_{position}_assign` string as its `pg_advisory_xact_lock`
/// key and must keep contending on the identical lock Postgres actually
/// stored — a cross-crate synchronization this generator does not
/// currently attempt for any other identifier. In practice this requires a
/// `table`+`position` combined length in the high 40s of bytes, well past
/// typical naming; out of scope for this slice.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn position_triggers_up_sql_for(
    backend: DatabaseBackend,
    table: &str,
    fields: &[Field],
) -> String {
    let has_soft_delete = fields.iter().any(|f| f.name == "deleted_at");
    let mut out = String::new();
    for f in fields {
        if !f.kind.is_position() {
            continue;
        }
        let position = &f.name;
        let scope = f.constraints.scope.as_deref();
        match backend {
            DatabaseBackend::Postgres => {
                let scope_cond_new =
                    scope.map_or_else(|| "TRUE".to_owned(), |s| format!("\"{s}\" = NEW.\"{s}\""));
                let scope_cond_old =
                    scope.map_or_else(|| "TRUE".to_owned(), |s| format!("\"{s}\" = OLD.\"{s}\""));
                // Skip soft-deleted rows: their positions are stale (`compact_soft` already removed
                // them from the live sequence), so counting them would leave a gap after the next
                // live insert.
                let live_cond_new = if has_soft_delete {
                    format!("{scope_cond_new} AND deleted_at IS NULL")
                } else {
                    scope_cond_new.clone()
                };
                // Serialize inserts per (table, scope), or per table when unscoped. Without it, two
                // concurrent `BEFORE INSERT`s under READ COMMITTED can read the same
                // `MAX(position)` and get the same value, and no UNIQUE constraint on the
                // position would catch it. `pg_advisory_xact_lock` releases at commit or rollback.
                let lock_key2 = scope.map_or_else(
                    || "0".to_owned(),
                    |s| format!("hashtext(NEW.\"{s}\"::text)"),
                );
                let _ = writeln!(
                    out,
                    "CREATE FUNCTION {table}_{position}_assign() RETURNS TRIGGER AS $$\n\
                     BEGIN\n  \
                     PERFORM pg_advisory_xact_lock(hashtext('{table}_{position}_assign'), {lock_key2});\n  \
                     NEW.\"{position}\" := COALESCE((SELECT MAX(\"{position}\") + 1 FROM \"{table}\" WHERE {live_cond_new}), 0);\n  \
                     RETURN NEW;\n\
                     END;\n\
                     $$ LANGUAGE plpgsql;"
                );
                let _ = writeln!(
                    out,
                    "CREATE TRIGGER {table}_{position}_assign_trg BEFORE INSERT ON \"{table}\" \
                     FOR EACH ROW EXECUTE FUNCTION {table}_{position}_assign();"
                );
                // Runs once per statement, after every row is gone. A row-level trigger sees its
                // own position from before the statement, so its second row compares with
                // positions the first one already shifted, and a gap stays (#4300).
                //
                // For each list it takes the lock of the assign trigger. Without it, a concurrent
                // insert's unlocked `SELECT MAX(position)` can read a snapshot from before this
                // shift commits and leave a gap. The lists come in ascending-hash order, as in the
                // rescope trigger, so two statements cannot deadlock on these locks. Then it
                // numbers the rows from the first gap on.
                let (list_select, list_group, lock_key2_gap, scope_cond_gap) = scope.map_or_else(
                    || {
                        (
                            String::new(),
                            "HAVING COUNT(*) > 0".to_owned(),
                            "0".to_owned(),
                            "TRUE".to_owned(),
                        )
                    },
                    |s| {
                        (
                            format!("\"{s}\" AS list, "),
                            format!("GROUP BY \"{s}\" ORDER BY hashtext(\"{s}\"::text), \"{s}\""),
                            "hashtext(autumn_gap.list::text)".to_owned(),
                            format!("\"{s}\" = autumn_gap.list"),
                        )
                    },
                );
                // On a `--soft-delete` model a hard delete is a `purge` of a row that
                // `compact_soft` already took out of the live sequence, so only live rows count
                // as removed.
                let (removed_live, and_live) = if has_soft_delete {
                    (" WHERE deleted_at IS NULL", " AND deleted_at IS NULL")
                } else {
                    ("", "")
                };
                let _ = writeln!(
                    out,
                    "CREATE FUNCTION {table}_{position}_compact() RETURNS TRIGGER AS $$\n\
                     DECLARE\n  \
                     autumn_gap RECORD;\n\
                     BEGIN\n  \
                     FOR autumn_gap IN SELECT {list_select}MIN(\"{position}\") AS first FROM autumn_removed{removed_live} {list_group} LOOP\n    \
                     PERFORM pg_advisory_xact_lock(hashtext('{table}_{position}_assign'), {lock_key2_gap});\n    \
                     UPDATE \"{table}\" SET \"{position}\" = autumn_kept.place FROM (\n      \
                     SELECT id, autumn_gap.first + ROW_NUMBER() OVER (ORDER BY \"{position}\", id) - 1 AS place\n      \
                     FROM \"{table}\" WHERE {scope_cond_gap} AND \"{position}\" >= autumn_gap.first{and_live}\n    \
                     ) AS autumn_kept WHERE \"{table}\".id = autumn_kept.id AND \"{table}\".\"{position}\" <> autumn_kept.place;\n  \
                     END LOOP;\n  \
                     RETURN NULL;\n\
                     END;\n\
                     $$ LANGUAGE plpgsql;"
                );
                let _ = writeln!(
                    out,
                    "CREATE TRIGGER {table}_{position}_compact_trg AFTER DELETE ON \"{table}\" \
                     REFERENCING OLD TABLE AS autumn_removed \
                     FOR EACH STATEMENT EXECUTE FUNCTION {table}_{position}_compact();"
                );
                if has_soft_delete {
                    // Row-level, unlike `compact`. A trigger with transition tables takes no column
                    // list, so it would slow down every `UPDATE` of the table. When one statement
                    // deletes several rows, the first row that finds its place empty numbers the
                    // whole list, and the other rows then find no hole.
                    let lock_key2_old = scope.map_or_else(
                        || "0".to_owned(),
                        |s| format!("hashtext(OLD.\"{s}\"::text)"),
                    );
                    let live_cond_old = format!("{scope_cond_old} AND deleted_at IS NULL");
                    let _ = writeln!(
                        out,
                        "CREATE FUNCTION {table}_{position}_compact_soft() RETURNS TRIGGER AS $$\n\
                         BEGIN\n  \
                         IF OLD.deleted_at IS NULL AND NEW.deleted_at IS NOT NULL THEN\n    \
                         PERFORM pg_advisory_xact_lock(hashtext('{table}_{position}_assign'), {lock_key2_old});\n    \
                         IF NOT EXISTS (SELECT 1 FROM \"{table}\" WHERE {live_cond_old} AND \"{position}\" = OLD.\"{position}\")\n      \
                         AND EXISTS (SELECT 1 FROM \"{table}\" WHERE {live_cond_old} AND \"{position}\" > OLD.\"{position}\") THEN\n      \
                         UPDATE \"{table}\" SET \"{position}\" = autumn_kept.place FROM (\n        \
                         SELECT id, ROW_NUMBER() OVER (ORDER BY \"{position}\", id) - 1 AS place\n        \
                         FROM \"{table}\" WHERE {live_cond_old}\n      \
                         ) AS autumn_kept WHERE \"{table}\".id = autumn_kept.id AND \"{table}\".\"{position}\" <> autumn_kept.place;\n    \
                         END IF;\n  \
                         END IF;\n  \
                         RETURN NEW;\n\
                         END;\n\
                         $$ LANGUAGE plpgsql;"
                    );
                    let _ = writeln!(
                        out,
                        "CREATE TRIGGER {table}_{position}_compact_soft_trg AFTER UPDATE OF deleted_at ON \"{table}\" \
                         FOR EACH ROW EXECUTE FUNCTION {table}_{position}_compact_soft();"
                    );
                    // `restore()` (the scaffold's Trash page) clears `deleted_at`. Without this
                    // trigger the restored row keeps its stale position, which a live row may since
                    // have taken. Mirrors the assign trigger: same lock key, appended at
                    // `MAX(position) + 1`; the old position is not recovered.
                    let _ = writeln!(
                        out,
                        "CREATE FUNCTION {table}_{position}_restore() RETURNS TRIGGER AS $$\n\
                         BEGIN\n  \
                         PERFORM pg_advisory_xact_lock(hashtext('{table}_{position}_assign'), {lock_key2});\n  \
                         NEW.\"{position}\" := COALESCE((SELECT MAX(\"{position}\") + 1 FROM \"{table}\" WHERE {live_cond_new}), 0);\n  \
                         RETURN NEW;\n\
                         END;\n\
                         $$ LANGUAGE plpgsql;"
                    );
                    let _ = writeln!(
                        out,
                        "CREATE TRIGGER {table}_{position}_restore_trg BEFORE UPDATE OF deleted_at ON \"{table}\" \
                         FOR EACH ROW WHEN (OLD.deleted_at IS NOT NULL AND NEW.deleted_at IS NULL) \
                         EXECUTE FUNCTION {table}_{position}_restore();"
                    );
                }
                // An ordinary `UPDATE` can reassign a scoped row's scope FK (moving a Kanban card
                // to another board). Without this trigger the row keeps its old position: a gap in
                // the old scope and usually a duplicate in the new one. `BEFORE UPDATE` because
                // only a `BEFORE` trigger can set `NEW`'s position; compaction and append run in one
                // statement, so a crash cannot leave one without the other. Both scopes' locks are
                // taken in ascending-hash order so two rows swapping scopes concurrently cannot
                // deadlock. Skipped for soft-deleted rows (`compact_soft` and restore own those)
                // and for unscoped fields.
                if let Some(scope_col) = scope {
                    let rescope_when = if has_soft_delete {
                        format!(
                            "NEW.\"{scope_col}\" IS DISTINCT FROM OLD.\"{scope_col}\" AND \
                             OLD.deleted_at IS NULL AND NEW.deleted_at IS NULL"
                        )
                    } else {
                        format!("NEW.\"{scope_col}\" IS DISTINCT FROM OLD.\"{scope_col}\"")
                    };
                    let _ = writeln!(
                        out,
                        "CREATE FUNCTION {table}_{position}_rescope() RETURNS TRIGGER AS $$\n\
                         BEGIN\n  \
                         IF hashtext(OLD.\"{scope_col}\"::text) <= hashtext(NEW.\"{scope_col}\"::text) THEN\n    \
                         PERFORM pg_advisory_xact_lock(hashtext('{table}_{position}_assign'), hashtext(OLD.\"{scope_col}\"::text));\n    \
                         PERFORM pg_advisory_xact_lock(hashtext('{table}_{position}_assign'), hashtext(NEW.\"{scope_col}\"::text));\n  \
                         ELSE\n    \
                         PERFORM pg_advisory_xact_lock(hashtext('{table}_{position}_assign'), hashtext(NEW.\"{scope_col}\"::text));\n    \
                         PERFORM pg_advisory_xact_lock(hashtext('{table}_{position}_assign'), hashtext(OLD.\"{scope_col}\"::text));\n  \
                         END IF;\n  \
                         UPDATE \"{table}\" SET \"{position}\" = \"{position}\" - 1 WHERE {scope_cond_old} AND \"{position}\" > OLD.\"{position}\";\n  \
                         NEW.\"{position}\" := COALESCE((SELECT MAX(\"{position}\") + 1 FROM \"{table}\" WHERE {live_cond_new}), 0);\n  \
                         RETURN NEW;\n\
                         END;\n\
                         $$ LANGUAGE plpgsql;"
                    );
                    let _ = writeln!(
                        out,
                        "CREATE TRIGGER {table}_{position}_rescope_trg BEFORE UPDATE OF \"{scope_col}\" ON \"{table}\" \
                         FOR EACH ROW WHEN ({rescope_when}) EXECUTE FUNCTION {table}_{position}_rescope();"
                    );
                }
            }
            DatabaseBackend::Sqlite => {
                let scope_cond_new =
                    scope.map_or_else(|| "1=1".to_owned(), |s| format!("\"{s}\" = new.\"{s}\""));
                let scope_cond_old =
                    scope.map_or_else(|| "1=1".to_owned(), |s| format!("\"{s}\" = old.\"{s}\""));
                // Skip soft-deleted rows, as in the Postgres arm.
                let live_cond_new = if has_soft_delete {
                    format!("{scope_cond_new} AND deleted_at IS NULL")
                } else {
                    scope_cond_new.clone()
                };
                let _ = writeln!(
                    out,
                    "CREATE TRIGGER \"{table}_{position}_assign\" AFTER INSERT ON \"{table}\" BEGIN\n  \
                     UPDATE \"{table}\" SET \"{position}\" = (SELECT COALESCE(MAX(\"{position}\"), -1) + 1 FROM \"{table}\" WHERE {live_cond_new} AND id != new.id) WHERE id = new.id;\n\
                     END;"
                );
                // As in the Postgres arm: skip rows `purge` removes, which `compact_soft` already
                // compacted out. SQLite triggers take a `WHEN` clause directly.
                let compact_when = if has_soft_delete {
                    " WHEN old.deleted_at IS NULL"
                } else {
                    ""
                };
                let _ = writeln!(
                    out,
                    "CREATE TRIGGER \"{table}_{position}_compact\" AFTER DELETE ON \"{table}\"{compact_when} BEGIN\n  \
                     UPDATE \"{table}\" SET \"{position}\" = \"{position}\" - 1 WHERE {scope_cond_old} AND \"{position}\" > old.\"{position}\";\n\
                     END;"
                );
                if has_soft_delete {
                    let _ = writeln!(
                        out,
                        "CREATE TRIGGER \"{table}_{position}_compact_soft\" AFTER UPDATE OF deleted_at ON \"{table}\" \
                         WHEN old.deleted_at IS NULL AND new.deleted_at IS NOT NULL BEGIN\n  \
                         UPDATE \"{table}\" SET \"{position}\" = \"{position}\" - 1 WHERE {scope_cond_old} AND \"{position}\" > old.\"{position}\" AND deleted_at IS NULL;\n\
                         END;"
                    );
                    // As the Postgres `restore` trigger: append the restored row to the end of its
                    // scope. SQLite cannot mutate `new`, so this corrects the row after the fact.
                    let _ = writeln!(
                        out,
                        "CREATE TRIGGER \"{table}_{position}_restore\" AFTER UPDATE OF deleted_at ON \"{table}\" \
                         WHEN old.deleted_at IS NOT NULL AND new.deleted_at IS NULL BEGIN\n  \
                         UPDATE \"{table}\" SET \"{position}\" = (SELECT COALESCE(MAX(\"{position}\"), -1) + 1 FROM \"{table}\" WHERE {live_cond_new} AND id != new.id) WHERE id = new.id;\n\
                         END;"
                    );
                }
                // As the Postgres `rescope` trigger. SQLite cannot mutate `new` in a `BEFORE`
                // trigger, so this runs `AFTER UPDATE` and corrects the written row. No locking:
                // write-write safety rests on `scoped_immediate_transaction`'s `BEGIN IMMEDIATE`.
                if let Some(scope_col) = scope {
                    let rescope_when = if has_soft_delete {
                        format!(
                            "old.\"{scope_col}\" IS NOT new.\"{scope_col}\" AND \
                             old.deleted_at IS NULL AND new.deleted_at IS NULL"
                        )
                    } else {
                        format!("old.\"{scope_col}\" IS NOT new.\"{scope_col}\"")
                    };
                    let _ = writeln!(
                        out,
                        "CREATE TRIGGER \"{table}_{position}_rescope\" AFTER UPDATE OF \"{scope_col}\" ON \"{table}\" \
                         WHEN {rescope_when} BEGIN\n  \
                         UPDATE \"{table}\" SET \"{position}\" = \"{position}\" - 1 WHERE {scope_cond_old} AND \"{position}\" > old.\"{position}\";\n  \
                         UPDATE \"{table}\" SET \"{position}\" = (SELECT COALESCE(MAX(\"{position}\"), -1) + 1 FROM \"{table}\" WHERE {live_cond_new} AND id != new.id) WHERE id = new.id;\n\
                         END;"
                    );
                }
            }
        }
    }
    out
}

/// `down.sql` companion to [`position_triggers_up_sql_for`].
///
/// `SQLite` triggers are dropped automatically when their table is dropped,
/// so this is a no-op there — matching [`sqlite_add_search_down_sql`]'s
/// analogous table-owned-object handling. `Postgres` triggers are also
/// dropped automatically with the table, but their backing `FUNCTION`
/// objects are standalone and must be dropped explicitly — `CASCADE` so
/// this is safe to run before or after the table drop regardless of
/// ordering.
///
/// [`sqlite_add_search_down_sql`]: super::search::sqlite_add_search_down_sql
#[must_use]
pub fn position_triggers_down_sql_for(
    backend: DatabaseBackend,
    table: &str,
    fields: &[Field],
) -> String {
    let has_soft_delete = fields.iter().any(|f| f.name == "deleted_at");
    let mut out = String::new();
    if backend != DatabaseBackend::Postgres {
        return out;
    }
    for f in fields {
        if !f.kind.is_position() {
            continue;
        }
        let position = &f.name;
        let _ = writeln!(
            out,
            "DROP FUNCTION IF EXISTS {table}_{position}_assign() CASCADE;"
        );
        let _ = writeln!(
            out,
            "DROP FUNCTION IF EXISTS {table}_{position}_compact() CASCADE;"
        );
        if has_soft_delete {
            let _ = writeln!(
                out,
                "DROP FUNCTION IF EXISTS {table}_{position}_compact_soft() CASCADE;"
            );
            let _ = writeln!(
                out,
                "DROP FUNCTION IF EXISTS {table}_{position}_restore() CASCADE;"
            );
        }
        if f.constraints.scope.is_some() {
            let _ = writeln!(
                out,
                "DROP FUNCTION IF EXISTS {table}_{position}_rescope() CASCADE;"
            );
        }
    }
    out
}

/// A leading comment block naming this table's `{encrypted}` columns (issue
/// #1340), or `None` when the model declares none — so an unencrypted
/// migration stays byte-for-byte identical.
///
/// The columns are already `TEXT` (every DSL kind that accepts `{encrypted}` is
/// a text column), which is exactly the point worth writing down: the stored
/// value is a base64 AES-256-GCM envelope, always larger than the plaintext, so
/// the column must stay **unbounded**. Anyone later tempted to "tighten" it to
/// a `VARCHAR(n)` sized for the plaintext would silently break writes once the
/// envelope overflows — the same trap the `Encrypt<Col>On<Table>` migration
/// warns about from the other direction (see
/// [`write_widen_bounded_columns_note`]).
///
/// [`write_widen_bounded_columns_note`]: super::columns_sql::write_widen_bounded_columns_note
pub(super) fn encrypted_columns_comment(fields: &[Field]) -> Option<String> {
    let encrypted: Vec<&Field> = fields.iter().filter(|f| f.is_encrypted()).collect();
    if encrypted.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(encrypted.len() * 80 + 320);
    let _ = writeln!(
        out,
        "-- At-rest encrypted column(s) (#805). The value stored here is a base64"
    );
    let _ = writeln!(
        out,
        "-- AES-256-GCM envelope (20-byte header + 16-byte tag, then base64 at ~1.37x),"
    );
    let _ = writeln!(
        out,
        "-- never the plaintext — so the column is unbounded TEXT, sized for the"
    );
    let _ = writeln!(
        out,
        "-- envelope rather than the plaintext. Do NOT narrow it to a bounded"
    );
    let _ = writeln!(
        out,
        "-- VARCHAR(n): the envelope will overflow a plaintext-sized limit."
    );
    for f in encrypted {
        let mode = match f.encrypted_mode() {
            Some(EncryptedMode::Deterministic) => {
                "deterministic (stable ciphertext; equality lookups work, equality leaks)"
            }
            _ => "randomized (fresh nonce per write; no equality lookups)",
        };
        let _ = writeln!(out, "--   {}: {mode}", f.name);
    }
    let _ = writeln!(
        out,
        "-- Key material lives in the credentials store; see \
         docs/guide/attribute-encryption.md."
    );
    Some(out)
}

/// `down.sql` companion to [`create_table_sql_with_metadata_and_id`].
#[must_use]
pub fn drop_table_sql(table: &str) -> String {
    format!("DROP TABLE {table};\n")
}

/// `PostgreSQL` silently truncates identifiers past `NAMEDATALEN - 1` bytes
/// (63 in a stock build) rather than erroring, so an unbounded
/// `idx_<table>_<field>_unique` can name-collide with what Postgres
/// actually stores once `table`/`field` are long enough. This is the one
/// place that name is computed — [`unique_index_sql`] and every generated
/// caller that needs to match a real constraint name at runtime
/// ([`crate::generate::scaffold`]'s `UNIQUE_CONSTRAINTS` const and its duplicate-
/// violation smoke test) all call through here so they stay byte-for-byte
/// in agreement with what Postgres will actually name the index.
pub(super) const POSTGRES_MAX_IDENTIFIER_LEN: usize = 63;

/// The `CREATE UNIQUE INDEX` name for `table`/`field` (issue #1032),
/// distinct from the plain, non-unique `--index`/`references`-auto-index
/// output (`idx_<table>_<field>`, no `_unique` suffix) so a field that is
/// both `--index`ed and `unique` doesn't collide on the index name.
///
/// `fields` is the full field list `field` belongs to (not just the unique
/// ones) — passed so this can also detect the *coincidental-naming* case: a
/// plain index always names itself after its own column
/// (`idx_<table>_<other_field>`), so if some *other* field in the same
/// table happens to be named `<field>_unique`, its plain index would
/// collide with this one's unique index even though neither field's
/// `unique`-ness is otherwise related to the other. Every caller that
/// computes this name — the migration SQL and every generated caller that
/// needs to match a real constraint name at runtime ([`crate::generate::scaffold`]'s
/// `UNIQUE_CONSTRAINTS` const and its duplicate-violation smoke test) —
/// passes the same field list so they agree byte-for-byte on the same
/// (possibly disambiguated) name Postgres will actually store.
///
/// When `idx_<table>_<field>_unique` neither exceeds Postgres's identifier
/// limit nor collides with another field's plain-index name, it's used
/// verbatim. Otherwise, a `_`-prefixed 8-hex-char digest of the full
/// (untruncated) name is appended — truncating first if it's also too long
/// — so two names that would otherwise collide (on truncation or on a
/// coincidental match) don't collide with each other either.
///
/// Known limitation: the coincidental-naming check above compares literal
/// field names, not what Postgres actually ends up storing. A plain index's
/// own name (`idx_<table>_<other_field>`) is never truncated or
/// disambiguated by this generator the way a unique index's is — so a
/// sufficiently long *other* field's plain index can itself be silently
/// truncated by Postgres to 63 bytes and collide with this field's unique
/// index even when their un-truncated names don't literally match (e.g. a
/// unique field whose name makes `idx_<table>_<field>_unique` exactly 63
/// bytes, plus an indexed field literally named `<field>_unique_extra`,
/// whose own plain index Postgres truncates down to the same 63 bytes).
/// Closing this fully would mean giving *every* plain index name the same
/// truncate-on-63-bytes treatment this function already gives unique index
/// names — a broader, pre-existing gap in plain-index naming generally
/// (two long plain-indexed fields can already collide with *each other* the
/// same way, with no `unique` field involved at all), out of scope here.
#[must_use]
pub fn unique_index_name(table: &str, field: &str, fields: &[Field]) -> String {
    let full = format!("idx_{table}_{field}_unique");
    let collides_with_plain_index = fields.iter().any(|f| f.name == format!("{field}_unique"));
    if full.len() <= POSTGRES_MAX_IDENTIFIER_LEN && !collides_with_plain_index {
        return full;
    }
    let digest = hex::encode(Sha256::digest(full.as_bytes()));
    let suffix = format!("_{}", &digest[..8]);
    let prefix_len = (POSTGRES_MAX_IDENTIFIER_LEN.saturating_sub(suffix.len())).min(full.len());
    format!("{}{suffix}", &full[..prefix_len])
}

/// A `CREATE UNIQUE INDEX` statement enforcing single-column uniqueness on
/// `field` (issue #1032). See [`unique_index_name`] for the name it uses.
#[must_use]
pub fn unique_index_sql(table: &str, field: &str, fields: &[Field]) -> String {
    let name = unique_index_name(table, field, fields);
    format!("CREATE UNIQUE INDEX {name} ON {table} ({field});\n")
}

/// The trailing `CHECK (…)` clause a column needs to enforce at the database
/// layer what its declared type promises, or `None` when the column type
/// already enforces it.
///
/// Two kinds need one:
///
/// - `enum{…}` on both backends — the closed variant set, since the column is
///   `TEXT` either way.
/// - `decimal{p,s}` on `SQLite` only (issue #1924) — Postgres gets a real
///   `NUMERIC(p, s)`, but the `SQLite` column is `TEXT`, so without this the
///   declared precision and scale bind nothing and a repository write can
///   persist `123456.789` into a `decimal{5,2}`.
pub(super) fn column_check_suffix(field: &Field, backend: DatabaseBackend) -> Option<String> {
    if field.kind.is_enum() {
        // Variants are validated `snake_case` identifiers, so they need no SQL escaping.
        let quoted = field
            .variants
            .iter()
            .map(|v| format!("'{v}'"))
            .collect::<Vec<_>>()
            .join(", ");
        return Some(format!("CHECK ({} IN ({quoted}))", field.name));
    }
    if backend == DatabaseBackend::Sqlite
        && let FieldKind::Decimal { precision, scale } = field.kind
    {
        return Some(sqlite_decimal_check(&field.name, precision, scale));
    }
    None
}

/// The `SQLite` `CHECK` that enforces `NUMERIC(precision, scale)` over a `TEXT`
/// column (issue #1924).
///
/// `SQLite` has no fixed-precision numeric type and no regular expressions, so
/// the constraint is spelled with string builtins over the stored text, which
/// `db::sqlite_types::SqliteDecimal` always writes as a plain, normalized
/// decimal literal. Six conditions, in order:
///
/// 1. only digits remain once the sign and the point are removed;
/// 2. at most one decimal point;
/// 3. a `-`, if present, is leading;
/// 4. the fractional part is at most `scale` digits, and the integer part at
///    most `precision - scale` digits once leading zeros are stripped;
/// 5. the spelling is canonical — what `Decimal::normalize` would produce
///    (issue #2636): the integer part is a lone `0` or starts `1`-`9` (no
///    `007.5`, no `0019`, no missing integer part as in `.5`), a fractional
///    part never ends in `0` (`19.90`, `0.10` rejected) and a bare trailing
///    `.` is rejected (`19.00` normalizes to `19`, not `19.0`);
/// 6. no negative zero (`-0`): `Decimal::normalize` converts -0 to 0, so the
///    wrapper never writes it (`-0.0` is already caught by (5)).
///
/// (4) is the invariant `NUMERIC` enforces. It rejects rather than rounds,
/// unlike Postgres, which rounds a value to `scale` — a loud failure beats
/// silently storing what the schema says is out of range. (5)-(6) exist
/// because `SQLite` compares `TEXT` byte for byte: without them, text written
/// outside the wrapper (raw SQL, an import, a hand-written migration) passes
/// the constraint while being a spelling the wrapper would never produce —
/// and is then invisible to the equality lookups the generated `find_by_*`
/// queries issue (`'19.90'` vs `'19.9'`), or admitted twice by a `:unique`
/// index while Rust equality says they are the same value.
/// `NULL` passes; the column's own `NOT NULL` decides that.
pub fn sqlite_decimal_check(column: &str, precision: u32, scale: u32) -> String {
    // The unsigned text. Repeated rather than named: a SQLite `CHECK` has no `let`.
    let abs = format!("replace({column},'-','')");
    let frac_len =
        format!("CASE WHEN instr({abs},'.') = 0 THEN 0 ELSE length({abs}) - instr({abs},'.') END");
    let int_part = format!(
        "CASE WHEN instr({abs},'.') = 0 THEN {abs} ELSE substr({abs}, 1, instr({abs},'.') - 1) END"
    );
    let frac = format!(
        "CASE WHEN instr({abs},'.') = 0 THEN '' ELSE substr({abs}, instr({abs},'.') + 1) END"
    );
    // The digits alone — sign and point removed. Condition 1 proves it is all
    // digits, so its length is the digit count.
    let digits = format!("replace(replace({column},'-',''),'.','')");
    let conditions = [
        // 0: stored as TEXT. TEXT affinity does not convert a BLOB, so `x'31392e3939'` passes
        // every string check below as `19.99`, then diesel's `FromSql<Text, Sqlite>` refuses it.
        format!("typeof({column}) = 'text'"),
        // 1-5: a plain decimal literal. Without the digit and sign counts, `''`, `'-'`, `'.'`,
        // `'--1'` and `'-1-'` pass and then fail `SqliteDecimal::from_sql` on load.
        format!("ltrim({digits}, '0123456789') = ''"),
        format!("length({digits}) >= 1"),
        format!("length({column}) - length(replace({column},'.','')) <= 1"),
        format!("length({column}) - length(replace({column},'-','')) <= 1"),
        format!("(instr({column},'-') = 0 OR instr({column},'-') = 1)"),
        // 6: scale.
        format!("{frac_len} <= {scale}"),
        // 7: precision, as the integer-digit budget NUMERIC(p, s) allows.
        format!(
            "length(ltrim({int_part}, '0')) <= {}",
            precision.saturating_sub(scale)
        ),
        // 8: canonical integer part, as `Decimal::normalize` writes it: a lone `0` or digits
        // starting `1`-`9`. Rejects `007.5`, `0019` and `.5`.
        format!(
            "length({int_part}) >= 1 AND ({int_part} = '0' OR substr({int_part}, 1, 1) BETWEEN '1' AND '9')"
        ),
        // 9: canonical fractional part: `Decimal::normalize` strips trailing zeros and drops an
        // empty point (`19.00` is `19`). Rejects `19.90`, `0.10` and a bare trailing `.`.
        format!(
            "(instr({abs},'.') = 0 OR (length({frac}) >= 1 AND substr({frac}, length({frac}), 1) != '0'))"
        ),
        // 10: no negative zero — `Decimal::normalize` converts -0 to 0, so
        // the wrapper never writes `-0` (`-0.0` is already caught by 9).
        format!("(instr({column},'-') = 0 OR ltrim({digits},'0') != '')"),
    ];
    format!("CHECK ({column} IS NULL OR ({}))", conditions.join(" AND "))
}

/// The text values that `sqlite_decimal_check(_, 10, 2)` rejects (issues #1924,
/// #2636). The generator test and the declarative-lane tests (#2598) use this
/// one list.
#[cfg(test)]
pub const SQLITE_DECIMAL_10_2_REJECTS: &[&str] = &[
    // Over budget.
    "123456789.99",
    "19.999",
    "123456.789",
    // Malformed: no digit, or a stray or duplicated sign.
    "",
    "-",
    ".",
    "-.",
    "--1",
    "-1-",
    "1.2.3",
    "abc",
    // Not canonical: a trailing fractional zero, or a bare trailing point.
    "19.90",
    "0.10",
    "19.0",
    "0.0",
    "19.",
    "-19.90",
    // Not canonical: leading zeros in the integer part, or no integer part.
    "007.5",
    "0019",
    "00.5",
    ".5",
    "-.5",
    // Negative zero: `Decimal::normalize` writes 0.
    "-0",
    "-0.0",
];
