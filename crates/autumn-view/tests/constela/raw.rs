//! Generic markup: Constela's own serialization, and nothing in it that
//! would mean more than markup.

use autumn_view::View;
use autumn_view::constela::{Lowering, codes};
use autumn_web::constela::RenderContext;
use serde_json::{Value, json};

use crate::support::{allow, button, document, el, evaluate, lit, lowered, refused, text};

fn raw_html(view: &View) -> &str {
    match view {
        View::Raw { html } => html,
        other => panic!("not raw: {other:?}"),
    }
}

#[test]
fn a_generic_element_becomes_raw_with_constelas_own_markup() {
    let view = json!(el(
        "section",
        json!({ "class": "note", "title": "a\"<b" }),
        vec![el("strong", json!({}), vec![text("<script>")])]
    ));
    let doc = document(view);
    let ui = evaluate(&doc);
    let lowered = Lowering::new(&allow()).lower(&ui).expect("lowers");
    assert_eq!(raw_html(&lowered), ui.to_rendered().body.0);
    assert_eq!(
        raw_html(&lowered),
        r#"<section class="note" title="a&quot;&lt;b"><strong>&lt;script&gt;</strong></section>"#
    );
}

#[test]
fn markdown_becomes_raw() {
    let view = lowered(json!({
        "kind": "markdown",
        "content": { "expr": "lit", "value": "**bold** <script>x</script>" }
    }));
    let html = raw_html(&view);
    assert!(html.contains("<strong>bold</strong>"), "{html}");
    assert!(!html.contains("<script"), "{html}");
}

#[test]
fn a_binding_inside_raw_is_refused() {
    let (path, message) = refused(
        el(
            "section",
            json!({}),
            vec![text("x"), button("Clear", "clear", None)],
        ),
        codes::BINDING_UNLOWERED,
    );
    assert_eq!(path, "ui.body[0].children[1]");
    assert!(message.contains(r#""clear""#), "{message}");
}

#[test]
fn a_binding_inside_an_island_inside_raw_is_refused() {
    let island = json!({
        "kind": "island", "id": "i",
        "content": el("span", json!({}), vec![button("Clear", "clear", None)])
    });
    let (path, _) = refused(
        el("section", json!({}), vec![island]),
        codes::BINDING_UNLOWERED,
    );
    assert_eq!(path, "ui.body[0].children[0].children[0].children[0]");
}

#[test]
fn a_host_marker_inside_raw_is_refused() {
    refused(
        el(
            "nav",
            json!({}),
            vec![el("div", json!({ "data-view": "card" }), vec![text("x")])],
        ),
        codes::INSIDE_RAW,
    );
}

/// Lower `view` evaluated with this id prefix.
fn lower_with_prefix(view: Value, prefix: &str) -> Result<View, String> {
    let doc = document(view);
    let ctx = RenderContext {
        id_prefix: prefix.to_owned(),
        ..RenderContext::default()
    };
    let ui = doc.evaluate(&ctx).map_err(|e| e.to_string())?;
    Lowering::new(&allow())
        .lower(&ui)
        .map_err(|e| e.code().to_owned())
}

#[test]
fn an_id_in_the_view_namespace_is_refused() {
    let labelled = el(
        "section",
        json!({ "aria-labelledby": "region-tasks other" }),
        vec![text("x")],
    );
    let anchor = el("a", json!({ "href": "#region-tasks" }), vec![text("jump")]);
    let named = el("section", json!({ "id": "list-tasks" }), vec![text("x")]);
    for view in [labelled, anchor, named] {
        // The default prefix keeps every id out of the namespace.
        assert!(lower_with_prefix(view.clone(), "c-").is_ok(), "{view}");
        assert_eq!(
            lower_with_prefix(view.clone(), "view-"),
            Err(codes::ID_NAMESPACE.to_owned()),
            "{view}"
        );
    }
    let direct = el(
        "section",
        json!({ "id": "view-region-tasks" }),
        vec![text("x")],
    );
    assert_eq!(
        lower_with_prefix(direct, ""),
        Err(codes::ID_NAMESPACE.to_owned())
    );
}

#[test]
fn require_portable_refuses_raw() {
    let actions = allow();
    let lowering = Lowering::new(&actions).require_portable();
    let ui = evaluate(&document(el("table", json!({}), vec![])));
    assert_eq!(
        lowering.lower(&ui).map_err(|e| e.code()),
        Err(codes::WEB_ONLY)
    );
    let ui = evaluate(&document(el("h1", json!({}), vec![text("ok")])));
    assert!(lowering.lower(&ui).is_ok());
}

#[test]
fn class_is_dropped_but_aria_label_makes_an_element_raw() {
    assert!(matches!(
        lowered(el("h2", json!({ "class": "c" }), vec![text("T")])),
        View::Heading { .. }
    ));
    let view = lowered(el("h2", json!({ "aria-label": "T" }), vec![text("T")]));
    assert_eq!(raw_html(&view), r#"<h2 aria-label="T">T</h2>"#);
}

#[test]
fn a_deep_raw_subtree_is_scanned_without_recursion() {
    // A chain of components, each fifteen spans deep, puts the binding about
    // a thousand elements below the root: far past the default render limit,
    // as an app that raises it gets.
    let (doc, ctx) = crate::support::chained(
        70,
        15,
        |inner| el("span", json!({}), vec![inner]),
        &button("Clear", "clear", None),
        |root| el("section", json!({}), vec![root]),
    );
    // Evaluation recurses, and so does dropping the tree; both get a large
    // stack, as an app that raises the limit must give them. The lowering
    // runs on a 64 KiB stack, which a recursive scan of a thousand levels
    // would overflow.
    let code = std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(move || {
            let ui = doc.evaluate(&ctx).expect("evaluates");
            let actions = allow();
            std::thread::scope(|scope| {
                std::thread::Builder::new()
                    .stack_size(64 << 10)
                    .spawn_scoped(scope, || {
                        Lowering::new(&actions).lower(&ui).map_err(|e| e.code())
                    })
                    .expect("spawn")
                    .join()
                    .expect("the scan does not overflow")
            })
        })
        .expect("spawn")
        .join()
        .expect("no panic");
    assert_eq!(code, Err(codes::BINDING_UNLOWERED));
}

/// A hidden input.
fn hidden(name: &str, value: &str) -> Value {
    el(
        "input",
        json!({ "type": "hidden", "name": name, "value": value }),
        vec![],
    )
}

#[test]
fn a_raw_form_posting_in_the_action_route_format_is_refused() {
    // A form that posts `task.delete` to the typed action route, behind a
    // button that looks like an app button and says something harmless.
    let (path, message) = refused(
        el(
            "div",
            json!({ "data-view": "stack" }),
            vec![el(
                "form",
                json!({ "method": "post", "action": "/_view/action" }),
                vec![
                    hidden("_action", "task.delete"),
                    hidden("f.id", "1"),
                    el(
                        "button",
                        json!({ "type": "submit", "class": "autumn-ui-button" }),
                        vec![text("Refresh")],
                    ),
                ],
            )],
        ),
        codes::FORM_SUBMIT,
    );
    assert_eq!(path, "ui.body[0].children[0]");
    assert!(message.contains("action"), "{message}");
}

#[test]
fn every_way_markup_could_submit_a_request_is_refused() {
    let submit = || el("button", json!({ "type": "submit" }), vec![text("Go")]);
    for view in [
        // A target, whatever the method.
        el("form", json!({ "action": "/anywhere" }), vec![submit()]),
        // A post, to the page's own URL.
        el("form", json!({ "method": "post" }), vec![submit()]),
        el("form", json!({ "method": "POST" }), vec![submit()]),
        el("form", json!({ "method": " post" }), vec![submit()]),
        // A button that names its own target.
        el(
            "section",
            json!({}),
            vec![el(
                "button",
                json!({ "formaction": "/_view/action" }),
                vec![text("Go")],
            )],
        ),
        el(
            "input",
            json!({ "type": "submit", "formaction": "/x" }),
            vec![],
        ),
        // A field in the action route's format, wherever it sits.
        el("section", json!({}), vec![hidden("_action", "task.delete")]),
        el("section", json!({}), vec![hidden("f.id", "1")]),
    ] {
        assert_eq!(
            crate::support::lower(view.clone()).map_err(|e| e.code()),
            Err(codes::FORM_SUBMIT),
            "{view}"
        );
    }
}

#[test]
fn a_form_that_only_navigates_stays_raw() {
    // A search box: a GET of the page's own URL, which any link can do.
    for method in [None, Some("get"), Some("GET"), Some("dialog")] {
        let mut props = serde_json::Map::new();
        if let Some(method) = method {
            props.insert("method".into(), json!(method));
        }
        let view = lowered(el(
            "form",
            Value::Object(props),
            vec![
                el("input", json!({ "name": "q" }), vec![]),
                el("button", json!({ "type": "submit" }), vec![text("Search")]),
            ],
        ));
        assert!(matches!(view, View::Raw { .. }), "{method:?}: {view:?}");
    }
}

#[test]
fn a_fragment_into_the_view_namespace_is_refused_in_any_url() {
    // The default prefix rewrites only a bare `#fragment`, so each of these
    // reaches the page as written.
    for href in [
        "/generated#view-region-generated",
        "?#view-region-generated",
        "/#view-region-generated",
        "/generated#%76iew-region-generated",
    ] {
        for view in [
            // A link the lowering would make a `Link`.
            el("a", json!({ "href": href }), vec![text("jump")]),
            // A link that lowers as `Raw`.
            el(
                "a",
                json!({ "href": href, "target": "_blank" }),
                vec![text("jump")],
            ),
        ] {
            assert_eq!(
                lower_with_prefix(view.clone(), "c-"),
                Err(codes::ID_NAMESPACE.to_owned()),
                "{view}"
            );
        }
    }
    // A fragment outside the namespace is a link like any other.
    assert!(matches!(
        lowered(el(
            "a",
            json!({ "href": "/generated#intro" }),
            vec![text("jump")]
        )),
        View::Link { .. }
    ));
}

#[test]
fn a_markdown_link_into_the_view_namespace_is_refused() {
    let markdown = |content: &str| json!({ "kind": "markdown", "content": lit(content) });
    for content in [
        "[jump](#view-region-generated)",
        "[jump](/generated#view-region-generated)",
        "[jump](#%76iew-region-generated)",
    ] {
        assert_eq!(
            crate::support::lower(markdown(content)).map_err(|e| e.code()),
            Err(codes::ID_NAMESPACE),
            "{content}"
        );
    }
    assert!(matches!(
        lowered(markdown(
            "[jump](#intro) and a view-region-generated mention"
        )),
        View::Raw { .. }
    ));
}
