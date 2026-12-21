//! `cfg_attr` and condition blocks.

use super::*;

// ── cfg_attr and condition blocks (issue #3458) ───────────────────────

/// A handler whose one statement carries `attr`, and calls `admin`.
fn attr_stmt(attr: &str) -> String {
    format!(
        r#"
            #[get("/a")]
            async fn a() -> Markup {{
                {attr}
                let side = admin();
                html! {{ span {{ "a" }} }}
            }}

            fn admin() -> Markup {{ html! {{ img src="/x.png"; }} }}
            "#
    )
}

#[test]
fn a_cfg_attr_that_injects_a_false_cfg_drops_the_statement() {
    let src = attr_stmt(r#"#[cfg_attr(feature = "db", cfg(feature = "admin"))]"#);
    assert!(routes_with_features(&src, &["db"]).is_empty());
}

#[test]
fn a_cfg_attr_whose_condition_is_false_keeps_the_statement() {
    let src = attr_stmt(r#"#[cfg_attr(feature = "db", cfg(feature = "admin"))]"#);
    assert_eq!(routes_with_features(&src, &[]), vec!["GET /a".to_owned()]);
}

#[test]
fn a_cfg_attr_that_injects_a_true_cfg_keeps_the_statement() {
    let src = attr_stmt(r#"#[cfg_attr(feature = "db", cfg(feature = "admin"))]"#);
    assert_eq!(
        routes_with_features(&src, &["db", "admin"]),
        vec!["GET /a".to_owned()]
    );
}

#[test]
fn a_nested_cfg_attr_drops_the_statement() {
    let src = attr_stmt(
        r#"#[cfg_attr(feature = "db", cfg_attr(feature = "db", cfg(feature = "admin")))]"#,
    );
    assert!(routes_with_features(&src, &["db"]).is_empty());
}

#[test]
fn a_cfg_attr_that_injects_no_cfg_keeps_the_statement() {
    let src = attr_stmt(r#"#[cfg_attr(feature = "db", allow(unused))]"#);
    assert_eq!(
        routes_with_features(&src, &["db"]),
        vec!["GET /a".to_owned()]
    );
}

#[test]
fn a_false_cfg_after_other_injected_attrs_drops_the_statement() {
    for attr in [
        r#"#[cfg_attr(feature = "db", allow(unused), cfg(feature = "admin"))]"#,
        r#"#[cfg_attr(all(feature = "db", not(feature = "x")), cfg(feature = "admin"))]"#,
        r#"#[cfg_attr(feature = "db", cfg(not(feature = "db")))]"#,
        r#"#[cfg(feature = "db")] #[cfg_attr(feature = "db", cfg(feature = "admin"))]"#,
    ] {
        let src = attr_stmt(attr);
        assert!(routes_with_features(&src, &["db"]).is_empty(), "{attr}");
    }
}

#[test]
fn a_cfg_attr_drops_a_match_arm() {
    let arm = r#"
            #[get("/a")]
            async fn a(k: Kind) -> Markup {
                match k {
                    #[cfg_attr(feature = "db", cfg(feature = "admin"))]
                    Kind::Admin => admin(),
                    _ => html! { span { "a" } },
                }
            }

            fn admin() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_with_features(arm, &["db"]).is_empty());
}

#[test]
fn a_cfg_attr_drops_a_field() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                let v = Row {
                    #[cfg_attr(feature = "db", cfg(feature = "admin"))]
                    side: admin(),
                    id: 1,
                };
                html! { span { "a" } }
            }

            fn admin() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_with_features(src, &["db"]).is_empty());
}

#[test]
fn markup_under_a_cfg_attr_false_cfg_is_not_the_handler_s() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                #[cfg_attr(feature = "db", cfg(feature = "admin"))]
                let _x = html! { img src="/x.png"; };
                html! { span { "a" } }
            }
        "#;
    assert!(routes_with_features(src, &["db"]).is_empty());
}

/// A handler with a gated arm `arm` whose body holds the bad markup.
fn gated_markup_arm(arm: &str) -> String {
    format!(
        r#"
            #[get("/a")]
            async fn a(x: Page) -> Markup {{
                match x {{
                    #[cfg(feature = "admin")]
                    {arm}
                    _ => html! {{ span {{ "a" }} }},
                }}
            }}
            "#
    )
}

#[test]
fn a_block_used_as_a_condition_does_not_end_a_gated_arm() {
    for arm in [
        r#"Kind::Admin => if { enabled() } { html! { img src="/x.png"; } } else { clean() },"#,
        r#"Kind::Admin => while { more() } { html! { img src="/x.png"; } },"#,
        r#"Kind::Admin => match { pick() } { _ => html! { img src="/x.png"; } },"#,
        r#"Kind::Admin => if a && { b() } { html! { img src="/x.png"; } } else { clean() },"#,
        r#"Kind::Admin => if let Some(v) = { get() } { html! { img src="/x.png"; } } else { clean() },"#,
        r#"Kind::Admin => if x { a() } else if { c() } { html! { img src="/x.png"; } } else { clean() },"#,
        r#"Kind::Admin => if !{ c() } { html! { img src="/x.png"; } } else { clean() },"#,
    ] {
        let src = gated_markup_arm(arm);
        assert!(routes_with_features(&src, &[]).is_empty(), "{arm}");
    }
}

#[test]
fn a_block_used_as_a_condition_does_not_end_a_gated_statement() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                #[cfg(feature = "admin")]
                if { enabled() } { let _x = html! { img src="/x.png"; }; }
                html! { span { "a" } }
            }
        "#;
    assert!(routes_with_features(src, &[]).is_empty());
}

#[test]
fn a_keyword_block_in_a_condition_does_not_end_a_gated_statement() {
    for cond in [
        "if unsafe { f() }",
        "if const { true }",
        "while unsafe { f() }",
        "match unsafe { f() }",
    ] {
        let src = format!(
            r#"
                #[get("/a")]
                async fn a() -> Markup {{
                    #[cfg(feature = "admin")]
                    {cond} {{ let _x = html! {{ img src="/x.png"; }}; }}
                    html! {{ span {{ "a" }} }}
                }}
                "#
        );
        assert!(routes_with_features(&src, &[]).is_empty(), "{cond}");
    }
}

#[test]
fn a_plain_if_does_not_swallow_the_next_statement() {
    // `if x { … }` ends at its body. The statement after it is live.
    for stmt in [
        "if x { a(); }",
        "if x == y { a(); }",
        "if f() { a(); }",
        "if x as Vec<u8> { a(); }",
        "if a < b { a(); }",
    ] {
        let src = format!(
            r#"
                #[get("/a")]
                async fn a() -> Markup {{
                    #[cfg(feature = "admin")]
                    {stmt}
                    html! {{ img src="/x.png"; }}
                }}
                "#
        );
        assert_eq!(
            routes_with_features(&src, &[]),
            vec!["GET /a".to_owned()],
            "{stmt}"
        );
    }
}

#[test]
fn two_block_statements_in_a_row_stay_two_statements() {
    // Without a keyword, `{ a } { b }` is two statements.
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                #[cfg(feature = "admin")]
                { a(); }
                { html! { img src="/x.png"; } }
            }
        "#;
    assert_eq!(routes_with_features(src, &[]), vec!["GET /a".to_owned()]);
}

fn unknown_in(features: &[&str]) -> Vec<String> {
    let dir = cfg_crate();
    let selection = CargoFeatures {
        features: features.iter().map(|f| (*f).to_owned()).collect(),
        ..CargoFeatures::default()
    };
    scan_project_with(dir.path(), &selection)
        .unwrap()
        .unknown_features
}

#[test]
fn a_feature_that_no_crate_declares_is_reported() {
    assert_eq!(unknown_in(&["admin", "typo"]), vec!["typo".to_owned()]);
    assert_eq!(unknown_in(&["a,b"]), vec!["a".to_owned(), "b".to_owned()]);
    assert_eq!(unknown_in(&["a b"]), vec!["a".to_owned(), "b".to_owned()]);
    // A repeated name is reported once.
    assert_eq!(unknown_in(&["typo", "typo"]), vec!["typo".to_owned()]);
}

#[test]
fn a_declared_or_qualified_feature_is_not_reported() {
    assert!(unknown_in(&["admin", "db"]).is_empty());
    // A `dep/feature` or `pkg/feature` name is Cargo's, not ours.
    assert!(unknown_in(&["other/admin", "dep:x"]).is_empty());
    assert!(unknown_in(&[]).is_empty());
}

#[test]
fn an_optional_dependency_counts_as_a_declared_feature() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n\
             [dependencies]\nredis = { version = \"1\", optional = true }\n",
    )
    .unwrap();
    std::fs::create_dir(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/lib.rs"), "").unwrap();
    let selection = CargoFeatures {
        features: vec!["redis".to_owned()],
        ..CargoFeatures::default()
    };
    let scan = scan_project_with(dir.path(), &selection).unwrap();
    assert!(
        scan.unknown_features.is_empty(),
        "{:?}",
        scan.unknown_features
    );
}

#[test]
fn no_manifest_means_no_feature_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.rs"), "").unwrap();
    let selection = CargoFeatures {
        features: vec!["typo".to_owned()],
        ..CargoFeatures::default()
    };
    let scan = scan_project_with(dir.path(), &selection).unwrap();
    assert!(scan.unknown_features.is_empty());
}

#[test]
fn an_unknown_feature_warns_but_keeps_the_exit_code() {
    let dir = cfg_crate();
    let opts = || A11yVerifyOptions {
        format: OutputFormat::Text,
        strict: false,
    };
    let plain = run_in_with(dir.path(), opts(), &CargoFeatures::default());
    let typo = CargoFeatures {
        features: vec!["typo".to_owned()],
        ..CargoFeatures::default()
    };
    assert_eq!(run_in_with(dir.path(), opts(), &typo), plain);
}
