//! The hosts for figures and long content: `table`, `stat` and `details`,
//! and the props `note` on a card and `about` on a button.

use autumn_view::constela::{Lowering, MAX_VIEW_DEPTH, codes};
use autumn_view::headless::Screen;
use autumn_view::wire::{Limits as WireLimits, decode_outcome, decode_view, encode};
use autumn_view::{
    ActionOutcome, Key, Space, Tone, View, card, details, region, stack, stat, table, table_row,
    text as view_text, warning,
};
use serde_json::{Value, json};

use crate::support::{
    Act, allow, button, click, document, el, evaluate, lower, lowered, refused, text,
};

fn key(text: &str) -> Key {
    Key::new(text).expect("key")
}

fn cells(tag: &str, texts: &[&str]) -> Vec<Value> {
    texts
        .iter()
        .map(|t| el(tag, json!({}), vec![text(t)]))
        .collect()
}

fn head(columns: &[&str]) -> Value {
    el(
        "thead",
        json!({}),
        vec![el("tr", json!({}), cells("th", columns))],
    )
}

fn table_of(children: Vec<Value>) -> Value {
    el(
        "table",
        json!({ "data-view": "table", "data-view-key": "jobs", "data-view-empty": "No jobs." }),
        children,
    )
}

fn tr(row_key: &str, cells: Vec<Value>) -> Value {
    el("tr", json!({ "data-view-key": row_key }), cells)
}

fn tbody(rows: Vec<Value>) -> Value {
    el("tbody", json!({}), rows)
}

/// A one-column table with this cell in its one row, at
/// `ui.body[0].children[1].children[0].children[0]`.
fn with_cell(cell: Value) -> Value {
    table_of(vec![head(&["Name"]), tbody(vec![tr("a", vec![cell])])])
}

#[test]
fn a_table_lowers_from_ordinary_table_markup() {
    let toggle = button(
        "Retry",
        "toggle",
        Some(json!({ "expr": "lit", "value": { "id": 1 } })),
    );
    let view = lowered(table_of(vec![
        text("\n"),
        head(&["Name", "Run"]),
        tbody(vec![
            text("\n"),
            tr(
                "a",
                vec![
                    el("td", json!({}), vec![text("mail")]),
                    el("td", json!({}), vec![toggle]),
                ],
            ),
            tr(
                "b",
                vec![
                    el(
                        "td",
                        json!({ "class": "c", "data-view-tone": "warning" }),
                        vec![text("3 of "), text("4")],
                    ),
                    el("td", json!({}), vec![]),
                ],
            ),
        ]),
    ]));
    let View::Table { rows, .. } = &view else {
        panic!("{view:?}")
    };
    assert!(matches!(&rows[0].cells[1], View::Button { label, .. } if label == "Retry"));
    assert_eq!(
        view,
        table(
            key("gen-jobs"),
            ["Name", "Run"],
            [
                table_row(key("a"), [view_text("mail"), rows[0].cells[1].clone()]),
                // Pieces of text are one text, and a blank cell stays a cell.
                table_row(key("b"), [warning("3 of 4"), view_text("")]),
            ],
            "No jobs.",
        )
    );
    let retry = Screen::new(view).expect("valid").click("Retry");
    assert_eq!(retry.get("id"), Some("1"));
}

#[test]
fn a_cell_with_several_blocks_is_a_stack() {
    let view = lowered(with_cell(el(
        "td",
        json!({}),
        vec![
            el("p", json!({}), vec![text("a")]),
            el("p", json!({ "data-view-tone": "muted" }), vec![text("b")]),
        ],
    )));
    let View::Table { rows, .. } = view else {
        panic!("{view:?}")
    };
    assert_eq!(
        rows[0].cells,
        [stack(Space::Md, [view_text("a"), autumn_view::muted("b")])]
    );
}

/// The other way to draw a document draws a table too.
#[test]
fn a_table_document_renders_as_a_table_without_autumn_view() {
    let doc = document(with_cell(el("td", json!({}), vec![text("mail")])));
    let rendered = doc.render(&autumn_constela::RenderContext::default());
    let html = rendered.expect("renders").body.into_string();
    for part in ["<table", "<th>Name</th>", "<td>mail</td>"] {
        assert!(html.contains(part), "{part} not in {html}");
    }
}

#[test]
fn a_table_with_no_rows_says_so() {
    let expected = table(key("gen-jobs"), ["Name"], [], "No jobs.");
    assert_eq!(lowered(table_of(vec![head(&["Name"])])), expected);
    assert_eq!(
        lowered(table_of(vec![head(&["Name"]), tbody(vec![])])),
        expected
    );
}

#[test]
fn rows_may_sit_in_the_table_and_in_islands() {
    let island = json!({ "kind": "island", "id": "i", "content": tr("b", cells("td", &["B"])) });
    assert_eq!(
        lowered(table_of(vec![
            head(&["Name"]),
            tr("a", cells("td", &["A"])),
            tbody(vec![island]),
        ])),
        table(
            key("gen-jobs"),
            ["Name"],
            [
                table_row(key("a"), [view_text("A")]),
                table_row(key("b"), [view_text("B")]),
            ],
            "No jobs.",
        )
    );
}

#[test]
fn a_table_part_out_of_place_is_refused_where_it_is() {
    let body = "ui.body[0]";
    let row = || tr("a", cells("td", &["x"]));
    let cases = [
        (table_of(vec![]), body, "starts with a <thead>"),
        (
            table_of(vec![row(), head(&["A"])]),
            "ui.body[0].children[0]",
            "starts with a <thead>",
        ),
        (
            table_of(vec![head(&["A"]), head(&["A"])]),
            "ui.body[0].children[1]",
            "one <thead>",
        ),
        (
            table_of(vec![el("thead", json!({}), vec![])]),
            "ui.body[0].children[0]",
            "one <tr>",
        ),
        (
            table_of(vec![head(&[])]),
            "ui.body[0].children[0].children[0]",
            "at least one <th>",
        ),
        (
            table_of(vec![head(&["A", " "])]),
            "ui.body[0].children[0].children[0].children[1]",
            "a column needs a name",
        ),
        (
            table_of(vec![head(&["A"]), el("tfoot", json!({}), vec![])]),
            "ui.body[0].children[1]",
            "<tfoot>",
        ),
        (
            table_of(vec![head(&["A"]), text("loose")]),
            "ui.body[0].children[1]",
            "text",
        ),
        (
            table_of(vec![
                head(&["A"]),
                tbody(vec![tr("a", cells("th", &["x"]))]),
            ]),
            "ui.body[0].children[1].children[0].children[0]",
            "<th>",
        ),
        (
            table_of(vec![head(&["A", "B"]), tbody(vec![row()])]),
            "ui.body[0].children[1].children[0]",
            "1 cell, and the table has 2 columns",
        ),
        (
            table_of(vec![head(&["A"]), el("tr", json!({}), cells("td", &["x"]))]),
            "ui.body[0].children[1]",
            "data-view-key",
        ),
        (
            with_cell(el("td", json!({ "colspan": "2" }), vec![text("x")])),
            "ui.body[0].children[1].children[0].children[0]",
            "colspan",
        ),
        (
            with_cell(el("td", json!({ "data-view": "row" }), vec![text("x")])),
            "ui.body[0].children[1].children[0].children[0]",
            "put the host inside",
        ),
    ];
    for (view, path, words) in cases {
        let (at, message) = refused(view.clone(), codes::HOST_PROP);
        assert_eq!(at, path, "{message}: {view}");
        assert!(message.contains(words), "{words:?} not in {message:?}");
    }
}

#[test]
fn a_table_needs_its_key_and_its_empty_text() {
    for missing in ["data-view-key", "data-view-empty"] {
        let mut view = table_of(vec![head(&["A"])]);
        view["props"]
            .as_object_mut()
            .expect("props")
            .remove(missing);
        let (path, message) = refused(view, codes::HOST_PROP);
        assert_eq!(path, "ui.body[0]");
        assert!(message.contains(missing), "{message}");
    }
}

#[test]
fn row_keys_are_keys_and_do_not_repeat() {
    let row = |k: &str| tr(k, cells("td", &["x"]));
    let (path, message) = refused(
        table_of(vec![head(&["A"]), tbody(vec![row("a"), row("a")])]),
        codes::KEY,
    );
    assert_eq!(path, "ui.body[0].children[1].children[1]");
    assert!(message.contains("already has a row"), "{message}");
    refused(table_of(vec![head(&["A"]), row("Bad")]), codes::KEY);
}

#[test]
fn a_binding_on_a_part_of_a_table_is_refused() {
    let on = || json!({ "onClick": click("clear", None), "data-view-key": "a" });
    for (view, path) in [
        (
            table_of(vec![head(&["A"]), el("tr", on(), cells("td", &["x"]))]),
            "ui.body[0].children[1]",
        ),
        (
            with_cell(el("td", on(), vec![text("x")])),
            "ui.body[0].children[1].children[0].children[0]",
        ),
    ] {
        assert_eq!(refused(view, codes::BINDING_UNLOWERED).0, path);
    }
}

#[test]
fn a_part_of_a_table_outside_a_table_host_is_refused() {
    refused(
        el("div", json!({}), vec![el("td", json!({}), vec![text("x")])]),
        codes::WEB_ONLY,
    );
    let (_, message) = refused(el("table", json!({}), vec![]), codes::WEB_ONLY);
    assert!(message.contains(r#"data-view="table""#), "{message}");
    let (_, message) = refused(el("details", json!({}), vec![]), codes::WEB_ONLY);
    assert!(message.contains(r#"data-view="details""#), "{message}");
}

#[test]
fn a_stat_is_a_label_and_a_value() {
    let of = |props: Value, children| {
        let Value::Object(mut props) = props else {
            panic!("props")
        };
        props.insert("data-view".into(), json!("stat"));
        el("div", Value::Object(props), children)
    };
    assert_eq!(
        lowered(of(
            json!({ "data-view-label": "Open", "data-view-value": { "expr": "lit", "value": 3 } }),
            vec![text(" ")]
        )),
        stat("Open", "3")
    );
    // A blank value is a fact of the data. A figure with no value is a fault
    // of the document.
    assert_eq!(
        lowered(of(
            json!({ "data-view-label": "Open", "data-view-value": "" }),
            vec![]
        )),
        stat("Open", "")
    );
    for (props, children) in [
        (json!({ "data-view-label": "Open" }), vec![]),
        (json!({ "data-view-value": "3" }), vec![]),
        (
            json!({ "data-view-label": "Open", "data-view-value": "3" }),
            vec![text("x")],
        ),
    ] {
        refused(of(props, children), codes::HOST_PROP);
    }
}

fn details_of(children: Vec<Value>) -> Value {
    el(
        "details",
        json!({ "data-view": "details", "data-view-key": "more" }),
        children,
    )
}

#[test]
fn details_take_their_summary_from_the_markup() {
    let summary = || el("summary", json!({}), vec![text("All "), text("jobs")]);
    assert_eq!(
        lowered(details_of(vec![text("\n"), summary(), text("body")])),
        details(key("gen-more"), "All jobs", view_text("body"))
    );
    assert_eq!(
        lowered(details_of(vec![summary(), text("a"), text("b")])),
        details(
            key("gen-more"),
            "All jobs",
            stack(Space::Md, [view_text("a"), view_text("b")])
        )
    );
    assert_eq!(
        lowered(details_of(vec![summary()])),
        details(key("gen-more"), "All jobs", stack(Space::Md, []))
    );
}

#[test]
fn details_without_a_plain_summary_are_refused() {
    let summary = |children| el("summary", json!({}), children);
    for (children, path) in [
        (vec![], "ui.body[0]"),
        (vec![text("x")], "ui.body[0].children[0]"),
        (vec![summary(vec![text(" ")])], "ui.body[0].children[0]"),
        (
            vec![summary(vec![el("p", json!({}), vec![text("x")])])],
            "ui.body[0].children[0]",
        ),
    ] {
        let (at, message) = refused(details_of(children), codes::HOST_PROP);
        assert_eq!(at, path, "{message}");
        assert!(message.contains("<summary>"), "{message}");
    }
    // A second one has no meaning.
    refused(
        details_of(vec![summary(vec![text("a")]), summary(vec![text("b")])]),
        codes::WEB_ONLY,
    );
    refused(
        el(
            "details",
            json!({ "data-view": "details" }),
            vec![summary(vec![text("a")])],
        ),
        codes::HOST_PROP,
    );
}

#[test]
fn a_card_takes_a_note() {
    let of = |note: &str| {
        lowered(el(
            "div",
            json!({ "data-view": "card", "data-view-title": "Jobs", "data-view-note": note }),
            vec![],
        ))
    };
    assert_eq!(
        of("3 of 4"),
        View::from(card().title("Jobs").note("3 of 4"))
    );
    assert_eq!(of(" "), View::from(card().title("Jobs")));
}

#[test]
fn a_button_says_what_it_acts_on() {
    let of = |about: &str| {
        let mut button = button("Clear", "clear", None);
        button["props"]["data-view-about"] = json!({ "expr": "lit", "value": about });
        lowered(button)
    };
    let screen = Screen::new(of("old jobs")).expect("valid");
    assert_eq!(screen.click("Clear: old jobs").name(), Act::CLEAR);
    assert!(matches!(of(" "), View::Button { about: None, .. }));
}

#[test]
fn the_bodies_of_the_new_hosts_refuse_what_has_no_view() {
    let image = || el("img", json!({ "alt": "x" }), vec![]);
    let (path, _) = refused(
        with_cell(el("td", json!({}), vec![image()])),
        codes::WEB_ONLY,
    );
    assert_eq!(
        path,
        "ui.body[0].children[1].children[0].children[0].children[0]"
    );
    let summary = el("summary", json!({}), vec![text("s")]);
    let (path, _) = refused(details_of(vec![summary, image()]), codes::WEB_ONLY);
    assert_eq!(path, "ui.body[0].children[1]");
}

/// A table is four JSON levels where a list is three. Tables in tables, from
/// the document or from an app host, still fit what a native client decodes.
#[test]
fn the_deepest_tables_fit_the_wire_depth_bound() {
    let deepest = |lower: &dyn Fn(usize) -> Option<View>| {
        let last = (1..=MAX_VIEW_DEPTH)
            .map_while(lower)
            .last()
            .expect("one table lowers");
        assert!(lower(MAX_VIEW_DEPTH).is_none(), "nothing bounds the tables");
        let page = region(key("generated"), last.clone());
        let json = encode(&stack(Space::Md, [page])).expect("encodes");
        decode_view(&json, &WireLimits::default()).expect("the page decodes");
        let outcome = ActionOutcome::new().replace(key("generated"), stack(Space::Md, [last]));
        let json = encode(&outcome).expect("encodes");
        decode_outcome(&json, &WireLimits::default()).expect("the outcome decodes");
    };

    let actions = allow();
    deepest(&|levels| {
        let doc = document(el(
            "div",
            json!({ "data-view": "tables", "onClick": click("clear", None) }),
            vec![],
        ));
        let result = Lowering::new(&actions)
            .host("tables", |host| {
                let leaf = host.offer("click").expect("bound").button("Go");
                Ok((0..levels).fold(leaf, |inner, level| {
                    table(
                        key(&format!("t{level}")),
                        ["A"],
                        [table_row(key("r"), [inner])],
                        "None",
                    )
                }))
            })
            .expect("host")
            .lower(&evaluate(&doc));
        result
            .map_err(|err| assert_eq!(err.code(), codes::TOO_DEEP))
            .ok()
    });
}

#[test]
fn tone_on_a_cell_is_checked() {
    let cell = |tone: &str| el("td", json!({ "data-view-tone": tone }), vec![text("x")]);
    let view = lowered(with_cell(cell("strong")));
    let View::Table { rows, .. } = view else {
        panic!("{view:?}")
    };
    assert!(matches!(
        &rows[0].cells[0],
        View::Text {
            tone: Tone::Strong,
            ..
        }
    ));
    assert!(lower(with_cell(cell("loud"))).is_err());
}
