//! `form_for` and form models.

#[cfg(feature = "maud")]
use serde::Serialize;

#[cfg(feature = "maud")]
use super::basic_inputs::{checkbox_input_with, number_input_with};
#[cfg(feature = "maud")]
use super::changeset::Changeset;
#[cfg(feature = "maud")]
use super::custom_controls::{CustomControl, FieldRenderer, custom_input_with};
#[cfg(feature = "maud")]
use super::datetime::{date_input_with, datetime_input_with};
#[cfg(feature = "maud")]
use super::field_options::FieldOptions;
#[cfg(feature = "maud")]
use super::field_options::{FieldKind, FieldSpec, SelectChoices, SelectGroups};
#[cfg(feature = "maud")]
use super::field_render::render_field;
#[cfg(feature = "maud")]
use super::native_inputs::{
    ChoiceStyle, color_input_with, hidden_input_with, month_input_with, range_input_with,
    render_choice_group, switch_input_with, time_input_with,
};
#[cfg(feature = "maud")]
#[cfg(feature = "maud")]
use super::native_inputs::{email_input_with, tel_input_with, url_input_with};
#[cfg(feature = "maud")]
use super::select::render_select;
#[cfg(feature = "maud")]
use super::tags::form_tag_inner;
#[cfg(feature = "maud")]
use super::text_inputs::{
    otp_input_with, password_input_with, text_input_with, textarea_input_with,
};

// ── form_for (issue #1135) ────────────────────────────────────────

/// The HTML control a model field renders as inside [`form_for`].
///
/// This is plain data (no `maud` dependency) so the `#[model]`-derived
/// [`FormModel`] implementation is always available; only the rendering side
/// ([`form_for`]) is gated behind the `maud` feature.
/// The enum is `#[non_exhaustive]`: new control kinds will be added without
/// a semver-major bump, so external `match`es need a wildcard arm. All
/// existing variants remain freely constructible.
///
/// A plugin control uses [`FieldControl::Custom`] (issue #3400). It needs
/// the `maud` feature.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum FieldControl {
    /// `<input type="text">`.
    Text,
    /// `<textarea>`.
    Textarea,
    /// `<input type="password">`.
    Password,
    /// `<input type="number">`, with an optional HTML `step` attribute.
    Number {
        /// The HTML `step` attribute, e.g. `Some("0.01")`, or `None` to use
        /// the browser default.
        step: Option<String>,
    },
    /// `<input type="checkbox">`.
    Checkbox,
    /// `<input type="date">`.
    Date,
    /// `<input type="datetime-local">`.
    DateTime,
    /// `<select>` with `(value, label)` option pairs, e.g. enum variants or
    /// a nullable-bool tri-state.
    Select {
        /// The `(value, label)` option pairs rendered as `<option>` elements.
        options: Vec<(String, String)>,
    },
    /// `<select>` with top-level options, then one `<optgroup>` for each
    /// group (issue #3409). See [`grouped_select_input`].
    ///
    /// [`grouped_select_input`]: super::select::grouped_select_input
    GroupedSelect {
        /// The `(value, label)` pairs before the groups.
        options: Vec<(String, String)>,
        /// The `(label, options)` pairs, one `<optgroup>` each.
        groups: Vec<(String, Vec<(String, String)>)>,
    },
    /// `<input type="file">`. The presence of any `File` field makes
    /// [`FormFor::render`] emit `enctype="multipart/form-data"`.
    File,
    /// `<input type="checkbox" role="switch">` for a `bool` (issue #3405).
    Switch,
    /// `<input type="range">`, a single-thumb slider.
    Range {
        /// The HTML `step` attribute, or `None` for the browser default.
        step: Option<String>,
    },
    /// A radio group in a `<fieldset>` with a `<legend>`.
    Radio {
        /// The `(value, label)` pairs, one radio each.
        options: Vec<(String, String)>,
    },
    /// A checkbox group in a `<fieldset>`, for a `Vec<T>` field.
    CheckboxGroup {
        /// The `(value, label)` pairs, one box each.
        options: Vec<(String, String)>,
    },
    /// A segmented control: radios that look like a row of buttons.
    Segmented {
        /// The `(value, label)` pairs, one segment each.
        options: Vec<(String, String)>,
    },
    /// `<input type="email">`.
    Email,
    /// `<input type="tel">`.
    Tel,
    /// `<input type="url">`.
    Url,
    /// `<input type="time">`. The `#[model]` derive gives it to a
    /// `civil::Time` column.
    Time,
    /// `<input type="month">`, for a `YYYY-MM` `String`.
    Month,
    /// `<input type="color">`, for a `#rrggbb` `String`.
    Color,
    /// `<input type="hidden">`, with no label and no wrapper.
    Hidden,
    /// A one-time code field (issue #3412). See [`otp_input`].
    ///
    /// [`otp_input`]: super::text_inputs::otp_input
    Otp(OtpFormat),
    /// A control from a widget pack (issue #3400).
    ///
    /// The [`FieldRenderer`]
    /// writes the control. The framework writes the wrapper, the label, the
    /// hint and the errors. Make one with [`FieldControl::custom`].
    #[cfg(feature = "maud")]
    Custom(CustomControl),
}

/// The digit count and the grouping of a one-time code field (issue #3412).
///
/// [`digits`](Self::digits) clamps the count to 4..=10. The default is 6.
/// [`group`](Self::group) shows the digits in groups, for example `123 456`.
/// The group needs `autumn-widgets.js`. The server gets the digits with no
/// spaces. `verification/otp_format.rs` proves the bounds.
///
/// ```rust
/// use autumn_web::form::OtpFormat;
///
/// let format = OtpFormat::digits(6).group(3);
/// assert_eq!(format.digit_count(), 6);
/// assert_eq!(format.group_size(), Some(3));
/// assert_eq!(format.cells(), 7);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OtpFormat {
    digits: u8,
    /// `0` is no group.
    group: u8,
}

impl OtpFormat {
    /// The smallest digit count.
    pub const MIN_DIGITS: u8 = 4;
    /// The largest digit count.
    pub const MAX_DIGITS: u8 = 10;

    /// A code of `count` digits, clamped to 4..=10. No group.
    #[must_use]
    pub const fn digits(count: u8) -> Self {
        let digits = if count < Self::MIN_DIGITS {
            Self::MIN_DIGITS
        } else if count > Self::MAX_DIGITS {
            Self::MAX_DIGITS
        } else {
            count
        };
        Self { digits, group: 0 }
    }

    /// Show the digits in groups of `size`. A size that is not 2 to 5, or
    /// that is not less than the digit count, removes the group. A
    /// [`FieldOptions::pattern`] turns the group off in the browser, so that
    /// pattern checks the code.
    #[must_use]
    pub const fn group(mut self, size: u8) -> Self {
        self.group = if size >= 2 && size <= 5 && size < self.digits {
            size
        } else {
            0
        };
        self
    }

    /// The digit count.
    #[must_use]
    pub const fn digit_count(self) -> u8 {
        self.digits
    }

    /// The group size, if the digits are grouped.
    #[must_use]
    pub const fn group_size(self) -> Option<u8> {
        if self.group == 0 {
            None
        } else {
            Some(self.group)
        }
    }

    /// The boxes: one for each digit, and one separator between two
    /// groups. At most 14.
    #[must_use]
    pub const fn cells(self) -> u8 {
        // A group of 0 gives `None`: no separator.
        match self.digits.saturating_sub(1).checked_div(self.group) {
            Some(separators) => self.digits.saturating_add(separators),
            None => self.digits,
        }
    }
}

impl Default for OtpFormat {
    fn default() -> Self {
        Self::digits(6)
    }
}

#[cfg(feature = "maud")]
impl FieldControl {
    /// A [`FieldControl::Custom`] that `renderer` writes.
    #[must_use]
    pub fn custom(renderer: impl FieldRenderer) -> Self {
        Self::Custom(CustomControl::new(renderer))
    }

    /// `true` when the control posts a file, so the form must be
    /// `multipart/form-data`.
    fn is_multipart(&self) -> bool {
        match self {
            Self::File => true,
            Self::Custom(control) => control.renderer().multipart(),
            _ => false,
        }
    }
}

/// One field descriptor consumed by [`form_for`].
///
/// Typically produced by a `#[model]`-derived [`FormModel::form_fields`]
/// implementation, one entry per persisted column that should render as a
/// form control.
#[derive(Debug, Clone)]
pub struct FormField {
    /// The field's `name`/`id` attribute — i.e. the key the browser POSTs
    /// this control under, which must match what the form's decode target
    /// (e.g. the `#[model]`-generated `NewX` insert struct) expects. Also
    /// the key [`Changeset::errors_for`] messages are looked up by, and the
    /// key [`FormFor::exclude`]/[`FormFor::override_field`]/
    /// [`FormFor::override_label`] match on.
    ///
    /// When the changeset's data type serializes this field under a
    /// *different* key (a serde rename), set [`FormField::value_name`] so the
    /// pre-filled value is still found — `name` itself deliberately stays the
    /// POST key, not the serialized key.
    pub name: String,
    /// The human-readable `<label>` text.
    pub label: String,
    /// Which HTML control renders this field.
    pub control: FieldControl,
    /// Mark the control `required` and `aria-required="true"`, with the
    /// visual marker. A checkbox and a password ignore this flag. Use
    /// [`FormFor::field_options`] with [`FieldOptions::required`] for them.
    pub required: bool,
    /// The serde-effective *serialized* key of this field on the changeset's
    /// data type, when it differs from [`FormField::name`] (e.g.
    /// `#[serde(rename = "headline")]` or a struct-level
    /// `#[serde(rename_all = "camelCase")]`). Used **only** to look up the
    /// pre-filled value via [`Changeset::field_value`]; the rendered
    /// `name`/`id` attributes, error lookup, and builder matching all keep
    /// using [`FormField::name`]. `None` means the serialized key equals
    /// `name` (the common case).
    ///
    /// The `#[model]`-derived [`FormModel`] sets this automatically for
    /// serde-renamed columns; hand-written descriptors use
    /// [`FormField::with_value_name`].
    pub value_name: Option<String>,
}

impl FormField {
    /// Construct a new field descriptor.
    ///
    /// The pre-fill lookup key ([`FormField::value_name`]) defaults to
    /// `name`; use [`FormField::with_value_name`] when the changeset's data
    /// type serializes the field under a different (serde-renamed) key.
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        label: impl Into<String>,
        control: FieldControl,
        required: bool,
    ) -> Self {
        Self {
            name: name.into(),
            label: label.into(),
            control,
            required,
            value_name: None,
        }
    }

    /// Set the serialized key used to pre-fill this field's value from the
    /// changeset (see [`FormField::value_name`]), returning `self` for
    /// chaining after [`FormField::new`].
    #[must_use]
    pub fn with_value_name(mut self, value_name: impl Into<String>) -> Self {
        self.value_name = Some(value_name.into());
        self
    }
}

/// Implemented by model types (typically via `#[model]`) to drive
/// [`form_for`].
///
/// Returns the ordered list of fields to render — one [`FormField`] per
/// column that should appear as a control in the generated form.
pub trait FormModel {
    /// The ordered list of fields [`form_for`] should render.
    fn form_fields() -> Vec<FormField>;
}

/// Render a full `<form>` for `T` from `changeset`, deriving one control per
/// [`FormModel::form_fields`] entry.
///
/// This is the "one call renders the whole form" counterpart to composing
/// the individual typed-input helpers (e.g. [`text_input`], [`select_input`])
/// by hand: `form_for` walks `T::form_fields()`, dispatches each field to the
/// matching helper based on its [`FieldControl`], and wraps the result in a
/// `<form>` via the same audited CSRF/method-override path as [`form_tag`].
///
/// Use the [`FormFor`] builder methods to exclude fields, override a field's
/// control or label, inject a CSRF token, append extra markup before the
/// submit button, or force a `multipart/form-data` encoding.
///
/// # Checkboxes and `bool` fields
///
/// A [`FieldControl::Checkbox`] field renders via [`checkbox_input`], which
/// deliberately emits **no** hidden `false` fallback (a `bool` field takes one
/// value, so axum's `Form` would 400 and [`ChangesetForm`] would 422 every
/// *checked* submission). An unchecked box
/// therefore submits no key at all, and the struct the form posts into must
/// decode a missing key as `false` via `#[serde(default)]` on the `bool`
/// field. The `#[model]`-generated `NewX` insert struct already does this for
/// non-nullable `bool` columns (matching the scaffold's `{Model}Form`
/// convention); hand-written form targets must add the attribute themselves —
/// see [`checkbox_input`]'s documentation.
///
/// # Datetime fields and `datetime-local` values
///
/// A [`FieldControl::DateTime`] field renders via [`datetime_input`], whose
/// `<input type="datetime-local">` has no timezone concept: the pre-filled
/// value is offsetless (`YYYY-MM-DDTHH:MM:SS`) and the browser posts back an
/// offsetless string — not always with seconds. The default `Deserialize`
/// for `Timestamp` demands an RFC 3339 offset, so a plain field would reject
/// even an *untouched* submission as a 400 before validation. The
/// `#[model]`-generated `NewX` insert struct therefore attaches
/// [`deserialize_datetime_local_utc`] (or the `_option` variant) to
/// `Timestamp` columns, [`deserialize_datetime_local_local`] (or its
/// `_option` variant) to `ZonedDateTime` fields, and
/// [`deserialize_naive_datetime_local`] (or its `_option` variant) to
/// `civil::DateTime` columns: the offsetless value is read as UTC, in the
/// server's zone, or as written respectively (see
/// [`deserialize_datetime_local_local`] for the DST edge cases), and RFC 3339
/// JSON API bodies posted to the first two keep decoding.
///
/// A date-time type the derive does not know does *not* get the
/// `datetime-local` picker: the derive cannot tell which zone an offsetless
/// wall clock would mean, so inventing an interpretation would silently shift
/// instants. The derived [`FormModel`]
/// falls back to [`FieldControl::Text`] for those columns — the pre-filled
/// value is the field's serialized RFC 3339 string, which the type's own
/// `Deserialize` round-trips as-is.
///
/// A required [`FieldControl::Date`] needs no such treatment — the browser's
/// `YYYY-MM-DD` wire shape is exactly what `civil::Date`'s `Deserialize`
/// accepts. Hand-written form targets must attach the
/// deserializers themselves — see each helper's documentation.
///
/// # Serde-renamed fields
///
/// A model column carrying `#[serde(rename = "...")]` (or covered by a
/// struct-level `#[serde(rename_all = "...")]`) serializes under a key that
/// differs from its Rust identifier, and [`Changeset::field_value`] — which
/// pre-fills every control by serializing the changeset's data — indexes by
/// that *serialized* key. The rendered input `name`, however, must stay the
/// Rust identifier: the `#[model]`-generated `NewX`/`UpdateX` structs the
/// form posts into do **not** propagate serde renames, so they decode by
/// identifier. [`FormField`] therefore carries the two keys separately:
/// [`FormField::name`] is the input `name`/`id`/error-lookup key, and
/// [`FormField::value_name`] is the serde-effective serialized key used only
/// for the pre-fill lookup. The `#[model]`-derived [`FormModel`] resolves
/// field-level `rename`/`rename(serialize = ...)` and struct-level
/// `rename_all` automatically; hand-written [`FormModel`] impls whose data
/// type renames fields must call [`FormField::with_value_name`] themselves.
/// Validation errors stay keyed by the Rust identifier (the `validator`
/// crate reports the field ident, and the generated `NewX` has no renames).
///
/// # Example
///
/// ```rust
/// use autumn_web::form::{Changeset, FieldControl, FormField, FormModel, form_for};
/// use serde::Serialize;
///
/// #[derive(Serialize)]
/// struct Post {
///     title: String,
///     views: i32,
///     published: bool,
/// }
///
/// impl FormModel for Post {
///     fn form_fields() -> Vec<FormField> {
///         vec![
///             FormField::new("title", "Title", FieldControl::Text, true),
///             FormField::new("views", "Views", FieldControl::Number { step: None }, false),
///             FormField::new("published", "Published", FieldControl::Checkbox, false),
///         ]
///     }
/// }
///
/// let changeset = Changeset::new(Post { title: "Hello".into(), views: 0, published: false });
/// let html = form_for(&changeset, "/posts", "post")
///     .csrf("tok")
///     .render()
///     .into_string();
///
/// assert!(html.contains("<form"));
/// assert!(html.contains(r#"name="_csrf""#));
/// assert!(html.contains(r#"name="title""#));
/// assert!(html.contains(r#"name="views""#));
/// assert!(html.contains(r#"name="published""#));
/// assert!(html.contains(r#"type="submit""#));
/// ```
///
/// [`text_input`]: super::text_inputs::text_input
/// [`select_input`]: super::select::select_input
/// [`form_tag`]: super::tags::form_tag
/// [`checkbox_input`]: super::basic_inputs::checkbox_input
/// [`ChangesetForm`]: super::changeset_form::ChangesetForm
/// [`datetime_input`]: super::datetime::datetime_input
/// [`deserialize_datetime_local_utc`]: super::datetime::deserialize_datetime_local_utc
/// [`deserialize_datetime_local_local`]: super::datetime::deserialize_datetime_local_local
/// [`deserialize_naive_datetime_local`]: super::datetime::deserialize_naive_datetime_local
#[cfg(feature = "maud")]
#[must_use]
pub fn form_for<T>(
    changeset: &Changeset<T>,
    action: impl Into<String>,
    method: impl Into<String>,
) -> FormFor<'_, T>
where
    T: Serialize + FormModel,
{
    FormFor {
        changeset,
        action: action.into(),
        method: method.into(),
        csrf_token: None,
        csrf_field_name: "_csrf".to_string(),
        excluded: Vec::new(),
        field_overrides: Vec::new(),
        label_overrides: Vec::new(),
        field_options: Vec::new(),
        prepended: Vec::new(),
        appended: Vec::new(),
        submit_label: "Save".to_string(),
        force_multipart: false,
    }
}

/// Builder returned by [`form_for`]; call [`FormFor::render`] to produce the
/// final `<form>` markup.
#[cfg(feature = "maud")]
pub struct FormFor<'a, T: Serialize + FormModel> {
    changeset: &'a Changeset<T>,
    action: String,
    method: String,
    csrf_token: Option<String>,
    csrf_field_name: String,
    excluded: Vec<String>,
    field_overrides: Vec<(String, FieldControl)>,
    label_overrides: Vec<(String, String)>,
    field_options: Vec<(String, FieldOptions<'a>)>,
    prepended: Vec<maud::Markup>,
    appended: Vec<maud::Markup>,
    submit_label: String,
    force_multipart: bool,
}

#[cfg(feature = "maud")]
impl<'a, T: Serialize + FormModel> FormFor<'a, T> {
    /// Inject a hidden CSRF input carrying `token`.
    #[must_use]
    pub fn csrf(mut self, token: impl Into<String>) -> Self {
        self.csrf_token = Some(token.into());
        self
    }

    /// Override the hidden CSRF field name (default `"_csrf"`).
    #[must_use]
    pub fn csrf_field_name(mut self, name: impl Into<String>) -> Self {
        self.csrf_field_name = name.into();
        self
    }

    /// Drop `field` from the rendered form.
    #[must_use]
    pub fn exclude(mut self, field: impl Into<String>) -> Self {
        self.excluded.push(field.into());
        self
    }

    /// Replace the derived control for `field`. Calling this again for the
    /// same field replaces the earlier override (last call wins).
    #[must_use]
    pub fn override_field(mut self, field: impl Into<String>, control: FieldControl) -> Self {
        self.field_overrides.push((field.into(), control));
        self
    }

    /// Replace the label for `field`. Calling this again for the same field
    /// replaces the earlier override (last call wins).
    #[must_use]
    pub fn override_label(mut self, field: impl Into<String>, label: impl Into<String>) -> Self {
        self.label_overrides.push((field.into(), label.into()));
        self
    }

    /// Set the hint, required state and typed attributes for `field`. See
    /// [`FieldOptions`]. If you call this two times for one field, the last
    /// call applies.
    ///
    /// The field is required when [`FormField::required`] or
    /// [`FieldOptions::required`] is set. A checkbox and a password use only
    /// [`FieldOptions::required`]: a required checkbox means "must be
    /// checked", and a password is never pre-filled.
    #[must_use]
    pub fn field_options(mut self, field: impl Into<String>, options: FieldOptions<'a>) -> Self {
        self.field_options.push((field.into(), options));
        self
    }

    /// Insert extra markup before the submit button.
    #[must_use]
    pub fn append(mut self, markup: maud::Markup) -> Self {
        self.appended.push(markup);
        self
    }

    /// Insert extra markup at the front of the form, immediately after the
    /// hidden CSRF/method-override inputs and before every derived field.
    ///
    /// Use this for hidden control fields — such as a one-time
    /// `_submit_token` — that a body-scanning middleware must find near the
    /// start of the URL-encoded body. A large earlier field (e.g. a long
    /// `<textarea>`) would otherwise push an appended token past the scan cap,
    /// leaving the request effectively token-less.
    #[must_use]
    pub fn prepend(mut self, markup: maud::Markup) -> Self {
        self.prepended.push(markup);
        self
    }

    /// Override the submit button label (default `"Save"`).
    #[must_use]
    pub fn submit_label(mut self, label: impl Into<String>) -> Self {
        self.submit_label = label.into();
        self
    }

    /// Force `enctype="multipart/form-data"` even when no field is a
    /// [`FieldControl::File`].
    #[must_use]
    pub const fn multipart(mut self) -> Self {
        self.force_multipart = true;
        self
    }

    /// Render the full `<form>` markup.
    #[must_use]
    pub fn render(self) -> maud::Markup {
        let Self {
            changeset,
            action,
            method,
            csrf_token,
            csrf_field_name,
            excluded,
            field_overrides,
            label_overrides,
            field_options,
            prepended,
            appended,
            submit_label,
            force_multipart,
        } = self;
        let no_options = FieldOptions::new();

        let fields = effective_form_fields::<T>(&excluded, &field_overrides, &label_overrides);
        let is_multipart = force_multipart || fields.iter().any(|f| f.control.is_multipart());

        let inner = maud::html! {
            @for markup in prepended {
                (markup)
            }
            @for field in &fields {
                (render_form_field(
                    changeset,
                    field,
                    field_options
                        .iter()
                        .rev()
                        .find(|(name, _)| *name == field.name)
                        .map_or(&no_options, |(_, options)| options),
                ))
            }
            @for markup in appended {
                (markup)
            }
            button type="submit" { (submit_label) }
        };

        form_tag_inner(
            &action,
            &method,
            &csrf_field_name,
            csrf_token.as_deref(),
            is_multipart.then_some("multipart/form-data"),
            inner,
        )
    }
}

/// Compute the effective field list for a [`FormFor::render`] call: start
/// from `T::form_fields()`, drop excluded fields, then apply control/label
/// overrides in place. Overrides apply in registration order, so when the
/// same field is overridden twice the **last** call wins — conventional
/// builder semantics.
#[cfg(feature = "maud")]
pub(super) fn effective_form_fields<T: FormModel>(
    excluded: &[String],
    field_overrides: &[(String, FieldControl)],
    label_overrides: &[(String, String)],
) -> Vec<FormField> {
    T::form_fields()
        .into_iter()
        .filter(|field| !excluded.contains(&field.name))
        .map(|mut field| {
            if let Some((_, control)) = field_overrides
                .iter()
                .rev()
                .find(|(name, _)| *name == field.name)
            {
                field.control = control.clone();
            }
            if let Some((_, label)) = label_overrides
                .iter()
                .rev()
                .find(|(name, _)| *name == field.name)
            {
                field.label = label.clone();
            }
            field
        })
        .collect()
}

/// Serialize adapter that re-exposes one serde-renamed field of `data`
/// under the descriptor's [`FormField::name`], so the typed-input helpers'
/// [`Changeset::field_value`] lookup (keyed by the rendered input name)
/// finds the value that `data` actually serializes under
/// [`FormField::value_name`].
///
/// Serializes as a single-entry map `{ exposed_name: data.serialized_name }`
/// (`null` when the serialized key is absent, which [`Changeset::field_value`]
/// renders as an empty value — same as any missing field today).
#[cfg(feature = "maud")]
pub(super) struct PrefillAlias<'a, T> {
    /// The changeset's inner data (serialized in full, then re-keyed).
    data: &'a T,
    /// The serde-effective key `data` serializes the field under.
    serialized_name: &'a str,
    /// The key the rendering helpers look the value up by (`FormField::name`).
    exposed_name: &'a str,
}

#[cfg(feature = "maud")]
impl<T: Serialize> Serialize for PrefillAlias<'_, T> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::{Error as _, SerializeMap as _};
        let value = serde_json::to_value(self.data).map_err(S::Error::custom)?;
        let field_value = value
            .get(self.serialized_name)
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        let mut map = serializer.serialize_map(Some(1))?;
        map.serialize_entry(self.exposed_name, &field_value)?;
        map.end()
    }
}

/// Render a single [`FormField`], routing the pre-fill lookup through the
/// field's serialized key ([`FormField::value_name`]) when it differs from
/// the rendered input name — see [`PrefillAlias`]. Everything else (input
/// `name`/`id`, error lookup) stays keyed by [`FormField::name`].
#[cfg(feature = "maud")]
pub(super) fn render_form_field<T: Serialize>(
    changeset: &Changeset<T>,
    field: &FormField,
    options: &FieldOptions<'_>,
) -> maud::Markup {
    if let Some(value_name) = field
        .value_name
        .as_deref()
        .filter(|value_name| *value_name != field.name)
    {
        let aliased = Changeset::from_errors(
            PrefillAlias {
                data: changeset.data(),
                serialized_name: value_name,
                exposed_name: &field.name,
            },
            changeset.errors().clone(),
        );
        return render_form_control(&aliased, field, options);
    }
    render_form_control(changeset, field, options)
}

/// Dispatch a single [`FormField`] to the matching `*_with` helper. Every
/// arm uses the same renderer, so the hint, marker and passthrough are the
/// same on each [`FieldControl`].
#[cfg(feature = "maud")]
pub(super) fn render_form_control<T: Serialize>(
    changeset: &Changeset<T>,
    field: &FormField,
    options: &FieldOptions<'_>,
) -> maud::Markup {
    // The model's NOT NULL does not make these controls required:
    // - a non-null `bool` is not a "must be checked" box;
    // - a password is never pre-filled, so a required one would block every edit form;
    // - a switch, slider, color, hidden input or checkbox group always has a value, or has no
    //   "must be set" meaning in HTML;
    // - a multiple select binds a `Vec`, which can be empty.
    // They still honor `FieldOptions::required`.
    let multiple_select = options.multiple
        && matches!(
            field.control,
            FieldControl::Select { .. } | FieldControl::GroupedSelect { .. }
        );
    let required_by_model = field.required
        && !multiple_select
        && !matches!(
            field.control,
            FieldControl::Checkbox
                | FieldControl::Password
                | FieldControl::Switch
                | FieldControl::Range { .. }
                | FieldControl::Color
                | FieldControl::Hidden
                | FieldControl::CheckboxGroup { .. }
        );
    let merged;
    let options = if required_by_model && !options.required {
        merged = options.clone().required();
        &merged
    } else {
        options
    };
    let (name, label) = (field.name.as_str(), field.label.as_str());
    match &field.control {
        FieldControl::Text => text_input_with(changeset, name, label, options),
        FieldControl::Textarea => textarea_input_with(changeset, name, label, options),
        FieldControl::Password => password_input_with(changeset, name, label, options),
        FieldControl::Number { step } => {
            number_input_with(changeset, name, label, step.as_deref(), options)
        }
        FieldControl::Checkbox => checkbox_input_with(changeset, name, label, options),
        FieldControl::Date => date_input_with(changeset, name, label, options),
        FieldControl::DateTime => datetime_input_with(changeset, name, label, options),
        FieldControl::Select { options: choices } => render_select(
            changeset,
            name,
            label,
            SelectChoices::Owned(choices),
            SelectGroups::None,
            options,
        ),
        FieldControl::GroupedSelect {
            options: choices,
            groups,
        } => render_select(
            changeset,
            name,
            label,
            SelectChoices::Owned(choices),
            SelectGroups::Owned(groups),
            options,
        ),
        // The browser does not let markup fill a file input. The
        // `FieldControl::File` variant, not this arm, makes the form
        // multipart.
        FieldControl::File => {
            let spec = FieldSpec::new(FieldKind::File, name, label);
            render_field(&spec, changeset.errors_for(name), options)
        }
        FieldControl::Switch => switch_input_with(changeset, name, label, options),
        FieldControl::Range { step } => {
            range_input_with(changeset, name, label, step.as_deref(), options)
        }
        FieldControl::Radio { options: choices } => render_choice_group(
            ChoiceStyle::Radio,
            changeset,
            name,
            label,
            SelectChoices::Owned(choices),
            options,
        ),
        FieldControl::CheckboxGroup { options: choices } => render_choice_group(
            ChoiceStyle::Checkbox,
            changeset,
            name,
            label,
            SelectChoices::Owned(choices),
            options,
        ),
        FieldControl::Segmented { options: choices } => render_choice_group(
            ChoiceStyle::Segmented,
            changeset,
            name,
            label,
            SelectChoices::Owned(choices),
            options,
        ),
        FieldControl::Email => email_input_with(changeset, name, label, options),
        FieldControl::Tel => tel_input_with(changeset, name, label, options),
        FieldControl::Url => url_input_with(changeset, name, label, options),
        FieldControl::Time => time_input_with(changeset, name, label, options),
        FieldControl::Month => month_input_with(changeset, name, label, options),
        FieldControl::Color => color_input_with(changeset, name, label, options),
        FieldControl::Hidden => hidden_input_with(changeset, name, options),
        FieldControl::Otp(format) => otp_input_with(changeset, name, label, *format, options),
        FieldControl::Custom(control) => {
            custom_input_with(changeset, name, label, control.renderer(), options)
        }
    }
}
