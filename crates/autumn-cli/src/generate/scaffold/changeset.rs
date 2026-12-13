//! Render the changeset build and the update columns.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use autumn_web::config::DatabaseBackend;

use crate::generate::dsl::{EncryptedMode, Field, FieldKind};
use crate::generate::scaffold_i18n;

use super::columns::validator_code_for_rule;

/// The expression `create`/`update` build their changeset from (issue #2227).
///
/// Without `--i18n` this is the plain `form.into_changeset()`, so the output is
/// unchanged. With it, the handler passes a resolver with one arm per
/// `(field, code)` pair the model's rules can produce. Each arm looks the
/// message up in the bundle.
///
/// The English default is the EXACT text autumn-web renders today
/// (`validation failed: <code>`), so an `en` app reads the same either way. A
/// translator can still improve the wording in their own locale file.
pub(super) fn render_changeset_build(
    snake_name: &str,
    fields: &[Field],
    validations: &BTreeMap<String, Vec<String>>,
    labels: &scaffold_i18n::ViewLabels,
) -> String {
    use std::fmt::Write as _;
    const PLAIN: &str = "form.into_changeset()";
    if !labels.enabled() {
        return PLAIN.to_owned();
    }
    let mut arms = String::new();
    for f in fields {
        let name = &f.name;
        let mut codes: Vec<&str> = Vec::new();
        // A constrained required numeric carries an implicit `required` rule
        // that `render_model_form` writes, so it is absent from `validations`.
        if is_constrained_required_numeric(f) {
            codes.push("required");
        }
        for rule in validations.get(name).into_iter().flatten() {
            if let Some(code) = validator_code_for_rule(rule)
                && !codes.contains(&code)
            {
                codes.push(code);
            }
        }
        for code in codes {
            let _ = write!(
                arms,
                "\n        (\"{name}\", \"{code}\") => Some({}),",
                labels.lit(
                    &format!("{snake_name}.field.{name}.error.{code}"),
                    &format!("validation failed: {code}")
                )
            );
        }
    }
    // A model with no rule has nothing to resolve. An empty match would also
    // leave both closure parameters unused, which the generated crate warns on.
    if arms.is_empty() {
        return PLAIN.to_owned();
    }
    format!(
        "form.into_changeset_with(|field, code| match (field, code) {{{arms}\n        _ => None,\n    }})"
    )
}

/// Whether `f`'s Rust type implements `Copy`, restricted to the primitive
/// kinds this generator is certain are `Copy` regardless of nullability
/// (`Option<T>` is `Copy` whenever `T` is). Used only to decide whether
/// [`render_update_columns`] needs a `.clone()` to move a field out of a
/// shared `&New{Model}` reference — deliberately conservative: every other
/// `FieldKind` (`String`, `Uuid`, `Decimal`, …) keeps its `.clone()` even
/// where the underlying type happens to also be `Copy`, since verifying that
/// per-kind is not this helper's job.
pub(super) const fn is_copy_field_kind(f: &Field) -> bool {
    matches!(
        f.kind,
        FieldKind::Bool | FieldKind::I32 | FieldKind::I64 | FieldKind::F32 | FieldKind::F64
    )
}

/// A required numeric carrying a `{min,max}` range (issue #1388) that is
/// represented as `Option<T>` on the form struct (issue #1748). Extracted so
/// both the struct/`into_new` emission in [`render_model_form`] and the
/// empty-pair drop set in [`render_nullable_field_match`] agree on which fields
/// are the synthetic Options.
///
/// [`render_model_form`]: super::form::render_model_form
pub(super) const fn is_constrained_required_numeric(f: &Field) -> bool {
    !f.nullable
        && matches!(
            f.kind,
            FieldKind::I32 | FieldKind::I64 | FieldKind::F32 | FieldKind::F64
        )
        && (f.constraints.min.is_some() || f.constraints.max.is_some())
}

/// Render the body of the generated `is_nullable_form_field` helper — the set
/// of fields whose empty `field=` pair the decoder drops so it deserializes as
/// missing (`None`) rather than being handed to `serde_urlencoded` as `""`.
///
/// This includes the genuinely nullable fields AND the synthetic
/// constrained-required-`Option<T>` numerics (issue #1748): those are
/// `Option<T>` on the form struct but have `nullable == false`, so without this
/// a blank `age=` pair (from curl, a non-browser client, or disabled JS) would
/// reach `serde_urlencoded`, which parses `""` into the inner numeric and
/// returns a **400** *before* `#[validate(required)]` can render the intended
/// **422** inline error. Dropping the empty pair makes the field decode as
/// `None`, so `required` fires and produces the 422 (the #1748 intent).
pub(super) fn render_nullable_field_match(fields: &[Field]) -> String {
    let names = fields
        .iter()
        .filter(|field| field.nullable || is_constrained_required_numeric(field))
        .map(|field| format!("\"{}\"", field.name))
        .collect::<Vec<_>>();
    if names.is_empty() {
        "false".to_owned()
    } else {
        format!("matches!(name, {})", names.join(" | "))
    }
}

/// Render the column-update tuple body for the `update` handler. Emits
/// `tablename::field.eq(form.field.clone()), …` per user field, leaving the
/// auto-managed `id` and `created_at` columns alone. With no user fields the
/// body is empty (Diesel accepts `set(())` as a no-op update).
///
/// ⚡ Bolt optimization: Avoids intermediate `Vec` allocations during string formatting
/// by pre-allocating capacity and utilizing `std::fmt::Write` sequentially.
pub(super) fn render_update_columns(plural: &str, fields: &[Field]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(fields.len() * 50);
    // A state-machine column changes only through its transition handler (#1326), so it is left
    // out of the update tuple; otherwise a plain update could set any state and skip the guards.
    for (i, f) in fields
        .iter()
        .filter(|f| f.state_machine.is_none())
        .enumerate()
    {
        if i > 0 {
            out.push_str(", ");
        }
        // This `.set((…))` is a raw diesel write that skips the `serialize_as` wrapper `#[model]`
        // puts on an `#[encrypted]` field (#1340). Bind through the same wrapper, or the column
        // stores plaintext and the next read fails with `MalformedEnvelope`.
        match f.encrypted_mode() {
            Some(mode) => write!(
                out,
                "{plural}::{name}.eq(autumn_web::encryption::{wrapper}::from(new.{name}.clone()))",
                name = f.name,
                wrapper = encryption_wrapper_type(mode),
            ),
            // A date/time field has no diesel impl of its own; `#[model]` binds it through
            // the `autumn_web::db::Sql*` wrappers, and so must this raw write.
            None if f.kind.is_temporal() => write!(
                out,
                "{plural}::{name}.eq(autumn_web::db::AsSqlTime::as_sql_time(&new.{name}))",
                name = f.name
            ),
            None if is_copy_field_kind(f) => {
                // A `Copy` field reads straight out of the reference; `.clone()` would trip
                // `clippy::clone_on_copy`.
                write!(out, "{plural}::{name}.eq(new.{name})", name = f.name)
            }
            None => write!(
                out,
                "{plural}::{name}.eq(new.{name}.clone())",
                name = f.name
            ),
        }
        .unwrap();
    }
    out
}

/// How the generated raw-diesel insert passes the `New{Model}` record to
/// `.values(…)` — `&new` normally, `new` (owned) once any column is
/// `{encrypted}` (issue #1340) or a date/time kind.
///
/// `#[diesel(serialize_as = …)]`, which the `#[model]` macro attaches to every
/// `#[encrypted]` field and every date/time field, *consumes* the field on the
/// way to SQL, so diesel
/// implements `Insertable<table>` for the owned `New{Model}` only — never for
/// `&New{Model}`. Borrowing would fail to compile the generated app with
/// "the trait bound `&NewX: Insertable<table>` is not satisfied". The macro's
/// own factory and bulk-upsert codegen already pass owned records for exactly
/// this reason.
///
/// The borrowed form is kept for every other scaffold so its output stays
/// byte-for-byte identical; `new` is not read after the insert on either
/// path, so the move is always sound.
pub(super) fn insert_record_expr(fields: &[Field]) -> &'static str {
    if fields
        .iter()
        .any(|f| f.is_encrypted() || f.kind.is_temporal())
    {
        "new"
    } else {
        "&new"
    }
}

/// The `autumn_web::encryption` diesel wrapper type that encrypts a column in
/// `mode` on the way to the database (issue #1340).
///
/// Mirrors `autumn-macros`' `encrypted_wrapper_path`, which is what the
/// `#[model]` macro splices into `#[diesel(serialize_as = …)]` — the raw-diesel
/// update path has to name the same type by hand to encrypt identically.
pub(super) const fn encryption_wrapper_type(mode: EncryptedMode) -> &'static str {
    match mode {
        EncryptedMode::Randomized => "RandomizedText",
        EncryptedMode::Deterministic => "DeterministicText",
    }
}

/// Render one `db.execute_sql("...").await;` call per statement in `sql`,
/// escaping the SQL text so it survives as a Rust string literal in the
/// generated test.
///
/// Postgres's extended query protocol -- which `diesel::sql_query` uses --
/// rejects a single prepared statement that contains more than one SQL
/// command, so a migration's `CREATE TABLE` followed by one or more
/// `CREATE INDEX` statements must be executed one at a time. Reuses
/// [`crate::migrate::safety::split_statements`] (quote- and comment-aware for
/// the backend) rather than a naive `;`-terminated-line splitter, so it
/// stays correct if a future `--default` value embeds a semicolon.
pub(super) fn render_execute_sql_calls(backend: DatabaseBackend, sql: &str) -> String {
    let mut out = String::new();
    for statement in crate::migrate::safety::split_statements(backend, sql) {
        let escaped = escape_sql_for_rust_literal(&statement);
        let _ = writeln!(out, "db.execute_sql(\"{escaped};\").await;");
    }
    out
}

/// Escape a raw SQL string so it survives verbatim as a Rust string literal
/// (`"..."`) in generated test code — used both for the `db.execute_sql(...)`
/// setup calls above and for the raw `diesel::sql_query(...)` issued by the
/// enum out-of-set rejection smoke test (see `enum_rejection_insert_sql`).
pub(super) fn escape_sql_for_rust_literal(sql: &str) -> String {
    sql.replace('\\', "\\\\").replace('"', "\\\"")
}
