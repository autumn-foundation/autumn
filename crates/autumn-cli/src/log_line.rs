//! One line of an application log, parsed once.
//!
//! `autumn canary verdict`, `canary watch`, `logs triage`, `slo check` and
//! `slo replay` ask one line for several things: its latency, status, route,
//! level, request id. A [`LogLine`] holds the parsed line, so each question
//! is a lookup, and a JSON line is parsed one time however many are asked.

use std::borrow::Cow;

use serde_json::Value;

/// One log line that is not blank and not part of the event above it.
pub enum LogLine<'a> {
    /// A line that opens with `{`: the parsed object, or `None` when it is
    /// not JSON.
    Json(Option<Value>),
    /// Any other line.
    Text {
        /// The line as written.
        raw: &'a str,
        /// The line without its ANSI escape sequences.
        plain: Cow<'a, str>,
    },
}

impl<'a> LogLine<'a> {
    /// The line, or `None` when it is blank or one of the `at <file>:<line>`
    /// and `in <span>` lines the pretty format writes under each event.
    #[must_use]
    pub fn parse(line: &'a str) -> Option<Self> {
        let raw = line.trim();
        if raw.is_empty() {
            return None;
        }
        if raw.starts_with('{') {
            return Some(Self::Json(serde_json::from_str(raw).ok()));
        }
        let plain = if raw.contains('\u{1b}') {
            Cow::Owned(strip_ansi(raw))
        } else {
            Cow::Borrowed(raw)
        };
        let continuation = plain.starts_with("at ") || plain.starts_with("in ");
        (!continuation).then_some(Self::Text { raw, plain })
    }

    /// `true` for a `#` comment, which the commands that read requests skip.
    #[must_use]
    pub fn is_comment(&self) -> bool {
        matches!(self, Self::Text { raw, .. } if raw.starts_with('#'))
    }

    /// The latency in milliseconds: a bare number, a JSON `duration_ms`, or
    /// a text `duration_ms=` / `duration_ms: `.
    #[must_use]
    pub fn latency_ms(&self) -> Option<f64> {
        match self {
            Self::Json(value) => json_field(value.as_ref()?, "duration_ms")?.as_f64(),
            Self::Text { raw, plain } => raw.parse().ok().or_else(|| pair_value(plain)),
        }
    }

    /// The latency, when it is one a request can have.
    #[must_use]
    pub fn request_ms(&self) -> Option<f64> {
        self.latency_ms().filter(|ms| ms.is_finite() && *ms >= 0.0)
    }

    /// The HTTP status: a JSON `status` (number or string), or a text
    /// `status=` / `status: `.
    #[must_use]
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Json(value) => {
                let status = json_field(value.as_ref()?, "status")?;
                let status = status.as_u64().or_else(|| status.as_str()?.parse().ok())?;
                u16::try_from(status).ok()
            }
            Self::Text { plain, .. } => text_field(plain, "status")?.parse().ok(),
        }
    }

    /// The text of the field `name`: a JSON string, or a text `name=` /
    /// `name: `.
    #[must_use]
    pub fn field(&self, name: &str) -> Option<&str> {
        match self {
            Self::Json(value) => json_field(value.as_ref()?, name)?.as_str(),
            Self::Text { plain, .. } => text_field(plain, name),
        }
    }

    /// The time, from the `timestamp` of a JSON event or the leading
    /// timestamp of a text event.
    #[must_use]
    pub fn timestamp(&self) -> Option<jiff::Timestamp> {
        match self {
            Self::Json(value) => value.as_ref()?.get("timestamp")?.as_str()?.parse().ok(),
            Self::Text { plain, .. } => plain.split_whitespace().next()?.parse().ok(),
        }
    }
}

/// A field of a JSON event, at the top level or under `fields`.
fn json_field<'v>(value: &'v Value, name: &str) -> Option<&'v Value> {
    value.get(name).or_else(|| value.get("fields")?.get(name))
}

/// The number after a `duration_ms` key that starts a word: `duration_ms=12.5`
/// (the compact and full text formats) or `duration_ms: 12.5` (the pretty
/// format).
fn pair_value(line: &str) -> Option<f64> {
    const KEY: &str = "duration_ms";
    let mut from = 0;
    while let Some(at) = line.get(from..)?.find(KEY) {
        let start = from + at;
        let starts_word = line[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '.'));
        let after = &line[start + KEY.len()..];
        let rest = after.strip_prefix('=').or_else(|| after.strip_prefix(": "));
        if starts_word && let Some(rest) = rest {
            let end = rest
                .find(|c: char| c.is_whitespace() || c == ',' || c == '}')
                .unwrap_or(rest.len());
            return rest[..end].trim_matches('"').parse().ok();
        }
        from = start + KEY.len();
    }
    None
}

/// The value after a `key=` or `key: ` that starts a word, without quotes.
fn text_field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let mut from = 0;
    while let Some(at) = line.get(from..)?.find(key) {
        let start = from + at;
        let starts_word = line[..start]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '.'));
        let after = &line[start + key.len()..];
        let rest = after.strip_prefix('=').or_else(|| after.strip_prefix(": "));
        if starts_word && let Some(rest) = rest {
            let end = rest
                .find(|c: char| c.is_whitespace() || c == ',')
                .unwrap_or(rest.len());
            let value = rest[..end].trim_matches('"');
            return (!value.is_empty()).then_some(value);
        }
        from = start + key.len();
    }
    None
}

/// `line` without its ANSI escape sequences (`ESC [ … letter`).
fn strip_ansi(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.next() == Some('[') {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Latency, status and route of one line, and whether it has a timestamp.
    type Answers = (Option<f64>, Option<u16>, Option<String>, bool);

    fn read(line: &str) -> Option<Answers> {
        let line = LogLine::parse(line)?;
        Some((
            line.latency_ms(),
            line.status(),
            line.field("route").map(str::to_owned),
            line.timestamp().is_some(),
        ))
    }

    #[test]
    fn one_parsed_line_answers_every_question_in_every_format() {
        let expected = Some((Some(4.5), Some(500), Some("/a".to_owned()), true));
        for line in [
            r#"{"timestamp":"2026-12-16T10:00:00Z","fields":{"duration_ms":4.5,"status":500,"route":"/a"}}"#,
            r#"{"timestamp":"2026-12-16T10:00:00Z","duration_ms":4.5,"status":"500","route":"/a"}"#,
            r#"2026-12-16T10:00:00Z  INFO autumn::access: served duration_ms=4.5 status=500 route="/a""#,
            "  2026-12-16T10:00:00Z  INFO autumn::access: served duration_ms: 4.5, status: 500, route: /a\r",
            "\u{1b}[2m2026-12-16T10:00:00Z\u{1b}[0m \u{1b}[32mINFO\u{1b}[0m \u{1b}[3mduration_ms\u{1b}[0m=4.5 status=500 route=/a",
        ] {
            assert_eq!(read(line), expected, "{line}");
        }
    }

    #[test]
    fn a_top_level_field_wins_over_one_under_fields() {
        let line = r#"{"status":200,"fields":{"status":500,"duration_ms":1}}"#;
        assert_eq!(read(line), Some((Some(1.0), Some(200), None, false)));
    }

    #[test]
    fn blank_lines_and_pretty_continuations_are_not_lines() {
        for line in [
            "",
            "  \t",
            "    at src/main.rs:12",
            "\u{1b}[2min\u{1b}[0m a_span",
        ] {
            assert!(LogLine::parse(line).is_none(), "{line:?}");
        }
    }

    #[test]
    fn only_a_line_that_opens_with_a_hash_is_a_comment() {
        assert!(LogLine::parse("  # note").unwrap().is_comment());
        assert!(!LogLine::parse("12.5 # note").unwrap().is_comment());
        assert!(!LogLine::parse("{").unwrap().is_comment());
    }

    #[test]
    fn a_broken_json_line_is_a_line_that_answers_nothing() {
        for line in [
            "{",
            r#"{"duration_ms":1"#,
            r#"{"duration_ms":1} status=200"#,
        ] {
            assert_eq!(read(line), Some((None, None, None, false)), "{line}");
        }
    }

    #[test]
    fn a_request_latency_is_finite_and_not_negative() {
        let ms = |line| LogLine::parse(line).unwrap().request_ms();
        assert_eq!(ms("0"), Some(0.0));
        for line in ["-1", "inf", "NaN", r#"{"duration_ms":-1}"#] {
            assert_eq!(ms(line), None, "{line}");
        }
    }
}
