//! Custom controls.

#[cfg(feature = "maud")]
use autumn_ui::widgets::support::push_attr;
#[cfg(feature = "maud")]
use autumn_ui::widgets::support::{
    clean_attrs, close_element, is_valid_control_tag, write_escaped,
};
#[cfg(feature = "maud")]
use serde::Serialize;

#[cfg(feature = "maud")]
use super::changeset::Changeset;
#[cfg(feature = "maud")]
use super::field_options::FieldOptions;
#[cfg(feature = "maud")]
use super::field_render::{
    REQUIRED_MARKER, described_by_parts, push_errors, push_hint, push_option_attrs,
};
#[cfg(feature = "maud")]
use super::tags::{concat_suffix, fast_escape};

// ── Custom controls (issue #3400) ───────────────────────────────────

/// Writes the control of a plugin form field.
///
/// A widget pack implements this trait to bind its input to a
/// [`Changeset<T>`] ([`custom_input_with`]) and to [`form_for`]
/// ([`FieldControl::custom`]). The framework writes the wrapper `<div>`, the
/// `<label>`, the hint and the errors. The renderer writes only the control.
/// Use [`FieldContext::control`] for the control tag: it sets `id`, `name`,
/// `value`, `required`, the `aria-*` links and the passthrough.
///
/// # Example
///
/// ```rust
/// use autumn_web::form::{Changeset, FieldContext, FieldOptions, FieldRenderer, custom_input_with};
///
/// struct ColorInput;
///
/// impl FieldRenderer for ColorInput {
///     fn name(&self) -> &'static str {
///         "color"
///     }
///
///     fn render(&self, field: &FieldContext<'_>) -> maud::Html {
///         field.control("input", &[("type", "color")], maud::html! {})
///     }
/// }
///
/// #[derive(serde::Serialize)]
/// struct Theme { accent: String }
///
/// let changeset = Changeset::new(Theme { accent: "#7c3aed".into() });
/// let html = custom_input_with(&changeset, "accent", "Accent", &ColorInput, &FieldOptions::new())
///     .into_string();
/// assert!(html.contains(r#"<label id="accent-label" for="accent" class="autumn-field__label">Accent</label>"#));
/// assert!(html.contains(r##"<input type="color" id="accent" name="accent" value="#7c3aed""##));
/// ```
///
/// [`form_for`]: super::form_for::form_for
/// [`FieldControl::custom`]: super::form_for::FieldControl::custom
#[cfg(feature = "maud")]
pub trait FieldRenderer: Send + Sync + 'static {
    /// A short name for `Debug` output, for example `"datepicker"`.
    fn name(&self) -> &'static str;

    /// Write the control for `field`.
    fn render(&self, field: &FieldContext<'_>) -> maud::Html;

    /// `true` when the control posts a file. Then [`form_for`] sets
    /// `enctype="multipart/form-data"`. The default is `false`.
    ///
    /// [`form_for`]: super::form_for::form_for
    fn multipart(&self) -> bool {
        false
    }

    /// `true` when the control is a group of inputs (for example radios).
    ///
    /// Then the wrapper is a `<fieldset>` with a `<legend>`, and the
    /// `aria-*` links go on the `<fieldset>`. The default is `false`.
    fn grouped(&self) -> bool {
        false
    }
}

/// A shared [`FieldRenderer`], held by [`FieldControl::Custom`].
///
/// Two values are equal only when they share one renderer (a clone).
///
/// [`FieldControl::Custom`]: super::form_for::FieldControl::Custom
#[cfg(feature = "maud")]
#[derive(Clone)]
pub struct CustomControl(std::sync::Arc<dyn FieldRenderer>);

#[cfg(feature = "maud")]
impl CustomControl {
    /// Wrap `renderer`.
    #[must_use]
    pub fn new(renderer: impl FieldRenderer) -> Self {
        Self(std::sync::Arc::new(renderer))
    }

    /// The renderer.
    #[must_use]
    pub fn renderer(&self) -> &dyn FieldRenderer {
        &*self.0
    }
}

#[cfg(feature = "maud")]
impl std::fmt::Debug for CustomControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("CustomControl")
            .field(&self.0.name())
            .finish()
    }
}

#[cfg(feature = "maud")]
impl PartialEq for CustomControl {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

#[cfg(feature = "maud")]
impl Eq for CustomControl {}

/// What a [`FieldRenderer`] gets: the field ids, the current value, the
/// errors and the [`FieldOptions`].
#[cfg(feature = "maud")]
#[derive(Debug)]
pub struct FieldContext<'a> {
    pub(super) field: &'a str,
    pub(super) label: &'a str,
    pub(super) value: Option<&'a str>,
    pub(super) values: &'a [String],
    pub(super) errors: &'a [String],
    pub(super) options: &'a FieldOptions<'a>,
    /// The wrapper is a `<fieldset>` that holds the `aria-*` links.
    pub(super) grouped: bool,
}

#[cfg(feature = "maud")]
impl<'a> FieldContext<'a> {
    /// The control `id`. The label, hint and error ids start with it.
    #[must_use]
    pub const fn id(&self) -> &'a str {
        self.field
    }

    /// The control `name`, the key the browser posts.
    #[must_use]
    pub const fn name(&self) -> &'a str {
        self.field
    }

    /// The label text. The framework writes the `<label>`.
    #[must_use]
    pub const fn label(&self) -> &'a str {
        self.label
    }

    /// The `id` of the `<label>`: `{field}-label`. A control that is not a
    /// form element points `aria-labelledby` at it.
    #[must_use]
    pub fn label_id(&self) -> String {
        concat_suffix(self.field, "-label")
    }

    /// The current value from the changeset, or `None`.
    #[must_use]
    pub const fn value(&self) -> Option<&'a str> {
        self.value
    }

    /// All values of a repeated field (for example a multi-select).
    #[must_use]
    pub const fn values(&self) -> &'a [String] {
        self.values
    }

    /// The validation errors for the field.
    #[must_use]
    pub const fn errors(&self) -> &'a [String] {
        self.errors
    }

    /// `true` when the field has errors.
    #[must_use]
    pub const fn is_invalid(&self) -> bool {
        !self.errors.is_empty()
    }

    /// `true` when the field is required.
    #[must_use]
    pub const fn is_required(&self) -> bool {
        self.options.required
    }

    /// The options the app set: hint, typed attributes and passthrough.
    #[must_use]
    pub const fn options(&self) -> &'a FieldOptions<'a> {
        self.options
    }

    /// The `aria-describedby` value (hint id, then error id), or `None`.
    /// The value is not HTML-escaped.
    #[must_use]
    pub fn described_by(&self) -> Option<String> {
        described_by_parts(
            self.field,
            &[
                (self.options.hint.is_some(), "-hint"),
                (self.is_invalid(), "-error"),
            ],
        )
    }

    /// Write the control element: `<{tag} …>{body}</{tag}>`.
    ///
    /// The method writes these attributes:
    ///
    /// - `id` and, on a form element, `name`.
    /// - `multiple` on a `select` or a file `input`, when
    ///   [`FieldOptions::multiple`] is set. Read the values from
    ///   [`values`](Self::values).
    /// - `value` on an `input`, from the changeset. A `password`, `file`,
    ///   `checkbox` or `radio` input gets no changeset value.
    /// - `required` on `input`, `select` and `textarea`. `aria-required` on
    ///   those tags, or when `attrs` sets a `role`.
    /// - `class="autumn-field__input"`, with `--invalid` when the field has
    ///   errors.
    /// - `aria-invalid` and `aria-describedby`. A tag that is not a form
    ///   element also gets `aria-labelledby` to the label. A grouped control
    ///   has these links on the `<fieldset>`.
    /// - The [`FieldOptions`] attributes.
    ///
    /// `attrs` adds attributes, and their values are escaped. A `class`
    /// value goes after the framework class. A `value` replaces the
    /// changeset value. A `button` gets `type="button"` when `attrs` has no
    /// `type`. The method removes these names from `attrs`: a name that is
    /// not `[a-z][a-z0-9:-]*`, a name that the framework writes, an `on*` or
    /// `hx-on*` handler, and `style`. When a name occurs two times, the
    /// first one applies. A void tag (`input`) ignores `body`. The app
    /// passthrough in [`FieldOptions`] is not filtered: it works as on a core
    /// helper, and the app owns its CSP.
    ///
    /// # Panics
    ///
    /// Panics when `tag` is not `[a-z][a-z0-9]*`, or is a tag that loads
    /// code (`script`, `style`, `iframe`, `object`, …). A tag is fixed
    /// code, so this is a programmer error.
    #[must_use]
    pub fn control(
        &self,
        tag: &'static str,
        attrs: &[(&str, &str)],
        body: maud::Html,
    ) -> maud::Html {
        assert!(
            is_valid_control_tag(tag),
            "control tag {tag:?} is not [a-z][a-z0-9]* or loads code"
        );
        let attrs = clean_attrs(attrs, CONTROL_OWNED);
        let find = |wanted: &str| attrs.iter().find(|(name, _)| *name == wanted).map(|a| a.1);
        let form_element = is_form_element(tag);
        let input_type = find("type").or_else(|| (tag == "button").then_some("button"));
        let body = body.into_string();
        let mut out = String::with_capacity(240usize.saturating_add(body.len()));

        out.push('<');
        out.push_str(tag);
        if let Some(input_type) = input_type {
            push_attr(&mut out, "type", input_type);
        }
        push_attr(&mut out, "id", self.field);
        if form_element {
            push_attr(&mut out, "name", self.field);
        }
        let takes_multiple = tag == "select"
            || (tag == "input" && input_type.is_some_and(|t| t.eq_ignore_ascii_case("file")));
        if self.options.multiple && takes_multiple && find("multiple").is_none() {
            out.push_str(" multiple");
        }
        let prefill = tag == "input"
            && !input_type.is_some_and(|t| {
                ["password", "file", "checkbox", "radio"]
                    .iter()
                    .any(|no| t.eq_ignore_ascii_case(no))
            });
        match (find("value"), self.value) {
            (Some(value), _) => push_attr(&mut out, "value", value),
            (None, Some(value)) if prefill => push_attr(&mut out, "value", value),
            _ => {}
        }
        if self.is_required() {
            let native = matches!(tag, "input" | "select" | "textarea");
            if native {
                out.push_str(" required");
            }
            if native || find("role").is_some() {
                out.push_str(r#" aria-required="true""#);
            }
        }
        out.push_str(if self.is_invalid() {
            r#" class="autumn-field__input autumn-field__input--invalid"#
        } else {
            r#" class="autumn-field__input"#
        });
        if let Some(class) = find("class") {
            out.push(' ');
            write_escaped(class, &mut out);
        }
        out.push('"');
        if !self.grouped {
            out.push_str(if self.is_invalid() {
                r#" aria-invalid="true""#
            } else {
                r#" aria-invalid="false""#
            });
            if let Some(ids) = self.described_by() {
                push_attr(&mut out, "aria-describedby", &ids);
            }
            if !form_element && find("aria-label").is_none() && find("aria-labelledby").is_none() {
                push_attr(&mut out, "aria-labelledby", &self.label_id());
            }
        }
        push_option_attrs(&mut out, None, self.options, &[]);
        let skip = option_attr_names(self.options);
        for (name, value) in &attrs {
            if !matches!(*name, "type" | "value" | "class") && !skip.iter().any(|s| s == name) {
                push_attr(&mut out, name, value);
            }
        }
        close_element(&mut out, tag, &body);
        maud::Html::from_already_escaped(out)
    }

    /// Write one input of a grouped control, for example one radio.
    ///
    /// The element gets `id="{field}-{suffix}"`, `name` (on a form
    /// element), `required` (on `input`, `select` and `textarea`, not on a
    /// checkbox),
    /// `aria-invalid="true"` when the field has errors, and the
    /// [`FieldOptions`] attributes. Set `type`, `value`, `class` and
    /// `checked` in `attrs`. The method removes the same names from `attrs`
    /// as [`control`](Self::control).
    ///
    /// # Panics
    ///
    /// Panics when `tag` is not `[a-z][a-z0-9]*`, or loads code.
    #[must_use]
    pub fn group_item(
        &self,
        tag: &'static str,
        suffix: &str,
        attrs: &[(&str, &str)],
        body: maud::Html,
    ) -> maud::Html {
        assert!(
            is_valid_control_tag(tag),
            "control tag {tag:?} is not [a-z][a-z0-9]* or loads code"
        );
        let attrs = clean_attrs(attrs, CONTROL_OWNED);
        let body = body.into_string();
        let mut out = String::with_capacity(160usize.saturating_add(body.len()));
        out.push('<');
        out.push_str(tag);
        if let Some((_, input_type)) = attrs.iter().find(|(name, _)| *name == "type") {
            push_attr(&mut out, "type", input_type);
        }
        let mut id = String::with_capacity(
            self.field
                .len()
                .saturating_add(suffix.len())
                .saturating_add(1),
        );
        id.push_str(self.field);
        id.push('-');
        id.push_str(suffix);
        push_attr(&mut out, "id", &id);
        if is_form_element(tag) {
            push_attr(&mut out, "name", self.field);
        }
        // `required` on a checkbox means "check this box", so a box in a
        // group does not get it. The legend shows the marker.
        let checkbox = attrs
            .iter()
            .any(|(name, value)| *name == "type" && value.eq_ignore_ascii_case("checkbox"));
        if self.is_required() && !checkbox && matches!(tag, "input" | "select" | "textarea") {
            out.push_str(" required");
        }
        if self.is_invalid() {
            out.push_str(r#" aria-invalid="true""#);
        }
        push_option_attrs(&mut out, None, self.options, &[]);
        let skip = option_attr_names(self.options);
        for (name, value) in &attrs {
            if *name != "type" && !skip.iter().any(|s| s == name) {
                push_attr(&mut out, name, value);
            }
        }
        close_element(&mut out, tag, &body);
        maud::Html::from_already_escaped(out)
    }
}

/// Write the root element of a widget that is not a form input.
///
/// The element gets `attrs`, then the app `data-*` and `hx-*` passthrough from `options`. See
/// [`crate::widget_pack::element`].
#[cfg(feature = "maud")]
pub fn widget_element(
    tag: &'static str,
    attrs: &[(&str, &str)],
    options: &FieldOptions<'_>,
    body: maud::Html,
) -> maud::Html {
    assert!(
        is_valid_control_tag(tag),
        "widget tag {tag:?} is not [a-z][a-z0-9]*"
    );
    let attrs = clean_attrs(attrs, &[]);
    let body = body.into_string();
    let mut out = String::with_capacity(120usize.saturating_add(body.len()));
    out.push('<');
    out.push_str(tag);
    for (name, value) in &attrs {
        push_attr(&mut out, name, value);
    }
    for (prefix, name, value) in &options.extra {
        let full = format!("{prefix}{name}");
        if !attrs.iter().any(|(n, _)| *n == full) {
            push_attr(&mut out, &full, value);
        }
    }
    close_element(&mut out, tag, &body);
    maud::Html::from_already_escaped(out)
}

/// The names [`FieldContext::control`] and [`FieldContext::group_item`]
/// write. A caller cannot set them.
#[cfg(feature = "maud")]
pub(super) const CONTROL_OWNED: &[&str] = &[
    "id",
    "name",
    "required",
    "aria-required",
    "aria-invalid",
    "aria-describedby",
];

/// `true` for an element the browser submits and a `<label for>` names.
#[cfg(feature = "maud")]
pub(super) fn is_form_element(tag: &str) -> bool {
    matches!(tag, "input" | "select" | "textarea" | "button")
}

/// The attribute names [`push_option_attrs`] writes for `opts` on a custom
/// control.
#[cfg(feature = "maud")]
pub(super) fn option_attr_names(opts: &FieldOptions<'_>) -> Vec<String> {
    let typed = [
        ("placeholder", opts.placeholder.is_some()),
        ("autocomplete", opts.autocomplete.is_some()),
        ("inputmode", opts.inputmode.is_some()),
        ("pattern", opts.pattern.is_some()),
        ("min", opts.min.is_some()),
        ("max", opts.max.is_some()),
        ("minlength", opts.minlength.is_some()),
        ("maxlength", opts.maxlength.is_some()),
        ("disabled", opts.disabled),
        ("readonly", opts.readonly),
    ];
    typed
        .into_iter()
        .filter(|(_, set)| *set)
        .map(|(name, _)| name.to_owned())
        .chain(
            opts.extra
                .iter()
                .map(|(prefix, name, _)| format!("{prefix}{name}")),
        )
        .collect()
}

/// Render a [`FieldRenderer`] control bound to `changeset[field]`, with the
/// same wrapper, label, hint and errors as the core helpers.
///
/// A widget pack wraps this in its own helper, for example
/// `date_picker(changeset, "due", "Due", &options)`. In [`form_for`], use
/// [`FieldControl::custom`] instead.
///
/// [`form_for`]: super::form_for::form_for
/// [`FieldControl::custom`]: super::form_for::FieldControl::custom
#[cfg(feature = "maud")]
#[must_use]
pub fn custom_input_with<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    renderer: &dyn FieldRenderer,
    options: &FieldOptions<'_>,
) -> maud::Html {
    let value = changeset.field_value(field);
    let values = changeset.field_values(field);
    let context = FieldContext {
        field,
        label,
        value: value.as_deref(),
        values: &values,
        errors: changeset.errors_for(field),
        options,
        grouped: renderer.grouped(),
    };
    let control = renderer.render(&context);
    render_custom_field(&context, &control.into_string())
}

/// Write the wrapper, label, hint and errors around a custom `control`.
///
/// `control` is HTML that is already escaped.
///
/// A grouped control gets a `<fieldset>` and a `<legend>`, and the
/// `<fieldset>` holds the `aria-*` links.
#[cfg(feature = "maud")]
pub(super) fn render_custom_field(context: &FieldContext<'_>, control: &str) -> maud::Html {
    let field_html = fast_escape(context.field);
    let field_html = field_html.as_ref();
    let hint = context.options.hint.as_deref();
    let mut out = String::with_capacity(
        240usize
            .saturating_add(field_html.len().saturating_mul(4))
            .saturating_add(context.label.len())
            .saturating_add(control.len()),
    );
    let wrapper = if context.grouped { "fieldset" } else { "div" };
    out.push('<');
    out.push_str(wrapper);
    out.push_str(r#" id=""#);
    out.push_str(field_html);
    out.push_str(r#"-field" class="autumn-field"#);
    if context.grouped {
        out.push_str(r#" autumn-field--group""#);
        if context.is_invalid() {
            out.push_str(r#" aria-invalid="true""#);
        }
        if let Some(ids) = context.described_by() {
            push_attr(&mut out, "aria-describedby", &ids);
        }
        out.push_str(r#"><legend class="autumn-field__label">"#);
        write_escaped(context.label, &mut out);
        if context.is_required() {
            out.push_str(REQUIRED_MARKER);
        }
        out.push_str("</legend>");
    } else {
        // A label with an id: a control that is not a form element points
        // `aria-labelledby` at it.
        out.push_str(r#""><label id=""#);
        out.push_str(field_html);
        out.push_str(r#"-label" for=""#);
        out.push_str(field_html);
        out.push_str(r#"" class="autumn-field__label">"#);
        write_escaped(context.label, &mut out);
        if context.is_required() {
            out.push_str(REQUIRED_MARKER);
        }
        out.push_str("</label>");
    }
    if let Some(hint) = hint {
        push_hint(&mut out, field_html, hint);
    }
    out.push_str(control);
    if context.is_invalid() {
        push_errors(&mut out, field_html, context.errors);
    }
    out.push_str("</");
    out.push_str(wrapper);
    out.push('>');
    maud::Html::from_already_escaped(out)
}

// ── Tests ──────────────────────────────────────────────────────────
