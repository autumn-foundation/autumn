//! Required text, checkbox and number inputs.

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
use super::text_inputs::text_input_with;

/// Render a labeled `<input type="text">` for a required field.
///
/// Identical to [`text_input`] but adds `aria-required="true"` and the HTML
/// `required` attribute, giving both AT users and browser-native validation
/// the required-field signal without relying solely on color.
/// Wraps in `<div id="{field}-field">` for stable htmx targeting.
///
/// [`text_input`]: super::text_inputs::text_input
#[cfg(feature = "maud")]
#[must_use]
pub fn required_text_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
) -> maud::Markup {
    text_input_with(changeset, field, label, &FieldOptions::new().required())
}

/// Render a labeled `<input type="checkbox">` tied to a `bool` changeset field.
///
/// # Required: `#[serde(default)]` on the target field
///
/// HTML checkboxes are omitted from submitted form data entirely when
/// unchecked — there is no way to distinguish "unchecked" from "field not
/// present" on the wire. **Do not** pair this with a hidden `<input
/// type="hidden" value="false">` sibling sharing the same `name`: a checked
/// box then submits the key *twice* (`field=false` from the hidden input,
/// `field=true` from the checkbox). A `bool` field takes one value, so axum's
/// `Form` rejects that body (400) and [`ChangesetForm`] rejects it (422)
/// instead of taking the last value — every checked submission would fail.
///
/// Instead, mark the target `bool` field `#[serde(default)]` so a missing
/// key decodes as `false`:
///
/// ```rust,ignore
/// #[derive(serde::Deserialize)]
/// struct PostForm {
///     #[serde(default)]
///     published: bool,
/// }
/// ```
///
/// For a nullable `Option<bool>` field where `None` is a meaningful third
/// state (distinct from `Some(false)`), a checkbox cannot represent it
/// losslessly — use [`select_input`] with three options instead.
///
/// The `checked` attribute reflects the changeset's current value via
/// [`Changeset::field_value`], which serializes `bool` as `"true"`/`"false"`.
/// Wraps in `<div id="{field}-field">` for stable htmx targeting. ARIA
/// annotations behave identically to [`text_input`].
///
/// [`ChangesetForm`]: super::changeset_form::ChangesetForm
/// [`select_input`]: super::select::select_input
/// [`text_input`]: super::text_inputs::text_input
#[cfg(feature = "maud")]
#[must_use]
pub fn checkbox_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
) -> maud::Markup {
    checkbox_input_with(changeset, field, label, &FieldOptions::new())
}

/// [`checkbox_input`] for a box the user must check (for example "I accept
/// the terms"). See [`required_text_input`].
#[cfg(feature = "maud")]
#[must_use]
pub fn required_checkbox_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
) -> maud::Markup {
    checkbox_input_with(changeset, field, label, &FieldOptions::new().required())
}

/// [`checkbox_input`] with a hint and typed attributes. See [`FieldOptions`].
#[cfg(feature = "maud")]
#[must_use]
pub fn checkbox_input_with<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    options: &FieldOptions<'_>,
) -> maud::Markup {
    let spec = FieldSpec {
        checked: changeset.field_value(field).as_deref() == Some("true"),
        ..FieldSpec::new(FieldKind::Checkbox, field, label)
    };
    render_field(&spec, changeset.errors_for(field), options)
}

/// Render a labeled `<input type="number">` tied to a numeric changeset field
/// (`i32`, `i64`, `f32`, `f64`).
///
/// `step` sets the HTML `step` attribute — pass `Some("1")` for integer
/// fields, `Some("0.01")` or `Some("any")` for floating-point fields, or
/// `None` to leave the browser default (`step="1"`, whole numbers only).
/// Wraps in `<div id="{field}-field">` for stable htmx targeting. ARIA
/// annotations behave identically to [`text_input`].
///
/// [`text_input`]: super::text_inputs::text_input
#[cfg(feature = "maud")]
#[must_use]
pub fn number_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    step: Option<&str>,
) -> maud::Markup {
    number_input_with(changeset, field, label, step, &FieldOptions::new())
}

/// [`number_input`] with a hint and typed attributes. See [`FieldOptions`].
#[cfg(feature = "maud")]
#[must_use]
pub fn number_input_with<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    step: Option<&str>,
    options: &FieldOptions<'_>,
) -> maud::Markup {
    let value = changeset.field_value(field).unwrap_or_default();
    let spec = FieldSpec {
        value: Some(&value),
        step,
        ..FieldSpec::new(FieldKind::Number, field, label)
    };
    render_field(&spec, changeset.errors_for(field), options)
}

/// Render a labeled `<input type="number">` for a required numeric field.
///
/// Identical to [`number_input`] but adds `aria-required="true"` and the HTML
/// `required` attribute, giving both AT users and browser-native validation
/// the required-field signal without relying solely on color.
#[cfg(feature = "maud")]
#[must_use]
pub fn required_number_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    step: Option<&str>,
) -> maud::Markup {
    number_input_with(
        changeset,
        field,
        label,
        step,
        &FieldOptions::new().required(),
    )
}
