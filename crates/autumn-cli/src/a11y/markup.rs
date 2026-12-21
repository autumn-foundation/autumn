//! The maud markup model and node parser.

use proc_macro2::{Delimiter, TokenStream, TokenTree};

use super::markup_control::{skip_control, skip_let, skip_match};
use super::markup_element::{literal_text, parse_element};

// ── Maud markup model ──────────────────────────────────────────────────────

/// A parsed attribute value.
#[derive(Debug, Clone)]
pub(super) enum AttrValue {
    /// A static string literal, e.g. `alt="logo"` → `logo`.
    Literal(String),
    /// A spliced/runtime value, e.g. `alt=(expr)` — unresolvable.
    Dynamic,
    /// A boolean/presence-only or optional attribute, e.g. `disabled`,
    /// `required[cond]`.
    Boolean,
}

/// A parsed HTML attribute.
#[derive(Debug, Clone)]
pub(super) struct Attr {
    pub(super) name: String,
    pub(super) value: AttrValue,
}

/// A parsed HTML element (best-effort).
#[derive(Debug, Clone)]
pub(super) struct Element {
    pub(super) name: String,
    pub(super) line: usize,
    /// 0-based column of the element, used only to pick the innermost enclosing
    /// function when two of them share a line.
    pub(super) column: usize,
    pub(super) attrs: Vec<Attr>,
    pub(super) children: Vec<Node>,
}

impl Element {
    /// The value of the first attribute named `name` (ASCII-case-insensitive).
    pub(super) fn attr(&self, name: &str) -> Option<&AttrValue> {
        self.attrs
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(name))
            .map(|a| &a.value)
    }

    /// Whether an attribute named `name` is present in any form.
    pub(super) fn has_attr(&self, name: &str) -> bool {
        self.attr(name).is_some()
    }

    /// Whether this element carries a non-empty `aria-label`/`aria-labelledby`.
    /// A spliced value counts as a name (unresolvable → assume present).
    pub(super) fn has_aria_name(&self) -> bool {
        ["aria-label", "aria-labelledby"]
            .iter()
            .any(|n| attr_is_present_name(self.attr(n)))
    }

    /// Whether this element carries a non-empty `title`. Per the ARIA
    /// accessible-name computation `title` is a last-resort name source, so a
    /// control (or descendant) with a non-empty/dynamic `title` is named. A
    /// spliced `title=(…)` counts (unresolvable → assume present).
    pub(super) fn has_title_name(&self) -> bool {
        attr_is_present_name(self.attr("title"))
    }
}

/// Whether an element is removed from the accessibility tree by an explicit
/// presentational role (`role="presentation"`/`role="none"`). A spliced
/// `role=(…)` is unresolvable and could be one of those, so it is treated as
/// presentational (non-failing convention — skip rather than misfire). Note this
/// is only honored for non-focusable elements (e.g. `<img>`): ARIA conflict
/// resolution restores the implicit role on focusable controls, so it is not
/// applied to `<button>`/`<a href>`/form controls.
pub(super) fn is_presentational(el: &Element) -> bool {
    match el.attr("role") {
        Some(AttrValue::Dynamic) => true,
        Some(AttrValue::Literal(r)) => {
            let r = r.to_ascii_lowercase();
            r == "presentation" || r == "none"
        }
        _ => false,
    }
}

/// Whether an attribute value supplies a non-empty accessible name: a spliced
/// value (unresolvable → assume present) or a string literal that is non-blank
/// after `.trim()`. A whitespace-only literal (`aria-label="   "`, `title=" "`,
/// `alt="  "`) collapses to an empty accessible name — mirroring how text nodes
/// are trimmed — so it does NOT count as a present name.
pub(super) fn attr_is_present_name(value: Option<&AttrValue>) -> bool {
    match value {
        Some(AttrValue::Dynamic) => true,
        Some(AttrValue::Literal(s)) => !s.trim().is_empty(),
        _ => false,
    }
}

/// Whether an `<img>` carries an `alt` that is a valid decorative marker or a
/// real textual name. An explicitly empty `alt=""` is the accepted decorative
/// marker (kept clean). A literal `alt` counts as a name only when it is
/// non-blank after `.trim()`: a whitespace-only `alt="   "` collapses to an
/// empty accessible name and is neither a name nor a valid decorative marker, so
/// it does NOT satisfy the check. A dynamic/boolean `alt` is unresolvable and
/// treated as present (non-failing convention).
pub(super) fn has_alt_marker(el: &Element) -> bool {
    match el.attr("alt") {
        None => false,
        // Exact-empty is decorative; otherwise it must be non-blank after trim.
        Some(AttrValue::Literal(s)) => s.is_empty() || !s.trim().is_empty(),
        Some(_) => true,
    }
}

/// A parsed markup node.
#[derive(Debug, Clone)]
pub(super) enum Node {
    Element(Element),
    /// A non-empty static text node.
    Text(String),
    /// A splice `(expr)` or a control block — an unresolvable dynamic value.
    /// `splice` records whether it is a genuine `(expr)`/`[..]` splice (which
    /// could render a `<label>` fragment beside a control) rather than an
    /// `@`-control head; only the former marks a block as possibly-labeled.
    Dynamic {
        splice: bool,
    },
}

/// Parse a maud markup token stream into a best-effort node list.
pub(super) fn parse_markup(stream: &TokenStream) -> Vec<Node> {
    let trees: Vec<TokenTree> = stream.clone().into_iter().collect();
    parse_nodes(&trees)
}

pub(super) fn parse_nodes(trees: &[TokenTree]) -> Vec<Node> {
    let mut nodes = Vec::new();
    let mut i = 0;
    while i < trees.len() {
        match &trees[i] {
            TokenTree::Ident(_) => {
                let (element, next) = parse_element(trees, i);
                nodes.push(Node::Element(element));
                i = next;
            }
            TokenTree::Literal(lit) => {
                let text = literal_text(lit);
                if !text.trim().is_empty() {
                    nodes.push(Node::Text(text));
                }
                i += 1;
            }
            // A leading `.`/`#` is maud's implicit `div`: `.input { … }` renders
            // `<div class="input">`. The token after it is a value, not a tag.
            TokenTree::Punct(p) if matches!(p.as_char(), '#' | '.') => {
                let (element, next) = parse_element(trees, i);
                nodes.push(Node::Element(element));
                i = next;
            }
            TokenTree::Punct(p) if p.as_char() == '@' => {
                // Control flow: its blocks are still analyzed. It is not a splice,
                // so it never marks the block as possibly labeled.
                nodes.push(Node::Dynamic { splice: false });
                if matches!(trees.get(i + 1), Some(TokenTree::Ident(id)) if *id == "match") {
                    // The `@match` brace group is an arm list, not markup: an arm
                    // pattern like `input => …` is not an element.
                    i = skip_match(trees, i + 2, &mut nodes);
                } else if matches!(trees.get(i + 1), Some(TokenTree::Ident(id)) if *id == "let") {
                    // `@let` binds a Rust expression: a brace group in it
                    // (`Field { input: true }`) is a struct literal, never markup.
                    i = skip_let(trees, i + 2);
                } else {
                    i = skip_control(trees, i + 1, &mut nodes);
                }
            }
            TokenTree::Group(g) => {
                if g.delimiter() == Delimiter::Brace {
                    nodes.extend(parse_markup(&g.stream()));
                } else {
                    // A `(expr)` or `[..]` splice could render a `<label>` beside a control.
                    nodes.push(Node::Dynamic { splice: true });
                }
                i += 1;
            }
            TokenTree::Punct(_) => i += 1,
        }
    }
    nodes
}
