//! Text formats that stay byte-identical across the move to `jiff`.
//!
//! Framework code writes timestamps into places where every byte matters:
//! JSON on the wire, `SQLite` `TEXT` columns compared as strings, hash
//! preimages, HTTP headers and mail headers. `jiff`'s own printers differ from
//! the bytes those places already hold in a few spots: it trims every trailing
//! zero of a fraction (`.1`, not `.100`), it prints `Z` where an RFC 3339
//! offset was `+00:00`, and its RFC 2822 printer writes `-0000` for UTC. The
//! helpers here reproduce the established formats exactly:
//!
//! - [`rfc3339`] / [`rfc3339_opts`]: `2024-01-02T03:04:05.100+00:00`, with the
//!   fraction in groups of 0, 3, 6 or 9 digits ([`Digits::AutoSi`]) or fixed.
//! - [`rfc2822`]: `Tue, 2 Jan 2024 03:04:05 +0000` (day not zero-padded).
//! - [`http_date`]: `Tue, 02 Jan 2024 03:04:05 GMT` (RFC 9110 IMF-fixdate).
//! - [`sqlite_text`] / [`sqlite_naive_text`]: `2024-01-02 03:04:05.100+00:00`
//!   and `2024-01-02 03:04:05.100`, which sort correctly as text.
//! - [`serde_autosi`] / [`serde_autosi_option`]: serde adapters that write
//!   `2024-01-02T03:04:05.100Z` and read anything `jiff` parses.
//! - [`ChronoJson`]: a `Serialize` wrapper that writes a `Timestamp`,
//!   `civil::DateTime`, `civil::Date` or `civil::Time` (or an `Option` of one)
//!   in the text `chrono`'s serde wrote for the type it replaced.
//!
//! Year handling follows the established RFC 3339 writer: years `0..=9999`
//! print as four digits, any other year with an explicit sign (`-0001`).
//!
//! These helpers never fail and never panic.

// autumn-panic-gate: request-path module — production code path must be panic-free.
// See CONTRIBUTING.md "Request-path panic gate". Justify exceptions with
// #[allow(clippy::<lint>, reason = "…")] at the narrowest scope.
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented,
        clippy::indexing_slicing,
        clippy::string_slice,
        clippy::arithmetic_side_effects,
    )
)]

use std::fmt::Write as _;

use jiff::Timestamp;
use jiff::civil;
use jiff::tz::Offset;

/// How many fractional-second digits [`rfc3339_opts`] writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Digits {
    /// No fraction: `03:04:05`.
    Secs,
    /// Always three digits, truncated: `03:04:05.100`.
    Millis,
    /// Always six digits, truncated: `03:04:05.100000`.
    Micros,
    /// Always nine digits: `03:04:05.100000000`.
    Nanos,
    /// The shortest of 0, 3, 6 or 9 digits that holds the value exactly:
    /// `03:04:05`, `03:04:05.100`, `03:04:05.100200`, `03:04:05.100200300`.
    AutoSi,
}

/// `ts` as RFC 3339 with a `+00:00` offset and [`Digits::AutoSi`] fraction,
/// e.g. `2024-01-02T03:04:05.100+00:00`.
#[must_use]
pub fn rfc3339(ts: Timestamp) -> String {
    rfc3339_opts(ts, Digits::AutoSi, false)
}

/// `ts` as RFC 3339 with the chosen fraction width. `use_z` writes `Z` for
/// the UTC offset, otherwise `+00:00`.
#[must_use]
pub fn rfc3339_opts(ts: Timestamp, digits: Digits, use_z: bool) -> String {
    rfc3339_text(ts, digits, use_z).as_str().to_owned()
}

/// [`rfc3339_opts`] on the stack.
fn rfc3339_text(ts: Timestamp, digits: Digits, use_z: bool) -> TimeText {
    let mut out = civil_text(Offset::UTC.to_datetime(ts), b'T', digits);
    out.push(if use_z { b"Z" } else { b"+00:00" });
    out
}

/// `ts` as RFC 2822 in UTC, e.g. `Tue, 2 Jan 2024 03:04:05 +0000`.
///
/// The day of the month is not zero-padded, and the offset is `+0000`. RFC
/// 2822 only covers years `0..=9999`; any other year is written with its sign
/// so the output stays readable instead of failing.
#[must_use]
pub fn rfc2822(ts: Timestamp) -> String {
    let dt = Offset::UTC.to_datetime(ts);
    let mut out = String::with_capacity(31);
    out.push_str(weekday_abbrev(dt.weekday()));
    out.push_str(", ");
    let _ = write!(out, "{}", dt.day());
    out.push(' ');
    out.push_str(month_abbrev(dt.month()));
    out.push(' ');
    write_year(&mut out, dt.year());
    let _ = write!(
        out,
        " {:02}:{:02}:{:02} +0000",
        dt.hour(),
        dt.minute(),
        dt.second()
    );
    out
}

/// `ts` as an HTTP date (RFC 9110 IMF-fixdate), e.g.
/// `Tue, 02 Jan 2024 03:04:05 GMT`.
#[must_use]
pub fn http_date(ts: Timestamp) -> String {
    let dt = Offset::UTC.to_datetime(ts);
    let mut out = String::with_capacity(29);
    out.push_str(weekday_abbrev(dt.weekday()));
    let _ = write!(out, ", {:02} ", dt.day());
    out.push_str(month_abbrev(dt.month()));
    out.push(' ');
    write_year(&mut out, dt.year());
    let _ = write!(
        out,
        " {:02}:{:02}:{:02} GMT",
        dt.hour(),
        dt.minute(),
        dt.second()
    );
    out
}

/// `ts` as `SQLite` `TEXT` for a timezone-aware column, e.g.
/// `2024-01-02 03:04:05.100+00:00`.
///
/// A space separates date and time, the fraction is [`Digits::AutoSi`], and
/// the offset is always `+00:00`. Values in this shape sort correctly as text,
/// so `SQLite` range comparisons on the column keep working.
#[must_use]
pub fn sqlite_text(ts: Timestamp) -> String {
    let mut out = civil_text(Offset::UTC.to_datetime(ts), b' ', Digits::AutoSi);
    out.push(b"+00:00");
    out.as_str().to_owned()
}

/// `dt` as `SQLite` `TEXT` for a timezone-naive column, e.g.
/// `2024-01-02 03:04:05.100`: [`sqlite_text`] without the offset.
#[must_use]
pub fn sqlite_naive_text(dt: civil::DateTime) -> String {
    civil_text(dt, b' ', Digits::AutoSi).as_str().to_owned()
}

/// Serde adapter for a [`Timestamp`] that writes RFC 3339 with `Z` and a
/// [`Digits::AutoSi`] fraction (`2024-01-02T03:04:05.100Z`).
///
/// Use it with `#[serde(with = "autumn_web::time::compat::serde_autosi")]`.
/// Reading accepts anything [`Timestamp`]'s parser accepts: `Z` or a numeric
/// offset, a `T` or space separator, and any fraction up to nine digits.
pub mod serde_autosi {
    use jiff::Timestamp;
    use serde::{Deserialize as _, Deserializer, Serializer};

    /// Write `ts` as `2024-01-02T03:04:05.100Z`.
    ///
    /// # Errors
    ///
    /// Returns the serializer's own error.
    pub fn serialize<S: Serializer>(ts: &Timestamp, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(super::rfc3339_text(*ts, super::Digits::AutoSi, true).as_str())
    }

    /// Read a timestamp from an RFC 3339 / RFC 9557 string.
    ///
    /// # Errors
    ///
    /// Returns an error when the input is not a string `jiff` can parse as a
    /// timestamp.
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Timestamp, D::Error> {
        Timestamp::deserialize(deserializer)
    }
}

/// [`serde_autosi`] for an `Option<Timestamp>`: `None` is `null`.
///
/// Combine with `#[serde(default)]` when the field may be absent.
pub mod serde_autosi_option {
    use jiff::Timestamp;
    use serde::{Deserialize as _, Deserializer, Serializer};

    /// Write `Some(ts)` as `2024-01-02T03:04:05.100Z` and `None` as `null`.
    ///
    /// # Errors
    ///
    /// Returns the serializer's own error.
    pub fn serialize<S: Serializer>(
        ts: &Option<Timestamp>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match ts {
            Some(ts) => serializer
                .serialize_some(super::rfc3339_text(*ts, super::Digits::AutoSi, true).as_str()),
            None => serializer.serialize_none(),
        }
    }

    /// Read an optional timestamp; `null` is `None`.
    ///
    /// # Errors
    ///
    /// Returns an error when a present value is not a string `jiff` can parse
    /// as a timestamp.
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Timestamp>, D::Error> {
        Option::<Timestamp>::deserialize(deserializer)
    }
}

/// Serializes a `jiff` time value in the text `chrono`'s serde impls wrote for
/// the type it replaced.
///
/// `#[model]`'s durable codec writes each time column through this, so a
/// ledger snapshot or commit-hook payload stays byte-identical across the
/// move from `chrono` to `jiff`, and `ledger_verify` compares an unchanged row
/// equal to a head written before that move.
///
/// | Type                     | Written as                       | `chrono` type it matches |
/// | ------------------------ | -------------------------------- | ------------------------ |
/// | [`Timestamp`]            | `2024-01-02T03:04:05.120Z`       | `DateTime<Utc>`          |
/// | [`civil::DateTime`]      | `2024-01-02T03:04:05.120`        | `NaiveDateTime`          |
/// | [`civil::Time`]          | `03:04:05.120`                   | `NaiveTime`              |
/// | [`civil::Date`]          | `2024-01-02`                     | `NaiveDate`              |
///
/// The fraction is [`Digits::AutoSi`]. `jiff`'s own serde writes the shortest
/// fraction (`.12`). An `Option` of any of these writes `null` for `None`.
///
/// A year outside `0..=9999` is written in `jiff`'s own form (`-000001`), not
/// `chrono`'s (`-0001`): `jiff` cannot read the shorter form back, and the
/// codec has to round-trip.
#[derive(Debug, Clone, Copy)]
pub struct ChronoJson<'a, T>(pub &'a T);

impl serde::Serialize for ChronoJson<'_, Timestamp> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let ts = *self.0;
        if four_digit_year(Offset::UTC.to_datetime(ts).year()) {
            serializer.serialize_str(rfc3339_text(ts, Digits::AutoSi, true).as_str())
        } else {
            ts.serialize(serializer)
        }
    }
}

impl serde::Serialize for ChronoJson<'_, civil::DateTime> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let dt = *self.0;
        if four_digit_year(dt.year()) {
            serializer.serialize_str(civil_text(dt, b'T', Digits::AutoSi).as_str())
        } else {
            dt.serialize(serializer)
        }
    }
}

impl serde::Serialize for ChronoJson<'_, civil::Time> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let t = *self.0;
        let mut out = TimeText::new();
        out.push_clock(t);
        out.push_fraction(t, Digits::AutoSi);
        serializer.serialize_str(out.as_str())
    }
}

impl serde::Serialize for ChronoJson<'_, civil::Date> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // `jiff` and `chrono` agree on `YYYY-MM-DD` for every four-digit year.
        self.0.serialize(serializer)
    }
}

macro_rules! chrono_json_option {
    ($($ty:ty),* $(,)?) => {$(
        impl serde::Serialize for ChronoJson<'_, Option<$ty>> {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                match self.0 {
                    Some(value) => serializer.serialize_some(&ChronoJson(value)),
                    None => serializer.serialize_none(),
                }
            }
        }
    )*};
}

chrono_json_option!(Timestamp, civil::DateTime, civil::Time, civil::Date);

/// Whether `year` prints as four digits in both `jiff` and `chrono`.
fn four_digit_year(year: i16) -> bool {
    (0..=9999).contains(&year)
}

/// `YYYY-MM-DD<sep>HH:MM:SS[.fraction]`.
fn civil_text(dt: civil::DateTime, sep: u8, digits: Digits) -> TimeText {
    let mut out = TimeText::new();
    out.push_date(dt.date());
    out.push(&[sep]);
    out.push_clock(dt.time());
    out.push_fraction(dt.time(), digits);
    out
}

/// The text of one time value, on the stack.
///
/// A JSON list writes a timestamp or two for each row, so this path uses
/// neither the heap nor `core::fmt`.
struct TimeText {
    bytes: [u8; Self::CAPACITY],
    len: usize,
}

impl TimeText {
    /// The longest text: `-9999-01-02T01:59:59.999999999+00:00`.
    const CAPACITY: usize = 36;

    const fn new() -> Self {
        Self {
            bytes: [0; Self::CAPACITY],
            len: 0,
        }
    }

    /// Append `text`. No caller writes past [`Self::CAPACITY`].
    fn push(&mut self, text: &[u8]) {
        let end = self.len.saturating_add(text.len());
        if let Some(slot) = self.bytes.get_mut(self.len..end) {
            slot.copy_from_slice(text);
            self.len = end;
        }
    }

    /// `YYYY-MM-DD`: four digits for a year in `0..=9999`, otherwise the year
    /// with its sign.
    fn push_date(&mut self, date: civil::Date) {
        if date.year() < 0 {
            self.push(b"-");
        }
        // `jiff` has no year past 9999 in either direction.
        let year = u32::from(date.year().unsigned_abs());
        let [y1, y2] = two_digits(year / 100);
        let [y3, y4] = two_digits(year);
        let [m1, m2] = two_digits(u32::from(date.month().unsigned_abs()));
        let [d1, d2] = two_digits(u32::from(date.day().unsigned_abs()));
        self.push(&[y1, y2, y3, y4, b'-', m1, m2, b'-', d1, d2]);
    }

    /// `HH:MM:SS`.
    fn push_clock(&mut self, time: civil::Time) {
        let [h1, h2] = two_digits(u32::from(time.hour().unsigned_abs()));
        let [m1, m2] = two_digits(u32::from(time.minute().unsigned_abs()));
        let [s1, s2] = two_digits(u32::from(time.second().unsigned_abs()));
        self.push(&[h1, h2, b':', m1, m2, b':', s1, s2]);
    }

    /// The fraction of a second at `digits` width, with its leading dot.
    fn push_fraction(&mut self, time: civil::Time, digits: Digits) {
        let nanos = time.subsec_nanosecond().unsigned_abs();
        let [n1, n2, n3] = three_digits(nanos / 1_000_000);
        let [n4, n5, n6] = three_digits(nanos / 1_000);
        let [n7, n8, n9] = three_digits(nanos);
        let width = match digits {
            Digits::AutoSi if nanos == 0 => Digits::Secs,
            Digits::AutoSi if nanos.is_multiple_of(1_000_000) => Digits::Millis,
            Digits::AutoSi if nanos.is_multiple_of(1_000) => Digits::Micros,
            Digits::AutoSi => Digits::Nanos,
            fixed => fixed,
        };
        match width {
            Digits::Secs => {}
            Digits::Millis => self.push(&[b'.', n1, n2, n3]),
            Digits::Micros => self.push(&[b'.', n1, n2, n3, n4, n5, n6]),
            Digits::Nanos | Digits::AutoSi => {
                self.push(&[b'.', n1, n2, n3, n4, n5, n6, n7, n8, n9]);
            }
        }
    }

    fn as_str(&self) -> &str {
        // Every byte is ASCII.
        self.bytes
            .get(..self.len)
            .and_then(|text| std::str::from_utf8(text).ok())
            .unwrap_or_default()
    }
}

/// The ASCII digit for the last decimal digit of `value`.
const fn digit(value: u32) -> u8 {
    // The low byte of a value below ten is the value.
    b'0' | (value % 10).to_le_bytes()[0]
}

/// The last two decimal digits of `value`.
const fn two_digits(value: u32) -> [u8; 2] {
    [digit(value / 10), digit(value)]
}

/// The last three decimal digits of `value`.
const fn three_digits(value: u32) -> [u8; 3] {
    [digit(value / 100), digit(value / 10), digit(value)]
}

/// Four digits for `0..=9999`, otherwise the year with an explicit sign.
fn write_year(out: &mut String, year: i16) {
    if (0..=9999).contains(&year) {
        let _ = write!(out, "{year:04}");
    } else {
        let _ = write!(out, "{year:+05}");
    }
}

/// English three-letter weekday name.
const fn weekday_abbrev(weekday: civil::Weekday) -> &'static str {
    match weekday {
        civil::Weekday::Monday => "Mon",
        civil::Weekday::Tuesday => "Tue",
        civil::Weekday::Wednesday => "Wed",
        civil::Weekday::Thursday => "Thu",
        civil::Weekday::Friday => "Fri",
        civil::Weekday::Saturday => "Sat",
        civil::Weekday::Sunday => "Sun",
    }
}

/// English three-letter month name for a month in `1..=12`.
const fn month_abbrev(month: i8) -> &'static str {
    match month {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        _ => "Dec",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    #[test]
    fn rfc3339_uses_a_numeric_utc_offset_and_autosi_digits() {
        assert_eq!(
            rfc3339(ts("2024-01-02T03:04:05Z")),
            "2024-01-02T03:04:05+00:00"
        );
        assert_eq!(
            rfc3339(ts("2024-01-02T03:04:05.1Z")),
            "2024-01-02T03:04:05.100+00:00"
        );
        assert_eq!(
            rfc3339(ts("2024-01-02T03:04:05.1002Z")),
            "2024-01-02T03:04:05.100200+00:00"
        );
        assert_eq!(
            rfc3339(ts("2024-01-02T03:04:05.000000001Z")),
            "2024-01-02T03:04:05.000000001+00:00"
        );
    }

    #[test]
    fn rfc3339_opts_matches_each_fixed_width() {
        let t = ts("2024-01-02T03:04:05.123456789Z");
        assert_eq!(rfc3339_opts(t, Digits::Secs, true), "2024-01-02T03:04:05Z");
        assert_eq!(
            rfc3339_opts(t, Digits::Millis, true),
            "2024-01-02T03:04:05.123Z"
        );
        assert_eq!(
            rfc3339_opts(t, Digits::Micros, false),
            "2024-01-02T03:04:05.123456+00:00"
        );
        assert_eq!(
            rfc3339_opts(t, Digits::Nanos, true),
            "2024-01-02T03:04:05.123456789Z"
        );
        let whole = ts("2024-01-02T03:04:05Z");
        assert_eq!(
            rfc3339_opts(whole, Digits::Millis, true),
            "2024-01-02T03:04:05.000Z"
        );
        assert_eq!(
            rfc3339_opts(ts("2024-01-02T03:04:05.1Z"), Digits::AutoSi, true),
            "2024-01-02T03:04:05.100Z"
        );
    }

    #[test]
    fn rfc3339_signs_years_outside_four_digits() {
        assert_eq!(
            rfc3339(ts("-000001-06-01T00:00:00Z")),
            "-0001-06-01T00:00:00+00:00"
        );
        assert_eq!(
            rfc3339(ts("0000-01-01T00:00:00Z")),
            "0000-01-01T00:00:00+00:00"
        );
    }

    #[test]
    fn rfc3339_covers_the_ends_of_the_range() {
        assert_eq!(
            rfc3339(Timestamp::MAX),
            "9999-12-30T22:00:00.999999999+00:00"
        );
        assert_eq!(rfc3339(Timestamp::MIN), "-9999-01-02T01:59:59+00:00");
        assert_eq!(rfc3339(Timestamp::UNIX_EPOCH), "1970-01-01T00:00:00+00:00");
    }

    #[test]
    fn pre_epoch_fractions_are_written_forward_from_the_second() {
        // One millisecond before the epoch is 23:59:59.999, not .-001.
        assert_eq!(
            rfc3339(Timestamp::new(-1, 999_000_000).unwrap()),
            "1969-12-31T23:59:59.999+00:00"
        );
        assert_eq!(
            rfc3339(Timestamp::new(0, -1_000_000).unwrap()),
            "1969-12-31T23:59:59.999+00:00"
        );
    }

    /// The established text of `dt`, written with `core::fmt`.
    fn civil_oracle(dt: civil::DateTime, sep: char, digits: Digits) -> String {
        let year = if (0..=9999).contains(&dt.year()) {
            format!("{:04}", dt.year())
        } else {
            format!("{:+05}", dt.year())
        };
        let nanos = dt.subsec_nanosecond();
        let fraction = match digits {
            Digits::Secs => String::new(),
            Digits::Millis => format!(".{:03}", nanos / 1_000_000),
            Digits::Micros => format!(".{:06}", nanos / 1_000),
            Digits::AutoSi if nanos == 0 => String::new(),
            Digits::AutoSi if nanos % 1_000_000 == 0 => format!(".{:03}", nanos / 1_000_000),
            Digits::AutoSi if nanos % 1_000 == 0 => format!(".{:06}", nanos / 1_000),
            Digits::Nanos | Digits::AutoSi => format!(".{nanos:09}"),
        };
        format!(
            "{year}-{:02}-{:02}{sep}{:02}:{:02}:{:02}{fraction}",
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second()
        )
    }

    fn any_timestamp() -> impl proptest::strategy::Strategy<Value = Timestamp> {
        use proptest::prelude::*;
        // Whole seconds, milliseconds and microseconds each take their own
        // branch of `Digits::AutoSi`, and random nanoseconds rarely hit them.
        let nanos = prop_oneof![
            Just(0),
            (0..1_000_i32).prop_map(|n| n * 1_000_000),
            (0..1_000_000_i32).prop_map(|n| n * 1_000),
            0..1_000_000_000_i32,
        ];
        let secs = prop_oneof![
            Timestamp::MIN.as_second()..Timestamp::MAX.as_second(),
            0..4_102_444_800_i64,
        ];
        (secs, nanos).prop_filter_map("in range", |(s, n)| Timestamp::new(s, n).ok())
    }

    proptest::proptest! {
        #[test]
        fn every_writer_matches_the_core_fmt_text(t in any_timestamp()) {
            let dt = Offset::UTC.to_datetime(t);
            for digits in [
                Digits::Secs,
                Digits::Millis,
                Digits::Micros,
                Digits::Nanos,
                Digits::AutoSi,
            ] {
                let text = civil_oracle(dt, 'T', digits);
                proptest::prop_assert_eq!(rfc3339_opts(t, digits, true), format!("{text}Z"));
                proptest::prop_assert_eq!(rfc3339_opts(t, digits, false), format!("{text}+00:00"));
            }
            let spaced = civil_oracle(dt, ' ', Digits::AutoSi);
            proptest::prop_assert_eq!(&sqlite_naive_text(dt), &spaced);
            proptest::prop_assert_eq!(sqlite_text(t), format!("{spaced}+00:00"));

            let wire = format!("\"{}Z\"", civil_oracle(dt, 'T', Digits::AutoSi));
            proptest::prop_assert_eq!(&autosi_json(t), &wire);
            proptest::prop_assert_eq!(autosi_option_json(Some(t)), wire);
        }
    }

    fn autosi_json(t: Timestamp) -> String {
        let mut out = Vec::new();
        serde_autosi::serialize(&t, &mut serde_json::Serializer::new(&mut out)).unwrap();
        String::from_utf8(out).unwrap()
    }

    fn autosi_option_json(t: Option<Timestamp>) -> String {
        let mut out = Vec::new();
        serde_autosi_option::serialize(&t, &mut serde_json::Serializer::new(&mut out)).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn ledger_micros_preimage_matches_jiff_precision_display() {
        // The ledger hashes `format!("{:.6}", ts)`; it must stay the
        // six-digit `Z` form existing chains were hashed with.
        for s in [
            "2026-09-01T18:08:53Z",
            "2026-09-01T18:08:53.5Z",
            "2026-09-01T18:08:53.123456789Z",
        ] {
            let t = ts(s);
            assert_eq!(format!("{t:.6}"), rfc3339_opts(t, Digits::Micros, true));
        }
        assert_eq!(
            format!("{:.6}", ts("2026-09-01T18:08:53Z")),
            "2026-09-01T18:08:53.000000Z"
        );
    }

    #[test]
    fn rfc2822_has_an_unpadded_day_and_plus_zero_offset() {
        assert_eq!(
            rfc2822(ts("2024-01-02T03:04:05.9Z")),
            "Tue, 2 Jan 2024 03:04:05 +0000"
        );
        assert_eq!(
            rfc2822(ts("2003-07-15T10:52:37Z")),
            "Tue, 15 Jul 2003 10:52:37 +0000"
        );
    }

    #[test]
    fn http_date_is_imf_fixdate() {
        assert_eq!(
            http_date(ts("2024-01-02T03:04:05.9Z")),
            "Tue, 02 Jan 2024 03:04:05 GMT"
        );
        assert_eq!(
            http_date(ts("1994-11-06T08:49:37Z")),
            "Sun, 06 Nov 1994 08:49:37 GMT"
        );
    }

    #[test]
    fn sqlite_text_sorts_and_matches_the_stored_shape() {
        assert_eq!(
            sqlite_text(ts("2024-01-02T03:04:05Z")),
            "2024-01-02 03:04:05+00:00"
        );
        assert_eq!(
            sqlite_text(ts("2024-01-02T03:04:05.1Z")),
            "2024-01-02 03:04:05.100+00:00"
        );
        assert_eq!(
            sqlite_naive_text(civil::date(2024, 1, 2).at(3, 4, 5, 120_000_000)),
            "2024-01-02 03:04:05.120"
        );
        assert_eq!(
            sqlite_naive_text(civil::date(2024, 1, 2).at(3, 4, 5, 0)),
            "2024-01-02 03:04:05"
        );
        // `+` sorts below `.`, so a whole second sorts before its fractions.
        let whole = sqlite_text(ts("2024-01-02T03:04:05Z"));
        let frac = sqlite_text(ts("2024-01-02T03:04:05.001Z"));
        let next = sqlite_text(ts("2024-01-02T03:04:06Z"));
        assert!(whole < frac && frac < next);
    }

    #[test]
    fn serde_autosi_writes_grouped_digits_and_z() {
        #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
        struct Row {
            #[serde(with = "serde_autosi")]
            at: Timestamp,
            #[serde(with = "serde_autosi_option", default)]
            maybe: Option<Timestamp>,
        }
        let row = Row {
            at: ts("2024-01-02T03:04:05.1Z"),
            maybe: Some(ts("2024-01-02T03:04:05Z")),
        };
        let json = serde_json::to_string(&row).unwrap();
        assert_eq!(
            json,
            r#"{"at":"2024-01-02T03:04:05.100Z","maybe":"2024-01-02T03:04:05Z"}"#
        );
        assert_eq!(serde_json::from_str::<Row>(&json).unwrap(), row);

        let none = Row {
            at: ts("2024-01-02T03:04:05.000001Z"),
            maybe: None,
        };
        let json = serde_json::to_string(&none).unwrap();
        assert_eq!(json, r#"{"at":"2024-01-02T03:04:05.000001Z","maybe":null}"#);
        assert_eq!(serde_json::from_str::<Row>(&json).unwrap(), none);
    }

    #[test]
    fn serde_autosi_reads_the_offsets_older_writers_used() {
        #[derive(serde::Deserialize)]
        struct Row {
            #[serde(with = "serde_autosi")]
            at: Timestamp,
        }
        let want = ts("2024-01-02T03:04:05.1Z");
        for input in [
            "2024-01-02T03:04:05.100Z",
            "2024-01-02T03:04:05.100+00:00",
            "2024-01-02T03:04:05.1-00:00",
            "2024-01-02 03:04:05.100+00:00",
            "2024-01-02t03:04:05.100z",
            "2024-01-02T05:04:05.100+02:00",
        ] {
            let json = format!(r#"{{"at":"{input}"}}"#);
            let row: Row = serde_json::from_str(&json).unwrap();
            assert_eq!(row.at, want, "{input}");
        }
        let missing: Result<Row, _> = serde_json::from_str(r#"{"at":"not a time"}"#);
        assert!(missing.is_err());
    }

    fn chrono_json<T>(value: &T) -> String
    where
        for<'a> ChronoJson<'a, T>: serde::Serialize,
    {
        serde_json::to_string(&ChronoJson(value)).unwrap()
    }

    /// Each row is a fraction and the text `chrono` 0.4's serde wrote for
    /// `DateTime<Utc>`, `NaiveDateTime` and `NaiveTime` at `2026-09-01
    /// 18:08:53` plus that fraction.
    const CHRONO_FRACTIONS: [(i32, &str, &str, &str); 8] = [
        (0, "2026-09-01T18:08:53Z", "2026-09-01T18:08:53", "18:08:53"),
        (
            120_000_000,
            "2026-09-01T18:08:53.120Z",
            "2026-09-01T18:08:53.120",
            "18:08:53.120",
        ),
        (
            100_000_000,
            "2026-09-01T18:08:53.100Z",
            "2026-09-01T18:08:53.100",
            "18:08:53.100",
        ),
        (
            123_000,
            "2026-09-01T18:08:53.000123Z",
            "2026-09-01T18:08:53.000123",
            "18:08:53.000123",
        ),
        (
            123_400_000,
            "2026-09-01T18:08:53.123400Z",
            "2026-09-01T18:08:53.123400",
            "18:08:53.123400",
        ),
        (
            123_456_789,
            "2026-09-01T18:08:53.123456789Z",
            "2026-09-01T18:08:53.123456789",
            "18:08:53.123456789",
        ),
        (
            1,
            "2026-09-01T18:08:53.000000001Z",
            "2026-09-01T18:08:53.000000001",
            "18:08:53.000000001",
        ),
        (
            999_999_999,
            "2026-09-01T18:08:53.999999999Z",
            "2026-09-01T18:08:53.999999999",
            "18:08:53.999999999",
        ),
    ];

    #[test]
    fn chrono_json_matches_chrono_serde_byte_for_byte() {
        for (nanos, utc, naive, time) in CHRONO_FRACTIONS {
            let dt = civil::date(2026, 9, 1).at(18, 8, 53, nanos);
            let ts = Offset::UTC.to_timestamp(dt).unwrap();
            assert_eq!(chrono_json(&ts), format!("\"{utc}\""), "{nanos}");
            assert_eq!(chrono_json(&dt), format!("\"{naive}\""), "{nanos}");
            assert_eq!(chrono_json(&dt.time()), format!("\"{time}\""), "{nanos}");
            assert_eq!(chrono_json(&dt.date()), "\"2026-09-01\"");
            assert_eq!(chrono_json(&Some(ts)), format!("\"{utc}\""));
            assert_eq!(chrono_json(&Some(dt)), format!("\"{naive}\""));
            assert_eq!(chrono_json(&Some(dt.time())), format!("\"{time}\""));
            assert_eq!(chrono_json(&Some(dt.date())), "\"2026-09-01\"");
        }
        assert_eq!(chrono_json(&None::<Timestamp>), "null");
        assert_eq!(chrono_json(&None::<civil::DateTime>), "null");
        assert_eq!(chrono_json(&None::<civil::Time>), "null");
        assert_eq!(chrono_json(&None::<civil::Date>), "null");
    }

    #[test]
    fn chrono_json_pads_every_four_digit_year() {
        for (year, text) in [
            (0, "0000"),
            (1, "0001"),
            (999, "0999"),
            (2026, "2026"),
            (9999, "9999"),
        ] {
            let dt = civil::date(year, 1, 2).at(3, 4, 5, 120_000_000);
            assert_eq!(chrono_json(&dt), format!("\"{text}-01-02T03:04:05.120\""));
            assert_eq!(chrono_json(&dt.date()), format!("\"{text}-01-02\""));
            if let Ok(instant) = Offset::UTC.to_timestamp(dt) {
                assert_eq!(
                    chrono_json(&instant),
                    format!("\"{text}-01-02T03:04:05.120Z\"")
                );
            }
        }
    }

    #[test]
    fn chrono_json_reads_back_through_jiff() {
        fn round_trip<T>(value: &T)
        where
            T: serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
            for<'a> ChronoJson<'a, T>: serde::Serialize,
        {
            let json = serde_json::to_value(ChronoJson(value)).unwrap();
            assert_eq!(&serde_json::from_value::<T>(json).unwrap(), value);
        }
        for (nanos, ..) in CHRONO_FRACTIONS {
            let dt = civil::date(2026, 9, 1).at(18, 8, 53, nanos);
            round_trip(&dt);
            round_trip(&dt.time());
            round_trip(&dt.date());
            round_trip(&Offset::UTC.to_timestamp(dt).unwrap());
            round_trip(&Some(dt));
            round_trip(&None::<civil::Time>);
        }
        // A negative year keeps `jiff`'s six-digit form, which `jiff` reads.
        let ancient = ts("-000001-06-01T00:00:00.12Z");
        assert_eq!(chrono_json(&ancient), "\"-000001-06-01T00:00:00.12Z\"");
        round_trip(&ancient);
        round_trip(&civil::date(-1, 6, 1).at(0, 0, 0, 120_000_000));
        round_trip(&Timestamp::MIN);
        round_trip(&Timestamp::MAX);
    }
}
