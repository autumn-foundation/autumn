//! The `Changeset` adapter of the search widgets. The widgets are in
//! autumn-ui.

use autumn_ui::widgets::{AutocompleteConfig, autocomplete_input_with_values};

/// Render an [`autocomplete_input`](autumn_ui::widgets::autocomplete_input) that is pre-filled from `changeset`.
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

#[cfg(test)]
mod tests {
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
