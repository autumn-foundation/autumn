//! Secret digest fields (`PasswordDigest`, `TokenDigest`).
//!
//! These types have no `Serialize` impl. A read-model field of one of them
//! must be `#[private]`, else the build fails with a message that says so.
//! The write structs skip these fields when serialized.
//!
//! The check reads the last segment of the type path. A type alias passes
//! the check, but the serde derive then fails, because the type still has no
//! `Serialize`. An app type with the same name gets the same rules, and its
//! build fails unless it has an `expose_secret(&self) -> &str` method. Do not
//! give an app type one of these names.

use syn::Field;

use super::field_attrs::{field_already_skips_serialization, field_hidden_from_json};
use super::serde_adapters::ty_last_ident;
use super::time_fields::option_inner_type;

/// The secret digest type names `autumn_web::auth` exports.
const SECRET_DIGEST_TYPES: &[&str] = &["PasswordDigest", "TokenDigest"];

/// The secret digest type name of `ty`, also inside one `Option`.
pub(super) fn secret_digest_type_name(ty: &syn::Type) -> Option<String> {
    let inner = option_inner_type(ty).unwrap_or(ty);
    ty_last_ident(inner).filter(|name| SECRET_DIGEST_TYPES.contains(&name.as_str()))
}

/// Whether a write-struct field must get `#[serde(skip_serializing)]`.
///
/// The write structs do not copy the serde attributes of the field, so the
/// skip is always necessary, also when the read field has its own skip.
pub(super) fn write_field_needs_secret_skip(field: &Field) -> bool {
    secret_digest_type_name(&field.ty).is_some()
}

/// Fail a secret digest field that the read model would serialize.
pub(super) fn validate_secret_field(field: &Field) -> syn::Result<()> {
    let Some(type_name) = secret_digest_type_name(&field.ty) else {
        return Ok(());
    };
    if field_hidden_from_json(field) || field_already_skips_serialization(field) {
        return Ok(());
    }
    let ident = field
        .ident
        .as_ref()
        .map_or_else(String::new, ToString::to_string);
    Err(syn::Error::new_spanned(
        &field.ty,
        format!(
            "field `{ident}` holds a secret `{type_name}` and must not be serialized; \
             add `#[private]` to the field. To write the value on purpose, call \
             `expose_secret()`. See docs/guide/authentication.md"
        ),
    ))
}
