//! NUL bytes in submitted text, and plumbing fields.

use axum::extract::Request;

// ── #2423: NUL bytes in submitted text ─────────────────────────────

/// The message recorded against a field whose submitted value carried an
/// embedded NUL (`U+0000`) character (issue #2423).
///
/// A Postgres `TEXT`/`VARCHAR` column cannot hold `0x00`, so such a value used
/// to sail past every `#[validate(...)]` rule and fail only at the
/// Diesel→Postgres boundary, surfacing as an unhandled `500`. [`ChangesetForm`]
/// now records this message against the offending field instead, so the
/// submission is rejected the same way any other invalid input is — inline, on
/// the field, with the author's remaining text intact.
///
/// A real user can produce a NUL without meaning to (a paste from a binary
/// source, an input-method glitch), so the wording names the character rather
/// than accusing the author of anything.
///
/// [`ChangesetForm`]: super::changeset_form::ChangesetForm
pub const NUL_CHARACTER_FIELD_ERROR: &str = "Cannot contain the NUL character (0x00)";

/// Catalog key for [`NUL_CHARACTER_FIELD_ERROR`] in a localized app.
///
/// When the request carries an `i18n` bundle, [`ChangesetForm`] and
/// [`crate::nested_form::NestedChangesetForm`] look this key up in the request
/// locale. If the key is missing, the message stays [`NUL_CHARACTER_FIELD_ERROR`].
/// `autumn generate --i18n` scaffolds add the key to their catalog.
///
/// [`ChangesetForm`]: super::changeset_form::ChangesetForm
pub const NUL_CHARACTER_MESSAGE_KEY: &str = "common.error.nul_character";

/// Returns the request and the NUL field message for it.
///
/// Resolves the locale before the body is read. Without an `i18n` bundle in
/// the request extensions, this is [`NUL_CHARACTER_FIELD_ERROR`].
#[cfg(feature = "i18n")]
pub async fn nul_field_message<S: Send + Sync>(req: Request, state: &S) -> (Request, String) {
    use axum::extract::FromRequestParts as _;

    let Some(bundle) = req
        .extensions()
        .get::<std::sync::Arc<crate::i18n::Bundle>>()
        .cloned()
    else {
        return (req, NUL_CHARACTER_FIELD_ERROR.to_owned());
    };
    let (mut parts, body) = req.into_parts();
    let message = match crate::i18n::Locale::from_request_parts(&mut parts, state).await {
        Ok(locale) => bundle.lookup(locale.tag(), NUL_CHARACTER_MESSAGE_KEY),
        Err(never) => match never {},
    };
    (
        Request::from_parts(parts, body),
        message.unwrap_or_else(|| NUL_CHARACTER_FIELD_ERROR.to_owned()),
    )
}

/// Returns the request and the NUL field message for it. Without the `i18n`
/// feature, the message is always English.
#[cfg(not(feature = "i18n"))]
#[allow(clippy::unused_async)]
pub async fn nul_field_message<S: Send + Sync>(req: Request, _state: &S) -> (Request, String) {
    (req, NUL_CHARACTER_FIELD_ERROR.to_owned())
}

/// Submitted names that carry framework plumbing rather than form data.
///
/// No template renders an error against one of these, so a
/// [`NUL_CHARACTER_FIELD_ERROR`] keyed under one would leave the form invalid
/// with nothing on screen to explain why — the failure the exemption exists to
/// prevent. None is ever written to a column, so nothing is lost by cleaning
/// one silently.
///
/// These are the *default* names. Both token fields are configurable, so the
/// extractors additionally exempt whatever name request extensions carry; the
/// defaults are listed here as well so a direct caller of the public
/// [`crate::nested_form::decode_nested_urlencoded`], which never sees those
/// extensions, is covered for the common case.
pub(super) const PLUMBING_FIELDS: &[&str] = &["_method", "_csrf", "_submit_token"];

#[cfg_attr(not(feature = "nested-form"), allow(dead_code))]
/// Whether `name` is one of the default [`PLUMBING_FIELDS`].
pub fn is_plumbing_field(name: &str) -> bool {
    PLUMBING_FIELDS.contains(&name)
}

/// Remove every NUL from each submitted value, returning the names of the
/// fields that carried one (issue #2423).
///
/// Runs on the decoded key/value pairs, *before* deserialization, which is the
/// only point where the offending field is still identifiable by name — after
/// `serde` has built `T` the bytes are just some `String` field among others.
///
/// Values are cleaned rather than left as submitted for two reasons: the
/// rejected form is re-rendered from this data, and neither the author's
/// browser nor any downstream consumer should be handed back a raw `0x00`; and
/// the cleaned text is what the author most likely meant, so the resubmission
/// they make after reading the error succeeds.
///
/// Keys are deliberately left alone. Stripping a NUL out of a *key* would
/// rename it — potentially onto a real field of `T` — inventing a submission
/// the client never made. A mangled key simply fails to match any field and is
/// ignored, exactly as any other unknown key is.
///
/// The returned names are deduplicated, so a repeated key (a multi-value
/// field) contributes at most one message.
///
/// Deduplication goes through a `BTreeSet` rather than a linear scan of the
/// names collected so far. That scan is O(n²) in the number of *distinct*
/// offending keys, and the key count is bounded only by `DefaultBodyLimit` — a
/// 32 MiB body of `k1=%00&k2=%00&…` is millions of distinct keys, which is
/// minutes of CPU burned synchronously on a runtime worker thread. The set also
/// gives the names a deterministic order.
pub fn strip_nul_from_pairs(pairs: &mut [(String, String)]) -> Vec<String> {
    let mut offenders: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for (key, value) in pairs {
        if value.as_bytes().contains(&0) {
            *value = crate::normalize::strip_nul(value);
            if !offenders.contains(key.as_str()) {
                offenders.insert(key.clone());
            }
        }
    }
    offenders.into_iter().collect()
}
