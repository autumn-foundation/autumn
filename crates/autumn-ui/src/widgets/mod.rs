//! Server-rendered widgets: display primitives, charts and data views.
//!
//! Each widget is a pure function that returns [`maud::Markup`]. Widgets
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
//! | `widgets-charts` | `sparkline`, `bar_chart`, `line_chart` |

#[cfg(feature = "widgets-charts")]
mod charts;
#[cfg(feature = "maud")]
mod data;

#[cfg(feature = "widgets-charts")]
pub use charts::*;
#[cfg(feature = "maud")]
pub use data::*;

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
