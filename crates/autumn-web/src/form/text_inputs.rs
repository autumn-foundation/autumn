//! Text, password, OTP and textarea inputs.

#[cfg(feature = "maud")]
use serde::Serialize;

#[cfg(feature = "maud")]
use super::changeset::Changeset;
#[cfg(feature = "maud")]
use super::field_options::FieldOptions;
#[cfg(feature = "maud")]
use super::field_options::{FieldKind, FieldSpec};
#[cfg(feature = "maud")]
use super::field_render::render_field;
#[cfg(feature = "maud")]
use super::form_for::OtpFormat;

/// Render a labeled `<input type="text">` tied to a changeset field.
///
/// - Sets `name` and `id` to `field`
/// - Wraps in a `<div id="{field}-field">` for stable htmx targeting
/// - Populates `value` from the changeset's serialized data
/// - Adds `aria-invalid="true"` + `aria-describedby` when errors exist
/// - Emits a `<div role="alert">` with per-message `<p>` error elements
///
/// Use [`text_input_htmx`] to add htmx inline-validation attributes.
#[cfg(feature = "maud")]
#[must_use]
pub fn text_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
) -> maud::Markup {
    text_input_with(changeset, field, label, &FieldOptions::new())
}

/// [`text_input`] with a hint and typed attributes. See [`FieldOptions`].
#[cfg(feature = "maud")]
#[must_use]
pub fn text_input_with<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    options: &FieldOptions<'_>,
) -> maud::Markup {
    let value = changeset.field_value(field).unwrap_or_default();
    let spec = FieldSpec {
        value: Some(&value),
        ..FieldSpec::new(FieldKind::Text, field, label)
    };
    render_field(&spec, changeset.errors_for(field), options)
}

/// Render a labeled `<input type="text">` with htmx inline-validation attributes.
///
/// Like [`text_input`] but adds `hx-post`, `hx-trigger="change"`,
/// `hx-target="closest [data-autumn-field-wrapper]"`, `hx-swap="outerHTML"`,
/// `hx-include="closest form"`, and `hx-params="not _submit_token"` to the input
/// element so htmx POSTs the whole form to `validate_url` after a changed value
/// is committed and swaps the returned field wrapper in place — no JavaScript
/// required.
///
/// The `hx-params="not _submit_token"` filter drops the hidden one-time
/// submit-token field (issue #1360) from the inline-validation POST: `SubmitTokenLayer`
/// consumes any `_submit_token` a mutating POST carries, so without this filter
/// the first field validation would spend the token and the real create/update
/// submit would replay the validation fragment instead of running the mutation.
///
/// # Custom `field_name` limitation
///
/// This helper hardcodes the **default** submit-token field name
/// `_submit_token` in its `hx-params` filter, so it excludes only that default
/// from inline htmx validation posts. If you customize
/// `[security.submit_token].field_name` **and** hand-write a live-validation
/// form using these helpers, the filter will not exclude your custom field, so
/// the token leaks into the validation POST and `SubmitTokenLayer` consumes it.
///
/// The proper resolution is [`text_input_htmx_with_token_field`], which takes
/// the configured field name and filters `not <field_name>` instead. Source
/// the name at request time from the [`SubmitFormField`](crate::security::SubmitFormField)
/// extractor. Alternatively, add your validation route(s) to
/// `[security.submit_token].exempt_paths` so the one-time token is not consumed
/// by validation requests. Generated scaffolds keep the default field name and
/// wire their validation routes into `exempt_paths` automatically, so this only
/// affects hand-written forms with a customized `field_name`.
///
/// The inline-validation handler should extract [`ChangesetForm<T>`],
/// validate, and return `text_input_htmx(...)` for just the single field.
///
/// # Example
///
/// ```rust,ignore
/// // Render:
/// form.text_input_htmx("email", "Email", "/users/validate/email")
///
/// // Inline-validation handler:
/// #[post("/users/validate/email")]
/// async fn validate_email(form: ChangesetForm<UserForm>) -> Markup {
///     text_input_htmx(&form.changeset, "email", "Email", "/users/validate/email")
/// }
/// ```
///
/// [`ChangesetForm<T>`]: super::changeset_form::ChangesetForm
#[cfg(feature = "maud")]
#[must_use]
pub fn text_input_htmx<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    validate_url: &str,
) -> maud::Markup {
    text_input_htmx_with_token_field(
        changeset,
        field,
        label,
        validate_url,
        DEFAULT_SUBMIT_TOKEN_FIELD,
    )
}

/// The default `[security.submit_token].field_name`, matching
/// `default_submit_token_field()` in [`crate::security`]. Used by
/// [`text_input_htmx`] / [`required_text_input_htmx`] to preserve their original
/// hardcoded `hx-params="not _submit_token"` behaviour when delegating to the
/// `*_with_token_field` variants.
#[cfg(feature = "maud")]
pub(super) const DEFAULT_SUBMIT_TOKEN_FIELD: &str = "_submit_token";

/// Like [`text_input_htmx`] but excludes the caller-supplied submit-token field
/// name (`token_field`) from the inline-validation POST instead of the hardcoded
/// default `_submit_token`.
///
/// Use this when the app customizes `[security.submit_token].field_name` and
/// hand-writes a live-validation form: pass the configured field name so the
/// emitted `hx-params="not <token_field>"` filter drops the actual one-time
/// submit-token field. Without this, the token leaks into the validation POST,
/// `SubmitTokenLayer` consumes it, and the real create/update submit replays the
/// validation fragment instead of running the mutation (issue #1843).
///
/// Callers obtain the configured field name at request time from the
/// [`SubmitFormField`](crate::security::SubmitFormField) extractor. Passing
/// `"_submit_token"` here is equivalent to calling [`text_input_htmx`].
///
/// # Example
///
/// ```rust,ignore
/// async fn validate_email(
///     form: ChangesetForm<UserForm>,
///     SubmitFormField(token_field): SubmitFormField,
/// ) -> Markup {
///     text_input_htmx_with_token_field(
///         &form.changeset, "email", "Email", "/users/validate/email", &token_field,
///     )
/// }
/// ```
#[cfg(feature = "maud")]
#[must_use]
pub fn text_input_htmx_with_token_field<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    validate_url: &str,
    token_field: &str,
) -> maud::Markup {
    text_input_htmx_with(
        changeset,
        field,
        label,
        validate_url,
        token_field,
        &FieldOptions::new(),
    )
}

/// [`text_input_htmx_with_token_field`] with a hint and typed attributes.
///
/// See [`FieldOptions`]. The helper keeps its own `hx-post`, `hx-trigger`,
/// `hx-target`, `hx-swap`, `hx-include` and `hx-params`, and drops a
/// passthrough with one of these names.
#[cfg(feature = "maud")]
#[must_use]
pub fn text_input_htmx_with<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    validate_url: &str,
    token_field: &str,
    options: &FieldOptions<'_>,
) -> maud::Markup {
    let value = changeset.field_value(field).unwrap_or_default();
    let spec = FieldSpec {
        value: Some(&value),
        htmx: Some((validate_url, token_field)),
        ..FieldSpec::new(FieldKind::Text, field, label)
    };
    render_field(&spec, changeset.errors_for(field), options)
}

/// Like [`text_input_htmx`] but for a required field: adds `required` and
/// `aria-required="true"` on the `<input>`, exactly like
/// [`required_text_input`] does for the non-htmx variant.
///
/// Without this, a required field wired up with `text_input_htmx` has no
/// client-side "must fill this in" signal, and a server-side rule that
/// happens to permit an empty string (e.g. a max-only `length` rule) would
/// let a blank required field through silently.
///
/// Like [`text_input_htmx`], this helper hardcodes the **default** submit-token
/// field name in its `hx-params="not _submit_token"` filter. See
/// [`text_input_htmx`](text_input_htmx#custom-field_name-limitation) for the
/// custom `[security.submit_token].field_name` caveat. When you customize the
/// field name, use [`required_text_input_htmx_with_token_field`] (the proper
/// resolution) or add the validation route(s) to
/// `[security.submit_token].exempt_paths` (the alternative) for hand-written
/// live-validation forms.
///
/// [`required_text_input`]: super::basic_inputs::required_text_input
#[cfg(feature = "maud")]
#[must_use]
pub fn required_text_input_htmx<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    validate_url: &str,
) -> maud::Markup {
    required_text_input_htmx_with_token_field(
        changeset,
        field,
        label,
        validate_url,
        DEFAULT_SUBMIT_TOKEN_FIELD,
    )
}

/// Like [`required_text_input_htmx`] but excludes the caller-supplied
/// submit-token field name (`token_field`) from the inline-validation POST
/// instead of the hardcoded default `_submit_token`.
///
/// This is the required-field counterpart of
/// [`text_input_htmx_with_token_field`]; see that function for the full
/// rationale (issue #1843) and how to source the configured field name from the
/// [`SubmitFormField`](crate::security::SubmitFormField) extractor. Passing
/// `"_submit_token"` here is equivalent to calling [`required_text_input_htmx`].
#[cfg(feature = "maud")]
#[must_use]
pub fn required_text_input_htmx_with_token_field<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    validate_url: &str,
    token_field: &str,
) -> maud::Markup {
    text_input_htmx_with(
        changeset,
        field,
        label,
        validate_url,
        token_field,
        &FieldOptions::new().required(),
    )
}

/// Render a `<button type="submit">` with `label`.
#[cfg(feature = "maud")]
#[must_use]
pub fn submit_button(label: &str) -> maud::Markup {
    maud::html! {
        button type="submit" class="autumn-submit" { (label) }
    }
}

/// Render a labeled `<input type="password">` tied to a changeset field.
///
/// Like [`text_input`] but uses `type="password"` and never populates the
/// `value` attribute — browsers must not auto-fill passwords into the markup
/// and screen readers must not announce the value.
///
/// Wraps in `<div id="{field}-field">` for stable htmx targeting.
/// ARIA annotations (`aria-invalid`, `aria-describedby`, error block) behave
/// identically to [`text_input`].
///
/// Use [`password_input_with`] for the password options (issue #3412):
/// [`FieldOptions::current_password`], [`FieldOptions::new_password`],
/// [`FieldOptions::reveal`] and [`FieldOptions::strength_hint`].
#[cfg(feature = "maud")]
#[must_use]
pub fn password_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
) -> maud::Markup {
    password_input_with(changeset, field, label, &FieldOptions::new())
}

/// [`password_input`] for a required field. See [`required_text_input`].
///
/// [`required_text_input`]: super::basic_inputs::required_text_input
#[cfg(feature = "maud")]
#[must_use]
pub fn required_password_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
) -> maud::Markup {
    password_input_with(changeset, field, label, &FieldOptions::new().required())
}

/// [`password_input`] with a hint and typed attributes. See [`FieldOptions`].
/// The value is never rendered.
#[cfg(feature = "maud")]
#[must_use]
pub fn password_input_with<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    options: &FieldOptions<'_>,
) -> maud::Markup {
    let spec = FieldSpec::new(FieldKind::Password, field, label);
    render_field(&spec, changeset.errors_for(field), options)
}

/// Render a labeled one-time code field of 6 digits (issue #3412).
///
/// The field is one `<input type="text" autocomplete="one-time-code"
/// inputmode="numeric" pattern="[0-9]{6}">` over a row of `aria-hidden`
/// boxes. One real input keeps SMS autofill and paste working, and a screen
/// reader finds one field. `autumn-widgets.js` keeps only the digits of a
/// paste or an IME entry (full-width digits too), up to the length. Without
/// the script, `pattern` checks the code when the form is submitted.
///
/// The value is never rendered: a code is used one time. `maxlength` keeps
/// a page with no JS from showing more digits than boxes. The script
/// removes it, so the browser does not cut a paste. An `autocomplete`,
/// `inputmode`, `pattern` or `maxlength` option replaces the default. Use
/// [`otp_input_with`] for another length or for groups.
///
/// ```rust
/// use autumn_web::form::{Changeset, otp_input};
///
/// let changeset = Changeset::new(());
/// let html = otp_input(&changeset, "code", "Code").into_string();
/// assert!(html.contains(r#"autocomplete="one-time-code""#));
/// assert!(html.contains(r#"inputmode="numeric""#));
/// ```
#[cfg(feature = "maud")]
#[must_use]
pub fn otp_input<T: Serialize>(changeset: &Changeset<T>, field: &str, label: &str) -> maud::Markup {
    otp_input_with(
        changeset,
        field,
        label,
        OtpFormat::default(),
        &FieldOptions::new(),
    )
}

/// [`otp_input`] for a required field. See [`required_text_input`].
///
/// [`required_text_input`]: super::basic_inputs::required_text_input
#[cfg(feature = "maud")]
#[must_use]
pub fn required_otp_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
) -> maud::Markup {
    otp_input_with(
        changeset,
        field,
        label,
        OtpFormat::default(),
        &FieldOptions::new().required(),
    )
}

/// [`otp_input`] with a digit count, a group, a hint and typed attributes.
/// See [`OtpFormat`] and [`FieldOptions`].
#[cfg(feature = "maud")]
#[must_use]
pub fn otp_input_with<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    format: OtpFormat,
    options: &FieldOptions<'_>,
) -> maud::Markup {
    let spec = FieldSpec {
        otp: format,
        ..FieldSpec::new(FieldKind::Otp, field, label)
    };
    render_field(&spec, changeset.errors_for(field), options)
}

/// Render a labeled `<textarea>` tied to a changeset field.
///
/// The current field value is emitted as the textarea body (not a `value`
/// attribute). Wraps in `<div id="{field}-field">` for stable htmx targeting.
/// ARIA annotations behave identically to [`text_input`].
#[cfg(feature = "maud")]
#[must_use]
pub fn textarea_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
) -> maud::Markup {
    textarea_input_with(changeset, field, label, &FieldOptions::new())
}

/// [`textarea_input`] for a required field. See [`required_text_input`].
///
/// [`required_text_input`]: super::basic_inputs::required_text_input
#[cfg(feature = "maud")]
#[must_use]
pub fn required_textarea_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
) -> maud::Markup {
    textarea_input_with(changeset, field, label, &FieldOptions::new().required())
}

/// [`textarea_input`] with a hint and typed attributes. See [`FieldOptions`].
#[cfg(feature = "maud")]
#[must_use]
pub fn textarea_input_with<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    options: &FieldOptions<'_>,
) -> maud::Markup {
    let value = changeset.field_value(field).unwrap_or_default();
    let spec = FieldSpec {
        value: Some(&value),
        ..FieldSpec::new(FieldKind::Textarea, field, label)
    };
    render_field(&spec, changeset.errors_for(field), options)
}

/// Extract one field's value from a URL-encoded form body, without
/// deserializing the whole form.
///
/// # Why this exists
///
/// A fragment endpoint that only needs *one* field — a rich-text live preview,
/// say — is usually reached from an htmx `hx-include="closest form"`, which
/// posts **every** field on the page. Deserializing that into the form struct
/// to read one value couples the fragment to the validity of every *other*
/// field: on a freshly-opened "new" form, a required `i64` column arrives as
/// `count=`, the decoder fails on the empty string, and the fragment
/// renders nothing. The author would have to fill in every unrelated column
/// before the preview started working (PR #2157 review).
///
/// Reading the one field leniently avoids that entirely. It is the right tool
/// *only* when the endpoint genuinely needs a single raw value and performs no
/// validation — inline **validation** fragments still decode the whole form,
/// because checking a field against its `#[validate]` rules is exactly what
/// they are for.
///
/// Percent-escapes and `+`-as-space are decoded. The first occurrence of a
/// repeated key wins. This helper is lenient on purpose: [`ChangesetForm`]
/// rejects a repeated single-value key (422). A present-but-empty field
/// returns `Some("")`, not `None`, so a cleared editor previews as empty
/// rather than falling back to a stale value.
///
/// # Example
///
/// ```
/// use autumn_web::form::field_from_urlencoded;
///
/// let body = b"title=Hi&body=a+%2B+b&count=";
/// assert_eq!(field_from_urlencoded(body, "body").as_deref(), Some("a + b"));
/// assert_eq!(field_from_urlencoded(body, "missing"), None);
/// ```
///
/// [`ChangesetForm`]: super::changeset_form::ChangesetForm
#[must_use]
pub fn field_from_urlencoded(body: &[u8], field: &str) -> Option<String> {
    url::form_urlencoded::parse(body)
        .find(|(key, _)| key.as_ref() == field)
        .map(|(_, value)| value.into_owned())
}
