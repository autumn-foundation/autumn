//! Native inputs, choice groups and accessibility helpers.

#[cfg(feature = "maud")]
use autumn_ui::widgets::support::push_attr;
#[cfg(feature = "maud")]
use autumn_ui::widgets::support::write_escaped;
#[cfg(feature = "maud")]
use serde::Serialize;

#[cfg(feature = "maud")]
use super::changeset::Changeset;
#[cfg(feature = "maud")]
use super::custom_controls::{FieldContext, render_custom_field};
#[cfg(feature = "maud")]
use super::field_options::FieldOptions;
#[cfg(feature = "maud")]
use super::field_options::{FieldKind, FieldSpec, SelectChoices};
#[cfg(feature = "maud")]
use super::field_render::push_option_attrs;
#[cfg(feature = "maud")]
use super::field_render::render_field;
#[cfg(feature = "maud")]
use super::tags::fast_escape;

// ── Native input helpers (issue #3405) ──────────────────────────────

/// Render one single-value input of `kind` from `changeset[field]`.
#[cfg(feature = "maud")]
pub(super) fn native_input<T: Serialize>(
    kind: FieldKind,
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    options: &FieldOptions<'_>,
) -> maud::Markup {
    let value = changeset.field_value(field).unwrap_or_default();
    let spec = FieldSpec {
        value: Some(&value),
        ..FieldSpec::new(kind, field, label)
    };
    render_field(&spec, changeset.errors_for(field), options)
}

/// Render a switch: `<input type="checkbox" role="switch">` tied to a `bool`
/// field.
///
/// The binding is the same as [`checkbox_input`]. An unchecked switch posts
/// no key, so mark the field `#[serde(default)]`. A screen reader says "on"
/// or "off", not "checked".
///
/// [`checkbox_input`]: super::basic_inputs::checkbox_input
#[cfg(feature = "maud")]
#[must_use]
pub fn switch_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
) -> maud::Markup {
    switch_input_with(changeset, field, label, &FieldOptions::new())
}

/// [`switch_input`] for a switch the user must turn on.
#[cfg(feature = "maud")]
#[must_use]
pub fn required_switch_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
) -> maud::Markup {
    switch_input_with(changeset, field, label, &FieldOptions::new().required())
}

/// [`switch_input`] with a hint and typed attributes. See [`FieldOptions`].
#[cfg(feature = "maud")]
#[must_use]
pub fn switch_input_with<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    options: &FieldOptions<'_>,
) -> maud::Markup {
    let spec = FieldSpec {
        checked: changeset.field_value(field).as_deref() == Some("true"),
        ..FieldSpec::new(FieldKind::Switch, field, label)
    };
    render_field(&spec, changeset.errors_for(field), options)
}

/// Render a single-thumb slider: `<input type="range">`.
///
/// `step` sets the HTML `step` attribute (`None` keeps the browser default
/// of `1`). Set the bounds with [`FieldOptions::min`] and
/// [`FieldOptions::max`] (default `0` and `100`). A slider always has a
/// value, so it takes no `required` state.
#[cfg(feature = "maud")]
#[must_use]
pub fn range_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    step: Option<&str>,
) -> maud::Markup {
    range_input_with(changeset, field, label, step, &FieldOptions::new())
}

/// [`range_input`] with a hint and typed attributes. See [`FieldOptions`].
#[cfg(feature = "maud")]
#[must_use]
pub fn range_input_with<T: Serialize>(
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
        ..FieldSpec::new(FieldKind::Range, field, label)
    };
    render_field(&spec, changeset.errors_for(field), options)
}

/// Render a radio group: a `<fieldset>` with a `<legend>` and one
/// `<input type="radio">` for each `(value, label)` choice.
///
/// The radio whose value is the changeset value is `checked`. Each radio has
/// `id="{field}-{index}"`. The hint and error links go on the `<fieldset>`.
/// The native arrow keys move the selection.
#[cfg(feature = "maud")]
#[must_use]
pub fn radio_group<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    choices: &[(&str, &str)],
) -> maud::Markup {
    radio_group_with(changeset, field, label, choices, &FieldOptions::new())
}

/// [`radio_group`] for a field that needs a choice. Each radio gets
/// `required`, and the legend gets the marker.
#[cfg(feature = "maud")]
#[must_use]
pub fn required_radio_group<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    choices: &[(&str, &str)],
) -> maud::Markup {
    radio_group_with(
        changeset,
        field,
        label,
        choices,
        &FieldOptions::new().required(),
    )
}

/// [`radio_group`] with a hint and typed attributes. See [`FieldOptions`].
/// The passthrough goes on each radio.
#[cfg(feature = "maud")]
#[must_use]
pub fn radio_group_with<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    choices: &[(&str, &str)],
    options: &FieldOptions<'_>,
) -> maud::Markup {
    render_choice_group(
        ChoiceStyle::Radio,
        changeset,
        field,
        label,
        SelectChoices::Borrowed(choices),
        options,
    )
}

/// Render a checkbox group: a `<fieldset>` with a `<legend>` and one
/// `<input type="checkbox" name="{field}">` for each choice.
///
/// Bind it to a `Vec<T>` or `HashSet<T>` field with `#[serde(default)]`.
/// Each checked box posts one `{field}={value}` pair, and an empty group
/// posts no key. The boxes of [`Changeset::field_values`] are `checked`.
///
/// [`FieldOptions::required`] shows the marker only. `required` on a box
/// means "check this box", so no box gets it. Check for one or more values
/// on the server, for example with `#[validate(length(min = 1))]`.
#[cfg(feature = "maud")]
#[must_use]
pub fn checkbox_group<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    choices: &[(&str, &str)],
) -> maud::Markup {
    checkbox_group_with(changeset, field, label, choices, &FieldOptions::new())
}

/// [`checkbox_group`] with a hint and typed attributes. See
/// [`FieldOptions`]. The passthrough goes on each box.
#[cfg(feature = "maud")]
#[must_use]
pub fn checkbox_group_with<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    choices: &[(&str, &str)],
    options: &FieldOptions<'_>,
) -> maud::Markup {
    render_choice_group(
        ChoiceStyle::Checkbox,
        changeset,
        field,
        label,
        SelectChoices::Borrowed(choices),
        options,
    )
}

/// Render a segmented control: a [`radio_group`] that looks like a row of
/// buttons.
///
/// Each radio is visually hidden but stays in the tab order, so the native
/// arrow keys move the selection. The `<label>` next to it is the visible
/// segment.
#[cfg(feature = "maud")]
#[must_use]
pub fn segmented_control<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    choices: &[(&str, &str)],
) -> maud::Markup {
    segmented_control_with(changeset, field, label, choices, &FieldOptions::new())
}

/// [`segmented_control`] for a field that needs a choice. See
/// [`required_radio_group`].
#[cfg(feature = "maud")]
#[must_use]
pub fn required_segmented_control<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    choices: &[(&str, &str)],
) -> maud::Markup {
    segmented_control_with(
        changeset,
        field,
        label,
        choices,
        &FieldOptions::new().required(),
    )
}

/// [`segmented_control`] with a hint and typed attributes. See
/// [`FieldOptions`].
#[cfg(feature = "maud")]
#[must_use]
pub fn segmented_control_with<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    choices: &[(&str, &str)],
    options: &FieldOptions<'_>,
) -> maud::Markup {
    render_choice_group(
        ChoiceStyle::Segmented,
        changeset,
        field,
        label,
        SelectChoices::Borrowed(choices),
        options,
    )
}

/// Write the single-value input helpers: the plain helper, the `required_`
/// helper and the `_with` helper for one input type.
#[cfg(feature = "maud")]
macro_rules! native_input_helpers {
    ($(
        $kind:ident, $html:literal, $plain:ident, $required:ident, $with:ident, $what:literal;
    )*) => {$(
        #[doc = concat!("Render a labeled `<input type=\"", $html, "\">` tied to a changeset field.")]
        ///
        #[doc = concat!($what, ". The wrapper, label, hint and errors are the same as [`text_input`].")]
        ///
        /// [`text_input`]: super::text_inputs::text_input
        #[cfg(feature = "maud")]
        #[must_use]
        pub fn $plain<T: Serialize>(
            changeset: &Changeset<T>,
            field: &str,
            label: &str,
        ) -> maud::Markup {
            $with(changeset, field, label, &FieldOptions::new())
        }

        #[doc = concat!("[`", stringify!($plain), "`] for a required field. See [`required_text_input`].")]
        ///
        /// [`required_text_input`]: super::basic_inputs::required_text_input
        #[cfg(feature = "maud")]
        #[must_use]
        pub fn $required<T: Serialize>(
            changeset: &Changeset<T>,
            field: &str,
            label: &str,
        ) -> maud::Markup {
            $with(changeset, field, label, &FieldOptions::new().required())
        }

        #[doc = concat!("[`", stringify!($plain), "`] with a hint and typed attributes. See [`FieldOptions`].")]
        #[cfg(feature = "maud")]
        #[must_use]
        pub fn $with<T: Serialize>(
            changeset: &Changeset<T>,
            field: &str,
            label: &str,
            options: &FieldOptions<'_>,
        ) -> maud::Markup {
            native_input(FieldKind::$kind, changeset, field, label, options)
        }
    )*};
}

#[cfg(feature = "maud")]
native_input_helpers! {
    Email, "email", email_input, required_email_input, email_input_with,
        "The browser checks the address shape. Check it on the server too";
    Tel, "tel", tel_input, required_tel_input, tel_input_with,
        "For a phone number. The browser does not check the format";
    Url, "url", url_input, required_url_input, url_input_with,
        "For an absolute URL. The browser checks the URL shape";
}

/// Render a labeled `<input type="time">` tied to a changeset field.
///
/// The value is normalized for the browser: `HH:MM`, or `HH:MM:SS` when the
/// seconds are not zero, or `HH:MM:SS.sss` when there is a fraction. With
/// seconds the input gets `step="1"`, and with a fraction `step="0.001"`, so
/// the browser accepts the value. The browser posts `HH:MM` (or `HH:MM:SS`
/// when the input shows seconds). A `civil::Time` field reads both.
#[cfg(feature = "maud")]
#[must_use]
pub fn time_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
) -> maud::Markup {
    time_input_with(changeset, field, label, &FieldOptions::new())
}

/// [`time_input`] for a required field. See [`required_text_input`].
///
/// [`required_text_input`]: super::basic_inputs::required_text_input
#[cfg(feature = "maud")]
#[must_use]
pub fn required_time_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
) -> maud::Markup {
    time_input_with(changeset, field, label, &FieldOptions::new().required())
}

/// [`time_input`] with a hint and typed attributes. See [`FieldOptions`].
#[cfg(feature = "maud")]
#[must_use]
pub fn time_input_with<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    options: &FieldOptions<'_>,
) -> maud::Markup {
    let raw = changeset.field_value(field).unwrap_or_default();
    let (value, step) = normalize_time_value(&raw);
    let spec = FieldSpec {
        value: Some(&value),
        step,
        ..FieldSpec::new(FieldKind::Time, field, label)
    };
    render_field(&spec, changeset.errors_for(field), options)
}

/// Render a labeled `<input type="month">` tied to a changeset field.
///
/// The value is normalized to `YYYY-MM`, also from a date or a datetime. The
/// browser posts `YYYY-MM`, so bind the control to a `String` field.
#[cfg(feature = "maud")]
#[must_use]
pub fn month_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
) -> maud::Markup {
    month_input_with(changeset, field, label, &FieldOptions::new())
}

/// [`month_input`] for a required field. See [`required_text_input`].
///
/// [`required_text_input`]: super::basic_inputs::required_text_input
#[cfg(feature = "maud")]
#[must_use]
pub fn required_month_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
) -> maud::Markup {
    month_input_with(changeset, field, label, &FieldOptions::new().required())
}

/// [`month_input`] with a hint and typed attributes. See [`FieldOptions`].
#[cfg(feature = "maud")]
#[must_use]
pub fn month_input_with<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    options: &FieldOptions<'_>,
) -> maud::Markup {
    let value = normalize_month_value(&changeset.field_value(field).unwrap_or_default());
    let spec = FieldSpec {
        value: Some(&value),
        ..FieldSpec::new(FieldKind::Month, field, label)
    };
    render_field(&spec, changeset.errors_for(field), options)
}

/// Render a labeled `<input type="color">` tied to a `String` field.
///
/// The browser posts a lowercase `#rrggbb`. A `#rrggbb` or `#rgb` value is
/// shown in that form. Any other value (also `None`) is not rendered, so the
/// browser shows and posts `#000000`. A color input always has a value, so it
/// takes no `required` state, and it cannot post "no color": use a text input
/// for an optional color.
#[cfg(feature = "maud")]
#[must_use]
pub fn color_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
) -> maud::Markup {
    color_input_with(changeset, field, label, &FieldOptions::new())
}

/// [`color_input`] with a hint and typed attributes. See [`FieldOptions`].
#[cfg(feature = "maud")]
#[must_use]
pub fn color_input_with<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    options: &FieldOptions<'_>,
) -> maud::Markup {
    let value = changeset
        .field_value(field)
        .and_then(|raw| normalize_color_value(&raw));
    let spec = FieldSpec {
        value: value.as_deref(),
        ..FieldSpec::new(FieldKind::Color, field, label)
    };
    render_field(&spec, changeset.errors_for(field), options)
}

/// Render `<input type="hidden">` tied to a changeset field.
///
/// It has no label, no wrapper and no error block. Show the errors of a
/// hidden field with [`crate::widgets::error_summary`].
#[cfg(feature = "maud")]
#[must_use]
pub fn hidden_input<T: Serialize>(changeset: &Changeset<T>, field: &str) -> maud::Markup {
    hidden_input_with(changeset, field, &FieldOptions::new())
}

/// [`hidden_input`] with the `data-*` and `hx-*` passthrough and
/// `disabled`. It ignores the hint, `required` and the other typed options.
#[cfg(feature = "maud")]
#[must_use]
pub fn hidden_input_with<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    options: &FieldOptions<'_>,
) -> maud::Markup {
    let value = changeset.field_value(field).unwrap_or_default();
    render_hidden(field, &value, options)
}

/// Write `<input type="hidden" id name value>` and the passthrough.
#[cfg(feature = "maud")]
pub(super) fn render_hidden(field: &str, value: &str, options: &FieldOptions<'_>) -> maud::Markup {
    let field_html = fast_escape(field);
    let mut out = String::with_capacity(
        60usize
            .saturating_add(field_html.len().saturating_mul(2))
            .saturating_add(value.len()),
    );
    out.push_str(r#"<input type="hidden" id=""#);
    out.push_str(&field_html);
    out.push_str(r#"" name=""#);
    out.push_str(&field_html);
    out.push('"');
    push_attr(&mut out, "value", value);
    push_option_attrs(&mut out, Some(FieldKind::Hidden), options, &[]);
    out.push('>');
    maud::PreEscaped(out)
}

/// How a choice group looks.
#[cfg(feature = "maud")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ChoiceStyle {
    Radio,
    Checkbox,
    Segmented,
}

/// Render a radio group, a checkbox group or a segmented control in the
/// grouped wrapper (`<fieldset>`, `<legend>`, hint, errors).
#[cfg(feature = "maud")]
pub(super) fn render_choice_group<T: Serialize>(
    style: ChoiceStyle,
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    choices: SelectChoices<'_>,
    options: &FieldOptions<'_>,
) -> maud::Markup {
    // A missing value is `""`, as in `select_input`, so a `("", "None")`
    // choice is checked.
    let selected: Vec<String> = if style == ChoiceStyle::Checkbox {
        changeset.field_values(field)
    } else {
        vec![changeset.field_value(field).unwrap_or_default()]
    };
    let context = FieldContext {
        field,
        label,
        value: None,
        values: &selected,
        errors: changeset.errors_for(field),
        options,
        grouped: true,
    };
    let mut items = String::new();
    push_choice_items(&mut items, style, &context, choices);
    render_custom_field(&context, &maud::PreEscaped(items))
}

/// Append the inputs of a choice group.
///
/// The first item gets `id="{field}"`, so an error summary link `#{field}`
/// moves focus to the group. Item `index` 1 and up gets
/// `id="{field}-{index}"` (see `verification/choice_item_id.rs`). The proof
/// takes a `field` with no `-`, as a Rust field name is.
#[cfg(feature = "maud")]
pub(super) fn push_choice_items(
    out: &mut String,
    style: ChoiceStyle,
    context: &FieldContext<'_>,
    choices: SelectChoices<'_>,
) {
    let field_html = fast_escape(context.field);
    let (container, item_open, item_close, input_class, label_class) = match style {
        ChoiceStyle::Radio | ChoiceStyle::Checkbox => (
            "autumn-choices",
            r#"<div class="autumn-choice">"#,
            "</div>",
            "autumn-choice__input",
            "autumn-choice__label",
        ),
        ChoiceStyle::Segmented => (
            "autumn-segmented",
            "",
            "",
            "autumn-segmented__input",
            "autumn-segmented__option",
        ),
    };
    let input_type = if style == ChoiceStyle::Checkbox {
        "checkbox"
    } else {
        "radio"
    };
    // `required` on a box means "check this box", so a checkbox group never
    // writes it. A radio group writes it on each radio.
    let required = context.is_required() && style != ChoiceStyle::Checkbox;
    out.push_str(r#"<div class=""#);
    out.push_str(container);
    out.push_str(r#"">"#);
    let mut push_item = |index: usize, value: &str, label: &str| {
        let mut id = String::with_capacity(field_html.len().saturating_add(4));
        id.push_str(&field_html);
        if index > 0 {
            id.push('-');
            id.push_str(&index.to_string());
        }
        out.push_str(item_open);
        out.push_str(r#"<input type=""#);
        out.push_str(input_type);
        out.push_str(r#"" id=""#);
        out.push_str(&id);
        out.push_str(r#"" name=""#);
        out.push_str(&field_html);
        out.push('"');
        push_attr(out, "value", value);
        if context.values.iter().any(|v| v == value) {
            out.push_str(" checked");
        }
        if required {
            out.push_str(" required");
        }
        out.push_str(r#" class=""#);
        out.push_str(input_class);
        out.push('"');
        if context.is_invalid() {
            out.push_str(r#" aria-invalid="true""#);
        }
        push_option_attrs(out, Some(FieldKind::Checkbox), context.options, &[]);
        out.push_str(r#"><label for=""#);
        out.push_str(&id);
        out.push_str(r#"" class=""#);
        out.push_str(label_class);
        out.push_str(r#"">"#);
        write_escaped(label, out);
        out.push_str("</label>");
        out.push_str(item_close);
    };
    let mut index = 0;
    choices.for_each(|value, label| {
        push_item(index, value, label);
        index = index.saturating_add(1);
    });
    out.push_str("</div>");
}

/// Normalize a stored time for `<input type="time">`.
///
/// `HH:MM:00` becomes `HH:MM`. Other seconds stay, with `step="1"`. A
/// fraction keeps at most 3 digits (the HTML limit), with `step="0.001"`.
/// Any other shape stays as it is.
#[cfg(feature = "maud")]
pub(super) fn normalize_time_value(raw: &str) -> (String, Option<&'static str>) {
    let digits = |range: std::ops::Range<usize>| {
        raw.get(range)
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
    };
    let colon = |at: usize| raw.as_bytes().get(at) == Some(&b':');
    let (Some(hh_mm), true, true, true) = (raw.get(0..5), digits(0..2), colon(2), digits(3..5))
    else {
        return (raw.to_owned(), None);
    };
    let rest = raw.get(5..).unwrap_or_default();
    if rest.is_empty() {
        return (raw.to_owned(), None);
    }
    let (Some(seconds), true, true) = (raw.get(6..8), colon(5), digits(6..8)) else {
        return (raw.to_owned(), None);
    };
    let tail = raw.get(8..).unwrap_or_default();
    let fraction = match tail.strip_prefix('.') {
        None if tail.is_empty() => "",
        Some(f) if !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()) => {
            f.get(..3).unwrap_or(f).trim_end_matches('0')
        }
        _ => return (raw.to_owned(), None),
    };
    if fraction.is_empty() {
        if seconds == "00" {
            (hh_mm.to_owned(), None)
        } else {
            (format!("{hh_mm}:{seconds}"), Some("1"))
        }
    } else {
        (format!("{hh_mm}:{seconds}.{fraction}"), Some("0.001"))
    }
}

/// Normalize a stored value to `YYYY-MM` for `<input type="month">`. A date
/// or a datetime keeps its year and month. Any other shape stays as it is.
#[cfg(feature = "maud")]
pub(super) fn normalize_month_value(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let is_digit = |at: usize| bytes.get(at).is_some_and(u8::is_ascii_digit);
    let shape = (0..4).all(is_digit)
        && bytes.get(4) == Some(&b'-')
        && is_digit(5)
        && is_digit(6)
        && matches!(bytes.get(7), None | Some(b'-'));
    match raw.get(..7) {
        Some(month) if shape => month.to_owned(),
        _ => raw.to_owned(),
    }
}

/// A valid `#rrggbb` (or `#rgb`, expanded) in lowercase, or `None`.
#[cfg(feature = "maud")]
pub(super) fn normalize_color_value(raw: &str) -> Option<String> {
    let hex = raw.strip_prefix('#')?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        6 => Some(raw.to_ascii_lowercase()),
        3 => {
            let mut out = String::with_capacity(7);
            out.push('#');
            for c in hex.chars().map(|c| c.to_ascii_lowercase()) {
                out.push(c);
                out.push(c);
            }
            Some(out)
        }
        _ => None,
    }
}

/// Render an ARIA live region for htmx swap announcements.
///
/// Emits `<div id="…" role="status" aria-live="polite" aria-atomic="true">`.
/// Place this element in your page layout and update its content via
/// `hx-swap-oob` to announce htmx-driven changes to screen readers without
/// moving keyboard focus.
///
/// # Example
///
/// ```rust,ignore
/// // In your page layout:
/// (aria_live_region("htmx-status", ""))
///
/// // In an htmx response fragment (announces to screen readers):
/// div id="htmx-status" role="status" aria-live="polite" aria-atomic="true"
///     hx-swap-oob="true" {
///     "Post submitted successfully"
/// }
/// ```
#[cfg(feature = "maud")]
#[must_use]
pub fn aria_live_region(id: &str, message: &str) -> maud::Markup {
    maud::html! {
        div id=(id) role="status" aria-live="polite" aria-atomic="true" {
            (message)
        }
    }
}

/// Render a visually-hidden skip-to-content link that becomes visible on focus.
///
/// Place this as the **first element inside `<body>`** so keyboard users can
/// bypass repeated navigation and jump directly to main content.
///
/// The link carries the `skip-link` CSS class; pair it with the bundled
/// Tailwind config's `skip-link` utility or add your own:
///
/// ```css
/// .skip-link { position: absolute; top: -9999px; }
/// .skip-link:focus { position: static; }
/// ```
#[cfg(feature = "maud")]
#[must_use]
pub fn skip_link(target: &str, label: &str) -> maud::Markup {
    maud::html! {
        a href=(target) class="skip-link" { (label) }
    }
}
