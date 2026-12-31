//! Required controls, text in a fixed-width font, links that look like
//! buttons, and the message an action leaves for the next screen.

use autumn_view::headless::Screen;
use autumn_view::html::{HtmlOptions, htmx_headers, outcome_fragments, render};
use autumn_view::wire::{Limits, decode_outcome, decode_view, encode};
use autumn_view::{
    ActionOutcome, ActionRef, Effect, Format, Key, MAX_AREA_LEN, Space, Variant, View, ViewError,
    choice, form, input, link, link_button, select, stack, submit,
};

fn k(text: &str) -> Key {
    Key::new(text).expect("key")
}

fn form_of(controls: impl IntoIterator<Item = View>) -> View {
    let action = ActionRef::new("post.save").expect("action");
    let controls = controls.into_iter().chain([submit("Save").into()]);
    form(k("post"), action, stack(Space::Md, controls))
}

fn html(view: &View) -> String {
    render(view, &HtmlOptions::default())
        .expect("renders")
        .into_string()
}

fn status() -> autumn_view::Select {
    let options = [choice("", "Select one"), choice("draft", "Draft")];
    select(k("status"), "Status", options)
}

fn post() -> View {
    form_of([
        input(k("note"), "Note").into(),
        input(k("title"), "Title").required(true).into(),
        status().required(true).into(),
    ])
}

/// The label of what stops a submit.
fn missing(view: &View) -> Option<&str> {
    view.missing()
        .and_then(View::control)
        .map(|(_, label)| label)
}

#[test]
fn a_form_names_its_first_required_control_with_nothing_in_it() {
    let mut view = post();
    assert_eq!(missing(&view), Some("Title"));
    assert!(view.fill(&k("post"), &k("title"), "Hello"));
    assert_eq!(missing(&view), Some("Status"));
    assert!(view.fill(&k("post"), &k("status"), "draft"));
    assert_eq!(missing(&view), None);
    // As in a browser, a space is text, and a line break in one line is not.
    assert!(view.fill(&k("post"), &k("title"), " "));
    assert_eq!(missing(&view), None);
    assert!(view.fill(&k("post"), &k("title"), "\r\n"));
    assert_eq!(missing(&view), Some("Title"));
    // Only a form is submitted.
    assert_eq!(missing(&stack(Space::Md, [post()])), None);
}

#[test]
fn only_a_first_empty_option_stands_for_no_choice() {
    let of = |options: [autumn_view::Choice; 2]| {
        form_of([select(k("s"), "S", options).value("").required(true).into()])
    };
    let none = || choice("", "None");
    assert_eq!(missing(&of([none(), choice("a", "A")])), Some("S"));
    assert_eq!(missing(&of([choice("a", "A"), none()])), None);
}

#[test]
fn a_screen_says_what_stops_a_submit() {
    let mut screen = Screen::new(post()).expect("valid");
    assert_eq!(screen.controls()[0].missing, Some("Title"));
    screen.fill("Title", "Hello");
    screen.choose("Status", "Draft");
    assert_eq!(screen.controls()[0].missing, None);
    assert_eq!(screen.click("Save").get("title"), Some("Hello"));
    let outline = screen.outline();
    assert!(
        outline.contains("input title \"Title\" (required)"),
        "{outline}"
    );
    assert!(
        outline.contains("select status \"Status\" (required)"),
        "{outline}"
    );
}

#[test]
#[should_panic(expected = "\"Title\" is required and empty")]
fn a_click_that_a_browser_stops_fails_the_test() {
    let _ = Screen::new(post()).expect("valid").click("Save");
}

#[test]
fn html_marks_a_required_control_and_lets_the_browser_check_it() {
    let page = html(&post());
    let marker = r#"<span class="autumn-field__required" aria-hidden="true">*</span>"#;
    assert_eq!(page.matches(marker).count(), 2, "{page}");
    assert_eq!(page.matches(r#" required aria-required="true""#).count(), 2);
    for needle in [
        r#"class="autumn-field__label">Note</label>"#,
        &format!(r#"class="autumn-field__label">Title{marker}</label>"#),
    ] {
        assert!(page.contains(needle), "missing {needle} in {page}");
    }
}

#[test]
fn code_is_an_area_in_a_fixed_width_font() {
    let code = |value: &str| -> View {
        form_of([input(k("json"), "JSON")
            .format(Format::Code)
            .value(value)
            .required(true)
            .into()])
    };
    let view = code("{\r\n}");
    let sent = view.submission().expect("a form").expect("encodes");
    assert_eq!(sent.get("json"), Some("{\n}"));
    assert_eq!(Format::Code.max_len(), MAX_AREA_LEN);
    assert_eq!(code(&"x".repeat(5000)).check(), Ok(()));
    let page = html(&view);
    let (_, area) = page.split_once("<textarea").expect("an area");
    let (tag, _) = area.split_once('>').expect("the tag ends");
    for needle in [
        "autumn-view-code",
        r#"spellcheck="false""#,
        r#" required aria-required="true""#,
    ] {
        assert!(tag.contains(needle), "missing {needle} in {tag}");
    }
    assert!(!html(&form_of([input(k("a"), "A").format(Format::Area).into()])).contains("-code"));
}

#[test]
fn a_link_can_look_like_a_button_and_stays_a_link() {
    let cancel = link_button("Cancel", "/members", Variant::Secondary);
    assert_eq!(
        html(&cancel),
        r#"<a href="/members" class="autumn-button autumn-button--secondary autumn-button--md">Cancel</a>"#
    );
    let screen = Screen::new(cancel.clone()).expect("valid");
    assert!(screen.controls().is_empty(), "it runs no action");
    assert!(
        screen
            .outline()
            .contains("link \"Cancel\" Secondary -> /members")
    );
    assert_eq!(
        link_button("Out", "https://evil.test/", Variant::Primary).check(),
        Err(ViewError::ExternalHref("https://evil.test/".into()))
    );
    let json = encode(&cancel).expect("encodes");
    assert_eq!(
        decode_view(&json, &Limits::default()).expect("decodes"),
        cancel
    );
}

#[test]
fn a_navigate_carries_a_message_for_the_next_screen() {
    let saved = ActionOutcome::new().effect(Effect::navigate_with("/members", "Saved."));
    assert_eq!(saved.check(), Ok(()));
    assert_eq!(saved.message(), Some("Saved."));
    assert_eq!(
        htmx_headers(&saved).expect("valid"),
        [("HX-Location", "/members".to_owned())]
    );
    assert_eq!(
        outcome_fragments(&saved, &HtmlOptions::default())
            .expect("renders")
            .into_string(),
        "",
        "the next page shows it"
    );
    let json = encode(&saved).expect("encodes");
    assert_eq!(
        decode_outcome(&json, &Limits::default()).expect("decodes"),
        saved
    );

    // Only the first effect counts, so a later one leaves no message.
    let second = ActionOutcome::new()
        .effect(Effect::navigate("/a"))
        .effect(Effect::navigate_with("/b", "Late"));
    assert_eq!(second.message(), None);
    let blank = ActionOutcome::new().effect(Effect::navigate_with("/a", " "));
    assert_eq!(blank.check(), Err(ViewError::BlankMessage));
}

#[test]
fn the_wire_leaves_out_what_a_node_does_not_use() {
    assert_eq!(
        encode(&link("All", "/all")).expect("encodes"),
        r#"{"kind":"link","label":"All","href":"/all"}"#
    );
    assert_eq!(
        encode(&Effect::navigate("/")).expect("encodes"),
        r#"{"kind":"navigate","path":"/"}"#
    );
    let json = encode(&post()).expect("encodes");
    assert_eq!(json.matches(r#""required":true"#).count(), 2, "{json}");
    assert!(!json.contains(r#""required":false"#), "{json}");
    assert_eq!(
        decode_view(&json, &Limits::default()).expect("decodes"),
        post()
    );
}
