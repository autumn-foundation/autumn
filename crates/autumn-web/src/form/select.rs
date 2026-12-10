//! Select inputs.

#[cfg(feature = "maud")]
use serde::Serialize;

#[cfg(feature = "maud")]
use super::changeset::Changeset;
#[cfg(feature = "maud")]
use super::field_options::FieldOptions;
#[cfg(feature = "maud")]
use super::field_options::{FieldKind, FieldSpec, SelectChoices, SelectGroups};
#[cfg(feature = "maud")]
use super::field_render::render_field;
#[cfg(feature = "maud")]
use super::field_render::select_values;

/// Render a labeled `<select>` tied to a closed-set changeset field, with
/// `options` given as `(value, label)` pairs.
///
/// It marks the first option whose `value` is the field value (from
/// [`Changeset::field_value`]). For `<optgroup>` elements, use
/// [`grouped_select_input`]. For more than one value, set
/// [`FieldOptions::multiple`]. For the opt-in style, set
/// [`FieldOptions::styled_select`]. This is the
/// control the enum ([#1030]) and references ([#1026]) field types render
/// once those field kinds ship — this slice ships the widget, not the DSL
/// tokens that will target it.
/// Wraps in `<div id="{field}-field">` for stable htmx targeting. ARIA
/// annotations behave identically to [`text_input`].
///
/// [#1030]: https://github.com/autumn-foundation/autumn/issues/1030
/// [#1026]: https://github.com/autumn-foundation/autumn/issues/1026
///
/// [`text_input`]: super::text_inputs::text_input
#[cfg(feature = "maud")]
#[must_use]
pub fn select_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    options: &[(&str, &str)],
) -> maud::Markup {
    select_input_with(changeset, field, label, options, &FieldOptions::new())
}

/// [`select_input`] with a hint and typed attributes. See [`FieldOptions`].
#[cfg(feature = "maud")]
#[must_use]
pub fn select_input_with<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    choices: &[(&str, &str)],
    options: &FieldOptions<'_>,
) -> maud::Markup {
    render_select(
        changeset,
        field,
        label,
        SelectChoices::Borrowed(choices),
        SelectGroups::None,
        options,
    )
}

/// Render a select of `field`, marked from [`select_values`].
#[cfg(feature = "maud")]
pub(super) fn render_select<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    choices: SelectChoices<'_>,
    groups: SelectGroups<'_>,
    options: &FieldOptions<'_>,
) -> maud::Markup {
    let selected = select_values(changeset, field, options);
    let spec = FieldSpec {
        selected: &selected,
        choices,
        groups,
        ..FieldSpec::new(FieldKind::Select, field, label)
    };
    render_field(&spec, changeset.errors_for(field), options)
}

/// Render a labeled `<select>` for a required closed-set field.
///
/// Identical to [`select_input`] but adds `aria-required="true"` and the HTML
/// `required` attribute — combined with a blank placeholder option (an empty
/// `value=""`), this blocks submission until the user picks a real option,
/// giving both AT users and browser-native validation the required-field
/// signal without relying solely on color.
#[cfg(feature = "maud")]
#[must_use]
pub fn required_select_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    options: &[(&str, &str)],
) -> maud::Markup {
    select_input_with(
        changeset,
        field,
        label,
        options,
        &FieldOptions::new().required(),
    )
}

/// Render a labeled `<select>` with `<optgroup>` elements (issue #3409).
///
/// `choices` are top-level options before the groups, for example a blank
/// `("", "Choose…")`. Pass `&[]` for none. Each `(label, options)` group is
/// one `<optgroup label>`. It marks the value as [`select_input`] does. Use
/// [`grouped_select_input_with`] with [`FieldOptions::multiple`] for a
/// multiple select.
///
/// ```rust
/// use autumn_web::form::{Changeset, grouped_select_input};
///
/// let changeset = Changeset::new(serde_json::json!({ "city": "lyon" }));
/// let html = grouped_select_input(
///     &changeset,
///     "city",
///     "City",
///     &[("", "Choose a city")],
///     &[("France", &[("paris", "Paris"), ("lyon", "Lyon")])],
/// )
/// .into_string();
///
/// assert!(html.contains(r#"<optgroup label="France">"#));
/// assert!(html.contains(r#"<option value="lyon" selected>Lyon</option>"#));
/// ```
#[cfg(feature = "maud")]
#[must_use]
pub fn grouped_select_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    choices: &[(&str, &str)],
    groups: &[(&str, &[(&str, &str)])],
) -> maud::Markup {
    grouped_select_input_with(
        changeset,
        field,
        label,
        choices,
        groups,
        &FieldOptions::new(),
    )
}

/// [`grouped_select_input`] with a hint and typed attributes. See
/// [`FieldOptions`].
#[cfg(feature = "maud")]
#[must_use]
pub fn grouped_select_input_with<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    choices: &[(&str, &str)],
    groups: &[(&str, &[(&str, &str)])],
    options: &FieldOptions<'_>,
) -> maud::Markup {
    render_select(
        changeset,
        field,
        label,
        SelectChoices::Borrowed(choices),
        SelectGroups::Borrowed(groups),
        options,
    )
}

/// [`grouped_select_input`] for a required field. See
/// [`required_select_input`].
#[cfg(feature = "maud")]
#[must_use]
pub fn required_grouped_select_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    choices: &[(&str, &str)],
    groups: &[(&str, &[(&str, &str)])],
) -> maud::Markup {
    grouped_select_input_with(
        changeset,
        field,
        label,
        choices,
        groups,
        &FieldOptions::new().required(),
    )
}
