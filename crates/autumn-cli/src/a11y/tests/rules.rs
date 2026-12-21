//! The four rules, and aria-hidden subtrees.

use super::*;

// ── Rule 1: image-alt ──────────────────────────────────────────────────

#[test]
fn alt_less_img_is_flagged() {
    let src = wrap(r#"img src="x.png";"#);
    let f = findings_for(&src);
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(f[0].rule_id, "image-alt");
    assert_eq!(f[0].wcag, "1.1.1");
    assert_eq!(f[0].severity, Severity::Serious);
}

#[test]
fn img_with_alt_is_clean() {
    let src = wrap(r#"img src="x.png" alt="A logo";"#);
    assert!(findings_for(&src).is_empty());
}

#[test]
fn img_with_empty_alt_is_clean() {
    // An explicit decorative alt="" is a valid accessible marker.
    let src = wrap(r#"img src="divider.png" alt="";"#);
    assert!(findings_for(&src).is_empty());
}

#[test]
fn img_with_dynamic_alt_is_clean() {
    let src = wrap(r#"img src="x.png" alt=(caption);"#);
    assert!(findings_for(&src).is_empty());
}

#[test]
fn img_with_whitespace_alt_is_flagged() {
    // A whitespace-only `alt` is not a decorative marker; only exact `alt=""` is.
    let src = wrap(r#"img src="x" alt="  ";"#);
    assert_eq!(
        rule_ids(&src),
        vec!["image-alt"],
        "{:?}",
        findings_for(&src)
    );
}

#[test]
fn button_with_whitespace_aria_label_is_flagged() {
    // A whitespace-only static `aria-label="   "` supplies no accessible name.
    let src = wrap(r#"button aria-label="   " { }"#);
    assert_eq!(
        rule_ids(&src),
        vec!["button-name"],
        "{:?}",
        findings_for(&src)
    );
}

#[test]
fn button_with_real_aria_label_is_clean() {
    // A non-blank static `aria-label` is a present accessible name — clean.
    let src = wrap(r#"button aria-label="Close" { }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn input_with_whitespace_title_and_no_label_is_flagged() {
    // A whitespace-only `title` is not a name.
    let src = wrap(r#"input title=" " id="q";"#);
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

// ── Rule 2: label ──────────────────────────────────────────────────────

#[test]
fn unlabeled_input_is_flagged() {
    let src = wrap(r#"input type="text" id="name";"#);
    let f = findings_for(&src);
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(f[0].rule_id, "label");
    assert_eq!(f[0].wcag, "1.3.1 / 3.3.2 / 4.1.2");
    assert_eq!(f[0].element, "input");
}

#[test]
fn input_with_matching_label_for_is_clean() {
    let src = wrap(r#"label for="name" { "Name" } input type="text" id="name";"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn input_with_aria_label_is_clean() {
    let src = wrap(r#"input type="text" aria-label="Search";"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn input_with_empty_aria_label_is_flagged() {
    let src = wrap(r#"input type="text" aria-label="";"#);
    assert_eq!(rule_ids(&src), vec!["label"]);
}

#[test]
fn wrapped_label_with_text_is_clean() {
    let src = wrap(r#"label { "Name" input type="text"; }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn hidden_input_needs_no_label() {
    let src = wrap(r#"input type="hidden" name="_csrf";"#);
    assert!(findings_for(&src).is_empty());
}

#[test]
fn unlabeled_select_and_textarea_are_flagged() {
    let src = wrap(r#"select id="role" { } textarea id="bio" { }"#);
    assert_eq!(rule_ids(&src), vec!["label", "label"]);
}

#[test]
fn input_with_dynamic_id_is_not_flagged() {
    // A spliced id cannot be matched to a label.
    let src = wrap(r#"input type="text" id=(field_id);"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn empty_label_for_does_not_satisfy_association() {
    // An empty `<label for=..>` names nothing, so the control is still flagged.
    let src = wrap(r#"label for="email" { } input type="text" id="email";"#);
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

#[test]
fn labeled_input_via_for_with_text_is_clean() {
    // A `<label for=..>` with real text satisfies the association.
    let src = wrap(r#"label for="email" { "Email" } input type="text" id="email";"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn label_for_with_dynamic_body_is_clean() {
    // A spliced label body is unresolvable and counts as providing a name.
    let src = wrap(r#"label for="email" { (title) } input type="text" id="email";"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn dynamic_for_label_with_empty_body_does_not_satisfy_association() {
    // A spliced-`for` label with an empty body names nothing either.
    let src = wrap(r#"label for=(id) { } input type="text" id="email";"#);
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

#[test]
fn dynamic_for_label_with_dynamic_body_is_clean() {
    // A spliced-`for` label with a spliced body counts as a name.
    let src = wrap(r#"label for=(id) { (title) } input type="text" id="email";"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn dynamic_for_label_with_text_body_is_clean() {
    // A spliced-`for` label with real text provides a name.
    let src = wrap(r#"label for=(id) { "Email" } input type="text" id="email";"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn input_with_dynamic_type_is_not_flagged() {
    // A spliced `type=(…)` may be submit or button, so the input is skipped.
    let src = wrap(r#"input type=(kind) value="Save";"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn input_with_literal_text_type_still_flagged() {
    // A literal text-like type with no label is still flagged.
    let src = wrap(r#"input type="text";"#);
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

#[test]
fn spliced_label_fragment_beside_control_is_not_flagged() {
    // A spliced fragment beside the control could render its `<label for=..>`, so
    // the control counts as possibly labeled.
    let src = wrap(r#"(field_label) input id="email";"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn unlabeled_input_with_no_splice_is_still_flagged() {
    // With no splice in the block, an unlabeled control is still flagged.
    let src = wrap(r#"input id="x";"#);
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

// ── Rule 3: button-name ────────────────────────────────────────────────

#[test]
fn empty_button_is_flagged() {
    let src = wrap(r"button { }");
    let f = findings_for(&src);
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(f[0].rule_id, "button-name");
    assert_eq!(f[0].wcag, "4.1.2");
}

#[test]
fn button_with_text_is_clean() {
    let src = wrap(r#"button { "Save" }"#);
    assert!(findings_for(&src).is_empty());
}

#[test]
fn button_with_aria_label_is_clean() {
    let src = wrap(r#"button aria-label="Close" { }"#);
    assert!(findings_for(&src).is_empty());
}

#[test]
fn icon_button_with_alt_image_is_clean() {
    let src = wrap(r#"button { img src="trash.svg" alt="Delete"; }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn button_with_dynamic_content_is_not_flagged() {
    let src = wrap(r"button { (label_text) }");
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn button_with_only_control_head_is_flagged() {
    // An `@if` head renders no text, so the button is still nameless.
    let src = wrap(r"button { @if disabled { } }");
    let f = findings_for(&src);
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(f[0].rule_id, "button-name");
}

#[test]
fn button_with_real_splice_content_is_clean() {
    // A `(expr)` splice body could render the button's name.
    let src = wrap(r"button { (label) }");
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

// ── Rule 4: link-name ──────────────────────────────────────────────────

#[test]
fn textless_anchor_is_flagged() {
    let src = wrap(r#"a href="/x" { }"#);
    let f = findings_for(&src);
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(f[0].rule_id, "link-name");
    assert_eq!(f[0].wcag, "2.4.4 / 4.1.2");
}

#[test]
fn anchor_with_text_is_clean() {
    let src = wrap(r#"a href="/x" { "About us" }"#);
    assert!(findings_for(&src).is_empty());
}

#[test]
fn anchor_without_href_is_not_flagged() {
    // Rule 4 only fires for anchors that carry an href.
    let src = wrap(r"a { }");
    assert!(findings_for(&src).is_empty());
}

#[test]
fn icon_anchor_with_aria_label_is_clean() {
    let src = wrap(r#"a href="https://example.com" aria-label="GitHub" { }"#);
    assert!(findings_for(&src).is_empty());
}

// ── aria-hidden subtrees don't count toward the accessible name ─────────

#[test]
fn icon_button_with_aria_hidden_glyph_is_flagged() {
    // An `aria-hidden` glyph adds no name, so the button is nameless.
    let src = wrap(r#"button { span aria-hidden="true" { "×" } }"#);
    let f = findings_for(&src);
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(f[0].rule_id, "button-name");
}

#[test]
fn icon_anchor_with_aria_hidden_glyph_is_flagged() {
    let src = wrap(r#"a href="/x" { span aria-hidden="true" { "🔍" } }"#);
    let f = findings_for(&src);
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(f[0].rule_id, "link-name");
}

#[test]
fn button_with_hidden_glyph_and_visible_text_is_clean() {
    // The visible "Close" text still provides an accessible name.
    let src = wrap(r#"button { span aria-hidden="true" { "×" } "Close" }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn button_with_hidden_glyph_and_aria_label_is_clean() {
    // The `aria-label` on the control itself provides the name.
    let src = wrap(r#"button aria-label="Close" { span aria-hidden="true" { "×" } }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn button_with_dynamic_aria_hidden_glyph_is_not_flagged() {
    // A spliced `aria-hidden=(…)` counts as not hidden, so its text still names.
    let src = wrap(r#"button { span aria-hidden=(flag) { "×" } }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn label_with_only_aria_hidden_text_does_not_satisfy_association() {
    // A label whose body is all `aria-hidden` names nothing, so the field is flagged.
    let src = wrap(r#"label for="q" { span aria-hidden="true" { "Search" } } input id="q";"#);
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

#[test]
fn label_with_only_control_head_does_not_satisfy_association() {
    // A label whose body is only an `@if` head names nothing.
    let src = wrap(r#"label for="q" { @if show { } } input id="q";"#);
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

#[test]
fn label_with_alt_image_satisfies_association() {
    // An `<img alt=..>` inside the label names the field.
    let src = wrap(r#"label for="q" { img src="s.svg" alt="Search"; } input id="q";"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn label_with_plain_text_still_satisfies_association() {
    // A `<label for=..>` with visible text names the field.
    let src = wrap(r#"label for="e" { "Email" } input id="e";"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn empty_label_body_still_does_not_satisfy_association() {
    // An empty `<label for=..>` names nothing, so the field is flagged.
    let src = wrap(r#"label for="e" { } input id="e";"#);
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

#[test]
fn label_in_aria_hidden_container_does_not_satisfy_association() {
    // A label inside an `aria-hidden` subtree is out of the accessibility tree and
    // names nothing.
    let src = wrap(r#"div aria-hidden="true" { label for="q" { "Search" } } input id="q";"#);
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

#[test]
fn label_in_visible_container_satisfies_association() {
    // A label in a visible container names the input.
    let src = wrap(r#"div { label for="q" { "Search" } } input id="q";"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}
