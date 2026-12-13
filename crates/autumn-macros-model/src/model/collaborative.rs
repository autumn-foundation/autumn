//! `#[translatable]` and `#[collaborative]` field attributes.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};

use autumn_macros_support::schema::{field_is_collaborative, field_is_translatable, has_attr};

use super::columns::{field_has_diesel_column_name, unraw_ident};
use super::serde_attrs::{
    field_has_serde_rename, field_serde_omission, field_serde_wire_name_override, serde_key_display,
};

// ── #1384: `#[translatable]` field attribute ─────────────────────────────────

/// Validate a `#[translatable]` field.
///
/// The attribute is a marker: the *type* carries the behaviour, so the type
/// has to be right. Everything else rejected here is a combination whose two
/// halves disagree about what the column contains — a JSON container is not a
/// string to encrypt, index, normalize, or full-text search.
pub(super) fn validate_translatable_field(field: &syn::Field) -> syn::Result<()> {
    if !field_is_translatable(field) {
        return Ok(());
    }
    // The type must be `Translated` (however it is spelled: bare, or fully
    // qualified through any path). `Option<Translated>` is rejected on
    // purpose — the container already models "no translation" as an empty
    // map, and a nullable column would give two spellings for one state.
    let is_translated = matches!(
        &field.ty,
        syn::Type::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == "Translated")
            && p.path.segments.last().is_some_and(|s| s.arguments.is_empty())
    );
    if !is_translated {
        return Err(syn::Error::new_spanned(
            &field.ty,
            "`#[translatable]` requires the field type `autumn_web::i18n::Translated` \
             (a per-locale container), not a plain string. Change the field to \
             `pub <name>: autumn_web::i18n::Translated`; it renders the active \
             locale through `Display` and keeps every other locale intact on write. \
             The check is syntactic — a type alias for `Translated` is not \
             recognised, and conversely any type whose last path segment is \
             `Translated` is accepted, so spell the real type here.",
        ));
    }
    // Combinations whose two halves disagree about the column's contents.
    for (marker, why) in [
        (
            "encrypted",
            "an encrypted column stores one opaque ciphertext envelope, which has no \
             per-locale structure to resolve",
        ),
        (
            "searchable",
            "full-text search indexes the stored column, which for a translatable field \
             is a JSON container — the index would match locale tags and JSON \
             punctuation, not the prose",
        ),
        (
            "normalize",
            "normalizers rewrite a single string; they cannot see inside the per-locale \
             container",
        ),
        (
            "unique",
            "uniqueness would compare whole JSON containers, so two records translated \
             into different locale sets would never collide even with identical text",
        ),
        (
            "indexed",
            "an equality index over a JSON container matches whole containers, never a \
             single locale's value",
        ),
        ("id", "a primary key must be a single scalar value"),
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
            "a state column must hold one state name, not a per-locale container",
        ),
    ] {
        if has_attr(field, marker) {
            return Err(syn::Error::new_spanned(
                field,
                format!(
                    "`#[translatable]` cannot be combined with `#[{marker}]`: {why}. \
                     Keep a separate non-translatable column for that."
                ),
            ));
        }
    }
    // The column is registered under its Rust field name, which the registry
    // and the generated field-name-keyed accessors match against. A
    // `#[serde(rename)]` would desync them.
    if field_has_serde_rename(field) {
        return Err(syn::Error::new_spanned(
            field,
            "`#[translatable]` fields cannot use `#[serde(rename = ...)]`: the column is \
             registered under its Rust name, which must match the field name passed to \
             `available_locales(..)` / `is_translated(..)`.",
        ));
    }
    // `#[diesel(column_name = ...)]` is the spelling that actually renames the
    // *database* column, so it desyncs the registry harder than a serde rename:
    // `TranslatableColumnDescriptor` would name a column that does not exist on
    // the table. Refuse it for the same reason, and say which one.
    if field_has_diesel_column_name(field) {
        return Err(syn::Error::new_spanned(
            field,
            "`#[translatable]` fields cannot use `#[diesel(column_name = ...)]`: the column \
             is registered for framework surfaces under its Rust name, so a renamed database \
             column would be advertised under a name that does not exist on the table. Name \
             the Rust field after the column instead.",
        ));
    }
    Ok(())
}

// ── #1806: `#[collaborative]` field attribute ────────────────────────────────

/// Marker combinations `#[collaborative]` refuses, with the reason each one
/// is incoherent.
///
/// A table rather than a match arm: every entry is a pair whose two halves
/// disagree about what the column contains, and the reason is what the author
/// reads.
pub(super) const COLLABORATIVE_MARKER_CONFLICTS: &[(&str, &str)] = &[
    (
        "encrypted",
        "an encrypted column stores one opaque ciphertext envelope, which the \
         merge cannot read the characters out of",
    ),
    (
        "classified",
        "a classification tier applies to one value; a CRDT document is a JSON \
         container of characters, and the merge would move them across the \
         boundary the tier records",
    ),
    (
        "searchable",
        "full-text search indexes the stored column, which for a collaborative \
         field is a JSON container — the index would match character ids and \
         JSON punctuation, not the prose",
    ),
    (
        "translatable",
        "both markers own the column's representation, and one column cannot \
         hold a per-locale container and a CRDT document at once. Keep one \
         collaborative column per locale",
    ),
    (
        "normalize",
        "normalizers rewrite a single string; they cannot see inside the \
         document, and a rewrite behind the merge's back would drop characters \
         other editors still hold",
    ),
    (
        "unique",
        "uniqueness would compare whole documents, so two records with identical \
         text but different edit histories would never collide",
    ),
    (
        "indexed",
        "an equality index over a CRDT document matches whole documents, never \
         the text",
    ),
    ("id", "a primary key must be a single scalar value"),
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
        "a state column must hold one state name, not a document",
    ),
];

/// Validate a `#[collaborative]` field.
///
/// The attribute is a marker: the *type* carries the merge, so the type has to
/// be right. The rest is [`COLLABORATIVE_MARKER_CONFLICTS`] plus the two
/// renames that would desync the registry.
pub(super) fn validate_collaborative_field(field: &syn::Field) -> syn::Result<()> {
    if !field_is_collaborative(field) {
        return Ok(());
    }
    // The type must be `CollabText` (however it is spelled: bare, or fully
    // qualified through any path). `Option<CollabText>` is rejected on purpose
    // — an empty document already models "no text", and a nullable column
    // would give two spellings for one state.
    let is_collab_text = matches!(
        &field.ty,
        syn::Type::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == "CollabText")
            && p.path.segments.last().is_some_and(|s| s.arguments.is_empty())
    );
    if !is_collab_text {
        return Err(syn::Error::new_spanned(
            &field.ty,
            "`#[collaborative]` requires the field type `autumn_web::collab::CollabText` \
             (a text CRDT), not a plain string. Change the field to \
             `pub <name>: autumn_web::collab::CollabText`; it renders through \
             `Display` and merges concurrent edits character by character \
             instead of letting the last writer overwrite them. The check is \
             syntactic — a type alias for `CollabText` is not recognised, and \
             conversely any type whose last path segment is `CollabText` is \
             accepted, so spell the real type here.",
        ));
    }
    for (marker, why) in COLLABORATIVE_MARKER_CONFLICTS {
        if has_attr(field, marker) {
            return Err(syn::Error::new_spanned(
                field,
                format!(
                    "`#[collaborative]` cannot be combined with `#[{marker}]`: {why}. \
                     Keep a separate non-collaborative column for that."
                ),
            ));
        }
    }
    // The column is registered under its Rust field name, which the registry,
    // the generated field-name-keyed accessors and `CollabResolver` all match
    // against. Anything that gives the field a different wire name — or no
    // name of its own — desyncs them.
    //
    // `rename` moves the key, `alias` adds a second one a request may arrive
    // under, and `flatten` removes it entirely: the document's `elems` and
    // `pending` are emitted at the row's top level, so the resolver's lookup
    // of the registered name finds nothing, falls through to the wrapped
    // last-write-wins verdict, and discards one replica's edits — silently,
    // which is the outcome this whole feature exists to prevent.
    if let Some(key) = field_serde_wire_name_override(field) {
        return Err(syn::Error::new_spanned(
            field,
            format!(
                "`#[collaborative]` fields cannot use `#[serde({})]`: the column is \
                 registered under its Rust name, which must match the field name passed to \
                 `collaborative(..)`, used as the session key, and looked up by \
                 `CollabResolver` when it merges an offline edit.",
                serde_key_display(key),
            ),
        ));
    }
    // And anything that drops the column from the serialized form. The
    // resolver reads both sides of a conflict out of the row's JSON, so a
    // column that is not there is a column it cannot merge: the offline edit
    // loses to last-write-wins exactly as if the field had never been marked.
    if let Some(key) = field_serde_omission(field) {
        return Err(syn::Error::new_spanned(
            field,
            format!(
                "`#[collaborative]` fields cannot use `#[{key}]`: the column must be present \
                 in the serialized row for `CollabResolver` to find and merge it. Without it \
                 a conflicting offline edit falls back to last-write-wins and one side's \
                 text is discarded."
            ),
        ));
    }
    // `#[diesel(column_name = ...)]` renames the *database* column, so it
    // desyncs the registry harder than a serde rename: the descriptor would
    // name a column that does not exist on the table.
    if field_has_diesel_column_name(field) {
        return Err(syn::Error::new_spanned(
            field,
            "`#[collaborative]` fields cannot use `#[diesel(column_name = ...)]`: the column \
             is registered for framework surfaces under its Rust name, so a renamed database \
             column would be advertised under a name that does not exist on the table. Name \
             the Rust field after the column instead.",
        ));
    }
    Ok(())
}

/// Build the `impl` block a model's `#[collaborative]` fields contribute:
/// per-field edit helpers plus the field-name-keyed surface a session hub
/// resolves a document from (issue #1806).
///
/// Returns an empty token stream when the model has no collaborative field, so
/// a model that never opts in expands byte-for-byte as before.
/// The rustdoc for one collaborative field's generated accessors.
pub(super) struct CollaborativeDocs {
    text: String,
    insert: String,
    remove: String,
    set: String,
    merge: String,
}

/// Written out here rather than inline so `emit_collaborative_items` stays
/// about the code it emits.
pub(super) fn collaborative_docs(name: &str) -> CollaborativeDocs {
    CollaborativeDocs {
        text: format!("`{name}` as visible text."),
        insert: format!(
            "Insert `text` into `{name}` before visible character `index`, as `actor`. \
             Returns the operations to send to the other editors.\n\n\
             # Errors\n\n\
             Returns [`CollabEditError`](::autumn_web::collab::CollabEditError) when \
             `actor` is empty or the counter space cannot seat the whole of `text`. \
             Nothing is applied either way."
        ),
        remove: format!("Delete `count` visible characters from `{name}`, starting at `index`."),
        set: format!(
            "Rewrite `{name}` to `text` with the smallest edit that gets there, so a \
             concurrent edit outside the changed span survives.\n\n\
             # Errors\n\n\
             Returns [`CollabEditError`](::autumn_web::collab::CollabEditError) when \
             `actor` is empty or the counter space cannot seat the replacement. Nothing \
             is applied either way — in particular the replaced span is not tombstoned."
        ),
        merge: format!("Merge another replica's `{name}` in. Order does not matter."),
    }
}

pub(super) fn emit_collaborative_items(model: &syn::Ident, fields: &[&syn::Ident]) -> TokenStream {
    if fields.is_empty() {
        return quote! {};
    }
    // `unraw()` for the same reason as in `emit_translatable_items`: the key
    // must be the real column name, not `r#type`.
    let names: Vec<String> = fields.iter().map(|f| unraw_ident(f)).collect();
    let per_field = fields.iter().map(|ident| {
        let name = unraw_ident(ident);
        let text = format_ident!("{}_text", ident);
        let insert = format_ident!("{}_insert", ident);
        let remove = format_ident!("{}_remove", ident);
        let set_text = format_ident!("{}_set_text", ident);
        let merge = format_ident!("{}_merge", ident);
        let CollaborativeDocs {
            text: doc_text,
            insert: doc_insert,
            remove: doc_remove,
            set: doc_set,
            merge: doc_merge,
        } = collaborative_docs(&name);
        quote! {
            #[doc = #doc_text]
            #[must_use]
            pub fn #text(&self) -> ::std::string::String {
                self.#ident.text()
            }

            #[doc = #doc_insert]
            pub fn #insert(
                &mut self,
                actor: &str,
                index: usize,
                text: &str,
            ) -> ::std::result::Result<
                ::std::vec::Vec<::autumn_web::collab::CollabOp>,
                ::autumn_web::collab::CollabEditError,
            > {
                self.#ident.insert(actor, index, text)
            }

            #[doc = #doc_remove]
            pub fn #remove(
                &mut self,
                index: usize,
                count: usize,
            ) -> ::std::vec::Vec<::autumn_web::collab::CollabOp> {
                self.#ident.remove(index, count)
            }

            #[doc = #doc_set]
            pub fn #set_text(
                &mut self,
                actor: &str,
                text: &str,
            ) -> ::std::result::Result<
                ::std::vec::Vec<::autumn_web::collab::CollabOp>,
                ::autumn_web::collab::CollabEditError,
            > {
                self.#ident.set_text(actor, text)
            }

            #[doc = #doc_merge]
            pub fn #merge(&mut self, other: &::autumn_web::collab::CollabText) {
                self.#ident.merge(other);
            }
        }
    });
    let read_arms = fields.iter().zip(names.iter()).map(|(ident, name)| {
        quote! { #name => ::core::option::Option::Some(&self.#ident), }
    });
    let write_arms = fields.iter().zip(names.iter()).map(|(ident, name)| {
        quote! { #name => ::core::option::Option::Some(&mut self.#ident), }
    });
    quote! {
        impl #model {
            #(#per_field)*

            /// Field names on this model declared `#[collaborative]`.
            #[must_use]
            pub const fn collaborative_fields() -> &'static [&'static str] {
                Self::__AUTUMN_COLLABORATIVE_COLUMNS
            }

            /// The document for `field`, or `None` when the model has no
            /// collaborative field by that name.
            #[must_use]
            pub fn collaborative(
                &self,
                field: &str,
            ) -> ::core::option::Option<&::autumn_web::collab::CollabText> {
                match field {
                    #(#read_arms)*
                    _ => ::core::option::Option::None,
                }
            }

            /// The document for `field`, mutably — how a session hub applies
            /// an incoming operation to the record it loaded.
            pub fn collaborative_mut(
                &mut self,
                field: &str,
            ) -> ::core::option::Option<&mut ::autumn_web::collab::CollabText> {
                match field {
                    #(#write_arms)*
                    _ => ::core::option::Option::None,
                }
            }
        }
    }
}
