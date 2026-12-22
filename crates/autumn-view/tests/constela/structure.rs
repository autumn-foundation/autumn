//! The lowering table: which elements become which views.

use autumn_view::constela::{Lowering, MAX_VIEW_DEPTH, MAX_VIEW_NODES, codes};
use autumn_view::{Level, Space, Tone, View, heading, link, muted, stack, text as view_text};
use serde_json::{Value, json};

use crate::support::{allow, button, el, evaluate, lit, lowered, refused, text};

const fn is_raw(view: &View) -> bool {
    matches!(view, View::Raw { .. })
}

#[test]
fn blank_text_between_blocks_is_dropped() {
    let view = lowered(el(
        "div",
        json!({}),
        vec![
            text("\n  "),
            el("h2", json!({}), vec![text("Title")]),
            text("\u{200B}"),
            text("Body"),
        ],
    ));
    assert_eq!(
        view,
        stack(Space::Md, [heading(Level::H2, "Title"), view_text("Body")])
    );
}

#[test]
fn h1_to_h3_lower_and_h4_stays_raw() {
    for (tag, level) in [("h1", Level::H1), ("h2", Level::H2), ("h3", Level::H3)] {
        assert_eq!(
            lowered(el(tag, json!({ "class": "big" }), vec![text("Hi")])),
            heading(level, "Hi")
        );
    }
    let h4 = lowered(el("h4", json!({}), vec![text("Hi")]));
    assert_eq!(
        h4,
        View::Raw {
            html: "<h4>Hi</h4>".into()
        }
    );
}

#[test]
fn a_text_only_paragraph_lowers_with_its_tone() {
    assert_eq!(
        lowered(el("p", json!({}), vec![text("a"), text("b")])),
        view_text("ab")
    );
    assert_eq!(
        lowered(el(
            "p",
            json!({ "data-view-tone": "muted" }),
            vec![text("done")]
        )),
        muted("done")
    );
    refused(
        el("p", json!({ "data-view-tone": "loud" }), vec![text("x")]),
        codes::HOST_PROP,
    );
    // A paragraph with an element inside keeps its meaning only as HTML.
    let mixed = lowered(el(
        "p",
        json!({}),
        vec![text("a "), el("em", json!({}), vec![text("b")])],
    ));
    assert_eq!(
        mixed,
        View::Raw {
            html: "<p>a <em>b</em></p>".into()
        }
    );
}

#[test]
fn a_local_link_is_a_link_and_an_external_one_is_raw() {
    assert_eq!(
        lowered(el(
            "a",
            json!({ "href": "/tasks?x=1" }),
            vec![text("Tasks")]
        )),
        link("Tasks", "/tasks?x=1")
    );
    for props in [
        json!({ "href": "https://example.com/" }),
        json!({ "href": "//example.com/" }),
        json!({ "href": "/tasks", "target": "_blank" }),
        json!({ "href": "/tasks", "title": "t" }),
    ] {
        let view = lowered(el("a", props.clone(), vec![text("Out")]));
        assert!(is_raw(&view), "{props}: {view:?}");
    }
}

#[test]
fn a_plain_div_is_transparent_and_keeps_its_buttons_lowerable() {
    let one = lowered(el("div", json!({ "class": "x" }), vec![text("only")]));
    assert_eq!(one, view_text("only"));
    let many = lowered(el(
        "div",
        json!({}),
        vec![
            el("div", json!({}), vec![button("Clear", "clear", None)]),
            text("after"),
        ],
    ));
    let View::Stack { children, .. } = &many else {
        panic!("{many:?}")
    };
    assert!(matches!(children[0], View::Button { .. }), "{many:?}");
    // An empty plain div leaves nothing.
    assert_eq!(
        lowered(el(
            "div",
            json!({}),
            vec![el("div", json!({}), vec![]), text("x")]
        )),
        view_text("x")
    );
}

#[test]
fn islands_are_transparent() {
    let island = json!({
        "kind": "island", "id": "counter", "strategy": "visible",
        "content": el("h1", json!({}), vec![text("Inside")])
    });
    let view = lowered(el("div", json!({}), vec![island, text("after")]));
    assert_eq!(
        view,
        stack(
            Space::Md,
            [heading(Level::H1, "Inside"), view_text("after")]
        )
    );
}

#[test]
fn several_body_nodes_lower_to_a_stack() {
    // An `each` at the root yields several body nodes.
    let doc = crate::support::document_with(
        json!({
            "kind": "each", "items": { "expr": "state", "name": "xs" }, "as": "x",
            "body": el("h3", json!({}), vec![json!({ "kind": "text", "value": { "expr": "var", "name": "x" } })])
        }),
        json!({ "xs": { "type": "list", "initial": ["a", "b"] } }),
        &[],
    )
    .expect("valid");
    let actions = allow();
    let view = Lowering::new(&actions)
        .lower(&evaluate(&doc))
        .expect("lowers");
    assert_eq!(
        view,
        stack(
            Space::Md,
            [heading(Level::H3, "a"), heading(Level::H3, "b")]
        )
    );
    let none = crate::support::document_with(
        json!({ "kind": "if", "condition": lit(false), "then": text("x") }),
        json!({}),
        &[],
    )
    .expect("valid");
    assert_eq!(
        Lowering::new(&actions)
            .lower(&evaluate(&none))
            .expect("lowers"),
        stack(Space::Md, [])
    );
}

#[test]
fn portals_are_refused() {
    let (path, _) = refused(
        el(
            "div",
            json!({}),
            vec![json!({ "kind": "portal", "target": "body", "children": [text("x")] })],
        ),
        codes::PORTAL,
    );
    assert_eq!(path, "ui.portals[0]");
}

#[test]
fn lowering_never_emits_a_region() {
    let view = lowered(el(
        "div",
        json!({ "data-view": "card", "data-view-title": "T" }),
        vec![
            el("section", json!({ "id": "region" }), vec![text("raw")]),
            button("Clear", "clear", None),
        ],
    ));
    let mut regions = 0;
    view.walk(&mut |node| regions += usize::from(matches!(node, View::Region { .. })));
    assert_eq!(regions, 0);
}

/// `depth` stacks, one inside the next, around a text.
fn nested_stacks(depth: usize) -> Value {
    (0..depth).fold(text("leaf"), |inner, _| {
        el("div", json!({ "data-view": "stack" }), vec![inner])
    })
}

#[test]
fn a_tree_deeper_than_max_view_depth_is_refused() {
    // The leaf is one level, so MAX_VIEW_DEPTH - 1 stacks fit exactly.
    assert!(lowered(nested_stacks(MAX_VIEW_DEPTH - 1)).check().is_ok());
    let (_, message) = refused(nested_stacks(MAX_VIEW_DEPTH), codes::TOO_DEEP);
    assert!(message.contains(&MAX_VIEW_DEPTH.to_string()), "{message}");
}

#[test]
fn transparent_wrappers_are_bounded_even_when_render_limits_are_raised() {
    // Plain divs add no view level, but the walk still stops: 100 divs deep,
    // through a chain of components, with the render depth limit raised.
    let (doc, ctx) = crate::support::chained(
        10,
        10,
        |inner| el("div", json!({}), vec![inner]),
        &text("leaf"),
        |root| root,
    );
    let ui = doc.evaluate(&ctx).expect("evaluates");
    let actions = allow();
    assert_eq!(
        Lowering::new(&actions).lower(&ui).map_err(|e| e.code()),
        Err(codes::TOO_DEEP)
    );
    // Sixty plain divs are within the walk's bound.
    let (doc, ctx) = crate::support::chained(
        6,
        10,
        |inner| el("div", json!({}), vec![inner]),
        &text("leaf"),
        |root| root,
    );
    let ui = doc.evaluate(&ctx).expect("evaluates");
    assert_eq!(Lowering::new(&actions).lower(&ui), Ok(view_text("leaf")));
}

#[test]
fn a_tree_over_max_view_nodes_is_refused() {
    // Two `each`s, nested, since one iterates at most 5 000 times.
    let doc = |rows: Vec<usize>| {
        let rows: Vec<Vec<u8>> = rows.into_iter().map(|n| vec![0; n]).collect();
        crate::support::document_with(
            el(
                "div",
                json!({ "data-view": "stack" }),
                vec![json!({
                    "kind": "each", "items": { "expr": "state", "name": "rows" }, "as": "row",
                    "body": {
                        "kind": "each", "items": { "expr": "var", "name": "row" }, "as": "x",
                        "body": el("h3", json!({}), vec![text("x")])
                    }
                })],
            ),
            json!({ "rows": { "type": "list", "initial": rows } }),
            &[],
        )
        .expect("valid")
    };
    let actions = allow();
    let lowering = Lowering::new(&actions);
    // The stack is one node, so MAX_VIEW_NODES - 1 headings fit.
    let at = MAX_VIEW_NODES - 1;
    assert!(
        lowering
            .lower(&evaluate(&doc(vec![5000, at - 5000])))
            .is_ok()
    );
    let err = lowering
        .lower(&evaluate(&doc(vec![5000, at - 4999])))
        .expect_err("too many");
    assert_eq!(err.code(), codes::TOO_LARGE);
}

#[test]
fn disabled_and_debounce_are_handled() {
    let view = lowered(el(
        "button",
        json!({
            "onClick": { "event": "click", "action": "clear", "debounce": 300, "throttle": 50 },
            "disabled": true,
            "type": "button"
        }),
        vec![text("Clear")],
    ));
    assert!(
        matches!(view, View::Button { disabled: true, .. }),
        "{view:?}"
    );
    let enabled = lowered(el(
        "button",
        json!({ "onClick": crate::support::click("clear", None), "disabled": false }),
        vec![text("Clear")],
    ));
    assert!(matches!(
        enabled,
        View::Button {
            disabled: false,
            ..
        }
    ));
}

#[test]
fn a_button_binding_that_cannot_lower_is_refused() {
    for (props, children) in [
        (
            json!({ "onClick": crate::support::click("clear", None), "aria-label": "x" }),
            vec![text("C")],
        ),
        (
            json!({ "onInput": { "event": "input", "action": "clear" } }),
            vec![text("C")],
        ),
        (
            json!({ "onClick": crate::support::click("clear", None), "onFocus": { "event": "focus", "action": "clear" } }),
            vec![text("C")],
        ),
        (
            json!({ "onClick": crate::support::click("clear", None) }),
            vec![el("b", json!({}), vec![text("C")])],
        ),
    ] {
        refused(el("button", props, children), codes::BINDING_UNLOWERED);
    }
    // A button with no binding is markup.
    assert!(is_raw(&lowered(el(
        "button",
        json!({}),
        vec![text("Inert")]
    ))));
}

#[test]
fn a_button_needs_a_label() {
    refused(button(" ", "clear", None), codes::INVALID);
}

#[test]
fn text_nodes_lower_as_text_with_the_default_tone() {
    assert_eq!(
        lowered(text("hello")),
        View::Text {
            text: "hello".into(),
            tone: Tone::Default
        }
    );
}

#[test]
fn a_binding_on_any_lowerable_element_but_a_button_is_refused() {
    // Each of these would lower to a view with no action if its binding were
    // dropped. It is refused instead, at the element.
    let on_click = || json!({ "onClick": crate::support::click("clear", None) });
    for tag in ["h1", "h2", "h3", "p", "div"] {
        let (path, _) = refused(
            el(tag, on_click(), vec![text("Text")]),
            codes::BINDING_UNLOWERED,
        );
        assert_eq!(path, "ui.body[0]", "{tag}");
    }
    let mut link = on_click();
    link["href"] = lit("/tasks");
    let (path, _) = refused(el("a", link, vec![text("Tasks")]), codes::BINDING_UNLOWERED);
    assert_eq!(path, "ui.body[0]");
    // A bound div around an offered button: the div's binding is the fault.
    let (path, _) = refused(
        el(
            "div",
            on_click(),
            vec![crate::support::button("Clear", "clear", None)],
        ),
        codes::BINDING_UNLOWERED,
    );
    assert_eq!(path, "ui.body[0]");
}

#[test]
fn an_attribute_with_meaning_makes_a_paragraph_raw() {
    let view = lowered(el("p", json!({ "aria-label": "Note" }), vec![text("Hi")]));
    assert!(is_raw(&view), "{view:?}");
    let view = lowered(el("p", json!({ "class": "lead" }), vec![text("Hi")]));
    assert_eq!(view, view_text("Hi"));
}

/// Lower `view` against `note`, on a page that must draw on every renderer.
fn portable_with_note(view: Value, note: &Value) -> Result<View, String> {
    let state = json!({ "note": { "type": "string", "initial": "" } });
    let document = crate::support::document_with(view, state, &[])?;
    let mut ctx = autumn_constela::RenderContext {
        state: document.initial_state(),
        ..autumn_constela::RenderContext::default()
    };
    ctx.state.insert("note".into(), note.clone());
    let ui = document.evaluate(&ctx).map_err(|err| err.to_string())?;
    let actions = allow();
    Lowering::new(&actions)
        .require_portable()
        .lower(&ui)
        .map_err(|err| err.code().to_owned())
}

fn note() -> Value {
    json!({ "kind": "text", "value": { "expr": "state", "name": "note" } })
}

#[test]
fn a_blank_value_drops_its_text_element_and_keeps_the_portable_page() {
    for (tag, props) in [
        ("p", json!({})),
        ("p", json!({ "class": "c", "data-view-tone": "muted" })),
        ("h1", json!({})),
        ("h2", json!({})),
        ("h3", json!({})),
        ("a", json!({ "href": "/tasks" })),
    ] {
        for blank in [json!(""), json!(" \n"), json!("\u{200B}"), Value::Null] {
            let page = el(
                "div",
                json!({}),
                vec![el(tag, props.clone(), vec![note()]), text("after")],
            );
            assert_eq!(
                portable_with_note(page, &blank),
                Ok(view_text("after")),
                "<{tag}> {props} with {blank}"
            );
        }
    }
    // The whole page may be the blank element.
    assert_eq!(
        portable_with_note(el("p", json!({}), vec![note()]), &json!("")),
        Ok(stack(Space::Md, []))
    );
}

#[test]
fn a_text_element_without_children_is_dropped() {
    for tag in ["p", "h1", "h2", "h3"] {
        let view = lowered(el(
            "div",
            json!({}),
            vec![el(tag, json!({}), vec![]), text("x")],
        ));
        assert_eq!(view, view_text("x"), "{tag}");
    }
}

#[test]
fn a_blank_value_does_not_hide_a_fault_of_the_document() {
    for (tag, props, code) in [
        ("p", json!({ "data-view-tone": "loud" }), codes::HOST_PROP),
        (
            "a",
            json!({ "href": "https://example.com/" }),
            codes::WEB_ONLY,
        ),
        ("a", json!({}), codes::WEB_ONLY),
        ("a", json!({ "href": "#view-region-x" }), codes::WEB_ONLY),
        ("p", json!({ "aria-label": "Note" }), codes::WEB_ONLY),
    ] {
        for value in ["shown", ""] {
            assert_eq!(
                portable_with_note(el(tag, props.clone(), vec![note()]), &json!(value)),
                Err(code.to_owned()),
                "<{tag}> {props} with {value:?}"
            );
        }
    }
}
