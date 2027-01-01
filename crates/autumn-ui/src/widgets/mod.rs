//! Server-rendered widgets: display primitives, charts and data views.
//!
//! Each widget is a pure function that returns [`maud::Html`]. Widgets
//! compose: pass the output of one as the body of another. Every widget is
//! CSP-safe (no inline JS) and escapes the text it is given.
//!
//! autumn-web re-exports every widget at `autumn_web::widgets`, so a UI
//! crate and the app render the same markup. The widget styles are in
//! [`crate::widgets_css`].
//!
//! # Features
//!
//! The core widgets need the `maud` feature. An opt-in family has its own
//! feature, which also adds its CSS to the bundle (issue #3408):
//!
//! | Feature | Widgets |
//! |---------|---------|
//! | `widgets-search` | `active_search`, `autocomplete_input` (single or tags mode) |
//! | `widgets-social` | `reaction_controls`, `comment_thread`, `infinite_feed` |
//! | `widgets-workflow` | `transition_controls`, `bulk_actions_form` |
//! | `widgets-charts` | `sparkline`, `bar_chart`, `line_chart` |

#[cfg(feature = "widgets-charts")]
mod charts;
#[cfg(feature = "maud")]
mod data;
#[cfg(feature = "maud")]
mod feedback;
#[cfg(feature = "maud")]
mod layout;
// `nav` also holds `localized_path`, which needs no `maud`.
mod nav;
#[cfg(feature = "widgets-search")]
mod search;
#[cfg(feature = "widgets-social")]
mod social;
#[cfg(feature = "widgets-workflow")]
mod workflow;

#[cfg(feature = "widgets-charts")]
pub use charts::*;
#[cfg(feature = "maud")]
pub use data::*;
#[cfg(feature = "maud")]
pub use feedback::*;
#[cfg(feature = "maud")]
pub use layout::*;
pub use nav::*;
#[cfg(feature = "widgets-search")]
pub use search::*;
#[cfg(feature = "widgets-social")]
pub use social::*;
#[cfg(feature = "maud")]
use support::{assert_named, merge_class, selector_to_id};
#[cfg(feature = "widgets-workflow")]
pub use workflow::*;

// The toast constants need no `maud`: an app without `maud` can still target the
// region in an OOB swap or an `HX-Trigger`.

/// The default id for the `toast_region` container, and the OOB target
/// `toast` appends into.
///
/// Drop `toast_region(DEFAULT_TOAST_REGION_ID)` once in your base layout;
/// `toast(msg, variant)` then appends into it out-of-band.
pub const DEFAULT_TOAST_REGION_ID: &str = "toast-region";

/// The time a toast shows before it fades out, when you do not set
/// `ToastConfig::duration`. The stylesheet default (`5s`) must match.
pub const DEFAULT_TOAST_DURATION: std::time::Duration = std::time::Duration::from_secs(5);

/// Render `content` inside the `<h1>`–`<h6>` element selected by `level`, with
/// `class` applied and an optional `id` (used by [`modal`] so `aria-labelledby`
/// has a target). Shared by every widget with a configurable heading level
/// (`card`, `hero`, `modal`, ...) so an `HeadingLevel` variant is matched in
/// one place.
#[cfg(feature = "maud")]
fn heading(level: HeadingLevel, id: Option<&str>, class: &str, content: &maud::Html) -> maud::Html {
    maud::html! {
        @match level {
            HeadingLevel::H1 => h1 id=[id] class=(class) { (content) },
            HeadingLevel::H2 => h2 id=[id] class=(class) { (content) },
            HeadingLevel::H3 => h3 id=[id] class=(class) { (content) },
            HeadingLevel::H4 => h4 id=[id] class=(class) { (content) },
            HeadingLevel::H5 => h5 id=[id] class=(class) { (content) },
            HeadingLevel::H6 => h6 id=[id] class=(class) { (content) },
        }
    }
}

/// Sort direction for an allowlisted list query column.
///
/// This is the one sort-direction type of the framework: autumn-web's
/// `ListQuery::direction` returns it, the `data_table` widget renders
/// header links with it, and the repository `list()` method applies it.
/// autumn-web re-exports it as `autumn_web::pagination::SortDir` and
/// `autumn_web::widgets::SortDir`.
///
/// `Asc` is the default — an absent or unrecognized `dir=` query parameter
/// resolves to ascending order (see [`SortDir::from_param`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortDir {
    /// Ascending order (the default).
    #[default]
    Asc,
    /// Descending order.
    Desc,
}

impl SortDir {
    /// Query-parameter value: `"asc"` or `"desc"`.
    #[must_use]
    pub const fn param_value(self) -> &'static str {
        match self {
            Self::Asc => "asc",
            Self::Desc => "desc",
        }
    }

    /// `aria-sort` attribute value: `"ascending"` or `"descending"`.
    #[must_use]
    pub const fn aria_value(self) -> &'static str {
        match self {
            Self::Asc => "ascending",
            Self::Desc => "descending",
        }
    }

    /// Returns the opposite direction.
    #[must_use]
    pub const fn toggled(self) -> Self {
        match self {
            Self::Asc => Self::Desc,
            Self::Desc => Self::Asc,
        }
    }

    /// Parse a `dir=` query value. Only `"desc"` (case-insensitive) selects
    /// [`SortDir::Desc`]; **every other value — including an empty string, a
    /// typo, or a missing parameter — falls back to [`SortDir::Asc`]**. A list
    /// endpoint must never 400 on a malformed direction.
    #[must_use]
    pub const fn from_param(value: &str) -> Self {
        if value.eq_ignore_ascii_case("desc") {
            Self::Desc
        } else {
            Self::Asc
        }
    }
}

/// Helpers that autumn-web's widgets share with these. Not a stable API.
#[doc(hidden)]
pub mod support {
    /// `url` with its comment-page cursor set to `after`.
    ///
    /// The function removes each `after` pair that `url` has, then adds
    /// `after={after}` when `after` is `Some`. A `#fragment` stays at the end.
    /// Thus a host page can pass its current address as `return_to`.
    #[cfg(feature = "widgets-social")]
    #[must_use]
    pub fn with_page_cursor(url: &str, after: Option<i64>) -> String {
        let (address, fragment) = match url.split_once('#') {
            Some((address, fragment)) => (address, Some(fragment)),
            None => (url, None),
        };
        let (path, query) = address.split_once('?').unwrap_or((address, ""));
        let cursor = after.map(|after| format!("after={after}"));
        let pairs: Vec<&str> = query
            .split('&')
            .filter(|pair| !pair.is_empty() && *pair != "after" && !pair.starts_with("after="))
            .chain(cursor.as_deref())
            .collect();
        let mut out = path.to_owned();
        if !pairs.is_empty() {
            out.push('?');
            out.push_str(&pairs.join("&"));
        }
        if let Some(fragment) = fragment {
            out.push('#');
            out.push_str(fragment);
        }
        out
    }

    /// Strip a leading `#` from a CSS ID selector to get a bare element ID.
    ///
    /// `aria-controls` takes an ID (no `#`), while `hx-target` takes a CSS
    /// selector.
    #[must_use]
    pub fn selector_to_id(selector: &str) -> &str {
        selector.strip_prefix('#').unwrap_or(selector)
    }

    /// Build a root element's `class` string: `base`, then the caller's
    /// extra class when it is not empty.
    #[must_use]
    pub fn merge_class(base: &str, extra: Option<&str>) -> String {
        match extra {
            Some(e) if !e.is_empty() => format!("{base} {e}"),
            _ => base.to_string(),
        }
    }

    /// FNV-1a 64-bit hash of `s`. It is the same in every process and on
    /// every platform (unlike `std`'s `DefaultHasher`), so the same input
    /// always gets the same badge variant or avatar color.
    #[must_use]
    pub fn fnv1a_hash(s: &str) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in s.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash
    }

    /// Panic in a debug build when `label` gives no accessible name.
    #[track_caller]
    pub fn assert_named(widget: &str, label: &str) {
        debug_assert!(
            !crate::a11y::is_blank(label),
            "{widget}: the label is empty or blank, so the element has no accessible name"
        );
    }

    /// HTML-escapes `input` (the same 4 characters `maud::escape::escape_to_string`
    /// does: `&`, `<`, `>`, `"`) by appending to `out`.
    ///
    /// `maud::escape::escape_to_string` scans one byte at a time and calls
    /// `String::push`/`push_str` per byte even when nothing needs escaping —
    /// on a scaffolded form's field values (mostly clean prose/numbers, no
    /// `&<>"`) that per-byte dispatch dominated `benches/form_render.rs`'s
    /// profile. This does the identical escape (output verified byte-for-byte
    /// against a naive reference by the `fast_escape_matches_naive_reference`
    /// proptest) but copies each clean run in one `push_str` instead of one
    /// call per byte. Slicing at the positions found below is always on a
    /// UTF-8 char boundary: `&`, `<`, `>`, and `"` are single-byte ASCII code
    /// points, so they can never be a continuation byte of a multi-byte
    /// sequence, and no multi-byte sequence can contain one of those bytes
    /// either.
    #[allow(
        clippy::string_slice,
        reason = "every slice index below comes from a position() match on a single-byte ASCII \
                  value (&, <, >, \"), which can never land inside a multi-byte UTF-8 sequence — \
                  always a char boundary. Proven for arbitrary input by the \
                  fast_escape_matches_naive_reference proptest."
    )]
    #[allow(
        clippy::arithmetic_side_effects,
        reason = "`i + 1` where `i` is a byte index already `< input.len()` (from `bytes.iter().\
                  enumerate()`), and `input.len() <= isize::MAX` is a `str` invariant — cannot \
                  overflow `usize`."
    )]
    pub fn write_escaped(input: &str, out: &mut String) {
        let bytes = input.as_bytes();
        let mut start = 0;
        for (i, &b) in bytes.iter().enumerate() {
            let replacement = match b {
                b'&' => "&amp;",
                b'<' => "&lt;",
                b'>' => "&gt;",
                b'"' => "&quot;",
                _ => continue,
            };
            out.push_str(&input[start..i]);
            out.push_str(replacement);
            start = i + 1;
        }
        out.push_str(&input[start..]);
    }

    /// Append ` {name}="{value}"` with the value escaped.
    pub fn push_attr(out: &mut String, name: &str, value: &str) {
        out.push(' ');
        out.push_str(name);
        out.push_str("=\"");
        write_escaped(value, out);
        out.push('"');
    }

    /// Close a tag: the body and the end tag, or nothing for a void tag.
    #[cfg(feature = "maud")]
    pub fn close_element(out: &mut String, tag: &str, body: &str) {
        out.push('>');
        if !is_void_tag(tag) {
            out.push_str(body);
            out.push_str("</");
            out.push_str(tag);
            out.push('>');
        }
    }

    /// `true` when `tag` is `[a-z][a-z0-9]*` and is not a tag that loads or
    /// runs code or changes the page (`script`, `style`, `iframe`, …).
    #[must_use]
    pub fn is_valid_control_tag(tag: &str) -> bool {
        tag.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            && tag
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            && !matches!(
                tag,
                "script"
                    | "style"
                    | "iframe"
                    | "frame"
                    | "object"
                    | "embed"
                    | "base"
                    | "link"
                    | "meta"
                    | "template"
            )
    }

    /// `true` for an HTML void element: it has no body and no end tag.
    #[must_use]
    pub fn is_void_tag(tag: &str) -> bool {
        matches!(
            tag,
            "area"
                | "base"
                | "br"
                | "col"
                | "embed"
                | "hr"
                | "img"
                | "input"
                | "link"
                | "meta"
                | "source"
                | "track"
                | "wbr"
        )
    }

    /// Keep the attributes a widget may set.
    ///
    /// Drop a malformed name, a name in
    /// `owned`, an `on*` or `hx-on*` handler and `style`, and a second copy of
    /// a name. An inline handler and `style` break a strict CSP.
    #[must_use]
    pub fn clean_attrs<'v>(
        attrs: &[(&'v str, &'v str)],
        owned: &[&str],
    ) -> Vec<(&'v str, &'v str)> {
        let mut kept: Vec<(&str, &str)> = Vec::with_capacity(attrs.len());
        for &(name, value) in attrs {
            let well_formed = name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                && name.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b':'
                });
            let handler = name.starts_with("on")
                || name.starts_with("hx-on")
                || name.starts_with("data-hx-on");
            if well_formed
                && !handler
                && name != "style"
                && !owned.contains(&name)
                && !kept.iter().any(|(k, _)| *k == name)
            {
                kept.push((name, value));
            }
        }
        kept
    }

    /// Write `<tag attrs>body</tag>`. The attributes go through
    /// [`clean_attrs`] and are escaped. A void tag gets no body and no end
    /// tag.
    ///
    /// # Panics
    ///
    /// Panics when `tag` is not `[a-z][a-z0-9]*` or loads or runs code. A
    /// widget passes a literal tag, so this is a bug in the widget.
    #[cfg(feature = "maud")]
    #[must_use]
    pub fn element(tag: &'static str, attrs: &[(&str, &str)], body: maud::Html) -> maud::Html {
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
        close_element(&mut out, tag, &body);
        maud::Html::from_already_escaped(out)
    }
}

#[cfg(test)]
mod tests {
    use super::SortDir;
    use super::support::{fnv1a_hash, merge_class, selector_to_id};

    #[test]
    fn sort_dir_parses_only_desc_as_descending() {
        assert_eq!(SortDir::from_param("desc"), SortDir::Desc);
        assert_eq!(SortDir::from_param("DESC"), SortDir::Desc);
        for other in ["asc", "", "descending", "id;DROP TABLE"] {
            assert_eq!(SortDir::from_param(other), SortDir::Asc, "{other:?}");
        }
        assert_eq!(SortDir::default(), SortDir::Asc);
        assert_eq!(SortDir::Asc.toggled(), SortDir::Desc);
        assert_eq!(SortDir::Desc.param_value(), "desc");
        assert_eq!(SortDir::Asc.aria_value(), "ascending");
    }

    #[test]
    fn support_helpers() {
        assert_eq!(selector_to_id("#hits"), "hits");
        assert_eq!(selector_to_id("hits"), "hits");
        assert_eq!(merge_class("a", Some("b")), "a b");
        assert_eq!(merge_class("a", Some("")), "a");
        assert_eq!(merge_class("a", None), "a");
        assert_eq!(fnv1a_hash(""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a_hash("a"), fnv1a_hash("a"));
        assert_ne!(fnv1a_hash("a"), fnv1a_hash("b"));
    }
}
