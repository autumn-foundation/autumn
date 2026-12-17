//! `#[classified]` field attribute and encrypted field checks.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};

use autumn_macros_support::schema::has_attr;

use super::columns::unraw_ident;
use super::confidential::{EncryptedMode, parse_field_encrypted};
use super::serde_adapters::{SerdeAdapterMode, has_hook_serde_adapter};
use super::serde_attrs::field_has_serde_rename;

// ── #1654: `#[classified]` field attribute ───────────────────────────────────

/// Whether a field is marked `#[classified]` (issue #1654): its value carries a
/// data classification on the *type*, so it cannot reach a gated sink without
/// passing a declared declassification boundary.
pub(super) fn field_is_classified(field: &syn::Field) -> bool {
    has_attr(field, "classified")
}

/// Parse `#[classified]` / `#[classified(personal_data)]`.
///
/// The first slice supports exactly one tier, so the only accepted spelling
/// beyond the bare marker is the tier's own name -- written out so a second tier
/// is additive rather than a breaking respelling.
pub(super) fn validate_classified_tier(field: &syn::Field) -> syn::Result<()> {
    for attr in &field.attrs {
        if !attr.path().is_ident("classified") {
            continue;
        }
        // `continue`, not `return`: a bare marker validates itself, but a field
        // can carry more than one `#[classified]` attribute and every one of
        // them has to be checked. Returning here let
        // `#[classified] #[classified(top_secret)]` through, recording the
        // column as `personal_data` while silently ignoring the tier the author
        // actually asked for.
        if matches!(attr.meta, syn::Meta::Path(_)) {
            continue;
        }
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("personal_data") {
                Ok(())
            } else {
                Err(meta.error(
                    "unsupported `#[classified]` tier; the first slice supports \
                     `personal_data` only (issue #1654). Write `#[classified]` or \
                     `#[classified(personal_data)]`.",
                ))
            }
        })?;
    }
    Ok(())
}

/// The generated zero-sized marker naming one classified column, e.g.
/// `Customer::email` -> `CustomerEmailClassified`.
///
/// The name is load bearing twice over: it is what the compiler prints when a
/// leak is attempted (so it has to read as the field it guards), and it is what
/// `declassify!` names to tie a boundary to exactly one column.
pub(super) fn classified_marker_ident(model: &syn::Ident, field: &syn::Ident) -> syn::Ident {
    let mut camel = String::new();
    let mut upper_next = true;
    for ch in unraw_ident(field).chars() {
        if ch == '_' {
            upper_next = true;
        } else if upper_next {
            camel.extend(ch.to_uppercase());
            upper_next = false;
        } else {
            camel.push(ch);
        }
    }
    // `Classified`, not `Field`: `{Model}Field` is already the generated
    // field enum, so `Customer::email` -> `CustomerEmailClassified` would collide
    // with a sibling `#[model] struct CustomerEmail`'s field enum. No column
    // name can be empty, so `{Model}{Column}Classified` cannot collide with
    // another model's marker either.
    format_ident!(
        "{}{}Classified",
        unraw_ident(model),
        camel,
        span = field.span()
    )
}

/// Validate a `#[classified]` field.
///
/// v1 classifies non-null `String` columns, mirroring `#[encrypted]`: those are
/// the realistic personal-data columns (email, phone, address), and restricting
/// the shape keeps one Diesel column representation instead of a generic one.
/// Every rejected combination below is a pair whose two halves disagree about
/// whether the value may be read back out in the clear.
pub(super) fn validate_classified_field(field: &syn::Field) -> syn::Result<()> {
    if !field_is_classified(field) {
        return Ok(());
    }
    validate_classified_tier(field)?;

    for (marker, why) in [
        (
            "encrypted",
            "an encrypted column already routes through its own Diesel wrapper, and \
             the two wrappers cannot both own the column's representation. \
             `#[encrypted]` protects the value at rest; `#[classified]` proves where \
             it may go. Combining them lands in a later slice",
        ),
        (
            "searchable",
            "full-text search indexes the stored column, which would put the personal \
             data in a search vector the classification cannot gate",
        ),
        (
            "normalize",
            "normalizers rewrite the column in place, which needs the plaintext out of \
             the classification with no boundary to record it",
        ),
        (
            "translatable",
            "a per-locale container is a JSON document, not the single value a \
             classification tier applies to",
        ),
        (
            "id",
            "a primary key is echoed back in URLs, ETags and pagination cursors, none \
             of which is a gated sink",
        ),
        (
            "lock_version",
            "the optimistic-lock column is framework-managed and must stay a plain integer",
        ),
        (
            "position",
            "the position column is framework-managed and must stay a plain integer",
        ),
        (
            "state_machine",
            "a state column must hold one state name, which the state-machine codegen \
             reads and writes directly",
        ),
    ] {
        if has_attr(field, marker) {
            return Err(syn::Error::new_spanned(
                field,
                format!("`#[classified]` cannot be combined with `#[{marker}]`: {why}."),
            ));
        }
    }

    // The `String`-only rule is checked *after* the conflicting-marker loop on
    // purpose: several of those markers (`#[translatable]`, `#[lock_version]`,
    // `#[position]`, `#[id]`) imply a non-`String` column, and the reason that
    // names the conflict is the one that tells the author what to do.
    let is_string = matches!(&field.ty, syn::Type::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == "String"));
    if !is_string {
        return Err(syn::Error::new_spanned(
            &field.ty,
            "`#[classified]` is only supported on non-null `String` fields in v1 \
             (issue #1654). Model the column as a `String`, or classify a \
             neighbouring string column that holds the personal data.",
        ));
    }

    // `tenant_id` is read directly by the tenancy codegen (preload scoping,
    // `ModelTenantIdMeta`, the search-text projection), all of which expect the
    // declared type. It is also an isolation key, not personal data.
    if field
        .ident
        .as_ref()
        .is_some_and(|i| unraw_ident(i) == "tenant_id")
    {
        return Err(syn::Error::new_spanned(
            field,
            "`#[classified]` cannot be applied to `tenant_id`: the tenancy codegen reads \
             the column directly as its isolation key, and a tenant identifier is not the \
             personal data this tier describes.",
        ));
    }
    // A custom serde adapter is written against the declared type and would be
    // handed the taint wrapper instead -- and a `serialize_with` is a serializer
    // for the very value the classification is withholding.
    if has_hook_serde_adapter(field, SerdeAdapterMode::Serialize)
        || has_hook_serde_adapter(field, SerdeAdapterMode::Deserialize)
    {
        return Err(syn::Error::new_spanned(
            field,
            "`#[classified]` cannot be combined with `#[serde(with = ...)]`, \
             `#[serde(serialize_with = ...)]` or `#[serde(deserialize_with = ...)]`: the \
             adapter is written against the declared type, and a `serialize_with` is a \
             serializer for the value the classification withholds.",
        ));
    }
    // The classified column is registered in the data-flow manifest under its
    // Rust field name. A `#[serde(rename)]` would desync the manifest row from
    // the wire name a reviewer reads it against.
    if field_has_serde_rename(field) {
        return Err(syn::Error::new_spanned(
            field,
            "`#[classified]` fields cannot use `#[serde(rename = ...)]` in v1: the \
             column is registered in the data-flow manifest under its Rust name, \
             which must match the name the manifest is reviewed against.",
        ));
    }
    Ok(())
}

/// Build a manual `Debug` impl that redacts encrypted fields, so plaintext
/// (held in memory as a `String` for ergonomics) never appears in `Debug`
/// output, panic backtraces, or framework error messages. The development-only
/// escape hatch (`encryption::set_debug_plaintext`) opts back into plaintext.
pub(super) fn redacting_debug_impl(
    struct_name: &syn::Ident,
    field_idents: &[&syn::Ident],
    encrypted_names: &[&str],
    classified_names: &[&str],
    private_names: &[&str],
) -> TokenStream {
    let stmts = field_idents.iter().map(|ident| {
        let nm = ident.to_string();
        if private_names.contains(&nm.as_str()) {
            quote! { s.field(#nm, &::core::format_args!("<private>")); }
        } else if classified_names.contains(&nm.as_str()) {
            // #1654: the read model's column is already a `Classified<..>` with a
            // redacting `Debug`, but `New*`/`Update*`/`Changeset` hold the plain
            // `String` (the write path is not a gated sink), and their `Debug`
            // reaches panic output and error pages just the same.
            quote! { s.field(#nm, &::core::format_args!("<classified>")); }
        } else if encrypted_names.contains(&nm.as_str()) {
            quote! {
                if ::autumn_web::encryption::debug_plaintext_enabled() {
                    s.field(#nm, &self.#ident);
                } else {
                    s.field(#nm, &::core::format_args!("<encrypted>"));
                }
            }
        } else {
            quote! { s.field(#nm, &self.#ident); }
        }
    });
    quote! {
        impl ::core::fmt::Debug for #struct_name {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                let mut s = f.debug_struct(stringify!(#struct_name));
                #(#stmts)*
                s.finish()
            }
        }
    }
}

/// The `serialize_as`/`deserialize_as` wrapper path for an encrypted mode.
pub(super) fn encrypted_wrapper_path(mode: EncryptedMode) -> Option<TokenStream> {
    match mode {
        EncryptedMode::None => None,
        EncryptedMode::Randomized => Some(quote! { ::autumn_web::encryption::RandomizedText }),
        EncryptedMode::Deterministic => {
            Some(quote! { ::autumn_web::encryption::DeterministicText })
        }
    }
}

/// Validate that `#[encrypted]` is only applied to a plain `String` field.
///
/// v1 supports non-null `String` columns (the realistic targets: tokens, SSNs,
/// emails). `Option<String>` and other types are rejected with a clear message.
pub(super) fn validate_encrypted_field(field: &syn::Field) -> syn::Result<()> {
    if !parse_field_encrypted(field)?.is_encrypted() {
        return Ok(());
    }
    let is_string = matches!(&field.ty, syn::Type::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == "String"));
    if !is_string {
        return Err(syn::Error::new_spanned(
            &field.ty,
            "`#[encrypted]` is only supported on non-null `String` fields in v1 \
             (encrypt before storing structured/optional data)",
        ));
    }
    // `#[encrypted]` columns must flow through the `serialize_as` wrapper on
    // insert. Fields excluded from the insert (`#[id]`, `#[default]`,
    // `#[lock_version]`, `#[position]`) would instead get a raw database
    // value, which the decrypting reader then rejects as a malformed
    // envelope. Reject the combo.
    if has_attr(field, "default")
        || has_attr(field, "lock_version")
        || has_attr(field, "id")
        || has_attr(field, "position")
    {
        return Err(syn::Error::new_spanned(
            field,
            "`#[encrypted]` cannot be combined with `#[default]`, `#[lock_version]`, \
             or `#[id]`: those fields bypass the insert path, so the column would \
             store an unencrypted value. Set the encrypted value explicitly on insert.",
        ));
    }
    // Full-text search builds the stored `search_vector` from the database column
    // value, which for an encrypted field is ciphertext. Indexing/querying that
    // would match envelope tokens, not the plaintext, so the repository's `search`
    // would silently miss encrypted content. Reject the combination.
    if has_attr(field, "searchable") {
        return Err(syn::Error::new_spanned(
            field,
            "`#[encrypted]` cannot be combined with `#[searchable]`: full-text search \
             indexes the stored column, which holds ciphertext, so plaintext searches \
             would never match. Remove `#[searchable]` from the encrypted field (keep a \
             separate non-encrypted column if you need to search).",
        ));
    }
    // The encrypted column is registered under its Rust field name, which the
    // log-scrub / version-history / admin compositions match against the
    // serde-serialized key. A `#[serde(rename)]` would desync those, leaking the
    // renamed plaintext (e.g. into version history). Reject it in v1.
    if field_has_serde_rename(field) {
        return Err(syn::Error::new_spanned(
            field,
            "`#[encrypted]` fields cannot use `#[serde(rename = ...)]` in v1: the \
             column is registered under its Rust name, which must match the \
             serialized key used by version history / log scrubbing / admin redaction.",
        ));
    }
    Ok(())
}
