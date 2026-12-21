//! Hidden controls and the sources of an accessible name.

use super::*;

// ── aria-hidden on the control itself ───────────────────────────────────

#[test]
fn aria_hidden_button_needs_no_name() {
    // A `<button aria-hidden="true">` is out of the accessibility tree.
    let src = wrap(r#"button aria-hidden="true" { }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn aria_hidden_link_needs_no_name() {
    let src = wrap(r#"a href="/x" aria-hidden="true" { }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn aria_hidden_img_needs_no_alt() {
    let src = wrap(r#"img src="x.png" aria-hidden="true";"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn aria_hidden_subtree_control_is_exempt() {
    // A control nested inside an `aria-hidden="true"` subtree is hidden too.
    let src = wrap(r#"div aria-hidden="true" { input type="text"; }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn visible_sibling_of_aria_hidden_control_still_flagged() {
    // The hidden button is exempt; the visible empty button beside it is not.
    let src = wrap(r#"button aria-hidden="true" { } button { }"#);
    assert_eq!(
        rule_ids(&src),
        vec!["button-name"],
        "{:?}",
        findings_for(&src)
    );
}

#[test]
fn dynamic_aria_hidden_control_is_still_checked() {
    // A spliced `aria-hidden=(…)` counts as not hidden.
    let src = wrap(r"button aria-hidden=(flag) { }");
    assert_eq!(
        rule_ids(&src),
        vec!["button-name"],
        "{:?}",
        findings_for(&src)
    );
}

// ── native boolean `hidden` attribute ───────────────────────────────────

#[test]
fn native_hidden_button_needs_no_name() {
    // A `<button hidden>` is out of the accessibility tree.
    let src = wrap(r"button hidden { }");
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn native_hidden_subtree_control_is_exempt() {
    // A control inside a `hidden` subtree is hidden too.
    let src = wrap(r"div hidden { input; }");
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn native_hidden_with_literal_value_needs_no_name() {
    // HTML treats `hidden` with any value as hidden.
    let src = wrap(r#"button hidden="until-found" { }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn button_without_hidden_still_flagged() {
    // A nameless button without `hidden` is still flagged.
    let src = wrap(r"button { }");
    assert_eq!(
        rule_ids(&src),
        vec!["button-name"],
        "{:?}",
        findings_for(&src)
    );
}

#[test]
fn visible_subtree_control_without_hidden_still_flagged() {
    // A `<div>` without `hidden` does not hide its input.
    let src = wrap(r"div { input; }");
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

#[test]
fn dynamic_hidden_control_is_still_checked() {
    // A spliced `hidden=(…)` counts as not hidden.
    let src = wrap(r"button hidden=(flag) { }");
    assert_eq!(
        rule_ids(&src),
        vec!["button-name"],
        "{:?}",
        findings_for(&src)
    );
}

// ── title as a last-resort accessible name ──────────────────────────────

#[test]
fn button_with_title_is_clean() {
    // Per the ARIA accessible-name computation `title` is a last-resort name.
    let src = wrap(r#"button title="Close" { }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn button_with_empty_title_is_flagged() {
    // An empty `title` provides no name, so the button is still flagged.
    let src = wrap(r#"button title="" { }"#);
    assert_eq!(
        rule_ids(&src),
        vec!["button-name"],
        "{:?}",
        findings_for(&src)
    );
}

#[test]
fn link_with_title_is_clean() {
    let src = wrap(r#"a href="/x" title="Home" { }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn input_with_title_is_clean() {
    let src = wrap(r#"input type="text" title="Full name";"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn input_with_empty_title_is_flagged() {
    let src = wrap(r#"input type="text" title="";"#);
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

// ── img named via aria/title/role, not just alt ─────────────────────────

#[test]
fn img_with_aria_label_is_clean() {
    // An `<img>` named by `aria-label` needs no `alt`.
    let src = wrap(r#"img src="x.png" aria-label="Logo";"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn img_with_presentation_role_is_clean() {
    // A decorative `role="presentation"`/`role="none"` image needs no alt.
    let src = wrap(r#"img src="divider.png" role="presentation";"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
    let src = wrap(r#"img src="divider.png" role="none";"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn img_with_dynamic_role_is_clean() {
    // A spliced `role=(…)` is unresolvable and could be presentational — skip.
    let src = wrap(r"img src=(s) role=(r);");
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn img_with_title_is_clean() {
    let src = wrap(r#"img src="x.png" title="Logo";"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn img_with_no_name_source_is_still_flagged() {
    // Baseline: an image with a non-presentational role and no name is caught.
    let src = wrap(r#"img src="x.png" role="img";"#);
    assert_eq!(
        rule_ids(&src),
        vec!["image-alt"],
        "{:?}",
        findings_for(&src)
    );
}

// ── name from a descendant's aria-label ──────────────────────────────────

#[test]
fn button_named_by_child_aria_label_is_clean() {
    // A descendant's `aria-label` contributes to the name-from-content walk.
    let src = wrap(r#"button { span aria-label="Close" { } }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn button_with_nameless_child_is_still_flagged() {
    // A child with no name of its own leaves the button nameless.
    let src = wrap(r"button { span { } }");
    assert_eq!(
        rule_ids(&src),
        vec!["button-name"],
        "{:?}",
        findings_for(&src)
    );
}

// ── sibling-scoped splice suppression (not block-wide) ──────────────────

#[test]
fn nested_splice_does_not_suppress_unrelated_control() {
    // A splice nested in another element (`p { (user.name) }`) does not exempt a
    // control elsewhere in the block.
    let src = wrap(r#"p { (user.name) } input type="text" id="email";"#);
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

#[test]
fn direct_sibling_splice_still_suppresses_nested_control() {
    // A splice that is a direct sibling of the control, even one level deep, could
    // render its `<label>`.
    let src = wrap(r#"div { (field_label) input type="text" id="email"; }"#);
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn multiple_findings_across_one_block() {
    let src = wrap(r#"img src="a.png"; button { } a href="/x" { }"#);
    assert_eq!(
        rule_ids(&src),
        vec!["button-name", "image-alt", "link-name"]
    );
}

#[test]
fn json_report_is_keyed_to_wcag() {
    let src = wrap(r#"img src="x.png";"#);
    let mut scan = Scan::default();
    scan_source(&src, "view.rs", &mut scan);
    let report = Report::from_scan(scan);
    let json = serde_json::to_string(&report).unwrap();
    assert!(json.contains("\"wcag\":\"1.1.1\""), "{json}");
    assert!(json.contains("\"severity\":\"Serious\""), "{json}");
    assert!(json.contains("\"rule_id\":\"image-alt\""), "{json}");
}
