//! `FieldOptions`, field kinds and select choices.

#[cfg(feature = "maud")]
use std::borrow::Cow;

#[cfg(feature = "maud")]
use super::form_for::OtpFormat;

// ── Field wrapper v2 (issue #3395) ──────────────────────────────────

/// Options for the `*_with` field helpers and [`FormFor::field_options`].
///
/// Each option is typed. There is no setter for `id`, `name`, `class`,
/// `type`, `value` or any `aria-*` attribute. The helper sets those, so the
/// links between the label, hint, error and control stay correct. There is no
/// label setter. The label is a positional argument of every helper.
///
/// - [`hint`](Self::hint) renders `<p id="{field}-hint">` between the label
///   and the control (after the label for a checkbox). It adds `{field}-hint`
///   to `aria-describedby`, before the error id.
/// - [`required`](Self::required) adds `required`, `aria-required="true"`
///   and a visual `*` marker. The marker has `aria-hidden="true"`, so a
///   screen reader announces "required" one time only.
/// - The typed attributes render only on controls that use them:
///
/// | Option | Controls |
/// |---|---|
/// | `placeholder`, `inputmode` | text, password, textarea, number, email, tel, url, OTP |
/// | `pattern` | text, password, email, tel, url, OTP |
/// | `minlength`, `maxlength` | text, password, textarea, email, tel, url, OTP |
/// | `min`, `max` | number, date, datetime, time, month, range |
/// | `readonly` | all except checkbox, switch, select, file, range, color, hidden and the groups |
/// | `autocomplete` | all except checkbox, switch, file, hidden and the groups |
/// | `required` | all except range, color and hidden (a checkbox group shows the marker only) |
/// | `disabled` | all |
/// | `reveal`, `strength_hint` | password |
///
/// The OTP field ([`otp_input`]) has defaults for `autocomplete`,
/// `inputmode`, `pattern` and `maxlength`. An option that you set replaces
/// the default.
///
/// - [`data`](Self::data) and [`hx`](Self::hx) add `data-*` and `hx-*`
///   attributes. The helper adds the prefix, so the name cannot be a reserved
///   attribute. A name must be `[a-z0-9-]` (`hx` also accepts `:`). The setter
///   drops a name that does not match, and a `data-autumn-*` name (Autumn uses
///   these). An htmx helper drops an `hx-*` name that it sets. If you set one
///   name two times, the last value applies.
///
/// The browser does not submit the value of a `disabled` control.
///
/// # Example
///
/// ```rust
/// use autumn_web::form::{Changeset, FieldOptions, text_input_with};
///
/// #[derive(serde::Serialize)]
/// struct Signup { email: String }
///
/// let changeset = Changeset::new(Signup { email: String::new() });
/// let html = text_input_with(
///     &changeset,
///     "email",
///     "Email",
///     &FieldOptions::new()
///         .hint("We never share it.")
///         .required()
///         .autocomplete("email")
///         .data("test-id", "signup-email"),
/// )
/// .into_string();
///
/// assert!(html.contains(r#"aria-describedby="email-hint""#));
/// assert!(html.contains(r#"<p id="email-hint" class="autumn-field__hint">"#));
/// assert!(html.contains(r#"autocomplete="email""#));
/// assert!(html.contains(r#"data-test-id="signup-email""#));
/// ```
///
/// [`FormFor::field_options`]: super::form_for::FormFor::field_options
/// [`otp_input`]: super::text_inputs::otp_input
#[cfg(feature = "maud")]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each bool is one independent HTML attribute or class"
)]
pub struct FieldOptions<'a> {
    pub(super) hint: Option<Cow<'a, str>>,
    pub(super) required: bool,
    pub(super) disabled: bool,
    pub(super) readonly: bool,
    pub(super) placeholder: Option<Cow<'a, str>>,
    pub(super) autocomplete: Option<Cow<'a, str>>,
    pub(super) inputmode: Option<Cow<'a, str>>,
    pub(super) pattern: Option<Cow<'a, str>>,
    pub(super) min: Option<Cow<'a, str>>,
    pub(super) max: Option<Cow<'a, str>>,
    pub(super) minlength: Option<usize>,
    pub(super) maxlength: Option<usize>,
    pub(super) auto_grow: bool,
    /// The reveal button label. `Some` adds the button.
    pub(super) reveal: Option<Cow<'a, str>>,
    /// The strength labels, weakest first. `Some` adds the hint.
    pub(super) strength: Option<[Cow<'a, str>; 4]>,
    pub(super) multiple: bool,
    pub(super) styled_select: bool,
    /// `(prefix, name, value)`. The setters check `name`.
    pub(super) extra: Vec<(&'static str, Cow<'a, str>, Cow<'a, str>)>,
}

#[cfg(feature = "maud")]
impl<'a> FieldOptions<'a> {
    /// No hint, not required, no extra attributes.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            hint: None,
            required: false,
            disabled: false,
            readonly: false,
            placeholder: None,
            autocomplete: None,
            inputmode: None,
            pattern: None,
            min: None,
            max: None,
            minlength: None,
            maxlength: None,
            auto_grow: false,
            reveal: None,
            strength: None,
            multiple: false,
            styled_select: false,
            extra: Vec::new(),
        }
    }

    /// Show `text` as a hint. Add the hint `id` to `aria-describedby`.
    #[must_use]
    pub fn hint(mut self, text: impl Into<Cow<'a, str>>) -> Self {
        self.hint = Some(text.into());
        self
    }

    /// Mark the field required: `required`, `aria-required="true"` and the
    /// visual marker.
    #[must_use]
    pub const fn required(mut self) -> Self {
        self.required = true;
        self
    }

    /// Add `disabled`. The browser does not submit the value.
    #[must_use]
    pub const fn disabled(mut self) -> Self {
        self.disabled = true;
        self
    }

    /// Add `readonly`.
    #[must_use]
    pub const fn readonly(mut self) -> Self {
        self.readonly = true;
        self
    }

    /// Set `placeholder`. Use [`hint`](Self::hint) for instructions. The
    /// browser removes the placeholder when the user types.
    #[must_use]
    pub fn placeholder(mut self, text: impl Into<Cow<'a, str>>) -> Self {
        self.placeholder = Some(text.into());
        self
    }

    /// Set `autocomplete` (for example `"email"` or `"current-password"`).
    #[must_use]
    pub fn autocomplete(mut self, token: impl Into<Cow<'a, str>>) -> Self {
        self.autocomplete = Some(token.into());
        self
    }

    /// Set `inputmode` (for example `"numeric"`).
    #[must_use]
    pub fn inputmode(mut self, mode: impl Into<Cow<'a, str>>) -> Self {
        self.inputmode = Some(mode.into());
        self
    }

    /// Set `pattern`.
    #[must_use]
    pub fn pattern(mut self, regex: impl Into<Cow<'a, str>>) -> Self {
        self.pattern = Some(regex.into());
        self
    }

    /// Set `min`.
    #[must_use]
    pub fn min(mut self, min: impl Into<Cow<'a, str>>) -> Self {
        self.min = Some(min.into());
        self
    }

    /// Set `max`.
    #[must_use]
    pub fn max(mut self, max: impl Into<Cow<'a, str>>) -> Self {
        self.max = Some(max.into());
        self
    }

    /// Set `minlength`.
    #[must_use]
    pub const fn minlength(mut self, chars: usize) -> Self {
        self.minlength = Some(chars);
        self
    }

    /// Set `maxlength`.
    #[must_use]
    pub const fn maxlength(mut self, chars: usize) -> Self {
        self.maxlength = Some(chars);
        self
    }

    /// Set `autocomplete="current-password"`: the sign-in password. A
    /// password manager fills the saved password.
    #[must_use]
    pub fn current_password(self) -> Self {
        self.autocomplete("current-password")
    }

    /// Set `autocomplete="new-password"`: a signup or a password change. A
    /// password manager can suggest a new password.
    #[must_use]
    pub fn new_password(self) -> Self {
        self.autocomplete("new-password")
    }

    /// Add a "Show password" button after a password input (issue #3412).
    ///
    /// The button has `aria-pressed` and `hidden`. `autumn-widgets.js` shows
    /// it and toggles the input between `password` and `text`. It hides the
    /// password again on submit and when the page goes away. Without the
    /// script, the button stays hidden. Other controls ignore this option.
    #[must_use]
    pub fn reveal(self) -> Self {
        self.reveal_label("Show password")
    }

    /// [`reveal`](Self::reveal) with your button text, for example a
    /// translation. The text does not change on toggle: `aria-pressed`
    /// gives the state.
    #[must_use]
    pub fn reveal_label(mut self, text: impl Into<Cow<'a, str>>) -> Self {
        self.reveal = Some(text.into());
        self
    }

    /// Add a password strength hint (issue #3412).
    ///
    /// The hint is `<p id="{field}-strength" aria-live="polite">`. Its id
    /// goes in `aria-describedby`, after the hint id. `autumn-widgets.js`
    /// writes "Strength: weak", "fair", "good" or "strong" as the user
    /// types, from the length and the character kinds. It is a hint, not a
    /// policy: it does not know common passwords. Check the password on the
    /// server. Other controls ignore this option.
    #[must_use]
    pub fn strength_hint(self) -> Self {
        self.strength_labels([
            "Strength: weak",
            "Strength: fair",
            "Strength: good",
            "Strength: strong",
        ])
    }

    /// [`strength_hint`](Self::strength_hint) with your four labels,
    /// weakest first. Name the subject in each label (for example
    /// "Strength: weak"): a screen reader reads the label alone.
    #[must_use]
    pub fn strength_labels(mut self, labels: [&'a str; 4]) -> Self {
        self.strength = Some(labels.map(Cow::Borrowed));
        self
    }

    /// Let a `<textarea>` grow with its text (`field-sizing: content`). The
    /// textarea gets the `autumn-auto-grow` class. Other controls ignore
    /// it. A browser with no `field-sizing` keeps the fixed height.
    #[must_use]
    pub const fn auto_grow(mut self) -> Self {
        self.auto_grow = true;
        self
    }

    /// Add `multiple` to a `<select>` or a file input. Other controls
    /// ignore it.
    ///
    /// A multiple select marks each option whose value is in
    /// [`Changeset::field_values`]. Bind it to a `#[serde(default)] Vec<T>`.
    /// The browser posts one pair for each chosen option. It posts no key
    /// when no option is chosen. `required` then means "choose one or
    /// more". Also validate on the server, for example with
    /// `#[validate(length(min = 1))]`.
    ///
    /// [`Changeset::field_values`]: super::changeset::Changeset::field_values
    #[must_use]
    pub const fn multiple(mut self) -> Self {
        self.multiple = true;
        self
    }

    /// Style a `<select>` with `appearance: base-select` (issue #3409).
    /// The select gets the `autumn-select` class. Other controls ignore it.
    ///
    /// A browser that supports `appearance: base-select` draws the select
    /// and its picker from the design tokens. Other browsers, and a
    /// multiple select, keep the native control. There is no JavaScript.
    #[must_use]
    pub const fn styled_select(mut self) -> Self {
        self.styled_select = true;
        self
    }

    /// Add `data-{name}="{value}"`. The setter drops `name` if it is not
    /// `[a-z0-9-]+` or if it starts with `autumn-`.
    #[must_use]
    pub fn data(self, name: impl Into<Cow<'a, str>>, value: impl Into<Cow<'a, str>>) -> Self {
        let name = name.into();
        if name.starts_with("autumn-") || !is_valid_extra_name(&name, false) {
            return self;
        }
        self.with_extra("data-", name, value.into())
    }

    /// Add `hx-{name}="{value}"`, for example `.hx("indicator", "#spin")`.
    /// The setter drops `name` if it is not `[a-z0-9-:]+`.
    #[must_use]
    pub fn hx(self, name: impl Into<Cow<'a, str>>, value: impl Into<Cow<'a, str>>) -> Self {
        let name = name.into();
        if !is_valid_extra_name(&name, true) {
            return self;
        }
        self.with_extra("hx-", name, value.into())
    }

    /// Whether [`required`](Self::required) is set.
    #[must_use]
    pub const fn is_required(&self) -> bool {
        self.required
    }

    /// Whether [`disabled`](Self::disabled) is set.
    #[must_use]
    pub const fn is_disabled(&self) -> bool {
        self.disabled
    }

    /// Whether [`readonly`](Self::readonly) is set.
    #[must_use]
    pub const fn is_readonly(&self) -> bool {
        self.readonly
    }

    /// Whether [`auto_grow`](Self::auto_grow) is set.
    #[must_use]
    pub const fn is_auto_grow(&self) -> bool {
        self.auto_grow
    }

    /// Whether [`multiple`](Self::multiple) is set.
    #[must_use]
    pub const fn is_multiple(&self) -> bool {
        self.multiple
    }

    /// Whether [`styled_select`](Self::styled_select) is set.
    #[must_use]
    pub const fn is_styled_select(&self) -> bool {
        self.styled_select
    }

    /// The hint text, if set.
    #[must_use]
    pub fn hint_text(&self) -> Option<&str> {
        self.hint.as_deref()
    }

    #[cfg_attr(not(feature = "nested-form"), allow(dead_code))]
    /// Clear [`required`](Self::required).
    pub(crate) const fn optional(mut self) -> Self {
        self.required = false;
        self
    }

    /// Store an extra attribute. A second value for one name replaces the
    /// first, so the output has no duplicate attribute.
    fn with_extra(mut self, prefix: &'static str, name: Cow<'a, str>, value: Cow<'a, str>) -> Self {
        if let Some(slot) = self
            .extra
            .iter_mut()
            .find(|(p, n, _)| *p == prefix && *n == name)
        {
            slot.2 = value;
        } else {
            self.extra.push((prefix, name, value));
        }
        self
    }
}

/// `true` when `name` is a safe `data-*` / `hx-*` suffix. The alphabet has
/// no space, `=`, `"` or `>`, so the name cannot end the attribute.
#[cfg(feature = "maud")]
pub(super) fn is_valid_extra_name(name: &str, allow_colon: bool) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || (allow_colon && b == b':')
        })
}

/// The `hx-*` names the htmx helpers set. A passthrough cannot replace them:
/// a caller `hx-params` would send `_submit_token` with the validation POST
/// (issue #1360).
#[cfg(feature = "maud")]
pub(super) const HTMX_OWNED: &[&str] = &["post", "trigger", "target", "swap", "include", "params"];

/// The element a field helper renders.
#[cfg(feature = "maud")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    Text,
    Password,
    Textarea,
    Checkbox,
    Number,
    Date,
    DateTime,
    Select,
    File,
    // Native inputs (issue #3405).
    Email,
    Tel,
    Url,
    Time,
    Month,
    Color,
    Range,
    /// A checkbox with `role="switch"`.
    Switch,
    Hidden,
    /// A one-time code (issue #3412): `type="text"` over a row of boxes.
    Otp,
}

#[cfg(feature = "maud")]
impl FieldKind {
    pub(super) const fn input_type(self) -> Option<&'static str> {
        match self {
            Self::Text | Self::Otp => Some("text"),
            Self::Password => Some("password"),
            Self::Checkbox | Self::Switch => Some("checkbox"),
            Self::Number => Some("number"),
            Self::Date => Some("date"),
            Self::DateTime => Some("datetime-local"),
            Self::File => Some("file"),
            Self::Email => Some("email"),
            Self::Tel => Some("tel"),
            Self::Url => Some("url"),
            Self::Time => Some("time"),
            Self::Month => Some("month"),
            Self::Color => Some("color"),
            Self::Range => Some("range"),
            Self::Hidden => Some("hidden"),
            Self::Textarea | Self::Select => None,
        }
    }

    /// `placeholder`.
    pub(super) const fn takes_placeholder(self) -> bool {
        self.takes_text_entry() || matches!(self, Self::Otp)
    }

    /// `placeholder` and `inputmode`.
    pub(super) const fn takes_text_entry(self) -> bool {
        matches!(
            self,
            Self::Text
                | Self::Password
                | Self::Textarea
                | Self::Number
                | Self::Email
                | Self::Tel
                | Self::Url
        )
    }

    pub(super) const fn takes_pattern(self) -> bool {
        matches!(
            self,
            Self::Text | Self::Password | Self::Email | Self::Tel | Self::Url
        )
    }

    /// `minlength`. `push_otp_attrs` writes the OTP `maxlength`.
    pub(super) const fn takes_minlength(self) -> bool {
        self.takes_length() || matches!(self, Self::Otp)
    }

    /// `minlength` and `maxlength`.
    pub(super) const fn takes_length(self) -> bool {
        matches!(
            self,
            Self::Text | Self::Password | Self::Textarea | Self::Email | Self::Tel | Self::Url
        )
    }

    pub(super) const fn takes_range(self) -> bool {
        matches!(
            self,
            Self::Number | Self::Date | Self::DateTime | Self::Time | Self::Month | Self::Range
        )
    }

    pub(super) const fn takes_readonly(self) -> bool {
        !matches!(
            self,
            Self::Checkbox
                | Self::Switch
                | Self::Select
                | Self::File
                | Self::Range
                | Self::Color
                | Self::Hidden
        )
    }

    /// `push_otp_attrs` writes the OTP `autocomplete`.
    pub(super) const fn takes_autocomplete(self) -> bool {
        !matches!(
            self,
            Self::Checkbox | Self::Switch | Self::File | Self::Hidden | Self::Otp
        )
    }

    /// HTML applies `required` to no `range`, `color` or `hidden` input:
    /// they always have a value.
    pub(super) const fn takes_required(self) -> bool {
        !matches!(self, Self::Range | Self::Color | Self::Hidden)
    }

    /// The controls that get `multiple` from [`FieldOptions::multiple`].
    pub(super) const fn takes_multiple(self) -> bool {
        matches!(self, Self::Select | Self::File)
    }

    /// A box shows first, then the label. It posts `value="true"`.
    pub(super) const fn is_box(self) -> bool {
        matches!(self, Self::Checkbox | Self::Switch)
    }

    /// The `class` of the wrapper `<div>`.
    pub(super) const fn wrapper_class(self) -> &'static str {
        match self {
            Self::Checkbox => "autumn-field autumn-field--checkbox",
            Self::Switch => "autumn-field autumn-field--checkbox autumn-field--switch",
            Self::Range => "autumn-field autumn-field--range",
            Self::Color => "autumn-field autumn-field--color",
            Self::Otp => "autumn-field autumn-field--otp",
            _ => "autumn-field",
        }
    }
}

/// The `<option>` pairs of a select, borrowed or owned.
#[cfg(feature = "maud")]
#[derive(Clone, Copy)]
pub enum SelectChoices<'a> {
    None,
    Borrowed(&'a [(&'a str, &'a str)]),
    Owned(&'a [(String, String)]),
}

#[cfg(feature = "maud")]
impl SelectChoices<'_> {
    /// Call `f` with each `(value, label)` pair, in order.
    pub(super) fn for_each(self, mut f: impl FnMut(&str, &str)) {
        match self {
            Self::None => {}
            Self::Borrowed(choices) => {
                for (value, label) in choices {
                    f(value, label);
                }
            }
            Self::Owned(choices) => {
                for (value, label) in choices {
                    f(value, label);
                }
            }
        }
    }
}

/// The `<optgroup>` elements of a select: `(label, options)`, borrowed or
/// owned.
#[cfg(feature = "maud")]
#[derive(Clone, Copy)]
pub enum SelectGroups<'a> {
    None,
    Borrowed(&'a [(&'a str, &'a [(&'a str, &'a str)])]),
    Owned(&'a [(String, Vec<(String, String)>)]),
}

#[cfg(feature = "maud")]
impl SelectGroups<'_> {
    /// Call `f` with each group label and its options, in order.
    pub(super) fn for_each(self, mut f: impl FnMut(&str, SelectChoices<'_>)) {
        match self {
            Self::None => {}
            Self::Borrowed(groups) => {
                for (label, choices) in groups {
                    f(label, SelectChoices::Borrowed(choices));
                }
            }
            Self::Owned(groups) => {
                for (label, choices) in groups {
                    f(label, SelectChoices::Owned(choices));
                }
            }
        }
    }
}

/// What [`render_field`] renders. The helpers fill it from the changeset.
#[cfg(feature = "maud")]
pub struct FieldSpec<'a> {
    pub(crate) kind: FieldKind,
    /// The `id`, and the base of the `-field`, `-hint` and `-error` ids.
    pub(crate) field: &'a str,
    /// The `name`, when it is not `field` (a nested row).
    pub(crate) name: Option<&'a str>,
    pub(crate) label: &'a str,
    /// The `value` attribute, or the textarea body. `None` for password and
    /// file (never pre-filled) and for select.
    pub(crate) value: Option<&'a str>,
    /// The values a select marks `selected`. See [`select_values`].
    pub(crate) selected: &'a [String],
    pub(crate) checked: bool,
    pub(crate) step: Option<&'a str>,
    pub(crate) choices: SelectChoices<'a>,
    /// The `<optgroup>` elements of a select, after `choices`.
    pub(crate) groups: SelectGroups<'a>,
    /// `(validate_url, token_field)` for the htmx inline-validation input.
    pub(crate) htmx: Option<(&'a str, &'a str)>,
    /// The format of an [`FieldKind::Otp`] field.
    pub(crate) otp: OtpFormat,
}

#[cfg(feature = "maud")]
impl<'a> FieldSpec<'a> {
    pub(crate) const fn new(kind: FieldKind, field: &'a str, label: &'a str) -> Self {
        Self {
            kind,
            field,
            name: None,
            label,
            value: None,
            selected: &[],
            checked: false,
            step: None,
            choices: SelectChoices::None,
            groups: SelectGroups::None,
            htmx: None,
            otp: OtpFormat::digits(6),
        }
    }
}
