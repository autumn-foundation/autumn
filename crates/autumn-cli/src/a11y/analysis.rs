//! The WCAG rules over parsed markup.

use std::collections::BTreeSet;

use super::markup::{
    AttrValue, Element, Node, attr_is_present_name, has_alt_marker, is_presentational,
};
use super::report::Rule;
use super::scanner::Scan;

// ── Analysis ───────────────────────────────────────────────────────────────

/// Analyze one `html!` block's node tree, applying every rule.
pub(super) fn analyze_block(nodes: &[Node], file: &str, scan: &mut Scan) {
    let mut label_fors = BTreeSet::new();
    let mut dynamic_label_for = false;
    collect_labels(nodes, &mut label_fors, &mut dynamic_label_for);
    let block = BlockLabels {
        fors: &label_fors,
        dynamic_for: dynamic_label_for,
    };
    walk(nodes, file, &block, false, scan);
}

/// Gather every `<label for="…">` literal in the block, and note whether any
/// label's `for` is a splice (which makes association unresolvable).
pub(super) fn collect_labels(nodes: &[Node], fors: &mut BTreeSet<String>, dynamic: &mut bool) {
    for node in nodes {
        match node {
            Node::Element(el) => {
                // A label in a hidden subtree is out of the accessibility tree and
                // names nothing. A spliced `aria-hidden=(…)` counts as not hidden.
                if is_hidden(el) {
                    continue;
                }
                if el.name.eq_ignore_ascii_case("label") {
                    match el.attr("for") {
                        // An empty `<label for=..>` names nothing, so it must not
                        // satisfy the association. A spliced body still counts.
                        Some(AttrValue::Literal(v)) if label_provides_name(el) => {
                            fors.insert(v.clone());
                        }
                        Some(AttrValue::Dynamic) if label_provides_name(el) => *dynamic = true,
                        _ => {}
                    }
                }
                collect_labels(&el.children, fors, dynamic);
            }
            // A splice can label only a control it is a direct sibling of; `walk`
            // handles that. Recording it here would let `p { (user.name) }`
            // exempt every control in the block.
            Node::Dynamic { .. } | Node::Text(_) => {}
        }
    }
}

/// The labels of one `html!` block, the same for every node in it.
pub(super) struct BlockLabels<'a> {
    /// Static `<label for="…">` ids collected across the block.
    fors: &'a BTreeSet<String>,
    /// A `<label for=(…)>` with a spliced target exists in the block.
    dynamic_for: bool,
}

/// Label-association context threaded through the rule walk.
pub(super) struct LabelCtx<'a> {
    /// Static `<label for="…">` ids collected across the block.
    fors: &'a BTreeSet<String>,
    /// A `<label for=(…)>` with a dynamic (spliced) target exists somewhere in
    /// the block — it could associate with any control, so it is block-wide.
    dynamic_for: bool,
    /// A splice that is a DIRECT SIBLING of the control could render a `<label>`
    /// fragment for it — sibling-scoped, recomputed per node list.
    sibling_splice: bool,
    /// We are inside a `<label>` that provides a name (which wraps the control).
    in_named_label: bool,
}

/// Recursively apply rules, tracking whether we are inside a `<label>` that
/// provides a name (so a control it wraps is considered labeled).
pub(super) fn walk(
    nodes: &[Node],
    file: &str,
    block: &BlockLabels<'_>,
    in_named_label: bool,
    scan: &mut Scan,
) {
    // Only a splice in this sibling list could render a `<label>` for a control
    // here; one nested in another element must not exempt these controls.
    let sibling_splice = nodes
        .iter()
        .any(|n| matches!(n, Node::Dynamic { splice: true }));
    let ctx = LabelCtx {
        fors: block.fors,
        dynamic_for: block.dynamic_for,
        sibling_splice,
        in_named_label,
    };
    for node in nodes {
        let Node::Element(el) = node else {
            continue;
        };
        // A hidden element and its subtree are out of the accessibility tree.
        if is_hidden(el) {
            continue;
        }
        apply_rules(el, file, &ctx, scan);
        let child_named_label =
            in_named_label || (el.name.eq_ignore_ascii_case("label") && label_provides_name(el));
        walk(&el.children, file, block, child_named_label, scan);
    }
}

pub(super) fn apply_rules(el: &Element, file: &str, ctx: &LabelCtx, scan: &mut Scan) {
    match el.name.to_ascii_lowercase().as_str() {
        // As axe `image-alt`: an `alt` (`alt=""` is decorative), an aria name, a
        // non-empty `title`, or a presentational role names an image.
        "img"
            if !has_alt_marker(el)
                && !el.has_aria_name()
                && !el.has_title_name()
                && !is_presentational(el) =>
        {
            scan.push(Rule::ImageAlt, "img", el.line, el.column, file);
        }
        name @ ("input" | "select" | "textarea") => {
            check_field(el, name, file, ctx, scan);
        }
        "button" if !named_content(el) => {
            scan.push(Rule::ButtonName, "button", el.line, el.column, file);
        }
        "a" if el.has_attr("href") && !named_content(el) => {
            scan.push(Rule::LinkName, "a", el.line, el.column, file);
        }
        _ => {}
    }
}

/// Rule 2: a form control needs an associated label or accessible name.
pub(super) fn check_field(el: &Element, name: &str, file: &str, ctx: &LabelCtx, scan: &mut Scan) {
    // These input types need no label. A spliced `type=(…)` could be one of them,
    // so it is skipped too.
    if name == "input" {
        match el.attr("type") {
            Some(AttrValue::Literal(ty))
                if ["hidden", "submit", "button", "reset", "image"]
                    .contains(&ty.to_ascii_lowercase().as_str()) =>
            {
                return;
            }
            Some(AttrValue::Dynamic) => return,
            _ => {}
        }
    }
    if el.has_aria_name() || el.has_title_name() || ctx.in_named_label {
        return;
    }
    match el.attr("id") {
        // A spliced `<label for=(…)>` anywhere in the block, or a sibling splice,
        // could label this id: the association is unresolvable, so skip.
        Some(AttrValue::Literal(id)) => {
            if ctx.fors.contains(id) || ctx.dynamic_for || ctx.sibling_splice {
                return;
            }
        }
        // A spliced id cannot be matched to a label.
        Some(AttrValue::Dynamic) => return,
        _ => {}
    }
    scan.push(Rule::Label, name, el.line, el.column, file);
}

/// Whether an element has an accessible name from its own attributes or content:
/// an `aria-label`/`aria-labelledby` on the control itself, or — among the
/// descendants that are not hidden from the accessibility tree — visible text, a
/// dynamic (spliced) body, or a named child image. A dynamic subtree is
/// unresolvable, so it is treated as named (skip rather than misfire).
pub(super) fn named_content(el: &Element) -> bool {
    el.has_aria_name() || el.has_title_name() || content_provides_name(&el.children)
}

/// Whether an element is hidden from the accessibility tree, either via a
/// literal `aria-hidden="true"` or via the native boolean `hidden` attribute.
/// Per ARIA/HTML such a subtree contributes nothing to an ancestor's accessible
/// name and its controls need no name. A dynamic/spliced `aria-hidden=(…)` or
/// `hidden=(…)` is unresolvable and treated as *not* hidden (conservative —
/// don't suppress a name on an unresolved splice); `aria-hidden="false"` or an
/// absent attribute are likewise not hidden. A present static `hidden` — bare
/// (`hidden`) or with any literal value (`hidden="until-found"`) — counts as
/// hidden, matching HTML's boolean-attribute semantics.
pub(super) fn is_hidden(el: &Element) -> bool {
    let aria_hidden = matches!(
        el.attr("aria-hidden"),
        Some(AttrValue::Literal(v)) if v.eq_ignore_ascii_case("true")
    );
    let native_hidden = matches!(
        el.attr("hidden"),
        Some(AttrValue::Boolean | AttrValue::Literal(_))
    );
    aria_hidden || native_hidden
}

/// Whether descendant content contributes an accessible name to an enclosing
/// control: a dynamic (spliced) node, non-empty visible text, or a named
/// `<img>`. Subtrees hidden via a literal `aria-hidden="true"` or a native
/// boolean `hidden` are excluded — per ARIA/HTML their text does not count
/// toward the ancestor's accessible name.
pub(super) fn content_provides_name(nodes: &[Node]) -> bool {
    nodes.iter().any(|n| match n {
        // An `@`-control head renders nothing itself: its bodies were parsed out.
        Node::Dynamic { splice } => *splice,
        Node::Text(t) => !t.trim().is_empty(),
        Node::Element(e) if is_hidden(e) => false,
        Node::Element(e) => {
            // A descendant's own aria name or `title` counts in name-from-content.
            e.has_aria_name()
                || e.has_title_name()
                || (e.name.eq_ignore_ascii_case("img") && attr_is_present_name(e.attr("alt")))
                || content_provides_name(&e.children)
        }
    })
}

/// Whether a `<label>` provides an accessible name to a control (whether it
/// wraps the control or associates via `for`). This uses the SAME accessible-
/// name walk as buttons and links (`content_provides_name`): visible text or a
/// dynamic (spliced) body counts, a named child `<img alt>` counts, and an
/// `aria-hidden="true"` subtree does NOT — its text is not an accessible name.
pub(super) fn label_provides_name(el: &Element) -> bool {
    content_provides_name(&el.children)
}
