//! Resource and field name checks.

use super::super::GenerateError;
use super::super::dsl::Field;

/// Reserved resource names whose snake-case form would collide with a special
/// file in the generated layout (e.g. `mod` → `src/models/mod.rs`).
pub(super) const RESERVED_RESOURCE_NAMES: &[&str] = &["main", "lib"];

/// Validate a resource name is a non-empty `PascalCase` or `snake_case` identifier.
pub(in crate::generate) fn validate_resource_name(name: &str) -> Result<(), GenerateError> {
    if name.is_empty() {
        return Err(GenerateError::InvalidName(
            name.to_owned(),
            "name cannot be empty".into(),
        ));
    }
    let first = name.chars().next().expect("non-empty");
    if !first.is_ascii_alphabetic() {
        return Err(GenerateError::InvalidName(
            name.to_owned(),
            "must start with a letter".into(),
        ));
    }
    if let Some(bad) = name
        .chars()
        .find(|c| !c.is_ascii_alphanumeric() && *c != '_')
    {
        return Err(GenerateError::InvalidName(
            name.to_owned(),
            format!("contains invalid character '{bad}'"),
        ));
    }
    let snake_name = super::super::naming::snake(name);
    // Snake-case form is used as a module name (`pub mod <snake_name>;`) and as
    // a `crate::models::<snake_name>::…` import path. Rust keywords like `type`,
    // `match`, and `mod` would emit syntactically invalid code.
    if super::super::dsl::is_rust_keyword(&snake_name) {
        return Err(GenerateError::InvalidName(
            name.to_owned(),
            format!(
                "'{name}' is a Rust keyword (its snake_case form '{snake_name}' cannot be a module name)"
            ),
        ));
    }
    if RESERVED_RESOURCE_NAMES.contains(&snake_name.as_str()) {
        return Err(GenerateError::InvalidName(
            name.to_owned(),
            format!(
                "'{name}' is reserved — its snake_case form ('{snake_name}') collides with a special file"
            ),
        ));
    }
    Ok(())
}

/// For a generator that names the table from the resource name and emits a
/// bare `#[autumn_web::model]` on its `PascalCase` struct, which infers the
/// table back from the struct name (#1753). A segment that starts with a digit, a
/// doubled `_` or a trailing `_` does not survive that trip (`post_2` →
/// `Post2` → `post2s`), so the app would name a schema module that does not
/// exist.
pub(in crate::generate) fn validate_table_inference(name: &str) -> Result<(), GenerateError> {
    let table = super::super::naming::pluralize(&super::super::naming::snake(name));
    let struct_name = super::super::naming::pascal(name);
    let ident = syn::Ident::new(&struct_name, proc_macro2::Span::call_site());
    let inferred = autumn_macros_support::naming::infer_table_name(&ident);
    if table == inferred {
        return Ok(());
    }
    let suggestion = autumn_macros_support::naming::pascal_to_snake(&struct_name);
    Err(GenerateError::InvalidName(
        name.to_owned(),
        format!(
            "'{name}' would name the table '{table}', but `#[model]` on its struct \
             `{struct_name}` reads the table as '{inferred}'; use '{suggestion}' instead"
        ),
    ))
}

/// Field names the model template emits unconditionally (`id` and
/// `created_at`). User-provided fields with these names would produce
/// duplicate struct members and duplicate columns in the migration.
pub(super) const RESERVED_FIELD_NAMES: &[&str] = &["id", "created_at"];

/// Reject user fields whose name collides with a column the template always
/// emits.
pub(super) fn validate_field_names(fields: &[Field]) -> Result<(), GenerateError> {
    for f in fields {
        if RESERVED_FIELD_NAMES.contains(&f.name.as_str()) {
            return Err(GenerateError::InvalidField {
                token: format!("{}:{}", f.name, f.rust_type()),
                reason: format!(
                    "'{}' is reserved — the generator always emits this column",
                    f.name
                ),
            });
        }
    }
    Ok(())
}

/// `std`/prelude type names a generated enum's own impl block (see
/// `render_enum_decl`) and the surrounding generated model/scaffold code rely
/// on being their real, unqualified meaning — `String::new()`, `s.parse()`
/// returning a real `std::string::String`, `Vec<u8>` Bytea handling, etc. A
/// field that pascalizes to one of these (e.g. `string:enum{a,b}` ->
/// `pub enum String`) shadows the prelude import for the *entire file* it's
/// declared in (and, once imported via `use crate::models::…::{…, String}`,
/// for the entire scaffold routes file too), breaking unrelated code far
/// from this DSL token — confirmed by generating `string:enum{a,b}` and
/// observing `cargo check` fail with E0308/E0599 throughout the model and
/// routes files.
pub(super) const PRELUDE_TYPE_NAMES: &[&str] =
    &["String", "Vec", "Option", "Result", "Box", "Into"];

/// Reject an `enum{…}` field whose generated Rust type name (`pascal(field)`)
/// collides with the model struct itself, one of the companion types the
/// `#[model]`/`#[repository]` macros and the scaffold generator emit from the
/// same resource name, another enum field's own generated type name, or a
/// commonly-relied-upon `std`/prelude type (see [`PRELUDE_TYPE_NAMES`]).
///
/// The companion-type list is `New{Pascal}`, `Update{Pascal}`, `{Pascal}Field`,
/// `{Pascal}DraftExt`, `{Pascal}Preload`, `{Pascal}Associations`,
/// `{Pascal}Factory` (all from `#[model]`; the preload/associations/factory
/// scaffolding is always emitted, even for a model with no associations —
/// see `crates/autumn-macros/src/model.rs`), `{Pascal}Repository`/
/// `Pg{Pascal}Repository` (from `#[repository]`, which `generate scaffold`
/// always adds on top of the model), and `DecodedForm` (the scaffold's form
/// struct). A silent collision would produce a duplicate-type-definition
/// compile error far from this DSL token, so it's rejected here with a
/// pointer back to the offending field.
///
/// Two enum fields on the *same* model can also collide with each other:
/// `pascal()` is not injective (`in_review` and `in__review` both pascalize
/// to `InReview`), so distinct, individually-valid field names can still
/// generate the same enum type name. Each enum field's generated name is
/// checked against every earlier one for exactly this reason.
pub(super) fn validate_enum_field_collisions(
    pascal_name: &str,
    fields: &[Field],
) -> Result<(), GenerateError> {
    let mut seen_enum_types: Vec<(String, String)> = Vec::new();
    for f in fields {
        let Some(enum_ty) = f.enum_type_name() else {
            continue;
        };
        if PRELUDE_TYPE_NAMES.contains(&enum_ty.as_str()) {
            return Err(GenerateError::InvalidField {
                token: format!("{}:enum{{...}}", f.name),
                reason: format!(
                    "the generated enum type '{enum_ty}' would shadow the standard library's \
                     `{enum_ty}` for the rest of the file; rename the field"
                ),
            });
        }
        let reserved = [
            pascal_name.to_owned(),
            format!("New{pascal_name}"),
            format!("Update{pascal_name}"),
            format!("{pascal_name}Field"),
            format!("{pascal_name}DraftExt"),
            format!("{pascal_name}Preload"),
            format!("{pascal_name}Associations"),
            format!("{pascal_name}Factory"),
            format!("{pascal_name}Repository"),
            format!("Pg{pascal_name}Repository"),
            format!("Sqlite{pascal_name}Repository"),
            "DecodedForm".to_owned(),
        ];
        if reserved.contains(&enum_ty) {
            return Err(GenerateError::InvalidField {
                token: format!("{}:enum{{...}}", f.name),
                reason: format!(
                    "the generated enum type '{enum_ty}' collides with a type the generator \
                     already emits for '{pascal_name}'; rename the field"
                ),
            });
        }
        if let Some((other_name, _)) = seen_enum_types.iter().find(|(_, ty)| *ty == enum_ty) {
            return Err(GenerateError::InvalidField {
                token: format!("{}:enum{{...}}", f.name),
                reason: format!(
                    "the generated enum type '{enum_ty}' collides with the one generated for \
                     field '{other_name}'; rename one of the fields"
                ),
            });
        }
        seen_enum_types.push((f.name.clone(), enum_ty));
    }
    Ok(())
}
