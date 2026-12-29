//! The static check: every fault, at JSON paths, before evaluation.

use autumn_constela::MAX_DIAGNOSTICS;
use autumn_view::constela::{Lowering, check, codes};
use serde_json::{Value, json};

use crate::support::{allow, button, click, document, el, text};

fn faults(view: Value) -> Vec<(String, String)> {
    let actions = allow();
    let lowering = Lowering::new(&actions)
        .host("summary", |_| Ok(autumn_view::text("s")))
        .expect("host");
    match check(&document(view), &lowering) {
        Ok(()) => Vec::new(),
        Err(err) => err
            .diagnostics()
            .iter()
            .map(|d| (d.path.clone(), d.code.to_owned()))
            .collect(),
    }
}

#[test]
fn check_reports_every_unoffered_action_at_json_paths() {
    let found = faults(el(
        "div",
        json!({}),
        vec![
            button("A", "remove", None),
            json!({
                "kind": "if", "condition": { "expr": "lit", "value": false },
                "then": button("B", "archive", None),
                "else": button("C", "clear", None)
            }),
        ],
    ));
    assert_eq!(
        found,
        [
            (
                "view.children[0].props.onClick.action".to_owned(),
                codes::ACTION_NOT_ALLOWED.to_owned()
            ),
            (
                "view.children[1].then.props.onClick.action".to_owned(),
                codes::ACTION_NOT_ALLOWED.to_owned()
            ),
        ]
    );
}

#[test]
fn check_reports_unlowerable_bindings_and_unknown_literal_hosts() {
    let found = faults(el(
        "div",
        json!({}),
        vec![
            el(
                "span",
                json!({ "onClick": click("clear", None) }),
                vec![text("x")],
            ),
            el(
                "button",
                json!({ "onInput": { "event": "input", "action": "clear" } }),
                vec![],
            ),
            el(
                "div",
                json!({ "data-view": "card", "onClick": click("clear", None) }),
                vec![],
            ),
            el("div", json!({ "data-view": "carousel" }), vec![]),
            el(
                "div",
                json!({ "data-view": "summary", "onClick": click("clear", None) }),
                vec![],
            ),
            el(
                "div",
                json!({ "data-view": { "expr": "lit", "value": 3 } }),
                vec![],
            ),
            json!({ "kind": "portal", "target": "body", "children": [] }),
        ],
    ));
    assert_eq!(
        found,
        [
            (
                "view.children[0].props.onClick".to_owned(),
                codes::BINDING_UNLOWERED.to_owned()
            ),
            (
                "view.children[1].props.onInput".to_owned(),
                codes::BINDING_UNLOWERED.to_owned()
            ),
            (
                "view.children[2].props.onClick".to_owned(),
                codes::BINDING_UNLOWERED.to_owned()
            ),
            (
                "view.children[3].props.data-view".to_owned(),
                codes::HOST_UNKNOWN.to_owned()
            ),
            ("view.children[6]".to_owned(), codes::PORTAL.to_owned()),
        ]
    );
}

#[test]
fn check_reads_components_and_each_bodies() {
    // Components sit beside the view, so the source is built by hand.
    let source = json!({
        "version": "1.0",
        "state": { "xs": { "type": "list", "initial": [] } },
        "actions": [{ "name": "remove", "steps": [] }],
        "components": { "Row": { "view": button("Remove", "remove", None) } },
        "view": { "kind": "each", "items": { "expr": "state", "name": "xs" }, "as": "x",
                  "body": { "kind": "component", "name": "Row" } },
    });
    let doc =
        autumn_constela::Document::parse(&source.to_string(), &autumn_constela::Limits::default())
            .expect("valid");
    let actions = allow();
    let err = check(&doc, &Lowering::new(&actions)).expect_err("unoffered");
    assert_eq!(
        err.diagnostics()[0].path,
        "components.Row.view.props.onClick.action"
    );
}

#[test]
fn check_caps_at_max_diagnostics() {
    let buttons: Vec<Value> = (0..MAX_DIAGNOSTICS + 10)
        .map(|_| button("x", "remove", None))
        .collect();
    let actions = allow();
    let err = check(
        &document(el("div", json!({}), buttons)),
        &Lowering::new(&actions),
    )
    .expect_err("faults");
    assert_eq!(err.diagnostics().len(), MAX_DIAGNOSTICS + 1);
    assert_eq!(err.diagnostics()[MAX_DIAGNOSTICS].code, codes::LIMIT);
}

#[test]
fn check_passes_a_document_lower_accepts() {
    assert_eq!(
        faults(el(
            "div",
            json!({ "data-view": "card" }),
            vec![
                button("Clear", "clear", None),
                el("div", json!({ "data-view": "summary" }), vec![]),
            ]
        )),
        Vec::<(String, String)>::new()
    );
}

#[test]
fn check_reads_each_bodies_else_branches_and_boundary_content() {
    let source = json!({
        "version": "1.0",
        "state": { "xs": { "type": "list", "initial": [] } },
        "actions": [{ "name": "remove", "steps": [] }],
        "view": el("div", json!({}), vec![
            json!({ "kind": "each", "items": { "expr": "state", "name": "xs" }, "as": "x",
                    "body": button("A", "remove", None) }),
            json!({ "kind": "if", "condition": { "expr": "lit", "value": true },
                    "then": text("shown"), "else": button("B", "remove", None) }),
            json!({ "kind": "island", "id": "i", "content": button("C", "remove", None) }),
            json!({ "kind": "suspense", "fallback": text("..."),
                    "content": button("D", "remove", None) }),
            json!({ "kind": "errorBoundary", "fallback": text("!"),
                    "content": button("E", "remove", None) }),
        ]),
    });
    let doc =
        autumn_constela::Document::parse(&source.to_string(), &autumn_constela::Limits::default())
            .expect("valid");
    let actions = allow();
    let err = check(&doc, &Lowering::new(&actions)).expect_err("unoffered");
    let paths: Vec<&str> = err.diagnostics().iter().map(|d| d.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "view.children[0].body.props.onClick.action",
            "view.children[1].else.props.onClick.action",
            "view.children[2].content.props.onClick.action",
            "view.children[3].content.props.onClick.action",
            "view.children[4].content.props.onClick.action",
        ]
    );
}

#[test]
fn check_reports_markup_that_would_submit_a_request() {
    let found = faults(el(
        "div",
        json!({}),
        vec![
            el(
                "form",
                json!({ "method": "post" }),
                vec![el("input", json!({ "name": "_action" }), vec![])],
            ),
            el("form", json!({ "action": "/x" }), vec![]),
            el("button", json!({ "formaction": "/x" }), vec![text("Go")]),
            // A search box submits nothing, but it has no view.
            el("form", json!({ "method": "get" }), vec![]),
        ],
    ));
    let submit = codes::FORM_SUBMIT.to_owned();
    assert_eq!(
        found,
        [
            ("view.children[0].props.method".to_owned(), submit.clone()),
            (
                "view.children[0].children[0].props.name".to_owned(),
                submit.clone()
            ),
            ("view.children[1].props.action".to_owned(), submit.clone()),
            ("view.children[2].props.formaction".to_owned(), submit),
            ("view.children[3]".to_owned(), codes::WEB_ONLY.to_owned()),
        ]
    );
}

#[test]
fn check_reports_every_element_with_no_view_once() {
    let found = faults(el(
        "div",
        json!({}),
        vec![
            el(
                "section",
                json!({}),
                vec![el("Strong", json!({}), vec![text("x")]), text("y")],
            ),
            json!({ "kind": "markdown", "content": crate::support::lit("**x**") }),
            // The binding is the sharper fault.
            el(
                "span",
                json!({ "onClick": click("clear", None) }),
                vec![text("x")],
            ),
            // A host and a computed marker are not judged by their tag.
            el("section", json!({ "data-view": "card" }), vec![]),
            el(
                "section",
                json!({ "data-view": { "expr": "lit", "value": 3 } }),
                vec![],
            ),
        ],
    ));
    let web_only = |path: &str| (path.to_owned(), codes::WEB_ONLY.to_owned());
    assert_eq!(
        found,
        [
            web_only("view.children[0]"),
            web_only("view.children[0].children[0]"),
            web_only("view.children[1]"),
            (
                "view.children[2].props.onClick".to_owned(),
                codes::BINDING_UNLOWERED.to_owned()
            ),
        ]
    );
}

#[test]
fn check_leaves_the_parts_of_a_table_or_details_to_lower() {
    // A component may hold a row on its own, so a part says nothing about
    // where it ends up. The element around it does.
    let row = el(
        "tr",
        json!({ "data-view-key": "a" }),
        vec![el("td", json!({}), vec![text("x")])],
    );
    let parts = |marker: Option<&str>| {
        let props = |name: &str| {
            marker.map_or_else(
                || json!({}),
                |_| json!({ "data-view": name, "data-view-key": "k", "data-view-empty": "None" }),
            )
        };
        let head = el(
            "thead",
            json!({}),
            vec![el(
                "tr",
                json!({}),
                vec![el("th", json!({}), vec![text("A")])],
            )],
        );
        let body = el("tbody", json!({}), vec![row.clone()]);
        el(
            "div",
            json!({}),
            vec![
                el("table", props("table"), vec![head, body]),
                el(
                    "details",
                    props("details"),
                    vec![el("summary", json!({}), vec![text("More")])],
                ),
            ],
        )
    };
    assert_eq!(faults(parts(Some("k"))), []);
    let web_only = |path: &str| (path.to_owned(), codes::WEB_ONLY.to_owned());
    assert_eq!(
        faults(parts(None)),
        [web_only("view.children[0]"), web_only("view.children[1]")]
    );
}
