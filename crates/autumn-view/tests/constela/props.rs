//! Properties of the lowering over generated documents.
//!
//! The generator writes the kind of document a model writes, and the kind an
//! attacker writes: host markers with good and bad props, bindings to offered
//! and unoffered actions with any payload, ids, external links, islands and
//! nesting. Whatever comes back, an `Ok` keeps every guarantee in the
//! `autumn_view::constela` module docs.

use autumn_view::constela::{LowerError, Lowering};
#[cfg(feature = "html")]
use autumn_view::html::{HtmlOptions, render};
use autumn_view::wire::{Limits as WireLimits, decode_view, encode};
use autumn_view::{Action, View};
use autumn_web::constela::{EvaluatedUi, RenderContext};
use proptest::prelude::*;
use serde_json::{Value, json};

use crate::support::{Act, allow, document_with, evaluate, lit};

fn any_json() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        (0u32..20).prop_map(|n| json!(n)),
        any::<i64>().prop_map(|n| json!(n)),
        prop_oneof![Just("3"), Just("03"), Just("x"), Just("")].prop_map(|s| json!(s)),
    ];
    leaf.prop_recursive(3, 16, 4, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..3).prop_map(Value::Array),
            prop::collection::btree_map(
                prop_oneof![Just("id"), Just("x"), Just("Id"), Just("a b")],
                inner,
                0..3
            )
            .prop_map(|m| Value::Object(m.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())),
        ]
    })
}

fn text_node() -> impl Strategy<Value = Value> {
    prop_oneof![
        Just(" "),
        Just("\n"),
        Just("Tasks"),
        Just("<b>&\"'"),
        Just("\u{200B}"),
    ]
    .prop_map(|t| json!({ "kind": "text", "value": lit(t) }))
}

fn handler() -> impl Strategy<Value = Value> {
    (
        prop_oneof![Just("toggle"), Just("clear"), Just("remove")],
        prop_oneof![Just("click"), Just("click"), Just("input")],
        prop::option::of(any_json()),
        prop::option::of(Just(250u32)),
    )
        .prop_map(|(action, event, payload, debounce)| {
            let mut h = json!({ "event": event, "action": action });
            if let Some(payload) = payload {
                h["payload"] = lit(payload);
            }
            if let Some(ms) = debounce {
                h["debounce"] = json!(ms);
            }
            h
        })
}

fn props() -> impl Strategy<Value = Value> {
    (
        prop::option::of(prop_oneof![
            Just("stack"),
            Just("row"),
            Just("card"),
            Just("list"),
            Just("item"),
            Just("empty"),
            Just("summary"),
            Just("carousel"),
            Just("region"),
        ]),
        prop::option::of(prop_oneof![
            Just("a"),
            Just("b"),
            Just("Bad"),
            Just("tasks")
        ]),
        prop::option::of(prop_oneof![Just("lg"), Just("huge")]),
        prop::option::of(prop_oneof![Just("Title"), Just(" ")]),
        prop::option::of(prop_oneof![
            Just("muted"),
            Just("loud"),
            Just("destructive"),
            Just("ghost")
        ]),
        prop::option::of(prop_oneof![
            Just("/x"),
            Just("https://e.com/"),
            Just("#region-a")
        ]),
        prop::option::of(prop_oneof![
            Just("main"),
            Just("view-region-a"),
            Just("list-tasks")
        ]),
        any::<bool>(),
        any::<bool>(),
        prop::option::of(handler()),
    )
        .prop_map(
            |(marker, key, gap, title, tone, href, id, class, aria, on_click)| {
                let mut p = serde_json::Map::new();
                let mut put = |name: &str, value: Option<&str>| {
                    if let Some(value) = value {
                        p.insert(name.to_owned(), lit(value));
                    }
                };
                put("data-view", marker);
                put("data-view-key", key);
                put("data-view-gap", gap);
                put("data-view-title", title);
                put("data-view-body", title);
                put("data-view-tone", tone);
                put("data-view-variant", tone);
                put("href", href);
                put("id", id);
                put("class", class.then_some("c"));
                put("aria-label", aria.then_some("label"));
                if let Some(h) = on_click {
                    p.insert("onClick".to_owned(), h);
                }
                Value::Object(p)
            },
        )
}

fn node() -> impl Strategy<Value = Value> {
    text_node().prop_recursive(5, 48, 4, |inner| {
        prop_oneof![
            4 => (
                prop_oneof![
                    Just("div"), Just("div"), Just("section"), Just("p"), Just("h1"),
                    Just("h2"), Just("h4"), Just("span"), Just("a"), Just("button"),
                    Just("ul"), Just("li"),
                ],
                props(),
                prop::collection::vec(inner.clone(), 0..4),
            )
                .prop_map(|(tag, props, children)| {
                    json!({ "kind": "element", "tag": tag, "props": props, "children": children })
                }),
            2 => good_button(),
            1 => (prop_oneof![Just("stack"), Just("row"), Just("card")], prop::collection::vec(inner.clone(), 0..4))
                .prop_map(|(host, children)| {
                    json!({ "kind": "element", "tag": "div", "props": { "data-view": lit(host) }, "children": children })
                }),
            1 => (inner, prop_oneof![Just("a"), Just("b")]).prop_map(|(content, id)| {
                json!({ "kind": "island", "id": id, "content": content })
            }),
        ]
    })
}

/// A button a model would write: one click on an offered action, with the
/// payload that action takes, or one a little off.
fn good_button() -> impl Strategy<Value = Value> {
    (
        prop_oneof![
            (0u32..50).prop_map(|id| ("toggle", Some(json!({ "id": id })))),
            Just(("toggle", Some(json!({ "id": "07" })))),
            Just(("clear", None)),
            Just(("clear", Some(json!({})))),
        ],
        any::<bool>(),
        prop_oneof![Just("Go"), Just("<b>Go</b>"), Just(" ")],
    )
        .prop_map(|((action, payload), disabled, label)| {
            let mut handler = json!({ "event": "click", "action": action });
            if let Some(payload) = payload {
                handler["payload"] = lit(payload);
            }
            json!({
                "kind": "element", "tag": "button",
                "props": { "onClick": handler, "disabled": lit(disabled) },
                "children": [{ "kind": "text", "value": lit(label) }]
            })
        })
}

/// Evaluate a generated view, or `None` when Constela refuses it (a void
/// tag with children, two islands with one id, ...).
fn evaluated(view: Value) -> Option<EvaluatedUi> {
    let document = document_with(view, json!({}), &["toggle", "clear", "remove"]).ok()?;
    // No id prefix, so generated ids can reach the `view-` namespace.
    let ctx = RenderContext {
        state: document.initial_state(),
        id_prefix: String::new(),
        ..RenderContext::default()
    };
    document.evaluate(&ctx).ok()
}

fn lower(ui: &EvaluatedUi) -> Result<View, LowerError> {
    let actions = allow();
    Lowering::new(&actions)
        .host("summary", |host| {
            Ok(autumn_view::stack(
                autumn_view::Space::Sm,
                host.into_children(),
            ))
        })
        .expect("host")
        .lower(ui)
}

/// The event bindings in an evaluated tree: all of them, and those on an
/// element marked with the app host `summary`, which takes its bindings as
/// host actions.
fn bindings(ui: &EvaluatedUi) -> (usize, usize) {
    use autumn_web::constela::tree::Node;
    let (mut all, mut on_hosts) = (0, 0);
    let mut pending: Vec<&Node> = ui.body().iter().collect();
    while let Some(node) = pending.pop() {
        match node {
            Node::Element(element) => {
                all += element.events().len();
                if element.attribute("data-view") == Some("summary") {
                    on_hosts += element.events().len();
                }
                pending.extend(element.children());
            }
            Node::Island(island) => pending.extend(island.children()),
            _ => {}
        }
    }
    (all, on_hosts)
}

fn every(view: &View, mut test: impl FnMut(&View) -> bool) -> bool {
    let mut ok = true;
    view.walk(&mut |node| ok &= test(node));
    ok
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, ..ProptestConfig::default() })]

    #[test]
    fn prop_lowering_never_panics(view in node()) {
        if let Some(ui) = evaluated(view) {
            match lower(&ui) {
                Ok(_) => {}
                Err(err) => {
                    prop_assert!(!err.diagnostics().is_empty());
                    prop_assert!(err.code().starts_with("view."), "{}", err);
                }
            }
        }
    }

    #[test]
    fn prop_ok_views_pass_check(view in node()) {
        if let Some(Ok(lowered)) = evaluated(view).map(|ui| lower(&ui)) {
            prop_assert_eq!(lowered.check(), Ok(()));
            let no_region = every(&lowered, |node| !matches!(node, View::Region { .. }));
            prop_assert!(no_region);
        }
    }

    #[test]
    fn prop_every_button_action_is_offered_and_round_trips(view in node()) {
        if let Some(Ok(lowered)) = evaluated(view).map(|ui| lower(&ui)) {
            let actions = allow();
            let held = every(&lowered, |node| match node {
                View::Button { action, .. } => {
                    actions.permits(action)
                        && Act::from_ref(action).is_ok_and(|typed| typed.to_ref() == *action)
                }
                _ => true,
            });
            prop_assert!(held);
        }
    }

    #[test]
    fn prop_every_binding_lowers_to_a_button_or_a_host_action(view in node()) {
        // A binding that lowers to neither would be dropped: the element
        // keeps its look and loses what it did. So on an `Ok` every binding
        // is accounted for.
        if let Some(ui) = evaluated(view)
            && let Ok(lowered) = lower(&ui)
        {
            let (all, on_hosts) = bindings(&ui);
            let mut buttons = 0;
            lowered.walk(&mut |node| {
                if matches!(node, View::Button { .. }) {
                    buttons += 1;
                }
            });
            prop_assert_eq!(buttons + on_hosts, all);
        }
    }

    #[test]
    fn prop_no_raw_contains_a_constela_binding_attribute(view in node()) {
        if let Some(Ok(lowered)) = evaluated(view).map(|ui| lower(&ui)) {
            let held = every(&lowered, |node| match node {
                View::Raw { html } => !html.contains("data-constela-on-")
                    && !html.contains("data-constela-payload-")
                    && !html.contains(" data-view=\""),
                _ => true,
            });
            prop_assert!(held);
        }
    }

    #[test]
    fn prop_every_raw_is_a_substring_of_the_documents_own_render(view in node()) {
        if let Some(ui) = evaluated(view)
            && let Ok(lowered) = lower(&ui)
        {
                let rendered = ui.to_rendered().body.0;
                let held = every(&lowered, |node| match node {
                    View::Raw { html } => rendered.contains(html.as_str()),
                    _ => true,
                });
                prop_assert!(held);
        }
    }

    #[test]
    fn prop_ok_views_decode_under_default_wire_limits(view in node()) {
        if let Some(Ok(lowered)) = evaluated(view).map(|ui| lower(&ui)) {
            let json = encode(&lowered).expect("encodes");
            let decoded = decode_view(&json, &WireLimits::default());
            prop_assert!(decoded.is_ok(), "{:?}", decoded.err());
            prop_assert_eq!(decoded.ok(), Some(lowered));
        }
    }

    #[cfg(feature = "html")]
    #[test]
    fn prop_lowered_html_has_no_constela_on_attributes(view in node()) {
        if let Some(Ok(lowered)) = evaluated(view).map(|ui| lower(&ui)) {
            let html = render(&lowered, &HtmlOptions::default()).expect("renders").into_string();
            prop_assert!(!html.contains("data-constela-on-"), "{}", html);
            prop_assert!(!html.contains("hx-on"), "{}", html);
        }
    }
}

/// The deepest tree the lowering allows still decodes on the wire: the
/// depth bound is set by the deepest JSON a view level and a button make.
#[test]
fn the_deepest_lowered_tree_fits_the_wire_depth_bound() {
    let depth = autumn_view::constela::MAX_VIEW_DEPTH;
    // depth - 1 lists, each with one item, around a button.
    let button = json!({
        "kind": "element", "tag": "button",
        "props": { "onClick": { "event": "click", "action": "toggle",
                                "payload": { "id": { "expr": "lit", "value": 1 } } } },
        "children": [{ "kind": "text", "value": lit("Toggle") }]
    });
    let view = (0..depth - 1).fold(button, |inner, level| {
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
    let document = autumn_web::constela::Document::parse(
        &source.to_string(),
        &autumn_web::constela::Limits {
            max_depth: 256,
            ..Default::default()
        },
    )
    .expect("valid");
    let lowered = lower(&evaluate(&document)).expect("lowers at the bound");
    let json = encode(&lowered).expect("encodes");
    assert!(decode_view(&json, &WireLimits::default()).is_ok());
}

/// The properties above hold vacuously if the generator never reaches an
/// `Ok` with a button or a `Raw` in it. Sample it and check it does, and
/// that it reaches the main refusals too.
#[test]
fn the_generator_reaches_buttons_raw_and_refusals() {
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;
    use std::collections::BTreeSet;

    let mut runner = TestRunner::deterministic();
    let strategy = node();
    let (mut buttons, mut raws, mut oks) = (0, 0, 0);
    let mut codes = BTreeSet::new();
    for _ in 0..2000 {
        let view = strategy.new_tree(&mut runner).expect("tree").current();
        let Some(ui) = evaluated(view) else { continue };
        match lower(&ui) {
            Ok(lowered) => {
                oks += 1;
                lowered.walk(&mut |node| match node {
                    View::Button { .. } => buttons += 1,
                    View::Raw { .. } => raws += 1,
                    _ => {}
                });
            }
            Err(err) => {
                codes.insert(err.code());
            }
        }
    }
    assert!(
        oks > 200 && buttons > 20 && raws > 20,
        "{oks} ok, {buttons} buttons, {raws} raw"
    );
    for code in [
        autumn_view::constela::codes::ACTION_NOT_ALLOWED,
        autumn_view::constela::codes::PAYLOAD,
        autumn_view::constela::codes::ACTION_DECODE,
        autumn_view::constela::codes::BINDING_UNLOWERED,
        autumn_view::constela::codes::HOST_UNKNOWN,
        autumn_view::constela::codes::HOST_PROP,
        autumn_view::constela::codes::ID_NAMESPACE,
    ] {
        assert!(codes.contains(code), "never reached {code}: {codes:?}");
    }
}
