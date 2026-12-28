//! A static check of a parsed document against a lowering, for a
//! generator's repair loop.
//!
//! [`super::lower`] reports the first fault it meets in one evaluation. A
//! model that wrote the document repairs faster from every fault at once,
//! at the JSON path it wrote them at. This check reads the document itself,
//! not an evaluation, so it sees every branch of every `if` and the body of
//! every `each`, and reports, up to Constela's `MAX_DIAGNOSTICS`:
//!
//! - a handler whose action the allowlist does not offer;
//! - a handler on an element that can never carry one: neither a `button`
//!   (whose event must then be a click), nor a form host (a submit), nor an
//!   app host; or on one that is not a form, for an offer with inputs;
//! - a literal `data-view` that names no host;
//! - a literal attribute that would submit a request (an `action`, a
//!   `formaction`, a form method other than `get` or `dialog`, a field named
//!   like the action route's) on an element with no `data-view`, or on a form
//!   host;
//! - an element with no `data-view` whose tag has no view, such as a `section`
//!   or a table, and markdown and code. The parts of a table or of details
//!   (`tr`, `td`, `summary`, …) are not reported: a component may hold one;
//! - a portal.
//!
//! Those are its rules, and all of them. A fault that only the shape of the
//! tree around an element reveals (a `div` inside a paragraph) is left to
//! `lower`.
//!
//! What only evaluation decides (a computed `data-view`, a payload's values,
//! the attributes an expression yields) is left to `lower`, which a page
//! calls on every render anyway.

use crate::Action;
use autumn_constela::ast::{Expr, Node, Prop};
use autumn_constela::policy::{canonical_attr, canonical_event};
use autumn_constela::{Diagnostic, Document, MAX_DIAGNOSTICS};
use serde_json::Value;

use super::allow::needs_form;
use super::error::{LowerError, codes, excerpt};
use super::host::{BUILTIN, MARKER, RESERVED};
use super::lowering::Lowering;
use super::web_only::{self, submits};

/// The deepest the check descends. Validation has walked the same tree
/// already; this keeps the check bounded when an app parses with raised
/// limits.
const MAX_CHECK_DEPTH: usize = 256;

/// Check `document` against `lowering`.
pub fn check<A: Action>(document: &Document, lowering: &Lowering<'_, A>) -> Result<(), LowerError> {
    let program = document.program();
    let mut checker = Checker {
        lowering,
        diagnostics: Vec::new(),
        truncated: false,
    };
    checker.node(&program.view, "view".to_owned(), 0);
    for (name, component) in &program.components {
        checker.node(&component.view, format!("components.{name}.view"), 0);
    }
    if checker.truncated {
        checker.diagnostics.push(Diagnostic::new(
            "",
            codes::LIMIT,
            format!(
                "the check stopped after {MAX_DIAGNOSTICS} problems; fix these and check again to see the rest"
            ),
        ));
    }
    LowerError::many(checker.diagnostics).map_or(Ok(()), Err)
}

/// What a `data-view` marker names, as far as the document says statically.
enum Marker<'d> {
    /// No marker.
    None,
    /// A literal name.
    Named(&'d str),
    /// A computed value, known only at evaluation.
    Computed,
}

struct Checker<'l, 'a, A> {
    lowering: &'l Lowering<'a, A>,
    diagnostics: Vec<Diagnostic>,
    truncated: bool,
}

impl<A: Action> Checker<'_, '_, A> {
    fn report(&mut self, path: String, code: &'static str, message: String) {
        if self.diagnostics.len() >= MAX_DIAGNOSTICS {
            self.truncated = true;
            return;
        }
        self.diagnostics.push(Diagnostic::new(path, code, message));
    }

    fn node(&mut self, node: &Node, path: String, depth: usize) {
        if depth > MAX_CHECK_DEPTH {
            self.report(
                path,
                codes::TOO_DEEP,
                format!("the check stops {MAX_CHECK_DEPTH} levels deep"),
            );
            return;
        }
        let below = depth.saturating_add(1);
        match node {
            Node::Element {
                tag,
                props,
                children,
                ..
            } => {
                self.element(tag, props, &path);
                for (index, child) in children.iter().enumerate() {
                    self.node(child, format!("{path}.children[{index}]"), below);
                }
            }
            Node::If {
                then, otherwise, ..
            } => {
                self.node(then, format!("{path}.then"), below);
                if let Some(otherwise) = otherwise {
                    self.node(otherwise, format!("{path}.else"), below);
                }
            }
            Node::Each { body, .. } => self.node(body, format!("{path}.body"), below),
            Node::Component { children, .. } => {
                for (index, child) in children.iter().enumerate() {
                    self.node(child, format!("{path}.children[{index}]"), below);
                }
            }
            Node::Portal { .. } => self.report(
                path,
                codes::PORTAL,
                "a portal names a place in the host page, which a lowered view has no place \
                 for; put its content in the body"
                    .to_owned(),
            ),
            Node::Island { content, .. }
            | Node::Suspense { content, .. }
            | Node::ErrorBoundary { content, .. } => {
                // A fallback is never rendered on the server, so it never
                // lowers.
                self.node(content, format!("{path}.content"), below);
            }
            Node::Markdown { .. } => {
                self.report(path, codes::WEB_ONLY, web_only::message("markdown"));
            }
            Node::Code { .. } => {
                self.report(path, codes::WEB_ONLY, web_only::message("a code block"));
            }
            Node::Text { .. } | Node::Slot { .. } => {}
        }
    }

    fn element(&mut self, tag: &str, props: &std::collections::BTreeMap<String, Prop>, path: &str) {
        let before = self.diagnostics.len();
        let mut marker = Marker::None;
        for (key, prop) in props {
            if canonical_attr(key) != MARKER {
                continue;
            }
            marker = match prop {
                Prop::Value(Expr::Lit {
                    value: Value::String(name),
                }) => Marker::Named(name),
                _ => Marker::Computed,
            };
            if let Marker::Named(name) = marker
                && !self.is_host(name)
            {
                self.report(
                    format!("{path}.props.{key}"),
                    codes::HOST_UNKNOWN,
                    format!("data-view={:?} names no host", excerpt(name)),
                );
            }
        }

        if matches!(marker, Marker::None | Marker::Named("form")) {
            for (key, prop) in props {
                if let Prop::Value(Expr::Lit {
                    value: Value::String(value),
                }) = prop
                    && let Some(why) =
                        submits(&tag.to_ascii_lowercase(), &canonical_attr(key), value)
                {
                    self.report(
                        format!("{path}.props.{key}"),
                        codes::FORM_SUBMIT,
                        format!("{key}={:?}: {why}", excerpt(value)),
                    );
                }
            }
        }

        for (key, prop) in props {
            let Prop::Handler(handler) = prop else {
                continue;
            };
            if self.lowering.actions.get(&handler.action).is_none() {
                self.report(
                    format!("{path}.props.{key}.action"),
                    codes::ACTION_NOT_ALLOWED,
                    format!(
                        "action {:?} is not offered by this page; {}",
                        excerpt(&handler.action),
                        self.lowering.actions.listing()
                    ),
                );
            }
            let event = canonical_event(&handler.event);
            let offer = self.lowering.actions.get(&handler.action);
            let refusal = match marker {
                Marker::Named("form") => (event != "submit")
                    .then(|| format!("a form lowers a submit, not {:?}", excerpt(&event))),
                Marker::Named(name) if BUILTIN.contains(&name) => {
                    Some(format!("the built-in host {name:?} cannot carry a binding"))
                }
                // An app host takes any binding; an unknown name is reported
                // above, and a computed one is known only at evaluation.
                Marker::Computed => None,
                Marker::Named(_) => offer
                    .is_some_and(super::allow::Offer::needs_form)
                    .then(|| needs_form(&handler.action)),
                Marker::None
                    if tag.eq_ignore_ascii_case("button")
                        && event == "click"
                        && offer.is_some_and(super::allow::Offer::needs_form) =>
                {
                    Some(needs_form(&handler.action))
                }
                Marker::None if tag.eq_ignore_ascii_case("button") => (event != "click")
                    .then(|| format!("a button lowers a click, not {:?}", excerpt(&event))),
                Marker::None => Some(format!(
                    "a binding on <{}> cannot lower; only a button or an app host carries one",
                    excerpt(tag)
                )),
            };
            if let Some(why) = refusal {
                self.report(format!("{path}.props.{key}"), codes::BINDING_UNLOWERED, why);
            }
        }

        // One fault is enough for an element: a repair of a sharper one
        // above changes the element anyway.
        let tag = tag.to_ascii_lowercase();
        if matches!(marker, Marker::None)
            && self.diagnostics.len() == before
            && !web_only::TAGS.contains(&tag.as_str())
            && !web_only::PART_TAGS.contains(&tag.as_str())
        {
            let what = format!("<{}>", excerpt(&tag));
            self.report(path.to_owned(), codes::WEB_ONLY, web_only::message(&what));
        }
    }

    /// Whether `name` is a built-in or registered host.
    fn is_host(&self, name: &str) -> bool {
        !RESERVED.contains(&name)
            && (BUILTIN.contains(&name) || self.lowering.hosts.contains_key(name))
    }
}
