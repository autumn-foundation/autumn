//! Full-text search: its migration SQL and the model's search config.

use std::fmt::Write as _;

use autumn_web::config::DatabaseBackend;

use crate::generate::GenerateError;

use super::singularize;

/// Backend-aware `up.sql` for the full-text-search scaffold (issue #1910).
///
/// * **Postgres**: a stored generated `search_vector` `tsvector` column
///   (`setweight`/`to_tsvector` per `SEARCH_FIELDS` weight) plus a GIN index.
/// * **`SQLite`**: an **external-content FTS5 virtual table** `"<table>__fts"`
///   over the same `SEARCH_FIELDS` columns (tokenized `unicode61`, so case
///   folding covers the full Unicode range), kept in sync with `AFTER
///   INSERT`/`DELETE`/`UPDATE` triggers on the base table, and backfilled with
///   the FTS5 `'rebuild'` command. `SQLite` FTS5 has no per-language stemmer, so
///   `language` is unused on that arm (it selects the tokenizer, not a Postgres
///   text-search dictionary). The generated repository (`#[repository(...,
///   searchable)]`) queries this table with `MATCH` + `bm25()` ranking.
///
/// # Errors
/// On the `SQLite` arm, returns [`GenerateError::Config`] when a `#[searchable]`
/// field uses an FTS5-reserved column name (`rowid`/`rank`, or one colliding
/// with the generated `<table>__fts` table) — `SQLite` would otherwise reject
/// the generated `CREATE VIRTUAL TABLE … fts5(…)` only at `autumn migrate` time.
/// The Postgres arm never errors.
pub fn add_search_up_sql_for(
    backend: DatabaseBackend,
    table: &str,
    language: &str,
    fields: &[(String, char)],
) -> Result<String, GenerateError> {
    match backend {
        DatabaseBackend::Sqlite => {
            // FTS5 rejects reserved indexed-column names at migrate time; catch
            // them at generate time instead (issue #1910, epic #1614 AC #4).
            reject_reserved_sqlite_search_columns(table, fields)?;
            Ok(sqlite_add_search_up_sql(table, fields))
        }
        DatabaseBackend::Postgres => {
            let mut out = String::new();
            let _ = writeln!(
                out,
                "-- autumn-safety: potentially-blocking \n\
                 -- adding stored generated column will backfill existing rows"
            );

            let safe_lang: String = language
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '.')
                .collect();
            let safe_lang = if safe_lang.is_empty() {
                "simple".to_string()
            } else {
                safe_lang
            };

            let mut expr = String::new();
            for (i, (field, weight)) in fields.iter().enumerate() {
                if i > 0 {
                    expr.push_str(" || ");
                }
                let _ = write!(
                    expr,
                    "setweight(to_tsvector('{safe_lang}'::regconfig, coalesce(\"{field}\"::text, '')), '{weight}')"
                );
            }

            let _ = writeln!(
                out,
                "ALTER TABLE {table} ADD COLUMN search_vector tsvector GENERATED ALWAYS AS ({expr}) STORED;"
            );
            let _ = writeln!(
                out,
                "CREATE INDEX idx_{table}_search_vector ON {table} USING gin(search_vector);"
            );
            Ok(out)
        }
    }
}

/// True iff `column` is a name FTS5 forbids for an indexed column of the
/// generated `<table>__fts` external-content table (issue #1910).
///
/// FTS5 reserves the column names `rowid` and `rank` (the auto rowid alias and
/// the ranking pseudo-column) and forbids a column named the same as the FTS
/// table itself (that identifier is the table's special "command" column). All
/// three are matched **case-insensitively** — `SQLite` rejects `RANK`/`RowId`
/// exactly as `rank`/`rowid`. Quoting the identifier does **not** help: these
/// are special FTS5 names, not merely SQL keywords, so `SQLite` returns a
/// `reserved fts5 column name` error (or a `vtable constructor failed` error
/// for the self-collision) at `CREATE VIRTUAL TABLE` time.
#[must_use]
pub(super) const fn is_fts5_reserved_search_column(column: &str, fts_table: &str) -> bool {
    column.eq_ignore_ascii_case("rowid")
        || column.eq_ignore_ascii_case("rank")
        || column.eq_ignore_ascii_case(fts_table)
}

/// Reject, at generate time, a `#[searchable]` field whose column name FTS5
/// reserves as an indexed column on the `SQLite` backend (issue #1910; epic
/// #1614 AC #4 "map or reject-at-generate").
///
/// Now that the `SQLite` search arm emits real `CREATE VIRTUAL TABLE
/// "<table>__fts" USING fts5(<cols>, …)` DDL, a model that marks a text field
/// named `rank`/`rowid` (or one colliding with the `<table>__fts` name) as
/// `#[searchable]` would generate DDL that only fails at `autumn migrate` time
/// with a `reserved fts5 column name` error. Catch it here with an actionable
/// message naming the offending field instead. The Postgres path is unaffected
/// (its `search_vector` generated column indexes the same fields with no such
/// reservation), so this guard is `SQLite`-only by construction — it is called
/// solely from the `SQLite` arm of [`add_search_up_sql_for`].
///
/// # Errors
/// Returns [`GenerateError::Config`] on the first offending field.
pub(super) fn reject_reserved_sqlite_search_columns(
    table: &str,
    fields: &[(String, char)],
) -> Result<(), GenerateError> {
    let fts_table = format!("{table}__fts");
    for (field, _) in fields {
        if is_fts5_reserved_search_column(field, &fts_table) {
            return Err(GenerateError::Config(format!(
                "the #[searchable] field '{field}' on table '{table}' uses an FTS5-reserved \
                 column name: SQLite would reject the generated `CREATE VIRTUAL TABLE \
                 \"{fts_table}\" USING fts5(...)` search index because FTS5 reserves the column \
                 names `rowid` and `rank` and forbids a column named the same as the FTS table \
                 (`{fts_table}`) — matched case-insensitively, and quoting the identifier does \
                 not help. Rename the field, or drop #[searchable] from it, to generate SQLite \
                 FTS5 search. (Postgres full-text search is unaffected.)"
            )));
        }
    }
    Ok(())
}

/// Backend-aware `down.sql` companion to [`add_search_up_sql_for`].
#[must_use]
pub fn add_search_down_sql_for(backend: DatabaseBackend, table: &str) -> String {
    match backend {
        DatabaseBackend::Sqlite => sqlite_add_search_down_sql(table),
        DatabaseBackend::Postgres => {
            let mut out = String::new();
            let _ = writeln!(out, "DROP INDEX IF EXISTS idx_{table}_search_vector;");
            let _ = writeln!(
                out,
                "ALTER TABLE {table} DROP COLUMN IF EXISTS search_vector;"
            );
            out
        }
    }
}

/// `SQLite` FTS5 `up.sql`: an external-content virtual table, its maintenance
/// triggers, and a backfill rebuild (issue #1910). The FTS table is
/// `"<table>__fts"`, indexes the `SEARCH_FIELDS` columns in priority order, and
/// mirrors the base table via `content='<table>', content_rowid='id'` so the
/// base table stays the single source of truth (the generated `bm25()`-ranked
/// `MATCH` query joins the two).
pub(super) fn sqlite_add_search_up_sql(table: &str, fields: &[(String, char)]) -> String {
    let fts = format!("{table}__fts");
    let cols: Vec<String> = fields.iter().map(|(f, _)| format!("\"{f}\"")).collect();
    let cols_csv = cols.join(", ");
    let new_vals: Vec<String> = fields.iter().map(|(f, _)| format!("new.\"{f}\"")).collect();
    let new_vals_csv = new_vals.join(", ");
    let old_vals: Vec<String> = fields.iter().map(|(f, _)| format!("old.\"{f}\"")).collect();
    let old_vals_csv = old_vals.join(", ");

    let mut out = String::new();
    let _ = writeln!(
        out,
        "-- autumn-safety: potentially-blocking \n\
         -- rebuilding the FTS5 index backfills every existing row"
    );
    // External-content FTS5 virtual table over the SEARCH_FIELDS columns.
    let _ = writeln!(
        out,
        "CREATE VIRTUAL TABLE \"{fts}\" USING fts5({cols_csv}, content='{table}', content_rowid='id', tokenize='unicode61');"
    );
    // Keep the index in sync with the base table (standard external-content
    // pattern): insert the new row, tombstone the old row on delete, and do both
    // on update.
    let _ = writeln!(
        out,
        "CREATE TRIGGER \"{fts}_ai\" AFTER INSERT ON \"{table}\" BEGIN\n  \
         INSERT INTO \"{fts}\"(rowid, {cols_csv}) VALUES (new.id, {new_vals_csv});\n\
         END;"
    );
    let _ = writeln!(
        out,
        "CREATE TRIGGER \"{fts}_ad\" AFTER DELETE ON \"{table}\" BEGIN\n  \
         INSERT INTO \"{fts}\"(\"{fts}\", rowid, {cols_csv}) VALUES('delete', old.id, {old_vals_csv});\n\
         END;"
    );
    let _ = writeln!(
        out,
        "CREATE TRIGGER \"{fts}_au\" AFTER UPDATE ON \"{table}\" BEGIN\n  \
         INSERT INTO \"{fts}\"(\"{fts}\", rowid, {cols_csv}) VALUES('delete', old.id, {old_vals_csv});\n  \
         INSERT INTO \"{fts}\"(rowid, {cols_csv}) VALUES (new.id, {new_vals_csv});\n\
         END;"
    );
    // Backfill the index for rows that already exist.
    let _ = writeln!(out, "INSERT INTO \"{fts}\"(\"{fts}\") VALUES('rebuild');");
    out
}

/// `SQLite` FTS5 `down.sql`: drop the maintenance triggers, then the FTS table.
pub(super) fn sqlite_add_search_down_sql(table: &str) -> String {
    let fts = format!("{table}__fts");
    let mut out = String::new();
    let _ = writeln!(out, "DROP TRIGGER IF EXISTS \"{fts}_au\";");
    let _ = writeln!(out, "DROP TRIGGER IF EXISTS \"{fts}_ad\";");
    let _ = writeln!(out, "DROP TRIGGER IF EXISTS \"{fts}_ai\";");
    let _ = writeln!(out, "DROP TABLE IF EXISTS \"{fts}\";");
    out
}

pub(super) fn strip_comments(src: &str) -> String {
    let chars: Vec<char> = src.chars().collect();
    let mut result = String::with_capacity(src.len());
    let mut i = 0;
    while i < chars.len() {
        // Line comment.
        if i + 1 < chars.len() && chars[i] == '/' && chars[i + 1] == '/' {
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            if i < chars.len() {
                result.push('\n');
                i += 1;
            } else {
                result.push(' ');
            }
            continue;
        }

        // Block comment, nested as in Rust.
        if i + 1 < chars.len() && chars[i] == '/' && chars[i + 1] == '*' {
            i += 2;
            let mut depth = 1;
            while i + 1 < chars.len() && depth > 0 {
                if chars[i] == '/' && chars[i + 1] == '*' {
                    depth += 1;
                    i += 2;
                } else if chars[i] == '*' && chars[i + 1] == '/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if depth > 0 {
                i = chars.len();
            }
            result.push(' ');
            continue;
        }

        // Raw string literal: r"...", r#"..."#, r##"..."##.
        if chars[i] == 'r' && i + 1 < chars.len() {
            let mut hash_count = 0;
            let mut j = i + 1;
            while j < chars.len() && chars[j] == '#' {
                hash_count += 1;
                j += 1;
            }
            if j < chars.len() && chars[j] == '"' {
                result.extend(&chars[i..=j]);
                i = j + 1;

                let mut closed = false;
                while i < chars.len() {
                    if chars[i] == '"' {
                        let mut match_hashes = true;
                        for h in 0..hash_count {
                            if i + 1 + h >= chars.len() || chars[i + 1 + h] != '#' {
                                match_hashes = false;
                                break;
                            }
                        }
                        if match_hashes {
                            result.push('"');
                            for _ in 0..hash_count {
                                result.push('#');
                            }
                            i += 1 + hash_count;
                            closed = true;
                            break;
                        }
                    }
                    result.push(chars[i]);
                    i += 1;
                }
                if !closed {
                    i = chars.len();
                }
                continue;
            }
        }

        // Double-quoted string.
        if chars[i] == '"' {
            result.push('"');
            i += 1;
            while i < chars.len() {
                let ch = chars[i];
                result.push(ch);
                if ch == '\\' && i + 1 < chars.len() {
                    result.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                if ch == '"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }

        result.push(chars[i]);
        i += 1;
    }
    result
}

/// Scan a model file content to extract the `#[searchable]` language and field weights.
#[must_use]
#[allow(dead_code)]
pub fn parse_model_search_config(content: &str) -> Option<(String, Vec<(String, char)>)> {
    parse_model_search_config_for_table(content, "")
}

/// Scan a model file content to extract the `#[searchable]` language and field weights for a specific table.
pub(super) fn is_matching_table_attr(attr_content: &str, table: &str) -> bool {
    let mut rest = attr_content;
    while let Some(pos) = rest.find("table") {
        let prev_char = if pos > 0 {
            rest.as_bytes().get(pos - 1)
        } else {
            None
        };
        let next_char = rest.as_bytes().get(pos + "table".len());
        let is_prev_boundary = prev_char.is_none_or(|&c| !c.is_ascii_alphanumeric() && c != b'_');
        let is_next_boundary = next_char.is_none_or(|&c| !c.is_ascii_alphanumeric() && c != b'_');
        if is_prev_boundary && is_next_boundary {
            let after_table = &rest[pos + "table".len()..];
            let trimmed = after_table.trim_start();
            if let Some(stripped_eq) = trimmed.strip_prefix('=') {
                let after_eq = stripped_eq.trim_start();

                let expected_value = format!("\"{table}\"");
                if after_eq.starts_with(&expected_value) {
                    return true;
                }

                // Raw string literal: r"table" or r#"table"#.
                if let Some(after_r) = after_eq.strip_prefix('r') {
                    let mut hash_count = 0;
                    let bytes = after_r.as_bytes();
                    while hash_count < bytes.len() && bytes[hash_count] == b'#' {
                        hash_count += 1;
                    }
                    let after_hashes = &after_r[hash_count..];
                    let expected_raw = format!("\"{table}\"");
                    if after_hashes.starts_with(&expected_raw) {
                        let after_quote = &after_hashes[expected_raw.len()..];
                        let mut match_close = true;
                        for h in 0..hash_count {
                            if after_quote.as_bytes().get(h) != Some(&b'#') {
                                match_close = false;
                                break;
                            }
                        }
                        if match_close {
                            return true;
                        }
                    }
                }
            }
        }
        rest = &rest[pos + "table".len()..];
    }
    false
}

#[allow(clippy::collapsible_if)]
pub(super) fn extract_diesel_column_name(attr: &str) -> Option<String> {
    let pos = attr.find("column_name")?;
    let after_col = &attr[pos + "column_name".len()..];
    let trimmed = after_col.trim_start();
    let stripped_eq = trimmed.strip_prefix('=')?;
    let after_eq = stripped_eq.trim_start();

    if let Some(stripped_quote) = after_eq.strip_prefix('"') {
        let quote_end = stripped_quote.find('"')?;
        return Some(stripped_quote[..quote_end].to_string());
    }

    // Raw string literal: r#"headline"# or r"headline".
    if let Some(after_r) = after_eq.strip_prefix('r') {
        let mut hash_count = 0;
        let bytes = after_r.as_bytes();
        while hash_count < bytes.len() && bytes[hash_count] == b'#' {
            hash_count += 1;
        }
        let after_hashes = &after_r[hash_count..];
        if let Some(stripped_quote) = after_hashes.strip_prefix('"') {
            if let Some(quote_end) = stripped_quote.find('"') {
                return Some(stripped_quote[..quote_end].to_string());
            }
        }
    }

    // Unquoted identifier: `column_name = headline` or `column_name = r#type`.
    let after_ident = after_eq.strip_prefix("r#").unwrap_or(after_eq);

    let mut id_chars = String::new();
    for c in after_ident.chars() {
        if c.is_alphanumeric() || c == '_' {
            id_chars.push(c);
        } else {
            break;
        }
    }
    if !id_chars.is_empty() {
        return Some(id_chars);
    }

    None
}

pub(super) fn has_attribute_boundary(rest: &str, pos: usize, keyword: &str) -> bool {
    let after = &rest[pos + keyword.len()..];
    after
        .chars()
        .next()
        .is_none_or(|c| c == '(' || c == ']' || c.is_whitespace())
}

pub(super) fn find_real_struct_keyword(src: &str, start_byte_offset: usize) -> Option<usize> {
    let mut chars = src.char_indices().peekable();
    while let Some(&(idx, _)) = chars.peek() {
        if idx < start_byte_offset {
            chars.next();
        } else {
            break;
        }
    }

    while let Some((idx, c)) = chars.next() {
        // Skip raw string literal
        if c == 'r' {
            let mut temp = chars.clone();
            let mut hash_count = 0;
            while let Some((_, '#')) = temp.peek() {
                hash_count += 1;
                temp.next();
            }
            if let Some((_, '"')) = temp.peek() {
                for _ in 0..hash_count {
                    chars.next();
                }
                chars.next(); // opening double quote '"'
                while let Some((_, rc)) = chars.next() {
                    if rc == '"' {
                        let mut match_hashes = true;
                        let mut check_chars = chars.clone();
                        for _ in 0..hash_count {
                            if check_chars.peek().is_some_and(|&(_, ch)| ch == '#') {
                                check_chars.next();
                            } else {
                                match_hashes = false;
                                break;
                            }
                        }
                        if match_hashes {
                            for _ in 0..hash_count {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                continue;
            }
        }

        // Skip standard double-quoted string
        if c == '"' {
            while let Some((_, sc)) = chars.next() {
                if sc == '\\' {
                    chars.next(); // Skip next char (escaped)
                } else if sc == '"' {
                    break;
                }
            }
            continue;
        }

        if c == 's' {
            let rest = &src[idx..];
            if rest.starts_with("struct") {
                let next_char = src[idx + "struct".len()..].chars().next();
                let is_followed_by_boundary =
                    next_char.is_none_or(|ch| !ch.is_ascii_alphanumeric() && ch != '_');

                let is_preceded_by_boundary = if idx == 0 {
                    true
                } else {
                    let prev_char = src[..idx].chars().next_back();
                    prev_char.is_none_or(|ch| !ch.is_ascii_alphanumeric() && ch != '_')
                };

                if is_followed_by_boundary && is_preceded_by_boundary {
                    return Some(idx);
                }
            }
        }
    }
    None
}

#[must_use]
#[allow(clippy::too_many_lines, clippy::collapsible_if)]
pub fn parse_model_search_config_for_table(
    content: &str,
    table: &str,
) -> Option<(String, Vec<(String, char)>)> {
    let clean_content = strip_comments(content);
    let mut language = "simple".to_string();
    let mut fields = Vec::new();

    // 1. Locate the model struct for `table`, anchored by `#[model]` or `#[autumn_web::model]`.
    let mut model_pos = None;
    let mut struct_pos = None;

    if !table.is_empty() {
        let mut rest = clean_content.as_str();
        while let Some(pos) = rest.find("#[model") {
            let offset = clean_content.len() - rest.len() + pos;
            if has_attribute_boundary(rest, pos, "#[model") {
                if let Some(close_bracket) = rest[pos..].find(']') {
                    let attr_content = &rest[pos..pos + close_bracket];
                    if is_matching_table_attr(attr_content, table) {
                        model_pos = Some(offset);
                        break;
                    }
                }
            }
            rest = &rest[pos + "#[model".len()..];
        }

        if model_pos.is_none() {
            let mut rest = clean_content.as_str();
            while let Some(pos) = rest.find("#[autumn_web::model") {
                let offset = clean_content.len() - rest.len() + pos;
                if has_attribute_boundary(rest, pos, "#[autumn_web::model") {
                    if let Some(close_bracket) = rest[pos..].find(']') {
                        let attr_content = &rest[pos..pos + close_bracket];
                        if is_matching_table_attr(attr_content, table) {
                            model_pos = Some(offset);
                            break;
                        }
                    }
                }
                rest = &rest[pos + "#[autumn_web::model".len()..];
            }
        }

        // Fallback: the PascalCase struct name.
        if model_pos.is_none() {
            let singular = singularize(table);
            let struct_name = crate::generate::naming::snake_to_pascal(&singular);

            let mut current_offset = 0;
            let mut found_struct_pos = None;
            while let Some(pos) = find_real_struct_keyword(&clean_content, current_offset) {
                let after_struct = &clean_content[pos + "struct".len()..];
                if let Some(first_word) = after_struct.split_whitespace().next() {
                    let clean_name =
                        first_word.trim_end_matches(|c: char| !c.is_alphanumeric() && c != '_');
                    if clean_name == struct_name {
                        found_struct_pos = Some(pos);
                        break;
                    }
                }
                current_offset = pos + "struct".len();
            }

            if let Some(s_pos) = found_struct_pos {
                let before_struct = &clean_content[..s_pos];

                let mut m_pos_opt = None;
                let mut rest_before = before_struct;
                while let Some(p) = rest_before.rfind("#[model") {
                    if has_attribute_boundary(rest_before, p, "#[model") {
                        m_pos_opt = Some(p);
                        break;
                    }
                    rest_before = &rest_before[..p];
                }

                let mut aw_pos_opt = None;
                let mut rest_before_aw = before_struct;
                while let Some(p) = rest_before_aw.rfind("#[autumn_web::model") {
                    if has_attribute_boundary(rest_before_aw, p, "#[autumn_web::model") {
                        aw_pos_opt = Some(p);
                        break;
                    }
                    rest_before_aw = &rest_before_aw[..p];
                }

                let best_pos = match (m_pos_opt, aw_pos_opt) {
                    (Some(p1), Some(p2)) => Some(std::cmp::max(p1, p2)),
                    (Some(p), None) | (None, Some(p)) => Some(p),
                    (None, None) => None,
                };

                if let Some(pos) = best_pos {
                    let in_between = &before_struct[pos..];
                    let has_other_struct = find_real_struct_keyword(in_between, 0).is_some();
                    if !has_other_struct {
                        model_pos = Some(pos);
                        struct_pos = Some(s_pos);
                    }
                }
            }
        }
    }

    if model_pos.is_none() {
        if table.is_empty() {
            let mut rest = clean_content.as_str();
            while let Some(pos) = rest.find("#[model") {
                if has_attribute_boundary(rest, pos, "#[model") {
                    model_pos = Some(clean_content.len() - rest.len() + pos);
                    break;
                }
                rest = &rest[pos + "#[model".len()..];
            }
            if model_pos.is_none() {
                let mut rest = clean_content.as_str();
                while let Some(pos) = rest.find("#[autumn_web::model") {
                    if has_attribute_boundary(rest, pos, "#[autumn_web::model") {
                        model_pos = Some(clean_content.len() - rest.len() + pos);
                        break;
                    }
                    rest = &rest[pos + "#[autumn_web::model".len()..];
                }
            }
        } else {
            return None;
        }
    }

    let struct_pos = if let Some(s_pos) = struct_pos {
        s_pos
    } else if let Some(m_pos) = model_pos {
        find_real_struct_keyword(&clean_content, m_pos)?
    } else {
        find_real_struct_keyword(&clean_content, 0)?
    };

    // 2. The language comes only from the struct-level `#[searchable]` before this struct.
    let before_struct = &clean_content[..struct_pos];
    let mut rest_before = before_struct;
    while let Some(pos) = rest_before.rfind("#[searchable") {
        let next_char = rest_before.as_bytes().get(pos + "#[searchable".len());
        let is_boundary =
            next_char.is_none_or(|&c| c == b']' || c == b'(' || c.is_ascii_whitespace());
        if !is_boundary {
            rest_before = &rest_before[..pos];
            continue;
        }
        let attr_chunk = &rest_before[pos..];
        if let Some(close_bracket) = attr_chunk.find(']') {
            let end_of_attr = pos + close_bracket + 1;
            let in_between = &before_struct[end_of_attr..];
            if in_between.contains('}')
                || in_between.contains(';')
                || find_real_struct_keyword(in_between, 0).is_some()
            {
                // This #[searchable] belongs to a preceding model/struct, not the current one.
                break;
            }
            let attr_content = &attr_chunk[..close_bracket];
            if let Some(lang_pos) = attr_content.find("language") {
                let after_lang = &attr_content[lang_pos + "language".len()..];
                if let Some(eq_pos) = after_lang.find('=') {
                    let after_eq = &after_lang[eq_pos + 1..];
                    if let Some(quote_start) = after_eq.find('"') {
                        let after_quote = &after_eq[quote_start + 1..];
                        if let Some(quote_end) = after_quote.find('"') {
                            language = after_quote[..quote_end].to_string();
                        }
                    }
                }
            }
        }
        break;
    }

    // 3. Extract the struct body by matching braces outside string literals.
    let mut struct_body = "";
    if let Some(open_brace_offset) = clean_content[struct_pos..].find('{') {
        let open_brace_pos = struct_pos + open_brace_offset;
        let chars: Vec<char> = clean_content[open_brace_pos + 1..].chars().collect();
        let mut brace_count = 1;
        let mut close_brace_offset = None;
        let mut i = 0;
        while i < chars.len() {
            // Check for raw string literal: r"..." or r#"..."#
            if chars[i] == 'r' && i + 1 < chars.len() {
                let mut hash_count = 0;
                let mut j = i + 1;
                while j < chars.len() && chars[j] == '#' {
                    hash_count += 1;
                    j += 1;
                }
                if j < chars.len() && chars[j] == '"' {
                    i = j + 1;
                    while i < chars.len() {
                        if chars[i] == '"' {
                            let mut match_hashes = true;
                            for h in 0..hash_count {
                                if i + 1 + h >= chars.len() || chars[i + 1 + h] != '#' {
                                    match_hashes = false;
                                    break;
                                }
                            }
                            if match_hashes {
                                i += 1 + hash_count;
                                break;
                            }
                        }
                        i += 1;
                    }
                    continue;
                }
            }

            // Check for standard double-quoted string
            if chars[i] == '"' {
                i += 1;
                while i < chars.len() {
                    let ch = chars[i];
                    if ch == '\\' && i + 1 < chars.len() {
                        i += 2;
                        continue;
                    }
                    if ch == '"' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                continue;
            }

            if chars[i] == '{' {
                brace_count += 1;
            } else if chars[i] == '}' {
                brace_count -= 1;
                if brace_count == 0 {
                    close_brace_offset = Some(i);
                    break;
                }
            }
            i += 1;
        }

        if let Some(offset) = close_brace_offset {
            let consumed: String = chars[..offset].iter().collect();
            let consumed_len = consumed.len();
            struct_body = &clean_content[open_brace_pos + 1..open_brace_pos + 1 + consumed_len];
        }
    }

    // 4. Collect the `#[searchable]` fields inside the struct body.
    let mut rest = struct_body;
    while let Some(pos) = rest.find("#[searchable") {
        let next_char = rest.as_bytes().get(pos + "#[searchable".len());
        let is_boundary =
            next_char.is_none_or(|&c| c == b']' || c == b'(' || c.is_ascii_whitespace());
        if !is_boundary {
            rest = &rest[pos + "#[searchable".len()..];
            continue;
        }

        let attr_chunk = &rest[pos..];
        let mut weight = 'D';

        if let Some(close_bracket) = attr_chunk.find(']') {
            let attr_content = &attr_chunk[..close_bracket];
            // Read `weight` from this attribute only.
            if let Some(w_pos) = attr_content.find("weight") {
                let after_weight = &attr_content[w_pos + "weight".len()..];
                if let Some(eq_pos) = after_weight.find('=') {
                    let after_eq = &after_weight[eq_pos + 1..];
                    if let Some(quote_start) = after_eq.find('"') {
                        let after_quote = &after_eq[quote_start + 1..];
                        if let Some(quote_end) = after_quote.find('"') {
                            let w_str = &after_quote[..quote_end];
                            if let Some(ch) = w_str.chars().next() {
                                let upper = ch.to_ascii_uppercase();
                                if upper == 'A' || upper == 'B' || upper == 'C' || upper == 'D' {
                                    weight = upper;
                                } else {
                                    weight = 'D';
                                }
                            }
                        }
                    }
                }
            }

            let after_attr = &attr_chunk[close_bracket + 1..];
            let mut line_to_parse = "";
            let mut field_attributes = Vec::new();

            let mut chars_iter = after_attr.char_indices().peekable();
            while let Some(&(idx, c)) = chars_iter.peek() {
                if c.is_whitespace() {
                    chars_iter.next();
                    continue;
                }

                if c == '/' {
                    let mut temp = chars_iter.clone();
                    temp.next(); // '/'
                    if let Some((_, '/')) = temp.peek() {
                        for (_, next_c) in chars_iter.by_ref() {
                            if next_c == '\n' {
                                break;
                            }
                        }
                        continue;
                    }
                }

                if c == '#' {
                    let mut temp = chars_iter.clone();
                    temp.next(); // '#'
                    if let Some((_, '[')) = temp.peek() {
                        chars_iter.next(); // '#'
                        chars_iter.next(); // '['

                        let start_attr_idx = idx;
                        let mut bracket_depth = 1;
                        let mut end_attr_idx = None;

                        for (c_idx, next_c) in chars_iter.by_ref() {
                            if next_c == '[' {
                                bracket_depth += 1;
                            } else if next_c == ']' {
                                bracket_depth -= 1;
                                if bracket_depth == 0 {
                                    end_attr_idx = Some(c_idx + next_c.len_utf8());
                                    break;
                                }
                            }
                        }

                        if let Some(end_idx) = end_attr_idx {
                            let attr_str = &after_attr[start_attr_idx..end_idx];
                            field_attributes.push(attr_str);
                            continue;
                        }
                    }
                }

                let rest_str = &after_attr[idx..];
                if let Some(nl_idx) = rest_str.find('\n') {
                    line_to_parse = rest_str[..nl_idx].trim();
                } else {
                    line_to_parse = rest_str.trim();
                }
                break;
            }

            if !line_to_parse.is_empty() {
                let mut parts = line_to_parse;
                if let Some(stripped_pub) = parts.strip_prefix("pub") {
                    parts = stripped_pub.trim();
                    if let Some(stripped_paren) = parts.strip_prefix('(')
                        && let Some(close_paren) = stripped_paren.find(')')
                    {
                        parts = stripped_paren[close_paren + 1..].trim();
                    }
                }
                if let Some(colon) = parts.find(':') {
                    let field_name = parts[..colon].trim().to_string();
                    let mut clean_field = field_name.as_str();
                    if let Some(stripped) = clean_field.strip_prefix("r#") {
                        clean_field = stripped;
                    }
                    if !clean_field.is_empty()
                        && clean_field.chars().all(|c| c.is_alphanumeric() || c == '_')
                    {
                        let mut final_col_name = clean_field.to_string();

                        // 1. `#[diesel(column_name)]` before `#[searchable]`: scan back to the
                        //    previous field separator outside brackets and parens.
                        let before_searchable_attr = &rest[..pos];
                        let mut prev_term_pos = 0;
                        let mut paren_depth = 0;
                        let mut bracket_depth = 0;
                        let chars_vec: Vec<char> = before_searchable_attr.chars().collect();
                        let mut char_idx = chars_vec.len();

                        while char_idx > 0 {
                            char_idx -= 1;
                            let c = chars_vec[char_idx];
                            if c == ')' {
                                paren_depth += 1;
                            } else if c == '(' {
                                if paren_depth > 0 {
                                    paren_depth -= 1;
                                }
                            } else if c == ']' {
                                bracket_depth += 1;
                            } else if c == '[' {
                                if bracket_depth > 0 {
                                    bracket_depth -= 1;
                                }
                            } else if paren_depth == 0 && bracket_depth == 0 {
                                if c == ';' || c == ',' || c == '{' {
                                    let mut byte_pos = 0;
                                    for &ch in &chars_vec[..=char_idx] {
                                        byte_pos += ch.len_utf8();
                                    }
                                    prev_term_pos = byte_pos;
                                    break;
                                }
                            }
                        }
                        let field_prefix = &before_searchable_attr[prev_term_pos..];

                        let mut scan_rest = field_prefix;
                        while let Some(d_pos) = scan_rest.find("#[diesel") {
                            let sub_chunk = &scan_rest[d_pos..];
                            let mut inner_bracket_depth = 0;
                            let mut closed_pos = None;
                            for (idx, c) in sub_chunk.char_indices() {
                                if c == '[' {
                                    inner_bracket_depth += 1;
                                } else if c == ']' {
                                    if inner_bracket_depth > 0 {
                                        inner_bracket_depth -= 1;
                                        if inner_bracket_depth == 0 {
                                            closed_pos = Some(idx);
                                            break;
                                        }
                                    }
                                }
                            }
                            if let Some(cb) = closed_pos {
                                let attr_content = &sub_chunk[..cb];
                                if let Some(custom_col) = extract_diesel_column_name(attr_content) {
                                    final_col_name = custom_col;
                                }
                                scan_rest = &sub_chunk[cb + 1..];
                            } else {
                                break;
                            }
                        }

                        // 2. Attributes after `#[searchable]` override those before it.
                        for attr in &field_attributes {
                            if let Some(custom_col) = extract_diesel_column_name(attr) {
                                final_col_name = custom_col;
                            }
                        }

                        fields.push((final_col_name, weight));
                    }
                }
            }
        }

        rest = &rest[pos + "#[searchable".len()..];
    }

    if fields.is_empty() {
        None
    } else {
        Some((language, fields))
    }
}
