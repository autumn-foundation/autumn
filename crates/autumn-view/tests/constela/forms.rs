//! Forms in a document: the `form` and `input` hosts, and the fields an offer
//! says a person types.

use autumn_view::constela::{Allowlist, ConfigError, Lowering, Offer, Refusal, check, codes};
use autumn_view::headless::Screen;
use autumn_view::{
    Action, ActionError, ActionRef, Key, Space, Variant, View, form, input, stack, submit,
};
use serde_json::{Value, json};

use crate::support::{click, document, document_with, el, evaluate, lit, text};

/// Add a note to a list. The decoder trims what a person types.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Note {
    Add { list: u32, title: String },
    Clear,
}

impl Action for Note {
    fn to_ref(&self) -> ActionRef {
        match self {
            Self::Add { list, title } => ActionRef::new("note.add")
                .and_then(|a| a.with("list", list.to_string()))
                .and_then(|a| a.with("title", title.as_str())),
            Self::Clear => ActionRef::new("note.clear"),
        }
        .expect("valid")
    }

    fn from_ref(action: &ActionRef) -> Result<Self, ActionError> {
        match action.name() {
            "note.add" => {
                let title: String = ActionError::parse_field(action, "title")?;
                Ok(Self::Add {
                    list: ActionError::parse_field(action, "list")?,
                    title: title.trim().to_owned(),
                })
            }
            "note.clear" => Ok(Self::Clear),
            _ => Err(ActionError::unknown(action)),
        }
    }
}

fn add_offer() -> Offer<Note> {
    Offer::new("add", "note.add")
        .and_then(|offer| offer.input("title", "Water the plants"))
        .expect("offer")
}

fn offers(add: Offer<Note>) -> Allowlist<Note> {
    Allowlist::new()
        .offer(add)
        .and_then(|list| list.offer(Offer::new("clear", "note.clear")?))
        .expect("offers")
}

fn on_submit(payload: &Value) -> Value {
    json!({ "event": "submit", "action": "add", "payload": payload })
}

fn list_1() -> Value {
    lit(json!({ "list": 1 }))
}

fn form_of(handler: &Value, children: Vec<Value>) -> Value {
    el(
        "form",
        json!({ "data-view": "form", "data-view-key": "new", "onSubmit": handler }),
        children,
    )
}

fn field(name: &str) -> Value {
    el(
        "input",
        json!({ "data-view": "input", "data-view-name": name, "data-view-label": "Title" }),
        vec![],
    )
}

fn send() -> Value {
    el("button", json!({ "type": "submit" }), vec![text("Add")])
}

fn lower_with(
    actions: &Allowlist<Note>,
    view: Value,
) -> Result<View, autumn_view::constela::LowerError> {
    Lowering::new(actions).lower(&evaluate(&document(view)))
}

fn refused(view: Value, code: &str) -> (String, String) {
    let err = lower_with(&offers(add_offer()), view).expect_err("refused");
    assert_eq!(err.code(), code, "{err}");
    let first = &err.diagnostics()[0];
    (first.path.clone(), first.message.clone())
}

fn key(text: &str) -> Key {
    Key::new(text).expect("key")
}

#[test]
fn a_form_lowers_and_sends_what_a_person_types() {
    let actions = offers(add_offer());
    let view = lower_with(
        &actions,
        form_of(&on_submit(&list_1()), vec![field("title"), send()]),
    )
    .expect("lowers");
    let fixed = ActionRef::new("note.add")
        .and_then(|a| a.with("list", "1"))
        .expect("valid");
    assert_eq!(
        view,
        form(
            key("gen-new"),
            fixed,
            stack(
                Space::Md,
                [input(key("title"), "Title").into(), submit("Add").into()]
            )
        )
    );
    let mut screen = Screen::new(view).expect("valid");
    screen.fill("Title", "Buy milk");
    assert_eq!(
        actions.decode(&screen.click("Add")),
        Ok(Note::Add {
            list: 1,
            title: "Buy milk".into()
        })
    );
}

#[test]
fn an_input_starts_with_its_value_and_shows_its_error() {
    let mut title = field("title");
    title["props"]["data-view-value"] = lit(" draft ");
    title["props"]["data-view-error"] = lit("Too short");
    let view = lower_with(
        &offers(add_offer()),
        form_of(&on_submit(&list_1()), vec![title.clone(), send()]),
    )
    .expect("lowers");
    let expected: View = input(key("title"), "Title")
        .value(" draft ")
        .error("Too short")
        .into();
    let mut found = false;
    view.walk(&mut |node| found |= *node == expected);
    assert!(found, "{view:?}");
    // No fault to show is no error.
    title["props"]["data-view-error"] = lit("");
    let view = lower_with(
        &offers(add_offer()),
        form_of(&on_submit(&list_1()), vec![title, send()]),
    )
    .expect("lowers");
    view.walk(&mut |node| assert!(!matches!(node, View::Input { error: Some(_), .. })));
}

#[test]
fn typed_text_need_not_be_canonical_but_the_rest_must() {
    let actions = offers(add_offer());
    let posted = |list: &str, title: &str| {
        ActionRef::new("note.add")
            .and_then(|a| a.with("list", list))
            .and_then(|a| a.with("title", title))
            .expect("valid")
    };
    // The decoder trims it. A person who types a space did nothing wrong.
    assert_eq!(
        actions.decode(&posted("1", " Buy milk ")),
        Ok(Note::Add {
            list: 1,
            title: "Buy milk".into()
        })
    );
    assert!(matches!(
        actions.decode(&posted("01", "x")),
        Err(Refusal::NotCanonical { .. })
    ));
    assert!(matches!(
        actions.decode(&posted("1", "x").with("extra", "1").expect("valid")),
        Err(Refusal::NotCanonical { .. })
    ));
}

#[test]
fn a_document_may_not_write_what_a_person_types() {
    let (path, message) = refused(
        form_of(
            &on_submit(&lit(json!({ "list": 1, "title": "spam" }))),
            vec![field("title"), send()],
        ),
        codes::PAYLOAD,
    );
    assert_eq!(path, "ui.body[0]");
    assert!(message.contains("title"), "{message}");
    // Nor on a button, which has no input to type it in.
    let button = el(
        "button",
        json!({ "onClick": click("add", Some(lit(json!({ "list": 1, "title": "spam" })))) }),
        vec![text("Add")],
    );
    refused(button.clone(), codes::BINDING_UNLOWERED);
    let actions = offers(add_offer());
    let found = check(&document(button), &Lowering::new(&actions)).expect_err("static too");
    assert_eq!(found.code(), codes::BINDING_UNLOWERED);
}

#[test]
fn a_form_has_exactly_the_inputs_its_offer_takes() {
    let (path, message) = refused(
        form_of(&on_submit(&list_1()), vec![send()]),
        codes::HOST_PROP,
    );
    assert_eq!(path, "ui.body[0]");
    assert!(message.contains("\"title\""), "{message}");
    let (path, message) = refused(
        form_of(
            &on_submit(&list_1()),
            vec![field("title"), field("list"), send()],
        ),
        codes::HOST_PROP,
    );
    assert_eq!(path, "ui.body[0].children[1]");
    assert!(message.contains("\"title\""), "{message}");
    // One field twice.
    refused(
        form_of(
            &on_submit(&list_1()),
            vec![field("title"), field("title"), send()],
        ),
        codes::INVALID,
    );
}

#[test]
fn a_fixed_field_is_still_decoded_by_the_app() {
    for payload in [
        json!({}),
        json!({ "list": "01" }),
        json!({ "list": 1, "x": 1 }),
    ] {
        refused(
            form_of(&on_submit(&lit(payload)), vec![field("title"), send()]),
            codes::ACTION_DECODE,
        );
    }
}

#[test]
fn form_parts_out_of_place_are_refused() {
    refused(field("title"), codes::HOST_PROP);
    refused(send(), codes::WEB_ONLY);
    let inner = form_of(&on_submit(&list_1()), vec![field("title"), send()]);
    let (path, _) = refused(
        form_of(&on_submit(&list_1()), vec![inner, send()]),
        codes::HOST_PROP,
    );
    assert_eq!(path, "ui.body[0].children[0]");
    // No submit button, no binding, the wrong event, a target of its own.
    refused(
        form_of(&on_submit(&list_1()), vec![field("title")]),
        codes::HOST_PROP,
    );
    refused(
        el(
            "form",
            json!({ "data-view": "form", "data-view-key": "new" }),
            vec![],
        ),
        codes::HOST_PROP,
    );
    let mut clicked = on_submit(&list_1());
    clicked["event"] = json!("click");
    refused(
        form_of(&clicked, vec![field("title"), send()]),
        codes::BINDING_UNLOWERED,
    );
    let mut target = form_of(&on_submit(&list_1()), vec![field("title"), send()]);
    target["props"]["action"] = lit("/elsewhere");
    refused(target.clone(), codes::FORM_SUBMIT);

    let actions = offers(add_offer());
    let lowering = Lowering::new(&actions);
    let code = |view| {
        check(&document(view), &lowering)
            .err()
            .map(|err| err.code())
    };
    assert_eq!(code(target), Some(codes::FORM_SUBMIT));
    assert_eq!(
        code(form_of(&clicked, vec![])),
        Some(codes::BINDING_UNLOWERED)
    );
    assert_eq!(
        code(form_of(&on_submit(&list_1()), vec![field("title"), send()])),
        None
    );
}

#[test]
fn the_offer_fixes_the_look_and_text_of_the_submit_button() {
    let actions = offers(
        add_offer()
            .variant(Variant::Destructive)
            .label("Add for everyone"),
    );
    let view = lower_with(
        &actions,
        form_of(&on_submit(&list_1()), vec![field("title"), send()]),
    )
    .expect("lowers");
    let expected: View = submit("Add for everyone")
        .variant(Variant::Destructive)
        .into();
    let mut found = false;
    view.walk(&mut |node| found |= *node == expected);
    assert!(found, "{view:?}");
    let mut loud = send();
    loud["props"]["data-view-variant"] = lit("destructive");
    refused(
        form_of(&on_submit(&list_1()), vec![field("title"), loud]),
        codes::HOST_PROP,
    );
}

#[test]
fn a_button_in_a_form_keeps_its_own_action() {
    let clear = el(
        "button",
        json!({ "onClick": click("clear", None), "disabled": true }),
        vec![text("Clear")],
    );
    let mut send = send();
    send["props"]["disabled"] = lit(true);
    let view = lower_with(
        &offers(add_offer()),
        form_of(&on_submit(&list_1()), vec![field("title"), send, clear]),
    )
    .expect("lowers");
    let mut disabled = 0;
    view.walk(&mut |node| {
        disabled += usize::from(matches!(
            node,
            View::Button { disabled: true, .. } | View::Submit { disabled: true, .. }
        ));
    });
    assert_eq!(disabled, 2);
}

#[test]
fn the_inputs_of_an_offer_are_checked_at_startup() {
    let offer = || Offer::<Note>::new("add", "note.add").expect("offer");
    assert!(matches!(
        offer().input("Bad Name", "x"),
        Err(ConfigError::BadInput(_))
    ));
    assert!(matches!(
        offer().input("title", "x".repeat(autumn_view::action::MAX_VALUE_LEN + 1)),
        Err(ConfigError::BadInput(_))
    ));
    assert_eq!(
        offer()
            .input("title", "x")
            .and_then(|o| o.input("title", "y"))
            .map(|_| ()),
        Err(ConfigError::DuplicateInput("title".into()))
    );
}

#[test]
fn an_app_host_may_not_take_an_offer_with_inputs() {
    let view = el(
        "div",
        json!({ "data-view": "mine", "onClick": click("add", Some(list_1())) }),
        vec![],
    );
    let doc = document_with(view, json!({}), &[]).expect("valid");
    let actions = offers(add_offer());
    let err = Lowering::new(&actions)
        .host("mine", |_| Ok(autumn_view::text("x")))
        .expect("host")
        .lower(&evaluate(&doc))
        .expect_err("refused");
    assert_eq!(err.code(), codes::BINDING_UNLOWERED);
}

/// Two texts, each trimmed by the decoder.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Pair {
    a: String,
    b: String,
}

impl Action for Pair {
    fn to_ref(&self) -> ActionRef {
        ActionRef::new("pair.set")
            .and_then(|action| action.with("a", self.a.as_str()))
            .and_then(|action| action.with("b", self.b.as_str()))
            .expect("valid")
    }

    fn from_ref(action: &ActionRef) -> Result<Self, ActionError> {
        let trimmed = |name| {
            ActionError::parse_field::<String>(action, name).map(|text| text.trim().to_owned())
        };
        Ok(Self {
            a: trimmed("a")?,
            b: trimmed("b")?,
        })
    }
}

#[test]
fn one_offer_must_allow_every_typed_field_of_a_posted_action() {
    let offer = |name: &str, typed: &str| {
        Offer::<Pair>::new(name, "pair.set").and_then(|offer| offer.input(typed, "x"))
    };
    let actions = Allowlist::new()
        .offer(offer("setA", "a").expect("offer"))
        .and_then(|list| list.offer(offer("setB", "b")?))
        .expect("offers");
    let posted = |a: &str, b: &str| {
        ActionRef::new("pair.set")
            .and_then(|action| action.with("a", a))
            .and_then(|action| action.with("b", b))
            .expect("valid")
    };
    for (a, b) in [("x", "y"), (" x ", "y"), ("x", " y ")] {
        assert!(actions.decode(&posted(a, b)).is_ok(), "{a:?} {b:?}");
    }
    // Each offer fixes the other field, so no page carries this.
    assert!(matches!(
        actions.decode(&posted(" x ", " y ")),
        Err(Refusal::NotCanonical { .. })
    ));
}

#[test]
fn a_submit_an_app_host_draws_keeps_the_look_and_text_of_the_offer() {
    let actions = offers(
        add_offer()
            .variant(Variant::Destructive)
            .label("Add for everyone"),
    );
    let view = form_of(
        &on_submit(&list_1()),
        vec![
            field("title"),
            el("div", json!({ "data-view": "mine" }), vec![]),
        ],
    );
    let lower = |drawn: View| {
        Lowering::new(&actions)
            .host("mine", move |_| Ok(drawn.clone()))
            .expect("host")
            .lower(&evaluate(&document(view.clone())))
    };
    let kept = submit("Add for everyone").variant(Variant::Destructive);
    lower(kept.into()).expect("lowers");
    for drawn in [
        submit("Add for everyone"),
        submit("Add").variant(Variant::Destructive),
    ] {
        let err = lower(drawn.into()).expect_err("refused");
        assert_eq!(err.code(), codes::HOST_OFFER, "{err}");
        assert_eq!(err.diagnostics()[0].path, "ui.body[0]");
    }
}
