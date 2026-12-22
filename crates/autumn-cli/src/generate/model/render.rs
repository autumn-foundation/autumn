//! The rendered model file.

use super::super::dsl::{EncryptedMode, Field, FieldKind, IdType};
use super::super::naming::pascal;
use autumn_web::config::DatabaseBackend;

use super::existing::RICH_TEXT_MARKER_DOC;
use super::fields::is_lock_version_column;
use super::options::ModelMetadata;

/// Render a baseline `#[model]` file (no soft-delete, sharding, or field
/// metadata) — the greenfield reference the `db pull` round-trip property
/// asserts byte-equivalence against. See `generate::introspect`.
#[cfg(test)]
#[must_use]
pub(in crate::generate) fn render_model_file_for_test(
    name: &str,
    table: &str,
    fields: &[Field],
) -> String {
    render_model_file(
        name,
        table,
        fields,
        &ModelMetadata::default(),
        false,
        None,
        IdType::BigSerial,
        DatabaseBackend::Postgres,
    )
}

/// Render the Rust enum type for an `enum{…}` field, plus the trait
/// machinery needed to store it as a `TEXT` column (issue #1030):
/// `Display`/`FromStr` for the form/edit-view round-trip, and manual
/// `diesel::serialize::ToSql`/`deserialize::FromSql` impls (the
/// `AsExpression`/`FromSqlRow` derives alone only describe the SQL type, not
/// how to encode/decode it).
///
/// Always derives `Default` (every model field's Rust type must — see the
/// comment inside). `default_variant`, if given, must be one of
/// `field.variants` and marks that variant `#[default]`, matching the
/// `--default field=variant` SQL default written to the migration;
/// otherwise the first declared variant is `#[default]`.
#[must_use]
#[allow(
    clippy::too_many_lines,
    reason = "This is a single template emitting one enum type plus its trait \
              impls — splitting it produces less readable output, not more."
)]
pub(super) fn render_enum_decl(
    field: &Field,
    default_variant: Option<&str>,
    backend: DatabaseBackend,
) -> String {
    use std::fmt::Write as _;
    let ty = field
        .enum_type_name()
        .expect("render_enum_decl called on a non-enum field");
    let variants: Vec<String> = field.variants.iter().map(|v| pascal(v)).collect();

    let mut out = String::new();

    // Always derive `Default`: `#[model]`'s `UpdateX` wraps every field in `Patch<T>` and
    // derives `Default`, which adds a `T: Default` bound. Without `--default`, the first
    // variant is the default.
    let default_raw = default_variant.unwrap_or_else(|| {
        field
            .variants
            .first()
            .expect("an enum field always has at least one variant")
    });
    let derives = [
        "Debug",
        "Clone",
        "Copy",
        "PartialEq",
        "Eq",
        "Default",
        "serde::Serialize",
        "serde::Deserialize",
        "diesel::expression::AsExpression",
        "diesel::deserialize::FromSqlRow",
    ];
    let _ = writeln!(out, "#[derive({})]", derives.join(", "));
    out.push_str("#[diesel(sql_type = diesel::sql_types::Text)]\n");
    let _ = writeln!(out, "pub enum {ty} {{");
    for (raw, variant) in field.variants.iter().zip(&variants) {
        if raw == default_raw {
            out.push_str("    #[default]\n");
        }
        let _ = writeln!(out, "    #[serde(rename = \"{raw}\")]");
        let _ = writeln!(out, "    {variant},");
    }
    out.push_str("}\n\n");

    let _ = writeln!(out, "impl {ty} {{");
    let _ = writeln!(
        out,
        "    pub const VARIANTS: [Self; {}] = [{}];",
        variants.len(),
        variants
            .iter()
            .map(|v| format!("Self::{v}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    out.push('\n');
    out.push_str("    #[must_use]\n");
    out.push_str("    pub const fn as_str(&self) -> &'static str {\n");
    out.push_str("        match self {\n");
    for (raw, variant) in field.variants.iter().zip(&variants) {
        let _ = writeln!(out, "            Self::{variant} => \"{raw}\",");
    }
    out.push_str("        }\n");
    out.push_str("    }\n");
    out.push_str("}\n\n");

    let _ = writeln!(out, "impl std::fmt::Display for {ty} {{");
    out.push_str("    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {\n");
    out.push_str("        f.write_str(self.as_str())\n");
    out.push_str("    }\n");
    out.push_str("}\n\n");

    let _ = writeln!(out, "impl std::str::FromStr for {ty} {{");
    out.push_str("    type Err = String;\n\n");
    out.push_str("    fn from_str(s: &str) -> Result<Self, Self::Err> {\n");
    out.push_str("        match s {\n");
    for (raw, variant) in field.variants.iter().zip(&variants) {
        let _ = writeln!(out, "            \"{raw}\" => Ok(Self::{variant}),");
    }
    let _ = writeln!(
        out,
        "            _ => Err(\"must be one of {}\".to_owned()),",
        field.variants.join(", ")
    );
    out.push_str("        }\n");
    out.push_str("    }\n");
    out.push_str("}\n\n");

    // The conversions target the app's ACTUAL backend: diesel implements
    // `ToSql`/`FromSql` per backend, and a generated app links only the diesel
    // backend feature its database needs, so emitting the other arm would not
    // compile (issue #1924).
    match backend {
        DatabaseBackend::Postgres => {
            let _ = writeln!(
                out,
                "impl diesel::serialize::ToSql<diesel::sql_types::Text, diesel::pg::Pg> for {ty} {{"
            );
            out.push_str(
                "    fn to_sql<'b>(&'b self, out: &mut diesel::serialize::Output<'b, '_, diesel::pg::Pg>) -> diesel::serialize::Result {\n",
            );
            out.push_str(
                "        <str as diesel::serialize::ToSql<diesel::sql_types::Text, diesel::pg::Pg>>::to_sql(self.as_str(), out)\n",
            );
            out.push_str("    }\n");
            out.push_str("}\n\n");

            let _ = writeln!(
                out,
                "impl diesel::deserialize::FromSql<diesel::sql_types::Text, diesel::pg::Pg> for {ty} {{"
            );
            out.push_str(
                "    fn from_sql(bytes: diesel::pg::PgValue<'_>) -> diesel::deserialize::Result<Self> {\n",
            );
            let _ = writeln!(
                out,
                "        let s = <String as diesel::deserialize::FromSql<diesel::sql_types::Text, diesel::pg::Pg>>::from_sql(bytes)?;"
            );
            out.push_str("        s.parse().map_err(Into::into)\n");
            out.push_str("    }\n");
            out.push_str("}\n");
        }
        DatabaseBackend::Sqlite => {
            // `set_value` (not the `str` delegate the Pg arm uses): diesel's
            // SQLite output buffer takes an owned value, so the borrowed
            // `&'static str` is handed over directly.
            let _ = writeln!(
                out,
                "impl diesel::serialize::ToSql<diesel::sql_types::Text, diesel::sqlite::Sqlite> for {ty} {{"
            );
            out.push_str(
                "    fn to_sql<'b>(&'b self, out: &mut diesel::serialize::Output<'b, '_, diesel::sqlite::Sqlite>) -> diesel::serialize::Result {\n",
            );
            out.push_str("        out.set_value(self.as_str());\n");
            out.push_str("        Ok(diesel::serialize::IsNull::No)\n");
            out.push_str("    }\n");
            out.push_str("}\n\n");

            let _ = writeln!(
                out,
                "impl diesel::deserialize::FromSql<diesel::sql_types::Text, diesel::sqlite::Sqlite> for {ty} {{"
            );
            out.push_str(
                "    fn from_sql(bytes: <diesel::sqlite::Sqlite as diesel::backend::Backend>::RawValue<'_>) -> diesel::deserialize::Result<Self> {\n",
            );
            let _ = writeln!(
                out,
                "        let s = <String as diesel::deserialize::FromSql<diesel::sql_types::Text, diesel::sqlite::Sqlite>>::from_sql(bytes)?;"
            );
            out.push_str("        s.parse().map_err(Into::into)\n");
            out.push_str("    }\n");
            out.push_str("}\n");
        }
    }

    out
}

/// Emit the `#[decimal_shape]` marker for a `decimal{p,s}` field (issue #2597).
///
/// The declared shape rides into `#[model]` on a field attribute the macro
/// parses, so the factory `.fake()` draws values that fit the column by
/// construction (`fake::decimal_with(p, s)`). A no-op for every other kind,
/// which keeps their output byte-identical.
pub(super) fn push_decimal_shape_attr(out: &mut String, kind: FieldKind) {
    use std::fmt::Write as _;

    if let FieldKind::Decimal { precision, scale } = kind {
        let _ = writeln!(
            out,
            "    #[decimal_shape(precision = {precision}, scale = {scale})]"
        );
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "one parameter per axis of the emitted model file; a struct here would \
              only rename the same list"
)]
pub(super) fn render_model_file(
    name: &str,
    table: &str,
    fields: &[Field],
    metadata: &ModelMetadata,
    soft_delete: bool,
    shard_key: Option<&str>,
    id_type: IdType,
    // Selects field Rust types and the enum's diesel conversions (#1924).
    backend: DatabaseBackend,
) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(fields.len() * 128 + 256);
    out.push_str("//! Generated by `autumn generate`.\n");
    out.push_str("//!\n");
    out.push_str("//! Edit this file freely — once a generator has run, the\n");
    out.push_str("//! framework treats this as ordinary user code.\n\n");
    let _ = writeln!(out, "use crate::schema::{table};");
    out.push('\n');
    for f in fields {
        if f.is_enum() {
            let default_variant = metadata
                .defaults
                .get(&f.name)
                .and_then(|literal| literal.strip_prefix('\''))
                .and_then(|s| s.strip_suffix('\''));
            out.push_str(&render_enum_decl(f, default_variant, backend));
            out.push('\n');
        }
    }
    // `#[commentable(...)]` (#1367) adds the repository's comment helpers and registers the
    // model with the comment router. No `author_name` is emitted: the generated `User`'s only
    // candidate is `email`, and a display name defaulting to it would leak addresses.
    if fields.iter().any(|f| f.kind.is_commentable()) {
        out.push_str(
            "// Threaded, polymorphic comments (#1367): one shared `comments` table,\n\
             // keyed on `(commentable_type, commentable_id)`, attaches to any number of\n\
             // models. Point `by` at this app's author model, and add\n\
             // `author_name = <column>` to render display names instead of `user #id`.\n",
        );
    }
    out.push_str("#[autumn_web::model]\n");
    // `#[commentable]` is consumed by `#[model]`, so it must sit BELOW it —
    // attribute macros are applied top-down, and above it the compiler would
    // report `cannot find attribute commentable in this scope`.
    if let Some(counter) = fields.iter().find(|f| f.kind.is_commentable()) {
        let by = metadata
            .commentable_author
            .as_deref()
            .map_or_else(String::new, |author| format!("by = {author}, "));
        let _ = writeln!(out, "#[commentable({by}counter_cache = {})]", counter.name);
    }
    if let Some(language) = metadata.search_language() {
        let _ = writeln!(out, "#[searchable(language = \"{language}\")]");
    }
    if let Some(key) = shard_key {
        let _ = writeln!(out, "#[shard_key = \"{key}\"]");
    }
    let _ = writeln!(out, "pub struct {name} {{");
    out.push_str("    #[id]\n");
    let _ = writeln!(out, "    pub id: {},", id_type.rust_type_for(backend));
    for f in fields {
        if metadata.indexes.contains(&f.name) {
            out.push_str("    #[indexed]\n");
        }
        if let Some((_, weight)) = metadata.searchable().iter().find(|(n, _)| n == &f.name) {
            let _ = writeln!(out, "    #[searchable(weight = \"{weight}\")]");
        }
        if let Some(validations) = metadata.validations.get(&f.name) {
            for validation in validations {
                let _ = writeln!(out, "    #[validate({validation})]");
            }
        }
        // `#[lock_version]` instead of `#[default]` (#1318): both exclude the column from
        // `New{Model}`, but only `#[lock_version]` makes a stale update raise
        // `RepositoryError::Conflict`. Its SQL `DEFAULT 0` is recorded in the metadata.
        if is_lock_version_column(f) {
            out.push_str("    #[lock_version]\n");
        } else if f.kind.is_position() {
            // DB-managed: the generated repository assigns the value (#1358).
            out.push_str("    #[position]\n");
        } else if metadata.defaults.contains_key(&f.name) {
            out.push_str("    #[default]\n");
        }
        // `:states(…)` (#1326) in the grammar `#[model]` accepts: `from -> to`, with an optional
        // `: "guard"`.
        if let Some(sm) = &f.state_machine {
            let mut inner = String::new();
            for (i, t) in sm.transitions.iter().enumerate() {
                if i > 0 {
                    inner.push_str(", ");
                }
                let _ = write!(inner, "{} -> {}", t.from, t.to);
                if let Some(guard) = &t.guard {
                    let _ = write!(inner, ": \"{guard}\"");
                }
            }
            let _ = writeln!(out, "    #[state_machine(transitions({inner}))]");
        }
        // `{encrypted}` (#1340). The admin generator's `detect_encrypted_fields` reads this
        // attribute back from the model source, so the spelling is a contract.
        match f.encrypted_mode() {
            Some(EncryptedMode::Randomized) => out.push_str("    #[encrypted]\n"),
            Some(EncryptedMode::Deterministic) => {
                out.push_str("    #[encrypted(deterministic)]\n");
            }
            None => {}
        }
        if f.is_translatable() {
            out.push_str("    #[translatable]\n");
        }
        push_decimal_shape_attr(&mut out, f.kind);
        // `richtext` renders as a bare `String` (#1255). The marker doc tells a reader the column
        // holds Markdown, and lets `model_string_columns` skip it as a `references` label.
        if f.kind.is_rich_text() {
            let _ = writeln!(out, "    /// {RICH_TEXT_MARKER_DOC}");
        }
        let _ = writeln!(out, "    pub {}: {},", f.name, f.rust_type_for(backend));
    }
    if soft_delete {
        // `deleted_at` precedes `created_at` to match the migration's column order: the
        // repository's insert-`RETURNING` loads into this struct positionally, so a mismatch is a
        // Diesel `CompatibleType` error. `#[default]` keeps it out of `NewX`/`UpdateX`: the column
        // is NULL on insert and set only by the destroy handler.
        out.push_str("    #[default]\n");
        out.push_str("    pub deleted_at: Option<autumn_web::time::civil::DateTime>,\n");
    }
    out.push_str("    #[default]\n");
    out.push_str("    pub created_at: autumn_web::time::civil::DateTime,\n");
    out.push_str("}\n");
    out
}
