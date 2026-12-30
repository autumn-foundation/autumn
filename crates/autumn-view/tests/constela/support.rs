//! Documents, actions and allowlists the tests share.

use std::collections::BTreeSet;

use autumn_constela::{Document, EvaluatedUi, Limits, RenderContext};
use autumn_view::constela::{Allowlist, LowerError, Lowering, Offer};
use autumn_view::{Action, ActionError, ActionRef, View};
use serde_json::{Value, json};

/// The test app's actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Act {
    /// Toggle an item.
    Toggle(u32),
    /// Clear everything.
    Clear,
    /// Say what a person typed.
    Say(String),
}

impl Act {
    pub const TOGGLE: &'static str = "act.toggle";
    pub const CLEAR: &'static str = "act.clear";
    pub const SAY: &'static str = "act.say";
}

impl Action for Act {
    fn to_ref(&self) -> ActionRef {
        match self {
            Self::Toggle(id) => ActionRef::new(Self::TOGGLE)
                .and_then(|a| a.with("id", id.to_string()))
                .expect("static name"),
            Self::Clear => ActionRef::new(Self::CLEAR).expect("static name"),
            Self::Say(text) => ActionRef::new(Self::SAY)
                .and_then(|a| a.with("text", text.as_str()))
                .expect("static name"),
        }
    }

    fn from_ref(action: &ActionRef) -> Result<Self, ActionError> {
        match action.name() {
            Self::TOGGLE => Ok(Self::Toggle(ActionError::parse_field(action, "id")?)),
            Self::CLEAR => Ok(Self::Clear),
            Self::SAY => Ok(Self::Say(ActionError::parse_field(action, "text")?)),
            _ => Err(ActionError::unknown(action)),
        }
    }
}

/// `toggle` runs `act.toggle`, `clear` runs `act.clear`.
pub fn allow() -> Allowlist<Act> {
    Allowlist::new()
        .offer(Offer::new("toggle", Act::TOGGLE).expect("offer"))
        .and_then(|list| list.offer(Offer::new("clear", Act::CLEAR).expect("offer")))
        .expect("allowlist")
}

/// Every action name a handler in `view` binds.
fn bound_actions(view: &Value, out: &mut BTreeSet<String>) {
    match view {
        Value::Object(map) => {
            if map.contains_key("event")
                && let Some(Value::String(action)) = map.get("action")
            {
                out.insert(action.clone());
            }
            map.values().for_each(|v| bound_actions(v, out));
        }
        Value::Array(items) => items.iter().for_each(|v| bound_actions(v, out)),
        _ => {}
    }
}

/// A document with this view and state, declaring every action the view
/// binds plus `extra`.
pub fn document_with(view: Value, state: Value, extra: &[&str]) -> Result<Document, String> {
    let mut actions = BTreeSet::new();
    bound_actions(&view, &mut actions);
    actions.extend(extra.iter().map(|a| (*a).to_owned()));
    let actions: Vec<Value> = actions
        .into_iter()
        .map(|name| json!({ "name": name, "steps": [] }))
        .collect();
    let mut source = serde_json::Map::new();
    source.insert("version".into(), json!("1.0"));
    source.insert("state".into(), state);
    source.insert("actions".into(), Value::Array(actions));
    source.insert("view".into(), view);
    Document::parse(&Value::Object(source).to_string(), &Limits::default())
        .map_err(|e| e.to_string())
}

/// A document with this view and no state.
pub fn document(view: Value) -> Document {
    document_with(view, json!({}), &[]).expect("valid document")
}

/// The document evaluated against its initial state.
pub fn evaluate(document: &Document) -> EvaluatedUi {
    let ctx = RenderContext {
        state: document.initial_state(),
        ..RenderContext::default()
    };
    document.evaluate(&ctx).expect("evaluates")
}

/// Lower `view` with the default allowlist and no app hosts.
pub fn lower(view: Value) -> Result<View, LowerError> {
    let actions = allow();
    Lowering::new(&actions).lower(&evaluate(&document(view)))
}

/// Lower `view`, expecting success.
pub fn lowered(view: Value) -> View {
    lower(view).unwrap_or_else(|err| panic!("{err}"))
}

/// Lower `view`, expecting a fault with this code. Returns the fault's path
/// and message.
pub fn refused(view: Value, code: &str) -> (String, String) {
    match lower(view) {
        Ok(view) => panic!("lowered to {view:?}, expected {code}"),
        Err(err) => {
            assert_eq!(err.code(), code, "{err}");
            let first = &err.diagnostics()[0];
            (first.path.clone(), first.message.clone())
        }
    }
}

/// A literal.
pub fn lit(value: impl Into<Value>) -> Value {
    json!({ "expr": "lit", "value": value.into() })
}

/// A text node.
pub fn text(value: &str) -> Value {
    json!({ "kind": "text", "value": lit(value) })
}

/// An element. `props` maps a prop name to a literal value, or to a JSON
/// handler or expression object as given.
pub fn el(tag: &str, props: Value, children: Vec<Value>) -> Value {
    let Value::Object(props) = props else {
        panic!("props must be an object: {props}")
    };
    let props: serde_json::Map<String, Value> = props
        .into_iter()
        .map(|(name, value)| {
            let wrapped = match &value {
                Value::Object(map) if map.contains_key("event") || map.contains_key("expr") => {
                    value
                }
                _ => lit(value),
            };
            (name, wrapped)
        })
        .collect();
    let mut element = serde_json::Map::new();
    element.insert("kind".into(), json!("element"));
    element.insert("tag".into(), json!(tag));
    element.insert("props".into(), Value::Object(props));
    element.insert("children".into(), Value::Array(children));
    Value::Object(element)
}

/// A click handler for `action`, with an optional payload expression.
pub fn click(action: &str, payload: Option<Value>) -> Value {
    let mut handler = json!({ "event": "click", "action": action });
    if let Some(payload) = payload {
        handler["payload"] = payload;
    }
    handler
}

/// A button bound to `action`.
pub fn button(label: &str, action: &str, payload: Option<Value>) -> Value {
    el(
        "button",
        json!({ "onClick": click(action, payload) }),
        vec![text(label)],
    )
}

/// A document whose view nests deeper than JSON nesting allows: a chain of
/// `components` components, each wrapping the next in `per` layers of
/// `wrap`, with `leaf` at the bottom. Returned with the render limits it
/// needs.
pub fn chained(
    components: usize,
    per: usize,
    wrap: impl Fn(Value) -> Value,
    leaf: &Value,
    root: impl Fn(Value) -> Value,
) -> (Document, RenderContext) {
    let mut defs = serde_json::Map::new();
    for i in 0..components {
        let inner = if i + 1 == components {
            leaf.clone()
        } else {
            json!({ "kind": "component", "name": format!("c{}", i + 1) })
        };
        let view = (0..per).fold(inner, |inner, _| wrap(inner));
        defs.insert(format!("c{i}"), json!({ "view": view }));
    }
    let mut actions = BTreeSet::new();
    bound_actions(leaf, &mut actions);
    let actions: Vec<Value> = actions
        .into_iter()
        .map(|name| json!({ "name": name, "steps": [] }))
        .collect();
    let source = json!({
        "version": "1.0",
        "actions": actions,
        "components": defs,
        "view": root(json!({ "kind": "component", "name": "c0" })),
    });
    let document = Document::parse(
        &source.to_string(),
        &Limits {
            max_depth: 200,
            ..Limits::default()
        },
    )
    .expect("valid document");
    let ctx = RenderContext {
        limits: autumn_constela::RenderLimits {
            max_depth: 100_000,
            ..autumn_constela::RenderLimits::default()
        },
        ..RenderContext::default()
    };
    (document, ctx)
}
