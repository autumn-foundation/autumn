//! End-to-end tests for the Constela pipeline: parse → validate → render, plus
//! the server-side action interpreter.
//!
//! These are the regression lock on the guarantee documented in
//! `docs/guide/constela.md` and `autumn_constela::policy`: a document
//! written by a language model — that is, by an attacker, until proven
//! otherwise — cannot reach the page as script, cannot reach it as a
//! `javascript:` URL, cannot collide with the host page's element ids, and
//! cannot make the renderer do unbounded work.
//!
//! The payload corpus below is deliberately adversarial, in the same spirit as
//! autumn-web's `tests/integration/rich_text.rs`. Widening `ALLOWED_TAGS`, `ALLOWED_ATTRS` or
//! `ALLOWED_URL_SCHEMES` without re-deriving these expectations should fail
//! loudly here.

use autumn_constela::{
    ConstelaError, Document, Effect, Limits, MAX_DIAGNOSTIC_FIELD_BYTES, MAX_DIAGNOSTICS,
    RenderContext, RenderLimits, RouteValues, codes, tree::Node,
};
use serde_json::{Map, Value, json};

/// Parse and validate, or panic with the diagnostics.
fn document(source: &str) -> Document {
    match Document::parse(source, &Limits::default()) {
        Ok(document) => document,
        Err(err) => panic!("expected a valid document, got:\n{err}"),
    }
}

/// Parse, validate and render against the document's own initial state.
fn render(source: &str) -> String {
    let document = document(source);
    let ctx = RenderContext {
        state: document.initial_state(),
        ..RenderContext::default()
    };
    document.render(&ctx).expect("renders").body.into_string()
}

/// The diagnostic codes a document produces, or an empty list if it is valid.
fn codes_of(source: &str) -> Vec<&'static str> {
    match Document::parse(source, &Limits::default()) {
        Ok(_) => Vec::new(),
        Err(err) => err.diagnostics().iter().map(|d| d.code).collect(),
    }
}

/// Wrap a view in the smallest document that carries it.
fn view(view: &str) -> String {
    format!(r#"{{"version":"1.0","view":{view}}}"#)
}

// ---------------------------------------------------------------------------
// The safety corpus
// ---------------------------------------------------------------------------

/// Tag-open markers that must never appear as live markup in rendered output.
/// A payload surviving as escaped text (`&lt;script&gt;`) is inert and does not
/// match these — which is exactly the distinction being asserted.
const FORBIDDEN_MARKUP: &[&str] = &[
    "<script",
    "<style",
    "<iframe",
    "<object",
    "<embed",
    "<base",
    "<link",
    "<meta",
    "<svg",
    "<math",
    "<template",
    "<noscript",
    "javascript:",
    "vbscript:",
    "data:text/html",
];

#[test]
fn script_bearing_tags_are_rejected_at_validation() {
    for tag in [
        "script", "style", "iframe", "object", "embed", "base", "link", "meta", "svg", "math",
        "template", "noscript", "html", "head", "body", "title", "frameset",
    ] {
        let codes = codes_of(&view(&format!(r#"{{"kind":"element","tag":"{tag}"}}"#)));
        assert!(
            codes.contains(&codes::TAG_NOT_ALLOWED),
            "<{tag}> must be rejected, got {codes:?}"
        );
    }
}

#[test]
fn event_handler_attributes_are_rejected_at_validation() {
    for attr in [
        "onclick",
        "onerror",
        "onload",
        "onmouseover",
        "onfocus",
        "onanimationstart",
        "ontoggle",
        "onbeforetoggle",
    ] {
        let codes = codes_of(&view(&format!(
            r#"{{"kind":"element","tag":"div","props":{{"{attr}":{{"expr":"lit","value":"alert(1)"}}}}}}"#
        )));
        assert!(
            codes.contains(&codes::ATTR_NOT_ALLOWED),
            "{attr} must be rejected, got {codes:?}"
        );
    }
}

#[test]
fn dangerous_url_schemes_are_rejected_at_validation() {
    for url in [
        "javascript:alert(1)",
        "JaVaScRiPt:alert(1)",
        "java\\tscript:alert(1)",
        "  javascript:alert(1)",
        "vbscript:msgbox(1)",
        "data:text/html;base64,PHNjcmlwdD5hbGVydCgxKTwvc2NyaXB0Pg==",
        "file:///etc/passwd",
    ] {
        for attr in ["href", "src", "action", "formaction", "poster", "cite"] {
            let source = view(&format!(
                r#"{{"kind":"element","tag":"a","props":{{"{attr}":{{"expr":"lit","value":"{url}"}}}}}}"#
            ));
            let codes = codes_of(&source);
            assert!(
                codes.contains(&codes::URL_SCHEME),
                "{attr}={url:?} must be rejected, got {codes:?}"
            );
        }
    }
}

#[test]
fn a_url_assembled_at_runtime_is_still_scheme_checked() {
    // Validation can only judge a literal. This one is built out of state, so
    // the render-time check is the only thing standing between the document
    // and a `javascript:` href — which is why that check exists.
    let source = r#"{
        "version":"1.0",
        "state":{"scheme":{"type":"string","initial":"javascript:"}},
        "view":{"kind":"element","tag":"a","props":{"href":{
            "expr":"concat","items":[{"expr":"state","name":"scheme"},{"expr":"lit","value":"alert(1)"}]}}}
    }"#;
    let document = document(source);
    let ctx = RenderContext {
        state: document.initial_state(),
        ..RenderContext::default()
    };
    let err = document.render(&ctx).expect_err("computed javascript: URL");
    assert_eq!(err.diagnostics()[0].code, codes::URL_SCHEME);
}

#[test]
fn text_and_attribute_values_are_escaped() {
    // Carried through JSON, so it reaches the renderer as the eight characters
    // `<script>` rather than as anything the parser had a chance to reject.
    let payload = "<script>alert(1)</script>";
    let rendered = render(&format!(
        r#"{{"version":"1.0","state":{{"evil":{{"type":"string","initial":"{payload}"}}}},
            "view":{{"kind":"element","tag":"div","props":{{"title":{{"expr":"state","name":"evil"}}}},
                     "children":[{{"kind":"text","value":{{"expr":"state","name":"evil"}}}}]}}}}"#
    ));

    for marker in FORBIDDEN_MARKUP {
        assert!(
            !rendered.contains(marker),
            "{marker} survived as live markup in {rendered}"
        );
    }
    assert!(rendered.contains("&lt;script&gt;"), "{rendered}");
    assert!(rendered.contains(r#"title="&lt;script&gt;"#), "{rendered}");
}

#[test]
fn an_attribute_value_cannot_break_out_of_its_quotes() {
    let rendered = render(
        r#"{"version":"1.0",
            "state":{"breakout":{"type":"string","initial":"\" onload=\"alert(1)"}},
            "view":{"kind":"element","tag":"div","props":{"title":{"expr":"state","name":"breakout"}}}}"#,
    );
    assert_eq!(
        rendered,
        r#"<div title="&quot; onload=&quot;alert(1)"></div>"#
    );
}

#[test]
fn a_code_block_language_cannot_inject_an_attribute() {
    let rendered = render(
        r#"{"version":"1.0","view":{"kind":"code",
            "language":{"expr":"lit","value":"rust\" onload=\"alert(1)"},
            "content":{"expr":"lit","value":"<b>hi</b>"}}}"#,
    );
    assert_eq!(
        rendered,
        r#"<pre><code class="language-rustonloadalert1"><b>hi</b></code></pre>"#
            .replace("<b>hi</b>", "&lt;b&gt;hi&lt;/b&gt;")
    );
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

#[test]
fn ids_are_prefixed_so_a_document_cannot_clobber_the_host_page() {
    let rendered = render(
        r#"{"version":"1.0","view":{"kind":"element","tag":"div","children":[
            {"kind":"element","tag":"label","props":{
                "for":{"expr":"lit","value":"login"}}},
            {"kind":"element","tag":"input","props":{
                "id":{"expr":"lit","value":"login"},
                "aria-describedby":{"expr":"lit","value":"hint one"}}}]}}"#,
    );
    assert!(rendered.contains(r#"for="c-login""#), "{rendered}");
    assert!(rendered.contains(r#"id="c-login""#), "{rendered}");
    assert!(
        rendered.contains(r#"aria-describedby="c-hint c-one""#),
        "{rendered}"
    );
    // The unprefixed id the host page might own must not appear at all.
    assert!(!rendered.contains(r#"id="login""#), "{rendered}");
}

#[test]
fn the_id_prefix_is_configurable_for_pages_embedding_several_documents() {
    let document = document(
        r#"{"version":"1.0","view":{"kind":"element","tag":"div","props":{
            "id":{"expr":"lit","value":"root"}}}}"#,
    );
    let ctx = RenderContext {
        state: document.initial_state(),
        id_prefix: "panel-2-".to_string(),
        ..RenderContext::default()
    };
    assert_eq!(
        document.render(&ctx).expect("renders").body.into_string(),
        r#"<div id="panel-2-root"></div>"#
    );
}

#[test]
fn blank_targets_are_hardened_against_reverse_tabnabbing() {
    let rendered = render(
        r#"{"version":"1.0","view":{"kind":"element","tag":"a","props":{
            "href":{"expr":"lit","value":"https://example.com"},
            "target":{"expr":"lit","value":"_blank"}}}}"#,
    );
    assert!(
        rendered.contains(r#"rel="noopener noreferrer""#),
        "{rendered}"
    );
}

#[test]
fn boolean_props_render_as_bare_attributes_and_false_removes_them() {
    let rendered = render(
        r#"{"version":"1.0","view":{"kind":"element","tag":"input","props":{
            "disabled":{"expr":"lit","value":true},
            "readonly":{"expr":"lit","value":false},
            "name":{"expr":"lit","value":"email"}}}}"#,
    );
    assert!(rendered.contains(" disabled"), "{rendered}");
    assert!(!rendered.contains("readonly"), "{rendered}");
    assert!(rendered.contains(r#"name="email""#), "{rendered}");
}

#[test]
fn void_elements_render_without_a_closing_tag() {
    assert_eq!(render(&view(r#"{"kind":"element","tag":"br"}"#)), "<br>");
}

#[test]
fn jsx_flavoured_prop_names_are_accepted() {
    // A model trained on JSX writes `className`; rejecting it would be a
    // diagnostic about spelling rather than about safety.
    let rendered = render(
        r#"{"version":"1.0","view":{"kind":"element","tag":"div","props":{
            "className":{"expr":"lit","value":"card"}}}}"#,
    );
    assert_eq!(rendered, r#"<div class="card"></div>"#);
}

#[test]
fn conditionals_and_loops_render() {
    let rendered = render(
        r#"{"version":"1.0",
            "state":{"items":{"type":"list","initial":["a","b"]},
                     "show":{"type":"boolean","initial":true}},
            "view":{"kind":"if","condition":{"expr":"state","name":"show"},
                "then":{"kind":"element","tag":"ul","children":[
                  {"kind":"each","items":{"expr":"state","name":"items"},"as":"item","index":"i",
                   "body":{"kind":"element","tag":"li","children":[
                     {"kind":"text","value":{"expr":"concat","items":[
                        {"expr":"var","name":"i"},{"expr":"lit","value":":"},{"expr":"var","name":"item"}]}}]}}]},
                "else":{"kind":"element","tag":"p"}}}"#,
    );
    assert_eq!(rendered, "<ul><li>0:a</li><li>1:b</li></ul>");
}

#[test]
fn components_receive_params_and_render_their_slot_children() {
    let rendered = render(
        r#"{"version":"1.0",
            "components":{"Card":{"params":{"title":{"type":"string"}},
              "view":{"kind":"element","tag":"section","children":[
                {"kind":"element","tag":"h2","children":[
                  {"kind":"text","value":{"expr":"param","name":"title"}}]},
                {"kind":"slot"}]}}},
            "view":{"kind":"component","name":"Card",
              "props":{"title":{"expr":"lit","value":"Hello"}},
              "children":[{"kind":"text","value":{"expr":"lit","value":"body"}}]}}"#,
    );
    assert_eq!(rendered, "<section><h2>Hello</h2>body</section>");
}

#[test]
fn slot_children_are_evaluated_in_the_callers_scope_not_the_components() {
    // The `var` in the slot content reads the loop the *invocation* sits in.
    // A component body cannot see that loop, so getting this wrong renders
    // empty rather than loudly failing — hence the explicit test.
    let rendered = render(
        r#"{"version":"1.0",
            "state":{"rows":{"type":"list","initial":["x","y"]}},
            "components":{"Wrap":{"view":{"kind":"element","tag":"b","children":[{"kind":"slot"}]}}},
            "view":{"kind":"each","items":{"expr":"state","name":"rows"},"as":"row",
              "body":{"kind":"component","name":"Wrap","children":[
                {"kind":"text","value":{"expr":"var","name":"row"}}]}}}"#,
    );
    assert_eq!(rendered, "<b>x</b><b>y</b>");
}

#[test]
fn portals_are_collected_rather_than_spliced_into_the_body() {
    let document = document(
        r#"{"version":"1.0","view":{"kind":"element","tag":"div","children":[
            {"kind":"text","value":{"expr":"lit","value":"body"}},
            {"kind":"portal","target":"head","children":[
              {"kind":"element","tag":"p","children":[
                {"kind":"text","value":{"expr":"lit","value":"in head"}}]}]}]}}"#,
    );
    let ctx = RenderContext {
        state: document.initial_state(),
        ..RenderContext::default()
    };
    let ui = document.render(&ctx).expect("renders");
    assert_eq!(ui.body.clone().into_string(), "<div>body</div>");
    assert_eq!(ui.portals.len(), 1);
    assert_eq!(
        ui.portals_for("head")[0].content.clone().into_string(),
        "<p>in head</p>"
    );
    assert!(ui.portals_for("body").is_empty());
}

#[test]
fn route_expressions_read_the_supplied_route_values() {
    let document = document(
        r#"{"version":"1.0",
            "route":{"title":{"expr":"concat","items":[
              {"expr":"lit","value":"Post "},{"expr":"route","name":"id"}]},
              "meta":{"description":{"expr":"route","name":"q","source":"query"}}},
            "view":{"kind":"text","value":{"expr":"route","name":"missing","source":"query"}}}"#,
    );
    let mut route = RouteValues {
        path: "/posts/7".to_string(),
        ..RouteValues::default()
    };
    route.params.insert("id".into(), "7".into());
    route.query.insert("q".into(), "hello".into());

    let ctx = RenderContext {
        state: document.initial_state(),
        route,
        ..RenderContext::default()
    };
    let ui = document.render(&ctx).expect("renders");
    assert_eq!(ui.title.as_deref(), Some("Post 7"));
    assert_eq!(ui.meta["description"], "hello");
    // An absent query parameter renders as nothing, not as "null".
    assert_eq!(ui.body.into_string(), "");
}

#[test]
fn event_bindings_render_as_data_attributes_for_the_host_to_wire() {
    let rendered = render(
        r#"{"version":"1.0",
            "state":{"count":{"type":"number","initial":0}},
            "actions":[{"name":"add","steps":[
              {"do":"update","target":"count","operation":"increment"}]}],
            "view":{"kind":"element","tag":"button","props":{
              "onClick":{"event":"click","action":"add","debounce":250,
                         "payload":{"by":{"expr":"lit","value":2}}}}}}"#,
    );
    assert!(
        rendered.contains(r#"data-constela-on-click="add""#),
        "{rendered}"
    );
    assert!(
        rendered.contains(r#"data-constela-payload-click="{&quot;by&quot;:2}""#),
        "{rendered}"
    );
    assert!(
        rendered.contains(r#"data-constela-debounce-click="250""#),
        "{rendered}"
    );
}

// ---------------------------------------------------------------------------
// Limits
// ---------------------------------------------------------------------------

#[test]
fn a_loop_over_a_large_runtime_list_is_bounded() {
    let document = document(
        r#"{"version":"1.0",
            "state":{"items":{"type":"list","initial":[]}},
            "view":{"kind":"each","items":{"expr":"state","name":"items"},"as":"i",
              "body":{"kind":"element","tag":"li"}}}"#,
    );
    let mut state = document.initial_state();
    state.insert("items".into(), Value::Array(vec![json!(1); 10_000]));

    let ctx = RenderContext {
        state,
        limits: RenderLimits {
            max_each_items: 100,
            ..RenderLimits::default()
        },
        ..RenderContext::default()
    };
    let err = document.render(&ctx).expect_err("over the each limit");
    assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
}

#[test]
fn parse_limits_reject_an_oversized_document() {
    let limits = Limits {
        max_bytes: 32,
        ..Limits::default()
    };
    let err = Document::parse(&view(r#"{"kind":"element","tag":"div"}"#), &limits)
        .expect_err("over the byte limit");
    assert!(matches!(err, ConstelaError::Limit(_)));
}

// ---------------------------------------------------------------------------
// Diagnostics
// ---------------------------------------------------------------------------

#[test]
fn every_fault_is_reported_at_once_with_a_path_into_the_document() {
    let err = Document::parse(
        r#"{"version":"1.0","view":{"kind":"element","tag":"div","children":[
            {"kind":"element","tag":"iframe"},
            {"kind":"element","tag":"a","props":{"href":{"expr":"lit","value":"javascript:x"}}},
            {"kind":"text","value":{"expr":"state","name":"nope"}}]}}"#,
        &Limits::default(),
    )
    .expect_err("three faults");

    let report = err.to_json();
    let entries = report.as_array().expect("array");
    assert_eq!(entries.len(), 3, "{report:#}");

    let paths: Vec<&str> = entries
        .iter()
        .map(|entry| entry["path"].as_str().expect("path"))
        .collect();
    assert_eq!(
        paths,
        vec![
            "view.children[0]",
            "view.children[1].props.href",
            "view.children[2].value"
        ]
    );
    let codes: Vec<&str> = entries
        .iter()
        .map(|entry| entry["code"].as_str().expect("code"))
        .collect();
    assert_eq!(
        codes,
        vec![
            codes::TAG_NOT_ALLOWED,
            codes::URL_SCHEME,
            codes::UNKNOWN_REF
        ]
    );
}

#[test]
fn an_unsupported_expression_form_names_the_supported_ones() {
    let err = Document::parse(
        &view(r#"{"kind":"text","value":{"expr":"call","method":"map"}}"#),
        &Limits::default(),
    )
    .expect_err("`call` is not in the supported subset");
    assert!(matches!(err, ConstelaError::Syntax(_)));
    let message = &err.diagnostics()[0].message;
    assert!(message.contains("call"), "{message}");
    assert!(message.contains("concat"), "{message}");
}

// ---------------------------------------------------------------------------
// The server-side action interpreter
// ---------------------------------------------------------------------------

/// The counter from the Constela README, as an Autumn app would serve it.
const COUNTER: &str = r#"{
    "version": "1.0",
    "state": { "count": { "type": "number", "initial": 0 } },
    "actions": [
      { "name": "increment", "steps": [{ "do": "update", "target": "count", "operation": "increment" }] },
      { "name": "decrement", "steps": [{ "do": "update", "target": "count", "operation": "decrement" }] }
    ],
    "view": {
      "kind": "element", "tag": "div",
      "children": [
        { "kind": "text", "value": { "expr": "lit", "value": "Count: " } },
        { "kind": "text", "value": { "expr": "state", "name": "count" } },
        { "kind": "element", "tag": "button",
          "props": { "onClick": { "event": "click", "action": "increment" } },
          "children": [{ "kind": "text", "value": { "expr": "lit", "value": "+" } }] }
      ]
    }
  }"#;

#[test]
fn dispatch_and_rerender_is_a_working_interaction_loop() {
    let document = document(COUNTER);
    let mut state = document.initial_state();

    let render_now = |state: &Map<String, Value>| {
        let ctx = RenderContext {
            state: state.clone(),
            ..RenderContext::default()
        };
        document.render(&ctx).expect("renders").body.into_string()
    };

    assert!(render_now(&state).contains("Count: 0"));

    for expected in 1..=3 {
        let outcome = document
            .dispatch("increment", &mut state, &Map::new())
            .expect("dispatches");
        assert!(outcome.is_pure(), "{outcome:?}");
        assert_eq!(state["count"], json!(expected));
        assert!(render_now(&state).contains(&format!("Count: {expected}")));
    }

    document
        .dispatch("decrement", &mut state, &Map::new())
        .expect("dispatches");
    assert_eq!(state["count"], json!(2));
}

#[test]
fn a_payload_is_in_scope_for_the_actions_expressions() {
    let document = document(
        r#"{"version":"1.0",
            "state":{"query":{"type":"string","initial":""}},
            "actions":[{"name":"search","steps":[
              {"do":"set","target":"query","value":{"expr":"var","name":"value"}}]}],
            "view":{"kind":"element","tag":"input"}}"#,
    );
    let mut state = document.initial_state();
    let mut payload = Map::new();
    payload.insert("value".into(), json!("autumn"));

    document
        .dispatch("search", &mut state, &payload)
        .expect("dispatches");
    assert_eq!(state["query"], json!("autumn"));
}

#[test]
fn browser_side_steps_are_reported_rather_than_performed() {
    let document = document(
        r#"{"version":"1.0",
            "state":{"data":{"type":"object","initial":{}},
                     "loaded":{"type":"boolean","initial":false}},
            "actions":[{"name":"load","steps":[
              {"do":"fetch","url":{"expr":"lit","value":"https://example.com/api"},
               "method":"POST","result":"res",
               "onSuccess":[{"do":"set","target":"loaded","value":{"expr":"lit","value":true}}]}]}],
            "view":{"kind":"element","tag":"div"}}"#,
    );
    let mut state = document.initial_state();
    let outcome = document
        .dispatch("load", &mut state, &Map::new())
        .expect("dispatches");

    assert_eq!(outcome.effects.len(), 1);
    match &outcome.effects[0] {
        Effect::Fetch { url, result, .. } => {
            assert_eq!(url, "https://example.com/api");
            assert_eq!(result.as_deref(), Some("res"));
        }
        other => panic!("expected a fetch effect, got {other:?}"),
    }
    // The server did not make the request, so it must not have guessed which
    // branch the browser would have taken.
    assert_eq!(state["loaded"], json!(false));
}

#[test]
fn a_conditional_step_runs_only_the_branch_it_selects() {
    let document = document(
        r#"{"version":"1.0",
            "state":{"n":{"type":"number","initial":10},
                     "label":{"type":"string","initial":""}},
            "actions":[{"name":"classify","steps":[
              {"do":"if","condition":{"expr":"bin","op":">","left":{"expr":"state","name":"n"},
                                      "right":{"expr":"lit","value":5}},
               "then":[{"do":"set","target":"label","value":{"expr":"lit","value":"big"}}],
               "else":[{"do":"set","target":"label","value":{"expr":"lit","value":"small"}}]}]}],
            "view":{"kind":"element","tag":"div"}}"#,
    );
    let mut state = document.initial_state();
    document
        .dispatch("classify", &mut state, &Map::new())
        .expect("dispatches");
    assert_eq!(state["label"], json!("big"));

    state.insert("n".into(), json!(1));
    document
        .dispatch("classify", &mut state, &Map::new())
        .expect("dispatches");
    assert_eq!(state["label"], json!("small"));
}

#[test]
fn dispatching_an_undeclared_action_is_an_error_not_a_silent_no_op() {
    let document = document(COUNTER);
    let mut state = document.initial_state();
    let err = document
        .dispatch("drop_tables", &mut state, &Map::new())
        .expect_err("no such action");
    assert_eq!(err.diagnostics()[0].code, codes::UNKNOWN_REF);
}

#[test]
fn a_navigate_step_cannot_smuggle_a_javascript_url_through_state() {
    let document = document(
        r#"{"version":"1.0",
            "state":{"target":{"type":"string","initial":"/safe"}},
            "actions":[{"name":"go","steps":[
              {"do":"navigate","url":{"expr":"state","name":"target"}}]}],
            "view":{"kind":"element","tag":"div"}}"#,
    );
    let mut state = document.initial_state();
    document
        .dispatch("go", &mut state, &Map::new())
        .expect("a relative URL is fine");

    state.insert("target".into(), json!("javascript:alert(1)"));
    let err = document
        .dispatch("go", &mut state, &Map::new())
        .expect_err("computed javascript: URL");
    assert_eq!(err.diagnostics()[0].code, codes::URL_SCHEME);
}

// ---------------------------------------------------------------------------
// The `markdown` node kind, which needs this crate's `markdown` feature
// ---------------------------------------------------------------------------
//
// The JSON below uses `r##"..."##`: a Markdown heading is `"# ` inside a JSON
// string, and `"#` would close a single-hash raw string.

/// A `markdown` node with the feature off must fail *validation*, not render
/// nothing. Silently dropping content because of a build flag is the failure
/// mode this diagnostic exists to prevent.
#[cfg(not(feature = "markdown"))]
#[test]
fn a_markdown_node_without_the_feature_is_a_diagnostic_not_silence() {
    let codes = codes_of(&view(
        r##"{"kind":"markdown","content":{"expr":"lit","value":"# hi"}}"##,
    ));
    assert!(codes.contains(&codes::FEATURE_REQUIRED), "{codes:?}");
}

#[cfg(feature = "markdown")]
#[test]
fn a_markdown_node_renders_through_the_user_content_sanitizer() {
    let rendered = render(&view(
        r##"{"kind":"markdown","content":{"expr":"lit","value":"# Title\n\nSome **bold** text."}}"##,
    ));
    assert!(rendered.contains("<h1"), "{rendered}");
    assert!(rendered.contains("<strong>bold</strong>"), "{rendered}");
}

/// The source fits the output limit, but its HTML does not. The render fails
/// with a limit diagnostic. The early stop itself is tested in
/// autumn-rich-text.
#[cfg(feature = "markdown")]
#[test]
fn a_markdown_node_whose_html_is_over_the_output_limit_is_refused() {
    let source = "*a* ".repeat(500);
    let document = document(&view(&format!(
        r#"{{"kind":"markdown","content":{{"expr":"lit","value":"{source}"}}}}"#
    )));
    let ctx = RenderContext {
        state: document.initial_state(),
        limits: RenderLimits {
            max_output_bytes: 4096,
            ..RenderLimits::default()
        },
        ..RenderContext::default()
    };
    let err = document.render(&ctx).expect_err("HTML is over the limit");
    assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
}

/// The whole reason the `markdown` node routes through
/// autumn-rich-text's sanitizer rather than a plain Markdown renderer: its
/// source is a document a model wrote, so raw HTML in it must not survive.
#[cfg(feature = "markdown")]
#[test]
fn markdown_content_cannot_smuggle_raw_html_through() {
    let payload = concat!(
        "<script>alert(1)</script>\\n\\n",
        "<img src=x onerror=alert(1)>\\n\\n",
        "[click](javascript:alert(1))"
    );
    let rendered = render(&view(&format!(
        r#"{{"kind":"markdown","content":{{"expr":"lit","value":"{payload}"}}}}"#
    )));
    for marker in FORBIDDEN_MARKUP {
        assert!(
            !rendered.contains(marker),
            "{marker} survived as live markup in {rendered}"
        );
    }
    // The payloads survive as *escaped text*, which is the distinction that
    // matters: `&lt;img ... onerror=...&gt;` is characters on the page, not an
    // element with a handler. Asserting they are present, rather than merely
    // that the tag markers are absent, is what proves the content was escaped
    // rather than silently dropped.
    assert!(rendered.contains("&lt;script&gt;"), "{rendered}");
    assert!(rendered.contains("&lt;img src=x onerror="), "{rendered}");
    // The `javascript:` link was degraded to its own text, destination gone.
    assert!(rendered.contains("<p>click</p>"), "{rendered}");
}

/// A prop *shaped like* an event handler is a binding, whatever it is named —
/// so a document naming one `onclick` must still not produce an `onclick`
/// attribute. The allowlist check only sees attribute-valued props, which is
/// exactly why this path needs its own assertion.
#[test]
fn a_handler_named_onclick_still_renders_only_as_a_data_attribute() {
    let rendered = render(
        r#"{"version":"1.0",
            "state":{"n":{"type":"number","initial":0}},
            "actions":[{"name":"bump","steps":[
              {"do":"update","target":"n","operation":"increment"}]}],
            "view":{"kind":"element","tag":"button","props":{
              "onclick":{"event":"click","action":"bump"}}}}"#,
    );
    assert_eq!(
        rendered,
        r#"<button data-constela-on-click="bump"></button>"#
    );
}

#[test]
fn a_document_cannot_forge_the_renderers_own_data_attributes() {
    let codes = codes_of(&view(
        r#"{"kind":"element","tag":"div","props":{
            "data-constela-on-click":{"expr":"lit","value":"forged"}}}"#,
    ));
    assert!(codes.contains(&codes::ATTR_NOT_ALLOWED), "{codes:?}");
}

/// A document's `data-*` attribute must not be one that a script on the host
/// page treats as an instruction.
///
/// The guide's interaction loop swaps the rendered document into an htmx page.
/// htmx reads every `hx-*` attribute under a `data-` prefix too, and it
/// processes swapped-in content, so `data-hx-post` + `data-hx-trigger="load"`
/// would send a POST to any route of the app as the viewer, on render, with
/// the CSRF header `autumn-htmx-csrf.js` adds to every htmx request. A
/// `data-hx-on-*` attribute runs script, and the sse extension connects to a
/// `data-sse-connect` URL. `data-autumn-*` and `data-webmcp-*` are read by
/// Autumn's own scripts: `data-autumn-csrf` asks `autumn-csrf.js` to write
/// the CSRF token into the input, inside a form the document chose the
/// action of.
#[test]
fn a_document_cannot_write_attributes_the_host_pages_scripts_act_on() {
    for attr in [
        "data-hx-post",
        "data-hx-get",
        "data-hx-trigger",
        "data-hx-on-click",
        "data-hx-on--load",
        "data-hx-vals",
        "data-hx-headers",
        "DATA-HX-POST",
        "data-sse-connect",
        "data-ws-connect",
        "data-autumn-csrf",
        "data-autumn-upload-url",
        "data-webmcp-tool",
    ] {
        let codes = codes_of(&view(&format!(
            r#"{{"kind":"element","tag":"div","props":{{"{attr}":{{"expr":"lit","value":"/account/delete"}}}}}}"#
        )));
        assert!(
            codes.contains(&codes::ATTR_NOT_ALLOWED),
            "{attr} must be rejected, got {codes:?}"
        );
    }

    // Plain data attributes still pass: only the prefixes a host script reads.
    let rendered = render(&view(
        r#"{"kind":"element","tag":"div","props":{
            "data-testid":{"expr":"lit","value":"panel"},
            "data-hxx":{"expr":"lit","value":"kept"},
            "data-autumnal":{"expr":"lit","value":"kept"}}}"#,
    ));
    assert!(rendered.contains(r#"data-testid="panel""#), "{rendered}");
    assert!(rendered.contains(r#"data-hxx="kept""#), "{rendered}");
    assert!(rendered.contains(r#"data-autumnal="kept""#), "{rendered}");
}

/// Every AST type derives `Serialize` as well as `Deserialize`, so an app can
/// store a validated document, hand it to another service, or show it back to
/// the model that wrote it. That direction has no other caller in the crate, so
/// without this it would be derived-and-never-exercised — and a wrong `rename`
/// on an internally-tagged enum variant fails silently in exactly that
/// direction.
#[test]
fn a_document_round_trips_through_serialization() {
    // One of each construct whose serialized spelling is renamed: an operator,
    // an update operation, a node kind in camelCase, a keyword-clashing field.
    let source = r#"{
        "version":"1.0",
        "route":{"path":"/p/{id}","title":{"expr":"route","name":"id","source":"param"}},
        "styles":{"btn":{"base":"b","variants":{"size":{"sm":"s"}},"defaultVariants":{"size":"sm"}}},
        "lifecycle":{"onMount":"load"},
        "state":{"n":{"type":"number","initial":0},"items":{"type":"list","initial":[]}},
        "actions":[{"name":"load","steps":[
          {"do":"update","target":"items","operation":"replaceAt",
           "index":{"expr":"lit","value":0},"value":{"expr":"lit","value":1}},
          {"do":"setPath","target":"items","path":{"expr":"lit","value":"0"},
           "value":{"expr":"lit","value":2}},
          {"do":"if","condition":{"expr":"bin","op":">=","left":{"expr":"state","name":"n"},
                                  "right":{"expr":"lit","value":1}},
           "then":[{"do":"set","target":"n","value":{"expr":"not","operand":{"expr":"lit","value":false}}}],
           "else":[]},
          {"do":"fetch","url":{"expr":"lit","value":"/api"},"method":"POST","result":"r"}]}],
        "components":{"C":{"params":{"p":{"type":"string","required":false}},
                           "view":{"kind":"text","value":{"expr":"param","name":"p"}}}},
        "view":{"kind":"errorBoundary",
          "fallback":{"kind":"text","value":{"expr":"lit","value":"oops"}},
          "content":{"kind":"element","tag":"div","props":{
            "class":{"expr":"style","name":"btn","variants":{"size":{"expr":"lit","value":"sm"}}},
            "onClick":{"event":"click","action":"load","payload":{"by":{"expr":"lit","value":1}}}},
            "children":[
              {"kind":"each","items":{"expr":"state","name":"items"},"as":"it","index":"i",
               "key":{"expr":"var","name":"i"},
               "body":{"kind":"component","name":"C","props":{"p":{"expr":"var","name":"it"}}}},
              {"kind":"island","id":"is1","strategy":"visible",
               "content":{"kind":"suspense","id":"s1",
                 "fallback":{"kind":"text","value":{"expr":"lit","value":"…"}},
                 "content":{"kind":"portal","target":"head","children":[]}}}]}}
    }"#;

    let document = document(source);
    let json = serde_json::to_string(document.program()).expect("serializes");

    // Round-tripping through the *validating* parser is the assertion that
    // matters: a variant that serialized under the wrong name would no longer
    // deserialize, and one that serialized under a name meaning something else
    // would fail validation on the way back.
    let reparsed = Document::parse(&json, &Limits::default()).expect("re-parses");
    assert_eq!(reparsed.program(), document.program());
}

/// A `setPath` whose path is absurdly deep is refused, not written.
///
/// The write itself is iterative and would survive; the *structure* it creates
/// would not. `serde_json::Value` drops recursively, so a two-hundred-thousand
/// level object overflows the stack whenever that state is next freed — a crash
/// with no visible connection to the request that caused it. The guard is what
/// makes the depth of generated state bounded rather than merely the walk over
/// it.
#[test]
fn a_setpath_deeper_than_the_limit_is_refused_rather_than_written() {
    let document = document(
        r#"{"version":"1.0",
            "state":{"tree":{"type":"object","initial":{}},
                     "path":{"type":"string","initial":""}},
            "actions":[{"name":"write","steps":[
              {"do":"setPath","target":"tree","path":{"expr":"state","name":"path"},
               "value":{"expr":"lit","value":1}}]}],
            "view":{"kind":"element","tag":"div"}}"#,
    );

    let mut state = document.initial_state();

    // A reasonable path is written.
    state.insert("path".into(), json!("a.b.c"));
    document
        .dispatch("write", &mut state, &Map::new())
        .expect("a short path is fine");
    assert_eq!(state["tree"], json!({"a": {"b": {"c": 1}}}));

    // A pathological one is refused, and leaves the state alone.
    let before = state["tree"].clone();
    let deep = vec!["a"; 200_000].join(".");
    state.insert("path".into(), Value::String(deep));
    let err = document
        .dispatch("write", &mut state, &Map::new())
        .expect_err("over the depth limit");
    assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
    assert_eq!(state["tree"], before);
}

// ---------------------------------------------------------------------------
// Regressions from the Codex review on #2623
// ---------------------------------------------------------------------------

/// A long *chain* of components is not bounded by any parse limit that looks at
/// nesting: components are sibling entries in one shallow map, so `A -> B -> C`
/// a few thousand deep costs a handful of JSON nodes each and passes the size,
/// depth and node bounds. Cycle detection therefore has to be iterative — a
/// recursive DFS would take one stack frame per link and overflow the request
/// thread during *validation*, before any render guard could see it.
#[test]
fn a_long_component_chain_validates_without_overflowing_the_stack() {
    const LINKS: usize = 4_000;

    let mut components = Vec::with_capacity(LINKS);
    for i in 0..LINKS {
        // Each link references the next; the last renders text and stops.
        let body = if i + 1 < LINKS {
            format!(r#"{{"kind":"component","name":"C{}"}}"#, i + 1)
        } else {
            r#"{"kind":"text","value":{"expr":"lit","value":"end"}}"#.to_string()
        };
        components.push(format!(r#""C{i}":{{"view":{body}}}"#));
    }
    let source = format!(
        r#"{{"version":"1.0","components":{{{}}},"view":{{"kind":"component","name":"C0"}}}}"#,
        components.join(",")
    );

    // Well inside the parse bounds, which is exactly the point.
    let document = Document::parse(&source, &Limits::unbounded()).expect("validates");
    assert_eq!(document.program().components.len(), LINKS);
}

/// The same chain, closed into a cycle, is still *detected* — making the walk
/// iterative must not cost the check it exists to perform.
#[test]
fn a_long_component_cycle_is_still_detected() {
    const LINKS: usize = 2_000;

    let mut components = Vec::with_capacity(LINKS);
    for i in 0..LINKS {
        let next = (i + 1) % LINKS; // the last one points back at C0
        components.push(format!(
            r#""C{i}":{{"view":{{"kind":"component","name":"C{next}"}}}}"#
        ));
    }
    let source = format!(
        r#"{{"version":"1.0","components":{{{}}},"view":{{"kind":"component","name":"C0"}}}}"#,
        components.join(",")
    );

    let err = Document::parse(&source, &Limits::unbounded()).expect_err("cycle");
    assert_eq!(err.diagnostics()[0].code, codes::CYCLE);
}

/// Counting nodes does not bound bytes. A handful of nodes can emit gigabytes:
/// one big string in state, rendered once per iteration of an `each`.
#[test]
fn rendered_output_is_capped_in_bytes_not_just_nodes() {
    let document = document(
        r#"{"version":"1.0",
            "state":{"blob":{"type":"string","initial":""},
                     "rows":{"type":"list","initial":[]}},
            "view":{"kind":"each","items":{"expr":"state","name":"rows"},"as":"r",
              "body":{"kind":"text","value":{"expr":"state","name":"blob"}}}}"#,
    );

    let mut state = document.initial_state();
    state.insert("blob".into(), Value::String("x".repeat(64 * 1024)));
    state.insert("rows".into(), Value::Array(vec![json!(1); 1_000]));

    // 1 000 nodes and 1 000 iterations — inside both of those budgets — but
    // ~64 MiB of markup.
    let ctx = RenderContext {
        state,
        ..RenderContext::default()
    };
    let err = document.render(&ctx).expect_err("over the byte budget");
    assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
    assert!(
        err.diagnostics()[0].message.contains("bytes"),
        "{:?}",
        err.diagnostics()[0].message
    );
}

/// Dispatch must not run past an effect it did not perform. The `set` below
/// reads the `fetch`'s `result`, which the server has no value for — running it
/// would write `null` over good data and call that a state transition.
#[test]
fn dispatch_stops_at_an_effect_rather_than_binding_its_result_to_null() {
    let document = document(
        r#"{"version":"1.0",
            "state":{"data":{"type":"object","initial":{"kept":true}}},
            "actions":[{"name":"load","steps":[
              {"do":"fetch","url":{"expr":"lit","value":"/api"},"result":"res"},
              {"do":"set","target":"data","value":{"expr":"var","name":"res"}}]}],
            "view":{"kind":"element","tag":"div"}}"#,
    );

    let mut state = document.initial_state();
    let outcome = document
        .dispatch("load", &mut state, &Map::new())
        .expect("dispatches");

    assert!(outcome.is_suspended(), "{outcome:?}");
    assert_eq!(outcome.effects.len(), 1);
    // The critical assertion: the untaken step left the good value alone.
    assert_eq!(state["data"], json!({"kept": true}));
}

/// Suspension propagates out of an `if` branch, not just a top-level list.
#[test]
fn dispatch_suspension_propagates_out_of_a_branch() {
    let document = document(
        r#"{"version":"1.0",
            "state":{"flag":{"type":"boolean","initial":true},
                     "note":{"type":"string","initial":"kept"}},
            "actions":[{"name":"go","steps":[
              {"do":"if","condition":{"expr":"state","name":"flag"},
               "then":[{"do":"navigate","url":{"expr":"lit","value":"/next"}}],
               "else":[]},
              {"do":"set","target":"note","value":{"expr":"lit","value":"ran anyway"}}]}],
            "view":{"kind":"element","tag":"div"}}"#,
    );

    let mut state = document.initial_state();
    let outcome = document
        .dispatch("go", &mut state, &Map::new())
        .expect("dispatches");

    assert!(outcome.is_suspended(), "{outcome:?}");
    assert_eq!(state["note"], json!("kept"));
}

/// An `id` and a link to it must stay a matched pair. Prefixing one and not the
/// other breaks in-fragment navigation and lets `#section` resolve against the
/// host page instead.
#[test]
fn a_fragment_link_is_prefixed_to_match_the_id_it_targets() {
    // `r##"…"##`: the JSON below contains `"#`, which would close a
    // single-hash raw string.
    let rendered = render(
        r##"{"version":"1.0","view":{"kind":"element","tag":"div","children":[
            {"kind":"element","tag":"a","props":{"href":{"expr":"lit","value":"#section"}}},
            {"kind":"element","tag":"section","props":{"id":{"expr":"lit","value":"section"}}},
            {"kind":"element","tag":"a","props":{"href":{"expr":"lit","value":"/other#section"}}}]}}"##,
    );

    assert!(rendered.contains(r##"href="#c-section""##), "{rendered}");
    assert!(rendered.contains(r#"id="c-section""#), "{rendered}");
    // A cross-document fragment points at ids this render did not write.
    assert!(rendered.contains(r#"href="/other#section""#), "{rendered}");
}

/// The byte budget has to be enforced *before* a write, not only on node
/// entry. A one-node document renders `RenderContext::state`, which the **app**
/// owns and can fill from a database — so "one node's output is bounded by the
/// document" was simply false, and an entry-only check let a single text node
/// return markup arbitrarily over the budget.
#[test]
fn a_single_oversized_node_cannot_exceed_the_byte_budget() {
    let document = document(
        r#"{"version":"1.0",
            "state":{"blob":{"type":"string","initial":""}},
            "view":{"kind":"text","value":{"expr":"state","name":"blob"}}}"#,
    );

    let mut state = document.initial_state();
    // Bigger than the budget below, in ONE node — nothing accumulates.
    state.insert("blob".into(), Value::String("x".repeat(200_000)));

    let ctx = RenderContext {
        state,
        limits: RenderLimits {
            max_output_bytes: 64 * 1024,
            ..RenderLimits::default()
        },
        ..RenderContext::default()
    };
    let err = document.render(&ctx).expect_err("over the byte budget");
    assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
}

/// The same, for the other two nodes that write an unbounded value.
#[test]
fn oversized_code_content_cannot_exceed_the_byte_budget() {
    let document = document(
        r#"{"version":"1.0",
            "state":{"blob":{"type":"string","initial":""}},
            "view":{"kind":"code","language":{"expr":"lit","value":"rust"},
                    "content":{"expr":"state","name":"blob"}}}"#,
    );

    let mut state = document.initial_state();
    state.insert("blob".into(), Value::String("x".repeat(200_000)));

    let ctx = RenderContext {
        state,
        limits: RenderLimits {
            max_output_bytes: 64 * 1024,
            ..RenderLimits::default()
        },
        ..RenderContext::default()
    };
    let err = document.render(&ctx).expect_err("over the byte budget");
    assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
}

/// A `slot` among a component *invocation's* children fills the **caller's**
/// slot, because those children render in the caller's scope through
/// `SlotCtx::outer`. Two of them therefore render the caller's children twice —
/// the exact thing the at-most-one-slot rule exists to prevent — while each
/// component passes the rule on its own view.
#[test]
fn two_slots_reached_through_an_invocations_children_are_rejected() {
    let codes = codes_of(
        r#"{"version":"1.0",
            "components":{
              "Inner":{"view":{"kind":"element","tag":"div","children":[{"kind":"slot"}]}},
              "Outer":{"view":{"kind":"component","name":"Inner","children":[
                {"kind":"slot"},
                {"kind":"slot"}]}}},
            "view":{"kind":"component","name":"Outer",
                    "children":[{"kind":"text","value":{"expr":"lit","value":"x"}}]}}"#,
    );
    assert!(codes.contains(&codes::MISPLACED), "{codes:?}");
}

/// One slot reached that way is still fine — the fix must not reject the legal
/// shape it exists to count.
#[test]
fn one_slot_through_an_invocations_children_is_allowed() {
    assert!(
        codes_of(
            r#"{"version":"1.0",
                "components":{
                  "Inner":{"view":{"kind":"element","tag":"div","children":[{"kind":"slot"}]}},
                  "Outer":{"view":{"kind":"component","name":"Inner","children":[
                    {"kind":"slot"}]}}},
                "view":{"kind":"component","name":"Outer",
                        "children":[{"kind":"text","value":{"expr":"lit","value":"x"}}]}}"#
        )
        .is_empty()
    );
}

/// An event name that is non-empty but reduces to nothing cannot be written as
/// a `data-constela-on-*` attribute. Accepting it meant a validated document
/// silently lost its handler at render time, with no diagnostic anywhere.
#[test]
fn an_event_name_that_cannot_be_emitted_is_rejected() {
    for event in ["_", "🎉", "!!!", "   "] {
        let source = format!(
            r#"{{"version":"1.0",
                "state":{{"n":{{"type":"number","initial":0}}}},
                "actions":[{{"name":"bump","steps":[
                  {{"do":"update","target":"n","operation":"increment"}}]}}],
                "view":{{"kind":"element","tag":"button","props":{{
                  "onX":{{"event":"{event}","action":"bump"}}}}}}}}"#
        );
        let codes = codes_of(&source);
        assert!(
            codes.contains(&codes::STEP_SHAPE),
            "event {event:?} must be rejected, got {codes:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// Regressions from the third Codex round on #2623
// ---------------------------------------------------------------------------

/// `concat` builds its whole result inside the evaluator and hands back a
/// finished `Value`, so the renderer's output budget never sees it growing. A
/// 1 MiB state string referenced a few thousand times is a valid document
/// inside every parse limit, and gigabytes of allocation.
#[test]
fn an_expression_cannot_build_a_value_past_the_byte_budget() {
    let items: Vec<String> = (0..4_000)
        .map(|_| r#"{"expr":"state","name":"blob"}"#.to_string())
        .collect();
    let source = format!(
        r#"{{"version":"1.0",
            "state":{{"blob":{{"type":"string","initial":""}}}},
            "view":{{"kind":"text","value":{{"expr":"concat","items":[{}]}}}}}}"#,
        items.join(",")
    );

    let document = Document::parse(&source, &Limits::unbounded()).expect("validates");
    let mut state = document.initial_state();
    state.insert("blob".into(), Value::String("x".repeat(64 * 1024)));

    let ctx = RenderContext {
        state,
        ..RenderContext::default()
    };
    let err = document.render(&ctx).expect_err("over the value budget");
    assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
}

/// The same amplification through `array`, which repeats a whole state value
/// rather than a string.
#[test]
fn array_construction_is_bounded_too() {
    let elements: Vec<String> = (0..4_000)
        .map(|_| r#"{"expr":"state","name":"blob"}"#.to_string())
        .collect();
    let source = format!(
        r#"{{"version":"1.0",
            "state":{{"blob":{{"type":"string","initial":""}},
                     "out":{{"type":"list","initial":[]}}}},
            "actions":[{{"name":"build","steps":[
              {{"do":"set","target":"out","value":{{"expr":"array","elements":[{}]}}}}]}}],
            "view":{{"kind":"element","tag":"div"}}}}"#,
        elements.join(",")
    );

    let document = Document::parse(&source, &Limits::unbounded()).expect("validates");
    let mut state = document.initial_state();
    state.insert("blob".into(), Value::String("x".repeat(64 * 1024)));

    let err = document
        .dispatch("build", &mut state, &Map::new())
        .expect_err("over the value budget");
    assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
}

/// State persists across dispatches, so `set x = array(state x)` adds a nesting
/// level *per request*. Nothing bounded that — `ctx.depth` bounds expression
/// recursion, not the shape of the result — and `serde_json::Value`'s recursive
/// clone and drop eventually overflow the request thread on an ordinary
/// request.
#[test]
fn repeated_dispatch_cannot_grow_state_depth_without_bound() {
    let document = document(
        r#"{"version":"1.0",
            "state":{"x":{"type":"list","initial":[]}},
            "actions":[{"name":"nest","steps":[
              {"do":"set","target":"x","value":{"expr":"array",
                "elements":[{"expr":"state","name":"x"}]}}]}],
            "view":{"kind":"element","tag":"div"}}"#,
    );

    let mut state = document.initial_state();
    // Far more dispatches than the depth limit allows, exactly as a bot
    // clicking one button repeatedly would produce.
    let mut refused = false;
    for _ in 0..500 {
        if document.dispatch("nest", &mut state, &Map::new()).is_err() {
            refused = true;
            break;
        }
    }
    assert!(refused, "state nesting grew without bound");
}

/// A portal renders into its own buffer, so the caller's body would drop out of
/// every budget check made inside it — letting a 3 MiB body and a 3 MiB portal
/// each pass a 4 MiB cap as if the other did not exist.
#[test]
fn the_byte_budget_spans_the_body_and_its_portals_together() {
    let document = document(
        r#"{"version":"1.0",
            "state":{"blob":{"type":"string","initial":""}},
            "view":{"kind":"element","tag":"div","children":[
              {"kind":"text","value":{"expr":"state","name":"blob"}},
              {"kind":"portal","target":"head","children":[
                {"kind":"text","value":{"expr":"state","name":"blob"}}]}]}}"#,
    );

    let mut state = document.initial_state();
    // Each half fits a 100 KiB budget on its own; together they must not.
    state.insert("blob".into(), Value::String("x".repeat(60 * 1024)));

    let ctx = RenderContext {
        state,
        limits: RenderLimits {
            max_output_bytes: 100 * 1024,
            ..RenderLimits::default()
        },
        ..RenderContext::default()
    };
    let err = document
        .render(&ctx)
        .expect_err("body plus portal is over budget");
    assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
}

/// Numbers must render the way JavaScript renders them, thresholds included —
/// otherwise a server render and the upstream client runtime disagree on the
/// same document.
#[test]
fn numbers_render_with_javascripts_exponent_thresholds() {
    let cases = [
        ("1e21", "1e+21"),
        ("1e-7", "1e-7"),
        ("1e20", "100000000000000000000"),
        ("0.000001", "0.000001"),
        ("3", "3"),
        ("3.5", "3.5"),
        ("-0", "0"),
    ];
    for (literal, expected) in cases {
        let rendered = render(&format!(
            r#"{{"version":"1.0","view":{{"kind":"text","value":{{"expr":"lit","value":{literal}}}}}}}"#
        ));
        assert_eq!(rendered, expected, "literal {literal}");
    }
}

/// Two handlers that collapse onto one emitted attribute mean the browser keeps
/// whichever came first and the other binding vanishes — from a document that
/// validated.
#[test]
fn two_handlers_binding_the_same_event_are_rejected() {
    let codes = codes_of(
        r#"{"version":"1.0",
            "state":{"n":{"type":"number","initial":0}},
            "actions":[{"name":"a","steps":[]},{"name":"b","steps":[]}],
            "view":{"kind":"element","tag":"button","props":{
              "onClick":{"event":"click","action":"a"},
              "onTap":{"event":"Click","action":"b"}}}}"#,
    );
    assert!(codes.contains(&codes::DUPLICATE), "{codes:?}");
}

// ---------------------------------------------------------------------------
// Regressions from the fourth Codex round on #2623
// ---------------------------------------------------------------------------
//
// All three were the same root cause: the allocation budget was created fresh
// **per expression**, so N expressions each received the full allowance and
// nothing bounded the aggregate. It is now one pool per render and one per
// dispatch. These tests pin the aggregate, which is the property that was
// missing — bounding each value alone never implied it.

/// Thousands of `route.meta` entries, each a separate expression, each
/// referencing the same large state value. Every one fit its own allowance;
/// together they retained gigabytes, and metadata never passes through an
/// output buffer so `reserve` could not see it either.
#[test]
fn route_metadata_is_bounded_in_aggregate() {
    let entries: Vec<String> = (0..2_000)
        .map(|i| format!(r#""k{i}":{{"expr":"state","name":"blob"}}"#))
        .collect();
    let source = format!(
        r#"{{"version":"1.0",
            "route":{{"meta":{{{}}}}},
            "state":{{"blob":{{"type":"string","initial":""}}}},
            "view":{{"kind":"element","tag":"div"}}}}"#,
        entries.join(",")
    );

    let document = Document::parse(&source, &Limits::unbounded()).expect("validates");
    let mut state = document.initial_state();
    state.insert("blob".into(), Value::String("x".repeat(32 * 1024)));

    let ctx = RenderContext {
        state,
        ..RenderContext::default()
    };
    let err = document.render(&ctx).expect_err("metadata over the budget");
    assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
}

/// The same shape through a handler payload map, which is assembled outside the
/// evaluator and retained as a serialized attribute.
#[test]
fn handler_payloads_are_bounded_in_aggregate() {
    let entries: Vec<String> = (0..2_000)
        .map(|i| format!(r#""k{i}":{{"expr":"state","name":"blob"}}"#))
        .collect();
    let source = format!(
        r#"{{"version":"1.0",
            "state":{{"blob":{{"type":"string","initial":""}}}},
            "actions":[{{"name":"go","steps":[]}}],
            "view":{{"kind":"element","tag":"button","props":{{
              "onClick":{{"event":"click","action":"go","payload":{{{}}}}}}}}}}}"#,
        entries.join(",")
    );

    let document = Document::parse(&source, &Limits::unbounded()).expect("validates");
    let mut state = document.initial_state();
    state.insert("blob".into(), Value::String("x".repeat(32 * 1024)));

    let ctx = RenderContext {
        state,
        ..RenderContext::default()
    };
    let err = document.render(&ctx).expect_err("payload over the budget");
    assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
}

/// A portal nested inside a portal, repeated by an `each`. The fix for the
/// earlier portal finding restored `committed_bytes` by absolute value, which
/// discarded whatever a *child* portal had committed during the nested render —
/// so every iteration forgot the inner content and the counter stayed small
/// while the output did not.
#[test]
fn nested_portal_bytes_survive_the_enclosing_portals_return() {
    let document = document(
        r#"{"version":"1.0",
            "state":{"blob":{"type":"string","initial":""},
                     "rows":{"type":"list","initial":[]}},
            "view":{"kind":"each","items":{"expr":"state","name":"rows"},"as":"r",
              "body":{"kind":"portal","target":"head","children":[
                {"kind":"portal","target":"body","children":[
                  {"kind":"text","value":{"expr":"state","name":"blob"}}]}]}}}"#,
    );

    let mut state = document.initial_state();
    state.insert("blob".into(), Value::String("x".repeat(16 * 1024)));
    state.insert("rows".into(), Value::Array(vec![json!(1); 200]));

    let ctx = RenderContext {
        state,
        limits: RenderLimits {
            max_output_bytes: 256 * 1024,
            ..RenderLimits::default()
        },
        ..RenderContext::default()
    };
    let err = document
        .render(&ctx)
        .expect_err("nested portal content must still be counted");
    assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
}

/// Dispatch had the identical per-expression reset. An action with many steps
/// each building a large value must be bounded in aggregate, not step by step.
#[test]
fn dispatch_allocation_is_bounded_in_aggregate() {
    let steps: Vec<String> = (0..2_000)
        .map(|_| {
            r#"{"do":"set","target":"sink","value":{"expr":"concat","items":[
                 {"expr":"state","name":"blob"},{"expr":"state","name":"blob"}]}}"#
                .to_string()
        })
        .collect();
    let source = format!(
        r#"{{"version":"1.0",
            "state":{{"blob":{{"type":"string","initial":""}},
                     "sink":{{"type":"string","initial":""}}}},
            "actions":[{{"name":"grind","steps":[{}]}}],
            "view":{{"kind":"element","tag":"div"}}}}"#,
        steps.join(",")
    );

    let document = Document::parse(&source, &Limits::unbounded()).expect("validates");
    let mut state = document.initial_state();
    state.insert("blob".into(), Value::String("x".repeat(32 * 1024)));

    let err = document
        .dispatch("grind", &mut state, &Map::new())
        .expect_err("dispatch over the budget");
    assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
}

// ---------------------------------------------------------------------------
// Retention accounting (#2626)
// ---------------------------------------------------------------------------
//
// Each test below is one path that kept document-controlled bytes and did not
// pass a bound. See `docs/adr/0025-constela-retention-accounting.md`.

/// Thousands of `set t_i = state(blob)` steps. Each read copied the blob and
/// charged nothing, so the state kept `n × blob` bytes.
#[test]
fn a_state_read_is_charged_when_it_is_copied() {
    let fields: Vec<String> = (0..2_000)
        .map(|i| format!(r#""t{i}":{{"type":"string","initial":""}}"#))
        .collect();
    let steps: Vec<String> = (0..2_000)
        .map(|i| {
            format!(r#"{{"do":"set","target":"t{i}","value":{{"expr":"state","name":"blob"}}}}"#)
        })
        .collect();
    let source = format!(
        r#"{{"version":"1.0",
            "state":{{"blob":{{"type":"string","initial":""}},{}}},
            "actions":[{{"name":"fan","steps":[{}]}}],
            "view":{{"kind":"element","tag":"div"}}}}"#,
        fields.join(","),
        steps.join(",")
    );

    let document = Document::parse(&source, &Limits::unbounded()).expect("validates");
    let mut state = document.initial_state();
    state.insert("blob".into(), Value::String("x".repeat(64 * 1024)));

    let err = document
        .dispatch("fan", &mut state, &Map::new())
        .expect_err("copies over the budget");
    assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
}

/// The budget charges copies, not reads. One copy of a large field fits.
#[test]
fn one_copy_of_a_large_state_field_still_fits_the_budget() {
    let document = document(
        r#"{"version":"1.0",
            "state":{"blob":{"type":"string","initial":""},
                     "copy":{"type":"string","initial":""}},
            "actions":[{"name":"keep","steps":[
              {"do":"set","target":"copy","value":{"expr":"state","name":"blob"}}]}],
            "view":{"kind":"element","tag":"div"}}"#,
    );
    let mut state = document.initial_state();
    state.insert("blob".into(), Value::String("x".repeat(1024 * 1024)));

    document
        .dispatch("keep", &mut state, &Map::new())
        .expect("one copy fits");
    assert_eq!(state["copy"].as_str().map(str::len), Some(1024 * 1024));
}

/// A text node shows a value. It does not keep a copy, so it does not charge
/// the allocation budget. Only the output meter sees it.
#[test]
fn rendering_a_large_list_does_not_charge_each_item_twice() {
    let document = document(
        r#"{"version":"1.0",
            "state":{"rows":{"type":"list","initial":[]}},
            "view":{"kind":"each","items":{"expr":"state","name":"rows"},"as":"r",
              "body":{"kind":"text","value":{"expr":"var","name":"r"}}}}"#,
    );
    let mut state = document.initial_state();
    // About 2.5 MiB of rows. The loop borrows the list, so only the output
    // meter counts the rows.
    let row = "y".repeat(1024);
    state.insert("rows".into(), Value::Array(vec![Value::String(row); 2_500]));

    let ctx = RenderContext {
        state,
        ..RenderContext::default()
    };
    let ui = document.render(&ctx).expect("fits both budgets");
    assert_eq!(ui.body.into_string().len(), 2_500 * 1024);
}

/// A target names a destination. A target of a kilobyte names nothing.
#[test]
fn a_long_portal_target_is_rejected_at_validation() {
    let source = view(&format!(
        r#"{{"kind":"portal","target":"{}","children":[]}}"#,
        "x".repeat(1024)
    ));
    assert!(codes_of(&source).contains(&codes::LIMIT));
}

/// Upstream allows any CSS selector, so the check is on length only.
#[test]
fn a_css_selector_portal_target_is_accepted() {
    let source = view(r##"{"kind":"portal","target":"#modal-root > .slot","children":[]}"##);
    assert!(codes_of(&source).is_empty());
    let source = view(&format!(
        r#"{{"kind":"portal","target":"{}","children":[]}}"#,
        "x".repeat(256)
    ));
    assert!(codes_of(&source).is_empty(), "256 bytes is the limit");
}

/// An `each` of empty portals. No content and no output, but each portal kept
/// its target.
#[test]
fn portal_targets_count_against_the_render_budget() {
    let source = format!(
        r#"{{"version":"1.0",
            "state":{{"rows":{{"type":"list","initial":[]}}}},
            "view":{{"kind":"each","items":{{"expr":"state","name":"rows"}},"as":"r",
              "body":{{"kind":"portal","target":"{}","children":[]}}}}}}"#,
        "t".repeat(200)
    );
    let document = document(&source);
    let mut state = document.initial_state();
    state.insert("rows".into(), Value::Array(vec![json!(1); 5_000]));

    let ctx = RenderContext {
        state,
        limits: RenderLimits {
            max_output_bytes: 64 * 1024,
            ..RenderLimits::default()
        },
        ..RenderContext::default()
    };
    let err = document.render(&ctx).expect_err("targets over the budget");
    assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
    // The allocation budget refused it, not the output meter.
    assert!(err.diagnostics()[0].path.ends_with(".target"), "{err}");
}

/// A read that only inspects a value borrows it. Many reads of a state list
/// larger than the whole budget still render.
#[test]
fn a_borrowed_read_charges_nothing() {
    let conditions: Vec<String> = (0..50)
        .map(|_| {
            r#"{"kind":"if","condition":{"expr":"state","name":"rows"},
                "then":{"kind":"text","value":{"expr":"lit","value":"."}}}"#
                .to_string()
        })
        .collect();
    let document = document(&format!(
        r#"{{"version":"1.0",
            "state":{{"rows":{{"type":"list","initial":[]}}}},
            "view":{{"kind":"element","tag":"div","children":[{}]}}}}"#,
        conditions.join(",")
    ));
    let mut state = document.initial_state();
    // 8 MiB of rows, two times the default budget.
    state.insert(
        "rows".into(),
        Value::Array(vec![Value::String("z".repeat(1024)); 8 * 1024]),
    );
    let ctx = RenderContext {
        state,
        ..RenderContext::default()
    };
    let ui = document.render(&ctx).expect("reads borrow");
    assert_eq!(ui.body.into_string().len(), "<div></div>".len() + 50);
}

/// A copy of structured state is charged near its JSON size. An undo copy of
/// a 20 000-item list fits.
#[test]
fn one_copy_of_structured_state_fits_the_budget() {
    let document = document(
        r#"{"version":"1.0",
            "state":{"todos":{"type":"list","initial":[]},
                     "undo":{"type":"list","initial":[]}},
            "actions":[{"name":"keep","steps":[
              {"do":"set","target":"undo","value":{"expr":"state","name":"todos"}}]}],
            "view":{"kind":"element","tag":"div"}}"#,
    );
    let mut state = document.initial_state();
    let todos: Vec<Value> = (0..20_000)
        .map(|n| json!({"id": n, "title": "Buy milk", "done": false}))
        .collect();
    state.insert("todos".into(), Value::Array(todos));

    document
        .dispatch("keep", &mut state, &Map::new())
        .expect("one structured copy fits");
    assert_eq!(state["undo"].as_array().map(Vec::len), Some(20_000));
}

/// A payload of quotes grows under JSON and HTML escaping. The kept text is
/// charged at its real size, so a payload that fits the budget only before
/// escaping is refused.
#[test]
fn a_handler_payload_is_charged_at_its_serialized_size() {
    let document = document(
        r#"{"version":"1.0",
            "state":{"blob":{"type":"string","initial":""}},
            "actions":[{"name":"go","steps":[]}],
            "view":{"kind":"element","tag":"button","props":{
              "onClick":{"event":"click","action":"go","payload":{"expr":"state","name":"blob"}}}}}"#,
    );
    let mut state = document.initial_state();
    // 40 KiB of quotes: 80 KiB as JSON, over a 64 KiB budget.
    state.insert("blob".into(), Value::String("\"".repeat(40 * 1024)));
    let ctx = RenderContext {
        state,
        limits: RenderLimits {
            max_output_bytes: 64 * 1024,
            ..RenderLimits::default()
        },
        ..RenderContext::default()
    };
    let err = document.render(&ctx).expect_err("payload over the budget");
    assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
}

/// A dotted `setPath` path over the depth limit is refused before it is
/// split.
#[test]
fn a_long_dotted_set_path_is_refused() {
    let document = document(
        r#"{"version":"1.0",
            "state":{"form":{"type":"object","initial":{}}},
            "actions":[{"name":"write","steps":[
              {"do":"setPath","target":"form","path":{"expr":"var","name":"path"},
               "value":{"expr":"lit","value":1}}]}],
            "view":{"kind":"element","tag":"div"}}"#,
    );
    let mut state = document.initial_state();
    let mut payload = Map::new();
    payload.insert("path".into(), Value::String("a.".repeat(200_000)));
    let err = document
        .dispatch("write", &mut state, &payload)
        .expect_err("path over the depth limit");
    assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
}

/// One invocation that omits thousands of required props. Each fault made one
/// diagnostic with a copy of a 50 KiB component name.
#[test]
fn validation_diagnostics_are_bounded_in_count_and_bytes() {
    let name = "C".repeat(50 * 1024);
    let params: Vec<String> = (0..2_000)
        .map(|i| format!(r#""p{i}":{{"type":"string"}}"#))
        .collect();
    let source = format!(
        r#"{{"version":"1.0",
            "components":{{"{name}":{{"params":{{{}}},"view":{{"kind":"element","tag":"div"}}}}}},
            "view":{{"kind":"component","name":"{name}"}}}}"#,
        params.join(",")
    );

    let err = Document::parse(&source, &Limits::unbounded()).expect_err("invalid");
    let diagnostics = err.diagnostics();
    // The kept faults, plus the one that says the list was cut.
    assert_eq!(diagnostics.len(), MAX_DIAGNOSTICS + 1);
    let bytes: usize = diagnostics
        .iter()
        .map(|d| d.path.len() + d.message.len())
        .sum();
    assert!(
        bytes <= diagnostics.len() * 2 * MAX_DIAGNOSTIC_FIELD_BYTES,
        "{bytes} diagnostic bytes"
    );
    assert!(
        !diagnostics[0].message.contains(&"C".repeat(64)),
        "the message does not repeat the component name"
    );
    assert_eq!(
        diagnostics.last().map(|d| d.code),
        Some(codes::LIMIT),
        "the last diagnostic says the list was cut"
    );
}

/// A component with a literal id, used two times, gave two elements one id.
/// `for` then found only the first.
#[test]
fn a_literal_id_rendered_twice_is_a_render_error() {
    let document = document(
        r#"{"version":"1.0",
            "components":{"Field":{"view":{"kind":"element","tag":"input",
              "props":{"id":{"expr":"lit","value":"email"}}}}},
            "view":{"kind":"element","tag":"div","children":[
              {"kind":"component","name":"Field"},
              {"kind":"component","name":"Field"}]}}"#,
    );
    let err = document
        .render(&RenderContext::default())
        .expect_err("duplicate id");
    assert_eq!(err.diagnostics()[0].code, codes::DUPLICATE);
    assert!(err.diagnostics()[0].message.contains("email"), "{err}");
}

/// A literal id in a loop body repeats on each pass. Validation finds it, so a
/// list that is empty today cannot hide it until the list grows.
#[test]
fn a_literal_id_in_a_loop_body_is_rejected_at_validation() {
    let codes = codes_of(
        r#"{"version":"1.0",
            "view":{"kind":"each","items":{"expr":"lit","value":[]},"as":"r",
              "body":{"kind":"element","tag":"input",
                "props":{"id":{"expr":"lit","value":"row"}}}}}"#,
    );
    assert_eq!(codes, vec![codes::DUPLICATE]);
}

/// Under an `if`, a literal id can belong to one pass only, so validation
/// accepts it. The render still finds a real repeat.
#[test]
fn a_literal_id_repeated_through_a_branch_is_a_render_error() {
    let document = document(
        r#"{"version":"1.0",
            "view":{"kind":"each","items":{"expr":"lit","value":[1,2]},"as":"r",
              "body":{"kind":"if","condition":{"expr":"lit","value":true},
                "then":{"kind":"element","tag":"input",
                  "props":{"id":{"expr":"lit","value":"row"}}}}}}"#,
    );
    let err = document
        .render(&RenderContext::default())
        .expect_err("duplicate id");
    let diagnostic = &err.diagnostics()[0];
    assert_eq!(diagnostic.code, codes::DUPLICATE);
    // The message names the document id, the rendered id and the first use.
    assert!(diagnostic.message.contains(r#""row""#), "{err}");
    assert!(diagnostic.message.contains(r#""c-row""#), "{err}");
    assert!(diagnostic.message.contains("view.body[0]"), "{err}");
    assert!(diagnostic.path.starts_with("view.body[1]"), "{err}");
}

/// An id is one token, so an id with whitespace is an error. A value that
/// names no element omits the attribute, and two of them do not collide.
#[test]
fn an_id_must_be_one_token() {
    let document = document(&view(
        r#"{"kind":"element","tag":"input","props":{"id":{"expr":"lit","value":"a b"}}}"#,
    ));
    let err = document
        .render(&RenderContext::default())
        .expect_err("not one token");
    assert_eq!(err.diagnostics()[0].code, codes::EVAL);

    for value in ["false", "null", "true", r#""""#] {
        let field = format!(
            r#"{{"kind":"element","tag":"input","props":{{"id":{{"expr":"lit","value":{value}}}}}}}"#
        );
        assert_eq!(
            render(&view(&format!(
                r#"{{"kind":"element","tag":"div","children":[{field},{field}]}}"#
            ))),
            "<div><input><input></div>",
            "id {value}"
        );
    }
}

/// The fix the diagnostic asks for: derive the id from the loop index.
#[test]
fn ids_derived_from_the_loop_index_render() {
    let rendered = render(
        r#"{"version":"1.0",
            "view":{"kind":"each","items":{"expr":"lit","value":[1,2]},"as":"r","index":"i",
              "body":{"kind":"element","tag":"input",
                "props":{"id":{"expr":"concat","items":[
                  {"expr":"lit","value":"row-"},{"expr":"var","name":"i"}]}}}}}"#,
    );
    assert_eq!(rendered, r#"<input id="c-row-0"><input id="c-row-1">"#);
}

// ---------------------------------------------------------------------------
// Work meter (#3445)
// ---------------------------------------------------------------------------

/// Fuel is 320 units for each allowed node, so a small `max_nodes` is a small
/// fuel allowance.
fn render_with_fuel(source: &str, state: Map<String, Value>, max_nodes: usize) -> ConstelaError {
    let document = document(source);
    let ctx = RenderContext {
        state,
        limits: RenderLimits {
            max_nodes,
            ..RenderLimits::default()
        },
        ..RenderContext::default()
    };
    document.render(&ctx).expect_err("fuel runs out")
}

/// Nested `each` with a cheap leaf: the node count is small, the work is not.
const NESTED_EACH: &str = r#"{"version":"1.0",
  "state":{"outer":{"type":"list","initial":[]},"inner":{"type":"list","initial":[]}},
  "view":{"kind":"each","items":{"expr":"state","name":"outer"},"as":"a",
    "body":{"kind":"each","items":{"expr":"state","name":"inner"},"as":"b",
      "body":{"kind":"text","value":{"expr":"concat","items":[{"expr":"lit","value":""},{"expr":"lit","value":""}]}}}}}"#;

fn list(len: usize) -> Value {
    Value::Array(vec![json!(0); len])
}

#[test]
fn the_default_fuel_allows_a_normal_render() {
    let document = document(NESTED_EACH);
    let mut state = document.initial_state();
    state.insert("outer".into(), list(50));
    state.insert("inner".into(), list(50));
    let ctx = RenderContext {
        state,
        ..RenderContext::default()
    };
    document.render(&ctx).expect("default fuel is enough");
}

#[test]
fn fuel_charges_the_bytes_that_a_comparison_scans() {
    let source = r#"{"version":"1.0",
      "state":{"s":{"type":"string","initial":""},"rows":{"type":"list","initial":[]}},
      "view":{"kind":"each","items":{"expr":"state","name":"rows"},"as":"r",
        "body":{"kind":"text","value":{"expr":"cond","if":{"expr":"bin","op":"==",
          "left":{"expr":"state","name":"s"},"right":{"expr":"state","name":"s"}},
          "then":{"expr":"lit","value":"a"},"else":{"expr":"lit","value":"b"}}}}}"#;
    let mut state = Map::new();
    state.insert("s".into(), Value::String("x".repeat(400_000)));
    state.insert("rows".into(), list(100));
    // 100 passes x ~6 evals is far under 64 000 units. 100 x 400 KB of memcmp is not.
    let err = render_with_fuel(source, state, 200);
    assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
}

#[test]
fn fuel_charges_a_string_index_and_a_path_lookup() {
    let index = r#"{"version":"1.0",
      "state":{"s":{"type":"string","initial":""},"rows":{"type":"list","initial":[]}},
      "view":{"kind":"each","items":{"expr":"state","name":"rows"},"as":"r",
        "body":{"kind":"text","value":{"expr":"index",
          "base":{"expr":"state","name":"s"},"key":{"expr":"lit","value":399999}}}}}"#;
    let mut state = Map::new();
    state.insert("s".into(), Value::String("x".repeat(400_000)));
    state.insert("rows".into(), list(100));
    let err = render_with_fuel(index, state, 200);
    assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);

    let lookup = format!(
        r#"{{"version":"1.0",
          "state":{{"rows":{{"type":"list","initial":[]}}}},
          "view":{{"kind":"each","items":{{"expr":"state","name":"rows"}},"as":"r",
            "body":{{"kind":"text","value":{{"expr":"state","name":"rows","path":"{}"}}}}}}}}"#,
        "a.".repeat(100_000)
    );
    let mut state = Map::new();
    state.insert("rows".into(), list(100));
    let err = render_with_fuel(&lookup, state, 200);
    assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
}

#[test]
fn a_dispatch_is_metered_too() {
    let steps: Vec<String> = (0..1_000)
        .map(|_| {
            r#"{"do":"set","target":"flag","value":{"expr":"bin","op":"==",
              "left":{"expr":"state","name":"s"},"right":{"expr":"state","name":"s"}}}"#
                .to_string()
        })
        .collect();
    let source = format!(
        r#"{{"version":"1.0",
          "state":{{"s":{{"type":"string","initial":""}},"flag":{{"type":"boolean","initial":false}}}},
          "actions":[{{"name":"go","steps":[{}]}}],
          "view":{{"kind":"element","tag":"div"}}}}"#,
        steps.join(",")
    );
    let document = document(&source);
    let mut state = document.initial_state();
    state.insert("s".into(), Value::String("x".repeat(2_000_000)));
    let err = document
        .dispatch("go", &mut state, &Map::new())
        .expect_err("1 000 x 2 MB of comparison is over the fuel");
    assert_eq!(err.diagnostics()[0].code, codes::RENDER_LIMIT);
    assert!(err.diagnostics()[0].message.contains("fuel"));
}

#[test]
fn a_dispatch_charges_the_list_update_that_scans() {
    let steps: Vec<String> = (0..2_000)
        .map(|_| {
            r#"{"do":"update","target":"items","operation":"remove","value":{"expr":"lit","value":-1}}"#
                .to_string()
        })
        .collect();
    let source = format!(
        r#"{{"version":"1.0",
          "state":{{"items":{{"type":"list","initial":[]}}}},
          "actions":[{{"name":"go","steps":[{}]}}],
          "view":{{"kind":"element","tag":"div"}}}}"#,
        steps.join(",")
    );
    let document = document(&source);
    let mut state = document.initial_state();
    state.insert("items".into(), list(100_000));
    let err = document
        .dispatch("go", &mut state, &Map::new())
        .expect_err("2 000 scans of 800 KB are over the fuel");
    assert!(err.diagnostics()[0].message.contains("fuel"));
}

// ---------------------------------------------------------------------------
// The evaluated tree
// ---------------------------------------------------------------------------

/// Render `document` both ways: in one call, and as the evaluated tree
/// written out. The two must agree byte for byte, portals and metadata too.
fn assert_tree_writes_the_render(document: &Document, ctx: &RenderContext) {
    let rendered = document.render(ctx).expect("renders");
    let evaluated = document.evaluate(ctx).expect("evaluates");
    for written in [evaluated.to_rendered(), evaluated.into_rendered()] {
        assert_eq!(
            written.body.clone().into_string(),
            rendered.body.clone().into_string()
        );
        assert_eq!(written.title, rendered.title);
        assert_eq!(written.meta, rendered.meta);
        assert_eq!(written.portals.len(), rendered.portals.len());
        for (a, b) in written.portals.iter().zip(&rendered.portals) {
            assert_eq!(a.target, b.target);
            assert_eq!(
                a.content.clone().into_string(),
                b.content.clone().into_string()
            );
        }
    }
}

#[test]
fn an_evaluated_document_holds_its_final_elements_and_bindings() {
    let document = document(
        r#"{"version":"1.0",
            "state":{"todos":{"type":"list","initial":[{"id":1,"title":"Buy <milk>"}]}},
            "actions":[{"name":"toggle","steps":[]}],
            "view":{"kind":"element","tag":"ul","children":[
              {"kind":"each","items":{"expr":"state","name":"todos"},"as":"t",
               "body":{"kind":"element","tag":"li","props":{
                 "id":{"expr":"concat","items":[{"expr":"lit","value":"todo-"},
                   {"expr":"get","base":{"expr":"var","name":"t"},"path":"id"}]},
                 "onClick":{"event":"click","action":"toggle",
                   "payload":{"id":{"expr":"get","base":{"expr":"var","name":"t"},"path":"id"}}}},
                 "children":[{"kind":"text","value":
                   {"expr":"get","base":{"expr":"var","name":"t"},"path":"title"}}]}}]}}"#,
    );
    let ctx = RenderContext {
        state: document.initial_state(),
        ..RenderContext::default()
    };
    let ui = document.evaluate(&ctx).expect("evaluates");
    let [Node::Element(list)] = ui.body() else {
        panic!("expected one element, got {:?}", ui.body());
    };
    assert_eq!(list.tag(), "ul");
    let [Node::Element(item)] = list.children() else {
        panic!("expected one item, got {:?}", list.children());
    };
    // Decided at evaluation: the id carries the prefix, the text is the
    // value itself, and the binding is structured.
    assert_eq!(item.attribute("id"), Some("c-todo-1"));
    assert_eq!(
        item.children(),
        [Node::Text("Buy <milk>".into())].as_slice()
    );
    let [binding] = item.events() else {
        panic!("expected one binding, got {:?}", item.events());
    };
    assert_eq!(
        (binding.event(), binding.action(), binding.payload_json()),
        ("click", "toggle", Some(r#"{"id":1}"#))
    );
    assert_eq!(
        ui.to_rendered().body.into_string(),
        concat!(
            r#"<ul><li id="c-todo-1" data-constela-on-click="toggle""#,
            r#" data-constela-payload-click="{&quot;id&quot;:1}">Buy &lt;milk&gt;</li></ul>"#
        )
    );
}

#[test]
fn evaluation_fails_with_the_diagnostic_the_render_fails_with() {
    let link = document(
        r#"{"version":"1.0",
            "state":{"u":{"type":"string","initial":"javascript:alert(1)"}},
            "view":{"kind":"element","tag":"div","children":[
              {"kind":"element","tag":"a","props":{"href":{"expr":"state","name":"u"}}}]}}"#,
    );
    let ctx = RenderContext {
        state: link.initial_state(),
        ..RenderContext::default()
    };
    let evaluated = link.evaluate(&ctx).expect_err("a computed javascript: URL");
    let rendered = link.render(&ctx).expect_err("a computed javascript: URL");
    assert_eq!(evaluated.diagnostics(), rendered.diagnostics());
    assert_eq!(evaluated.diagnostics()[0].code, codes::URL_SCHEME);
    assert_eq!(
        evaluated.diagnostics()[0].path,
        "view.children[0].props.href"
    );

    // A limit the markup reaches is reported at the same node either way.
    let ctx = RenderContext {
        limits: RenderLimits {
            max_output_bytes: 8,
            ..RenderLimits::default()
        },
        ..RenderContext::default()
    };
    let small = document(&view(
        r#"{"kind":"element","tag":"p","children":[{"kind":"text","value":{"expr":"lit","value":"too long"}}]}"#,
    ));
    let evaluated = small.evaluate(&ctx).expect_err("over 8 bytes");
    let rendered = small.render(&ctx).expect_err("over 8 bytes");
    assert_eq!(evaluated.diagnostics(), rendered.diagnostics());
    assert_eq!(evaluated.diagnostics()[0].code, codes::RENDER_LIMIT);
    assert_eq!(evaluated.diagnostics()[0].path, "view.children[0]");
}

#[test]
fn writing_the_evaluated_tree_is_the_render() {
    let documents = [
        // Escaping in text, attributes, payloads and island ids.
        r#"{"version":"1.0",
            "actions":[{"name":"go","steps":[]}],
            "view":{"kind":"element","tag":"div","props":{"title":{"expr":"lit","value":"\"<'&>"}},
              "children":[
                {"kind":"text","value":{"expr":"lit","value":"é <b>&amp;</b> \u0001"}},
                {"kind":"element","tag":"button","ref":"save","props":{
                  "onClick":{"event":"click","action":"go","throttle":5,
                    "payload":{"expr":"lit","value":"a\"<"}}}},
                {"kind":"island","id":"i\"d","strategy":"idle",
                  "content":{"kind":"code","language":{"expr":"lit","value":"rust"},
                    "content":{"expr":"lit","value":"<fn>"}}}]}}"#,
        // Ids, fragment links, id references and blank targets.
        r##"{"version":"1.0","view":{"kind":"element","tag":"form","children":[
              {"kind":"element","tag":"label","props":{"htmlFor":{"expr":"lit","value":"email"}}},
              {"kind":"element","tag":"input","props":{"id":{"expr":"lit","value":"email"},
                "aria-describedby":{"expr":"lit","value":"email hint"},"required":{"expr":"lit","value":true}}},
              {"kind":"element","tag":"a","props":{"href":{"expr":"lit","value":"#email"},
                "target":{"expr":"lit","value":"_blank"},"rel":{"expr":"lit","value":"nofollow"}}},
              {"kind":"element","tag":"a","props":{"href":{"expr":"lit","value":"/x"},
                "target":{"expr":"lit","value":"_blank"}}}]}}"##,
        // Components, slots, loops, nested portals and route metadata.
        r#"{"version":"1.0",
            "state":{"rows":{"type":"list","initial":["a","b"]}},
            "route":{"path":"/","title":{"expr":"lit","value":"T&"},
              "meta":{"description":{"expr":"lit","value":"d"}}},
            "components":{"Row":{"params":{"v":{"type":"string"}},
              "view":{"kind":"element","tag":"li","children":[
                {"kind":"text","value":{"expr":"param","name":"v"}},{"kind":"slot"}]}}},
            "view":{"kind":"element","tag":"ul","children":[
              {"kind":"each","items":{"expr":"state","name":"rows"},"as":"r","index":"i",
               "body":{"kind":"component","name":"Row","props":{"v":{"expr":"var","name":"r"}},
                 "children":[{"kind":"text","value":{"expr":"var","name":"i"}}]}},
              {"kind":"portal","target":"body","children":[
                {"kind":"text","value":{"expr":"lit","value":"outer"}},
                {"kind":"portal","target":"head","children":[
                  {"kind":"text","value":{"expr":"lit","value":"inner"}}]}]}]}}"#,
    ];
    for source in documents {
        let document = document(source);
        let ctx = RenderContext {
            state: document.initial_state(),
            ..RenderContext::default()
        };
        assert_tree_writes_the_render(&document, &ctx);
    }
}

#[test]
fn a_lowered_markup_cap_bounds_the_tree_without_refusing_what_fits() {
    // 16 000 `<br>` are 64 011 bytes of markup and about 2 MB of tree. Under
    // a 64 KiB cap the markup fits, so the render does.
    let document = document(
        r#"{"version":"1.0",
            "state":{"rows":{"type":"list","initial":[]},"cols":{"type":"list","initial":[]}},
            "view":{"kind":"element","tag":"div","children":[
              {"kind":"each","items":{"expr":"state","name":"rows"},"as":"r",
               "body":{"kind":"each","items":{"expr":"state","name":"cols"},"as":"c",
                 "body":{"kind":"element","tag":"br"}}}]}}"#,
    );
    let mut ctx = RenderContext {
        state: document.initial_state(),
        ..RenderContext::default()
    };
    ctx.state.insert("rows".into(), json!([1, 2, 3, 4]));
    ctx.state
        .insert("cols".into(), Value::Array(vec![Value::Null; 4_000]));
    ctx.limits.max_output_bytes = 64 * 1024;
    let rendered = document.render(&ctx).expect("64 011 bytes fit 64 KiB");
    assert_eq!(rendered.body.into_string().len(), 64_011);
    assert_tree_writes_the_render(&document, &ctx);

    // A byte under what the markup needs fails on the markup, as it would
    // without a tree.
    ctx.limits.max_output_bytes = 64_010;
    let err = document.render(&ctx).expect_err("one byte short");
    assert!(
        err.diagnostics()[0].message.contains("bytes of markup"),
        "{err}"
    );
}

#[test]
fn an_elements_attributes_are_read_in_written_order() {
    let document = document(&view(
        r#"{"kind":"element","tag":"a","props":{
            "target":{"expr":"lit","value":"_blank"},"hidden":{"expr":"lit","value":true},
            "title":{"expr":"lit","value":"é <x>"}}}"#,
    ));
    let ui = document
        .evaluate(&RenderContext::default())
        .expect("evaluates");
    let [Node::Element(link)] = ui.body() else {
        panic!("expected one element, got {:?}", ui.body());
    };
    let attributes = link.attributes();
    assert_eq!(attributes.len(), 4);
    let read: Vec<(&str, &str)> = attributes
        .map(|attribute| (attribute.name(), attribute.value()))
        .collect();
    assert_eq!(
        read,
        [
            ("hidden", ""),
            ("target", "_blank"),
            ("title", "é <x>"),
            ("rel", "noopener noreferrer"),
        ]
    );
    assert_eq!(link.attribute("title"), Some("é <x>"));
}

#[test]
fn long_attribute_names_and_values_read_back_whole() {
    // Lengths of 128 bytes and more take two bytes in the packed table.
    let title = "é".repeat(150);
    let name = format!("data-{}", "n".repeat(130));
    let document = document(&view(&format!(
        r#"{{"kind":"element","tag":"p","props":{{
            "{name}":{{"expr":"lit","value":"x"}},
            "title":{{"expr":"lit","value":"{title}"}}}}}}"#
    )));
    let ctx = RenderContext::default();
    let ui = document.evaluate(&ctx).expect("evaluates");
    let [Node::Element(paragraph)] = ui.body() else {
        panic!("expected one element, got {:?}", ui.body());
    };
    let read: Vec<(&str, &str)> = paragraph
        .attributes()
        .map(|attribute| (attribute.name(), attribute.value()))
        .collect();
    assert_eq!(read, [(name.as_str(), "x"), ("title", title.as_str())]);
    let rendered = document.render(&ctx).expect("renders");
    assert_eq!(
        rendered.body.into_string(),
        format!(r#"<p {name}="x" title="{title}"></p>"#)
    );
}
