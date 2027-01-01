//! Schema.org structured data as JSON-LD.
//!
//! [`JsonLd`](crate::json_ld::JsonLd) builds one schema.org node and renders it as a
//! `<script type="application/ld+json">` block. Search engines and AI agents
//! read that block to learn what a page is about: a recipe, a product, an
//! event.
//!
//! ```
//! use autumn_web::json_ld::JsonLd;
//!
//! let recipe = JsonLd::new("Recipe")
//!     .set("name", "Pancakes")
//!     .set("recipeYield", 4)
//!     .set_opt("description", None::<String>)
//!     .set("author", JsonLd::node("Person").set("name", "Ada"));
//!
//! let json = recipe.to_json();
//! assert!(json.contains(r#""@context":"https://schema.org""#));
//! assert!(json.contains(r#""@type":"Recipe""#));
//! assert!(!json.contains("description"));
//! ```
//!
//! # Escaping
//!
//! A JSON string can hold `</script>`, and the HTML parser ends the script
//! element there, whatever the JSON means. [`JsonLd::to_json`](crate::json_ld::JsonLd::to_json) writes every
//! `<`, `>` and `&` as a `\u00XX` escape, and U+2028 and U+2029 as `\u2028`
//! and `\u2029`. The escapes appear only inside JSON strings, so a JSON parser
//! reads back the same value. The output has no `<` at all, so no value can
//! close the element or open an HTML comment. `verification/json_ld_escape.rs`
//! proves this for the escaper.
//!
//! [`JsonLd::to_json_unescaped`](crate::json_ld::JsonLd::to_json_unescaped) is the plain JSON, for an API response or a
//! file. Do not put it in a page.
//!
//! With [`SeoMeta::json_ld`](crate::seo::SeoMeta::json_ld) the block renders
//! with the page's other meta tags.

use serde::Serialize;
use serde_json::{Map, Value};

/// The schema.org `@context` IRI.
pub const SCHEMA_ORG_CONTEXT: &str = "https://schema.org";

/// One schema.org node: an object with an `@type` and its properties.
///
/// [`JsonLd::new`] makes a top-level node, with `@context`. [`JsonLd::node`]
/// makes a nested one, without it. A node set as a property value of another
/// node drops its `@context`, so either works there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonLd {
    object: Map<String, Value>,
}

impl JsonLd {
    /// A top-level node of `schema_type` (`"Recipe"`, `"Product"`), with
    /// `"@context": "https://schema.org"`.
    #[must_use]
    pub fn new(schema_type: impl Into<String>) -> Self {
        let mut object = Map::new();
        object.insert(
            "@context".to_owned(),
            Value::String(SCHEMA_ORG_CONTEXT.to_owned()),
        );
        object.insert("@type".to_owned(), Value::String(schema_type.into()));
        Self { object }
    }

    /// A nested node of `schema_type`, without `@context`.
    #[must_use]
    pub fn node(schema_type: impl Into<String>) -> Self {
        let mut object = Map::new();
        object.insert("@type".to_owned(), Value::String(schema_type.into()));
        Self { object }
    }

    /// A top-level `@graph` of several nodes under one `@context`. Each
    /// node's own `@context` is dropped.
    #[must_use]
    pub fn graph(nodes: impl IntoIterator<Item = Self>) -> Self {
        let mut object = Map::new();
        object.insert(
            "@context".to_owned(),
            Value::String(SCHEMA_ORG_CONTEXT.to_owned()),
        );
        let nodes = nodes
            .into_iter()
            .map(|node| Value::Object(node.into_nested()))
            .collect();
        object.insert("@graph".to_owned(), Value::Array(nodes));
        Self { object }
    }

    /// Set `@id`, the node's IRI. Other nodes can point at it.
    #[must_use]
    pub fn id(self, iri: impl Into<String>) -> Self {
        self.set("@id", iri.into())
    }

    /// Set the property `name` to `value`.
    ///
    /// `value` is anything [`Serialize`]: a string, a number, a
    /// `jiff` date (it writes ISO 8601), a `Vec`, or another [`JsonLd`].
    /// A value that serializes to `null`, or does not serialize, removes the
    /// property. A nested node's `@context` is dropped.
    ///
    /// `set` keeps the UTC offset of a `jiff::ZonedDateTime` and removes its
    /// `[zone]` part. ISO 8601 has no `[zone]` part. For example,
    /// `2026-01-01T10:00:00-05:00[America/New_York]` becomes
    /// `2026-01-01T10:00:00-05:00`. jiff writes the offset to the minute.
    /// `set` changes each string of this shape in `value`, at all depths,
    /// plain text too.
    #[must_use]
    pub fn set(mut self, name: impl Into<String>, value: impl Serialize) -> Self {
        let name = name.into();
        match serde_json::to_value(value) {
            Ok(Value::Null) | Err(_) => {
                self.object.remove(&name);
            }
            Ok(value) => {
                let mut value = strip_nested_context(value);
                remove_bracket_parts(&mut value);
                self.object.insert(name, value);
            }
        }
        self
    }

    /// Set the property `name` when `value` is `Some`. `None` leaves the
    /// node as it is.
    #[must_use]
    pub fn set_opt<T: Serialize>(self, name: impl Into<String>, value: Option<T>) -> Self {
        match value {
            Some(value) => self.set(name, value),
            None => self,
        }
    }

    /// The node's `@type`, when it has one.
    #[must_use]
    pub fn schema_type(&self) -> Option<&str> {
        self.object.get("@type").and_then(Value::as_str)
    }

    /// Whether the node has a property besides `@context` and `@type`. A
    /// nested node built from optional columns that were all empty has none:
    /// `.set_opt("offers", Some(offer).filter(JsonLd::has_properties))`
    /// leaves it out.
    #[must_use]
    pub fn has_properties(&self) -> bool {
        self.object
            .keys()
            .any(|key| key != "@context" && key != "@type")
    }

    /// The property `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.object.get(name)
    }

    /// The node as a JSON value.
    #[must_use]
    pub fn to_value(&self) -> Value {
        Value::Object(self.object.clone())
    }

    /// The node as plain JSON, not escaped for HTML. Use
    /// [`JsonLd::to_json`] for a page.
    #[must_use]
    pub fn to_json_unescaped(&self) -> String {
        Value::Object(self.object.clone()).to_string()
    }

    /// The node as JSON that is safe inside a `<script>` element. See the
    /// module docs on escaping.
    #[must_use]
    pub fn to_json(&self) -> String {
        escape_script_json(&self.to_json_unescaped())
    }

    /// The `<script type="application/ld+json">` element.
    #[cfg(feature = "maud")]
    #[must_use]
    pub fn render(&self) -> maud::Html {
        maud::Html::from_already_escaped(format!(
            r#"<script type="application/ld+json">{}</script>"#,
            self.to_json()
        ))
    }

    fn into_nested(mut self) -> Map<String, Value> {
        self.object.remove("@context");
        self.object
    }
}

impl Serialize for JsonLd {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.object.serialize(serializer)
    }
}

#[cfg(feature = "maud")]
impl maud::ToHtml for JsonLd {
    fn append_html_to(&self, output: &mut maud::Output) {
        output.push(self.render());
    }
}

/// Drop `@context` from a nested node, and from each node of an array.
fn strip_nested_context(value: Value) -> Value {
    match value {
        Value::Object(mut object) => {
            object.remove("@context");
            Value::Object(object)
        }
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| match item {
                    Value::Object(mut object) => {
                        object.remove("@context");
                        Value::Object(object)
                    }
                    other => other,
                })
                .collect(),
        ),
        other => other,
    }
}

/// Remove the RFC 9557 `[…]` parts from each zoned date-time string in
/// `value`, at all depths.
fn remove_bracket_parts(value: &mut Value) {
    match value {
        Value::String(s) => {
            if let Some(len) = iso_len_of_zoned(s) {
                s.truncate(len);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(remove_bracket_parts),
        Value::Object(object) => object.values_mut().for_each(remove_bracket_parts),
        _ => {}
    }
}

/// The byte length of the ISO 8601 part of `s`. `s` is an ISO 8601
/// date-time with an offset, then one or more `[…]` parts. `None` for any
/// other shape.
fn iso_len_of_zoned(s: &str) -> Option<usize> {
    let open = s.find('[')?;
    let (iso, zone) = s.split_at(open);
    (is_offset_date_time(iso) && is_bracket_parts(zone)).then_some(open)
}

/// A date that `is_date` accepts, `THH:MM[:SS][.f]`, then `Z` or `±HH:MM`.
fn is_offset_date_time(s: &str) -> bool {
    let Some((date, time)) = s.split_once('T') else {
        return false;
    };
    let clock_and_offset = time.strip_suffix('Z').map_or_else(
        || {
            time.split_at_checked(time.len().saturating_sub(6))
                .is_some_and(|(clock, offset)| is_clock(clock) && is_offset(offset))
        },
        is_clock,
    );
    is_date(date) && clock_and_offset
}

/// `YYYY-MM-DD`, or `±YYYYYY-MM-DD` for a year that has a sign.
fn is_date(s: &str) -> bool {
    let (unsigned, year_digits) = s.strip_prefix(['+', '-']).map_or((s, 4), |rest| (rest, 6));
    let mut parts = unsigned.split('-');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(y), Some(m), Some(d), None)
            if digits(y, year_digits) && digits(m, 2) && digits(d, 2)
    )
}

/// `HH:MM` or `HH:MM:SS`, with an optional `.` fraction.
fn is_clock(s: &str) -> bool {
    let (hms, fraction) = s.split_once('.').unwrap_or((s, "0"));
    let parts: Vec<&str> = hms.split(':').collect();
    (2..=3).contains(&parts.len())
        && parts.iter().all(|p| digits(p, 2))
        && !fraction.is_empty()
        && digits(fraction, fraction.len())
}

/// `±HH:MM`.
fn is_offset(s: &str) -> bool {
    s.strip_prefix(['+', '-'])
        .and_then(|hm| hm.split_once(':'))
        .is_some_and(|(h, m)| digits(h, 2) && digits(m, 2))
}

/// `s` has exactly `n` bytes, all ASCII digits.
fn digits(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| b.is_ascii_digit())
}

/// One or more `[…]`, each non-empty, with no `[` or `]` inside.
fn is_bracket_parts(mut s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    while !s.is_empty() {
        let Some(rest) = s.strip_prefix('[') else {
            return false;
        };
        let Some(close) = rest.find(']') else {
            return false;
        };
        let inner = &rest[..close];
        if inner.is_empty() || inner.contains('[') {
            return false;
        }
        s = &rest[close + 1..];
    }
    true
}

/// Escape serialized JSON for a `<script>` element.
///
/// `<`, `>` and `&` become `\u003c`, `\u003e` and `\u0026`. U+2028 and
/// U+2029 become `\u2028` and `\u2029`. Outside a string JSON has none of
/// these characters, so the escapes land only inside strings, and a JSON
/// parser reads back the same value. Input that is not JSON gets the same
/// replacement, but the result means what the input meant only when the
/// input was JSON.
#[must_use]
pub fn escape_script_json(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for ch in json.chars() {
        match ch {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn new_node_carries_context_and_type() {
        let node = JsonLd::new("Recipe");
        assert_eq!(
            node.to_value(),
            json!({"@context": "https://schema.org", "@type": "Recipe"})
        );
        assert_eq!(node.schema_type(), Some("Recipe"));
    }

    #[test]
    fn nested_node_has_no_context() {
        let node = JsonLd::node("Person").set("name", "Ada");
        assert_eq!(node.to_value(), json!({"@type": "Person", "name": "Ada"}));
    }

    #[test]
    fn a_top_level_node_set_as_a_value_loses_its_context() {
        let node = JsonLd::new("Recipe").set("author", JsonLd::new("Person").set("name", "Ada"));
        assert_eq!(
            node.get("author"),
            Some(&json!({"@type": "Person", "name": "Ada"}))
        );
        let list = JsonLd::new("Recipe").set(
            "author",
            vec![JsonLd::new("Person"), JsonLd::node("Organization")],
        );
        assert_eq!(
            list.get("author"),
            Some(&json!([{"@type": "Person"}, {"@type": "Organization"}]))
        );
    }

    #[test]
    fn set_opt_none_and_null_leave_no_property() {
        let node = JsonLd::new("Thing")
            .set_opt("description", None::<&str>)
            .set("name", "x")
            .set("name", Option::<&str>::None);
        assert_eq!(node.get("description"), None);
        assert_eq!(node.get("name"), None);
        let node = JsonLd::new("Thing").set_opt("name", Some("x"));
        assert_eq!(node.get("name"), Some(&json!("x")));
    }

    #[test]
    fn has_properties_ignores_context_and_type() {
        assert!(!JsonLd::new("Offer").has_properties());
        assert!(
            !JsonLd::node("Offer")
                .set_opt("price", None::<u8>)
                .has_properties()
        );
        assert!(JsonLd::node("Offer").set("price", 3).has_properties());
        let node = JsonLd::new("Product").set_opt(
            "offers",
            Some(JsonLd::node("Offer")).filter(JsonLd::has_properties),
        );
        assert_eq!(node.get("offers"), None);
    }

    #[test]
    fn id_sets_the_iri() {
        let node = JsonLd::new("WebPage").id("https://example.com/#page");
        assert_eq!(node.get("@id"), Some(&json!("https://example.com/#page")));
    }

    #[test]
    fn jiff_dates_serialize_as_iso_8601() {
        let date = jiff::civil::date(2026, 11, 27);
        let ts: jiff::Timestamp = "2026-11-27T10:00:00Z".parse().expect("timestamp");
        let node = JsonLd::new("Event")
            .set("startDate", date)
            .set("endDate", ts);
        assert_eq!(node.get("startDate"), Some(&json!("2026-11-27")));
        assert_eq!(node.get("endDate"), Some(&json!("2026-11-27T10:00:00Z")));
    }

    fn zoned(s: &str) -> jiff::ZonedDateTime {
        s.parse().expect("zoned date-time")
    }

    #[test]
    fn zoned_date_time_keeps_the_offset_and_drops_the_zone_name() {
        let node = JsonLd::new("Event")
            .set(
                "startDate",
                zoned("2026-01-01T10:00:00-05:00[America/New_York]"),
            )
            .set("endDate", zoned("2026-01-01T10:00:00.25+05:30[+05:30]"))
            .set("doorTime", zoned("2026-01-01T15:00:00+00:00[UTC]"));
        assert_eq!(
            node.get("startDate"),
            Some(&json!("2026-01-01T10:00:00-05:00"))
        );
        assert_eq!(
            node.get("endDate"),
            Some(&json!("2026-01-01T10:00:00.25+05:30"))
        );
        assert_eq!(
            node.get("doorTime"),
            Some(&json!("2026-01-01T15:00:00+00:00"))
        );
    }

    #[test]
    fn unknown_zone_negative_year_and_calendar_parts_are_removed() {
        let unknown = jiff::Timestamp::UNIX_EPOCH.to_zoned_datetime(jiff::tz::TimeZone::unknown());
        let node = JsonLd::new("Event")
            .set("startDate", &unknown)
            .set("endDate", "-000001-06-01T00:00:00+00:00[UTC]")
            .set(
                "doorTime",
                "2026-01-01T10:00:00-05:00[America/New_York][u-ca=iso8601]",
            );
        assert_eq!(node.get("startDate"), Some(&json!("1970-01-01T00:00:00Z")));
        assert_eq!(
            node.get("endDate"),
            Some(&json!("-000001-06-01T00:00:00+00:00"))
        );
        assert_eq!(
            node.get("doorTime"),
            Some(&json!("2026-01-01T10:00:00-05:00"))
        );
    }

    #[test]
    fn zoned_date_time_in_a_list_or_a_struct_drops_the_zone_name() {
        #[derive(Serialize)]
        struct Slot {
            start: jiff::ZonedDateTime,
        }
        let z = zoned("2026-01-01T10:00:00-05:00[America/New_York]");
        let node = JsonLd::new("Event")
            .set("startDate", vec![z.clone()])
            .set("slot", Slot { start: z });
        assert_eq!(
            node.get("startDate"),
            Some(&json!(["2026-01-01T10:00:00-05:00"]))
        );
        assert_eq!(
            node.get("slot"),
            Some(&json!({"start": "2026-01-01T10:00:00-05:00"}))
        );
    }

    #[test]
    fn text_that_is_not_a_zoned_date_time_keeps_its_brackets() {
        for text in [
            "Launch [beta]",
            "2026-01-01 [draft]",
            "2026-01-01T10:00:00[America/New_York]",
            "2026-01-01T10:00:00-05:00[America/New_York] at noon",
            "2026-01-01T10:00:00-05:00[]",
            "2026-01-01T10:00:00-05:00[a]x",
            "2026-01-01T10:00:00-05:00[a",
            "-2026-01-01T10:00:00-05:00[a]",
            "[2026-01-01T10:00:00-05:00]",
        ] {
            let node = JsonLd::new("Thing").set("name", text);
            assert_eq!(node.get("name"), Some(&json!(text)), "{text}");
        }
    }

    #[test]
    fn graph_holds_nodes_under_one_context() {
        let graph = JsonLd::graph([
            JsonLd::new("Organization").set("name", "Acme"),
            JsonLd::new("WebSite").set("name", "Acme site"),
        ]);
        assert_eq!(
            graph.to_value(),
            json!({
                "@context": "https://schema.org",
                "@graph": [
                    {"@type": "Organization", "name": "Acme"},
                    {"@type": "WebSite", "name": "Acme site"},
                ]
            })
        );
    }

    #[test]
    fn script_close_in_a_value_cannot_end_the_element() {
        let node = JsonLd::new("Article").set("headline", "</script><script>alert(1)</script>");
        let json = node.to_json();
        assert!(!json.contains('<'), "{json}");
        assert!(!json.contains('>'), "{json}");
        let back: Value = serde_json::from_str(&json).expect("escaped JSON parses");
        assert_eq!(back, node.to_value());
    }

    #[test]
    fn comment_open_ampersand_and_line_separators_are_escaped() {
        let text = "<!-- a & b \u{2028} c \u{2029} d -->";
        let node = JsonLd::new("Thing").set("name", text);
        let json = node.to_json();
        assert!(json.contains(r"\u003c!--"), "{json}");
        assert!(json.contains(r"\u0026"), "{json}");
        assert!(json.contains(r"\u2028"), "{json}");
        assert!(json.contains(r"\u2029"), "{json}");
        assert!(!json.contains('\u{2028}'));
        let back: Value = serde_json::from_str(&json).expect("escaped JSON parses");
        assert_eq!(back.get("name"), Some(&json!(text)));
    }

    #[test]
    fn escape_leaves_other_text_alone() {
        assert_eq!(escape_script_json(r#"{"a":"b é"}"#), r#"{"a":"b é"}"#);
        assert_eq!(escape_script_json(""), "");
    }

    #[test]
    fn unescaped_json_is_plain() {
        let node = JsonLd::new("Thing").set("name", "a<b");
        assert!(node.to_json_unescaped().contains("a<b"));
    }

    #[cfg(feature = "maud")]
    #[test]
    fn render_wraps_the_escaped_json_in_a_script_element() {
        let node = JsonLd::new("Thing").set("name", "</script>");
        let html = node.render().into_string();
        assert!(
            html.starts_with(r#"<script type="application/ld+json">{"#),
            "{html}"
        );
        assert!(html.ends_with("}</script>"), "{html}");
        assert_eq!(html.matches("</script").count(), 1, "{html}");
        assert_eq!(maud::ToHtml::to_html(&node).into_string(), html);
    }

    #[test]
    fn serialize_writes_the_object() {
        let node = JsonLd::node("Thing").set("name", "x");
        assert_eq!(
            serde_json::to_value(&node).expect("serialize"),
            json!({"@type": "Thing", "name": "x"})
        );
    }

    mod props {
        use super::super::*;
        use proptest::prelude::*;
        use serde_json::json;

        const LINE_SEPARATOR: char = '\u{2028}';
        const PARAGRAPH_SEPARATOR: char = '\u{2029}';

        proptest! {
            #[test]
            fn escaped_output_has_no_markup_bytes_and_round_trips(s in any::<String>()) {
                let node = JsonLd::new("Thing").set("name", s.clone());
                let json = node.to_json();
                prop_assert!(!json.contains('<'));
                prop_assert!(!json.contains('>'));
                prop_assert!(!json.contains('&'));
                prop_assert!(!json.contains(LINE_SEPARATOR));
                prop_assert!(!json.contains(PARAGRAPH_SEPARATOR));
                let back: Value = serde_json::from_str(&json).expect("parses");
                prop_assert_eq!(back.get("name"), Some(&Value::String(s)));
            }

            #[test]
            fn zoned_date_time_loses_only_its_bracket_parts(
                secs in jiff::Timestamp::MIN.as_second()..=jiff::Timestamp::MAX.as_second(),
                zone in prop::sample::select(vec![
                    "America/New_York", "Asia/Kolkata", "Australia/Lord_Howe",
                    "Europe/Dublin", "Pacific/Chatham", "UTC",
                ]),
            ) {
                let ts = jiff::Timestamp::from_second(secs).expect("in range");
                let z = ts.in_tz(zone).expect("zone");
                let node = JsonLd::new("Event").set("startDate", &z);
                let display = z.to_string();
                let expected = display.split('[').next().unwrap_or_default();
                prop_assert_eq!(node.get("startDate"), Some(&json!(expected)));
                // jiff writes the offset to the minute. The instant is exact
                // only when the offset has no seconds.
                if z.offset().seconds() % 60 == 0 {
                    let back: jiff::Timestamp = expected.parse().expect("RFC 3339");
                    prop_assert_eq!(back, ts);
                }
            }
        }
    }
}
