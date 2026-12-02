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

// The social widgets read autumn-web models, so they stay here.
#[cfg(feature = "widgets-social")]
mod social;

// Every other widget, `SortDir`, and the shared helpers are in autumn-ui,
// so a UI crate renders the same markup.
pub use autumn_ui::widgets::*;
#[cfg(feature = "widgets-social")]
pub use social::*;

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

/// Render an [`autocomplete_input`] that is pre-filled from `changeset`.
///
/// The field is [`AutocompleteConfig::value_name`]. The changeset is the
/// source of the values. Thus a user who removes every chip gets no chips
/// after a 422.
///
/// - In multiple mode, each
///   [`Changeset::field_values`](crate::form::Changeset::field_values)
///   entry is a chip.
/// - In single mode,
///   [`Changeset::field_value`](crate::form::Changeset::field_value) fills
///   the hidden input. The visible input shows its label.
///
/// The field errors show below the input. This calls
/// [`autocomplete_input_with_values`]; see there for the labels.
///
/// # Example
///
/// ```rust,ignore
/// use autumn_web::widgets::{AutocompleteConfig, autocomplete_input_for};
///
/// // `PostForm { #[serde(default)] tags: Vec<String>, .. }`
/// let config = AutocompleteConfig::new("/tags/autocomplete", "tags")
///     .multiple()
///     .free_text();
/// html! { (autocomplete_input_for(&changeset, "tags", "Tags", &config)) }
/// ```
#[cfg(feature = "widgets-search")]
#[must_use]
pub fn autocomplete_input_for<T: serde::Serialize>(
    changeset: &crate::form::Changeset<T>,
    id: &str,
    label: &str,
    config: &AutocompleteConfig<'_>,
) -> maud::Markup {
    let field = config.value_name();
    let values: Vec<String> = if config.is_multiple() {
        changeset.field_values(field)
    } else {
        changeset.field_value(field).into_iter().collect()
    };
    let values: Vec<&str> = values.iter().map(String::as_str).collect();
    autocomplete_input_with_values(id, label, config, &values, changeset.errors_for(field))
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

// The `Changeset` adapter of the search widgets.
#[cfg(all(test, feature = "widgets-search"))]
mod autocomplete_input_for_tests {
    use super::{AutocompleteConfig, autocomplete_input_for};

    /// The markup of the first element that has `marker`, up to its `>`.
    fn tag_with<'h>(html: &'h str, marker: &str) -> &'h str {
        let at = html
            .find(marker)
            .unwrap_or_else(|| panic!("no {marker}: {html}"));
        let start = html[..=at].rfind('<').expect("tag start");
        let end = at + html[at..].find('>').expect("tag end");
        &html[start..=end]
    }

    /// The `<li>` chips of the chip list. The `<template>` is not a chip.
    fn chips(html: &str) -> Vec<&str> {
        let list = html
            .split("data-ac-chips")
            .nth(1)
            .and_then(|rest| rest.split("</ul>").next())
            .expect("chip list");
        list.split("<li").skip(1).collect()
    }

    // ── autocomplete_input_for (#3410) ─────────────────────────────────

    #[derive(serde::Serialize)]
    struct Post {
        tags: Vec<String>,
        tag_ids: Vec<i64>,
        category_id: Option<i64>,
    }

    fn post() -> crate::form::Changeset<Post> {
        crate::form::Changeset::new(Post {
            tags: vec!["rust".to_owned(), "new-tag".to_owned()],
            tag_ids: vec![13, 42],
            category_id: Some(7),
        })
    }

    #[test]
    fn input_for_prefills_chips_from_a_sequence_field() {
        let config = AutocompleteConfig::new("/ac", "tags").multiple();
        let html = autocomplete_input_for(&post(), "x", "Tags", &config).into_string();
        let chips = chips(&html);
        assert_eq!(chips.len(), 2, "{html}");
        // No fallback label: the value is the label (tags mode).
        assert!(chips[0].contains(">rust<"), "{}", chips[0]);
        assert!(chips[0].contains(r#"value="rust""#), "{}", chips[0]);
        assert!(chips[1].contains(">new-tag<"), "{}", chips[1]);
    }

    #[test]
    fn input_for_finds_chip_labels_in_the_fallback_options() {
        let opts: &[(&str, &str)] = &[("42", "rust"), ("13", "axum")];
        let config = AutocompleteConfig::new("/ac", "tag_ids")
            .multiple()
            .fallback_options(opts);
        let html = autocomplete_input_for(&post(), "x", "Tags", &config).into_string();
        let chips = chips(&html);
        assert_eq!(chips.len(), 2, "{html}");
        assert!(chips[0].contains(">axum<"), "{}", chips[0]);
        assert!(chips[0].contains(r#"value="13""#), "{}", chips[0]);
        assert!(chips[1].contains(">rust<"), "{}", chips[1]);
        assert!(html.contains(r#"value="42" selected"#), "{html}");
    }

    #[test]
    fn input_for_finds_chip_labels_in_the_selected_pairs() {
        let config = AutocompleteConfig::new("/ac", "tag_ids")
            .multiple()
            .selected(&[("42", "rust")]);
        let html = autocomplete_input_for(&post(), "x", "Tags", &config).into_string();
        let chips = chips(&html);
        // The changeset is the source of truth: 13 and 42, not only 42.
        assert_eq!(chips.len(), 2, "{html}");
        assert!(chips[0].contains(">13<"), "{}", chips[0]);
        assert!(chips[1].contains(">rust<"), "{}", chips[1]);
    }

    #[test]
    fn input_for_an_empty_vec_ignores_the_selected_pairs() {
        // The user removed every chip, then the form came back with a 422.
        // The old chips must not come back.
        let empty = crate::form::Changeset::new(Post {
            tags: Vec::new(),
            tag_ids: Vec::new(),
            category_id: None,
        });
        let config = AutocompleteConfig::new("/ac", "tags")
            .multiple()
            .selected(&[("rust", "rust")]);
        let html = autocomplete_input_for(&empty, "x", "Tags", &config).into_string();
        assert!(chips(&html).is_empty(), "{html}");
    }

    #[test]
    fn input_for_shows_the_field_errors() {
        let mut errors = std::collections::HashMap::new();
        errors.insert("tags".to_owned(), vec!["Add a tag.".to_owned()]);
        let changeset = crate::form::Changeset::from_errors(
            Post {
                tags: Vec::new(),
                tag_ids: Vec::new(),
                category_id: None,
            },
            errors,
        );
        let config = AutocompleteConfig::new("/ac", "tags").multiple();
        let html = autocomplete_input_for(&changeset, "x", "Tags", &config).into_string();
        let input = tag_with(&html, r#"id="x-query""#);
        assert!(input.contains(r#"aria-invalid="true""#), "{input}");
        assert!(input.contains(r#"aria-describedby="x-error""#), "{input}");
        let alert = tag_with(&html, r#"id="x-error""#);
        assert!(alert.contains(r#"role="alert""#), "{alert}");
        assert!(
            html.contains(r#"<p class="autumn-field__error">Add a tag.</p>"#),
            "{html}"
        );
    }

    #[test]
    fn input_for_a_valid_field_has_no_error_markup() {
        let config = AutocompleteConfig::new("/ac", "tags").multiple();
        let html = autocomplete_input_for(&post(), "x", "Tags", &config).into_string();
        assert!(!html.contains("aria-invalid"), "{html}");
        assert!(!html.contains("x-error"), "{html}");
    }

    #[test]
    fn input_for_single_mode_with_no_value_is_blank() {
        let config = AutocompleteConfig::new("/ac", "missing").initial_value("old");
        let html = autocomplete_input_for(&post(), "x", "Category", &config).into_string();
        let hidden = tag_with(&html, r#"type="hidden" id="x-value""#);
        assert!(hidden.contains(r#"value="""#), "{hidden}");
    }

    #[test]
    fn input_for_an_empty_field_renders_no_chips() {
        let config = AutocompleteConfig::new("/ac", "missing").multiple();
        let html = autocomplete_input_for(&post(), "x", "Tags", &config).into_string();
        assert!(chips(&html).is_empty(), "{html}");
    }

    #[test]
    fn input_for_single_mode_prefills_the_value_and_its_label() {
        let opts: &[(&str, &str)] = &[("7", "News"), ("8", "Blog")];
        let config = AutocompleteConfig::new("/ac", "category_id").fallback_options(opts);
        let html = autocomplete_input_for(&post(), "x", "Category", &config).into_string();
        let hidden = tag_with(&html, r#"type="hidden" id="x-value""#);
        assert!(hidden.contains(r#"value="7""#), "{hidden}");
        let query = tag_with(&html, r#"id="x-query""#);
        assert!(query.contains(r#"value="News""#), "{query}");
        assert!(html.contains(r#"value="7" selected"#), "{html}");
    }
}
