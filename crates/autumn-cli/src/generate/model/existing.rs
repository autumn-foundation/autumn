//! Reads of existing model files, and soft-delete fields.

use super::super::dsl::{Field, FieldConstraints, FieldKind, IdType};
use super::super::emit::Plan;
use super::super::naming::pascal;
use super::super::{GenerateError, read_or_empty};
use std::path::Path;

/// Whether resource `base`'s model can be found anywhere in the project,
/// checking both layouts the codebase already treats as valid (see
/// `migration.rs`'s `AddSearch` migration shape, which checks the same two
/// locations): the per-resource `src/models/<base>.rs` (mere existence
/// counts — it's this resource's own file, however it's written), and the
/// single-file `src/models.rs` (only counts if its content actually declares
/// the resource's table, via a word-boundary-aware check so `posts` isn't
/// confused with a longer table name like `posts_tags`).
///
/// Shared with the scaffold generator (`pub(super)`): the same presence test
/// that decides whether [`check_reference_targets`] warns also decides
/// whether a scaffolded `references` column can render as a `<select>` of
/// the target table's ids (which needs the target's `src/schema.rs` entry)
/// or must fall back to the derived numeric id input.
pub(in crate::generate) fn model_file_exists(project_root: &Path, table: &str, base: &str) -> bool {
    let per_resource = project_root
        .join("src")
        .join("models")
        .join(format!("{base}.rs"));
    if per_resource.exists() {
        return true;
    }
    let single_file = project_root.join("src").join("models.rs");
    single_file.exists() && declares_schema_table(&read_or_empty(&single_file), table)
}

/// True if `content` declares `use crate::schema::<table>` for exactly
/// `table` — either as a bare `schema::<table>;` import or as one entry of a
/// grouped import (`schema::{<table>, other};`, possibly wrapped across
/// multiple lines), which is a multi-model `src/models.rs` layout this repo
/// itself uses (see `examples/reddit-clone/src/models.rs`:
/// `use crate::schema::{comments, posts, subreddits, users, votes};`).
/// Word-boundary-aware so `posts` isn't confused with a longer table name
/// like `posts_tags`.
pub(super) fn declares_schema_table(content: &str, table: &str) -> bool {
    for (idx, _) in content.match_indices("schema::") {
        let after = &content[idx + "schema::".len()..];
        if let Some(rest) = after.strip_prefix('{') {
            let Some(end) = rest.find('}') else {
                continue;
            };
            if rest[..end].split(',').any(|name| name.trim() == table) {
                return true;
            }
        } else if after.starts_with(table)
            && after[table.len()..]
                .chars()
                .next()
                .is_none_or(|c| !c.is_alphanumeric() && c != '_')
        {
            return true;
        }
    }
    false
}

/// Locate the source text of resource `base`'s `#[model]` struct body (the
/// text between its opening and matching closing brace), checking both
/// model-file layouts (see [`model_file_exists`]).
///
/// Scoping to the specific struct's body (rather than the whole file) means
/// callers can inspect the resource's own `#[id]` field even when other
/// models are declared in the same `src/models.rs`. Returns `None` when the
/// struct can't be located/parsed (e.g. a hand-written model using an
/// unconventional struct name, or the file fails to parse as valid Rust) —
/// callers should treat that as "can't verify, don't guess" rather than
/// "model missing", since [`model_file_exists`] already established the
/// model is present.
///
/// Parses the file with `syn` rather than scanning text: earlier text-based
/// heuristics here kept missing real UUID primary keys behind cosmetic
/// variation the compiler doesn't care about — grouped attributes, doc
/// comments, and both `//` and `/* */` comments all defeated a
/// string-matching approach one at a time (issue #1026 follow-ups). A real
/// parse isn't fooled by any of that, since it operates on the token tree,
/// not the source text.
pub(super) fn model_struct_has_uuid_pk(project_root: &Path, base: &str) -> bool {
    let pascal_name = pascal(base);
    let per_resource = project_root
        .join("src")
        .join("models")
        .join(format!("{base}.rs"));
    let content = if per_resource.exists() {
        read_or_empty(&per_resource)
    } else {
        let single_file = project_root.join("src").join("models.rs");
        if !single_file.exists() {
            return false;
        }
        read_or_empty(&single_file)
    };

    let Ok(file) = syn::parse_file(&content) else {
        return false;
    };

    let Some(item_struct) = file.items.iter().find_map(|item| match item {
        syn::Item::Struct(s) if s.ident == pascal_name => Some(s),
        _ => None,
    }) else {
        return false;
    };

    let syn::Fields::Named(fields) = &item_struct.fields else {
        return false;
    };
    fields
        .named
        .iter()
        .find(|field| field.attrs.iter().any(|a| a.path().is_ident("id")))
        .is_some_and(|field| type_is_uuid(&field.ty))
}

/// Whether a `syn::Type` is a UUID — the fully-qualified `uuid::Uuid`
/// (what the generator emits for Postgres), `SqliteUuid` (`SQLite`), or the bare `Uuid` (idiomatic
/// with a `use uuid::Uuid;` import at the top of the file, a common
/// hand-edit of a generated model).
pub(super) fn type_is_uuid(ty: &syn::Type) -> bool {
    let syn::Type::Path(type_path) = ty else {
        return false;
    };
    if type_path.qself.is_some() {
        return false;
    }
    // `SqliteUuid` is the `SQLite` spelling of a UUID key (issue #2555), at any
    // path depth.
    if type_path
        .path
        .segments
        .last()
        .is_some_and(|seg| seg.ident == "SqliteUuid")
    {
        return true;
    }
    match type_path.path.segments.len() {
        1 => type_path.path.segments[0].ident == "Uuid",
        2 => {
            type_path.path.segments[0].ident == "uuid" && type_path.path.segments[1].ident == "Uuid"
        }
        _ => false,
    }
}

/// The `String`/`Text` columns of resource `base`'s `#[model]` struct, in
/// declaration order, each paired with whether it is nullable
/// (`Option<String>`).
///
/// The scaffold generator uses this to pick a human-friendly display column
/// for a `references` field (issue #1146): a `belongs_to` `<select>` and the
/// index/show views render this column's value instead of the raw foreign-key
/// id. Returns an empty vec when the model can't be located/parsed or has no
/// string column — the caller then falls back to rendering the id, exactly the
/// pre-#1146 behavior.
///
/// Parses with `syn` (like [`model_struct_has_uuid_pk`]) so grouped
/// attributes, doc comments, and a multi-model `src/models.rs` layout don't
/// defeat it.
/// The doc comment the model generator puts on a `richtext` column (issue
/// #1255), and the marker [`model_string_columns`] matches to exclude it from
/// `references` display-label candidates.
///
/// A `richtext` column's Rust type is a bare `String`, identical to
/// `String`/`Text`, so the rendered source carries no other signal. Editing or
/// removing this line only downgrades label selection to the pre-#1255
/// behaviour (a Markdown body may be chosen as a `<select>` label) — nothing
/// breaks.
pub(in crate::generate) const RICH_TEXT_MARKER_DOC: &str =
    "Markdown source (rich text) — render with `autumn_web::markdown::render_user_content`.";

/// Whether `field`'s attributes carry the [`RICH_TEXT_MARKER_DOC`] marker.
pub(super) fn has_rich_text_marker(field: &syn::Field) -> bool {
    field.attrs.iter().any(|attr| {
        let syn::Meta::NameValue(nv) = &attr.meta else {
            return false;
        };
        if !nv.path.is_ident("doc") {
            return false;
        }
        let syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(s),
            ..
        }) = &nv.value
        else {
            return false;
        };
        s.value().trim() == RICH_TEXT_MARKER_DOC
    })
}

pub(in crate::generate) fn model_string_columns(
    project_root: &Path,
    base: &str,
) -> Vec<(String, bool)> {
    let pascal_name = pascal(base);
    let per_resource = project_root
        .join("src")
        .join("models")
        .join(format!("{base}.rs"));
    let content = if per_resource.exists() {
        read_or_empty(&per_resource)
    } else {
        let single_file = project_root.join("src").join("models.rs");
        if !single_file.exists() {
            return Vec::new();
        }
        read_or_empty(&single_file)
    };

    let Ok(file) = syn::parse_file(&content) else {
        return Vec::new();
    };
    let Some(item_struct) = file.items.iter().find_map(|item| match item {
        syn::Item::Struct(s) if s.ident == pascal_name => Some(s),
        _ => None,
    }) else {
        return Vec::new();
    };
    let syn::Fields::Named(fields) = &item_struct.fields else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for field in &fields.named {
        let Some(ident) = field.ident.as_ref() else {
            continue;
        };
        // A `richtext` column is a `String` but must not be a `references` display label
        // (#1255). `scaffold::target_string_columns` applies the same filter by `FieldKind`.
        if has_rich_text_marker(field) {
            continue;
        }
        if let Some(nullable) = string_like_nullability(&field.ty) {
            out.push((ident.to_string(), nullable));
        }
    }
    out
}

/// `Some(false)` for a `String` field, `Some(true)` for `Option<String>`,
/// `None` for any non-string type.
pub(super) fn string_like_nullability(ty: &syn::Type) -> Option<bool> {
    if let Some(inner) = option_inner_type(ty) {
        return type_is_string(inner).then_some(true);
    }
    type_is_string(ty).then_some(false)
}

/// The `T` of an `Option<T>` type, or `None` when `ty` isn't an `Option<…>`.
pub(super) fn option_inner_type(ty: &syn::Type) -> Option<&syn::Type> {
    let syn::Type::Path(tp) = ty else {
        return None;
    };
    let seg = tp.path.segments.last()?;
    if seg.ident != "Option" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(args) = &seg.arguments else {
        return None;
    };
    args.args.iter().find_map(|arg| match arg {
        syn::GenericArgument::Type(t) => Some(t),
        _ => None,
    })
}

/// Whether `ty` is the bare `String` type (the only spelling the model
/// generator emits for `String`/`Text` columns).
pub(super) fn type_is_string(ty: &syn::Type) -> bool {
    let syn::Type::Path(tp) = ty else {
        return false;
    };
    tp.qself.is_none() && tp.path.segments.last().is_some_and(|s| s.ident == "String")
}

/// Validate every `references` field against its target model (issue #1026):
///
/// - A *self*-reference (the target table is `own_table` — the resource this
///   very command is generating) is checked against `own_id_type` directly
///   instead of a filesystem lookup: the target model's file doesn't exist
///   yet (this command is creating it), so a file-existence check could
///   never see it, and a naive "not found, assume it exists" warning would
///   both misfire (the table obviously exists — it's the one being created)
///   and, worse, skip the UUID check entirely. `own_id_type` is `None` for
///   callers that don't track a PK type for the table being altered (`generate
///   migration Add…To…`, which only ever `ALTER TABLE`s an existing table) —
///   in that case the self-reference is simply left unvalidated.
/// - Otherwise, if the target model can't be found anywhere (AC8), record a
///   warning on `plan` — the generator still scaffolds the FK column,
///   constraint, and index, simply assuming the referenced table already
///   exists (e.g. it's created by an out-of-band migration, or generated in
///   a later command).
/// - If the target model *can* be found and its own `#[id]` field is a UUID,
///   fail loudly: `references` only supports the i64/BIGSERIAL PK convention
///   (see issue #1026's scope), and emitting a `BIGINT` FK column against a
///   `UUID PRIMARY KEY` would produce a migration that fails at
///   `autumn migrate` time with an opaque Postgres type-mismatch error —
///   better to fail fast here with an actionable message.
///
/// Shared by `generate model`, `generate scaffold` (via
/// [`plan_model_with_options`]), and `generate migration Add…To…` (via
/// `migration::plan_migration`) so a `references` field gets the same
/// feedback regardless of which subcommand declares it.
///
/// # Errors
/// Returns [`GenerateError::Config`] when a referenced (or self-referenced)
/// model's `#[id]` field is a UUID.
///
/// [`plan_model_with_options`]: super::plan::plan_model_with_options
pub(in crate::generate) fn check_reference_targets(
    plan: &mut Plan,
    project_root: &Path,
    fields: &[Field],
    own_table: &str,
    own_id_type: Option<IdType>,
) -> Result<(), GenerateError> {
    for f in fields {
        if !f.kind.is_reference() {
            continue;
        }
        let Some(table) = f.reference_table() else {
            continue;
        };
        let base = f.name.strip_suffix("_id").unwrap_or(&f.name);

        if table == own_table {
            match own_id_type {
                Some(IdType::Uuid) => {
                    return Err(GenerateError::Config(format!(
                        "'{}' is a self-referential foreign key, but this model uses a UUID \
                         primary key (`--id uuid`). `references` fields only support \
                         i64/BIGSERIAL-keyed targets (issue #1026).",
                        f.name
                    )));
                }
                // Non-UUID PK: the table is being created with that type.
                Some(_) => continue,
                // Unknown PK type (`generate migration Add…To…`): the table already exists, so
                // check its model file for a UUID PK, but do not warn "model not found".
                None => {
                    if model_struct_has_uuid_pk(project_root, base) {
                        return Err(GenerateError::Config(format!(
                            "'{}' is a self-referential foreign key, but the existing model \
                             declares a UUID primary key. `references` fields only support \
                             i64/BIGSERIAL-keyed targets (issue #1026).",
                            f.name
                        )));
                    }
                    continue;
                }
            }
        }

        if !model_file_exists(project_root, &table, base) {
            plan.warn(format!(
                "'{}' references model '{base}', but src/models/{base}.rs (or a matching \
                 src/models.rs declaration) was not found — assuming table '{table}' \
                 already exists.",
                f.name
            ));
            continue;
        }
        if model_struct_has_uuid_pk(project_root, base) {
            return Err(GenerateError::Config(format!(
                "'{}' references model '{base}', which declares a UUID primary key. \
                 `references` fields only support i64/BIGSERIAL-keyed targets \
                 (issue #1026) — hand-write the migration for a UUID foreign key instead.",
                f.name
            )));
        }
    }
    Ok(())
}

/// Append the virtual `deleted_at` column that `--soft-delete` models add to
/// their migration and `schema.rs` block, matching what [`plan_model_with_options`]
/// applies before rendering those files. Shared with the scaffold generator so
/// the smoke test's throwaway table (built from the same field list) doesn't
/// drift from the real migration's schema for soft-delete models.
///
/// # Errors
/// Returns [`GenerateError::InvalidField`] when `soft_delete` is set and
/// `fields` already declares a `deleted_at` field (that name is reserved for
/// `--soft-delete`).
///
/// [`plan_model_with_options`]: super::plan::plan_model_with_options
pub(in crate::generate) fn augment_fields_for_soft_delete(
    fields: &[Field],
    soft_delete: bool,
) -> Result<std::borrow::Cow<'_, [Field]>, GenerateError> {
    if !soft_delete {
        return Ok(std::borrow::Cow::Borrowed(fields));
    }
    if fields.iter().any(|f| f.name == "deleted_at") {
        return Err(GenerateError::InvalidField {
            token: "deleted_at".to_owned(),
            reason: "'deleted_at' is managed by --soft-delete; remove it from the field list"
                .to_owned(),
        });
    }
    let mut augmented = fields.to_vec();
    augmented.push(Field {
        name: "deleted_at".to_owned(),
        kind: FieldKind::NaiveDateTime,
        nullable: true,
        variants: Vec::new(),
        unique: false,
        constraints: FieldConstraints::default(),
        state_machine: None,
    });
    Ok(std::borrow::Cow::Owned(augmented))
}
