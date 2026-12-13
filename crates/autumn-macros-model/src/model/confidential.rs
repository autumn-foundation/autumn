//! `#[encrypted]` and `#[confidential]` field attributes.

use syn::Field;

use autumn_macros_support::schema::has_attr;

use super::columns::{diesel_column_name, unraw_ident};
use super::serde_adapters::ty_last_ident;
use super::serde_attrs::{field_serde_omission, field_serde_wire_name_override, serde_key_display};

/// Encryption mode requested by an `#[encrypted]` field attribute.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum EncryptedMode {
    /// Not an encrypted field.
    None,
    /// `#[encrypted]` — randomized AEAD (default; no equality lookups).
    Randomized,
    /// `#[encrypted(deterministic)]` — stable ciphertext; supports equality
    /// lookups, at the cost of leaking plaintext equality through ciphertext.
    Deterministic,
}

/// Parsed `#[encrypted(...)]` field specification.
#[derive(Clone, Copy)]
pub(super) struct EncryptedSpec {
    pub(super) mode: EncryptedMode,
    /// `admin_visible` — render decrypted plaintext in admin views (the admin
    /// surface itself is authorization-gated; #496). Default: redacted.
    pub(super) admin_visible: bool,
    /// `versioned_ciphertext` — store encrypted before/after ciphertext in record
    /// version history instead of the default "changed (encrypted)" marker.
    pub(super) versioned_ciphertext: bool,
}

impl EncryptedSpec {
    pub(super) const NONE: Self = Self {
        mode: EncryptedMode::None,
        admin_visible: false,
        versioned_ciphertext: false,
    };
    pub(super) fn is_encrypted(self) -> bool {
        self.mode != EncryptedMode::None
    }
}

/// Parse an `#[encrypted]` / `#[encrypted(deterministic, admin_visible, ...)]`
/// field attribute.
pub(super) fn parse_field_encrypted(field: &syn::Field) -> syn::Result<EncryptedSpec> {
    for attr in &field.attrs {
        if !attr.path().is_ident("encrypted") {
            continue;
        }
        // `#[encrypted]` (bare path) -> randomized, no opt-ins.
        if matches!(attr.meta, syn::Meta::Path(_)) {
            return Ok(EncryptedSpec {
                mode: EncryptedMode::Randomized,
                ..EncryptedSpec::NONE
            });
        }
        let mut spec = EncryptedSpec {
            mode: EncryptedMode::Randomized,
            ..EncryptedSpec::NONE
        };
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("deterministic") {
                spec.mode = EncryptedMode::Deterministic;
                Ok(())
            } else if meta.path.is_ident("randomized") {
                spec.mode = EncryptedMode::Randomized;
                Ok(())
            } else if meta.path.is_ident("admin_visible") {
                spec.admin_visible = true;
                Ok(())
            } else if meta.path.is_ident("versioned_ciphertext") {
                spec.versioned_ciphertext = true;
                Ok(())
            } else {
                Err(meta.error(
                    "unsupported `#[encrypted]` option; expected one of \
                     `deterministic`, `randomized`, `admin_visible`, `versioned_ciphertext`",
                ))
            }
        })?;
        return Ok(spec);
    }
    Ok(EncryptedSpec::NONE)
}

/// Convenience: just the mode (used by the diesel-wrapper routing).
pub(super) fn parse_field_encrypted_mode(field: &syn::Field) -> syn::Result<EncryptedMode> {
    Ok(parse_field_encrypted(field)?.mode)
}

// ── #1771: `#[confidential]` field attribute ─────────────────────

/// Parsed `#[confidential(...)]` field specification (issue #1771).
#[derive(Clone, Copy, Default)]
pub(super) struct ConfidentialSpec {
    /// The field carries `#[confidential]`.
    pub(super) present: bool,
    /// `blind_index` — a companion `<field>_bidx` column holds the equality
    /// token, so the field supports `WHERE <field>_bidx = $1` lookups.
    pub(super) blind_index: bool,
}

/// The companion column name for a `#[confidential(blind_index)]` field.
pub(super) fn blind_index_column(field: &syn::Ident) -> String {
    format!("{}_bidx", unraw_ident(field))
}

/// Parse `#[confidential]` / `#[confidential(blind_index)]`.
pub(super) fn parse_field_confidential(field: &syn::Field) -> syn::Result<ConfidentialSpec> {
    let mut spec = ConfidentialSpec::default();
    for attr in &field.attrs {
        if !attr.path().is_ident("confidential") {
            continue;
        }
        spec.present = true;
        if matches!(attr.meta, syn::Meta::Path(_)) {
            continue;
        }
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("blind_index") {
                spec.blind_index = true;
                return Ok(());
            }
            Err(meta.error(
                "unsupported `#[confidential]` option; the first slice supports \
                 `blind_index` only (issue #1771). Write `#[confidential]` or \
                 `#[confidential(blind_index)]`.",
            ))
        })?;
    }
    Ok(spec)
}

/// Reject every marker that would make the operator read, index, order or join
/// a sealed column. Split out of [`validate_confidential_field`] so the table
/// of reasons stays one readable list.
pub(super) fn reject_confidential_marker_conflicts(field: &syn::Field) -> syn::Result<()> {
    // Anything that makes the operator read, index, order or join the column is
    // refused: the server holds ciphertext it cannot compare or rank.
    for (marker, why) in [
        (
            "encrypted",
            "`#[encrypted]` seals the column under a key the operator holds, which \
             is the trust boundary `#[confidential]` exists to remove",
        ),
        (
            "classified",
            "a classification gates where a plaintext may go; a confidential column \
             has no server-side plaintext to gate",
        ),
        (
            "searchable",
            "full-text search indexes the stored column, and an index over \
             ciphertext matches nothing",
        ),
        (
            "normalize",
            "a normalizer rewrites the column in place, which needs the plaintext \
             the server does not have",
        ),
        (
            "unique",
            "a UNIQUE constraint compares stored values, and sealing is randomized, \
             so equal plaintexts never collide. Put the constraint on the \
             `blind_index` companion column instead",
        ),
        (
            "indexed",
            "an index over randomized ciphertext serves no lookup. Index the \
             `blind_index` companion column instead",
        ),
        (
            "references",
            "a foreign key is a server-side join, which cannot read a sealed value",
        ),
        (
            "translatable",
            "a per-locale container is a JSON document, not the single sealed value",
        ),
        (
            "id",
            "a primary key is echoed back in URLs, ETags and pagination cursors, \
             and the server must be able to compare it",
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
            "a state column must hold one state name, which the state-machine \
             codegen reads and writes directly",
        ),
        (
            "default",
            "a default is a server-side value, and the server cannot seal one",
        ),
    ] {
        if has_attr(field, marker) {
            return Err(syn::Error::new_spanned(
                field,
                format!("`#[confidential]` cannot be combined with `#[{marker}]`: {why}."),
            ));
        }
    }

    Ok(())
}

/// Validate a `#[confidential]` field against the whole struct.
///
/// `siblings` is every field of the model, needed to prove that a
/// `blind_index` field has its companion token column.
pub(super) fn validate_confidential_field(
    field: &syn::Field,
    siblings: &[&Field],
) -> syn::Result<()> {
    let spec = parse_field_confidential(field)?;
    if !spec.present {
        return Ok(());
    }

    reject_confidential_marker_conflicts(field)?;

    if ty_last_ident(&field.ty).as_deref() != Some("Sealed") {
        return Err(syn::Error::new_spanned(
            &field.ty,
            "`#[confidential]` requires the field type \
             `autumn_web::confidential::Sealed` (issue #1771). The server never \
             holds the plaintext, so the column is declared as the envelope it \
             actually stores.",
        ));
    }

    let ident = field
        .ident
        .as_ref()
        .ok_or_else(|| syn::Error::new_spanned(field, "`#[confidential]` needs a named field"))?;

    if unraw_ident(ident) == "tenant_id" {
        return Err(syn::Error::new_spanned(
            field,
            "`#[confidential]` cannot be applied to `tenant_id`: the tenancy codegen \
             reads the column directly as its isolation key, so the server must be \
             able to compare it.",
        ));
    }

    // The column is registered under its Rust name, which every sink-side
    // lookup keys off. A Diesel rename would desync the two.
    if diesel_column_name(field).is_some() {
        return Err(syn::Error::new_spanned(
            field,
            "`#[confidential]` fields cannot use `#[diesel(column_name = ...)]`: the \
             column is registered under its Rust name, which the build-time query \
             guard, the log filter, version history and admin redaction all key off.",
        ));
    }

    // The column is registered under its Rust name, which every sink-side
    // lookup keys off. A serde rename or alias would desync the two.
    if let Some(key) = field_serde_wire_name_override(field) {
        return Err(syn::Error::new_spanned(
            field,
            format!(
                "`#[confidential]` fields cannot use `#[serde({})]`: the column is \
                 registered under its Rust name, which the log filter, version history \
                 and admin redaction all key off. An alias is accepted on the way in, so \
                 a request could deliver the envelope under a name no filter knows, and \
                 `flatten` removes the key altogether.",
                serde_key_display(key)
            ),
        ));
    }

    // The envelope is what the owning client needs back, so a confidential
    // column is always serialized. Skipping it would also drop it out of the
    // version-history snapshot, which is built from the `Serialize` view: the
    // column would then produce no "changed" marker at all rather than the
    // redacted one the registry promises. On the way in, the client's own bytes
    // are the only valid value, so an omission has no server-side substitute.
    if let Some(attr) = field_serde_omission(field) {
        return Err(syn::Error::new_spanned(
            field,
            format!(
                "`#[confidential]` fields cannot use `#[{attr}]`: the envelope is \
                 ciphertext the owning client needs back, a skipped column leaves \
                 version history with no record that it changed, and a defaulted one \
                 stores an envelope no key opens."
            ),
        ));
    }

    if spec.blind_index {
        validate_blind_index_companion(field, ident, siblings)?;
    }

    Ok(())
}

/// Validate the `<field>_bidx` companion of a `#[confidential(blind_index)]`
/// field: it must exist, be a `BlindIndex`, and keep its Rust name.
pub(super) fn validate_blind_index_companion(
    field: &syn::Field,
    ident: &syn::Ident,
    siblings: &[&Field],
) -> syn::Result<()> {
    let expected = blind_index_column(ident);
    let companion = siblings
        .iter()
        .find(|f| f.ident.as_ref().is_some_and(|i| unraw_ident(i) == expected));
    match companion {
        Some(f) if ty_last_ident(&f.ty).as_deref() == Some("BlindIndex") => {
            // The companion is registered under its Rust name too, and every
            // protection it gets is keyed off that name: version-history
            // redaction, the log parameter filter and the CSV export. A rename
            // on the companion would leave the token unprotected under a name
            // none of them look for, which is worse than a rename on the sealed
            // column: the token is what tells an operator which of an owner's
            // rows hold the same value.
            // Markers that keep a column out of the `New*` struct leave the
            // client-computed token with nowhere to go: the insert either fails
            // on the non-null column or stores a server-side default that does
            // not match the sealed value, and every equality lookup then misses
            // the row.
            for marker in ["default", "id", "lock_version", "position"] {
                if has_attr(f, marker) {
                    return Err(syn::Error::new_spanned(
                        f,
                        format!(
                            "`{expected}` is a blind-index companion, so it cannot be \
                             `#[{marker}]`: that keeps the column out of the insert, and \
                             the token has to be the one the client computed for the \
                             sealed value."
                        ),
                    ));
                }
            }
            if field_serde_wire_name_override(f).is_some()
                || diesel_column_name(f).is_some()
                || field_serde_omission(f).is_some()
            {
                return Err(syn::Error::new_spanned(
                    f,
                    format!(
                        "`{expected}` is a blind-index companion, so it cannot use \
                         `#[serde(rename/alias = ...)]`, `#[serde(flatten)]`, \
                         `#[diesel(column_name = ...)]`, `#[private]`, \
                         `#[serde(skip_serializing)]`, `#[serde(default)]` or \
                         `#[serde(skip_deserializing)]`: the token is registered under \
                         its Rust name, which version history, the log filter and the CSV \
                         export all key off, and a defaulted token matches no envelope."
                    ),
                ));
            }
            Ok(())
        }
        Some(f) => Err(syn::Error::new_spanned(
            &f.ty,
            format!(
                "`{expected}` is the blind-index companion of a \
                 `#[confidential(blind_index)]` field, so it must be typed \
                 `autumn_web::confidential::BlindIndex`."
            ),
        )),
        None => Err(syn::Error::new_spanned(
            field,
            format!(
                "`#[confidential(blind_index)]` needs a companion column \
                 `{expected}: autumn_web::confidential::BlindIndex` on this \
                 model. The client computes the token; the server only \
                 compares it."
            ),
        )),
    }
}
