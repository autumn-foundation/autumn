//! The controls of a form: text formats, selects and checkboxes, in the core,
//! in HTML, on the wire and on a headless screen.

use autumn_view::action::{MAX_VALUE_LEN, MAX_VALUES_LEN};
use autumn_view::headless::Screen;
use autumn_view::html::{HtmlOptions, render};
use autumn_view::wire::{Limits, decode_action, decode_view, encode};
use autumn_view::{
    ActionOutcome, ActionRef, Effect, Format, Key, MAX_AREA_LEN, Space, View, ViewError, checkbox,
    choice, details, form, input, region, select, stack, submit,
};

fn k(text: &str) -> Key {
    Key::new(text).expect("key")
}

fn save() -> ActionRef {
    ActionRef::new("post.save").expect("action")
}

fn form_of(controls: impl IntoIterator<Item = View>) -> View {
    let controls = controls.into_iter().chain([submit("Save").into()]);
    form(k("post"), save(), stack(Space::Md, controls))
}

fn status(value: &str) -> View {
    let options = [
        choice("", "Select one"),
        choice("draft", "Draft"),
        choice("live", "Live <now>"),
    ];
    select(k("status"), "Status", options).value(value).into()
}

/// One of each control.
fn post() -> View {
    form_of([
        input(k("title"), "Title").value("Hello").into(),
        input(k("body"), "Body")
            .format(Format::Area)
            .value("\none\r\ntwo\rthree")
            .into(),
        input(k("secret"), "Secret")
            .format(Format::Password)
            .value("hunter2")
            .hint("Leave blank to keep it")
            .into(),
        input(k("views"), "Views")
            .format(Format::Integer)
            .value("3")
            .into(),
        input(k("score"), "Score").format(Format::Decimal).into(),
        input(k("day"), "Day")
            .format(Format::Date)
            .value("2026-12-30")
            .into(),
        input(k("at"), "At").format(Format::DateTime).into(),
        status("draft"),
        checkbox(k("pinned"), "Pinned", true),
        checkbox(k("hidden"), "Hidden", false),
    ])
}

fn html(view: &View) -> String {
    render(view, &HtmlOptions::default())
        .expect("renders")
        .into_string()
}

#[test]
fn a_submission_holds_what_each_control_sends() {
    let action = post().submission().expect("a form").expect("encodes");
    let sent: Vec<(&str, &str)> = action
        .fields()
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    assert_eq!(
        sent,
        [
            ("title", "Hello"),
            ("body", "\none\ntwo\nthree"),
            ("secret", ""),
            ("views", "3"),
            ("score", ""),
            ("day", "2026-12-30"),
            ("at", ""),
            ("status", "draft"),
            ("pinned", "true"),
        ]
    );
    assert!(action.checked("pinned"));
    assert!(!action.checked("hidden"));
}

#[test]
fn a_user_sets_each_kind_of_control() {
    let mut screen = Screen::new(post()).expect("valid");
    screen.fill("Body", &"x".repeat(MAX_AREA_LEN));
    screen.fill("Secret", "s3cret");
    screen.choose("Status", "Live <now>");
    screen.check("Pinned", false);
    screen.check("Hidden", true);
    let action = screen.click("Save");
    assert_eq!(action.get("body").map(str::len), Some(MAX_AREA_LEN));
    assert_eq!(action.get("secret"), Some("s3cret"));
    assert_eq!(action.get("status"), Some("live"));
    assert_eq!(action.get("pinned"), None);
    assert!(action.checked("hidden"));
}

#[test]
fn a_control_takes_only_what_it_can_send() {
    let mut view = post();
    assert!(!view.fill(&k("post"), &k("status"), "gone"));
    assert!(!view.fill(&k("post"), &k("pinned"), "yes"));
    assert!(!view.fill(&k("post"), &k("nothing"), "x"));
    // What a control refuses leaves it as it was.
    assert_eq!(view, post());
    assert!(view.fill(&k("post"), &k("status"), "live"));
    let action = view.submission().expect("a form").expect("encodes");
    assert_eq!(action.get("status"), Some("live"));
}

#[test]
#[should_panic(expected = "needs one option")]
fn a_select_has_no_option_it_does_not_list() {
    Screen::new(post())
        .expect("valid")
        .choose("Status", "Archived");
}

#[test]
#[should_panic(expected = "no input labelled")]
fn typing_into_a_select_fails_the_test() {
    Screen::new(post()).expect("valid").fill("Status", "draft");
}

#[test]
fn a_screen_reads_the_chosen_option_and_never_a_password() {
    let mut screen = Screen::new(post()).expect("valid");
    screen.fill("Secret", "s3cret");
    for text in [
        "Status",
        "Draft",
        "Pinned",
        "Leave blank to keep it",
        "Hello",
    ] {
        screen.assert_visible(text);
    }
    screen.assert_absent("s3cret");
    screen.assert_absent("Live");
    let outline = screen.outline();
    assert!(!outline.contains("s3cret"), "{outline}");
    for line in [
        "input Password secret \"Secret\" = (hidden)",
        "select status \"Status\" = \"draft\" of 3 options",
        "checkbox pinned \"Pinned\" [x]",
        "checkbox hidden \"Hidden\" [ ]",
    ] {
        assert!(outline.contains(line), "{line} in {outline}");
    }
}

#[test]
fn a_form_whose_fields_may_not_fit_is_refused() {
    let area = |name: &str| input(k(name), name).format(Format::Area).into();
    let line = |i: usize| input(k(&format!("l{i}")), "Line").into();
    let names = ["a", "b", "c", "d", "e"];
    // Five areas and four lines fill the action.
    let full = |lines: usize| form_of(names.map(area).into_iter().chain((0..lines).map(line)));
    assert_eq!(full(4).check(), Ok(()));
    assert_eq!(full(5).check(), Err(ViewError::FormTooLong(k("post"))));
    // So a form that passes always sends, however full it is.
    let mut view = full(4);
    for name in names {
        assert!(view.fill(&k("post"), &k(name), &"漢".repeat(MAX_AREA_LEN)));
    }
    for i in 0..4 {
        let text = "漢".repeat(autumn_view::MAX_INPUT_LEN);
        assert!(view.fill(&k("post"), &k(&format!("l{i}")), &text));
    }
    let action = view.submission().expect("a form").expect("encodes");
    let sent: usize = action.fields().iter().map(|(_, value)| value.len()).sum();
    assert!(sent <= MAX_VALUES_LEN);
    let json = encode(&action).expect("encodes");
    assert_eq!(
        decode_action(&json, &Limits::action()).expect("fits"),
        action
    );
}

#[test]
fn check_refuses_a_control_no_renderer_can_draw() {
    let one = |view: View| form_of([view]).check();
    let bad = |options: &[(&str, &str)], value: &str| {
        let options = options.iter().map(|(value, label)| choice(*value, *label));
        one(select(k("s"), "S", options).value(value).into())
    };
    let options = Err(ViewError::BadOptions(k("s")));
    assert_eq!(bad(&[], ""), options);
    assert_eq!(bad(&[("a", "A")], "b"), options);
    assert_eq!(bad(&[("a", "A"), ("a", "B")], "a"), options);
    assert_eq!(bad(&[("a", " ")], "a"), Err(ViewError::Unlabelled));
    let long = "x".repeat(MAX_VALUE_LEN + 1);
    assert_eq!(
        bad(&[(long.as_str(), "A")], &long),
        Err(ViewError::InputTooLong(k("s")))
    );
    assert_eq!(
        one(checkbox(k("c"), " ", false)),
        Err(ViewError::Unlabelled)
    );
    let line = input(k("i"), "I").value("x".repeat(5000));
    assert_eq!(
        one(line.clone().into()),
        Err(ViewError::InputTooLong(k("i")))
    );
    assert_eq!(one(line.format(Format::Area).into()), Ok(()));
    assert_eq!(
        one(input(k("i"), "I").hint(" ").into()),
        Err(ViewError::BlankError(k("i")))
    );
    let no_error = select(k("s"), "S", [choice("a", "A")]).error("");
    assert_eq!(one(no_error.into()), Err(ViewError::BlankError(k("s"))));
    // Out of a form, in details, and one name twice.
    for view in [status(""), checkbox(k("c"), "C", true)] {
        assert!(matches!(view.check(), Err(ViewError::OutsideForm(_))));
        assert!(matches!(
            one(details(k("d"), "More", view.clone())),
            Err(ViewError::InputInDetails(_))
        ));
        assert!(matches!(
            form_of([view.clone(), view]).check(),
            Err(ViewError::DuplicateInput { .. })
        ));
    }
}

#[test]
fn html_gives_each_format_its_control() {
    let page = html(&post());
    for needle in [
        r#"<input type="text" id="view-input-post_title" name="f.title" value="Hello" maxlength="1365""#,
        r#"<textarea id="view-input-post_body" name="f.body" rows="5" maxlength="16384""#,
        r#"<input type="number" id="view-input-post_views" name="f.views" value="3" step="1""#,
        r#"<input type="number" id="view-input-post_score" name="f.score" value="" step="any""#,
        r#"<input type="date" id="view-input-post_day" name="f.day" value="2026-12-30""#,
        r#"<input type="datetime-local" id="view-input-post_at" name="f.at" value="""#,
        r#"<option value="draft" selected>Draft</option><option value="live">Live &lt;now&gt;</option>"#,
        r#"<input type="checkbox" id="view-input-post_pinned" name="f.pinned" value="true" class="autumn-field__input" checked>"#,
        r#"<input type="checkbox" id="view-input-post_hidden" name="f.hidden" value="true" class="autumn-field__input">"#,
        r#"<label for="view-input-post_status""#,
        r#"<p id="view-input-post_secret_hint" class="autumn-field__hint">Leave blank to keep it</p>"#,
        r#"aria-describedby="view-input-post_secret_hint""#,
    ] {
        assert!(page.contains(needle), "missing {needle} in {page}");
    }
}

#[test]
fn a_text_area_keeps_a_line_break_it_starts_with() {
    // The parser drops one line break after the tag.
    let page = html(&post());
    let (_, after) = page.split_once("<textarea").expect("an area");
    let (_, body) = after.split_once('>').expect("the tag ends");
    assert!(body.starts_with("\n\none"), "{body:?}");
}

#[test]
fn a_password_never_reaches_the_page_or_the_wire() {
    assert!(!html(&post()).contains("hunter2"));
    assert!(!encode(&post()).expect("encodes").contains("hunter2"));
    // Nor when a tree holds one that did not come from the builder.
    let raw = View::Input {
        name: k("secret"),
        label: "Secret".into(),
        format: Format::Password,
        value: "hunter2".into(),
        hint: None,
        required: false,
        error: None,
    };
    let json = encode(&form_of([raw.clone()])).expect("encodes");
    assert!(!json.contains("hunter2"), "{json}");
    let page = html(&form_of([raw]));
    assert!(!page.contains("hunter2"), "{page}");
    assert!(page.contains(r#"autocomplete="new-password""#), "{page}");
}

#[test]
fn an_error_and_a_hint_both_describe_the_input() {
    let page = html(&form_of([
        input(k("a"), "A").hint("Help").error("Bad").into(),
        select(k("s"), "S", [choice("", "None")])
            .error("Pick one")
            .into(),
    ]));
    assert!(
        page.contains(r#"aria-describedby="view-input-post_a_error view-input-post_a_hint""#),
        "{page}"
    );
    assert!(
        page.contains(r#"aria-invalid="true" aria-describedby="view-input-post_s_error""#),
        "{page}"
    );
}

#[test]
fn the_wire_keeps_each_control_and_leaves_a_plain_input_as_it_was() {
    let json = encode(&post()).expect("encodes");
    assert_eq!(
        decode_view(&json, &Limits::default()).expect("decodes"),
        post()
    );
    let plain = encode(&View::from(input(k("a"), "A"))).expect("encodes");
    assert_eq!(
        plain,
        r#"{"kind":"input","name":"a","label":"A","value":"","error":null}"#
    );
}

#[test]
fn a_focus_can_go_to_any_control() {
    let mut page = region(k("r"), post());
    for name in ["status", "pinned", "body"] {
        let outcome = ActionOutcome::new()
            .replace(k("r"), post())
            .effect(Effect::Focus {
                form: k("post"),
                input: k(name),
            });
        assert_eq!(outcome.check(), Ok(()), "{name}");
        assert!(outcome.apply_to(&mut page).is_empty());
        let swapped = autumn_view::html::outcome_fragments(&outcome, &HtmlOptions::default())
            .expect("renders")
            .into_string();
        let (before, _) = swapped.split_once(" autofocus").expect("one focus");
        assert!(
            before
                .rsplit('<')
                .next()
                .is_some_and(|tag| tag.contains(name)),
            "{name}: {before}"
        );
    }
}
