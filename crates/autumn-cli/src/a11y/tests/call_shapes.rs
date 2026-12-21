//! Call shapes from issue #2666.

use super::*;

// ── Call shapes from issue #2666 ───────────────────────────────────────

#[test]
fn a_turbofish_call_is_a_call_edge() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup { html! { (sidebar::<Html>()) } }

            fn sidebar<T>() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("views.rs", src)]),
        vec!["GET /a".to_owned()]
    );
}

#[test]
fn a_module_qualified_turbofish_call_is_a_call_edge() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup { html! { (views::sidebar::<Vec<Box<dyn Fn() -> u8>>>()) } }

            fn sidebar<T>() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("views.rs", src)]),
        vec!["GET /a".to_owned()]
    );
}

#[test]
fn a_type_qualified_turbofish_call_is_not_resolved() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup { html! { (Widget::render::<Html>()) } }

            fn render<T>() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

#[test]
fn a_turbofish_type_is_not_a_call() {
    // `Vec::<u8>::new()` calls `new` on a type, not a free fn `Vec`.
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup { let _v = Vec::<u8>::new(); html! { span { "a" } } }

            fn new() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

#[test]
fn a_function_passed_by_name_is_a_call_edge() {
    let src = r#"
            #[get("/a")]
            async fn a(rows: Vec<Row>) -> Markup {
                let cells: Vec<Markup> = rows.into_iter().map(render_row).collect();
                html! { @for c in cells { (c) } }
            }

            fn render_row(r: Row) -> Markup { html! { img src="/x.png"; } }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("views.rs", src)]),
        vec!["GET /a".to_owned()]
    );
}

#[test]
fn a_module_qualified_function_passed_by_name_is_a_call_edge() {
    let src = r#"
            #[get("/a")]
            async fn a(rows: Vec<Row>) -> Markup {
                html! { (rows.iter().map_or_else(empty, views::render_row)) }
            }

            fn render_row(r: Row) -> Markup { html! { img src="/x.png"; } }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("views.rs", src)]),
        vec!["GET /a".to_owned()]
    );
}

#[test]
fn a_type_qualified_function_passed_by_name_is_not_resolved() {
    let src = r#"
            #[get("/a")]
            async fn a(rows: Vec<Row>) -> Markup { html! { (rows.iter().map(Widget::render)) } }

            fn render(r: Row) -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

#[test]
fn a_name_in_a_larger_argument_is_not_passed_by_name() {
    // `render_row + 1` and `&render_row` are values, not a fn passed on.
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup { html! { (total(render_row + 1)) (show(&render_row)) } }

            fn render_row() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

#[test]
fn a_macro_argument_is_not_passed_by_name() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup { html! { (format!("{}", render_row)) } }

            fn render_row() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

#[test]
fn a_for_loop_binding_shadows_a_function_passed_by_name() {
    let src = r#"
            #[get("/a")]
            async fn a(rows: Vec<Markup>) -> Markup {
                let mut out = Vec::new();
                for render_row in rows { out.push(render_row); }
                html! { span { "a" } }
            }

            fn render_row() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

#[test]
fn a_match_arm_binding_shadows_a_function_passed_by_name() {
    let src = r#"
            #[get("/a")]
            async fn a(row: Option<Markup>) -> Markup {
                let mut out = Vec::new();
                match row { Some(render_row) => out.push(render_row), None => {} }
                html! { span { "a" } }
            }

            fn render_row() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

#[test]
fn a_nested_helper_called_by_its_enclosing_fn_is_a_call_edge() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                fn row() -> Markup { html! { img src="/x.png"; } }
                html! { (row()) }
            }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("views.rs", src)]),
        vec!["GET /a".to_owned()]
    );
}

#[test]
fn a_nested_helper_can_call_its_sibling() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                fn outer() -> Markup { inner() }
                fn inner() -> Markup { html! { img src="/x.png"; } }
                html! { (outer()) }
            }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("views.rs", src)]),
        vec!["GET /a".to_owned()]
    );
}

#[test]
fn a_nested_helper_shadows_a_free_fn_of_the_same_name() {
    // `a` calls its own clean `sidebar`, not the free one with the defect.
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                fn sidebar() -> Markup { html! { span { "clean" } } }
                html! { (sidebar()) }
            }

            fn sidebar() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

#[test]
fn same_named_nested_helpers_in_two_handlers_stay_apart() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                fn row() -> Markup { html! { img src="/x.png"; } }
                html! { (row()) }
            }

            #[get("/b")]
            async fn b() -> Markup {
                fn row() -> Markup { html! { span { "clean" } } }
                html! { (row()) }
            }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("views.rs", src)]),
        vec!["GET /a".to_owned()]
    );
}

#[test]
fn a_helper_in_an_inner_block_stays_unresolved() {
    // An item in an inner block is visible in that block only, and this
    // scan does not track blocks.
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                { fn row() -> Markup { html! { img src="/x.png"; } } }
                html! { (row()) }
            }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

#[test]
fn a_call_gated_on_an_on_feature_is_a_call_edge() {
    assert_eq!(
        routes_with_features(CFG_GATED, &["admin"]),
        vec!["GET /a".to_owned()]
    );
}

#[test]
fn a_call_gated_with_no_known_features_is_kept() {
    // No manifest: the predicate is unknown, so the edge stays.
    assert_eq!(
        routes_of_only_finding(&[("views.rs", CFG_GATED)]),
        vec!["GET /a".to_owned()]
    );
}

#[test]
fn a_call_gated_on_an_unknown_predicate_is_kept() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                #[cfg(target_os = "linux")]
                sidebar();
                html! { span { "a" } }
            }

            fn sidebar() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert_eq!(routes_with_features(src, &[]), vec!["GET /a".to_owned()]);
}

#[test]
fn a_gated_statement_drops_only_its_own_calls() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                #[cfg(not(feature = "db"))]
                let side = clean();
                let main = sidebar();
                html! { (main) }
            }

            fn clean() -> Markup { html! { span { "clean" } } }
            fn sidebar() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert_eq!(
        routes_with_features(src, &["db"]),
        vec!["GET /a".to_owned()]
    );
}

#[test]
fn a_gated_match_arm_is_not_a_call_edge() {
    let src = r#"
            #[get("/a")]
            async fn a(k: Kind) -> Markup {
                match k {
                    #[cfg(feature = "admin")]
                    Kind::Admin => sidebar(),
                    _ => html! { span { "a" } },
                }
            }

            fn sidebar() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_with_features(src, &[]).is_empty());
}

#[test]
fn a_gated_if_else_drops_both_branches() {
    let src = r#"
            #[get("/a")]
            async fn a(x: bool) -> Markup {
                #[cfg(feature = "admin")]
                if x { clean() } else { sidebar() }
                html! { span { "a" } }
            }

            fn clean() -> Markup { html! { span { "clean" } } }
            fn sidebar() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_with_features(src, &[]).is_empty());
}

const MANIFEST: &str = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n\
        [features]\ndefault = [\"db\"]\ndb = []\nadmin = []\nbilling = []\n\n\
        [dependencies]\nredis = { version = \"1\", optional = true }\n";

#[test]
fn requested_features_split_on_commas() {
    let selection = CargoFeatures {
        features: vec!["admin, billing".to_owned()],
        ..CargoFeatures::default()
    };
    let on = enabled_features(MANIFEST, &selection, &BTreeSet::new()).expect("a package");
    assert!(
        on.contains("db") && on.contains("admin") && on.contains("billing"),
        "{on:?}"
    );
    assert!(!on.contains("redis"), "{on:?}");
}

#[test]
fn all_features_turns_on_optional_dependencies() {
    let selection = CargoFeatures {
        all: true,
        ..CargoFeatures::default()
    };
    let on = enabled_features(MANIFEST, &selection, &BTreeSet::new()).expect("a package");
    for name in ["db", "admin", "billing", "redis"] {
        assert!(on.contains(name), "{name} is off: {on:?}");
    }
}

#[test]
fn a_virtual_workspace_manifest_decides_no_feature() {
    let manifest = "[workspace]\nmembers = [\"app\"]\n";
    assert!(enabled_features(manifest, &CargoFeatures::default(), &BTreeSet::new()).is_none());
}

#[test]
fn an_impl_for_in_a_body_does_not_hide_later_calls() {
    // `impl … for …` has no `in`: it binds nothing.
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                impl Render for Row { fn render(&self) -> Markup { html! {} } }
                html! { (sidebar()) }
            }

            fn sidebar() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("views.rs", src)]),
        vec!["GET /a".to_owned()]
    );
}

#[test]
fn a_higher_ranked_bound_does_not_hide_later_calls() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                fn apply<F>(f: F) where F: for<'x> Fn(&'x str) {}
                html! { (sidebar()) }
            }

            fn sidebar() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("views.rs", src)]),
        vec!["GET /a".to_owned()]
    );
}

#[test]
fn a_gated_generic_nested_fn_is_skipped_whole() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                #[cfg(feature = "admin")]
                fn helper<A, B>(a: A) -> Markup { sidebar() }
                html! { span { "a" } }
            }

            fn sidebar() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_with_features(src, &[]).is_empty());
}

#[test]
fn a_gated_let_with_a_generic_type_is_skipped_whole() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                #[cfg(feature = "admin")]
                let m: HashMap<K, V> = sidebar();
                html! { span { "a" } }
            }

            fn sidebar() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_with_features(src, &[]).is_empty());
}

#[test]
fn a_gated_fn_item_is_not_indexed() {
    // One of the two `sidebar`s is off, so the call is no longer ambiguous.
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup { html! { (sidebar()) } }

            #[cfg(feature = "admin")]
            fn sidebar() -> Markup { html! { span { "admin" } } }
            #[cfg(not(feature = "admin"))]
            fn sidebar() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert_eq!(routes_with_features(src, &[]), vec!["GET /a".to_owned()]);
}

#[test]
fn a_gated_route_is_not_listed() {
    let src = r#"
            #[cfg(feature = "admin")]
            #[get("/admin")]
            async fn admin() -> Markup { html! { img src="/x.png"; } }
        "#;
    let report = report_with_features(&[("views.rs", src)], &[]);
    assert!(report.routes.is_empty(), "{:?}", report.routes);
    assert_eq!(report.findings.len(), 1, "the finding stays");
}

#[test]
fn a_matches_pattern_is_not_passed_by_name() {
    let src = r#"
            #[get("/a")]
            async fn a(x: Option<u8>) -> Markup {
                let _ = matches!(x, Some(render_row));
                html! { span { "a" } }
            }

            fn render_row() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

#[test]
fn a_match_guard_call_is_still_a_call_edge() {
    let src = r#"
            #[get("/a")]
            async fn a(x: Option<u8>) -> Markup {
                match x { Some(v) if is_ready(v) => html! {}, _ => html! {} }
            }

            fn is_ready(v: u8) -> bool { let _ = html! { img src="/x.png"; }; true }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("views.rs", src)]),
        vec!["GET /a".to_owned()]
    );
}

#[test]
fn no_default_features_turns_the_defaults_off() {
    let selection = CargoFeatures {
        features: vec!["admin".to_owned()],
        all: false,
        no_default: true,
    };
    let on = enabled_features(MANIFEST, &selection, &BTreeSet::new()).expect("a package");
    assert!(on.contains("admin") && !on.contains("db"), "{on:?}");
}

#[test]
fn no_default_features_still_expands_an_explicit_default() {
    // Cargo turns on `default` and its members when `--features default`
    // is asked for, even with `--no-default-features`.
    let selection = CargoFeatures {
        features: vec!["default".to_owned()],
        all: false,
        no_default: true,
    };
    let on = enabled_features(MANIFEST, &selection, &BTreeSet::new()).expect("a package");
    assert!(on.contains("default") && on.contains("db"), "{on:?}");
}

#[test]
fn all_features_with_no_default_features_turns_on_default() {
    let selection = CargoFeatures {
        features: Vec::new(),
        all: true,
        no_default: true,
    };
    let on = enabled_features(MANIFEST, &selection, &BTreeSet::new()).expect("a package");
    assert!(on.contains("default") && on.contains("db"), "{on:?}");
}

#[test]
fn all_features_skips_an_optional_dependency_named_by_dep() {
    // `dep:redis` suppresses the implicit `redis` feature, so Cargo's
    // `--all-features` does not turn it on.
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n\
            [features]\nadmin = [\"dep:redis\"]\n\n\
            [dependencies]\nredis = { version = \"1\", optional = true }\n";
    let selection = CargoFeatures {
        all: true,
        ..CargoFeatures::default()
    };
    let on = enabled_features(manifest, &selection, &BTreeSet::new()).expect("a package");
    assert!(on.contains("admin") && !on.contains("redis"), "{on:?}");
}

#[test]
fn all_features_turns_on_target_optional_dependencies() {
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n\
            [target.'cfg(unix)'.dependencies]\nnix = { version = \"1\", optional = true }\n";
    let selection = CargoFeatures {
        all: true,
        ..CargoFeatures::default()
    };
    let on = enabled_features(manifest, &selection, &BTreeSet::new()).expect("a package");
    assert!(on.contains("nix"), "{on:?}");
}

#[test]
fn a_closure_tuple_pattern_shadows_a_function_passed_by_name() {
    let src = r#"
            #[get("/a")]
            async fn a(rows: Vec<(u32, Row)>) -> Markup {
                html! { @for x in rows.iter().map(|(id, row)| cell(*id, row)) { (x) } }
            }

            fn row(r: &Row) -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

#[test]
fn a_closure_tuple_struct_pattern_shadows_a_function_passed_by_name() {
    let src = r#"
            #[get("/a")]
            async fn a(rows: Vec<Wrapper>) -> Markup {
                let n: usize = rows.iter().map(|Wrapper(row)| row.len()).sum();
                html! { (n) }
            }

            fn row() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

#[test]
fn a_struct_pattern_match_arm_shadows_a_function_passed_by_name() {
    let src = r#"
            #[get("/a")]
            async fn a(ev: Msg) -> Markup {
                match ev {
                    Msg::Row { row } => html! { (render(row)) },
                    Msg::Wrapped { inner: Some(row) } | Msg::Other { row } => html! { (render(row)) },
                    _ => html! {},
                }
            }

            fn row() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

#[test]
fn a_std_path_passed_by_name_is_not_resolved() {
    let src = r#"
            #[get("/a")]
            async fn a(names: Vec<String>) -> Markup {
                let _t: Vec<&str> = names.iter().map(String::as_str).map(str::trim).collect();
                let _n: Vec<u32> = names.iter().map(|_| 1u8).map(u32::from).collect();
                names.into_iter().for_each(std::mem::drop);
                html! { span { "a" } }
            }

            fn trim() -> Markup { html! { img src="/x.png"; } }
            fn from() -> Markup { html! { img src="/x.png"; } }
            fn drop() -> Markup { html! { img src="/x.png"; } }
        "#;
    let report = report_for(&[("views.rs", src)]);
    assert_eq!(report.findings.len(), 3, "{:?}", report.findings);
    for finding in &report.findings {
        assert!(finding.routes.is_empty(), "{finding:?}");
    }
}

#[test]
fn an_inner_block_helper_shadows_a_body_level_one() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                fn row() -> Markup { html! { img src="/x.png"; } }
                { fn row() -> Markup { html! { span { "clean" } } } html! { (row()) } }
            }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

#[test]
fn an_inner_block_helper_shadows_a_free_fn() {
    let src = r#"
            #[get("/a")]
            async fn a(x: bool) -> Markup {
                if x { fn sidebar() -> Markup { html! { span { "clean" } } } html! { (sidebar()) } } else { html! {} }
            }

            fn sidebar() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

/// A handler with one gated statement `stmt` that calls `admin`.
fn gated(stmt: &str) -> String {
    format!(
        r#"
            #[get("/a")]
            async fn a(x: Page) -> Markup {{
                #[cfg(feature = "admin")]
                {stmt}
                html! {{ span {{ "a" }} }}
            }}

            fn admin() -> Markup {{ html! {{ img src="/x.png"; }} }}
            "#
    )
}

#[test]
fn a_gated_statement_is_skipped_past_its_generics_closures_and_patterns() {
    for stmt in [
        "let m: HashMap<String, Markup> = admin();",
        "let f = |a, b| admin();",
        "let v = foo::<A, B>(admin());",
        "let Ctx { .. } = admin();",
        "for Row { id } in rows { admin(); }",
        "if let Foo { a } = x { admin(); }",
        "let y = unsafe { a() } + admin();",
    ] {
        let src = gated(stmt);
        assert!(routes_with_features(&src, &[]).is_empty(), "{stmt}");
    }
}

#[test]
fn a_gated_struct_pattern_arm_is_skipped_whole() {
    let src = r#"
            #[get("/a")]
            async fn a(x: Page) -> Markup {
                match x {
                    #[cfg(feature = "admin")]
                    Page::Admin { user } => admin(user),
                    _ => html! {},
                }
            }

            fn admin(u: User) -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_with_features(src, &[]).is_empty());
}

#[test]
fn markup_in_a_gated_nested_fn_is_not_the_handler_s() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                #[cfg(feature = "admin")]
                fn unused() -> Markup { html! { img src="/x.png"; } }
                html! { span { "a" } }
            }
        "#;
    assert!(routes_with_features(src, &[]).is_empty());
}

#[test]
fn a_gated_arm_does_not_exclude_the_next_arm() {
    let src = r#"
            #[get("/a")]
            async fn a(x: Kind) -> Markup {
                match x {
                    #[cfg(feature = "admin")]
                    Kind::Admin => clean(),
                    _ => html! { img src="/x.png"; },
                }
            }

            fn clean() -> Markup { html! { span { "clean" } } }
        "#;
    assert_eq!(routes_with_features(src, &[]), vec!["GET /a".to_owned()]);
}

/// A handler whose `match` has one gated arm `arm`, then an active arm
/// with a defect.
fn gated_arm(arm: &str) -> String {
    format!(
        r#"
            #[get("/a")]
            async fn a(x: Page) -> Markup {{
                match x {{
                    #[cfg(feature = "admin")]
                    {arm}
                    _ => html! {{ img src="/x.png"; }},
                }}
            }}

            fn clean() -> Markup {{ html! {{ span {{ "clean" }} }} }}
            "#
    )
}

#[test]
fn a_gated_arm_ends_at_its_own_end_for_every_pattern_shape() {
    for arm in [
        "Page::Admin => clean(),",
        "Page::Admin | Page::Legacy => clean(),",
        "Page::Admin { user } if user.active => clean(),",
        "Page::Admin(a, b) if a < b => clean(),",
        "Page::Admin => { clean() }",
        "Page::Admin => foo::<A, B>(clean()),",
        "Page::Admin => rows.map(|a, b| clean()),",
        "Page::Admin => { rows }.into_iter().map(clean).count(),",
    ] {
        let src = gated_arm(arm);
        assert_eq!(
            routes_with_features(&src, &[]),
            vec!["GET /a".to_owned()],
            "{arm}"
        );
    }
}

#[test]
fn a_method_chain_after_a_gated_arm_block_is_skipped() {
    let src = r#"
            #[get("/a")]
            async fn a(x: Page, rows: Vec<Row>) -> Markup {
                match x {
                    #[cfg(feature = "admin")]
                    Page::Admin => { rows }.into_iter().map(sidebar).count(),
                    _ => html! { span { "a" } },
                }
            }

            fn sidebar(r: Row) -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_with_features(src, &[]).is_empty());
}

#[test]
fn markup_in_a_gated_guarded_arm_is_not_the_handler_s() {
    let src = r#"
            #[get("/a")]
            async fn a(x: Page) -> Markup {
                match x {
                    #[cfg(feature = "admin")]
                    Page::Admin { user } if user.active => html! { img src="/x.png"; },
                    _ => html! { span { "a" } },
                }
            }
        "#;
    assert!(routes_with_features(src, &[]).is_empty());
}

#[test]
fn a_gated_statement_with_a_bitwise_or_still_ends_at_its_comma() {
    // A `|` after an operand is not a closure; the field ends at its `,`.
    let src = r#"
            #[get("/a")]
            async fn a(a: u8, b: u8) -> Markup {
                let _f = Flags {
                    #[cfg(feature = "admin")]
                    mask: a | b,
                    page: html! { img src="/x.png"; },
                };
                html! { span { "a" } }
            }
        "#;
    assert_eq!(routes_with_features(src, &[]), vec!["GET /a".to_owned()]);
}

#[test]
fn a_gated_generic_impl_is_skipped_whole() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup { html! { (sidebar()) } }

            #[cfg(feature = "admin")]
            impl<A, B> Render for Pair<A, B> { fn render(&self) -> Markup { sidebar() } }

            fn sidebar() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert_eq!(routes_with_features(src, &[]), vec!["GET /a".to_owned()]);
}

#[test]
fn markup_in_a_gated_statement_is_not_the_handler_s() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                #[cfg(feature = "admin")]
                let _x = html! { img src="/x.png"; };
                html! { span { "a" } }
            }
        "#;
    assert!(routes_with_features(src, &[]).is_empty());
}

#[test]
fn a_module_qualified_call_skips_a_local_helper() {
    // `views::sidebar()` names the free fn, not the uncalled local one.
    let local_bad = r#"
            #[get("/a")]
            async fn a() -> Markup {
                fn sidebar() -> Markup { html! { img src="/x.png"; } }
                html! { (views::sidebar()) }
            }

            fn sidebar() -> Markup { html! { span { "clean" } } }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", local_bad)]).is_empty());
    let free_bad = r#"
            #[get("/a")]
            async fn a() -> Markup {
                fn sidebar() -> Markup { html! { span { "clean" } } }
                html! { (views::sidebar()) }
            }

            fn sidebar() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("views.rs", free_bad)]),
        vec!["GET /a".to_owned()]
    );
}

#[test]
fn a_local_binding_does_not_shadow_a_module_qualified_call() {
    let src = r#"
            #[get("/a")]
            async fn a(sidebar: bool) -> Markup { html! { (views::sidebar()) } }

            fn sidebar() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("views.rs", src)]),
        vec!["GET /a".to_owned()]
    );
}

#[test]
fn the_manifest_default_features_gate_call_edges() {
    let dir = cfg_crate();
    assert!(routes_in(dir.path(), &CargoFeatures::default()).is_empty());
}

#[test]
fn a_requested_feature_turns_a_gated_call_edge_on() {
    let dir = cfg_crate();
    let features = CargoFeatures {
        features: vec!["admin".to_owned()],
        ..CargoFeatures::default()
    };
    assert_eq!(routes_in(dir.path(), &features), vec!["GET /a".to_owned()]);
}

#[test]
fn all_features_turns_every_gated_call_edge_on() {
    let dir = cfg_crate();
    let features = CargoFeatures {
        all: true,
        ..CargoFeatures::default()
    };
    assert_eq!(routes_in(dir.path(), &features), vec!["GET /a".to_owned()]);
}

#[test]
fn a_scan_root_below_the_manifest_still_reads_it() {
    let dir = cfg_crate();
    assert!(routes_in(&dir.path().join("src"), &CargoFeatures::default()).is_empty());
}

#[test]
fn a_nested_fn_declaration_is_not_a_call_edge() {
    // Declaring a function inside a handler is not calling it, and neither
    // is it calling what that function calls.
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                fn never_called() -> Markup { sidebar() }
                html! { span { "hi" } }
            }

            fn sidebar() -> Markup { html! { img src="/logo.png"; } }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

#[test]
fn a_macro_rules_template_is_not_an_ambiguous_definition() {
    // A `fn` inside a `macro_rules!` body is a template, not a definition.
    // Indexing it would make the real helper look defined twice and drop
    // the call edge to it.
    let src = r#"
            macro_rules! decl {
                () => { fn sidebar() -> Markup { html! { span { "gen" } } } };
            }

            #[get("/a")]
            async fn a() -> Markup { html! { (sidebar()) } }

            fn sidebar() -> Markup { html! { img src="/logo.png"; } }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("views.rs", src)]),
        vec!["GET /a".to_owned()]
    );
}

#[test]
fn two_handlers_sharing_a_path_do_not_share_findings() {
    // Paths are declared, not mounted, so two handlers can legitimately
    // declare the same one. Counting by the display key would report the
    // clean handler as failing.
    let src = r#"
            #[get("/a")]
            async fn one() -> Markup { html! { img src="/logo.png"; } }

            #[get("/a")]
            async fn two() -> Markup { html! { span { "ok" } } }
        "#;
    let report = report_for(&[("views.rs", src)]);
    let rows: Vec<_> = report
        .routes
        .iter()
        .map(|r| (r.handler.as_str(), r.findings, r.status))
        .collect();
    assert_eq!(rows, vec![("one", 1, "fail"), ("two", 0, "pass")]);
    assert_eq!(report.summary.routes_failing, 1);
}

#[test]
fn two_fns_on_one_line_do_not_steal_each_others_findings() {
    // Line-range containment alone ties on single-line functions; the
    // finding belongs to whichever function actually encloses its column.
    let src = concat!(
        "#[get(\"/a\")] fn a() -> Markup { html! { span {} } } ",
        "fn b() -> Markup { html! { img src=\"/x.png\"; } }",
    );
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

#[test]
fn a_route_attribute_does_not_leak_past_a_non_fn_item() {
    // An attribute binds to the item that follows it. When that item is not
    // a function, the route must not attach to the next function instead.
    let src = r#"
            #[get("/a")]
            extern "C" { }

            pub async fn helper() -> Markup { html! { img src="/x.png"; } }
        "#;
    let report = report_for(&[("views.rs", src)]);
    assert!(report.routes.is_empty(), "{:?}", report.routes);
    assert!(
        report.findings[0].routes.is_empty(),
        "{:?}",
        report.findings
    );
}

#[test]
fn a_leading_crate_override_is_not_read_as_the_path() {
    // `#[get(crate = "…", "/a")]` puts a string literal before the path.
    let src = r#"
            #[get(crate = "autumn_web", "/a")]
            async fn a() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("views.rs", src)]),
        vec!["GET /a".to_owned()]
    );
}

#[test]
fn every_http_route_macro_is_recognised() {
    let src = r#"
            #[get("/a")] async fn a() -> Markup { html! { span {} } }
            #[post("/b")] async fn b() -> Markup { html! { span {} } }
            #[put("/c")] async fn c() -> Markup { html! { span {} } }
            #[patch("/d")] async fn d() -> Markup { html! { span {} } }
            #[delete("/e")] async fn e() -> Markup { html! { span {} } }
            #[static_get("/f")] async fn f() -> Markup { html! { span {} } }
        "#;
    let keys: Vec<String> = report_for(&[("views.rs", src)])
        .routes
        .iter()
        .map(|r| format!("{} {}", r.method, r.path))
        .collect();
    assert_eq!(
        keys,
        vec![
            "GET /a",
            "POST /b",
            "PUT /c",
            "PATCH /d",
            "DELETE /e",
            "GET /f",
        ]
    );
}

#[test]
fn one_handler_can_serve_several_routes() {
    let src = r#"
            #[get("/a")]
            #[post("/a")]
            async fn a() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("views.rs", src)]),
        vec!["GET /a".to_owned(), "POST /a".to_owned()]
    );
}

#[test]
fn route_conformance_points_at_the_handler_line() {
    let src = "\n\n#[get(\"/a\")]\nasync fn a() -> Markup { html! { span {} } }\n";
    let report = report_for(&[("views.rs", src)]);
    assert_eq!(report.routes[0].line, 4);
}

#[test]
fn an_unrouted_finding_still_fails_the_build() {
    // Attribution reports; it never gates. A defect in a partial no route
    // reaches must still fail CI.
    let src = r#"fn orphan() -> Markup { html! { img src="/l.png"; } }"#;
    let report = report_for(&[("partials.rs", src)]);
    assert_eq!(report.summary.unrouted, 1);
    assert_ne!(report.exit_code(false), 0, "{report:?}");
}

#[test]
fn unrouted_findings_serialize_an_empty_route_list() {
    // The key must not vanish for exactly the findings a consumer most
    // needs to notice.
    let src = r#"fn orphan() -> Markup { html! { img src="/l.png"; } }"#;
    let json = serde_json::to_string(&report_for(&[("partials.rs", src)])).unwrap();
    assert!(json.contains(r#""routes":[]"#), "{json}");
}

#[test]
fn wcag_rollup_splits_multi_criterion_rules() {
    let src = r#"
            fn view() -> Markup {
                html! { img src="/logo.png"; input type="text" name="email"; }
            }
        "#;
    let report = report_for(&[("views.rs", src)]);
    let rollup: Vec<_> = report
        .wcag
        .iter()
        .map(|c| (c.criterion.as_str(), c.findings))
        .collect();
    // `label` maps to three criteria; each is reported on its own.
    assert_eq!(
        rollup,
        vec![("1.1.1", 1), ("1.3.1", 1), ("3.3.2", 1), ("4.1.2", 1),]
    );
    assert_eq!(report.wcag[0].rules, vec!["image-alt"]);
    for criterion in &report.wcag[1..] {
        assert_eq!(criterion.rules, vec!["label"], "{criterion:?}");
    }
}

#[test]
fn wcag_rollup_is_empty_when_clean() {
    let src = r#"fn view() -> Markup { html! { img src="/l.png" alt="Logo"; } }"#;
    assert!(report_for(&[("views.rs", src)]).wcag.is_empty());
}

#[test]
fn text_output_names_failing_routes_and_criteria() {
    let src = r#"
            #[get("/settings")]
            async fn settings() -> Markup { html! { img src="/logo.png"; } }
        "#;
    let text = format_text(&report_for(&[("views.rs", src)]), false);
    assert!(
        text.contains("1 route(s) discovered, 1 carrying findings"),
        "{text}"
    );
    assert!(text.contains("\n  failing routes:\n"), "{text}");
    assert!(
        text.contains("    GET /settings (settings) — 1 finding(s)"),
        "{text}"
    );
    assert!(
        text.contains("\n  WCAG success criteria breached:\n"),
        "{text}"
    );
    assert!(
        text.contains("    WCAG 1.1.1 — 1 finding(s) [image-alt]"),
        "{text}"
    );
    assert!(
        text.contains("1 total, 0 not reached by any route"),
        "{text}"
    );
    assert!(text.contains("Result: FAIL"), "{text}");
}

#[test]
fn text_output_passes_clean() {
    let src = r#"fn view() -> Markup { html! { img src="/l.png" alt="Logo"; } }"#;
    let text = format_text(&report_for(&[("views.rs", src)]), false);
    assert!(
        text.contains("0 route(s) discovered, 0 carrying findings"),
        "{text}"
    );
    assert!(
        text.contains("Result: PASS — no accessibility violations in raw html! markup."),
        "{text}"
    );
}

#[test]
fn route_attribution_ignores_cfg_test_handlers() {
    // A `#[cfg(test)]` handler is test scaffolding: it must not appear in
    // the route manifest, mirroring the scanner's cfg(test) skip.
    let src = r#"
            #[cfg(test)]
            mod tests {
                #[get("/fixture")]
                async fn fixture() -> Markup { html! { img src="/logo.png"; } }
            }
        "#;
    let report = report_for(&[("views.rs", src)]);
    assert!(report.routes.is_empty(), "{:?}", report.routes);
    assert!(report.findings.is_empty(), "{:?}", report.findings);
}
