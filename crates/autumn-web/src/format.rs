//! View-layer value formatting helpers for Maud templates.
//!
//! Autumn's widget lane (`crate::widgets`) renders *containers* — tables,
//! cards, property lists — but stops short of formatting the scalar values
//! that go inside them. This module fills that gap with small, pure,
//! allocation-light helpers that return [`maud::Markup`] so their output is
//! HTML-escaped by construction and safe to interpolate directly into
//! `html! { ... }` blocks.
//!
//! # Quick example
//!
//! ```rust
//! use autumn_web::format::{number_to_currency, pluralize, time_ago_in_words};
//! use autumn_web::time::{ClockSource, FixedClock};
//! use maud::html;
//! use rust_decimal::Decimal;
//!
//! let price: Decimal = "1234.5".parse().unwrap();
//! let posted_at = "2026-01-01T11:58:00Z".parse().unwrap();
//! let now = FixedClock::at("2026-01-01T12:00:00Z".parse().unwrap()).now();
//!
//! let markup = html! {
//!     (number_to_currency(price))
//!     " — "
//!     (pluralize(3, "comment"))
//!     " — "
//!     (time_ago_in_words(posted_at, now))
//! };
//!
//! assert_eq!(markup.into_string(), "$1,234.50 — 3 comments — 2 minutes ago");
//! ```

use jiff::Timestamp;
use rust_decimal::Decimal;

// ── Currency ───────────────────────────────────────────────────────────────

/// Configuration for [`CurrencyOptions::format`] — symbol, precision, and
/// thousands/decimal separators.
#[cfg(feature = "maud")]
#[derive(Debug, Clone, Copy)]
pub struct CurrencyOptions<'a> {
    symbol: &'a str,
    precision: u32,
    thousands_separator: char,
    decimal_separator: char,
}

#[cfg(feature = "maud")]
impl<'a> CurrencyOptions<'a> {
    /// Create a new currency configuration with sane defaults: `$` symbol,
    /// 2 decimal places, `,` thousands separator, `.` decimal separator.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            symbol: "$",
            precision: 2,
            thousands_separator: ',',
            decimal_separator: '.',
        }
    }

    /// Set the currency symbol prefix (default `"$"`).
    #[must_use]
    pub const fn symbol(mut self, symbol: &'a str) -> Self {
        self.symbol = symbol;
        self
    }

    /// Set the number of decimal places to round and display (default `2`).
    ///
    /// A value above 28 (`Decimal::MAX_SCALE`) is treated as 28.
    #[must_use]
    pub const fn precision(mut self, precision: u32) -> Self {
        self.precision = precision;
        self
    }

    /// Set the character grouping integer digits in threes (default `,`).
    #[must_use]
    pub const fn thousands_separator(mut self, separator: char) -> Self {
        self.thousands_separator = separator;
        self
    }

    /// Set the character separating the integer and fractional parts (default `.`).
    #[must_use]
    pub const fn decimal_separator(mut self, separator: char) -> Self {
        self.decimal_separator = separator;
        self
    }

    /// Format `value` per this configuration, returning HTML-escaped [`maud::Markup`].
    #[must_use]
    pub fn format(&self, value: Decimal) -> maud::Markup {
        let text = format_currency(value, self);
        maud::html! { (text) }
    }
}

#[cfg(feature = "maud")]
impl Default for CurrencyOptions<'_> {
    fn default() -> Self {
        Self::new()
    }
}

/// Format `value` as currency using [`CurrencyOptions`] defaults (`$1,234.50`).
#[cfg(feature = "maud")]
#[must_use]
pub fn number_to_currency(value: Decimal) -> maud::Markup {
    CurrencyOptions::new().format(value)
}

#[cfg(feature = "maud")]
fn format_currency(value: Decimal, options: &CurrencyOptions<'_>) -> String {
    // `Decimal`'s `Display` panics when a requested precision overflows its
    // 32-char buffer. Round, print without a precision, then pad zeros here.
    // A `Decimal` has at most `MAX_SCALE` places, so clamp to that.
    let precision = options.precision.min(Decimal::MAX_SCALE);
    let rounded = value.round_dp_with_strategy(
        precision,
        rust_decimal::RoundingStrategy::MidpointAwayFromZero,
    );
    let negative = rounded.is_sign_negative() && !rounded.is_zero();
    let digits = rounded.abs().to_string();
    let (int_part, frac_part) = split_decimal_string(&digits);
    let frac = format!("{frac_part:0<width$}", width = precision as usize);
    assemble_signed_grouped(
        negative,
        int_part,
        &frac,
        options.thousands_separator,
        options.decimal_separator,
        options.symbol,
    )
}

// ── Delimited numbers ────────────────────────────────────────────────────────

/// Render an integer or decimal with grouped thousands (`1,234,567`).
///
/// Accepts any type that converts into [`rust_decimal::Decimal`] (the common
/// Rust integer types, plus `Decimal` itself).
#[cfg(feature = "maud")]
#[must_use]
pub fn number_with_delimiter<T: Into<Decimal>>(value: T) -> maud::Markup {
    let value: Decimal = value.into();
    let negative = value.is_sign_negative() && !value.is_zero();
    let digits = value.abs().to_string();
    let (int_part, frac_part) = split_decimal_string(&digits);
    let out = assemble_signed_grouped(negative, int_part, frac_part, ',', '.', "");
    maud::html! { (out) }
}

/// Split a plain decimal string (`"1234.50"` or `"1234"`) into its integer
/// and fractional parts (without the separating dot).
fn split_decimal_string(s: &str) -> (&str, &str) {
    s.split_once('.').unwrap_or((s, ""))
}

/// Assemble a signed, thousands-grouped decimal string:
/// `[-][symbol]grouped-int[decimal_sep+frac]`. Shared by [`format_currency`]
/// and [`number_with_delimiter`], which differ only in `symbol` and
/// separators.
fn assemble_signed_grouped(
    negative: bool,
    int_part: &str,
    frac_part: &str,
    thousands_separator: char,
    decimal_separator: char,
    symbol: &str,
) -> String {
    let grouped_int = group_thousands(int_part, thousands_separator);
    let mut out = String::with_capacity(symbol.len() + grouped_int.len() + frac_part.len() + 2);
    if negative {
        out.push('-');
    }
    out.push_str(symbol);
    out.push_str(&grouped_int);
    if !frac_part.is_empty() {
        out.push(decimal_separator);
        out.push_str(frac_part);
    }
    out
}

/// Group the ASCII digits of `int_digits` into threes, joined by `separator`.
fn group_thousands(int_digits: &str, separator: char) -> String {
    let char_count = int_digits.chars().count();
    let mut out = String::with_capacity(char_count + char_count / 3);
    for (i, ch) in int_digits.chars().enumerate() {
        if i > 0 && (char_count - i).is_multiple_of(3) {
            out.push(separator);
        }
        out.push(ch);
    }
    out
}

// ── Human-readable sizes ─────────────────────────────────────────────────────

const SIZE_UNITS: [&str; 7] = ["Bytes", "KB", "MB", "GB", "TB", "PB", "EB"];

/// Format a byte count as a human-readable size: `512 Bytes`, `1.5 KB`,
/// `3 MB`.
///
/// Units are binary (1 KB = 1024 bytes). The value is rounded to one decimal
/// place and a trailing `.0` is dropped. Integer math only, so no float
/// rounding surprises.
#[must_use]
pub fn human_size(bytes: u64) -> String {
    if bytes == 1 {
        return "1 Byte".to_owned();
    }
    let mut exp = 0usize;
    let mut unit: u128 = 1;
    while exp + 1 < SIZE_UNITS.len() && u128::from(bytes) >= unit * 1024 {
        unit *= 1024;
        exp += 1;
    }
    // Tenths of the unit, rounded half up.
    let mut tenths = (u128::from(bytes) * 10 + unit / 2) / unit;
    // 1023.96 KB rounds to 1024 KB; promote it to 1 MB.
    if exp > 0 && exp + 1 < SIZE_UNITS.len() && tenths >= 10 * 1024 {
        exp += 1;
        tenths = (tenths + 512) / 1024;
    }
    let label = SIZE_UNITS.get(exp).copied().unwrap_or("EB");
    if exp == 0 || tenths.is_multiple_of(10) {
        format!("{} {label}", tenths / 10)
    } else {
        format!("{}.{} {label}", tenths / 10, tenths % 10)
    }
}

/// Render a byte count as a human-readable size (see [`human_size`]), as
/// escaped [`maud::Markup`].
#[cfg(feature = "maud")]
#[must_use]
pub fn number_to_human_size(bytes: u64) -> maud::Markup {
    let text = human_size(bytes);
    maud::html! { (text) }
}

// ── Pluralize ────────────────────────────────────────────────────────────────

/// Render `"{count} {word}"`, pluralizing `singular` with a simple
/// irregular-aware English rule when `count != 1`.
///
/// Use [`pluralize_with`] to supply an explicit plural for irregulars this
/// rule misses.
#[cfg(feature = "maud")]
#[must_use]
pub fn pluralize(count: i64, singular: &str) -> maud::Markup {
    if count == 1 {
        maud::html! { (count) " " (singular) }
    } else {
        maud::html! { (count) " " (pluralize_word(singular)) }
    }
}

/// Render `"{count} {word}"`, choosing between `singular` and an explicit
/// `plural` — the escape hatch for irregulars [`pluralize`]'s built-in rule
/// misses.
#[cfg(feature = "maud")]
#[must_use]
pub fn pluralize_with(count: i64, singular: &str, plural: &str) -> maud::Markup {
    let word = if count == 1 { singular } else { plural };
    maud::html! { (count) " " (word) }
}

/// Naive English pluraliser for a single word: irregulars, sibilant endings
/// (`+es`), consonant+`y` (`y` → `ies`), otherwise `+s`.
///
/// Shared with `autumn-cli`'s identifier pluraliser
/// ([`autumn_web::format::pluralize_word`] wrapped with `snake_case`
/// segment-splitting there), so both the CLI-generated names and the
/// rendered page text agree on the same rules.
///
/// Copied as `autumn_macros_support::naming::pluralize_word`, which infers
/// `#[model]`/`#[repository]` table names and cannot depend on this crate.
/// A generated app compiles only while the two agree (#1753). Change both:
/// `autumn-cli`'s `generate::naming` tests fail when they drift.
#[must_use]
pub fn pluralize_word(word: &str) -> String {
    if word.is_empty() {
        return String::new();
    }
    match word {
        "person" => return "people".to_owned(),
        "child" => return "children".to_owned(),
        "man" => return "men".to_owned(),
        "woman" => return "women".to_owned(),
        "mouse" => return "mice".to_owned(),
        "goose" => return "geese".to_owned(),
        _ => {}
    }
    let lower = word.to_ascii_lowercase();
    if lower.ends_with("ss")
        || lower.ends_with('x')
        || lower.ends_with('z')
        || lower.ends_with("ch")
        || lower.ends_with("sh")
    {
        return format!("{word}es");
    }
    if lower.ends_with('y') {
        // 'y' is 1-byte ASCII, so slicing off the last byte stays on a char boundary.
        let prefix = &word[..word.len() - 1];
        if let Some(prev) = prefix.chars().next_back()
            && !"aeiouAEIOU".contains(prev)
        {
            return format!("{prefix}ies");
        }
    }
    format!("{word}s")
}

// ── Truncation ────────────────────────────────────────────────────────────────

/// Shorten `text` to at most `len` characters (including the ellipsis),
/// never splitting a UTF-8 character mid-byte.
#[cfg(feature = "maud")]
#[must_use]
pub fn truncate(text: &str, len: usize) -> maud::Markup {
    truncate_with(text, len, "…")
}

/// Like [`truncate`], with a caller-supplied omission marker instead of `"…"`.
#[cfg(feature = "maud")]
#[must_use]
pub fn truncate_with(text: &str, len: usize, omission: &str) -> maud::Markup {
    let char_count = text.chars().count();
    if char_count <= len {
        return maud::html! { (text) };
    }
    let omission_len = omission.chars().count();
    if omission_len >= len {
        // Even the omission marker doesn't fit `len` on its own; clip it so
        // the total output still honors the caller's length cap.
        let byte_idx = omission
            .char_indices()
            .nth(len)
            .map_or(omission.len(), |(idx, _)| idx);
        return maud::html! { (&omission[..byte_idx]) };
    }
    let keep = len - omission_len;
    let byte_idx = text
        .char_indices()
        .nth(keep)
        .map_or(text.len(), |(idx, _)| idx);
    maud::html! { (&text[..byte_idx]) (omission) }
}

/// Shorten `text` to at most `n` whitespace-delimited words.
#[cfg(feature = "maud")]
#[must_use]
pub fn truncate_words(text: &str, n: usize) -> maud::Markup {
    truncate_words_with(text, n, "…")
}

/// Like [`truncate_words`], with a caller-supplied omission marker instead of `"…"`.
#[cfg(feature = "maud")]
#[must_use]
pub fn truncate_words_with(text: &str, n: usize, omission: &str) -> maud::Markup {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() <= n {
        return maud::html! { (text) };
    }
    maud::html! {
        @for (i, word) in words[..n].iter().enumerate() {
            @if i > 0 { " " }
            (word)
        }
        (omission)
    }
}

// ── Dates & times ────────────────────────────────────────────────────────────

/// Render a human-readable relative time (`"3 minutes ago"`, `"in 2 days"`)
/// between `dt` and `now`.
///
/// Pass `now` from the [`crate::time::Clock`] extractor (`clock.now()`) in
/// handlers, or from a [`crate::time::ClockSource`] like
/// [`crate::time::FixedClock`] (`clock.now()`) in tests for deterministic
/// output.
#[cfg(feature = "maud")]
#[must_use]
pub fn time_ago_in_words(dt: Timestamp, now: Timestamp) -> maud::Markup {
    let text = relative_time_words(dt, now);
    maud::html! { (text) }
}

/// Render the relative-time phrase shared with [`crate::time_zone::time_ago`]
/// (which additionally wraps it in a localized `<time>` element).
///
/// The distance is counted in whole seconds, truncated toward zero.
pub(crate) fn relative_time_words(dt: Timestamp, now: Timestamp) -> String {
    let secs = now.duration_since(dt).as_secs();
    if secs < 0 {
        format!("in {}", duration_words(secs.unsigned_abs()))
    } else {
        format!("{} ago", duration_words(secs.unsigned_abs()))
    }
}

/// Render a whole-unit duration as `"{n} {second,minute,hour,day}(s)"`.
fn duration_words(secs: u64) -> String {
    let (n, singular, plural) = if secs < 60 {
        (secs, "second", "seconds")
    } else if secs < 3600 {
        (secs / 60, "minute", "minutes")
    } else if secs < 86_400 {
        (secs / 3600, "hour", "hours")
    } else {
        (secs / 86_400, "day", "days")
    };
    let word = if n == 1 { singular } else { plural };
    format!("{n} {word}")
}

/// Render `dt` in UTC using a strftime-style absolute format string, as
/// [`jiff::fmt::strtime`] reads it. `%Z` prints `UTC`.
///
/// A pattern `jiff` cannot format falls back to RFC 3339 in whole seconds
/// (`2026-06-07T14:32:01Z`) instead of panicking.
///
/// ```rust
/// use autumn_web::format::format_datetime;
/// use autumn_web::time::Timestamp;
///
/// let dt: Timestamp = "2026-06-07T14:32:01Z".parse().unwrap();
/// assert_eq!(format_datetime(dt, "%Y-%m-%d").into_string(), "2026-06-07");
/// ```
#[cfg(feature = "maud")]
#[must_use]
pub fn format_datetime(dt: Timestamp, fmt: &str) -> maud::Markup {
    let text = jiff::fmt::strtime::format(fmt, &dt.to_zoned_datetime(jiff::tz::TimeZone::UTC))
        .unwrap_or_else(|_| {
            crate::time::compat::rfc3339_opts(dt, crate::time::compat::Digits::Secs, true)
        });
    maud::html! { (text) }
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(all(test, feature = "maud"))]
mod tests {
    use super::*;
    use crate::time::{ClockSource, FixedClock};

    fn utc(y: i16, mo: i8, d: i8, h: i8, mi: i8, s: i8) -> Timestamp {
        jiff::tz::Offset::UTC
            .to_timestamp(jiff::civil::date(y, mo, d).at(h, mi, s, 0))
            .unwrap()
    }

    fn dec(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    // ── human_size ──────────────────────────────────────────────────────

    #[test]
    fn human_size_formats_each_unit() {
        let cases: [(u64, &str); 12] = [
            (0, "0 Bytes"),
            (1, "1 Byte"),
            (512, "512 Bytes"),
            (1023, "1023 Bytes"),
            (1024, "1 KB"),
            (1536, "1.5 KB"),
            (3 * 1024 * 1024, "3 MB"),
            (1024 * 1024 * 1024, "1 GB"),
            (1024 * 1024 * 1024 * 1024, "1 TB"),
            (1024 * 1024 - 1, "1 MB"),
            (1024 * 1024 - 100, "1023.9 KB"),
            (u64::MAX, "16 EB"),
        ];
        for (bytes, want) in cases {
            assert_eq!(human_size(bytes), want, "bytes = {bytes}");
        }
    }

    #[test]
    fn number_to_human_size_is_markup() {
        assert_eq!(number_to_human_size(2048).into_string(), "2 KB");
    }

    // ── number_to_currency / CurrencyOptions ────────────────────────────

    #[test]
    fn currency_formats_with_default_options() {
        assert_eq!(number_to_currency(dec("1234.5")).into_string(), "$1,234.50");
    }

    #[test]
    fn currency_formats_zero() {
        assert_eq!(number_to_currency(dec("0")).into_string(), "$0.00");
    }

    #[test]
    fn currency_formats_negative() {
        assert_eq!(number_to_currency(dec("-42.5")).into_string(), "-$42.50");
    }

    #[test]
    fn currency_groups_large_values() {
        assert_eq!(
            number_to_currency(dec("1234567.89")).into_string(),
            "$1,234,567.89"
        );
    }

    #[test]
    fn currency_rounds_to_precision() {
        assert_eq!(number_to_currency(dec("1.005")).into_string(), "$1.01");
    }

    #[test]
    fn currency_custom_options() {
        let opts = CurrencyOptions::new()
            .symbol("€")
            .precision(2)
            .thousands_separator('.')
            .decimal_separator(',');
        assert_eq!(opts.format(dec("1234.5")).into_string(), "€1.234,50");
    }

    #[test]
    fn currency_zero_precision_omits_decimal_separator() {
        let opts = CurrencyOptions::new().precision(0);
        assert_eq!(opts.format(dec("42.6")).into_string(), "$43");
    }

    #[test]
    fn currency_high_precision_large_value_does_not_panic() {
        // Issue #3432: 4 integer digits + '.' + 28 places is 33 chars.
        let opts = CurrencyOptions::new().precision(28);
        assert_eq!(
            opts.format(dec("1000")).into_string(),
            "$1,000.0000000000000000000000000000"
        );
    }

    #[test]
    fn currency_wei_precision_with_many_integer_digits() {
        let opts = CurrencyOptions::new().precision(18);
        assert_eq!(
            opts.format(dec("12345678901234")).into_string(),
            "$12,345,678,901,234.000000000000000000"
        );
    }

    #[test]
    fn currency_precision_above_decimal_scale_is_clamped() {
        let opts = CurrencyOptions::new().precision(40);
        let clamped = CurrencyOptions::new().precision(28);
        assert_eq!(
            opts.format(dec("1.5")).into_string(),
            clamped.format(dec("1.5")).into_string()
        );
        assert_eq!(
            opts.format(Decimal::MAX).into_string(),
            clamped.format(Decimal::MAX).into_string()
        );
    }

    #[test]
    fn currency_boundary_32_chars_still_works() {
        let opts = CurrencyOptions::new().precision(28);
        assert_eq!(
            opts.format(dec("999")).into_string(),
            "$999.0000000000000000000000000000"
        );
    }

    #[test]
    fn currency_negative_large_high_precision() {
        let opts = CurrencyOptions::new().precision(28);
        assert_eq!(
            opts.format(dec("-1000")).into_string(),
            "-$1,000.0000000000000000000000000000"
        );
    }

    #[test]
    fn currency_zero_at_max_precision() {
        let opts = CurrencyOptions::new().precision(28);
        assert_eq!(
            opts.format(dec("-0")).into_string(),
            "$0.0000000000000000000000000000"
        );
    }

    #[test]
    fn currency_rounding_carry_grows_integer_part() {
        let opts = CurrencyOptions::new().precision(3);
        assert_eq!(opts.format(dec("999.9995")).into_string(), "$1,000.000");
        assert_eq!(opts.format(dec("-999.9995")).into_string(), "-$1,000.000");
    }

    #[test]
    fn currency_decimal_extremes_are_exact() {
        let p0 = CurrencyOptions::new().precision(0);
        assert_eq!(
            p0.format(Decimal::MAX).into_string(),
            "$79,228,162,514,264,337,593,543,950,335"
        );
        assert_eq!(
            p0.format(Decimal::MIN).into_string(),
            "-$79,228,162,514,264,337,593,543,950,335"
        );
        let max = CurrencyOptions::new().precision(u32::MAX);
        assert_eq!(
            max.format(Decimal::MAX).into_string(),
            "$79,228,162,514,264,337,593,543,950,335.0000000000000000000000000000"
        );
    }

    #[test]
    fn currency_does_not_render_negative_zero() {
        assert_eq!(number_to_currency(dec("-0.001")).into_string(), "$0.00");
    }

    // ── number_with_delimiter ────────────────────────────────────────────

    #[test]
    fn delimiter_groups_large_integer() {
        assert_eq!(
            number_with_delimiter(1_234_567_i64).into_string(),
            "1,234,567"
        );
    }

    #[test]
    fn delimiter_no_grouping_needed() {
        assert_eq!(number_with_delimiter(42_i64).into_string(), "42");
    }

    #[test]
    fn delimiter_handles_negative() {
        assert_eq!(number_with_delimiter(-1_234_i64).into_string(), "-1,234");
    }

    #[test]
    fn delimiter_handles_decimal() {
        assert_eq!(
            number_with_delimiter(dec("1234567.89")).into_string(),
            "1,234,567.89"
        );
    }

    #[test]
    fn delimiter_handles_zero() {
        assert_eq!(number_with_delimiter(0_i64).into_string(), "0");
    }

    // ── pluralize / pluralize_with ───────────────────────────────────────

    #[test]
    fn pluralize_singular_boundary() {
        assert_eq!(pluralize(1, "comment").into_string(), "1 comment");
    }

    #[test]
    fn pluralize_many_boundary() {
        assert_eq!(pluralize(2, "comment").into_string(), "2 comments");
    }

    #[test]
    fn pluralize_zero_is_plural() {
        assert_eq!(pluralize(0, "comment").into_string(), "0 comments");
    }

    #[test]
    fn pluralize_sibilant_ending() {
        assert_eq!(pluralize(2, "box").into_string(), "2 boxes");
    }

    #[test]
    fn pluralize_consonant_y() {
        assert_eq!(pluralize(2, "category").into_string(), "2 categories");
    }

    #[test]
    fn pluralize_vowel_y_keeps_y() {
        assert_eq!(pluralize(2, "day").into_string(), "2 days");
    }

    #[test]
    fn pluralize_built_in_irregular() {
        assert_eq!(pluralize(2, "person").into_string(), "2 people");
    }

    #[test]
    fn pluralize_with_custom_irregular() {
        assert_eq!(
            pluralize_with(2, "octopus", "octopi").into_string(),
            "2 octopi"
        );
        assert_eq!(
            pluralize_with(1, "octopus", "octopi").into_string(),
            "1 octopus"
        );
    }

    // ── truncate / truncate_with ──────────────────────────────────────────

    #[test]
    fn truncate_shortens_long_text() {
        assert_eq!(
            truncate("The quick brown fox", 10).into_string(),
            "The quick…"
        );
    }

    #[test]
    fn truncate_leaves_short_text_untouched() {
        assert_eq!(truncate("short", 10).into_string(), "short");
    }

    #[test]
    fn truncate_exact_length_untouched() {
        assert_eq!(truncate("exactly10!", 10).into_string(), "exactly10!");
    }

    #[test]
    fn truncate_never_splits_multibyte_grapheme() {
        // Each "🎉" is a 4-byte UTF-8 scalar; a byte-oriented truncation would panic.
        let text = "🎉🎉🎉🎉🎉";
        let result = truncate(text, 3).into_string();
        assert!(result.is_char_boundary(0));
        assert!(result.chars().all(|c| c == '🎉' || c == '…'));
    }

    #[test]
    fn truncate_with_custom_omission() {
        // len (16) caps the *total* output, including the omission marker:
        // "The quick" (9 chars) + " [more]" (7 chars) = 16.
        assert_eq!(
            truncate_with("The quick brown fox", 16, " [more]").into_string(),
            "The quick [more]"
        );
    }

    #[test]
    fn truncate_with_omission_longer_than_len_is_clipped() {
        // The omission marker itself must not push the total past `len`.
        assert_eq!(
            truncate_with("The quick brown fox", 2, " [read more]").into_string(),
            " ["
        );
    }

    // ── truncate_words / truncate_words_with ─────────────────────────────

    #[test]
    fn truncate_words_shortens_long_text() {
        assert_eq!(
            truncate_words("The quick brown fox jumps", 3).into_string(),
            "The quick brown…"
        );
    }

    #[test]
    fn truncate_words_leaves_short_text_untouched() {
        assert_eq!(truncate_words("short text", 5).into_string(), "short text");
    }

    #[test]
    fn truncate_words_custom_omission() {
        assert_eq!(
            truncate_words_with("The quick brown fox", 2, " [read more]").into_string(),
            "The quick [read more]"
        );
    }

    // ── time_ago_in_words ──────────────────────────────────────────────────

    #[test]
    fn time_ago_seconds() {
        let now = utc(2026, 1, 1, 12, 0, 30);
        let dt = utc(2026, 1, 1, 12, 0, 0);
        let clock = FixedClock::at(now);
        assert_eq!(
            time_ago_in_words(dt, clock.now()).into_string(),
            "30 seconds ago"
        );
    }

    #[test]
    fn time_ago_one_minute_is_singular() {
        let now = utc(2026, 1, 1, 12, 1, 0);
        let dt = utc(2026, 1, 1, 12, 0, 0);
        let clock = FixedClock::at(now);
        assert_eq!(
            time_ago_in_words(dt, clock.now()).into_string(),
            "1 minute ago"
        );
    }

    #[test]
    fn time_ago_minutes() {
        let now = utc(2026, 1, 1, 12, 3, 0);
        let dt = utc(2026, 1, 1, 12, 0, 0);
        let clock = FixedClock::at(now);
        assert_eq!(
            time_ago_in_words(dt, clock.now()).into_string(),
            "3 minutes ago"
        );
    }

    #[test]
    fn time_ago_hours() {
        let now = utc(2026, 1, 1, 14, 0, 0);
        let dt = utc(2026, 1, 1, 12, 0, 0);
        let clock = FixedClock::at(now);
        assert_eq!(
            time_ago_in_words(dt, clock.now()).into_string(),
            "2 hours ago"
        );
    }

    #[test]
    fn time_ago_days() {
        let now = utc(2026, 1, 3, 12, 0, 0);
        let dt = utc(2026, 1, 1, 12, 0, 0);
        let clock = FixedClock::at(now);
        assert_eq!(
            time_ago_in_words(dt, clock.now()).into_string(),
            "2 days ago"
        );
    }

    #[test]
    fn time_ago_future() {
        let now = utc(2026, 1, 1, 12, 0, 0);
        let dt = utc(2026, 1, 3, 12, 0, 0);
        let clock = FixedClock::at(now);
        assert_eq!(
            time_ago_in_words(dt, clock.now()).into_string(),
            "in 2 days"
        );
    }

    // ── format_datetime ─────────────────────────────────────────────────────

    #[test]
    fn format_datetime_custom_format() {
        let dt = utc(2026, 6, 7, 14, 32, 1);
        assert_eq!(
            format_datetime(dt, "%Y-%m-%d %H:%M:%S").into_string(),
            "2026-06-07 14:32:01"
        );
    }

    #[test]
    fn format_datetime_date_only() {
        let dt = utc(2026, 6, 7, 14, 32, 1);
        assert_eq!(format_datetime(dt, "%Y-%m-%d").into_string(), "2026-06-07");
    }

    #[test]
    fn format_datetime_names_the_utc_zone() {
        let dt = utc(2026, 6, 7, 14, 32, 1);
        assert_eq!(
            format_datetime(dt, "%a, %d %b %Y %H:%M %Z").into_string(),
            "Sun, 07 Jun 2026 14:32 UTC"
        );
    }

    #[test]
    fn format_datetime_falls_back_on_a_bad_pattern() {
        let dt = utc(2026, 6, 7, 14, 32, 1);
        assert_eq!(
            format_datetime(dt, "%Y-%m-%d %").into_string(),
            "2026-06-07T14:32:01Z"
        );
    }

    #[test]
    fn time_ago_truncates_partial_seconds() {
        let dt = utc(2026, 1, 1, 12, 0, 0);
        let now = dt
            .checked_add(jiff::SignedDuration::from_millis(1_999))
            .unwrap();
        assert_eq!(time_ago_in_words(dt, now).into_string(), "1 second ago");
        assert_eq!(time_ago_in_words(now, dt).into_string(), "in 1 second");
    }
}
