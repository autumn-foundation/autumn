use super::changeset::Changeset;
#[cfg(feature = "maud")]
use super::custom_controls::{FieldContext, FieldRenderer, custom_input_with, widget_element};
#[cfg(feature = "maud")]
use super::field_options::FieldOptions;
#[cfg(feature = "maud")]
use super::form_for::form_for;
use super::form_for::{FieldControl, FormField, FormModel};
#[cfg(feature = "maud")]
use super::text_inputs::text_input_with;

use super::*;

/// A one-element control, as a date picker would write it.
struct DateLike;

impl FieldRenderer for DateLike {
    fn name(&self) -> &'static str {
        "datelike"
    }

    fn render(&self, field: &FieldContext<'_>) -> maud::Markup {
        field.control(
            "input",
            &[("type", "text"), ("class", "autumn-datelike-input")],
            maud::html! {},
        )
    }
}

/// A renderer that tries to set owned and unsafe attributes.
struct Hostile;

impl FieldRenderer for Hostile {
    fn name(&self) -> &'static str {
        "hostile"
    }

    fn render(&self, field: &FieldContext<'_>) -> maud::Markup {
        field.control(
            "div",
            &[
                ("id", "evil"),
                ("name", "evil"),
                ("required", ""),
                ("aria-invalid", "false"),
                ("aria-describedby", "evil"),
                ("onclick", "alert(1)"),
                ("ONCLICK", "alert(1)"),
                ("hx-on:click", "alert(1)"),
                ("hx-on--click", "alert(1)"),
                ("data-hx-on:click", "alert(1)"),
                ("role", "first"),
                ("style", "color:red"),
                ("bad name", "x"),
                ("x\"y", "x"),
                ("role", "listbox"),
                ("aria-haspopup", "listbox"),
                ("data-autumn-roving", ""),
                ("value", "<b>\"quoted\"</b>"),
            ],
            maud::html! { span { "body" } },
        )
    }
}

/// A radio group: the wrapper must be a fieldset.
struct Radios;

impl FieldRenderer for Radios {
    fn name(&self) -> &'static str {
        "radios"
    }

    fn grouped(&self) -> bool {
        true
    }

    fn render(&self, field: &FieldContext<'_>) -> maud::Markup {
        maud::html! {
            @for choice in ["a", "b"] {
                label {
                    @let checked: &[(&str, &str)] = if field.value() == Some(choice) {
                        &[("checked", "")]
                    } else {
                        &[]
                    };
                    @let attrs: Vec<(&str, &str)> = [("type", "radio"), ("value", choice)]
                        .into_iter()
                        .chain(checked.iter().copied())
                        .collect();
                    (field.group_item("input", choice, &attrs, maud::html! {}))
                    (choice)
                }
            }
        }
    }
}

/// A file-like control.
struct Upload;

impl FieldRenderer for Upload {
    fn name(&self) -> &'static str {
        "upload"
    }

    fn multipart(&self) -> bool {
        true
    }

    fn render(&self, field: &FieldContext<'_>) -> maud::Markup {
        field.control("input", &[("type", "file")], maud::html! {})
    }
}

#[derive(Serialize)]
struct Task {
    due: String,
    title: String,
}

impl FormModel for Task {
    fn form_fields() -> Vec<FormField> {
        vec![
            FormField::new("title", "Title", FieldControl::Text, false),
            FormField::new("due", "Due", FieldControl::Text, true),
        ]
    }
}

fn task() -> Task {
    Task {
        due: "2026-10-29".into(),
        title: "Ship".into(),
    }
}

fn invalid_task() -> Changeset<Task> {
    let mut changeset = Changeset::new(task());
    changeset.add_error("due", "is in the past");
    changeset
}

#[test]
fn custom_input_writes_wrapper_label_hint_and_errors() {
    let html = custom_input_with(
        &invalid_task(),
        "due",
        "Due",
        &DateLike,
        &FieldOptions::new().hint("Pick a day."),
    )
    .into_string();
    assert!(
        html.starts_with(r#"<div id="due-field" class="autumn-field">"#),
        "{html}"
    );
    assert!(
        html.contains(r#"<label id="due-label" for="due" class="autumn-field__label">Due</label>"#),
        "{html}"
    );
    assert!(
        html.contains(r#"<p id="due-hint" class="autumn-field__hint">Pick a day.</p>"#),
        "{html}"
    );
    assert!(
            html.contains(
                r#"<input type="text" id="due" name="due" value="2026-10-29" class="autumn-field__input autumn-field__input--invalid autumn-datelike-input" aria-invalid="true" aria-describedby="due-hint due-error">"#
            ),
            "{html}"
        );
    assert!(
            html.contains(r#"<div id="due-error" role="alert" class="autumn-field__errors"><p class="autumn-field__error">is in the past</p></div>"#),
            "{html}"
        );
    assert!(html.ends_with("</div>"), "{html}");
}

#[test]
fn custom_input_renders_the_passthrough_on_the_control() {
    let html = custom_input_with(
        &Changeset::new(task()),
        "due",
        "Due",
        &DateLike,
        &FieldOptions::new()
            .required()
            .placeholder("YYYY-MM-DD")
            .autocomplete("off")
            .disabled()
            .data("test-id", "due")
            .hx("get", "/check"),
    )
    .into_string();
    for want in [
        r#" required aria-required="true""#,
        r#" placeholder="YYYY-MM-DD""#,
        r#" autocomplete="off""#,
        " disabled",
        r#" data-test-id="due""#,
        r#" hx-get="/check""#,
        r#"aria-invalid="false""#,
        r#"<span class="autumn-field__required" aria-hidden="true">*</span>"#,
    ] {
        assert!(html.contains(want), "missing `{want}`: {html}");
    }
}

#[test]
fn control_drops_owned_and_unsafe_attributes() {
    let html = custom_input_with(
        &invalid_task(),
        "due",
        "Due",
        &Hostile,
        &FieldOptions::new(),
    )
    .into_string();
    for banned in [
        "evil",
        "onclick",
        "ONCLICK",
        "alert(1)",
        "hx-on",
        r#"role="listbox""#,
        "style=",
        "bad name",
        "x\"y",
        r#"aria-invalid="false""#,
    ] {
        assert!(!html.contains(banned), "`{banned}` leaked: {html}");
    }
    assert!(!html.contains(" required"), "required leaked: {html}");
    assert!(!html.contains(" name="), "a div has no name: {html}");
    for kept in [
        r#"<div id="due" value="&lt;b&gt;&quot;quoted&quot;&lt;/b&gt;" class="autumn-field__input autumn-field__input--invalid" aria-invalid="true" aria-describedby="due-error" aria-labelledby="due-label" role="first""#,
        r#" aria-haspopup="listbox""#,
        r#" data-autumn-roving="""#,
        r#" value="&lt;b&gt;&quot;quoted&quot;&lt;/b&gt;""#,
        r#"aria-describedby="due-error""#,
        "><span>body</span></div>",
    ] {
        assert!(html.contains(kept), "missing `{kept}`: {html}");
    }
}

#[test]
#[should_panic(expected = "tag")]
fn control_panics_on_a_bad_tag() {
    struct BadTag;
    impl FieldRenderer for BadTag {
        fn name(&self) -> &'static str {
            "bad"
        }
        fn render(&self, field: &FieldContext<'_>) -> maud::Markup {
            field.control("div onclick=x", &[], maud::html! {})
        }
    }
    let _ = custom_input_with(
        &Changeset::new(task()),
        "due",
        "Due",
        &BadTag,
        &FieldOptions::new(),
    );
}

#[test]
fn group_item_does_not_mark_a_checkbox_required() {
    // `required` on a checkbox means "check this box". A group of
    // boxes shows the marker only, as `checkbox_group` does.
    struct Boxes;

    impl FieldRenderer for Boxes {
        fn name(&self) -> &'static str {
            "boxes"
        }

        fn grouped(&self) -> bool {
            true
        }

        fn render(&self, field: &FieldContext<'_>) -> maud::Markup {
            maud::html! {
                (field.group_item("input", "a", &[("type", "checkbox"), ("value", "a")], maud::html! {}))
                (field.group_item("input", "b", &[("type", "CheckBox"), ("value", "b")], maud::html! {}))
                (field.group_item("input", "c", &[("type", "radio"), ("value", "c")], maud::html! {}))
            }
        }
    }

    let changeset = Changeset::new(Task {
        due: String::new(),
        title: String::new(),
    });
    let html = custom_input_with(
        &changeset,
        "due",
        "Due",
        &Boxes,
        &FieldOptions::new().required(),
    )
    .into_string();
    assert!(
        html.contains(r#"<input type="checkbox" id="due-a" name="due" value="a">"#),
        "{html}"
    );
    assert!(
        html.contains(r#"<input type="CheckBox" id="due-b" name="due" value="b">"#),
        "{html}"
    );
    assert!(
        html.contains(r#"<input type="radio" id="due-c" name="due" required value="c">"#),
        "{html}"
    );
    assert!(
        html.contains("autumn-field__required"),
        "the legend keeps the marker: {html}"
    );
}

#[test]
fn grouped_control_uses_fieldset_and_legend() {
    let mut changeset = Changeset::new(Task {
        due: "b".into(),
        title: String::new(),
    });
    changeset.add_error("due", "pick one");
    let html = custom_input_with(
        &changeset,
        "due",
        "Due",
        &Radios,
        &FieldOptions::new().hint("One only.").required(),
    )
    .into_string();
    assert!(
            html.starts_with(
                r#"<fieldset id="due-field" class="autumn-field autumn-field--group" aria-invalid="true" aria-describedby="due-hint due-error"><legend class="autumn-field__label">Due<span class="autumn-field__required" aria-hidden="true">*</span></legend>"#
            ),
            "{html}"
        );
    assert!(!html.contains("<label id="), "{html}");
    assert!(
            html.contains(
                r#"<input type="radio" id="due-b" name="due" required aria-invalid="true" value="b" checked="">"#
            ),
            "{html}"
        );
    assert!(
        html.contains(
            r#"<input type="radio" id="due-a" name="due" required aria-invalid="true" value="a">"#
        ),
        "{html}"
    );
    assert!(html.ends_with("</div></fieldset>"), "{html}");
}

#[test]
fn form_for_renders_a_custom_override_with_model_required() {
    let changeset = Changeset::new(task());
    let html = form_for(&changeset, "/tasks", "post")
        .override_field("due", FieldControl::custom(DateLike))
        .render()
        .into_string();
    assert!(
            html.contains(
                r#"<input type="text" id="due" name="due" value="2026-10-29" required aria-required="true" class="autumn-field__input autumn-datelike-input""#
            ),
            "{html}"
        );
    assert!(!html.contains("multipart"), "{html}");
}

#[test]
fn form_for_is_multipart_for_a_multipart_custom_control() {
    let changeset = Changeset::new(task());
    let html = form_for(&changeset, "/tasks", "post")
        .override_field("due", FieldControl::custom(Upload))
        .render()
        .into_string();
    assert!(html.contains(r#"enctype="multipart/form-data""#), "{html}");
}

#[test]
fn form_for_prefills_a_custom_control_through_a_serde_rename() {
    #[derive(Serialize)]
    struct Renamed {
        #[serde(rename = "dueOn")]
        due: String,
    }
    impl FormModel for Renamed {
        fn form_fields() -> Vec<FormField> {
            vec![
                FormField::new("due", "Due", FieldControl::custom(DateLike), false)
                    .with_value_name("dueOn"),
            ]
        }
    }
    let changeset = Changeset::new(Renamed {
        due: "2026-11-01".into(),
    });
    let html = form_for(&changeset, "/t", "post").render().into_string();
    assert!(html.contains(r#"name="due" value="2026-11-01""#), "{html}");
}

#[test]
fn custom_control_equality_is_by_shared_renderer() {
    let a = FieldControl::custom(DateLike);
    assert_eq!(a, a.clone());
    assert_ne!(a, FieldControl::custom(DateLike));
    assert_ne!(a, FieldControl::Text);
    assert_eq!(format!("{a:?}"), r#"Custom(CustomControl("datelike"))"#);
}

#[test]
fn field_context_reports_ids_and_state() {
    let changeset = invalid_task();
    let options = FieldOptions::new().hint("h").required();
    let value = changeset.field_value("due");
    let context = FieldContext {
        field: "due",
        label: "Due",
        value: value.as_deref(),
        values: &[],
        errors: changeset.errors_for("due"),
        options: &options,
        grouped: false,
    };
    assert_eq!(context.id(), "due");
    assert_eq!(context.name(), "due");
    assert_eq!(context.label(), "Due");
    assert_eq!(context.value(), Some("2026-10-29"));
    assert!(context.is_invalid());
    assert!(context.is_required());
    assert_eq!(context.errors(), ["is in the past"]);
    assert_eq!(
        context.described_by().as_deref(),
        Some("due-hint due-error")
    );
    assert!(context.options().is_required());
}

/// A control that must not echo a value: the browser does not fill it.
struct Secret;

impl FieldRenderer for Secret {
    fn name(&self) -> &'static str {
        "secret"
    }

    fn render(&self, field: &FieldContext<'_>) -> maud::Markup {
        maud::html! {
            (field.control("input", &[("type", "PASSWORD")], maud::html! {}))
            (field.control("button", &[("aria-label", "Show")], maud::html! { "Show" }))
        }
    }
}

#[test]
fn control_does_not_prefill_a_password_and_gives_a_button_a_type() {
    let html = custom_input_with(&invalid_task(), "due", "Due", &Secret, &FieldOptions::new())
        .into_string();
    assert!(!html.contains("2026-10-29"), "password echoed: {html}");
    assert!(
        html.contains(r#"<button type="button" id="due" name="due""#),
        "{html}"
    );
    assert!(!html.contains("aria-labelledby"), "{html}");
}

/// Sets attributes that the options also set, two times.
struct Duplicates;

impl FieldRenderer for Duplicates {
    fn name(&self) -> &'static str {
        "duplicates"
    }

    fn render(&self, field: &FieldContext<'_>) -> maud::Markup {
        field.control(
            "div",
            &[
                ("role", "listbox"),
                ("data-x", "renderer"),
                ("data-x", "second"),
                ("placeholder", "renderer"),
            ],
            maud::html! {},
        )
    }
}

#[test]
fn control_writes_each_name_once_and_aria_required_with_a_role() {
    let html = custom_input_with(
        &Changeset::new(task()),
        "due",
        "Due",
        &Duplicates,
        &FieldOptions::new()
            .required()
            .placeholder("app")
            .data("x", "app"),
    )
    .into_string();
    assert_eq!(html.matches("data-x=").count(), 1, "{html}");
    assert_eq!(html.matches("placeholder=").count(), 1, "{html}");
    assert!(html.contains(r#"data-x="app""#), "{html}");
    assert!(html.contains(r#"placeholder="app""#), "{html}");
    assert!(html.contains(r#" aria-required="true""#), "{html}");
    assert!(!html.contains(" required "), "{html}");
}

#[test]
fn described_by_is_escaped_once() {
    #[derive(Serialize)]
    struct Odd {
        #[serde(rename = "a&b")]
        value: String,
    }
    let mut changeset = Changeset::new(Odd {
        value: String::new(),
    });
    changeset.add_error("a&b", "bad");
    let html =
        custom_input_with(&changeset, "a&b", "A", &DateLike, &FieldOptions::new()).into_string();
    assert!(
        html.contains(r#"aria-describedby="a&amp;b-error""#),
        "{html}"
    );
    assert!(html.contains(r#"<div id="a&amp;b-error""#), "{html}");
}

#[test]
fn field_context_exposes_all_values_of_a_repeated_field() {
    struct Tags;
    impl FieldRenderer for Tags {
        fn name(&self) -> &'static str {
            "tags"
        }
        fn render(&self, field: &FieldContext<'_>) -> maud::Markup {
            maud::html! { span { (field.values().join(",")) } }
        }
    }
    #[derive(Serialize)]
    struct Post {
        tags: Vec<String>,
    }
    let changeset = Changeset::new(Post {
        tags: vec!["rust".into(), "web".into()],
    });
    let html =
        custom_input_with(&changeset, "tags", "Tags", &Tags, &FieldOptions::new()).into_string();
    assert!(html.contains("<span>rust,web</span>"), "{html}");
}

#[test]
fn widget_element_writes_attrs_then_the_passthrough() {
    let html = widget_element(
        "div",
        &[
            ("class", "autumn-x-bar"),
            ("role", "toolbar"),
            ("data-x", "widget"),
            ("onclick", "alert(1)"),
            ("hx-on:click", "alert(1)"),
            ("style", "color:red"),
        ],
        &FieldOptions::new()
            .data("x", "app")
            .data("y", "app")
            .hx("get", "/y"),
        maud::html! { "body" },
    )
    .into_string();
    assert_eq!(
        html,
        r#"<div class="autumn-x-bar" role="toolbar" data-x="widget" data-y="app" hx-get="/y">body</div>"#
    );
}

#[test]
fn code_loading_tags_are_refused() {
    for tag in ["script", "style", "iframe", "object", "base"] {
        let result = std::panic::catch_unwind(|| {
            widget_element(tag, &[], &FieldOptions::new(), maud::html! {})
        });
        assert!(result.is_err(), "`{tag}` must be refused");
    }
}

/// The app passthrough works as on a core helper: the app owns its CSP
/// and may allow `hx-on:*`. Only the attributes of the widget pack are
/// filtered, because the widget contract promises CSP-safe pack markup.
#[test]
fn app_passthrough_matches_core_helpers_and_pack_attrs_are_filtered() {
    let options = FieldOptions::new().hx("on:click", "app()").hx("get", "/ok");
    let core = text_input_with(&Changeset::new(task()), "due", "Due", &options).into_string();
    let control =
        custom_input_with(&Changeset::new(task()), "due", "Due", &DateLike, &options).into_string();
    let element = widget_element(
        "div",
        &[("hx-on:click", "pack()"), ("onclick", "pack()")],
        &options,
        maud::html! {},
    )
    .into_string();
    for html in [&core, &control, &element] {
        assert!(html.contains(r#"hx-on:click="app()""#), "{html}");
        assert!(html.contains(r#"hx-get="/ok""#), "{html}");
        assert!(!html.contains("pack()"), "pack handler leaked: {html}");
    }
}

#[test]
fn field_options_getters_report_the_state() {
    let options = FieldOptions::new()
        .hint("h")
        .required()
        .disabled()
        .readonly();
    assert!(options.is_required() && options.is_disabled() && options.is_readonly());
    assert_eq!(options.hint_text(), Some("h"));
    assert_eq!(FieldOptions::new().hint_text(), None);
}
