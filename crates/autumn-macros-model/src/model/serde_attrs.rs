//! Serde attribute readers.

use autumn_macros_support::schema::{field_has_skip_serializing_if, has_attr, serde_bare_word};

use super::field_attrs::field_already_skips_serialization;

/// Whether any attribute is a struct-level `#[serde(rename_all = "...")]`.
pub(super) fn attrs_have_serde_rename_all(attrs: &[syn::Attribute]) -> bool {
    let mut found = false;
    for attr in attrs.iter().filter(|a| a.path().is_ident("serde")) {
        let _ = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("rename_all") {
                found = true;
            }
            if let Ok(value) = meta.value() {
                let _: syn::Result<syn::Lit> = value.parse();
            }
            Ok(())
        });
    }
    found
}

/// The attribute, if any, that lets a confidential value leave or enter the
/// model without the client's own bytes. Named as the author wrote it.
///
/// On the way out, a column omitted on any path is absent from the
/// version-history snapshot, which is built from the `Serialize` view, so it
/// produces no "changed" marker at all. This is broader than
/// [`field_already_skips_serialization`], which drives attribute injection and
/// must not treat a conditional skip as an unconditional one.
///
/// On the way in, both wrappers implement `Default`, so serde reads an omitted
/// value as valid input rather than an error: a defaulted `Sealed` is an
/// envelope no key opens, and a defaulted `BlindIndex` is a random token that
/// matches no envelope.
pub(super) fn field_serde_omission(field: &syn::Field) -> Option<&'static str> {
    if has_attr(field, "private") {
        return Some("private");
    }
    if field_already_skips_serialization(field) {
        return Some("serde(skip_serializing)");
    }
    if field_has_skip_serializing_if(field) {
        return Some("serde(skip_serializing_if = ...)");
    }
    match serde_bare_word(&field.attrs, &["skip_deserializing", "default"]) {
        Some("skip_deserializing") => Some("serde(skip_deserializing)"),
        Some(_) => Some("serde(default)"),
        None => None,
    }
}

/// Render a serde key as it is written: `flatten` and `transparent` take no
/// value, the others do.
pub(super) fn serde_key_display(key: &str) -> String {
    if matches!(key, "flatten" | "transparent") {
        key.to_owned()
    } else {
        format!("{key} = ...")
    }
}

/// Whether a container reshapes its serialized form: `#[serde(into = "...")]`,
/// `from`, `try_from` or `transparent`.
///
/// The first three decide the keys and `transparent` removes them, so a registry
/// keyed on the model's own field names cannot see through any of them.
pub(super) fn attrs_have_serde_shape_conversion(attrs: &[syn::Attribute]) -> Option<&'static str> {
    let mut found = None;
    for attr in attrs.iter().filter(|a| a.path().is_ident("serde")) {
        let _ = attr.parse_nested_meta(|meta| {
            for key in ["into", "from", "try_from", "transparent"] {
                if meta.path.is_ident(key) {
                    found = found.or(Some(key));
                }
            }
            if let Ok(value) = meta.value() {
                let _: syn::Result<syn::Lit> = value.parse();
            } else if meta.input.peek(syn::token::Paren) {
                let _ = meta.parse_nested_meta(|_| Ok(()));
            }
            Ok(())
        });
    }
    found
}

/// Whether a container lets serde fill a missing field from `Default`:
/// `#[serde(default)]` or `#[serde(default = "...")]` written on the struct.
///
/// Serde applies it to every field the input omits, so unlike the field-level
/// spelling it reaches the sealed column and its token without either of them
/// carrying an attribute of its own.
pub(super) fn attrs_have_serde_container_default(attrs: &[syn::Attribute]) -> bool {
    let mut found = false;
    for attr in attrs.iter().filter(|a| a.path().is_ident("serde")) {
        let _ = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("default") {
                found = true;
            }
            if let Ok(value) = meta.value() {
                let _: syn::Result<syn::Lit> = value.parse();
            } else if meta.input.peek(syn::token::Paren) {
                let _ = meta.parse_nested_meta(|_| Ok(()));
            }
            Ok(())
        });
    }
    found
}

/// Whether a field carries a `#[serde(rename = "...")]` (which would desync the
/// encrypted-column registry from the serialized key).
pub(super) fn field_has_serde_rename(field: &syn::Field) -> bool {
    let mut renamed = false;
    for attr in field.attrs.iter().filter(|a| a.path().is_ident("serde")) {
        let _ = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("rename") {
                renamed = true;
            }
            // Consume any `= value` so sibling metas keep parsing.
            if let Ok(value) = meta.value() {
                let _: syn::Result<syn::Lit> = value.parse();
            }
            Ok(())
        });
    }
    renamed
}

/// The `#[serde(...)]` key that stops a field appearing under its Rust name:
/// `rename` (what it serializes as), `alias` (what it also accepts on the way
/// in) or `flatten` (no key of its own at all).
///
/// `#[confidential]` keys every protection off the Rust name, so all three
/// matter. `alias` is the subtlest: the field still serializes under its Rust
/// name, but a request may deliver it under the alias, and a raw-JSON capture
/// path (a failure capsule, an error-page body preview) filters on names the
/// registry knows. `flatten` does not even work on a `Sealed` column — serde
/// takes the derive and fails at run time, because the value serializes as a
/// string — and `version_column_values()` turns that failure into an empty
/// snapshot, so the update records no change marker at all.
pub(super) fn field_serde_wire_name_override(field: &syn::Field) -> Option<&'static str> {
    if let Some(word) = serde_bare_word(&field.attrs, &["flatten"]) {
        return Some(word);
    }
    let mut found = None;
    for attr in field.attrs.iter().filter(|a| a.path().is_ident("serde")) {
        let _ = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("rename") {
                found = Some("rename");
            } else if meta.path.is_ident("alias") {
                found = found.or(Some("alias"));
            }
            // Consume any `= value` so sibling metas keep parsing.
            if let Ok(value) = meta.value() {
                let _: syn::Result<syn::Lit> = value.parse();
            } else if meta.input.peek(syn::token::Paren) {
                let _ = meta.parse_nested_meta(|_| Ok(()));
            }
            Ok(())
        });
    }
    found
}
