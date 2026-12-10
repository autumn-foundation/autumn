//! Standalone Maud helpers: the form tag and escaping.

#[cfg(feature = "maud")]
use autumn_ui::widgets::support::write_escaped;
#[cfg(feature = "maud")]
use std::borrow::Cow;

// ── Standalone Maud helpers ─────────────────────────────────────────
//
// These are the building blocks used by `ChangesetForm` methods.
// They are also public so GET handlers can use them with a bare `Changeset`.

/// Render a `<form>` element wrapping `content`.
///
/// When `csrf_token` is `Some(token)`, a hidden `<input name="_csrf">` is
/// emitted automatically — compatible with [`crate::security::CsrfLayer`]
/// using the default field name `_csrf`.
///
/// In **POST** handlers, prefer [`ChangesetForm::form_tag`] which injects
/// the token **and** honours any custom `security.csrf.form_field` from config.
///
/// [`ChangesetForm::form_tag`]: super::changeset_form::ChangesetForm::form_tag
#[cfg(feature = "maud")]
#[must_use]
#[allow(clippy::needless_pass_by_value)]
pub fn form_tag(
    action: &str,
    method: &str,
    csrf_token: Option<&str>,
    content: maud::Markup,
) -> maud::Markup {
    form_tag_inner(action, method, "_csrf", csrf_token, None, content)
}

/// Internal: render a `<form>` element using an explicit CSRF field name.
///
/// When `method` is `PUT`, `PATCH`, or `DELETE` (case-insensitive), the
/// browser-facing form method is rewritten to `POST` and a hidden
/// `<input name="_method" value="...">` is emitted so the autumn
/// [`MethodOverrideLayer`](crate::middleware::MethodOverrideLayer) can
/// rewrite the request back to the declared method before route matching.
/// This lets server-rendered HTML target `#[put]` / `#[patch]` /
/// `#[delete]` routes without any client JavaScript.
///
/// `enctype` is emitted verbatim when `Some` (e.g.
/// `Some("multipart/form-data")` for [`FormFor`] forms containing a file
/// input) so every `<form>` — whatever its encoding — flows through this one
/// audited CSRF/method-override path.
#[cfg(feature = "maud")]
#[allow(clippy::needless_pass_by_value)]
pub fn form_tag_inner(
    action: &str,
    method: &str,
    csrf_field: &str,
    csrf_token: Option<&str>,
    enctype: Option<&str>,
    content: maud::Markup,
) -> maud::Markup {
    let (browser_method, override_value) = browser_method_and_override(method);
    maud::html! {
        form action=(action) method=(browser_method) enctype=[enctype] {
            @if let Some(override_method) = override_value {
                input
                    type="hidden"
                    name=(crate::middleware::DEFAULT_METHOD_OVERRIDE_FIELD)
                    value=(override_method);
            }
            @if let Some(token) = csrf_token {
                input type="hidden" name=(csrf_field) value=(token);
            }
            (content)
        }
    }
}

/// Translate a declared form method into the browser transport method and
/// any required `_method` override value.
///
/// Returns `(transport, override)` where `override` is `Some(value)` only
/// when the declared method needs a hidden `_method` field.
#[cfg(feature = "maud")]
pub(super) fn browser_method_and_override(method: &str) -> (&'static str, Option<&'static str>) {
    let trimmed = method.trim();
    if trimmed.eq_ignore_ascii_case("PUT") {
        ("post", Some("PUT"))
    } else if trimmed.eq_ignore_ascii_case("PATCH") {
        ("post", Some("PATCH"))
    } else if trimmed.eq_ignore_ascii_case("DELETE") {
        ("post", Some("DELETE"))
    } else if trimmed.eq_ignore_ascii_case("GET") {
        ("get", None)
    } else {
        ("post", None)
    }
}

/// Render a hidden `<input name="_method" value="...">` field for the
/// declared HTTP method. See [`autumn_ui::links::method_input`].
#[cfg(feature = "maud")]
pub use autumn_ui::links::method_input;

/// Pre-escape a field name the same way `maud::html!` would, for building
/// an `id`/`name`-derived string (`{field_html}-error`).
///
/// It produces an owned-or-borrowed `str`, because the caller adds a suffix
/// before it writes the result — so it keeps the `Cow`
/// interface and, when there's nothing to escape (the overwhelmingly
/// common case for a field name), returns the input completely
/// unallocated. Escaping first and concatenating after is equivalent to
/// concatenating first and escaping after here, since the literal
/// `"-error"`/`"-field"` suffixes contain no characters that need
/// escaping — see `fast_escape_matches_naive_reference` for the
/// byte-for-byte equivalence check against a naive reference.
#[cfg(feature = "maud")]
pub(super) fn fast_escape(input: &str) -> Cow<'_, str> {
    if !input
        .as_bytes()
        .iter()
        .any(|b| matches!(b, b'&' | b'<' | b'>' | b'"'))
    {
        return Cow::Borrowed(input);
    }
    let mut out = String::with_capacity(input.len());
    write_escaped(input, &mut out);
    Cow::Owned(out)
}

/// Build `"{base}{suffix}"` by direct, exactly-sized concatenation instead of
/// `format!`. `format!("{base}{suffix}")` drives an unsized `String::new()`
/// through the `Arguments`/`fmt::Write` machinery — arguments are boxed into
/// a `[ArgumentV1]`, each piece is dispatched through `Display::fmt`, and the
/// output `String` grows via reallocation as pieces land rather than being
/// sized up front. For the fixed two-part `-field`/`-error` id suffixes every
/// scaffolded input helper builds once per render, that dispatch is pure
/// overhead: both parts are already `&str`, so one `String::with_capacity`
/// plus two `push_str` calls produces the identical bytes.
#[cfg(feature = "maud")]
pub(super) fn concat_suffix(base: &str, suffix: &str) -> String {
    let mut s = String::with_capacity(base.len().saturating_add(suffix.len()));
    s.push_str(base);
    s.push_str(suffix);
    s
}
