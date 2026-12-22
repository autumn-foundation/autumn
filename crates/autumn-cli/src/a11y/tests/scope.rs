//! Non-maud `html!`, the end-to-end run and test-scaffolding skips.

use super::*;

// ── non-maud html! (JSX/Yew island) is skipped, not misparsed ───────────

#[test]
fn jsx_html_button_is_skipped() {
    // A JSX-style `html!` body (Yew) is skipped, not misread as maud.
    let src = wrap(r"<button>{label}</button>");
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn jsx_html_div_input_is_skipped() {
    // A JSX island with self-closing tags (`<input/>`) is likewise skipped.
    let src = wrap(r"<div><input/></div>");
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn real_maud_button_still_analyzed_after_jsx_skip() {
    // The JSX skip does not silence real maud: an empty `button { }` is flagged.
    let src = wrap(r"button { }");
    assert_eq!(
        rule_ids(&src),
        vec!["button-name"],
        "{:?}",
        findings_for(&src)
    );
}

#[test]
fn maud_comparison_in_if_head_is_not_misread_as_jsx() {
    // A `<` comparison in a control head is not a JSX tag, so the body is still
    // scanned.
    let src = wrap(r"@if count < limit { input; }");
    assert_eq!(rule_ids(&src), vec!["label"], "{:?}", findings_for(&src));
}

#[test]
fn maud_greater_than_comparison_is_not_misread_as_jsx() {
    // `@if a > b { button { } }`: `>` is a comparison, not a self-closing tag.
    // The body is scanned and the empty button flagged.
    let src = wrap(r"@if a > b { button { } }");
    assert_eq!(
        rule_ids(&src),
        vec!["button-name"],
        "{:?}",
        findings_for(&src)
    );
}

#[test]
fn jsx_close_tag_is_still_skipped() {
    // A JSX closing tag `</button>` marks the body as non-maud — skipped.
    let src = wrap(r"<button>{label}</button>");
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

#[test]
fn jsx_self_closing_tag_is_still_skipped() {
    // A JSX self-closing tag `<input/>` marks the body as non-maud — skipped.
    let src = wrap(r"<input/>");
    assert!(findings_for(&src).is_empty(), "{:?}", findings_for(&src));
}

// ── End-to-end: red project → fix → green ──────────────────────────────

#[test]
fn end_to_end_red_then_green() {
    let dir = tempfile::tempdir().unwrap();
    let view = dir.path().join("view.rs");

    // Red: an alt-less image in raw `html!`.
    std::fs::write(&view, wrap(r#"img src="/logo.png";"#)).unwrap();
    let opts = A11yVerifyOptions {
        format: OutputFormat::Text,
        strict: false,
    };
    assert_eq!(run_in(dir.path(), opts), 1, "red project must fail CI");

    // Fix: add the alt attribute (or switch to Img::new).
    std::fs::write(&view, wrap(r#"img src="/logo.png" alt="Logo";"#)).unwrap();
    assert_eq!(run_in(dir.path(), opts), 0, "fixed project must pass CI");
}

#[test]
fn exit_code_zero_when_clean() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("view.rs"), wrap(r#"button { "Ok" }"#)).unwrap();
    let opts = A11yVerifyOptions {
        format: OutputFormat::Json,
        strict: false,
    };
    assert_eq!(run_in(dir.path(), opts), 0);
}

#[test]
fn nonexistent_scan_root_fails_hard() {
    // An unreadable scan root fails rather than passing with zero findings.
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("does-not-exist");
    let opts = A11yVerifyOptions {
        format: OutputFormat::Text,
        strict: false,
    };
    assert_eq!(
        run_in(&missing, opts),
        1,
        "an unreadable scan root must fail, not report an empty clean audit"
    );
}

#[test]
fn empty_but_readable_root_passes() {
    // An empty but readable directory passes.
    let dir = tempfile::tempdir().unwrap();
    let opts = A11yVerifyOptions {
        format: OutputFormat::Text,
        strict: false,
    };
    assert_eq!(run_in(dir.path(), opts), 0);
}

// ── Test-scaffolding skips (issue #1934) ───────────────────────────────

#[test]
fn defect_in_inline_cfg_test_module_is_not_flagged() {
    // A defect in `#[cfg(test)] mod tests` is not flagged; a product defect in the
    // same file still is.
    let src = r#"
            fn view() { let _ = html! { img src="product.png"; }; }
            #[cfg(test)]
            mod tests {
                fn t() { let _ = html! { img src="scaffold.png"; }; }
            }
        "#;
    let f = findings_for(src);
    assert_eq!(f.len(), 1, "only the product defect should flag: {f:?}");
    assert_eq!(f[0].rule_id, "image-alt");
}

#[test]
fn defect_in_inline_cfg_test_fn_is_not_flagged() {
    // The `#[cfg(test)]` skip also covers a bare test `fn`, not just `mod`.
    let src = r"
            #[cfg(test)]
            fn helper() { let _ = html! { button { } }; }
        ";
    assert!(findings_for(src).is_empty(), "{:?}", findings_for(src));
}

#[test]
fn cfg_not_test_module_is_still_scanned() {
    // `#[cfg(not(test))]` is production code and is still flagged.
    let src = r#"
            #[cfg(not(test))]
            mod prod {
                fn v() { let _ = html! { img src="x.png"; }; }
            }
        "#;
    let f = findings_for(src);
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(f[0].rule_id, "image-alt");
}

#[test]
fn defect_under_tests_subdir_is_skipped_but_flagged_at_root() {
    // The `tests/` skip is relative to the scan root: the same defect is ignored
    // under `tests/` but flagged at the root, where a fixture dir is scanned.
    let dir = tempfile::tempdir().unwrap();
    let opts = A11yVerifyOptions {
        format: OutputFormat::Text,
        strict: false,
    };

    let tests_dir = dir.path().join("tests");
    std::fs::create_dir(&tests_dir).unwrap();
    std::fs::write(tests_dir.join("view.rs"), wrap(r#"img src="x.png";"#)).unwrap();
    assert_eq!(
        run_in(dir.path(), opts),
        0,
        "a defect under a tests/ subdir must not be flagged",
    );

    std::fs::write(dir.path().join("view.rs"), wrap(r#"img src="x.png";"#)).unwrap();
    assert_eq!(
        run_in(dir.path(), opts),
        1,
        "the same defect at the scan root must be flagged",
    );
}
