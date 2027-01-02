//! Date and time parsing, deserializers and inputs.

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

/// The wall-clock date and time written in `raw`, ignoring any offset: a
/// bare date (midnight), an offsetless date-time, or one with a `Z` or
/// `±HH:MM` offset. A space separator, as some database drivers print, is
/// accepted too.
#[cfg(feature = "maud")]
pub(super) fn stored_wall_clock(raw: &str) -> Option<jiff::civil::DateTime> {
    let pieces = jiff::fmt::temporal::Pieces::parse(raw).ok()?;
    let time = pieces.time().unwrap_or(jiff::civil::Time::midnight());
    Some(pieces.date().to_datetime(time))
}

/// Normalize a stored date/datetime string into `YYYY-MM-DD`, the shape the
/// HTML `<input type="date">` control requires.
///
/// Accepts a bare date, a full RFC 3339 timestamp (with offset/`Z`), or a
/// civil datetime, and keeps just the date component as written. Falls back
/// to the input unchanged when none of those shapes match (e.g. an empty
/// string).
#[cfg(feature = "maud")]
pub(super) fn normalize_date_value(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    stored_wall_clock(raw).map_or_else(|| raw.to_owned(), |dt| dt.date().to_string())
}

/// Normalize a stored datetime string into a shape the HTML `<input
/// type="datetime-local">` control accepts (`YYYY-MM-DDTHH:MM:SS[.fff]`).
/// Browsers silently reject RFC 3339 timestamps carrying a `Z`/offset
/// suffix.
///
/// **Seconds always written.** The value is printed with its seconds, and its
/// fraction when non-zero.
///
/// **Milliseconds at most.** HTML allows 3 digits of fraction. A browser
/// shows an empty field for a longer one, and a save would then erase the
/// stored value. So digits past the millisecond are cut, not rounded: an
/// untouched submission decodes back to the same millisecond, and a save
/// drops what was below it.
///
/// **Wall-clock preserved.** For RFC 3339 input with an explicit offset, the
/// offset is dropped but the local clock components are kept as-is (no
/// conversion to UTC) — the datetime-local input has no timezone concept, so
/// shifting the clock would mutate the value on a no-op save.
#[cfg(feature = "maud")]
pub(super) fn normalize_datetime_local_value(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    stored_wall_clock(raw)
        .and_then(|dt| dt.with().microsecond(0).nanosecond(0).build().ok())
        .map_or_else(|| raw.to_owned(), |dt| dt.to_string())
}

/// Parse the offsetless HTML `datetime-local` shape
/// `YYYY-MM-DDTHH:MM[:SS[.f]]`. Browsers omit the seconds at minute
/// granularity, so both forms are read.
pub(super) fn parse_datetime_local(raw: &str) -> Result<jiff::civil::DateTime, jiff::Error> {
    jiff::civil::DateTime::strptime("%Y-%m-%dT%H:%M:%S%.f", raw)
        .or_else(|_| jiff::civil::DateTime::strptime("%Y-%m-%dT%H:%M", raw))
}

/// Parse a submitted datetime string into a [`jiff::Timestamp`], accepting
/// both wire shapes the same struct has to serve:
///
/// - RFC 3339 with an explicit offset (JSON API bodies) — the offset is
///   honored;
/// - the offsetless HTML `datetime-local` shape `YYYY-MM-DDTHH:MM[:SS[.f]]`
///   (browser form posts) — interpreted as UTC wall-clock time.
pub(super) fn parse_datetime_local_or_rfc3339_utc(
    raw: &str,
) -> Result<jiff::Timestamp, jiff::Error> {
    if let Ok(ts) = raw.parse::<jiff::Timestamp>() {
        return Ok(ts);
    }
    parse_datetime_local(raw).and_then(|dt| jiff::tz::TimeZone::UTC.to_timestamp(dt))
}

/// The server's own time zone, which a `datetime-local` value submitted for a
/// [`jiff::ZonedDateTime`] field is read in.
#[allow(
    clippy::disallowed_methods,
    reason = "a ZonedDateTime form field is defined as the server's local wall clock"
)]
pub(super) fn server_time_zone() -> jiff::tz::TimeZone {
    jiff::tz::TimeZone::system()
}

/// Parse a submitted datetime string into a [`jiff::ZonedDateTime`] in the
/// server's time zone, accepting both wire shapes the same struct has to
/// serve:
///
/// - RFC 3339 with an explicit offset (JSON API bodies) — the offset is
///   honored and the instant converted to the server's zone;
/// - the offsetless HTML `datetime-local` shape `YYYY-MM-DDTHH:MM[:SS[.f]]`
///   (browser form posts) — interpreted as wall-clock time in the server's
///   zone. A wall clock repeated by a DST fall-back transition maps to the
///   **earlier** of the two instants (deterministic rather than rejected); a
///   wall clock skipped by a spring-forward transition has no corresponding
///   instant and errors.
pub(super) fn parse_datetime_local_or_rfc3339_local(
    raw: &str,
) -> Result<jiff::ZonedDateTime, String> {
    let zone = server_time_zone();
    if let Ok(ts) = raw.parse::<jiff::Timestamp>() {
        return Ok(ts.to_zoned_datetime(zone));
    }
    let dt = parse_datetime_local(raw).map_err(|e| e.to_string())?;
    let ambiguous = zone.into_ambiguous_zoned_datetime(dt);
    if matches!(ambiguous.offset(), jiff::tz::AmbiguousOffset::Gap { .. }) {
        return Err(format!(
            "local time {dt} does not exist in the server's timezone (skipped by a DST transition)"
        ));
    }
    ambiguous.earlier().map_err(|e| e.to_string())
}

/// Deserialize an HTML `datetime-local` submission into a
/// [`jiff::Timestamp`], treating an offsetless submitted wall-clock value as
/// UTC.
///
/// RFC 3339 input with an explicit offset is also accepted, so a struct that
/// doubles as a JSON API body keeps decoding.
///
/// `<input type="datetime-local">` has no timezone concept, so [`datetime_input`]
/// necessarily strips any offset when rendering a `Timestamp` field's
/// current value — the browser then posts back an offsetless string (e.g.
/// `2024-03-15T10:30:56`). The *default* `Deserialize` for `Timestamp`
/// requires an RFC 3339 offset and rejects that string on every submission.
/// The `#[model]`-generated `NewX` insert struct attaches this deserializer
/// to non-nullable `Timestamp` columns automatically (and
/// [`deserialize_datetime_local_utc_option`] to nullable ones); attach it
/// yourself on any hand-written form struct with a `Timestamp` field
/// rendered via `datetime_input`:
///
/// ```rust,ignore
/// #[derive(serde::Deserialize)]
/// struct EventForm {
///     #[serde(deserialize_with = "autumn_web::form::deserialize_datetime_local_utc")]
///     starts_at: autumn_web::time::Timestamp,
/// }
/// ```
///
/// `civil::DateTime` fields don't need an offset, but still benefit from
/// [`deserialize_naive_datetime_local`] as a defensive measure — see its doc
/// comment.
///
/// # Errors
///
/// Returns a deserializer error when the submitted value is neither a valid
/// `YYYY-MM-DDTHH:MM[:SS[.f]]` local datetime string nor a valid RFC 3339
/// timestamp.
pub fn deserialize_datetime_local_utc<'de, D>(deserializer: D) -> Result<jiff::Timestamp, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = <String as serde::Deserialize>::deserialize(deserializer)?;
    parse_datetime_local_or_rfc3339_utc(&raw).map_err(serde::de::Error::custom)
}

/// `Option<Timestamp>` counterpart to [`deserialize_datetime_local_utc`], for
/// a nullable field — an absent, `null`, or empty submitted value decodes as
/// `None`.
///
/// Like the required variant, both the offsetless `datetime-local` shape
/// (interpreted as UTC) and RFC 3339 (offset honored) are accepted.
///
/// Pair it with `#[serde(default)]`: `deserialize_with` disables serde's
/// implicit missing-`Option`-field-is-`None` handling, and `default` restores
/// it (the `#[model]`-generated `NewX` struct emits both).
///
/// # Errors
///
/// Returns a deserializer error when a non-empty submitted value is neither
/// a valid `YYYY-MM-DDTHH:MM[:SS[.f]]` local datetime string nor a valid
/// RFC 3339 timestamp.
pub fn deserialize_datetime_local_utc_option<'de, D>(
    deserializer: D,
) -> Result<Option<jiff::Timestamp>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = <Option<String> as serde::Deserialize>::deserialize(deserializer)?;
    match raw {
        Some(s) if !s.is_empty() => parse_datetime_local_or_rfc3339_utc(&s)
            .map(Some)
            .map_err(serde::de::Error::custom),
        _ => Ok(None),
    }
}

/// Deserialize an HTML `datetime-local` submission into a
/// [`jiff::ZonedDateTime`] in the server's time zone, treating an offsetless
/// submitted wall-clock value as the server's local time.
///
/// RFC 3339 input with an explicit offset is also accepted (the instant is
/// converted to the server's zone), so a struct that doubles as a JSON API
/// body keeps decoding.
///
/// This is the `ZonedDateTime` counterpart to
/// [`deserialize_datetime_local_utc`] — see its doc comment for why derived
/// forms need a datetime-local-tolerant deserializer at all. The
/// `#[model]`-generated `NewX` insert struct attaches this deserializer to
/// non-nullable `ZonedDateTime` fields automatically (and
/// [`deserialize_datetime_local_local_option`] to nullable ones); attach it
/// yourself on any hand-written form struct with a `ZonedDateTime` field
/// rendered via [`datetime_input`].
///
/// **DST edge cases** (the submitted wall clock has no offset, so the zone
/// decides which instant it names): a wall clock that occurs twice because
/// of a fall-back transition maps to the **earlier** of the two instants —
/// deterministic, rather than rejecting the submission; a wall clock skipped
/// by a spring-forward transition names no instant at all and is rejected as
/// a decode error.
///
/// # Errors
///
/// Returns a deserializer error when the submitted value is neither a valid
/// `YYYY-MM-DDTHH:MM[:SS[.f]]` local datetime string nor a valid RFC 3339
/// timestamp, or when the offsetless wall clock falls in a DST gap of the
/// server's zone.
pub fn deserialize_datetime_local_local<'de, D>(
    deserializer: D,
) -> Result<jiff::ZonedDateTime, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = <String as serde::Deserialize>::deserialize(deserializer)?;
    parse_datetime_local_or_rfc3339_local(&raw).map_err(serde::de::Error::custom)
}

/// `Option<ZonedDateTime>` counterpart to
/// [`deserialize_datetime_local_local`], for a nullable field — an absent,
/// `null`, or empty submitted value decodes as `None`.
///
/// Like the required variant, both the offsetless `datetime-local` shape
/// (interpreted as the server's local wall clock; DST-ambiguous values map
/// to the earlier instant, DST-skipped values error) and RFC 3339 (converted
/// to the server's zone) are accepted.
///
/// Pair it with `#[serde(default)]`: `deserialize_with` disables serde's
/// implicit missing-`Option`-field-is-`None` handling, and `default` restores
/// it (the `#[model]`-generated `NewX` struct emits both).
///
/// # Errors
///
/// Returns a deserializer error when a non-empty submitted value is neither
/// a valid `YYYY-MM-DDTHH:MM[:SS[.f]]` local datetime string nor a valid
/// RFC 3339 timestamp, or when the offsetless wall clock falls in a DST gap
/// of the server's zone.
pub fn deserialize_datetime_local_local_option<'de, D>(
    deserializer: D,
) -> Result<Option<jiff::ZonedDateTime>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = <Option<String> as serde::Deserialize>::deserialize(deserializer)?;
    match raw {
        Some(s) if !s.is_empty() => parse_datetime_local_or_rfc3339_local(&s)
            .map(Some)
            .map_err(serde::de::Error::custom),
        _ => Ok(None),
    }
}

/// Deserialize an HTML `datetime-local` submission into a
/// [`jiff::civil::DateTime`].
///
/// The *pre-filled* value [`datetime_input`] renders always includes seconds
/// (see `normalize_datetime_local_value`). But a value the user actively
/// edits through the browser's native picker isn't guaranteed to include
/// them (`step="any"` only requests that the control *allow* seconds; it
/// doesn't guarantee every browser's UI captures them). This deserializer
/// reads both forms and nothing looser: no offset, no bare date. The
/// `#[model]`-generated `NewX` insert struct attaches it to non-nullable
/// `civil::DateTime` columns automatically (and
/// [`deserialize_naive_datetime_local_option`] to nullable ones); attach it
/// yourself on hand-written form structs:
///
/// ```rust,ignore
/// #[derive(serde::Deserialize)]
/// struct EventForm {
///     #[serde(deserialize_with = "autumn_web::form::deserialize_naive_datetime_local")]
///     starts_at: autumn_web::time::civil::DateTime,
/// }
/// ```
///
/// # Errors
///
/// Returns a deserializer error when the submitted value isn't a valid
/// `YYYY-MM-DDTHH:MM[:SS[.f]]` local datetime string.
pub fn deserialize_naive_datetime_local<'de, D>(
    deserializer: D,
) -> Result<jiff::civil::DateTime, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = <String as serde::Deserialize>::deserialize(deserializer)?;
    parse_datetime_local(&raw).map_err(serde::de::Error::custom)
}

/// `Option<civil::DateTime>` counterpart to
/// [`deserialize_naive_datetime_local`], for a nullable field — an absent,
/// `null`, or empty submitted value decodes as `None`.
///
/// Pair it with `#[serde(default)]`: `deserialize_with` disables serde's
/// implicit missing-`Option`-field-is-`None` handling, and `default` restores
/// it (the `#[model]`-generated `NewX` struct emits both).
///
/// # Errors
///
/// Returns a deserializer error when a non-empty submitted value isn't a
/// valid `YYYY-MM-DDTHH:MM[:SS[.f]]` local datetime string.
pub fn deserialize_naive_datetime_local_option<'de, D>(
    deserializer: D,
) -> Result<Option<jiff::civil::DateTime>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = <Option<String> as serde::Deserialize>::deserialize(deserializer)?;
    match raw {
        Some(s) if !s.is_empty() => parse_datetime_local(&s)
            .map(Some)
            .map_err(serde::de::Error::custom),
        _ => Ok(None),
    }
}

/// Render a labeled `<input type="date">` tied to a changeset field.
///
/// The current value is normalized via `normalize_date_value` to the
/// `YYYY-MM-DD` shape HTML5 date pickers require, regardless of whether the
/// underlying field serializes as a bare date or a full timestamp. Wraps in
/// `<div id="{field}-field">` for stable htmx targeting. ARIA annotations
/// behave identically to [`text_input`].
///
/// [`text_input`]: super::text_inputs::text_input
#[cfg(feature = "maud")]
#[must_use]
pub fn date_input<T: Serialize>(changeset: &Changeset<T>, field: &str, label: &str) -> maud::Html {
    date_input_with(changeset, field, label, &FieldOptions::new())
}

/// [`date_input`] with a hint and typed attributes. See [`FieldOptions`].
#[cfg(feature = "maud")]
#[must_use]
pub fn date_input_with<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    options: &FieldOptions<'_>,
) -> maud::Html {
    let value = normalize_date_value(&changeset.field_value(field).unwrap_or_default());
    let spec = FieldSpec {
        value: Some(&value),
        ..FieldSpec::new(FieldKind::Date, field, label)
    };
    render_field(&spec, changeset.errors_for(field), options)
}

/// Render a labeled `<input type="date">` for a required field.
///
/// Identical to [`date_input`] but adds `aria-required="true"` and the HTML
/// `required` attribute, giving both AT users and browser-native validation
/// the required-field signal without relying solely on color.
#[cfg(feature = "maud")]
#[must_use]
pub fn required_date_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
) -> maud::Html {
    date_input_with(changeset, field, label, &FieldOptions::new().required())
}

/// Render a labeled `<input type="datetime-local">` tied to a changeset
/// field (`civil::DateTime`, `Timestamp` or `ZonedDateTime`).
///
/// The current value is normalized via `normalize_datetime_local_value` to
/// the shape HTML5 datetime pickers require, always with its seconds and
/// keeping a fraction to the millisecond. HTML allows no more digits, and a
/// browser shows an empty field for a longer fraction. So an untouched
/// submission decodes back to the same millisecond, and a save drops any
/// microseconds the stored value had. Renders `step="any"` so a
/// value carrying seconds doesn't fail the browser's step-mismatch
/// constraint validation (the default step is minute-granularity). Wraps in
/// `<div id="{field}-field">` for stable htmx targeting. ARIA annotations
/// behave identically to [`text_input`].
///
/// # Attach a `deserialize_with` matching the field's type
///
/// `<input type="datetime-local">` has no timezone concept, so the value
/// this renders for a `Timestamp` field never carries an offset — the
/// default `Deserialize` for `Timestamp` requires one and rejects the
/// submission. Attach [`deserialize_datetime_local_utc`] (or
/// [`deserialize_datetime_local_utc_option`] for `Option<Timestamp>`) via
/// `#[serde(deserialize_with = "...")]` on that field. `ZonedDateTime`
/// fields have the same problem and take
/// [`deserialize_datetime_local_local`] (or its `_option` variant), which
/// interprets the offsetless wall clock in the server's zone.
///
/// `civil::DateTime` fields don't hit that offset problem, but a value the
/// user actively edits through the browser's native picker isn't guaranteed
/// to include seconds (unlike the always-seconds-inclusive pre-filled
/// value). Attach [`deserialize_naive_datetime_local`] (or
/// [`deserialize_naive_datetime_local_option`] for
/// `Option<civil::DateTime>`), which reads exactly the two shapes the
/// control posts.
///
/// [`text_input`]: super::text_inputs::text_input
#[cfg(feature = "maud")]
#[must_use]
pub fn datetime_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
) -> maud::Html {
    datetime_input_with(changeset, field, label, &FieldOptions::new())
}

/// [`datetime_input`] with a hint and typed attributes. See [`FieldOptions`].
#[cfg(feature = "maud")]
#[must_use]
pub fn datetime_input_with<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
    options: &FieldOptions<'_>,
) -> maud::Html {
    let value = normalize_datetime_local_value(&changeset.field_value(field).unwrap_or_default());
    let spec = FieldSpec {
        value: Some(&value),
        step: Some("any"),
        ..FieldSpec::new(FieldKind::DateTime, field, label)
    };
    render_field(&spec, changeset.errors_for(field), options)
}

/// Render a labeled `<input type="datetime-local">` for a required field.
///
/// Identical to [`datetime_input`] but adds `aria-required="true"` and the
/// HTML `required` attribute, giving both AT users and browser-native
/// validation the required-field signal without relying solely on color.
#[cfg(feature = "maud")]
#[must_use]
pub fn required_datetime_input<T: Serialize>(
    changeset: &Changeset<T>,
    field: &str,
    label: &str,
) -> maud::Html {
    datetime_input_with(changeset, field, label, &FieldOptions::new().required())
}
