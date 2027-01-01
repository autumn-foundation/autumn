//! Field wrapper rendering.

#[cfg(feature = "maud")]
use autumn_ui::widgets::support::push_attr;
#[cfg(feature = "maud")]
use autumn_ui::widgets::support::write_escaped;
#[cfg(feature = "maud")]
use serde::Serialize;
#[cfg(feature = "maud")]
use std::borrow::Cow;

#[cfg(feature = "maud")]
use super::changeset::Changeset;
#[cfg(feature = "maud")]
use super::field_options::FieldOptions;
#[cfg(feature = "maud")]
use super::field_options::{FieldKind, FieldSpec, HTMX_OWNED};
#[cfg(feature = "maud")]
use super::form_for::OtpFormat;
#[cfg(feature = "maud")]
use super::tags::fast_escape;

/// The required marker. `aria-hidden` stops a second "required" from a
/// screen reader: `aria-required` already gives the state.
#[cfg(feature = "maud")]
pub(super) const REQUIRED_MARKER: &str =
    r#"<span class="autumn-field__required" aria-hidden="true">*</span>"#;

/// Append the `<label>` (with the required marker when `required`).
#[cfg(feature = "maud")]
pub(super) fn push_label(out: &mut String, field_html: &str, label: &str, required: bool) {
    out.push_str(r#"<label for=""#);
    out.push_str(field_html);
    out.push_str(r#"" class="autumn-field__label">"#);
    write_escaped(label, out);
    if required {
        out.push_str(REQUIRED_MARKER);
    }
    out.push_str("</label>");
}

/// Append the typed options and the `data-*`/`hx-*` passthrough. `reserved`
/// lists the `hx-*` names the helper already set.
#[cfg(feature = "maud")]
pub(super) fn push_option_attrs(
    out: &mut String,
    kind: Option<FieldKind>,
    opts: &FieldOptions<'_>,
    reserved: &[&str],
) {
    // `None` is a custom control: it gets each option the app set.
    let takes = |accepts: fn(FieldKind) -> bool| kind.is_none_or(accepts);
    let typed = [
        (
            "placeholder",
            opts.placeholder.as_deref(),
            takes(FieldKind::takes_placeholder),
        ),
        (
            "autocomplete",
            opts.autocomplete.as_deref(),
            takes(FieldKind::takes_autocomplete),
        ),
        (
            "inputmode",
            opts.inputmode.as_deref(),
            takes(FieldKind::takes_text_entry),
        ),
        (
            "pattern",
            opts.pattern.as_deref(),
            takes(FieldKind::takes_pattern),
        ),
        ("min", opts.min.as_deref(), takes(FieldKind::takes_range)),
        ("max", opts.max.as_deref(), takes(FieldKind::takes_range)),
    ];
    for (name, value, accepted) in typed {
        if accepted && let Some(value) = value {
            push_attr(out, name, value);
        }
    }
    let lengths = [
        (
            "minlength",
            opts.minlength,
            takes(FieldKind::takes_minlength),
        ),
        ("maxlength", opts.maxlength, takes(FieldKind::takes_length)),
    ];
    for (name, value, accepted) in lengths {
        if accepted && let Some(value) = value {
            push_attr(out, name, &value.to_string());
        }
    }
    if opts.disabled {
        out.push_str(" disabled");
    }
    if opts.readonly && takes(FieldKind::takes_readonly) {
        out.push_str(" readonly");
    }
    for (prefix, name, value) in &opts.extra {
        if *prefix == "hx-" && reserved.contains(&name.as_ref()) {
            continue;
        }
        out.push(' ');
        out.push_str(prefix);
        out.push_str(name);
        out.push_str("=\"");
        write_escaped(value, out);
        out.push('"');
    }
}

/// Append `<p id="{field}-hint">`.
#[cfg(feature = "maud")]
pub(super) fn push_hint(out: &mut String, field_html: &str, hint: &str) {
    out.push_str(r#"<p id=""#);
    out.push_str(field_html);
    out.push_str(r#"-hint" class="autumn-field__hint">"#);
    write_escaped(hint, out);
    out.push_str("</p>");
}

/// Append the `role="alert"` error block.
#[cfg(feature = "maud")]
pub(super) fn push_errors(out: &mut String, field_html: &str, errors: &[String]) {
    out.push_str(r#"<div id=""#);
    out.push_str(field_html);
    out.push_str(r#"-error" role="alert" class="autumn-field__errors">"#);
    for error in errors {
        out.push_str(r#"<p class="autumn-field__error">"#);
        write_escaped(error, out);
        out.push_str("</p>");
    }
    out.push_str("</div>");
}

/// The `aria-describedby` value: `{field}{suffix}` for each part that is on,
/// in order, with a space between. `None` when no part is on.
#[cfg(feature = "maud")]
pub(super) fn described_by_parts(field_html: &str, parts: &[(bool, &str)]) -> Option<String> {
    let on = parts.iter().filter(|(on, _)| *on);
    let len: usize = on
        .clone()
        .map(|(_, suffix)| {
            field_html
                .len()
                .saturating_add(suffix.len())
                .saturating_add(1)
        })
        .sum();
    if len == 0 {
        return None;
    }
    let mut ids = String::with_capacity(len);
    for (_, suffix) in on {
        if !ids.is_empty() {
            ids.push(' ');
        }
        ids.push_str(field_html);
        ids.push_str(suffix);
    }
    Some(ids)
}

/// Append the OTP attributes: `autocomplete`, `inputmode`, `pattern` and
/// `maxlength` (an option that the app sets replaces each default), then the
/// runtime hooks.
#[cfg(feature = "maud")]
pub(super) fn push_otp_attrs(out: &mut String, format: OtpFormat, opts: &FieldOptions<'_>) {
    let digits = format.digit_count().to_string();
    let pattern = format!("[0-9]{{{digits}}}");
    push_attr(
        out,
        "autocomplete",
        opts.autocomplete.as_deref().unwrap_or("one-time-code"),
    );
    push_attr(
        out,
        "inputmode",
        opts.inputmode.as_deref().unwrap_or("numeric"),
    );
    push_attr(out, "pattern", opts.pattern.as_deref().unwrap_or(&pattern));
    let maxlength = opts.maxlength.map(|n| n.to_string());
    push_attr(out, "maxlength", maxlength.as_deref().unwrap_or(&digits));
    out.push_str(r#" data-autumn-otp=""#);
    out.push_str(&digits);
    out.push('"');
    if let Some(group) = format.group_size() {
        out.push_str(r#" data-autumn-otp-group=""#);
        out.push_str(&group.to_string());
        out.push('"');
    }
}

/// Append the `aria-hidden` boxes, then close the `.autumn-otp` wrapper. A
/// separator sits after each full group that a digit follows.
#[cfg(feature = "maud")]
pub(super) fn push_otp_cells(out: &mut String, format: OtpFormat) {
    out.push_str(r#"<span class="autumn-otp__cells" aria-hidden="true">"#);
    let group = format.group_size().unwrap_or(0);
    for digit in 1..=format.digit_count() {
        out.push_str(r#"<span class="autumn-otp__cell"></span>"#);
        if digit.checked_rem(group) == Some(0) && digit < format.digit_count() {
            out.push_str(r#"<span class="autumn-otp__sep"></span>"#);
        }
    }
    out.push_str("</span></div>");
}

/// Append the reveal toggle, then close the `.autumn-password` wrapper.
#[cfg(feature = "maud")]
pub(super) fn push_reveal_button(out: &mut String, field_html: &str, label: &str, disabled: bool) {
    out.push_str(r#"<button type="button" class="autumn-password__reveal" aria-controls=""#);
    out.push_str(field_html);
    out.push_str(r#"" aria-pressed="false" data-autumn-reveal hidden"#);
    if disabled {
        out.push_str(" disabled");
    }
    out.push('>');
    write_escaped(label, out);
    out.push_str("</button></div>");
}

/// Append the empty strength live region. The runtime reads the labels
/// from `data-autumn-strength`, a JSON array.
#[cfg(feature = "maud")]
pub(super) fn push_strength(out: &mut String, field_html: &str, labels: &[Cow<'_, str>; 4]) {
    out.push_str(r#"<p id=""#);
    out.push_str(field_html);
    out.push_str(r#"-strength" class="autumn-field__strength" aria-live="polite""#);
    let json = serde_json::to_string(labels).unwrap_or_else(|_| "[]".to_owned());
    push_attr(out, "data-autumn-strength", &json);
    out.push_str("></p>");
}

/// Render one field: wrapper, label, hint, control and errors.
///
/// Every changeset helper, every [`FieldControl`] arm of [`form_for`] and the
/// nested-row helpers use this function, so all wrappers are the same. This
/// function writes the markup directly, because maud needs static attribute
/// names and the passthrough names are dynamic. Each value goes through
/// [`write_escaped`], the same escape maud uses.
#[cfg(feature = "maud")]
#[allow(
    clippy::too_many_lines,
    reason = "one linear writer for the whole field; splitting it hides the attribute order"
)]
pub fn render_field(
    spec: &FieldSpec<'_>,
    errors: &[String],
    opts: &FieldOptions<'_>,
) -> maud::Html {
    let kind = spec.kind;
    let has_errors = !errors.is_empty();
    let required = opts.required && kind.takes_required();
    let hint = opts.hint.as_deref();
    let field_html = fast_escape(spec.field);
    let field_html = field_html.as_ref();
    // Password extras (issue #3412). Other controls ignore them.
    let password = kind == FieldKind::Password;
    let reveal = opts.reveal.as_deref().filter(|_| password);
    let strength = opts.strength.as_ref().filter(|_| password);
    let describedby = described_by_parts(
        field_html,
        &[
            (hint.is_some(), "-hint"),
            (strength.is_some(), "-strength"),
            (has_errors, "-error"),
        ],
    );

    let errors_len: usize = errors.iter().map(|e| e.len().saturating_add(40)).sum();
    let mut out = String::with_capacity(
        360usize
            .saturating_add(field_html.len().saturating_mul(6))
            .saturating_add(spec.label.len())
            .saturating_add(spec.value.map_or(0, str::len))
            .saturating_add(hint.map_or(0, str::len))
            .saturating_add(errors_len),
    );

    out.push_str(r#"<div id=""#);
    out.push_str(field_html);
    out.push_str(r#"-field" class=""#);
    out.push_str(kind.wrapper_class());
    out.push('"');
    if spec.htmx.is_some() {
        out.push_str(r#" data-autumn-field-wrapper=""#);
        out.push_str(field_html);
        out.push('"');
    }
    out.push('>');

    // A checkbox shows its box first, then the label. Other controls show
    // the label and the hint first, so the user reads the hint before typing.
    if !kind.is_box() {
        push_label(&mut out, field_html, spec.label, required);
        if let Some(hint) = hint {
            push_hint(&mut out, field_html, hint);
        }
    }

    let tag = match kind {
        FieldKind::Textarea => "textarea",
        FieldKind::Select => "select",
        _ => "input",
    };
    if reveal.is_some() {
        out.push_str(r#"<div class="autumn-password">"#);
    } else if kind == FieldKind::Otp {
        out.push_str(r#"<div class="autumn-otp">"#);
    }
    out.push('<');
    out.push_str(tag);
    if let Some(input_type) = kind.input_type() {
        push_attr(&mut out, "type", input_type);
    }
    out.push_str(r#" id=""#);
    out.push_str(field_html);
    out.push('"');
    if let Some(name) = spec.name {
        push_attr(&mut out, "name", name);
    } else {
        out.push_str(r#" name=""#);
        out.push_str(field_html);
        out.push('"');
    }
    let multiple = opts.multiple && kind.takes_multiple();
    if multiple {
        out.push_str(" multiple");
    }
    if kind.is_box() {
        out.push_str(r#" value="true""#);
        if kind == FieldKind::Switch {
            out.push_str(r#" role="switch""#);
        }
        if spec.checked {
            out.push_str(" checked");
        }
    } else if kind.input_type().is_some()
        && let Some(value) = spec.value
    {
        push_attr(&mut out, "value", value);
    }
    if let Some(step) = spec.step {
        push_attr(&mut out, "step", step);
    }
    if required {
        out.push_str(r#" required aria-required="true""#);
    }
    out.push_str(r#" class="autumn-field__input"#);
    if kind == FieldKind::Otp {
        out.push_str(" autumn-otp__input");
    }
    if has_errors {
        out.push_str(" autumn-field__input--invalid");
    }
    if kind == FieldKind::Textarea && opts.auto_grow {
        out.push_str(" autumn-auto-grow");
    }
    if kind == FieldKind::Select && opts.styled_select {
        out.push_str(" autumn-select");
    }
    out.push_str(if has_errors {
        r#"" aria-invalid="true""#
    } else {
        r#"" aria-invalid="false""#
    });
    if let Some(ids) = &describedby {
        out.push_str(r#" aria-describedby=""#);
        out.push_str(ids);
        out.push('"');
    }
    if kind == FieldKind::Otp {
        push_otp_attrs(&mut out, spec.otp, opts);
    }
    // A revealed password is a text field. A cloud spellcheck or autocorrect
    // must not read it.
    if reveal.is_some() {
        out.push_str(r#" spellcheck="false" autocapitalize="off""#);
    }
    let reserved: &[&str] = if let Some((validate_url, token_field)) = spec.htmx {
        push_attr(&mut out, "hx-post", validate_url);
        out.push_str(
            r#" hx-trigger="change" hx-target="closest [data-autumn-field-wrapper]" hx-swap="outerHTML" hx-include="closest form" hx-params="not "#,
        );
        write_escaped(token_field, &mut out);
        out.push('"');
        HTMX_OWNED
    } else {
        &[]
    };
    push_option_attrs(&mut out, Some(kind), opts, reserved);
    out.push('>');

    match kind {
        FieldKind::Textarea => {
            write_escaped(spec.value.unwrap_or_default(), &mut out);
            out.push_str("</textarea>");
        }
        FieldKind::Select => {
            push_select_options(&mut out, spec, multiple);
            out.push_str("</select>");
        }
        _ => {}
    }
    if let Some(label) = reveal {
        push_reveal_button(&mut out, field_html, label, opts.disabled);
    } else if kind == FieldKind::Otp {
        push_otp_cells(&mut out, spec.otp);
    }
    if let Some(labels) = strength {
        push_strength(&mut out, field_html, labels);
    }

    if kind.is_box() {
        push_label(&mut out, field_html, spec.label, required);
        if let Some(hint) = hint {
            push_hint(&mut out, field_html, hint);
        }
    }
    if has_errors {
        push_errors(&mut out, field_html, errors);
    }
    out.push_str("</div>");
    maud::Html::from_already_escaped(out)
}

/// Append the `<option>` elements of a select, then each `<optgroup>`.
///
/// A multiple select marks each option whose value is in `spec.selected`.
/// A single select marks only the first match in the whole select. The
/// groups share this rule. See `verification/select_marks.rs`.
#[cfg(feature = "maud")]
pub(super) fn push_select_options(out: &mut String, spec: &FieldSpec<'_>, multiple: bool) {
    let mut found = false;
    let mut push_option = |out: &mut String, value: &str, label: &str| {
        let hit = spec.selected.iter().any(|s| s == value);
        out.push_str("<option");
        push_attr(out, "value", value);
        if hit && (multiple || !found) {
            out.push_str(" selected");
        }
        found |= hit;
        out.push('>');
        write_escaped(label, out);
        out.push_str("</option>");
    };
    spec.choices
        .for_each(|value, label| push_option(out, value, label));
    spec.groups.for_each(|group, choices| {
        out.push_str("<optgroup");
        push_attr(out, "label", group);
        out.push('>');
        choices.for_each(|value, label| push_option(out, value, label));
        out.push_str("</optgroup>");
    });
}

/// The values a select marks: each value of a multiple select, else the
/// one value. A missing value is `""`, so a `("", "None")` option is marked.
#[cfg(feature = "maud")]
pub(super) fn select_values<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    options: &FieldOptions<'_>,
) -> Vec<String> {
    if options.multiple {
        changeset.field_values(field)
    } else {
        vec![changeset.field_value(field).unwrap_or_default()]
    }
}
