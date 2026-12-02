//! Server-rendered widget helpers: display primitives and interactive search.
//!
//! All widgets return [`maud::Markup`] and are composable — pass the output of
//! one as the body of another. Every widget is CSP-safe (no inline JS) and
//! HTML-escapes caller-supplied text via Maud.
//!
//! # Features
//!
//! The core widgets (layout, navigation, feedback, data display) need the
//! `maud` feature. Four families have their own feature (issue #3408). Each
//! one is on by default and turns on `maud`.
//!
//! | Feature | Widgets |
//! |---------|---------|
//! | `widgets-search` | `active_search`, `autocomplete_input` (single or tags mode) |
//! | `widgets-social` | `reaction_controls`, `comment_thread`, `infinite_feed` |
//! | `widgets-workflow` | `transition_controls`, `bulk_actions_form` |
//! | `widgets-charts` | `sparkline`, `bar_chart`, `line_chart` |
//!
//! With `default-features = false`, name each family the app uses. A family
//! also controls its CSS in `autumn-widgets.css` and its script in
//! `autumn-widgets.js`.
//!
//! # Display widgets
//!
//! | Widget | Use |
//! |--------|-----|
//! | `card` | Titled content panel with optional header action and footer |
//! | `stat_card` | Metric tile: label / value / optional link |
//! | `property_list` | `<dl>` of label/value rows for a record detail view |
//! | `data_table` | Column-driven, sortable `<table>` |
//! | `breadcrumb` | Accessible `<nav>` breadcrumb trail |
//! | `hero` | Landing-page banner: headline, optional subtitle, and CTAs |
//! | `nav_link` | Navigation anchor, auto-marked active + `aria-current` |
//! | `nav_bar` | Top-bar/sidebar `<nav>` landmark: brand, links, dropdowns, responsive toggle |
//! | `tabs` | No-JS `tablist`/`tab`/`tabpanel` switcher with `:target` deep-linking |
//! | `accordion` / `collapsible` | No-JS `<details>` disclosure. `accordion` is exclusive or multi-open |
//! | `infinite_feed` | htmx infinite-scroll / "Load more" feed from a `CursorPage` |
//! | `reaction_controls` | No-JS vote/like toggle buttons + live aggregate for `#[votable]` |
//! | `comment_thread` | No-JS/htmx nested comment list with an inline reply form per node, for `#[commentable]` |
//! | `locale_switcher` | Path-preserving language switcher for locale-prefixed routing (issue #1251) |
//! | `theme_toggle` | No-JS System / Light / Dark switch that stores the `autumn.theme` cookie (issue #3396) |
//! | `button` / `button_group` | Button with a variant, a size, an icon and a loading state. A `role="group"` of buttons (issue #3406) |
//! | `separator` / `kbd` / `kbd_combo` | `<hr>` or a vertical `role="separator"`. Keyboard keys (issue #3406) |
//! | `avatar_group` | Avatars that overlap, with a `+N` item (issue #3406) |
//! | `progress` / `meter` | Native `<progress>` and `<meter>`, with a name and an optional visible label (issue #3406) |
//!
//! # Feedback widgets
//!
//! | Widget | Use |
//! |--------|-----|
//! | `toast` / `toast_with` / `toast_region` | htmx action feedback, appended out-of-band. Pauses on hover or focus. Has a close button |
//! | `tooltip` / `tooltip_with` | Text that shows on hover and focus, linked by `aria-describedby` (issue #3404) |
//! | `spinner` / `skeleton` | A `role="status"` spinner and a placeholder shape. Each can be an htmx `hx-indicator` (issue #3406) |
//! | `empty_state` | Title, text and action for a list with no data (issue #3406) |
//!
//! # Interactive / search widgets
//!
//! | Situation | Use |
//! |-----------|-----|
//! | Keyword search over a rendered list | `active_search` / `active_search_input` |
//! | Select a single related record and store its ID | `autocomplete_input` |
//! | Select many values or tags, as removable chips (issue #3410) | `autocomplete_input` with `.multiple()` |
//! | Pre-fill either mode from a `Changeset` | `autocomplete_input_for` |
//! | Plain `GET` form is sufficient | `axum::extract::Query` |
//! | You need unusual htmx wiring | Hand-write `hx-*` attributes |
//!
//! # Bulk actions
//!
//! | Widget | Use |
//! |--------|-----|
//! | `bulk_select_checkbox` | One row's `name="ids"` select checkbox (issue #1312) |
//! | `bulk_actions_toolbar` | `role="group"` submit button applying the selection |
//! | `bulk_actions_form` | `POST` form wrapping a list + toolbar, with the CSRF field |
//!
//! # Modals & confirmation
//!
//! | Situation | Use |
//! |-----------|-----|
//! | Custom dialog content | `modal` |
//! | Panel from an edge (filters, menus, details) | `drawer` |
//! | Confirm a destructive action (delete, etc.) without `window.confirm()` | `confirm_action` |
//!
//! # Integration with the repository full-text search feature
//!
//! The widgets wire up the client side; your handler owns the Diesel query.
//! If your repository has `#[repository(..., searchable)]`, the generated
//! `repo.search(q)` method works directly with these widgets:
//!
//! ```rust,ignore
//! use autumn_web::prelude::*;
//! use autumn_web::widgets::{ActiveSearchConfig, active_search};
//! use serde::Deserialize;
//!
//! #[derive(Deserialize)]
//! struct SearchQuery { q: String }
//!
//! #[get("/posts")]
//! async fn index() -> Markup {
//!     let config = ActiveSearchConfig::new("/posts/search", "#post-results");
//!     html! {
//!         (active_search("post-search", "Search posts", &config))
//!     }
//! }
//!
//! #[get("/posts/search")]
//! async fn search(
//!     Query(params): Query<SearchQuery>,
//!     repo: PgPostRepository,
//! ) -> AutumnResult<Markup> {
//!     if params.q.trim().is_empty() {
//!         return Ok(active_search_empty_state("Enter a search term"));
//!     }
//!     let results = repo.search(&params.q).await?;
//!     Ok(html! {
//!         @if results.is_empty() {
//!             (active_search_empty_state("No results found"))
//!         } @else {
//!             @for post in &results { li { (post.title) } }
//!         }
//!     })
//! }
//! ```
//!
//! # No-JavaScript fallback
//!
//! `active_search` and `autocomplete_input` include a `<noscript>` block
//! with a plain HTML form or select that works without JavaScript. Your handler
//! already returns an HTML fragment — the only addition for a full no-JS page
//! is wrapping the response in your layout template.

// The core modules compile with `maud`. `nav` also holds `localized_path`,
// which needs no `maud`. Each opt-in family has its own feature.
mod nav;
#[cfg(feature = "widgets-search")]
mod search;
#[cfg(feature = "widgets-social")]
mod social;
#[cfg(feature = "widgets-workflow")]
mod workflow;

// The layout, feedback, chart and data widgets, `SortDir`, and the shared
// helpers are in autumn-ui, so a UI crate renders the same markup.
#[cfg(feature = "maud")]
use autumn_ui::widgets::support::merge_class;
#[cfg(feature = "widgets-search")]
use autumn_ui::widgets::support::selector_to_id;
pub use autumn_ui::widgets::*;
pub use nav::*;
#[cfg(feature = "widgets-search")]
pub use search::*;
#[cfg(feature = "widgets-social")]
pub use social::*;

#[cfg(feature = "widgets-workflow")]
pub use workflow::*;

/// Render an [`AlertVariant::Error`] alert that lists every field error in
/// a [`Changeset`](crate::form::Changeset), or `None` when the changeset is
/// valid.
///
/// This calls [`autumn_ui::widgets::error_summary`] with the changeset's
/// errors. See there for the markup, the field links and the focus rule.
///
/// # Example
///
/// ```rust
/// use std::collections::HashMap;
/// use autumn_web::form::Changeset;
/// use autumn_web::widgets::error_summary;
///
/// let valid = Changeset::new(());
/// assert!(error_summary(&valid).is_none());
///
/// let mut errs = HashMap::new();
/// errs.insert("email".to_string(), vec!["is invalid".to_string()]);
/// errs.insert("name".to_string(), vec!["must be <set>".to_string()]);
/// let invalid = Changeset::from_errors((), errs);
/// let out = error_summary(&invalid).unwrap().into_string();
/// assert!(out.contains(r#"class="autumn-alert autumn-alert--error""#));
/// assert!(out.contains(r##"<a href="#email">is invalid</a>"##));
/// assert!(out.contains("must be &lt;set&gt;")); // caller text escaped
/// assert!(out.contains(r#"tabindex="-1""#));
/// assert!(out.contains(" autofocus"));
/// ```
#[cfg(feature = "maud")]
#[must_use]
pub fn error_summary<T>(changeset: &crate::form::Changeset<T>) -> Option<maud::Markup> {
    if changeset.is_valid() {
        return None;
    }
    autumn_ui::widgets::error_summary(
        changeset
            .all_errors()
            .iter()
            .map(|(field, messages)| (field.as_str(), messages.as_slice())),
    )
}

/// `url` with its comment-page cursor set to `after`.
///
/// The function removes each `after` pair that `url` has, then adds
/// `after={after}` when `after` is `Some`. A `#fragment` stays at the end.
/// Thus a host page can pass its current address as `return_to`.
#[cfg(feature = "widgets-social")]
pub(crate) fn with_page_cursor(url: &str, after: Option<i64>) -> String {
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

// Property tests for widgets that live in autumn-ui, which has no
// dev-dependencies.
#[cfg(all(test, feature = "maud"))]
mod proptests {
    use super::{MeterConfig, meter_with, progress};

    proptest::proptest! {
        /// A progress value is always in `0..=max`, and `max` is above 0.
        #[test]
        fn progress_value_is_always_in_range(
            value in proptest::option::of(proptest::num::f64::ANY),
            max in proptest::num::f64::ANY,
        ) {
            let html = progress("P", value, max).into_string();
            let attr = |name: &str| -> Option<f64> {
                let key = format!(r#" {name}=""#);
                let at = html.find(&key)? + key.len();
                html[at..at + html[at..].find('"')?].parse().ok()
            };
            let max = attr("max").expect("max");
            proptest::prop_assert!(max.is_finite() && max > 0.0);
            if let Some(v) = attr("value") {
                proptest::prop_assert!((0.0..=max).contains(&v), "{} not in 0..={}", v, max);
            }
        }

        /// A meter value and its thresholds are always in `min..=max`.
        #[test]
        fn meter_values_are_always_in_range(
            value in proptest::num::f64::ANY,
            a in proptest::num::f64::ANY,
            b in proptest::num::f64::ANY,
            low in proptest::num::f64::ANY,
        ) {
            let html = meter_with("M", value, a..=b, &MeterConfig::new().low(low)).into_string();
            let attr = |name: &str| -> Option<f64> {
                let key = format!(r#" {name}=""#);
                let at = html.find(&key)? + key.len();
                html[at..at + html[at..].find('"')?].parse().ok()
            };
            let (min, max) = (attr("min").expect("min"), attr("max").expect("max"));
            proptest::prop_assert!(min.is_finite() && max.is_finite() && min <= max);
            let v = attr("value").expect("value");
            proptest::prop_assert!((min..=max).contains(&v));
            if let Some(l) = attr("low") {
                proptest::prop_assert!((min..=max).contains(&l));
            }
        }
    }
}
