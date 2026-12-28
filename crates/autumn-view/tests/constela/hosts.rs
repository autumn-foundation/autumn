//! Host components: built-in layout, and the app's own names.

use std::cell::RefCell;

use autumn_view::constela::{ConfigError, HostError, Lowering, codes};
use autumn_view::{
    Action, Key, Space, Variant, View, card, empty, heading, item, list, muted, row, stack,
    text as view_text,
};
use serde_json::{Value, json};

use crate::support::{
    Act, allow, button, click, document, el, evaluate, lit, lowered, refused, text,
};

fn host(name: &str, props: Value, children: Vec<Value>) -> Value {
    let Value::Object(mut props) = props else {
        panic!("props must be an object")
    };
    props.insert("data-view".into(), json!(name));
    el("div", Value::Object(props), children)
}

fn key(text: &str) -> Key {
    Key::new(text).expect("key")
}

#[test]
fn builtin_hosts_lower_to_their_views() {
    assert_eq!(
        lowered(host(
            "stack",
            json!({ "data-view-gap": "lg" }),
            vec![text("a"), text("b")]
        )),
        stack(Space::Lg, [view_text("a"), view_text("b")])
    );
    assert_eq!(
        lowered(host("row", json!({}), vec![text("a")])),
        row(Space::Md, [view_text("a")])
    );
    assert_eq!(
        lowered(host(
            "card",
            json!({ "data-view-title": "Today" }),
            vec![text("body")]
        )),
        View::from(card().title("Today").child(view_text("body")))
    );
    assert_eq!(lowered(host("card", json!({}), vec![])), View::from(card()));
    assert_eq!(
        lowered(host(
            "list",
            json!({ "data-view-key": "tasks" }),
            vec![
                host("item", json!({ "data-view-key": "a" }), vec![text("A")]),
                text("\n"),
                host(
                    "item",
                    json!({ "data-view-key": "b" }),
                    vec![text("B"), text("b")]
                ),
            ]
        )),
        list(
            key("gen-tasks"),
            [
                item(key("a"), view_text("A")),
                item(key("b"), stack(Space::Md, [view_text("B"), view_text("b")])),
            ]
        )
    );
    assert_eq!(
        lowered(host(
            "empty",
            json!({ "data-view-title": "Nothing", "data-view-body": "Add one." }),
            vec![text(" ")]
        )),
        empty("Nothing", "Add one.")
    );
    refused(
        host("stack", json!({ "data-view-gap": "huge" }), vec![]),
        codes::HOST_PROP,
    );
    refused(
        host("empty", json!({ "data-view-title": "x" }), vec![]),
        codes::HOST_PROP,
    );
    refused(
        host(
            "empty",
            json!({ "data-view-title": "x", "data-view-body": "y" }),
            vec![text("z")],
        ),
        codes::HOST_PROP,
    );
    refused(
        host("item", json!({ "data-view-key": "a" }), vec![]),
        codes::HOST_PROP,
    );
}

#[test]
fn list_keys_carry_the_app_prefix() {
    let doc = document(host("list", json!({ "data-view-key": "tasks" }), vec![]));
    let actions = allow();
    let view = Lowering::new(&actions)
        .key_prefix("app")
        .expect("prefix")
        .lower(&evaluate(&doc))
        .expect("lowers");
    assert_eq!(view, list(key("app-tasks"), []));
    // The prefix is a key of at most 16 bytes.
    assert!(matches!(
        Lowering::new(&actions).key_prefix("App"),
        Err(ConfigError::BadPrefix(_))
    ));
    assert!(matches!(
        Lowering::new(&actions).key_prefix(&"a".repeat(17)),
        Err(ConfigError::BadPrefix(_))
    ));
    // A document key that is not a key, or too long once prefixed.
    refused(
        host("list", json!({ "data-view-key": "Tasks" }), vec![]),
        codes::KEY,
    );
    refused(
        host("list", json!({ "data-view-key": "a".repeat(61) }), vec![]),
        codes::KEY,
    );
    refused(host("list", json!({}), vec![]), codes::HOST_PROP);
}

#[test]
fn an_unknown_host_is_refused() {
    let (_, message) = refused(host("carousel", json!({}), vec![]), codes::HOST_UNKNOWN);
    assert!(
        message.contains(r#""carousel""#) && message.contains(r#""stack""#),
        "{message}"
    );
    let (_, message) = refused(host("region", json!({}), vec![]), codes::HOST_UNKNOWN);
    assert!(message.contains("reserved"), "{message}");
}

#[test]
fn a_registered_host_gets_lowered_children_and_its_allowlisted_action() {
    let doc = document(el(
        "aside",
        json!({
            "data-view": "badge",
            "data-view-tone": "warn",
            "onClick": click("toggle", Some(json!({ "id": lit(5) }))),
        }),
        vec![el("h2", json!({}), vec![text("Inside")])],
    ));
    let actions = allow();
    let seen = RefCell::new(None);
    let lowering = Lowering::new(&actions)
        .host("badge", |host| {
            *seen.borrow_mut() = Some((
                host.name().to_owned(),
                host.prop("tone").map(str::to_owned),
                host.prop("missing").map(str::to_owned),
                host.action("click").cloned(),
                host.action("focus").cloned(),
                host.children().to_vec(),
            ));
            Ok(stack(Space::Sm, host.into_children()))
        })
        .expect("host");
    let view = lowering.lower(&evaluate(&doc)).expect("lowers");
    assert_eq!(
        view,
        stack(Space::Sm, [heading(autumn_view::Level::H2, "Inside")])
    );
    let (name, tone, missing, click, focus, children) = seen.take().expect("called");
    assert_eq!(name, "badge");
    assert_eq!(tone.as_deref(), Some("warn"));
    assert_eq!(missing, None);
    assert_eq!(click, Some(Act::Toggle(5).to_ref()));
    assert_eq!(focus, None);
    assert_eq!(children.len(), 1);
}

#[test]
fn an_app_host_binding_goes_through_the_allowlist_too() {
    let doc = document(el(
        "div",
        json!({ "data-view": "badge", "onClick": click("remove", None) }),
        vec![],
    ));
    let actions = allow();
    let lowering = Lowering::new(&actions)
        .host("badge", |_| Ok(view_text("never")))
        .expect("host");
    assert_eq!(
        lowering.lower(&evaluate(&doc)).map_err(|e| e.code()),
        Err(codes::ACTION_NOT_ALLOWED)
    );
}

#[test]
fn a_host_closure_can_borrow_request_data() {
    let open = String::from("3 open");
    let doc = document(host("summary", json!({}), vec![]));
    let actions = allow();
    let lowering = Lowering::new(&actions)
        .host("summary", |_| Ok(muted(open.as_str())))
        .expect("host");
    assert_eq!(lowering.lower(&evaluate(&doc)), Ok(muted("3 open")));
}

#[test]
fn a_host_error_gets_the_node_path() {
    let doc = document(el(
        "div",
        json!({}),
        vec![text("x"), host("summary", json!({}), vec![])],
    ));
    let actions = allow();
    let lowering = Lowering::new(&actions)
        .host("summary", |_| Err(HostError::new("needs data-view-of")))
        .expect("host");
    let err = lowering.lower(&evaluate(&doc)).expect_err("refused");
    assert_eq!(err.code(), codes::HOST_FAILED);
    assert_eq!(err.diagnostics()[0].path, "ui.body[0].children[1]");
    assert!(err.diagnostics()[0].message.contains("needs data-view-of"));
}

#[test]
fn reserved_and_repeated_host_names_are_config_errors() {
    let actions = allow();
    for name in [
        "stack", "row", "card", "list", "item", "empty", "region", "footer",
    ] {
        assert_eq!(
            Lowering::new(&actions)
                .host(name, |_| Ok(view_text("x")))
                .map(|_| ()),
            Err(ConfigError::ReservedHost(name.into()))
        );
    }
    assert!(matches!(
        Lowering::new(&actions).host("Bad Name", |_| Ok(view_text("x"))),
        Err(ConfigError::BadHostName(_))
    ));
    let twice = Lowering::new(&actions)
        .host("a", |_| Ok(view_text("x")))
        .and_then(|l| l.host("a", |_| Ok(view_text("y"))));
    assert_eq!(
        twice.map(|_| ()),
        Err(ConfigError::DuplicateHost("a".into()))
    );
}

#[test]
fn a_list_child_that_is_not_an_item_is_refused() {
    for child in [
        el("li", json!({}), vec![text("x")]),
        text("loose text"),
        host("card", json!({}), vec![]),
    ] {
        refused(
            host("list", json!({ "data-view-key": "l" }), vec![child]),
            codes::HOST_PROP,
        );
    }
    // Items inside an island are still the list's items.
    let island = json!({
        "kind": "island", "id": "i",
        "content": host("item", json!({ "data-view-key": "a" }), vec![text("A")])
    });
    assert_eq!(
        lowered(host("list", json!({ "data-view-key": "l" }), vec![island])),
        list(key("gen-l"), [item(key("a"), view_text("A"))])
    );
}

#[test]
fn duplicate_item_keys_are_refused() {
    let (path, message) = refused(
        host(
            "list",
            json!({ "data-view-key": "l" }),
            vec![
                host("item", json!({ "data-view-key": "a" }), vec![text("1")]),
                host("item", json!({ "data-view-key": "a" }), vec![text("2")]),
            ],
        ),
        codes::KEY,
    );
    assert_eq!(path, "ui.body[0].children[1]");
    assert!(message.contains("already has an item"), "{message}");
    // Two lists with one key are caught by the tree check.
    refused(
        host(
            "stack",
            json!({}),
            vec![
                host("list", json!({ "data-view-key": "l" }), vec![]),
                host("list", json!({ "data-view-key": "l" }), vec![]),
            ],
        ),
        codes::INVALID,
    );
    refused(
        host(
            "list",
            json!({ "data-view-key": "l" }),
            vec![host("item", json!({ "data-view-key": "A" }), vec![])],
        ),
        codes::KEY,
    );
}

#[test]
fn a_binding_on_a_builtin_host_is_refused() {
    for name in ["stack", "row", "card"] {
        let view = el(
            "div",
            json!({ "data-view": name, "onClick": click("clear", None) }),
            vec![],
        );
        refused(view, codes::BINDING_UNLOWERED);
    }
}

#[test]
fn hosts_nest_and_buttons_inside_them_lower() {
    let view = lowered(host(
        "card",
        json!({ "data-view-title": "T" }),
        vec![host(
            "row",
            json!({ "data-view-gap": "sm" }),
            vec![button("Clear", "clear", None)],
        )],
    ));
    let View::Card { body, .. } = &view else {
        panic!("{view:?}")
    };
    let View::Row { children, gap } = &body[0] else {
        panic!("{view:?}")
    };
    assert_eq!(*gap, Space::Sm);
    assert!(matches!(&children[0], View::Button { action, .. } if *action == Act::Clear.to_ref()));
}

/// A page that offers `wipe` as a destructive clear with the app's label,
/// and `toggle` with no look of its own.
fn wipe_and_toggle() -> autumn_view::constela::Allowlist<Act> {
    use autumn_view::constela::{Allowlist, Offer};
    Allowlist::new()
        .offer(
            Offer::new("wipe", Act::CLEAR)
                .expect("offer")
                .variant(Variant::Destructive)
                .label("Delete every task"),
        )
        .and_then(|list| list.offer(Offer::new("toggle", Act::TOGGLE).expect("offer")))
        .expect("list")
}

/// A chip host bound to `action`, labelled by the document.
fn chip(action: &str, payload: Option<Value>) -> Value {
    el(
        "div",
        json!({
            "data-view": "action-chip",
            "data-view-label": "Refresh",
            "onClick": click(action, payload),
        }),
        vec![],
    )
}

#[test]
fn an_app_host_cannot_submit_an_offer_without_the_look_the_app_gave_it() {
    let actions = wipe_and_toggle();
    let lower = |submit: fn() -> autumn_view::Submit| {
        Lowering::new(&actions)
            .host("action-chip", move |host| {
                let action = host
                    .action("click")
                    .cloned()
                    .ok_or_else(|| HostError::new("bind a click"))?;
                let key = Key::new("wipe").map_err(|e| HostError::new(e.to_string()))?;
                Ok(autumn_view::form(key, action, submit()))
            })
            .expect("host")
            .lower(&evaluate(&document(chip("wipe", None))))
    };
    let err = lower(|| autumn_view::submit("Refresh")).expect_err("drawn without the look");
    assert_eq!(err.code(), codes::HOST_OFFER);
    lower(|| autumn_view::submit("Delete every task").variant(Variant::Destructive))
        .expect("drawn with the offer's look");
}

#[test]
fn an_app_host_cannot_draw_an_offer_without_the_look_the_app_gave_it() {
    let actions = wipe_and_toggle();
    // A host that draws the bound action with the document's label and the
    // default look.
    let careless = Lowering::new(&actions)
        .host("action-chip", |host| {
            let action = host
                .action("click")
                .cloned()
                .ok_or_else(|| HostError::new("bind a click"))?;
            Ok(autumn_view::button(host.prop("label").unwrap_or("Go"), action).into())
        })
        .expect("host");
    let err = careless
        .lower(&evaluate(&document(chip("wipe", None))))
        .expect_err("drawn without the offer's look");
    assert_eq!(err.code(), codes::HOST_OFFER);
    assert_eq!(err.diagnostics()[0].path, "ui.body[0]");
    let message = &err.diagnostics()[0].message;
    assert!(message.contains("Delete every task"), "{message}");

    // Drawn through the offer, it carries the app's look and label.
    let careful = Lowering::new(&actions)
        .host("action-chip", |host| {
            let offer = host
                .offer("click")
                .ok_or_else(|| HostError::new("bind a click"))?;
            assert_eq!(offer.action(), &Act::Clear.to_ref());
            assert_eq!(offer.variant(), Some(Variant::Destructive));
            assert_eq!(offer.label(), Some("Delete every task"));
            Ok(offer.button(host.prop("label").unwrap_or("Go")))
        })
        .expect("host");
    assert_eq!(
        careful.lower(&evaluate(&document(chip("wipe", None)))),
        Ok(View::Button {
            label: "Delete every task".into(),
            about: None,
            variant: Variant::Destructive,
            action: Act::Clear.to_ref(),
            disabled: false,
        })
    );
}

#[test]
fn an_offer_with_no_look_of_its_own_leaves_the_host_free() {
    let actions = wipe_and_toggle();
    let lowering = Lowering::new(&actions)
        .host("action-chip", |host| {
            let offer = host
                .offer("click")
                .ok_or_else(|| HostError::new("bind a click"))?;
            assert_eq!((offer.variant(), offer.label()), (None, None));
            let View::Button { label, action, .. } = offer.button("Toggle") else {
                return Err(HostError::new("not a button"));
            };
            assert_eq!(label, "Toggle");
            Ok(
                autumn_view::button(host.prop("label").unwrap_or("Go"), action)
                    .variant(Variant::Ghost)
                    .into(),
            )
        })
        .expect("host");
    assert_eq!(
        lowering.lower(&evaluate(&document(chip(
            "toggle",
            Some(json!({ "id": lit(4) }))
        )))),
        Ok(View::Button {
            label: "Refresh".into(),
            about: None,
            variant: Variant::Ghost,
            action: Act::Toggle(4).to_ref(),
            disabled: false,
        })
    );
}

#[test]
fn require_portable_refuses_raw_an_app_host_returns() {
    let actions = allow();
    let raw = || View::Raw {
        html: "<table></table>".into(),
    };
    let ui = evaluate(&document(host("legacy", json!({}), vec![])));
    let portable = Lowering::new(&actions)
        .host("legacy", move |_| {
            Ok(stack(Space::Md, [view_text("a"), raw()]))
        })
        .expect("host")
        .require_portable();
    assert_eq!(
        portable.lower(&ui).map_err(|e| e.code()),
        Err(codes::WEB_ONLY)
    );
    // Without the flag the app's own markup is the app's choice.
    let web = Lowering::new(&actions)
        .host("legacy", move |_| Ok(raw()))
        .expect("host");
    assert_eq!(web.lower(&ui), Ok(raw()));
}
