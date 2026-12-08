//! Idempotent edits to `src/schema.rs`, `src/main.rs`, and the various
//! `mod.rs` files that the generators have to touch.
//!
//! All functions here are pure string transformations — no I/O. The
//! generator decides how to use them; the [`emit`] module decides when to
//! write them out.
//!
//! [`emit`]: super::emit

use std::fmt::Write as _;

use autumn_web::config::DatabaseBackend;

use super::dsl::{Field, IdType};

mod app_wiring;
mod cargo_deps;
mod cargo_features;
mod columns_sql;
pub(super) mod create_sql;
mod main_rs;
mod search;

pub use self::app_wiring::{
    add_jobs_registration_to_app, add_mail_preview_to_app, add_policy_registration_to_app,
    add_remember_middleware_to_app, augment_registered_jobs, remove_job_entry,
    remove_jobs_registration_from_app, remove_mail_preview_from_app,
    remove_policy_registration_from_app, remove_remember_middleware_from_app,
};
pub(super) use self::cargo_deps::{declares_package, ensure_dependency_feature};
pub use self::cargo_deps::{
    ensure_autumn_web_feature_status, ensure_dev_dependency_test_support,
    ensure_dev_dependency_tokio_test_features,
};
use self::cargo_features::remove_single_line;
pub use self::cargo_features::{
    ensure_autumn_web_feature, remove_autumn_web_dev_dependency_feature, remove_autumn_web_feature,
};
pub use self::columns_sql::{
    MigrationShape, add_columns_down_sql_for, add_columns_up_sql_for, detect_migration_shape,
    encrypt_columns_down_sql, encrypt_columns_up_sql, remove_columns_down_sql_for,
    remove_columns_up_sql_for,
};
#[cfg(test)]
pub use self::create_sql::SQLITE_DECIMAL_10_2_REJECTS;
pub use self::create_sql::{
    create_table_sql_with_metadata_and_id_for, drop_table_sql, position_triggers_down_sql_for,
    position_triggers_up_sql_for, sqlite_decimal_check, unique_index_name, unique_index_sql,
};
pub use self::main_rs::{
    link_models_into_seed_bin, remove_main_mod_declarations, remove_routes_entries,
    remove_routes_entries_with_prefix, unlink_models_from_seed_bin, update_main_rs,
};
pub use self::search::{
    add_search_down_sql_for, add_search_up_sql_for, parse_model_search_config_for_table,
};

/// Append a `pub mod <name>;` line to a `mod.rs` file, returning the new
/// contents. Idempotent: a second call with the same name is a no-op.
#[must_use]
pub fn add_mod_declaration(existing: &str, name: &str) -> String {
    let line = format!("pub mod {name};");
    if existing
        .lines()
        .any(|l| l.trim() == line || l.trim() == format!("mod {name};"))
    {
        return existing.to_owned();
    }
    if existing.is_empty() {
        return format!("{line}\n");
    }
    let trimmed = existing.trim_end();
    format!("{trimmed}\n{line}\n")
}

/// Inverse of [`add_mod_declaration`] (`autumn destroy`, issue #1048).
///
/// Removes the exact `pub mod <name>;` line [`add_mod_declaration`] would
/// have inserted. A no-op (returns `existing` unchanged) if that line isn't
/// present — either because it was already destroyed, or because the module
/// pre-existed as a bare `mod <name>;` that `add_mod_declaration` itself
/// never touches (and destroy must not touch either).
#[must_use]
pub fn remove_mod_declaration(existing: &str, name: &str) -> String {
    let line = format!("pub mod {name};");
    let lines: Vec<&str> = existing.lines().collect();
    let Some(idx) = lines.iter().position(|l| l.trim() == line) else {
        return existing.to_owned();
    };
    remove_single_line(&lines, idx, existing.ends_with('\n'))
}

/// Build a new `diesel::table!` block for the given table, emitting the `id`
/// column with the caller-supplied `id_type`.
// Test-only Postgres wrapper; production calls `schema_table_block_with_id_for`.
#[cfg(test)]
#[must_use]
pub fn schema_table_block_with_id(table: &str, fields: &[Field], id_type: IdType) -> String {
    schema_table_block_with_id_for(DatabaseBackend::Postgres, table, fields, id_type)
}

/// `schema_table_block_with_id` for a specific database `backend` (`SQLite`
/// foundation, issue #1614). The Postgres path is byte-for-byte identical to
/// the historical output; the `SQLite` path uses the diesel sql-types that
/// diesel's `SQLite` backend actually implements (`Text` for `Uuid`/`Jsonb`,
/// `Binary` for `Bytea`, `Timestamp` for `Timestamptz`, …) via
/// [`super::dsl::Field::schema_type_for`].
#[must_use]
pub fn schema_table_block_with_id_for(
    backend: DatabaseBackend,
    table: &str,
    fields: &[Field],
    id_type: IdType,
) -> String {
    let mut out = String::with_capacity(fields.len() * 40 + 128);
    out.push_str("diesel::table! {\n");
    let _ = writeln!(out, "    {table} (id) {{");
    let _ = writeln!(out, "        id -> {},", id_type.schema_type_for(backend));
    for f in fields {
        let _ = writeln!(out, "        {} -> {},", f.name, f.schema_type_for(backend));
    }
    out.push_str("        created_at -> Timestamp,\n");
    out.push_str("    }\n");
    out.push_str("}\n");
    out
}

/// Append a new `diesel::table!` block to `src/schema.rs`. Idempotent: if a
/// block defining `table` already exists, returns `existing` unchanged.
///
/// This is the BigSerial-default wrapper. Use [`append_schema_table_with_id`]
/// when the caller needs to control the primary-key type.
#[must_use]
pub fn append_schema_table(existing: &str, table: &str, fields: &[Field]) -> String {
    append_schema_table_with_id(existing, table, fields, IdType::BigSerial)
}

/// Like [`append_schema_table`] but honours the caller-supplied `id_type`.
#[must_use]
pub fn append_schema_table_with_id(
    existing: &str,
    table: &str,
    fields: &[Field],
    id_type: IdType,
) -> String {
    append_schema_table_with_id_for(DatabaseBackend::Postgres, existing, table, fields, id_type)
}

/// [`append_schema_table_with_id`] for a specific database `backend` (issue
/// #1614). The Postgres path stays byte-for-byte identical.
#[must_use]
pub fn append_schema_table_with_id_for(
    backend: DatabaseBackend,
    existing: &str,
    table: &str,
    fields: &[Field],
    id_type: IdType,
) -> String {
    if has_table(existing, table) {
        return existing.to_owned();
    }
    let block = schema_table_block_with_id_for(backend, table, fields, id_type);
    if existing.is_empty() {
        return block;
    }
    let trimmed = existing.trim_end();
    format!("{trimmed}\n\n{block}")
}

/// True iff `existing` already contains a `<table> (...)` definition.
fn has_table(existing: &str, table: &str) -> bool {
    let needle = format!("{table} (");
    existing.lines().any(|l| l.trim().starts_with(&needle))
}

/// Inverse of [`append_schema_table_with_id`]/[`append_schema_table`]
/// (`autumn destroy`, issue #1048).
///
/// Removes the whole `diesel::table! { <table> (...) { ... } }` block for
/// `table`, plus the single blank separator line
/// [`append_schema_table_with_id`] inserts before it when appending to a
/// non-empty file — so removing the last table restores the file byte-for-
/// byte to whatever preceded it (including becoming empty, in which case the
/// caller deletes the file rather than leaving a blank `src/schema.rs`).
///
/// A no-op (returns `existing` unchanged) if `table` isn't declared, if the
/// block's shape doesn't match what `append_schema_table_with_id` would have
/// produced (hand-edited/malformed), or if the block's content isn't
/// byte-identical to `expected_block` (the literal text this generator
/// invocation would append for `table`) — the last check protects a
/// same-named table that pre-existed with different columns from ever being
/// destroyed (issue #1048 PR review): destroy never corrupts, nor deletes, a
/// table it didn't itself produce.
#[must_use]
pub fn remove_schema_table(existing: &str, table: &str, expected_block: &str) -> String {
    if !has_table(existing, table) {
        return existing.to_owned();
    }
    let lines: Vec<&str> = existing.lines().collect();
    let needle = format!("{table} (");
    let Some(table_line_idx) = lines.iter().position(|l| l.trim().starts_with(&needle)) else {
        return existing.to_owned();
    };
    if table_line_idx == 0 || lines[table_line_idx - 1].trim() != "diesel::table! {" {
        return existing.to_owned();
    }
    let open_idx = table_line_idx - 1;
    let Some(inner_close_offset) = lines[table_line_idx + 1..]
        .iter()
        .position(|l| l.trim() == "}")
    else {
        return existing.to_owned();
    };
    let inner_close_idx = table_line_idx + 1 + inner_close_offset;
    let Some(outer_close_line) = lines.get(inner_close_idx + 1) else {
        return existing.to_owned();
    };
    if outer_close_line.trim() != "}" {
        return existing.to_owned();
    }
    let outer_close_idx = inner_close_idx + 1;

    let found_block = format!("{}\n", lines[open_idx..=outer_close_idx].join("\n"));
    if found_block != expected_block {
        return existing.to_owned();
    }

    let mut start = open_idx;
    if start > 0 && lines[start - 1].trim().is_empty() {
        start -= 1;
    }

    let mut new_lines: Vec<&str> = Vec::with_capacity(lines.len());
    new_lines.extend_from_slice(&lines[..start]);
    if outer_close_idx + 1 < lines.len() {
        new_lines.extend_from_slice(&lines[outer_close_idx + 1..]);
    }
    let mut out = new_lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// Public predicate: whether `schema` already declares a `<table>` block.
///
/// Generators use this to detect a collision before emitting a migration that
/// would otherwise `CREATE TABLE` a name the project already owns.
#[must_use]
pub fn schema_has_table(schema: &str, table: &str) -> bool {
    has_table(schema, table)
}

/// The column names already declared for `table` in `schema` (`src/schema.rs`
/// as [`append_schema_table`] shapes it), or an empty `Vec` if `table` isn't
/// declared there at all.
///
/// Used by `add_columns_up_sql`/`remove_columns_down_sql` (issue #1032
/// review follow-up) to extend their unique-index collision check beyond the
/// columns being added/removed in the current `AddXToY`/`RemoveXFromY`
/// migration: a plain index on some *other*, already-existing column named
/// `<field>_unique` would otherwise collide with a newly-added `unique`
/// field's own index name with no way for `unique_index_name` to see it,
/// since it only ever receives the fields touched by one `generate`
/// invocation. This generator has no DB introspection, so `schema.rs` (which
/// every model/scaffold generator keeps in sync with the migrations it
/// writes) is the closest thing to a durable record of a table's existing
/// columns across separate `generate` invocations — only as reliable as
/// `schema.rs` staying in sync with the real database, the same assumption
/// every other generator here already makes of it.
fn existing_schema_columns(schema: &str, table: &str) -> Vec<String> {
    let needle = format!("{table} (");
    let Some(start) = schema.lines().position(|l| l.trim().starts_with(&needle)) else {
        return Vec::new();
    };
    schema
        .lines()
        .skip(start + 1)
        .take_while(|l| !l.trim().starts_with('}'))
        .filter_map(|l| l.trim().trim_end_matches(',').split_once(" -> "))
        .map(|(name, _)| name.to_owned())
        .collect()
}

#[allow(clippy::option_if_let_else, clippy::too_many_lines)]
pub fn singularize(s: &str) -> String {
    if s == "series" {
        return "series".to_string();
    }
    if let Some(stripped) = s.strip_suffix("people") {
        return format!("{stripped}person");
    }
    if let Some(stripped) = s.strip_suffix("children") {
        return format!("{stripped}child");
    }

    let is_false_men = s == "specimen"
        || s == "regimen"
        || s == "abdomen"
        || s == "lumen"
        || s == "omen"
        || s == "semen"
        || s == "hymen"
        || s == "acumen"
        || s == "bitumen"
        || s == "stamen"
        || s.ends_with("specimen")
        || s.ends_with("regimen")
        || s.ends_with("abdomen")
        || s.ends_with("lumen")
        || s.ends_with("omen")
        || s.ends_with("semen")
        || s.ends_with("hymen")
        || s.ends_with("acumen")
        || s.ends_with("bitumen")
        || s.ends_with("stamen");

    if s == "men" {
        return "man".to_string();
    }
    if s == "women" {
        return "woman".to_string();
    }
    if s.ends_with("men") && !is_false_men {
        let stripped = s.strip_suffix("men").unwrap();
        return format!("{stripped}man");
    }
    if s.ends_with("women") {
        let stripped = s.strip_suffix("women").unwrap();
        return format!("{stripped}woman");
    }
    if s.ends_with("ves") {
        if s.ends_with("lives") {
            return format!("{}life", s.strip_suffix("lives").unwrap());
        }
        if s.ends_with("knives") {
            return format!("{}knife", s.strip_suffix("knives").unwrap());
        }
        if s.ends_with("wives") {
            return format!("{}wife", s.strip_suffix("wives").unwrap());
        }
        if s.ends_with("ives") {
            return s.strip_suffix('s').unwrap().to_string();
        }
        let stripped = s.strip_suffix("ves").unwrap();
        return format!("{stripped}f");
    }

    if let Some(stripped) = s.strip_suffix("ies") {
        if s.ends_with("movies") || s.ends_with("cookies") || s.ends_with("zombies") {
            format!("{stripped}ie")
        } else {
            format!("{stripped}y")
        }
    } else if let Some(stripped) = s.strip_suffix("es") {
        if s.ends_with("ches")
            || s.ends_with("shes")
            || s.ends_with("xes")
            || s.ends_with("ses")
            || s.ends_with("zes")
        {
            if s.ends_with("statuses")
                || s.ends_with("aliases")
                || s.ends_with("buses")
                || s.ends_with("sses")
                || s.ends_with("lenses")
            {
                stripped.to_owned()
            } else if s.ends_with("yses") {
                format!("{stripped}is")
            } else if s == "crises" {
                "crisis".to_string()
            } else if s == "diagnoses" {
                "diagnosis".to_string()
            } else if s == "neuroses" {
                "neurosis".to_string()
            } else if s == "bases" {
                "basis".to_string()
            } else if s == "oases" {
                "oasis".to_string()
            } else if s.ends_with("ases")
                || s.ends_with("ises")
                || s.ends_with("oses")
                || s.ends_with("uses")
                || s.ends_with("ses")
            {
                format!("{stripped}e")
            } else {
                stripped.to_owned()
            }
        } else {
            format!("{stripped}e")
        }
    } else if let Some(stripped) = s.strip_suffix('s') {
        if s.ends_with("ss")
            || s == "news"
            || s == "status"
            || s == "alias"
            || s == "bus"
            || s == "lens"
            || s == "virus"
            || s == "canvas"
            || s == "analysis"
            || s == "basis"
            || s == "crisis"
        {
            s.to_owned()
        } else {
            stripped.to_owned()
        }
    } else {
        s.to_owned()
    }
}

#[cfg(test)]
// The `{…}` in test inputs like `"rank:position{scope:board_id}"` is DSL syntax, not a
// format argument.
#[allow(clippy::literal_string_with_formatting_args)]
mod tests;
