//! The lowered view on the wire, wrapped the way an app serves it: inside
//! the app's own region, as a page (`decode_view`) and as an action's
//! outcome (`decode_outcome`). The bounds leave the page room around the
//! view, so whatever the lowering accepts, a native client decodes.

use autumn_view::constela::{Lowering, MAX_VIEW_BYTES, MAX_VIEW_DEPTH, MAX_VIEW_NODES, codes};
use autumn_view::wire::{Limits as WireLimits, decode_outcome, decode_view, encode};
use autumn_view::{ActionOutcome, Key, Level, Space, View, heading, region, stack};
use autumn_web::constela::{Document, Limits, RenderContext};
use serde_json::{Value, json};

use crate::support::{allow, document_with, el, evaluate, lit, text};

fn key(text: &str) -> Key {
    Key::new(text).expect("key")
}

/// The page an app builds around a lowered view: a heading, and the view in
/// a region, in a stack.
fn page(lowered: View) -> View {
    stack(
        Space::Md,
        [
            heading(Level::H1, "Generated"),
            region(key("generated"), lowered),
        ],
    )
}

/// Assert `lowered` decodes on the client both as the app's page and as an
/// outcome that replaces the app's region.
fn assert_decodes_wrapped(lowered: &View) {
    let limits = WireLimits::default();
    let json = encode(&page(lowered.clone())).expect("encodes");
    if let Err(err) = decode_view(&json, &limits) {
        panic!("the page does not decode: {err}");
    }
    let outcome = ActionOutcome::new().replace(key("generated"), lowered.clone());
    let json = encode(&outcome).expect("encodes");
    if let Err(err) = decode_outcome(&json, &limits) {
        panic!("the outcome does not decode: {err}");
    }
}

/// A document of one stack holding `count` headings, through two `each`s.
fn headings(count: usize) -> Document {
    let rows: Vec<Vec<u8>> = (0..count)
        .collect::<Vec<_>>()
        .chunks(5000)
        .map(|chunk| vec![0; chunk.len()])
        .collect();
    document_with(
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
}

#[test]
fn the_bounds_leave_the_page_room_inside_the_wire_limits() {
    let wire = WireLimits::default();
    assert!(wire.max_nodes - MAX_VIEW_NODES >= 1000);
    assert!(wire.max_bytes - MAX_VIEW_BYTES >= 64 * 1024);
}

#[test]
fn a_tree_at_the_node_bound_decodes_wrapped() {
    let actions = allow();
    let lowering = Lowering::new(&actions);
    // The stack is one node.
    let lowered = lowering
        .lower(&evaluate(&headings(MAX_VIEW_NODES - 1)))
        .expect("lowers at the bound");
    assert_decodes_wrapped(&lowered);
    assert_eq!(
        lowering
            .lower(&evaluate(&headings(MAX_VIEW_NODES)))
            .map_err(|e| e.code()),
        Err(codes::TOO_LARGE)
    );
}

#[test]
fn the_deepest_tree_decodes_wrapped() {
    // MAX_VIEW_DEPTH - 1 lists, each with one item, around a button: the
    // deepest JSON a lowered tree makes.
    let button = json!({
        "kind": "element", "tag": "button",
        "props": { "onClick": { "event": "click", "action": "toggle",
                                "payload": { "id": lit(1) } } },
        "children": [text("Toggle")]
    });
    let view = (0..MAX_VIEW_DEPTH - 1).fold(button, |inner, level| {
        json!({
            "kind": "element", "tag": "ul",
            "props": { "data-view": lit("list"), "data-view-key": lit(format!("l{level}")) },
            "children": [{
                "kind": "element", "tag": "li",
                "props": { "data-view": lit("item"), "data-view-key": lit("i") },
                "children": [inner]
            }]
        })
    });
    let source = json!({
        "version": "1.0",
        "actions": [{ "name": "toggle", "steps": [] }],
        "view": view,
    });
    let document = Document::parse(
        &source.to_string(),
        &Limits {
            max_depth: 256,
            ..Limits::default()
        },
    )
    .expect("valid");
    let actions = allow();
    let lowered = Lowering::new(&actions)
        .lower(&evaluate(&document))
        .expect("lowers at the bound");
    assert_decodes_wrapped(&lowered);
}

/// A paragraph showing the state string `shown`.
fn showing(shown: &str) -> (Document, RenderContext) {
    let document = document_with(
        el(
            "p",
            json!({}),
            vec![json!({ "kind": "text", "value": { "expr": "state", "name": "s" } })],
        ),
        json!({ "s": { "type": "string", "initial": "" } }),
        &[],
    )
    .expect("valid");
    let mut state = document.initial_state();
    state.insert("s".into(), Value::String(shown.to_owned()));
    (
        document,
        RenderContext {
            state,
            ..RenderContext::default()
        },
    )
}

#[test]
fn a_tree_at_the_byte_bound_decodes_wrapped_and_one_byte_more_is_refused() {
    let actions = allow();
    let lowering = Lowering::new(&actions);
    let lower = |shown: &str| {
        let (document, ctx) = showing(shown);
        lowering.lower(&document.evaluate(&ctx).expect("evaluates"))
    };
    // A blank paragraph is markup, so measure the envelope around one byte.
    let envelope = encode(&lower("x").expect("lowers")).expect("encodes").len() - 1;
    let at = "x".repeat(MAX_VIEW_BYTES - envelope);
    let lowered = lower(&at).expect("lowers at the bound");
    assert_eq!(encode(&lowered).expect("encodes").len(), MAX_VIEW_BYTES);
    assert_decodes_wrapped(&lowered);

    let over = "x".repeat(MAX_VIEW_BYTES - envelope + 1);
    let err = lower(&over).expect_err("one byte over");
    assert_eq!(err.code(), codes::TOO_LARGE);
    assert!(
        err.diagnostics()[0].message.contains("bytes"),
        "{}",
        err.diagnostics()[0].message
    );
}

#[test]
fn escaping_counts_against_the_byte_bound() {
    // A control character is six bytes on the wire: `\u0001`.
    let actions = allow();
    let (document, ctx) = showing(&"\u{1}".repeat(MAX_VIEW_BYTES / 6 + 1));
    let err = Lowering::new(&actions)
        .lower(&document.evaluate(&ctx).expect("evaluates"))
        .expect_err("over once escaped");
    assert_eq!(err.code(), codes::TOO_LARGE);
}

#[test]
fn a_small_document_that_expands_past_the_byte_bound_is_refused() {
    // Under 5 KB of document: one component holding a 3 000-byte paragraph,
    // repeated 400 times by an `each`. It is about 1.2 MB as a view.
    let source = json!({
        "version": "1.0",
        "state": { "xs": { "type": "list", "initial": vec![0; 400] } },
        "components": { "Para": { "view": el("p", json!({}), vec![text(&"x".repeat(3000))]) } },
        "view": el("div", json!({ "data-view": "stack" }), vec![json!({
            "kind": "each", "items": { "expr": "state", "name": "xs" }, "as": "x",
            "body": { "kind": "component", "name": "Para" }
        })]),
    });
    let source = source.to_string();
    assert!(source.len() < 5000, "{}", source.len());
    let document = Document::parse(&source, &Limits::default()).expect("valid");
    let actions = allow();
    let err = Lowering::new(&actions)
        .require_portable()
        .lower(&evaluate(&document))
        .expect_err("too large on the wire");
    assert_eq!(err.code(), codes::TOO_LARGE);
}
