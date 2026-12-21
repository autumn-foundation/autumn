//! The AST gate map, inner `#![cfg(…)]` and `cfg_if!`.

use super::*;

// ── AST gate map (issue #3458) ─────────────────────────────────────────

#[test]
fn a_block_after_for_in_does_not_end_a_gated_statement() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                #[cfg(feature = "admin")]
                for x in { xs() } { let _y = html! { img src="/x.png"; }; }
                html! { span { "a" } }
            }
        "#;
    assert!(routes_with_features(src, &[]).is_empty());
}

#[test]
fn a_struct_pattern_in_a_gated_if_let_does_not_end_it() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                #[cfg(feature = "admin")]
                if let Row { id } = { row() } { let _y = html! { img src="/x.png"; }; }
                html! { span { "a" } }
            }
        "#;
    assert!(routes_with_features(src, &[]).is_empty());
}

#[test]
fn a_gated_statement_in_a_custom_macro_is_dropped() {
    for body in [
        // The token reader also reads these two.
        r#"my_macro! { #[cfg(feature = "admin")] let _x = admin(); }"#,
        r#"let _v = my_vec![#[cfg(feature = "admin")] admin(), clean()];"#,
        // Only the AST reads this one right.
        r#"my_macro!(#[cfg(feature = "admin")] for x in { xs() } { admin(); });"#,
        // Not Rust: the token reader reads it.
        r#"tokio::select! { #[cfg(feature = "admin")] _ = tick() => admin(), _ = b() => clean(), }"#,
    ] {
        let src = format!(
            r#"
                #[get("/a")]
                async fn a() -> Markup {{
                    {body}
                    html! {{ span {{ "a" }} }}
                }}

                fn admin() -> Markup {{ html! {{ img src="/x.png"; }} }}
                "#
        );
        assert!(routes_with_features(&src, &[]).is_empty(), "{body}");
    }
}

#[test]
fn a_gated_macro_statement_does_not_hide_the_next_statement() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                #[cfg(feature = "admin")]
                my_macro! { a() }
                html! { img src="/x.png"; }
            }
        "#;
    assert_eq!(routes_with_features(src, &[]), vec!["GET /a".to_owned()]);
}

#[test]
fn a_file_that_syn_cannot_parse_falls_back_to_the_token_reader() {
    // `@` at the top level is not Rust, so syn rejects the file.
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                #[cfg(feature = "admin")]
                let _x = admin();
                html! { span { "a" } }
            }

            fn admin() -> Markup { html! { img src="/x.png"; } }
            @
        "#;
    assert!(gate_ends(&TokenStream::from_str(src).unwrap()).is_empty());
    assert!(routes_with_features(src, &[]).is_empty());
}

#[test]
fn gate_ends_map_each_cfg_to_the_end_of_its_node() {
    let src = "fn a() {\n    #[cfg(x)] let v = 1;\n    #[cfg(x)] b();\n}\n";
    let stream = TokenStream::from_str(src).unwrap();
    let gates = gate_ends(&stream);
    // The `#` is at line 2, column 4. The `;` ends at column 24.
    assert_eq!(gates.get(&(2, 4)), Some(&(2, 24)));
    // The statement, with its `;`, wins over the call in it.
    assert_eq!(gates.get(&(3, 4)), Some(&(3, 18)));
    assert_eq!(gates.len(), 2);
}

// ── Inner `#![cfg(…)]` (issue #3458) ───────────────────────────────────

#[test]
fn an_inner_cfg_that_is_off_drops_the_file() {
    let src = r#"
            #![cfg(feature = "admin")]

            #[get("/admin")]
            async fn admin() -> Markup { html! { img src="/x.png"; } }
        "#;
    let off = report_with_features(&[("admin.rs", src)], &[]);
    assert!(off.routes.is_empty(), "{:?}", off.routes);
    assert!(off.findings[0].routes.is_empty());
    let on = report_with_features(&[("admin.rs", src)], &["admin"]);
    assert_eq!(on.findings[0].routes, vec!["GET /admin".to_owned()]);
}

#[test]
fn an_inner_cfg_that_is_off_drops_a_module() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup { html! { (admin::panel()) } }

            mod admin {
                #![cfg_attr(feature = "db", cfg(feature = "admin"))]
                pub fn panel() -> Markup { html! { img src="/x.png"; } }
            }
        "#;
    assert!(routes_with_features(src, &["db"]).is_empty());
    assert_eq!(routes_with_features(src, &[]), vec!["GET /a".to_owned()]);
}

#[test]
fn an_inner_cfg_that_is_on_keeps_a_function() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                #![cfg(feature = "admin")]
                html! { img src="/x.png"; }
            }
        "#;
    assert_eq!(
        routes_with_features(src, &["admin"]),
        vec!["GET /a".to_owned()]
    );
}

/// A crate with an `admin` feature and the files in `files`, under
/// `src/`.
fn module_crate(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[features]\nadmin = []\n",
    )
    .unwrap();
    for (path, text) in files {
        let path = dir.path().join("src").join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    dir
}

const ADMIN_PAGE: &str = r#"
        #[get("/admin")]
        async fn admin() -> Markup { html! { img src="/x.png"; } }
    "#;

#[test]
fn a_gated_mod_declaration_drops_the_module_file() {
    for (lib, child) in [
        ("#[cfg(feature = \"admin\")]\nmod admin;\n", "admin.rs"),
        (
            "#[cfg(feature = \"admin\")]\npub mod admin;\n",
            "admin/mod.rs",
        ),
    ] {
        let dir = module_crate(&[("lib.rs", lib), (child, ADMIN_PAGE)]);
        let off = Report::from_scan(scan_project(dir.path()).unwrap());
        assert!(off.routes.is_empty(), "{child}: {:?}", off.routes);
        assert!(off.findings[0].routes.is_empty(), "{child}");
        assert_eq!(
            routes_in(dir.path(), &with_features(&["admin"])),
            vec!["GET /admin".to_owned()]
        );
    }
}

#[test]
fn a_module_file_with_one_live_declaration_is_kept() {
    // `lib.rs` declares it. A gated `main.rs` declaration does not take
    // it out.
    let dir = module_crate(&[
        ("lib.rs", "pub mod admin;\n"),
        (
            "main.rs",
            "#[cfg(feature = \"admin\")]\nmod admin;\nfn main() {}\n",
        ),
        ("admin.rs", ADMIN_PAGE),
    ]);
    assert_eq!(
        routes_in(dir.path(), &CargoFeatures::default()),
        vec!["GET /admin".to_owned()]
    );
}

#[test]
fn a_module_file_under_an_off_parent_is_dropped() {
    let dir = module_crate(&[
        ("lib.rs", "mod admin;\n"),
        ("admin.rs", "#![cfg(feature = \"admin\")]\nmod panel;\n"),
        ("admin/panel.rs", ADMIN_PAGE),
    ]);
    let off = Report::from_scan(scan_project(dir.path()).unwrap());
    assert!(off.routes.is_empty(), "{:?}", off.routes);
    assert_eq!(
        routes_in(dir.path(), &with_features(&["admin"])),
        vec!["GET /admin".to_owned()]
    );
}

#[test]
fn a_mod_with_a_path_attribute_or_an_on_cfg_is_kept() {
    for lib in [
        "#[cfg(feature = \"admin\")]\n#[path = \"admin.rs\"]\nmod admin;\n",
        "#[cfg(not(feature = \"admin\"))]\nmod admin;\n",
        // The attribute is on the `fn`, not on the `mod`.
        "#[cfg(feature = \"admin\")]\nfn f() {}\nmod admin;\n",
    ] {
        let dir = module_crate(&[("lib.rs", lib), ("admin.rs", ADMIN_PAGE)]);
        assert_eq!(
            routes_in(dir.path(), &CargoFeatures::default()),
            vec!["GET /admin".to_owned()],
            "{lib}"
        );
    }
}

#[test]
fn module_dir_follows_the_rust_file_layout() {
    for (file, dir) in [
        ("src/lib.rs", "src"),
        ("src/main.rs", "src"),
        ("src/a/mod.rs", "src/a"),
        ("src/a.rs", "src/a"),
        ("src/a/b.rs", "src/a/b"),
        ("src/bin/tool.rs", "src/bin"),
        ("examples/demo.rs", "examples"),
        ("build.rs", ""),
    ] {
        assert_eq!(module_dir(Path::new(file)), Path::new(dir), "{file}");
    }
}

#[test]
fn an_inner_cfg_that_is_off_drops_a_function() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                #![cfg(feature = "admin")]
                html! { img src="/x.png"; }
            }
        "#;
    let report = report_with_features(&[("views.rs", src)], &[]);
    assert!(report.routes.is_empty(), "{:?}", report.routes);
    assert!(report.findings[0].routes.is_empty());
}

#[test]
fn an_inner_cfg_that_is_off_drops_the_calls_of_a_block() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                { #![cfg(feature = "admin")] let _w = admin(); }
                html! { span { "a" } }
            }

            fn admin() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_with_features(src, &[]).is_empty());
    assert_eq!(
        routes_with_features(src, &["admin"]),
        vec!["GET /a".to_owned()]
    );
}

// ── cfg_if! (issue #3458) ──────────────────────────────────────────────

/// A handler with a `cfg_if!` body `body`, and an `admin` helper with the
/// bad markup.
fn cfg_if_handler(body: &str) -> String {
    format!(
        r#"
            #[get("/a")]
            async fn a() -> Markup {{
                cfg_if::cfg_if! {{ {body} }}
                html! {{ span {{ "a" }} }}
            }}

            fn admin() -> Markup {{ html! {{ img src="/x.png"; }} }}
            "#
    )
}

#[test]
fn cfg_if_keeps_only_the_branch_that_builds() {
    let src = cfg_if_handler(
        r#"if #[cfg(feature = "admin")] { let _x = clean(); } else { let _w = admin(); }"#,
    );
    assert_eq!(routes_with_features(&src, &[]), vec!["GET /a".to_owned()]);
    assert!(routes_with_features(&src, &["admin"]).is_empty());
}

#[test]
fn cfg_if_takes_the_first_true_branch_of_a_chain() {
    let src = cfg_if_handler(
        r#"if #[cfg(feature = "db")] { clean(); }
               else if #[cfg(feature = "admin")] { admin(); }
               else { clean(); }"#,
    );
    assert!(routes_with_features(&src, &["db", "admin"]).is_empty());
    assert_eq!(
        routes_with_features(&src, &["admin"]),
        vec!["GET /a".to_owned()]
    );
    assert!(routes_with_features(&src, &[]).is_empty());
}

#[test]
fn cfg_if_keeps_a_branch_after_a_cfg_it_cannot_decide() {
    let src = cfg_if_handler("if #[cfg(unix)] { clean(); } else { admin(); }");
    assert_eq!(routes_with_features(&src, &[]), vec!["GET /a".to_owned()]);
}

#[test]
fn cfg_if_picks_one_of_two_items_with_one_name() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup { html! { (pick()) } }

            cfg_if::cfg_if! {
                if #[cfg(feature = "admin")] {
                    fn pick() -> Markup { html! { span { "a" } } }
                } else {
                    fn pick() -> Markup { admin() }
                }
            }

            fn admin() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert_eq!(routes_with_features(src, &[]), vec!["GET /a".to_owned()]);
    assert!(routes_with_features(src, &["admin"]).is_empty());
}
