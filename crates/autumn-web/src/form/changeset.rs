//! `Changeset<T>`: submitted values and field errors.

use serde::Serialize;
use std::collections::HashMap;
use std::sync::OnceLock;

// ── Changeset<T> ───────────────────────────────────────────────────

/// Carries submitted form values and per-field validation errors.
///
/// Analogous to `Ecto.Changeset` in Phoenix or `errors[:field]` in Rails.
///
/// Obtain a `Changeset` from:
/// - [`Changeset::new`] for a blank/valid changeset
/// - [`IntoChangeset::into_changeset`] after manual construction
/// - The [`ChangesetForm`] axum extractor (preferred)
///
/// [`IntoChangeset::into_changeset`]: super::into_changeset::IntoChangeset::into_changeset
/// [`ChangesetForm`]: super::changeset_form::ChangesetForm
pub struct Changeset<T> {
    data: T,
    errors: HashMap<String, Vec<String>>,
    /// Lazily-computed `serde_json::to_value(&data)`, shared across every
    /// [`Self::field_value`] call on this changeset instead of re-serializing
    /// the whole record per field. A form with N fields previously paid a
    /// full-struct serialization N times over — once per rendered input — for
    /// each render.
    ///
    /// Boxed rather than a bare `OnceLock<serde_json::Value>`: an inline
    /// `Value` pushes `Changeset` (and therefore `Result<T, Changeset<T>>` in
    /// [`Self::into_valid`]) over clippy's `result_large_err` threshold.
    ///
    /// A snapshot, not a live view: if `T` holds interior-mutable fields
    /// (`RefCell`, `Mutex`, `Atomic*`, …) mutated through the shared
    /// reference [`Self::data`] hands out, a `field_value` call made before
    /// that mutation poisons every later call on the same `Changeset` with
    /// the pre-mutation value — `serde_json::to_value(&self.data)` used to
    /// re-run, and would have observed it, on every call. `Changeset` is
    /// documented and universally used as build-once-render-once submitted
    /// form data (see every call site of `field_value`/`data`), which has no
    /// interior mutability and no reason to mutate between renders, so this
    /// is a real but currently theoretical caveat rather than an active bug.
    ///
    /// Deliberately excluded from [`Debug`](std::fmt::Debug) (see the manual
    /// impl below): it holds a raw `serde_json` snapshot of every
    /// serializable field, which would bypass any redaction a caller's own
    /// `Debug` impl on `T` applies to a field `Serialize` still includes
    /// (e.g. a password field masked in `Debug` output but still submitted
    /// and therefore serialized) — deriving `Debug` here would print that
    /// unredacted snapshot alongside `T`'s redacted one, and would only start
    /// doing so once some `field_value` call happened to fill the cache,
    /// making the leak initialization-order-dependent as well.
    field_value_cache: OnceLock<Box<serde_json::Value>>,
}

#[allow(
    clippy::missing_fields_in_debug,
    reason = "field_value_cache is deliberately omitted — see its doc comment"
)]
impl<T: std::fmt::Debug> std::fmt::Debug for Changeset<T> {
    /// Mirrors the pre-cache derived output exactly (`data` and `errors`
    /// only): the cache field's own doc comment explains why it must never
    /// appear here.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Changeset")
            .field("data", &self.data)
            .field("errors", &self.errors)
            .finish()
    }
}

impl<T> Changeset<T> {
    /// Create a changeset with no errors (valid state).
    pub fn new(data: T) -> Self {
        Self {
            data,
            errors: HashMap::new(),
            field_value_cache: OnceLock::new(),
        }
    }

    /// Create a changeset pre-loaded with field-level errors.
    pub const fn from_errors(data: T, errors: HashMap<String, Vec<String>>) -> Self {
        Self {
            data,
            errors,
            field_value_cache: OnceLock::new(),
        }
    }

    /// Returns `true` when there are no field-level errors.
    pub fn is_valid(&self) -> bool {
        self.errors.is_empty()
    }

    /// Returns the validation messages for `field`, or an empty slice.
    pub fn errors_for(&self, field: &str) -> &[String] {
        self.errors.get(field).map_or(&[], Vec::as_slice)
    }

    /// Returns every field-level error keyed by field name.
    ///
    /// Iteration order is unspecified (it is a [`HashMap`]); callers that render
    /// a stable list (e.g. [`crate::widgets::error_summary`]) should sort. Used
    /// by the error-summary widget to enumerate all messages without the caller
    /// needing to know the field set in advance.
    #[must_use]
    pub const fn all_errors(&self) -> &HashMap<String, Vec<String>> {
        &self.errors
    }

    /// Unwrap the inner data regardless of validity.
    pub fn into_inner(self) -> T {
        self.data
    }

    /// Consume the changeset, returning `Ok(T)` if valid or `Err(self)` if not.
    ///
    /// # Errors
    ///
    /// Returns `Err(self)` when there are field-level validation errors.
    pub fn into_valid(self) -> Result<T, Self> {
        if self.is_valid() {
            Ok(self.data)
        } else {
            Err(self)
        }
    }

    /// Shared reference to the inner data.
    pub const fn data(&self) -> &T {
        &self.data
    }

    /// All field errors as a map (field name → list of messages).
    pub const fn errors(&self) -> &HashMap<String, Vec<String>> {
        &self.errors
    }

    /// Record one more error message against `field`, keeping any already
    /// there.
    ///
    /// Appends rather than replaces, so a field that failed a
    /// `#[validate(...)]` rule *and* carried unstorable input shows both
    /// messages. Adding any error makes the changeset invalid.
    ///
    /// Used by [`ChangesetForm`] to attach the
    /// [`NUL_CHARACTER_FIELD_ERROR`] a validator cannot see, and available to
    /// handlers that need to fold a post-decode failure (a uniqueness check
    /// that only the database can answer, say) back into the form round-trip.
    ///
    /// [`ChangesetForm`]: super::changeset_form::ChangesetForm
    /// [`NUL_CHARACTER_FIELD_ERROR`]: super::nul_bytes::NUL_CHARACTER_FIELD_ERROR
    pub fn add_error(&mut self, field: impl Into<String>, message: impl Into<String>) {
        self.errors
            .entry(field.into())
            .or_default()
            .push(message.into());
    }
}

impl<T: Serialize> Changeset<T> {
    /// Serialize the value of `field` from the inner data to a `String`.
    ///
    /// Used by rendering helpers to re-populate `<input value="…">` after a
    /// failed submission.  Returns `None` for missing or non-scalar fields.
    ///
    /// The serialization is cached on first call and reused by later calls on
    /// the same `Changeset`, rather than re-run per call. This is a snapshot:
    /// if `T` holds interior-mutable fields mutated through the shared
    /// reference [`Self::data`] hands out, a call made before that mutation
    /// makes every later call on this `Changeset` observe the pre-mutation
    /// value instead of the current one.
    pub fn field_value(&self, field: &str) -> Option<String> {
        let json = self.field_value_cache.get_or_init(|| {
            Box::new(serde_json::to_value(&self.data).unwrap_or(serde_json::Value::Null))
        });
        json_scalar_to_string(json.get(field)?)
    }

    /// Every value of `field` as strings, for multi-value controls (issue
    /// #3394).
    ///
    /// A sequence field (`Vec<T>`, `HashSet<T>`) gives one string per scalar
    /// element. A scalar field gives one string. A missing or `None` field
    /// gives an empty list.
    pub fn field_values(&self, field: &str) -> Vec<String> {
        let json = self.field_value_cache.get_or_init(|| {
            Box::new(serde_json::to_value(&self.data).unwrap_or(serde_json::Value::Null))
        });
        match json.get(field) {
            Some(serde_json::Value::Array(items)) => {
                items.iter().filter_map(json_scalar_to_string).collect()
            }
            Some(value) => json_scalar_to_string(value).into_iter().collect(),
            None => Vec::new(),
        }
    }
}

/// A string, number or bool as text. Any other JSON value is `None`.
pub(super) fn json_scalar_to_string(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}
