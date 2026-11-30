//! Derive `src/schema.rs` from the models (issue #1975, Decision 1).
//!
//! `schema diff --write-migration` calls [`sync_for_plan`]. The sync:
//!
//! - writes a `diesel::table!` block for each managed model;
//! - keeps a block that already has the same columns, types and key;
//! - removes the block of a dropped managed table;
//! - gives the block of a renamed table the new name, and keeps its attributes;
//! - updates `joinable!` and `allow_tables_to_appear_in_same_query!`;
//! - never changes the block of an unmanaged table.
//!
//! The sync does not write a block in these conditions. It reports the table
//! as skipped:
//!
//! - the parser skipped a field of the model (for example an enum field);
//! - a name is not a Rust identifier, or a column type has no diesel type;
//! - the block has attributes (for example `#[sql_name]`) and does not match;
//! - the scanner cannot read the block (for example `posts {` with no key).
//!
//! `schema doctor` uses [`check_tables`] for its `schema-rs-drift` row.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use autumn_schema_core::{Backend, Column, ColumnType, Table};

use super::diff::{MigrationPlan, SchemaChange};
use super::parse::ParsedSchema;
use crate::generate::introspect::{
    ends_in_word, is_in_comment_or_string, macro_path_start, scan_code, schema_block_range,
};

/// The path of the diesel schema file, from the project root.
pub const SCHEMA_RS_PATH: &str = "src/schema.rs";

/// The result of a sync.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SchemaRsSync {
    /// The new file text.
    pub text: String,
    /// Tables whose block the sync added or replaced.
    pub written: Vec<String>,
    /// Tables whose block the sync removed.
    pub removed: Vec<String>,
    /// `(old, new)` for each block that the sync gave a new table name.
    pub renamed: Vec<(String, String)>,
    /// Tables the sync did not write, with the reason.
    pub skipped: Vec<(String, String)>,
}

/// The result of [`check_tables`].
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SchemaRsCheck {
    /// Managed tables whose block is missing or stale.
    pub stale: Vec<String>,
    /// Managed tables that the check cannot compare, with the reason.
    pub unchecked: Vec<(String, String)>,
    /// True when a `joinable!` or allow list needs a change, also with no
    /// stale block.
    pub stale_macros: bool,
}

/// Render the `diesel::table!` block for `table`. With a Postgres schema,
/// the header is `schema.table (key) {`.
///
/// # Errors
///
/// Returns the reason when the block cannot be rendered.
pub fn render_block_in(table: &Table, schema: Option<&str>) -> Result<String, String> {
    let mut name = ident_token(&table.name)
        .ok_or_else(|| format!("the table name `{}` is not a Rust identifier", table.name))?;
    if let Some(schema) = schema {
        let schema = ident_token(schema)
            .ok_or_else(|| format!("the schema name `{schema}` is not a Rust identifier"))?;
        name = format!("{schema}.{name}");
    }
    if table.primary_key.is_empty() {
        return Err("the table has no primary key".to_owned());
    }
    let pk = table
        .primary_key
        .iter()
        .map(|c| column_token(c))
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = format!("diesel::table! {{\n    {name} ({}) {{\n", pk.join(", "));
    for column in &table.columns {
        let _ = writeln!(
            out,
            "        {} -> {},",
            column_token(&column.name)?,
            diesel_type(column, table.backend)?
        );
    }
    out.push_str("    }\n}\n");
    Ok(out)
}

/// Update `existing` (the `src/schema.rs` text). First, apply the table drops
/// and renames of `plan`. Then write the managed tables of `desired`.
#[must_use]
pub fn sync_for_plan(existing: &str, desired: &ParsedSchema, plan: &MigrationPlan) -> SchemaRsSync {
    sync(existing, desired, &plan_edits(plan))
}

/// Compare the blocks in `existing` with the managed tables of `desired`.
#[must_use]
pub fn check_tables(existing: &str, desired: &ParsedSchema) -> SchemaRsCheck {
    let sync = sync(existing, desired, &PlanEdits::default());
    SchemaRsCheck {
        stale_macros: sync.written.is_empty() && sync.text != existing,
        stale: sync.written,
        unchecked: sync.skipped,
    }
}

/// Check that `text` is valid Rust and declares each table once. The sync
/// edits text, so this guard stops it from writing a broken file.
///
/// # Errors
///
/// Returns the reason when the text does not parse or declares a table twice.
pub fn validate(text: &str) -> Result<(), String> {
    let file = syn::parse_file(text).map_err(|e| format!("the result is not valid Rust: {e}"))?;
    let mut seen = BTreeSet::new();
    for item in &file.items {
        let syn::Item::Macro(call) = item else {
            continue;
        };
        if call
            .mac
            .path
            .segments
            .last()
            .is_none_or(|s| s.ident != "table")
        {
            continue;
        }
        // The table name is the first word of the body after `use ...;`
        // declarations. Attributes are groups. In `schema.table`, it is the
        // word after the `.`.
        let tokens: Vec<proc_macro2::TokenTree> = call.mac.tokens.clone().into_iter().collect();
        let mut in_use = false;
        let mut name = None;
        for (i, t) in tokens.iter().enumerate() {
            match t {
                proc_macro2::TokenTree::Punct(p) if in_use && p.as_char() == ';' => in_use = false,
                _ if in_use => {}
                proc_macro2::TokenTree::Ident(ident) if ident == "use" => in_use = true,
                proc_macro2::TokenTree::Ident(ident) => {
                    let table = match (tokens.get(i + 1), tokens.get(i + 2)) {
                        (
                            Some(proc_macro2::TokenTree::Punct(dot)),
                            Some(proc_macro2::TokenTree::Ident(table)),
                        ) if dot.as_char() == '.' => table,
                        _ => ident,
                    };
                    name = Some(unraw(&table.to_string()).to_owned());
                    break;
                }
                _ => {}
            }
        }
        if let Some(name) = name
            && !seen.insert(name.clone())
        {
            return Err(format!("the table `{name}` is declared twice"));
        }
    }
    Ok(())
}

/// The edits of a plan that `src/schema.rs` follows.
#[derive(Default)]
struct PlanEdits {
    /// `(old, new)` table names. `None` is a drop.
    tables: Vec<(String, Option<String>)>,
    /// `(table, old column, new column)`.
    columns: Vec<(String, String, String)>,
}

/// The table of a possibly qualified `schema.table` name.
fn bare_table(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |(_, table)| table)
}

/// The table drops and renames, and the column renames, of `plan`.
fn plan_edits(plan: &MigrationPlan) -> PlanEdits {
    let mut edits = PlanEdits::default();
    for change in &plan.changes {
        match change {
            SchemaChange::DropTable(table) => edits.tables.push((table.name.clone(), None)),
            SchemaChange::RenameTable { from, to } => {
                edits
                    .tables
                    .push((bare_table(from).to_owned(), Some(to.clone())));
            }
            SchemaChange::RenameColumn { table, from, to } => {
                edits
                    .columns
                    .push((bare_table(table).to_owned(), from.clone(), to.clone()));
            }
            _ => {}
        }
    }
    edits
}

/// Apply the table edits, then write the managed tables of `desired`. Then
/// apply the column renames to `joinable!`, and remove each `joinable!` that
/// names a column that its managed table no longer has.
fn sync(existing: &str, desired: &ParsedSchema, edits: &PlanEdits) -> SchemaRsSync {
    let mut out = SchemaRsSync {
        text: existing.to_owned(),
        ..SchemaRsSync::default()
    };
    let held = apply_removals(&mut out, &edits.tables);
    // Managed tables whose block now has the model's columns.
    let mut current: Vec<&Table> = Vec::new();

    let blocked: BTreeSet<&str> = desired
        .diagnostics
        .iter()
        .map(|d| d.table.as_str())
        .collect();
    for table in desired
        .tables
        .iter()
        .filter(|t| t.managed && !held.contains(&t.name))
    {
        if blocked.contains(table.name.as_str()) {
            out.skipped.push((
                table.name.clone(),
                "the parser skipped a field of the model".to_owned(),
            ));
            continue;
        }
        let token = ident_token(&table.name).unwrap_or_else(|| table.name.clone());
        let range = schema_block_range(&out.text, &token);
        let shape = range.map(|(start, end)| block_shape(&out.text[start..end]));
        // A block in a Postgres schema keeps its schema.
        let schema = table
            .schema
            .clone()
            .or_else(|| shape.as_ref().and_then(|s| s.as_ref()?.schema.clone()));
        let block = match render_block_in(table, schema.as_deref()) {
            Ok(block) => block,
            Err(reason) => {
                out.skipped.push((table.name.clone(), reason));
                continue;
            }
        };
        match range {
            Some((start, end)) => {
                let shape = shape.flatten();
                if shape.as_ref().is_some_and(|s| s.matches(table)) {
                    current.push(table);
                    continue;
                }
                if shape.is_none_or(|s| s.has_attrs) {
                    out.skipped.push((
                        table.name.clone(),
                        "the block has attributes or an unknown shape; edit it by hand".to_owned(),
                    ));
                    continue;
                }
                out.text = format!(
                    "{}{}{}",
                    &out.text[..start],
                    block.trim_end(),
                    &out.text[end..]
                );
            }
            // A block that the scanner cannot find, such as `posts {` with no
            // key: do not add a second block for the same table.
            None if has_header(&out.text, &token) => {
                out.skipped.push((
                    table.name.clone(),
                    "the block has an unknown shape; edit it by hand".to_owned(),
                ));
                continue;
            }
            None if out.text.trim().is_empty() => out.text = block,
            None => out.text = format!("{}\n\n{block}", out.text.trim_end()),
        }
        out.written.push(table.name.clone());
        current.push(table);
    }
    // Column renames move a `joinable!` only when the block of its table now
    // has the new column. A skipped block keeps the old column, so its
    // `joinable!` keeps it too.
    for (table, from, to) in &edits.columns {
        if !current.iter().any(|t| t.name == *table) {
            continue;
        }
        let to = ident_token(to).unwrap_or_else(|| to.clone());
        out.text = edit_joinables(&out.text, |left, right, column| {
            if unraw(left) == table && unraw(column) == from {
                JoinEdit::Replace(left.to_owned(), right.to_owned(), to.clone())
            } else {
                JoinEdit::Keep
            }
        });
    }
    out.text = edit_joinables(&out.text, |left, _, column| {
        let stale = current
            .iter()
            .find(|t| t.name == unraw(left))
            .is_some_and(|t| !t.columns.iter().any(|c| c.name == unraw(column)));
        if stale {
            JoinEdit::Remove
        } else {
            JoinEdit::Keep
        }
    });
    out
}

/// Drop or rename the blocks in `removals` (`None` drops, `Some` renames),
/// and update the macros. Returns the new names of the renames it did not
/// do. The table loop does not write those, so the file never gets a second
/// block for one table.
fn apply_removals(
    out: &mut SchemaRsSync,
    removals: &[(String, Option<String>)],
) -> BTreeSet<String> {
    let mut held = BTreeSet::new();
    for (old, new) in removals {
        let new_token = match new.as_deref().map(|n| (n, ident_token(n))) {
            Some((n, None)) => {
                out.skipped.push((
                    old.clone(),
                    format!("the new name `{n}` is not a Rust identifier"),
                ));
                held.insert(n.to_owned());
                continue;
            }
            Some((_, token)) => token,
            None => None,
        };
        // A rename keeps the block and its attributes under the new name. The
        // table loop of `sync` then updates the columns, if it can.
        let text = match &new_token {
            Some(token) => rename_header(&out.text, old, token),
            None => remove_block(&out.text, old),
        };
        match text {
            Some(text) => {
                out.text = text;
                match new {
                    Some(new) => out.renamed.push((old.clone(), new.clone())),
                    None => out.removed.push(old.clone()),
                }
            }
            None if has_header(&out.text, &ident_token(old).unwrap_or_else(|| old.clone())) => {
                out.skipped.push((
                    old.clone(),
                    "the block has an unknown shape; edit it by hand".to_owned(),
                ));
                if let Some(new) = new {
                    held.insert(new.clone());
                }
                continue;
            }
            None => {}
        }
        out.text = retarget_macros(&out.text, old, new_token.as_deref());
    }
    held
}

/// The diesel type of `column`, with `Nullable<...>` for a nullable column.
fn diesel_type(column: &Column, backend: Backend) -> Result<String, String> {
    if let ColumnType::Opaque { pg_type } = &column.ty {
        return Err(format!(
            "the column `{}` has the database type `{pg_type}`, which has no diesel type",
            column.name
        ));
    }
    let ty = column.ty.diesel_type(backend);
    Ok(if column.nullable {
        format!("Nullable<{ty}>")
    } else {
        ty.to_owned()
    })
}

/// [`ident_token`], or an error that names the column.
fn column_token(name: &str) -> Result<String, String> {
    ident_token(name).ok_or_else(|| format!("the column name `{name}` is not a Rust identifier"))
}

/// `name` as a Rust identifier token: as is, or as a raw identifier
/// (`r#type`) for a keyword. `None` when neither form is valid.
fn ident_token(name: &str) -> Option<String> {
    if syn::parse_str::<syn::Ident>(name).is_ok() {
        return Some(name.to_owned());
    }
    let raw = format!("r#{name}");
    syn::parse_str::<syn::Ident>(&raw).is_ok().then_some(raw)
}

/// The name without a raw `r#` prefix.
fn unraw(name: &str) -> &str {
    name.strip_prefix("r#").unwrap_or(name)
}

/// The shape of a `diesel::table!` block: key, column types and attributes.
struct Shape {
    /// The Postgres schema of a `schema.table (key) {` header.
    schema: Option<String>,
    pk: Vec<String>,
    columns: BTreeMap<String, String>,
    has_attrs: bool,
}

impl Shape {
    /// True when the block declares the same key and columns as `table`.
    fn matches(&self, table: &Table) -> bool {
        let pk: Vec<&str> = table.primary_key.iter().map(String::as_str).collect();
        let columns: Option<BTreeMap<String, String>> = table
            .columns
            .iter()
            .map(|c| {
                diesel_type(c, table.backend)
                    .ok()
                    .map(|ty| (c.name.clone(), normalize_type(&ty)))
            })
            .collect();
        // A model schema must be the schema of the block. A model with no
        // schema keeps the schema the block has.
        let same_schema = table
            .schema
            .as_ref()
            .is_none_or(|schema| self.schema.as_ref() == Some(schema));
        same_schema
            && self.pk.iter().map(String::as_str).eq(pk)
            && columns.is_some_and(|c| c == self.columns)
    }
}

/// Read the shape of one `diesel::table!` block. `None` when the block has no
/// `name (key) {` header.
fn block_shape(block: &str) -> Option<Shape> {
    // Read code only: a comment with `->` is not a column.
    let code = strip_comments(block);
    let mut has_attrs = false;
    let mut lines = code.lines().skip(1).map(str::trim);
    let header = lines.find(|line| {
        has_attrs |= line.starts_with("#[");
        line.contains(" (") && line.ends_with('{')
    })?;
    let (name, keys) = header.split_once('(')?;
    let schema = name
        .trim()
        .split_once('.')
        .map(|(schema, _)| unraw(schema.trim()).to_owned());
    let (keys, _) = keys.split_once(')')?;
    let pk = keys
        .split(',')
        .map(|k| unraw(k.trim()).to_owned())
        .filter(|k| !k.is_empty())
        .collect();
    let mut columns = BTreeMap::new();
    for line in lines.take_while(|line| *line != "}") {
        if line.starts_with("#[") {
            has_attrs = true;
        } else if let Some((name, ty)) = line.split_once("->") {
            columns.insert(
                unraw(name.trim()).to_owned(),
                normalize_type(ty.trim().trim_end_matches(',')),
            );
        }
    }
    Some(Shape {
        schema,
        pk,
        columns,
        has_attrs,
    })
}

/// A diesel type with paths, spaces and aliases removed:
/// `diesel::sql_types::Nullable<BigInt>` becomes `Nullable<Int8>`.
fn normalize_type(ty: &str) -> String {
    let mut out = String::new();
    let mut atom = String::new();
    let flush = |atom: &mut String, out: &mut String| {
        let last = atom.rsplit("::").next().unwrap_or_default();
        out.push_str(match last {
            "BigInt" => "Int8",
            "Integer" => "Int4",
            "SmallInt" => "Int2",
            "Float" => "Float4",
            "Double" => "Float8",
            "VarChar" | "Varchar" => "Text",
            "Bytea" | "Blob" => "Binary",
            "Decimal" => "Numeric",
            other => other,
        });
        atom.clear();
    };
    for c in ty.chars().filter(|c| !c.is_whitespace()) {
        if c.is_ascii_alphanumeric() || c == '_' || c == ':' {
            atom.push(c);
        } else {
            flush(&mut atom, &mut out);
            out.push(c);
        }
    }
    flush(&mut atom, &mut out);
    out
}

/// Remove the block of `table`, its outer attributes and doc comments, and one
/// blank line next to it. `None` when the text has no block for `table`.
fn remove_block(text: &str, table: &str) -> Option<String> {
    let token = ident_token(table).unwrap_or_else(|| table.to_owned());
    let (mut start, end) = schema_block_range(text, &token)?;
    // Take the outer attributes (`#[cfg(...)]`) and doc comments of the call
    // too, or they would apply to the next item.
    start = outer_attrs_start(text, start);
    let prefix = &text[..start];
    let rest = &text[end..];
    let mut suffix = rest.strip_prefix('\n').unwrap_or(rest);
    if (prefix.is_empty() || prefix.ends_with("\n\n")) && suffix.starts_with('\n') {
        suffix = &suffix[1..];
    }
    if suffix.is_empty() {
        let prefix = prefix.trim_end();
        return Some(if prefix.is_empty() {
            String::new()
        } else {
            format!("{prefix}\n")
        });
    }
    Some(format!("{prefix}{suffix}"))
}

/// The start of the outer attributes (`#[...]`, also over several lines),
/// `///` doc comments and adjacent comments directly above the item at
/// `start`, when the item starts its line. Else `start`. A comment that a
/// blank line separates (a file header) is not taken.
fn outer_attrs_start(text: &str, start: usize) -> usize {
    let line_start = |at: usize| text[..at].rfind('\n').map_or(0, |i| i + 1);
    if !text[line_start(start)..start].trim().is_empty() {
        return start;
    }
    let mut start = line_start(start);
    loop {
        // The line ends between the text before and the item: one means
        // the two are on adjacent lines.
        let adjacent = |end: usize| text[end..start].matches('\n').count();
        let before = text[..start].trim_end();
        let bytes = before.as_bytes();
        if before.ends_with(']') {
            // Walk back to the `[` that opens this attribute.
            let mut depth = 0usize;
            let mut open = None;
            for i in (0..bytes.len()).rev() {
                // A bracket in a string or a comment is not structure.
                if matches!(bytes[i], b'[' | b']') && is_in_comment_or_string(text, i) {
                    continue;
                }
                match bytes[i] {
                    b']' => depth += 1,
                    b'[' => {
                        depth -= 1;
                        if depth == 0 {
                            open = Some(i);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            // An outer attribute only: `#[`, not `#![`, at the start of a line.
            let Some(hash) = open
                .filter(|&o| o > 0 && bytes[o - 1] == b'#')
                .map(|o| o - 1)
            else {
                break;
            };
            if !text[line_start(hash)..hash].trim().is_empty() {
                break;
            }
            start = line_start(hash);
        } else if before.ends_with("*/") {
            // An adjacent block comment (not an inner `/*!`): no blank line
            // between it and the item.
            let Some(open) = before.rfind("/*") else {
                break;
            };
            if adjacent(before.len()) > 1
                || before[open..].starts_with("/*!")
                || !text[line_start(open)..open].trim().is_empty()
            {
                break;
            }
            start = line_start(open);
        } else {
            // A `///` doc comment, or an adjacent `//` comment (not `//!`).
            let line = line_start(before.len());
            let comment = before[line..].trim_start();
            let attached = comment.starts_with("///")
                || (comment.starts_with("//")
                    && !comment.starts_with("//!")
                    && adjacent(before.len()) <= 1);
            if !attached {
                break;
            }
            start = line;
        }
    }
    start
}

/// Give the block of `old` the table name `new` (an identifier token).
/// `None` when the text has no block for `old`.
fn rename_header(text: &str, old: &str, new: &str) -> Option<String> {
    let token = ident_token(old).unwrap_or_else(|| old.to_owned());
    let (start, end) = schema_block_range(text, &token)?;
    let block = &text[start..end];
    // The header line, found with the test `schema_block_range` uses. A doc
    // comment that names the table does not match.
    let needle = format!("{token} (");
    let mut offset = 0;
    let mut at = None;
    for line in block.split_inclusive('\n') {
        let trimmed = line.trim_start();
        // A schema-qualified header keeps its `schema.` prefix.
        // Space around the `.` is allowed.
        let prefix = trimmed
            .split_once('.')
            .filter(|(schema, rest)| {
                let schema = schema.trim_end();
                !schema.is_empty()
                    && !schema.contains(char::is_whitespace)
                    && rest.trim_start().starts_with(&needle)
            })
            .map_or(0, |(_, rest)| trimmed.len() - rest.trim_start().len());
        if trimmed[prefix..].starts_with(&needle) {
            at = Some(offset + line.len() - trimmed.len() + prefix);
            break;
        }
        offset += line.len();
    }
    let at = at?;
    Some(format!(
        "{}{}{new}{}{}",
        &text[..start],
        &block[..at],
        &block[at + token.len()..],
        &text[end..]
    ))
}

/// True when `text` has a `table!` block for `token`, or a line that starts
/// with `token` and then `(` or `{`: a header in any spacing.
fn has_header(text: &str, token: &str) -> bool {
    schema_block_range(text, token).is_some()
        || text.lines().any(|line| {
            line.trim_start()
                .strip_prefix(token)
                .is_some_and(|rest| rest.trim_start().starts_with(['(', '{']))
        })
}

/// Update the `joinable!` and `allow_tables_to_appear_in_same_query!` macros
/// for a renamed (`Some(new)`) or dropped (`None`) table `old`. The function
/// removes each `joinable!` of a dropped table. It removes an allow list that
/// has fewer than two tables. A rewritten call loses its comments.
fn retarget_macros(text: &str, old: &str, new: Option<&str>) -> String {
    let mut text = edit_joinables(text, |left, right, column| {
        if unraw(left) != old && unraw(right) != old {
            return JoinEdit::Keep;
        }
        let Some(new) = new else {
            return JoinEdit::Remove;
        };
        let pick = |name: &str| if unraw(name) == old { new } else { name }.to_owned();
        JoinEdit::Replace(pick(left), pick(right), column.to_owned())
    });
    for (start, open, close, end) in macro_calls(&text, ALLOW).into_iter().rev() {
        let inner = strip_comments(&text[open + 1..close]);
        let names: Vec<&str> = inner
            .split(',')
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .collect();
        if !names.iter().any(|n| unraw(n) == old) {
            continue;
        }
        let mut kept: Vec<&str> = Vec::new();
        for name in names
            .into_iter()
            .filter_map(|n| if unraw(n) == old { new } else { Some(n) })
        {
            // A rename to a listed name must not list it twice.
            if !kept.iter().any(|k| unraw(k) == unraw(name)) {
                kept.push(name);
            }
        }
        if kept.len() < 2 {
            text.replace_range(start..end, "");
        } else {
            text.replace_range(open + 1..close, &kept.join(", "));
        }
    }
    text
}

/// What [`edit_joinables`] does with one `joinable!` call.
enum JoinEdit {
    Keep,
    Remove,
    /// The new child table, parent table and column.
    Replace(String, String, String),
}

/// Apply `edit` to each `joinable!(child -> parent (column))` call in `text`.
/// A rewritten call loses its comments.
fn edit_joinables(text: &str, edit: impl Fn(&str, &str, &str) -> JoinEdit) -> String {
    let mut text = text.to_owned();
    for (start, open, close, end) in macro_calls(&text, "joinable!").into_iter().rev() {
        let inner = strip_comments(&text[open + 1..close]);
        let Some((left, right)) = inner.split_once("->") else {
            continue;
        };
        let Some((right, column)) = right.split_once('(') else {
            continue;
        };
        let column = column.trim().trim_end_matches(')').trim();
        match edit(left.trim(), right.trim(), column) {
            JoinEdit::Keep => {}
            JoinEdit::Remove => text.replace_range(start..end, ""),
            JoinEdit::Replace(left, right, column) => {
                let (o, c) = (&text[open..=open], &text[close..=close]);
                let call = format!("{}{o}{left} -> {right} ({column}){c}", &text[start..open]);
                text.replace_range(start..=close, &call);
            }
        }
    }
    text
}

/// The diesel macro that lists the tables one query can join.
const ALLOW: &str = "allow_tables_to_appear_in_same_query!";

/// Each call of the macro `name` (for example `joinable!`) in `text`, not in a
/// comment or a string: `(start, open, close, end)`. `start` includes the path,
/// `open` and `close` are the outer delimiters, and `end` includes a `;` and
/// a line end.
fn macro_calls(text: &str, name: &str) -> Vec<(usize, usize, usize, usize)> {
    let mut calls = Vec::new();
    let mut from = 0;
    while let Some(rel) = text[from..].find(name) {
        let at = from + rel;
        from = at + name.len();
        // The end of a longer name (`audit_joinable!`) is not this macro.
        let in_word = ends_in_word(&text[..at]);
        if in_word || is_in_comment_or_string(text, at) {
            continue;
        }
        // The first code byte after the name (comments skipped) must open
        // the call.
        let mut open = None;
        scan_code(text, from, |i, c| {
            if c.is_ascii_whitespace() {
                return false;
            }
            open = matches!(c, b'(' | b'[' | b'{').then_some(i);
            true
        });
        let Some(open) = open else {
            continue;
        };
        let Some(close) = matching_delim(text, open) else {
            break;
        };
        // The call with its outer attributes, so a removal takes them too.
        let start = outer_attrs_start(text, macro_path_start(text, at));
        let mut end = close + 1;
        // The `;` of the call, also after spaces, then the line end.
        let gap = text[end..].len() - text[end..].trim_start_matches([' ', '\t']).len();
        if text[end + gap..].starts_with(';') {
            end += gap + 1;
        }
        if text[end..].starts_with('\n') {
            end += 1;
        }
        calls.push((start, open, close, end));
        from = end;
    }
    calls
}

/// The position of the delimiter that closes the `(`, `[` or `{` at `open`.
/// Skips comments and string literals. Rust delimiters are balanced, so one
/// depth counts all three kinds.
fn matching_delim(text: &str, open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut close = None;
    scan_code(text, open, |i, c| {
        match c {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(i);
                    return true;
                }
            }
            _ => {}
        }
        false
    });
    close
}

/// The code of `text`, without comments and string literals.
fn strip_comments(text: &str) -> String {
    let mut code = Vec::new();
    scan_code(text, 0, |_, c| {
        code.push(c);
        false
    });
    String::from_utf8_lossy(&code).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::schema::parse::{SchemaDiagnostic, parse_model_source};

    fn posts(backend: Backend) -> Table {
        let mut t = Table::new("posts", backend);
        let mut id = Column::new("id", ColumnType::Int64);
        id.primary_key = true;
        t.columns.push(id);
        t.columns.push(Column::new("title", ColumnType::Text));
        let mut body = Column::new("body", ColumnType::Text);
        body.nullable = true;
        t.columns.push(body);
        t.columns
            .push(Column::new("created_at", ColumnType::Timestamp));
        t.primary_key = vec!["id".to_owned()];
        t
    }

    fn parsed(tables: Vec<Table>) -> ParsedSchema {
        ParsedSchema::from_tables(tables)
    }

    fn plan(changes: Vec<SchemaChange>) -> MigrationPlan {
        MigrationPlan {
            backend: Backend::Postgres,
            changes,
        }
    }

    const POSTS_BLOCK: &str = "diesel::table! {
    posts (id) {
        id -> Int8,
        title -> Text,
        body -> Nullable<Text>,
        created_at -> Timestamp,
    }
}
";

    // -- render_block --------------------------------------------------------

    #[test]
    fn render_block_postgres() {
        assert_eq!(
            render_block_in(&posts(Backend::Postgres), None).unwrap(),
            POSTS_BLOCK
        );
    }

    #[test]
    fn render_block_sqlite_uses_sqlite_diesel_types() {
        let mut t = Table::new("files", Backend::Sqlite);
        let mut id = Column::new("id", ColumnType::Int64);
        id.primary_key = true;
        t.columns.push(id);
        t.columns
            .push(Column::new("seen_at", ColumnType::TimestampTz));
        t.columns.push(Column::new("data", ColumnType::Bytes));
        t.columns.push(Column::new("meta", ColumnType::Json));
        t.columns.push(Column::new("token", ColumnType::Uuid));
        t.primary_key = vec!["id".to_owned()];
        let block = render_block_in(&t, None).unwrap();
        assert!(block.contains("seen_at -> TimestamptzSqlite,"), "{block}");
        assert!(block.contains("data -> Binary,"), "{block}");
        assert!(block.contains("meta -> Json,"), "{block}");
        assert!(block.contains("token -> Text,"), "{block}");
    }

    #[test]
    fn render_block_writes_a_keyword_column_as_a_raw_ident() {
        let mut t = posts(Backend::Postgres);
        t.columns.push(Column::new("type", ColumnType::Text));
        let block = render_block_in(&t, None).unwrap();
        assert!(block.contains("        r#type -> Text,\n"), "{block}");
    }

    #[test]
    fn render_block_refuses_what_diesel_cannot_declare() {
        let mut opaque = posts(Backend::Postgres);
        opaque.columns.push(Column::new(
            "addr",
            ColumnType::Opaque {
                pg_type: "inet".to_owned(),
            },
        ));
        assert!(render_block_in(&opaque, None).unwrap_err().contains("addr"));

        let mut no_pk = posts(Backend::Postgres);
        no_pk.primary_key.clear();
        assert!(
            render_block_in(&no_pk, None)
                .unwrap_err()
                .contains("primary key")
        );

        let mut bad_name = posts(Backend::Postgres);
        bad_name.columns.push(Column::new("self", ColumnType::Text));
        assert!(
            render_block_in(&bad_name, None)
                .unwrap_err()
                .contains("self")
        );

        let qualified = Table::new("auth.users", Backend::Postgres);
        assert!(render_block_in(&qualified, None).is_err());
    }

    // -- sync ----------------------------------------------------------------

    #[test]
    fn sync_creates_the_first_block_in_an_empty_file() {
        let out = sync_for_plan("", &parsed(vec![posts(Backend::Postgres)]), &plan(vec![]));
        assert_eq!(out.text, POSTS_BLOCK);
        assert_eq!(out.written, vec!["posts".to_owned()]);
    }

    #[test]
    fn sync_appends_a_missing_block_and_keeps_the_rest() {
        let existing =
            "// header\n\ndiesel::table! {\n    users (id) {\n        id -> Int8,\n    }\n}\n";
        let out = sync_for_plan(
            existing,
            &parsed(vec![posts(Backend::Postgres)]),
            &plan(vec![]),
        );
        assert!(out.text.starts_with(existing.trim_end()), "{}", out.text);
        assert!(out.text.ends_with(POSTS_BLOCK), "{}", out.text);
    }

    #[test]
    fn sync_keeps_an_equivalent_block_byte_for_byte() {
        // Aliases, paths, other column order and a doc comment: same shape.
        let existing = "diesel::table! {
    /// Blog posts.
    posts (id) {
        title -> diesel::sql_types::Text,
        id -> BigInt,
        created_at -> Timestamp,
        body -> Nullable<VarChar>,
    }
}
";
        let out = sync_for_plan(
            existing,
            &parsed(vec![posts(Backend::Postgres)]),
            &plan(vec![]),
        );
        assert_eq!(out.text, existing);
        assert!(out.written.is_empty(), "{out:?}");
    }

    #[test]
    fn sync_replaces_a_stale_block_in_place() {
        let stale = "diesel::table! {\n    posts (id) {\n        id -> Int8,\n        title -> Text,\n    }\n}\n";
        let existing =
            format!("{stale}\ndiesel::allow_tables_to_appear_in_same_query!(posts, users);\n");
        let out = sync_for_plan(
            &existing,
            &parsed(vec![posts(Backend::Postgres)]),
            &plan(vec![]),
        );
        assert_eq!(
            out.text,
            format!(
                "{POSTS_BLOCK}\ndiesel::allow_tables_to_appear_in_same_query!(posts, users);\n"
            )
        );
        assert_eq!(out.written, vec!["posts".to_owned()]);
    }

    #[test]
    fn sync_never_touches_an_unmanaged_table() {
        let stale = "diesel::table! {\n    posts (id) {\n        id -> Int8,\n    }\n}\n";
        let mut t = posts(Backend::Postgres);
        t.managed = false;
        let out = sync_for_plan(stale, &parsed(vec![t]), &plan(vec![]));
        assert_eq!(out.text, stale);
        assert!(out.written.is_empty());
    }

    #[test]
    fn sync_skips_a_table_with_a_skipped_field() {
        let mut desired = parsed(vec![posts(Backend::Postgres)]);
        desired.diagnostics.push(SchemaDiagnostic {
            model: "Post".to_owned(),
            table: "posts".to_owned(),
            field: "status".to_owned(),
            rust_type: "PostStatus".to_owned(),
            message: "unsupported".to_owned(),
        });
        let out = sync_for_plan("", &desired, &plan(vec![]));
        assert_eq!(out.text, "");
        assert_eq!(out.skipped.len(), 1, "{out:?}");
        assert_eq!(out.skipped[0].0, "posts");
    }

    #[test]
    fn sync_skips_a_stale_block_with_attributes() {
        let tuned = "diesel::table! {\n    posts (id) {\n        id -> Int8,\n        #[sql_name = \"Title\"]\n        title -> Text,\n    }\n}\n";
        let out = sync_for_plan(
            tuned,
            &parsed(vec![posts(Backend::Postgres)]),
            &plan(vec![]),
        );
        assert_eq!(out.text, tuned);
        assert!(out.skipped[0].1.contains("attribute"), "{out:?}");
    }

    #[test]
    fn sync_removes_a_dropped_table_and_its_macro_mentions() {
        let existing = "diesel::table! {
    comments (id) {
        id -> Int8,
        post_id -> Int8,
    }
}

diesel::table! {
    users (id) {
        id -> Int8,
    }
}

diesel::joinable!(comments -> users (post_id));
diesel::allow_tables_to_appear_in_same_query!(comments, users, posts,);
";
        let out = sync_for_plan(
            existing,
            &parsed(vec![]),
            &plan(vec![SchemaChange::DropTable(Table::new(
                "comments",
                Backend::Postgres,
            ))]),
        );
        assert_eq!(
            out.text,
            "diesel::table! {
    users (id) {
        id -> Int8,
    }
}

diesel::allow_tables_to_appear_in_same_query!(users, posts);
"
        );
        assert_eq!(out.removed, vec!["comments".to_owned()]);
    }

    #[test]
    fn sync_drops_an_allow_tables_list_left_with_one_table() {
        let existing = "diesel::table! {\n    a (id) {\n        id -> Int8,\n    }\n}\n\ndiesel::allow_tables_to_appear_in_same_query!(\n    a,\n    b,\n);\n";
        let out = sync_for_plan(
            existing,
            &parsed(vec![]),
            &plan(vec![SchemaChange::DropTable(Table::new(
                "a",
                Backend::Postgres,
            ))]),
        );
        assert!(!out.text.contains("allow_tables"), "{}", out.text);
        assert!(!out.text.contains("a (id)"), "{}", out.text);
    }

    #[test]
    fn sync_renames_a_table_block_and_its_macro_mentions() {
        let existing = "diesel::table! {
    articles (id) {
        id -> Int8,
        title -> Text,
    }
}

diesel::joinable!(users -> articles (article_id));
diesel::allow_tables_to_appear_in_same_query!(articles, users);
";
        let out = sync_for_plan(
            existing,
            &parsed(vec![posts(Backend::Postgres)]),
            &plan(vec![SchemaChange::RenameTable {
                from: "articles".to_owned(),
                to: "posts".to_owned(),
            }]),
        );
        assert!(!out.text.contains("articles"), "{}", out.text);
        assert!(out.text.contains(POSTS_BLOCK), "{}", out.text);
        assert!(
            out.text
                .contains("diesel::joinable!(users -> posts (article_id));"),
            "{}",
            out.text
        );
        assert!(
            out.text
                .contains("diesel::allow_tables_to_appear_in_same_query!(posts, users);"),
            "{}",
            out.text
        );
        assert_eq!(
            out.renamed,
            vec![("articles".to_owned(), "posts".to_owned())]
        );
    }

    #[test]
    fn a_macro_mention_matches_whole_identifiers_only() {
        let existing = "diesel::allow_tables_to_appear_in_same_query!(posts, posts_tags);\n";
        let out = sync_for_plan(
            existing,
            &parsed(vec![]),
            &plan(vec![SchemaChange::DropTable(Table::new(
                "posts",
                Backend::Postgres,
            ))]),
        );
        assert!(!out.text.contains("allow_tables"), "{}", out.text);
        let existing = "diesel::joinable!(posts_tags -> tags (tag_id));\n";
        let out = sync_for_plan(
            existing,
            &parsed(vec![]),
            &plan(vec![SchemaChange::DropTable(Table::new(
                "posts",
                Backend::Postgres,
            ))]),
        );
        assert_eq!(out.text, existing);
    }

    #[test]
    fn check_tables_lists_missing_and_changed_managed_blocks() {
        let mut users = Table::new("users", Backend::Postgres);
        let mut id = Column::new("id", ColumnType::Int64);
        id.primary_key = true;
        users.columns.push(id);
        users.primary_key = vec!["id".to_owned()];
        let mut legacy = users.clone();
        legacy.name = "legacy".to_owned();
        legacy.managed = false;
        let existing = format!(
            "{POSTS_BLOCK}\ndiesel::table! {{\n    users (id) {{\n        id -> Int4,\n    }}\n}}\n"
        );
        let desired = parsed(vec![posts(Backend::Postgres), users, legacy]);
        assert_eq!(
            check_tables(&existing, &desired).stale,
            vec!["users".to_owned()]
        );
        assert_eq!(
            check_tables("", &desired).stale,
            vec!["posts".to_owned(), "users".to_owned()]
        );
    }

    // -- parity with the generator --------------------------------------------

    /// A model from `autumn generate model`, parsed back, renders a block with
    /// the same shape as the block the generator wrote.
    #[test]
    fn a_generated_model_renders_the_generated_block() {
        let root = tempfile::tempdir().expect("tempdir");
        std::fs::write(root.path().join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();
        std::fs::create_dir_all(root.path().join("src")).unwrap();
        std::fs::write(root.path().join("src/main.rs"), "fn main() {}\n").unwrap();
        let fields: Vec<String> = [
            "title:String",
            "body:Text",
            "views:i32",
            "score:i64",
            "ratio:f64",
            "weight:f32",
            "draft:bool",
            "payload:Bytea",
            "meta:json",
            "token:Uuid",
            "posted:DateTime",
            "seen:NaiveDateTime",
            "price:decimal",
            "note:Option<String>",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        let gen_plan =
            crate::generate::model::plan_model(root.path(), "Post", &fields, "20260101000000")
                .expect("plan model");
        let file = |suffix: &str| {
            gen_plan
                .actions
                .iter()
                .find_map(|a| match a {
                    crate::generate::emit::Action::Create { path, contents }
                    | crate::generate::emit::Action::Modify { path, contents }
                        if path.ends_with(suffix) =>
                    {
                        Some(contents.clone())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("no {suffix} in plan"))
        };
        let model = file("models/post.rs");
        let schema = file("schema.rs");
        let mut desired = parse_model_source(&model, Backend::Postgres).expect("parse");
        assert!(desired.diagnostics.is_empty(), "{:?}", desired.diagnostics);
        desired.tables[0].managed = true;
        assert_eq!(check_tables(&schema, &desired).stale, Vec::<String>::new());
    }

    /// Each example app's `schema.rs` agrees with its models.
    #[test]
    fn example_apps_schema_rs_matches_their_models() {
        let examples = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples");
        let Ok(entries) = std::fs::read_dir(&examples) else {
            return;
        };
        let mut checked = 0;
        for entry in entries.flatten() {
            let app = entry.path();
            let Some(models) = crate::schema::existing_models_path(&app) else {
                continue;
            };
            let Ok(schema) = std::fs::read_to_string(app.join(SCHEMA_RS_PATH)) else {
                continue;
            };
            let Ok(mut desired) =
                crate::schema::parse::parse_models_path(&models, Backend::Postgres)
            else {
                continue;
            };
            // Only tables that have a block; mark them managed to compare.
            desired
                .tables
                .retain(|t| schema_block_range(&schema, &t.name).is_some());
            for t in &mut desired.tables {
                t.managed = true;
                // The parser adds `created_at` when the model omits it, as the
                // generator does. A hand-made example table can omit it.
                let (start, end) = schema_block_range(&schema, &t.name).unwrap();
                if !schema[start..end].contains("created_at") {
                    t.columns.retain(|c| c.name != "created_at");
                }
            }
            checked += desired.tables.len();
            let stale = check_tables(&schema, &desired).stale;
            assert!(stale.is_empty(), "{}: {stale:?}", app.display());
        }
        assert!(checked > 0, "no example table was checked");
    }

    // -- edge cases: renames, schemas, comments and macro calls --------------

    /// A rename keeps the old block, with its attributes, under the new name
    /// when the new block cannot be rendered.
    #[test]
    fn a_rename_keeps_the_block_when_the_new_block_cannot_render() {
        let existing = "diesel::table! {\n    articles (id) {\n        id -> Int8,\n        #[sql_name = \"Status\"]\n        status -> Text,\n    }\n}\n\ndiesel::allow_tables_to_appear_in_same_query!(articles, users);\n";
        let mut desired = parsed(vec![posts(Backend::Postgres)]);
        desired.diagnostics.push(SchemaDiagnostic {
            model: "Post".to_owned(),
            table: "posts".to_owned(),
            field: "status".to_owned(),
            rust_type: "PostStatus".to_owned(),
            message: "unsupported".to_owned(),
        });
        let out = sync_for_plan(
            existing,
            &desired,
            &plan(vec![SchemaChange::RenameTable {
                from: "articles".to_owned(),
                to: "posts".to_owned(),
            }]),
        );
        assert_eq!(out.text, existing.replace("articles", "posts"));
        assert_eq!(
            out.renamed,
            vec![("articles".to_owned(), "posts".to_owned())]
        );
    }

    #[test]
    fn a_multi_line_joinable_is_removed_or_renamed_on_table_names_only() {
        let existing = "diesel::joinable!(\n    comments -> users (user_id)\n);\ndiesel::joinable!(posts -> category (category));\n";
        let drop = plan(vec![SchemaChange::DropTable(Table::new(
            "comments",
            Backend::Postgres,
        ))]);
        let out = sync_for_plan(existing, &parsed(vec![]), &drop);
        assert_eq!(
            out.text,
            "diesel::joinable!(posts -> category (category));\n"
        );

        let rename = plan(vec![SchemaChange::RenameTable {
            from: "category".to_owned(),
            to: "type".to_owned(),
        }]);
        let out = sync_for_plan(existing, &parsed(vec![]), &rename);
        assert!(
            out.text
                .contains("diesel::joinable!(posts -> r#type (category));"),
            "{}",
            out.text
        );
    }

    #[test]
    fn an_allow_list_with_comments_drops_the_right_name() {
        let existing = "diesel::allow_tables_to_appear_in_same_query!(\n    a, // first (old)\n    // legacy\n    b,\n    c,\n);\n";
        let drop = |name: &str| {
            plan(vec![SchemaChange::DropTable(Table::new(
                name,
                Backend::Postgres,
            ))])
        };
        let out = sync_for_plan(existing, &parsed(vec![]), &drop("b"));
        assert_eq!(
            out.text,
            "diesel::allow_tables_to_appear_in_same_query!(a, c);\n"
        );
        let out = sync_for_plan(existing, &parsed(vec![]), &drop("c"));
        assert_eq!(
            out.text,
            "diesel::allow_tables_to_appear_in_same_query!(a, b);\n"
        );
    }

    /// A block that the scanner cannot read is not appended a second time.
    #[test]
    fn an_unreadable_block_is_skipped_not_duplicated() {
        for existing in [
            "diesel::table! {\n    posts {\n        id -> Int8,\n    }\n}\n",
            "diesel::table! {\n    posts(id) {\n        id -> Int8,\n    }\n}\n",
        ] {
            let out = sync_for_plan(
                existing,
                &parsed(vec![posts(Backend::Postgres)]),
                &plan(vec![]),
            );
            assert_eq!(out.text, existing);
            assert_eq!(out.skipped.len(), 1, "{out:?}");
        }
    }

    #[test]
    fn a_table_macro_in_a_comment_is_not_a_block() {
        let head = "// see the diesel::table! docs\nuse x;\n\n";
        let stale = "diesel::table! {\n    posts (id) {\n        id -> Int8,\n    }\n}\n";
        let out = sync_for_plan(
            &format!("{head}{stale}"),
            &parsed(vec![posts(Backend::Postgres)]),
            &plan(vec![]),
        );
        assert_eq!(out.text, format!("{head}{POSTS_BLOCK}"));
    }

    /// A skipped table is unchecked, not stale.
    #[test]
    fn skipped_tables_are_reported_as_unchecked() {
        let mut desired = parsed(vec![posts(Backend::Postgres)]);
        desired.diagnostics.push(SchemaDiagnostic {
            model: "Post".to_owned(),
            table: "posts".to_owned(),
            field: "status".to_owned(),
            rust_type: "PostStatus".to_owned(),
            message: "unsupported".to_owned(),
        });
        let check = check_tables("", &desired);
        assert!(check.stale.is_empty());
        assert_eq!(check.unchecked.len(), 1);
        assert_eq!(check.unchecked[0].0, "posts");
    }

    fn rename(from: &str, to: &str) -> MigrationPlan {
        plan(vec![SchemaChange::RenameTable {
            from: from.to_owned(),
            to: to.to_owned(),
        }])
    }

    const MARKETING_POSTS: &str = "diesel::table! {
    marketing.posts (id) {
        id -> Int8,
        title -> Text,
        body -> Nullable<Text>,
        created_at -> Timestamp,
    }
}
";

    #[test]
    fn render_block_in_writes_the_schema() {
        assert_eq!(
            render_block_in(&posts(Backend::Postgres), Some("marketing")).unwrap(),
            MARKETING_POSTS
        );
        assert!(
            render_block_in(&posts(Backend::Postgres), Some("bad name"))
                .unwrap_err()
                .contains("schema")
        );
    }

    /// A schema-qualified block is the block of its table: the sync
    /// keeps it and adds no second block.
    #[test]
    fn sync_keeps_a_schema_qualified_block() {
        let out = sync_for_plan(
            MARKETING_POSTS,
            &parsed(vec![posts(Backend::Postgres)]),
            &plan(vec![]),
        );
        assert_eq!(out.text, MARKETING_POSTS);
        assert!(out.written.is_empty(), "{out:?}");
    }

    fn in_marketing(mut t: Table) -> Table {
        t.schema = Some("marketing".to_owned());
        t
    }

    #[test]
    fn a_new_model_with_a_schema_gets_a_qualified_block() {
        let out = sync_for_plan(
            "",
            &parsed(vec![in_marketing(posts(Backend::Postgres))]),
            &plan(vec![]),
        );
        assert_eq!(out.text, MARKETING_POSTS);
        assert_eq!(out.written, vec!["posts".to_owned()]);
    }

    #[test]
    fn a_model_schema_replaces_an_unqualified_block() {
        let out = sync_for_plan(
            POSTS_BLOCK,
            &parsed(vec![in_marketing(posts(Backend::Postgres))]),
            &plan(vec![]),
        );
        assert_eq!(out.text.trim_end(), MARKETING_POSTS.trim_end());
        assert_eq!(out.written, vec!["posts".to_owned()]);
    }

    #[test]
    fn a_drop_of_a_qualified_table_removes_its_block() {
        let out = sync_for_plan(
            MARKETING_POSTS,
            &parsed(vec![]),
            &plan(vec![SchemaChange::DropTable(in_marketing(posts(
                Backend::Postgres,
            )))]),
        );
        assert!(!out.text.contains("posts"), "{}", out.text);
        assert_eq!(out.removed, vec!["posts".to_owned()]);
    }

    #[test]
    fn a_rename_with_a_qualified_old_name_renames_the_block() {
        let existing =
            "diesel::table! {\n    marketing.articles (id) {\n        id -> Int8,\n    }\n}\n";
        let mut t = in_marketing(posts(Backend::Postgres));
        t.columns.truncate(1);
        let out = sync_for_plan(
            existing,
            &parsed(vec![t]),
            &rename("marketing.articles", "posts"),
        );
        assert!(out.text.contains("marketing.posts (id)"), "{}", out.text);
    }

    #[test]
    fn a_rename_handles_a_spaced_qualified_header() {
        let existing =
            "diesel::table! {\n    marketing . articles (id) {\n        id -> Int8,\n    }\n}\n";
        let renamed = rename_header(existing, "articles", "posts").expect("block found");
        assert!(renamed.contains("marketing . posts (id)"), "{renamed}");
    }

    #[test]
    fn sync_replaces_a_stale_qualified_block_in_its_schema() {
        let stale = "diesel::table! {\n    marketing.posts (id) {\n        id -> Int8,\n    }\n}\n";
        let out = sync_for_plan(
            stale,
            &parsed(vec![posts(Backend::Postgres)]),
            &plan(vec![]),
        );
        assert_eq!(out.text, MARKETING_POSTS);
        assert_eq!(out.written, vec!["posts".to_owned()]);
    }

    #[test]
    fn a_rename_keeps_the_schema() {
        let existing =
            "diesel::table! {\n    marketing.articles (id) {\n        id -> Int8,\n    }\n}\n";
        let mut t = posts(Backend::Postgres);
        t.columns.truncate(1);
        let out = sync_for_plan(existing, &parsed(vec![t]), &rename("articles", "posts"));
        assert_eq!(
            out.text,
            "diesel::table! {\n    marketing.posts (id) {\n        id -> Int8,\n    }\n}\n"
        );
    }

    /// The rename changes the header line only, not a doc comment.
    #[test]
    fn a_rename_changes_the_header_not_a_doc_comment() {
        let existing = "diesel::table! {\n    /// Legacy articles (v1).\n    articles (id) {\n        id -> Int8,\n    }\n}\n";
        let mut t = posts(Backend::Postgres);
        t.columns.truncate(1);
        let out = sync_for_plan(existing, &parsed(vec![t]), &rename("articles", "posts"));
        assert_eq!(
            out.text,
            "diesel::table! {\n    /// Legacy articles (v1).\n    posts (id) {\n        id -> Int8,\n    }\n}\n"
        );
    }

    /// A block that the scanner cannot read is not renamed, and no second
    /// block is added.
    #[test]
    fn a_rename_of_an_unreadable_block_is_skipped() {
        let existing = "diesel::table! {\n    articles(id) {\n        id -> Int8,\n    }\n}\n";
        let out = sync_for_plan(
            existing,
            &parsed(vec![posts(Backend::Postgres)]),
            &rename("articles", "posts"),
        );
        assert_eq!(out.text, existing);
        assert!(out.skipped.iter().any(|(t, _)| t == "articles"), "{out:?}");
    }

    /// A new name that is not a Rust identifier is not written.
    #[test]
    fn a_rename_to_a_non_identifier_is_skipped() {
        let existing = "diesel::table! {\n    users (id) {\n        id -> Int8,\n    }\n}\n\ndiesel::allow_tables_to_appear_in_same_query!(users, posts);\n";
        let out = sync_for_plan(existing, &parsed(vec![]), &rename("users", "auth.users"));
        assert_eq!(out.text, existing);
        assert!(out.skipped.iter().any(|(t, _)| t == "users"), "{out:?}");
    }

    /// A rename to a name that the allow list already has does not list it
    /// twice.
    #[test]
    fn an_allow_list_never_lists_a_table_twice() {
        let existing = "diesel::allow_tables_to_appear_in_same_query!(articles, posts, users);\n";
        let out = sync_for_plan(existing, &parsed(vec![]), &rename("articles", "posts"));
        assert_eq!(
            out.text,
            "diesel::allow_tables_to_appear_in_same_query!(posts, users);\n"
        );
    }

    fn comments_block(fk: &str) -> String {
        format!(
            "diesel::table! {{\n    comments (id) {{\n        id -> Int8,\n        {fk} -> Int8,\n    }}\n}}\n"
        )
    }

    fn comments(fk: &str) -> Table {
        let mut t = Table::new("comments", Backend::Postgres);
        let mut id = Column::new("id", ColumnType::Int64);
        id.primary_key = true;
        t.columns.push(id);
        t.columns.push(Column::new(fk, ColumnType::Int64));
        t.primary_key = vec!["id".to_owned()];
        t
    }

    /// A renamed FK column moves its `joinable!` with it.
    #[test]
    fn a_renamed_fk_column_renames_its_joinable() {
        let existing = format!(
            "{}\ndiesel::joinable!(comments -> posts (post_id));\n",
            comments_block("post_id")
        );
        let out = sync_for_plan(
            &existing,
            &parsed(vec![comments("article_id")]),
            &plan(vec![SchemaChange::RenameColumn {
                table: "comments".to_owned(),
                from: "post_id".to_owned(),
                to: "article_id".to_owned(),
            }]),
        );
        assert!(
            out.text
                .contains("diesel::joinable!(comments -> posts (article_id));"),
            "{}",
            out.text
        );
    }

    /// A `joinable!` whose column the managed table no longer has goes.
    #[test]
    fn a_dropped_fk_column_drops_its_joinable() {
        let existing = format!(
            "{}\ndiesel::joinable!(comments -> posts (post_id));\n",
            comments_block("post_id")
        );
        let out = sync_for_plan(
            &existing,
            &parsed(vec![comments("author_id")]),
            &plan(vec![]),
        );
        assert!(!out.text.contains("joinable"), "{}", out.text);
        assert!(out.text.contains("author_id -> Int8"), "{}", out.text);
    }

    /// A `table!` or a macro name in a `/* */` comment is not a call.
    #[test]
    fn a_macro_in_a_block_comment_is_not_a_call() {
        let head =
            "/* generated with diesel::table! and\n   joinable!(comments -> posts (post_id)) */\n";
        let stale = "diesel::table! {\n    posts (id) {\n        id -> Int8,\n    }\n}\n";
        let out = sync_for_plan(
            &format!("{head}{stale}"),
            &parsed(vec![posts(Backend::Postgres)]),
            &plan(vec![SchemaChange::DropTable(Table::new(
                "comments",
                Backend::Postgres,
            ))]),
        );
        assert_eq!(out.text, format!("{head}{POSTS_BLOCK}"));
    }

    /// A column rename does not change the `joinable!` when the block of
    /// its table is skipped (attributes), so the two stay in step.
    #[test]
    fn a_column_rename_on_a_skipped_block_keeps_its_joinable() {
        let existing = "diesel::table! {\n    comments (id) {\n        id -> Int8,\n        #[sql_name = \"PostId\"]\n        post_id -> Int8,\n    }\n}\n\ndiesel::joinable!(comments -> posts (post_id));\n";
        let out = sync_for_plan(
            existing,
            &parsed(vec![comments("article_id")]),
            &plan(vec![SchemaChange::RenameColumn {
                table: "comments".to_owned(),
                from: "post_id".to_owned(),
                to: "article_id".to_owned(),
            }]),
        );
        assert_eq!(out.text, existing);
    }

    /// A macro name in a string literal is not a call.
    #[test]
    fn a_macro_in_a_string_is_not_a_call() {
        let head = "const NOTE: &str = \"diesel::table! and \\\" joinable!(comments -> posts (post_id))\";\nconst RAW: &str = r#\"diesel::table! { x }\"#;\n";
        let stale = "diesel::table! {\n    posts (id) {\n        id -> Int8,\n    }\n}\n";
        let out = sync_for_plan(
            &format!("{head}{stale}"),
            &parsed(vec![posts(Backend::Postgres)]),
            &plan(vec![SchemaChange::DropTable(Table::new(
                "comments",
                Backend::Postgres,
            ))]),
        );
        assert_eq!(out.text, format!("{head}{POSTS_BLOCK}"));
    }

    /// A `)` in a block comment inside a call does not end the call.
    #[test]
    fn a_paren_in_a_block_comment_does_not_end_a_call() {
        let existing = "diesel::joinable!(comments -> posts (post_id) /* ) note */);\ndiesel::allow_tables_to_appear_in_same_query!(comments, /* ( */ posts, users);\n";
        let out = sync_for_plan(
            existing,
            &parsed(vec![]),
            &plan(vec![SchemaChange::DropTable(Table::new(
                "comments",
                Backend::Postgres,
            ))]),
        );
        assert_eq!(
            out.text,
            "diesel::allow_tables_to_appear_in_same_query!(posts, users);\n"
        );
    }

    /// A header split over lines is found: no second block is appended.
    #[test]
    fn a_split_header_is_not_appended_twice() {
        let existing = "diesel::table! {\n    posts\n    (id) {\n        id -> Int8,\n    }\n}\n";
        let out = sync_for_plan(
            existing,
            &parsed(vec![posts(Backend::Postgres)]),
            &plan(vec![]),
        );
        assert_eq!(out.text, existing);
        assert_eq!(out.skipped.len(), 1, "{out:?}");
    }

    /// A `}` in a block comment does not end the block: a drop removes the
    /// whole block.
    #[test]
    fn a_brace_in_a_block_comment_does_not_end_a_block() {
        let existing = "diesel::table! {\n    /* } note */\n    comments (id) {\n        id -> Int8, /* } */\n    }\n}\n\ndiesel::table! {\n    users (id) {\n        id -> Int8,\n    }\n}\n";
        let out = sync_for_plan(
            existing,
            &parsed(vec![]),
            &plan(vec![SchemaChange::DropTable(Table::new(
                "comments",
                Backend::Postgres,
            ))]),
        );
        assert_eq!(
            out.text,
            "diesel::table! {\n    users (id) {\n        id -> Int8,\n    }\n}\n"
        );
    }

    /// A comment with `->` in a block is not a column.
    #[test]
    fn a_comment_with_an_arrow_is_not_a_column() {
        let existing = "diesel::table! {\n    posts (id) {\n        /// state -> meaning\n        id -> Int8,\n        title -> Text, // title -> heading\n        body -> Nullable<Text>,\n        /* a -> b */\n        created_at -> Timestamp,\n    }\n}\n";
        let out = sync_for_plan(
            existing,
            &parsed(vec![posts(Backend::Postgres)]),
            &plan(vec![]),
        );
        assert_eq!(out.text, existing);
    }

    /// A stale `joinable!` alone makes the check report stale macros.
    #[test]
    fn check_tables_reports_a_stale_joinable() {
        let existing = format!(
            "{}\ndiesel::joinable!(comments -> posts (post_id));\n",
            comments_block("author_id")
        );
        let check = check_tables(&existing, &parsed(vec![comments("author_id")]));
        assert!(check.stale.is_empty());
        assert!(check.stale_macros);
    }

    /// A macro whose name only ends with `joinable!` or `table!` is not a
    /// diesel call.
    #[test]
    fn a_longer_macro_name_is_not_a_diesel_call() {
        let existing =
            "audit_joinable!(comments -> posts (post_id));\nmy_table! {\n    comments (id) {}\n}\n";
        let out = sync_for_plan(
            existing,
            &parsed(vec![]),
            &plan(vec![SchemaChange::DropTable(Table::new(
                "comments",
                Backend::Postgres,
            ))]),
        );
        assert_eq!(out.text, existing);
    }

    /// A drop removes the outer attributes and doc comments of the block.
    #[test]
    fn a_drop_removes_the_outer_attributes_of_the_block() {
        let existing = "diesel::table! {\n    users (id) {\n        id -> Int8,\n    }\n}\n\n/// Comments.\n#[cfg(feature = \"comments\")]\ndiesel::table! {\n    comments (id) {\n        id -> Int8,\n    }\n}\n";
        let out = sync_for_plan(
            existing,
            &parsed(vec![]),
            &plan(vec![SchemaChange::DropTable(Table::new(
                "comments",
                Backend::Postgres,
            ))]),
        );
        assert_eq!(
            out.text,
            "diesel::table! {\n    users (id) {\n        id -> Int8,\n    }\n}\n"
        );
    }

    /// `diesel :: table!` with spaces is replaced whole.
    #[test]
    fn a_spaced_macro_path_is_replaced_whole() {
        let existing = "diesel :: table! {\n    posts (id) {\n        id -> Int8,\n    }\n}\n";
        let out = sync_for_plan(
            existing,
            &parsed(vec![posts(Backend::Postgres)]),
            &plan(vec![]),
        );
        assert_eq!(out.text, POSTS_BLOCK);
    }

    /// A raw byte string and a Unicode macro name are not diesel calls.
    #[test]
    fn raw_byte_strings_and_unicode_names_are_not_calls() {
        let existing = "const B: &[u8] = br#\"x\" diesel::table! { comments (id) {} }\"#;\n审计joinable!(comments -> posts (post_id));\n";
        let out = sync_for_plan(
            existing,
            &parsed(vec![]),
            &plan(vec![SchemaChange::DropTable(Table::new(
                "comments",
                Backend::Postgres,
            ))]),
        );
        assert_eq!(out.text, existing);
    }

    /// A drop removes a multi-line outer attribute too.
    #[test]
    fn a_drop_removes_a_multi_line_outer_attribute() {
        let existing = "diesel::table! {\n    users (id) {\n        id -> Int8,\n    }\n}\n\n#[cfg(\n    feature = \"comments\"\n)]\ndiesel :: joinable!(comments -> users (user_id));\n#[cfg(\n    feature = \"comments\"\n)]\ndiesel::table! {\n    comments (id) {\n        id -> Int8,\n    }\n}\n";
        let out = sync_for_plan(
            existing,
            &parsed(vec![]),
            &plan(vec![SchemaChange::DropTable(Table::new(
                "comments",
                Backend::Postgres,
            ))]),
        );
        assert!(!out.text.contains("cfg"), "{}", out.text);
        assert!(!out.text.contains("joinable"), "{}", out.text);
        assert!(
            out.text.starts_with("diesel::table! {\n    users (id)"),
            "{}",
            out.text
        );
    }

    /// Brace and bracket delimiters are macro calls too.
    #[test]
    fn brace_and_bracket_macro_calls_are_edited() {
        let existing = "diesel::joinable!{comments -> posts (post_id)}\ndiesel::joinable![users -> comments (comment_id)];\ndiesel::allow_tables_to_appear_in_same_query![comments, posts, users];\n";
        let out = sync_for_plan(
            existing,
            &parsed(vec![]),
            &plan(vec![SchemaChange::RenameTable {
                from: "comments".to_owned(),
                to: "notes".to_owned(),
            }]),
        );
        assert_eq!(
            out.text,
            "diesel::joinable!{notes -> posts (post_id)}\ndiesel::joinable![users -> notes (comment_id)];\ndiesel::allow_tables_to_appear_in_same_query![notes, posts, users];\n"
        );
    }

    /// Raw C strings, raw-identifier paths and `table![...]` calls are read
    /// as Rust reads them.
    #[test]
    fn raw_c_strings_raw_paths_and_bracket_tables_are_read() {
        let lit = "const C: &core::ffi::CStr = cr#\"x\" diesel::table! { comments (id) {} }\"#;\n";
        let drop = plan(vec![SchemaChange::DropTable(Table::new(
            "comments",
            Backend::Postgres,
        ))]);
        assert_eq!(sync_for_plan(lit, &parsed(vec![]), &drop).text, lit);

        let raw_path = "r#diesel::table! {\n    posts (id) {\n        id -> Int8,\n    }\n}\n";
        let out = sync_for_plan(
            raw_path,
            &parsed(vec![posts(Backend::Postgres)]),
            &plan(vec![]),
        );
        assert_eq!(out.text, POSTS_BLOCK);

        let bracket = "diesel::table![\n    posts (id) {\n        id -> Int8,\n    }\n];\n";
        let out = sync_for_plan(
            bracket,
            &parsed(vec![posts(Backend::Postgres)]),
            &plan(vec![]),
        );
        assert_eq!(out.text, POSTS_BLOCK);
    }

    /// The guard refuses text that does not parse or defines a table twice.
    #[test]
    fn validate_refuses_invalid_rust_and_duplicate_tables() {
        assert!(validate(POSTS_BLOCK).is_ok());
        let twice = format!("{POSTS_BLOCK}\n{POSTS_BLOCK}");
        assert!(validate(&twice).unwrap_err().contains("posts"));
        assert!(validate("diesel::table! {").is_err());
        // Two tables in one schema are two tables.
        let two = "diesel::table! { marketing.campaigns (id) { id -> Int8, } }\n\
                   diesel::table! { marketing.drafts (id) { id -> Int8, } }\n";
        assert!(validate(two).is_ok());
        let again = format!("{two}diesel::table! {{ campaigns (id) {{ id -> Int8, }} }}\n");
        assert!(validate(&again).unwrap_err().contains("campaigns"));
    }

    /// A space before `;` and a bracket in an attribute string do not leave
    /// part of a removed call behind.
    #[test]
    fn a_spaced_semicolon_and_a_bracket_in_an_attribute_string_are_removed() {
        let existing = "diesel::table! {\n    users (id) {\n        id -> Int8,\n    }\n}\n\n#[doc = \"]\"]\ndiesel::joinable!(comments -> users (user_id)) ;\n";
        let out = sync_for_plan(
            existing,
            &parsed(vec![]),
            &plan(vec![SchemaChange::DropTable(Table::new(
                "comments",
                Backend::Postgres,
            ))]),
        );
        assert_eq!(
            out.text,
            "diesel::table! {\n    users (id) {\n        id -> Int8,\n    }\n}\n\n"
        );
    }

    /// A Unicode table name is found, so a stale block is updated.
    #[test]
    fn a_unicode_table_name_is_found() {
        let mut t = posts(Backend::Postgres);
        t.name = "用户".to_owned();
        t.columns.truncate(1);
        let stale = "diesel::table! {\n    用户 (id) {\n        id -> Int4,\n    }\n}\n";
        let out = sync_for_plan(stale, &parsed(vec![t]), &plan(vec![]));
        assert_eq!(
            out.text,
            "diesel::table! {\n    用户 (id) {\n        id -> Int8,\n    }\n}\n"
        );
    }

    /// A block that opens with `use` declarations (diesel `print-schema`
    /// writes them for custom types) is found, and is not a duplicate.
    #[test]
    fn a_block_with_use_declarations_is_found() {
        let stale = "diesel::table! {\n    use diesel::sql_types::*;\n\n    posts (id) {\n        id -> Int8,\n    }\n}\n\ndiesel::table! {\n    use diesel::sql_types::*;\n\n    users (id) {\n        id -> Int8,\n    }\n}\n";
        assert!(validate(stale).is_ok());
        let out = sync_for_plan(
            stale,
            &parsed(vec![posts(Backend::Postgres)]),
            &plan(vec![]),
        );
        assert_eq!(out.written, vec!["posts".to_owned()]);
        assert!(out.text.contains("users (id)"), "{}", out.text);
        assert!(validate(&out.text).is_ok(), "{}", out.text);
    }

    /// A spaced `;` after a `table!(...)` call goes with the call, and a
    /// combining mark continues a longer macro name.
    #[test]
    fn a_spaced_table_semicolon_and_a_combining_mark() {
        let paren = "diesel::table!(\n    posts (id) {\n        id -> Int8,\n    }\n) ;\n";
        let out = sync_for_plan(
            paren,
            &parsed(vec![posts(Backend::Postgres)]),
            &plan(vec![]),
        );
        assert_eq!(out.text, POSTS_BLOCK);

        let custom = "e\u{301}joinable!(comments -> posts (post_id));\n";
        let drop = plan(vec![SchemaChange::DropTable(Table::new(
            "comments",
            Backend::Postgres,
        ))]);
        assert_eq!(sync_for_plan(custom, &parsed(vec![]), &drop).text, custom);
    }

    /// A comment between the macro name and its delimiter does not hide the
    /// call.
    #[test]
    fn a_comment_before_the_delimiter_does_not_hide_a_call() {
        let existing = "diesel::joinable! /* why */ (comments -> posts (post_id));\n";
        let out = sync_for_plan(
            existing,
            &parsed(vec![]),
            &plan(vec![SchemaChange::DropTable(Table::new(
                "comments",
                Backend::Postgres,
            ))]),
        );
        assert_eq!(out.text, "");
    }

    /// A drop walks past adjacent comments to the attributes above, but
    /// keeps a comment that a blank line separates (a file header).
    #[test]
    fn a_drop_walks_past_adjacent_comments_only() {
        let existing = "// @generated by diesel\n\n#[cfg(feature = \"c\")]\n// note\n/** docs */\ndiesel::table! {\n    comments (id) {\n        id -> Int8,\n    }\n}\n";
        let out = sync_for_plan(
            existing,
            &parsed(vec![]),
            &plan(vec![SchemaChange::DropTable(Table::new(
                "comments",
                Backend::Postgres,
            ))]),
        );
        assert_eq!(out.text, "// @generated by diesel\n");
    }

    /// An attribute before the table name does not hide the block.
    #[test]
    fn an_attribute_before_the_table_name_does_not_hide_the_block() {
        let existing = "diesel::table! {\n    #[sql_name = \"posts\"]\n    posts (id) {\n        id -> Int8,\n    }\n}\n";
        assert!(schema_block_range(existing, "posts").is_some());
    }
}
