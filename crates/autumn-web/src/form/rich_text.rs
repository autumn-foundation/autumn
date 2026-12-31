//! Rich text areas.

#[cfg(feature = "maud")]
use autumn_ui::widgets::support::push_attr;
#[cfg(feature = "maud")]
use autumn_ui::widgets::support::write_escaped;
#[cfg(feature = "maud")]
use serde::Serialize;

#[cfg(feature = "maud")]
use super::changeset::Changeset;
#[cfg(feature = "maud")]
use super::field_options::FieldOptions;
#[cfg(feature = "maud")]
use super::field_options::{FieldKind, HTMX_OWNED};
#[cfg(feature = "maud")]
use super::field_render::{REQUIRED_MARKER, push_option_attrs};
#[cfg(feature = "maud")]
use super::text_inputs::DEFAULT_SUBMIT_TOKEN_FIELD;

/// The hint shown under a [`rich_text_area`] editor. Deliberately short: the
/// syntax itself lives in the toolbar ([`RICH_TEXT_TOOLBAR`]), so this sentence
/// only carries the part the toolbar can't — that HTML is *not* accepted.
#[cfg(feature = "maud")]
pub(super) const RICH_TEXT_HINT: &str =
    "Markdown supported. HTML is not allowed and is shown as plain text.";

/// The minimal Markdown toolbar rendered above a [`rich_text_area`] editor, as
/// `(label, syntax)` pairs.
///
/// This is a **no-JavaScript** toolbar: it shows the syntax for each supported
/// construct at the point of use rather than inserting it on click. That is a
/// deliberate trade-off. Inserting text into a `<textarea>` is impossible in
/// HTML alone, so a click-to-insert toolbar would mean shipping a script — and a
/// scripted control that silently does nothing when scripting is off is worse
/// than no control at all. The editor's contract is that it works with no
/// JavaScript (issue #1255), so the toolbar holds to the same bar.
///
/// Every entry corresponds to something the renderer actually emits (see
/// [`RICH_TEXT_ALLOWED_TAGS`](crate::markdown::RICH_TEXT_ALLOWED_TAGS)) — there
/// is no affordance here for syntax the sanitizer would strip.
#[cfg(feature = "maud")]
pub(super) const RICH_TEXT_TOOLBAR: &[(&str, &str)] = &[
    ("Bold", "**bold**"),
    ("Italic", "_italic_"),
    ("Link", "[text](url)"),
    ("Code", "`code`"),
    ("List", "- item"),
    ("Heading", "# Heading"),
    ("Quote", "> quote"),
];

/// Labels for the rich text editor chrome. Set a label to change its text.
///
/// The default labels are English. Pass a customized `RichTextLabels` to a
/// `_with_labels` function (e.g. [`rich_text_area_with_labels`]) to translate
/// the toolbar, hint, and preview heading for a non-English locale.
#[cfg(feature = "maud")]
#[derive(Clone, Copy)]
pub struct RichTextLabels<'a> {
    toolbar_group: &'a str,
    controls: &'a [(&'a str, &'a str)],
    hint: &'a str,
    preview_heading: &'a str,
}

#[cfg(feature = "maud")]
impl<'a> RichTextLabels<'a> {
    /// Make the default English labels.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            toolbar_group: "Markdown formatting",
            controls: RICH_TEXT_TOOLBAR,
            hint: RICH_TEXT_HINT,
            preview_heading: "Preview",
        }
    }

    /// Set the toolbar group label.
    #[must_use]
    pub const fn toolbar_group(mut self, label: &'a str) -> Self {
        self.toolbar_group = label;
        self
    }

    /// Set the toolbar control names and syntax hints.
    #[must_use]
    pub const fn controls(mut self, controls: &'a [(&'a str, &'a str)]) -> Self {
        self.controls = controls;
        self
    }

    /// Set the hint text under the editor.
    #[must_use]
    pub const fn hint(mut self, hint: &'a str) -> Self {
        self.hint = hint;
        self
    }

    /// Set the preview pane heading.
    #[must_use]
    pub const fn preview_heading(mut self, heading: &'a str) -> Self {
        self.preview_heading = heading;
        self
    }
}

#[cfg(feature = "maud")]
impl Default for RichTextLabels<'static> {
    fn default() -> Self {
        Self::new()
    }
}

/// Render a labeled Markdown editor for a rich-text field (issue #1255).
///
/// The control is a plain `<textarea>` carrying the Markdown **source** — the
/// column stores the source, never rendered HTML — plus a hint naming the
/// supported syntax. It needs no JavaScript and degrades to an ordinary
/// textarea everywhere.
///
/// Render the stored value back out with
/// [`markdown::render_user_content`](crate::markdown::render_user_content),
/// which disables raw-HTML passthrough and applies an allowlist sanitizer.
/// Rendering it any other way — `Html::from_already_escaped(..)`, or the trusted-content
/// [`markdown::render`](crate::markdown::render) — reintroduces stored XSS.
///
/// Use [`rich_text_area_htmx`] to add a live preview pane.
///
/// - Sets `name` and `id` to `field`
/// - Wraps in a `<div id="{field}-field">` for stable htmx targeting
/// - Populates the textarea body from the changeset's serialized data
/// - Points `aria-describedby` at the hint, plus the error region when errors exist
#[cfg(feature = "maud")]
#[must_use]
pub fn rich_text_area<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
) -> maud::Html {
    rich_text_area_inner(
        changeset,
        field,
        label,
        None,
        &RichTextLabels::new(),
        &FieldOptions::new(),
    )
}

/// Like [`rich_text_area`] but with caller-supplied chrome labels, for
/// translating the toolbar, hint, and preview heading (issue #2227).
#[cfg(feature = "maud")]
#[must_use]
pub fn rich_text_area_with_labels<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    labels: &RichTextLabels<'_>,
) -> maud::Html {
    rich_text_area_inner(changeset, field, label, None, labels, &FieldOptions::new())
}

/// [`rich_text_area_with_labels`] with typed attributes. See
/// [`FieldOptions`]. A [`FieldOptions::hint`] replaces the chrome hint text
/// ([`RichTextLabels::hint`]) and keeps its `{field}-hint` id.
#[cfg(feature = "maud")]
#[must_use]
pub fn rich_text_area_with<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    labels: &RichTextLabels<'_>,
    options: &FieldOptions<'_>,
) -> maud::Html {
    rich_text_area_inner(changeset, field, label, None, labels, options)
}

/// [`rich_text_area_htmx_with_token_field_with_labels`] with typed
/// attributes.
///
/// See [`rich_text_area_with`]. The helper keeps its own `hx-*`
/// preview attributes and drops a passthrough with one of these names.
#[cfg(feature = "maud")]
#[must_use]
pub fn rich_text_area_htmx_with<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    preview_url: &str,
    token_field: &str,
    labels: &RichTextLabels<'_>,
    options: &FieldOptions<'_>,
) -> maud::Html {
    rich_text_area_inner(
        changeset,
        field,
        label,
        Some((preview_url, token_field)),
        labels,
        options,
    )
}

/// Render a [`rich_text_area`] with an htmx-driven live preview pane.
///
/// The textarea POSTs the form to `preview_url` a short moment after typing
/// stops and swaps the response into `#{field}-preview` — **no JavaScript of
/// your own**, just htmx attributes. Without htmx (or with scripting off) the
/// control still works: it is the same textarea, and the pane simply shows the
/// server-rendered preview of the value the page was rendered with.
///
/// As with [`text_input_htmx`], `hx-params` excludes the default one-time
/// submit-token field so a preview request cannot spend the token the real
/// submit needs; use [`rich_text_area_htmx_with_token_field`] when the app
/// customizes `[security.submit_token].field_name`.
///
/// The preview handler should decode the body **leniently** and return
/// [`markdown::render_user_content`](crate::markdown::render_user_content) of
/// the submitted field — this is exactly what `autumn generate scaffold
/// … body:richtext` emits:
///
/// ```rust,ignore
/// #[post("/posts/preview/body")]
/// pub async fn preview_body(body: Bytes) -> Html {
///     let source = autumn_web::form::field_from_urlencoded(&body, "body")
///         .unwrap_or_default();
///     autumn_web::markdown::render_user_content(&source)
/// }
/// ```
///
/// Note it reads the one field it needs with [`field_from_urlencoded`] rather
/// than deserializing the whole form: `hx-include` posts **every** field, so on
/// a freshly-opened "new" page an unrelated required `i64` column arrives as
/// `count=`, and a whole-form decode would fail on that empty string and blank
/// the preview until the author had filled in every other column.
///
/// For the same reason, do **not** use the [`ChangesetForm<T>`] extractor here:
/// it rejects a body it cannot deserialize with a 4xx, htmx does not swap a
/// 4xx, and the preview would silently stop updating mid-edit. Reading the one
/// field has no failure mode — an absent or empty field previews as empty,
/// which is exactly right for a cleared editor.
///
/// [`text_input_htmx`]: super::text_inputs::text_input_htmx
/// [`field_from_urlencoded`]: super::text_inputs::field_from_urlencoded
/// [`ChangesetForm<T>`]: super::changeset_form::ChangesetForm
#[cfg(feature = "maud")]
#[must_use]
pub fn rich_text_area_htmx<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    preview_url: &str,
) -> maud::Html {
    rich_text_area_htmx_with_token_field(
        changeset,
        field,
        label,
        preview_url,
        DEFAULT_SUBMIT_TOKEN_FIELD,
    )
}

/// Like [`rich_text_area_htmx`] but with caller-supplied chrome labels; see
/// [`rich_text_area_with_labels`] for why the labels seam exists.
#[cfg(feature = "maud")]
#[must_use]
pub fn rich_text_area_htmx_with_labels<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    preview_url: &str,
    labels: &RichTextLabels<'_>,
) -> maud::Html {
    rich_text_area_htmx_with_token_field_with_labels(
        changeset,
        field,
        label,
        preview_url,
        DEFAULT_SUBMIT_TOKEN_FIELD,
        labels,
    )
}

/// Like [`rich_text_area_htmx`] but excludes the caller-supplied submit-token
/// field name from the preview POST instead of the hardcoded default
/// `_submit_token`.
///
/// Use this when the app customizes `[security.submit_token].field_name`
/// (issue #1843) — source the configured name at request time from the
/// [`SubmitFormField`](crate::security::SubmitFormField) extractor. Passing
/// `"_submit_token"` here is equivalent to calling [`rich_text_area_htmx`].
#[cfg(feature = "maud")]
#[must_use]
pub fn rich_text_area_htmx_with_token_field<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    preview_url: &str,
    token_field: &str,
) -> maud::Html {
    rich_text_area_inner(
        changeset,
        field,
        label,
        Some((preview_url, token_field)),
        &RichTextLabels::new(),
        &FieldOptions::new(),
    )
}

/// Like [`rich_text_area_htmx_with_token_field`] but with caller-supplied
/// chrome labels; see [`rich_text_area_with_labels`] for why the labels seam
/// exists.
#[cfg(feature = "maud")]
#[must_use]
pub fn rich_text_area_htmx_with_token_field_with_labels<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    preview_url: &str,
    token_field: &str,
    labels: &RichTextLabels<'_>,
) -> maud::Html {
    rich_text_area_inner(
        changeset,
        field,
        label,
        Some((preview_url, token_field)),
        labels,
        &FieldOptions::new(),
    )
}

/// Render a labeled Markdown editor for a **required** rich-text field.
///
/// Identical to [`rich_text_area`] but adds the HTML `required` attribute and
/// `aria-required="true"`, giving both AT users and browser-native validation
/// the required-field signal — matching the `required_*` siblings for every
/// other control.
///
/// This matters more here than it looks: both `String` deserialization and a
/// `TEXT NOT NULL` column accept the empty string, so without a client-side
/// signal a non-nullable rich-text column would silently persist a blank body
/// unless the field also declared a `{min=N}` length constraint (PR #2157
/// review). The generator picks this variant for a non-nullable `richtext`
/// column and [`rich_text_area`] for an `Option<richtext>` one.
#[cfg(feature = "maud")]
#[must_use]
pub fn required_rich_text_area<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
) -> maud::Html {
    rich_text_area_inner(
        changeset,
        field,
        label,
        None,
        &RichTextLabels::new(),
        &FieldOptions::new().required(),
    )
}

/// Like [`required_rich_text_area`] but with caller-supplied chrome labels;
/// see [`rich_text_area_with_labels`] for why the labels seam exists.
#[cfg(feature = "maud")]
#[must_use]
pub fn required_rich_text_area_with_labels<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    labels: &RichTextLabels<'_>,
) -> maud::Html {
    rich_text_area_inner(
        changeset,
        field,
        label,
        None,
        labels,
        &FieldOptions::new().required(),
    )
}

/// Render a **required** Markdown editor with an htmx-driven live preview.
///
/// The required-field counterpart of [`rich_text_area_htmx`]; see
/// [`required_rich_text_area`] for why the signal matters and
/// [`rich_text_area_htmx`] for the preview wiring.
#[cfg(feature = "maud")]
#[must_use]
pub fn required_rich_text_area_htmx<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    preview_url: &str,
) -> maud::Html {
    required_rich_text_area_htmx_with_token_field(
        changeset,
        field,
        label,
        preview_url,
        DEFAULT_SUBMIT_TOKEN_FIELD,
    )
}

/// Like [`required_rich_text_area_htmx`] but with caller-supplied chrome
/// labels; see [`rich_text_area_with_labels`] for why the labels seam exists.
#[cfg(feature = "maud")]
#[must_use]
pub fn required_rich_text_area_htmx_with_labels<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    preview_url: &str,
    labels: &RichTextLabels<'_>,
) -> maud::Html {
    required_rich_text_area_htmx_with_token_field_with_labels(
        changeset,
        field,
        label,
        preview_url,
        DEFAULT_SUBMIT_TOKEN_FIELD,
        labels,
    )
}

/// Like [`required_rich_text_area_htmx`] but excludes the caller-supplied
/// submit-token field name from the preview POST instead of the hardcoded
/// default `_submit_token`.
///
/// The required-field counterpart of [`rich_text_area_htmx_with_token_field`].
#[cfg(feature = "maud")]
#[must_use]
pub fn required_rich_text_area_htmx_with_token_field<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    preview_url: &str,
    token_field: &str,
) -> maud::Html {
    rich_text_area_inner(
        changeset,
        field,
        label,
        Some((preview_url, token_field)),
        &RichTextLabels::new(),
        &FieldOptions::new().required(),
    )
}

/// Like [`required_rich_text_area_htmx_with_token_field`] but with
/// caller-supplied chrome labels; see [`rich_text_area_with_labels`] for why
/// the labels seam exists.
#[cfg(feature = "maud")]
#[must_use]
pub fn required_rich_text_area_htmx_with_token_field_with_labels<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    preview_url: &str,
    token_field: &str,
    labels: &RichTextLabels<'_>,
) -> maud::Html {
    rich_text_area_inner(
        changeset,
        field,
        label,
        Some((preview_url, token_field)),
        labels,
        &FieldOptions::new().required(),
    )
}

/// Shared body of [`rich_text_area`] and its htmx variant. `preview` is
/// `Some((preview_url, token_field))` for the live-preview flavour. `labels`
/// carries the chrome text (toolbar, hint, preview heading) — pass
/// `&RichTextLabels::new()` for the default English labels.
#[cfg(feature = "maud")]
pub(super) fn rich_text_area_inner<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    preview: Option<(&str, &str)>,
    labels: &RichTextLabels<'_>,
    options: &FieldOptions<'_>,
) -> maud::Html {
    let required = options.required;
    let errors = changeset.errors_for(field);
    let has_errors = !errors.is_empty();
    let value = changeset.field_value(field).unwrap_or_default();
    let error_id = has_errors.then(|| format!("{field}-error"));
    let hint_id = format!("{field}-hint");
    let wrapper_id = format!("{field}-field");
    let preview_id = format!("{field}-preview");
    // The hint is always present, so `aria-describedby` is never empty and
    // never names an element that isn't in the DOM.
    let described_by = if has_errors {
        format!("{hint_id} {}", error_id.as_deref().unwrap_or_default())
    } else {
        hint_id.clone()
    };
    let hint = options.hint.as_deref().unwrap_or(labels.hint);

    // The editor is written directly, so the `data-*`/`hx-*` passthrough
    // (dynamic attribute names) can go on it.
    let mut editor = String::with_capacity(320usize.saturating_add(value.len()));
    editor.push_str("<textarea");
    push_attr(&mut editor, "id", field);
    push_attr(&mut editor, "name", field);
    editor.push_str(r#" rows="12""#);
    editor.push_str(r#" class="autumn-field__input autumn-rich-text__editor"#);
    if has_errors {
        editor.push_str(" autumn-field__input--invalid");
    }
    if options.auto_grow {
        editor.push_str(" autumn-auto-grow");
    }
    editor.push_str(if has_errors {
        r#"" aria-invalid="true""#
    } else {
        r#"" aria-invalid="false""#
    });
    push_attr(&mut editor, "aria-describedby", &described_by);
    if required {
        editor.push_str(r#" required aria-required="true""#);
    }
    let reserved: &[&str] = if let Some((url, token_field)) = preview {
        push_attr(&mut editor, "hx-post", url);
        editor.push_str(r##" hx-trigger="keyup changed delay:400ms, change" hx-target="#"##);
        write_escaped(&preview_id, &mut editor);
        editor.push_str(r#"" hx-swap="innerHTML" hx-include="closest form" hx-params="not "#);
        write_escaped(token_field, &mut editor);
        editor.push('"');
        HTMX_OWNED
    } else {
        &[]
    };
    push_option_attrs(&mut editor, Some(FieldKind::Textarea), options, reserved);
    editor.push('>');
    write_escaped(&value, &mut editor);
    editor.push_str("</textarea>");

    maud::html! {
        div id=(wrapper_id) class="autumn-field autumn-rich-text" data-autumn-field-wrapper=(field) {
            label for=(field) class="autumn-field__label" {
                (label)
                @if required { (maud::Html::from_already_escaped_const(REQUIRED_MARKER)) }
            }
            div class="autumn-rich-text__toolbar" role="group" aria-label=(labels.toolbar_group) {
                @for (control, syntax) in labels.controls {
                    span class="autumn-rich-text__toolbar-item" {
                        span class="autumn-rich-text__toolbar-label" { (control) }
                        code class="autumn-rich-text__toolbar-syntax" { (syntax) }
                    }
                }
            }
            (maud::Html::from_already_escaped(editor))
            p id=(hint_id) class="autumn-rich-text__hint" { (hint) }
            @if has_errors {
                div id=(error_id.as_deref().unwrap_or_default()) role="alert" class="autumn-field__errors" {
                    @for error in errors {
                        p class="autumn-field__error" { (error) }
                    }
                }
            }
            @if preview.is_some() {
                div class="autumn-rich-text__preview-wrapper" {
                    span class="autumn-rich-text__preview-label" id=(format!("{field}-preview-label")) { (labels.preview_heading) }
                    // Not an `aria-live` region: it re-renders on every pause in typing, so
                    // announcing it would read the whole post back to the author. It is a
                    // labeled region the author can navigate to instead.
                    div
                        id=(preview_id)
                        class="autumn-rich-text__preview"
                        role="region"
                        aria-labelledby=(format!("{field}-preview-label"))
                        { (rich_text_preview(&value)) }
                }
            }
        }
    }
}

/// Server-side pre-render of the preview pane's initial contents.
///
/// With the `markdown` feature on, the current value is rendered through the
/// same sanitizer the live preview and the show page use, so a 422 re-render
/// displays the preview immediately instead of waiting for the first keystroke.
/// Without it, the pane starts empty and fills in on the first htmx response.
#[cfg(all(feature = "maud", feature = "markdown"))]
pub(super) fn rich_text_preview(value: &str) -> maud::Html {
    crate::markdown::render_user_content(value)
}

/// Fallback for builds without the `markdown` feature — see the documented
/// sibling above.
#[cfg(all(feature = "maud", not(feature = "markdown")))]
pub(super) const fn rich_text_preview(_value: &str) -> maud::Html {
    maud::html! {}
}
