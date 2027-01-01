use super::*;

/// Scan `files` as one application.
fn scan(files: &[&str]) -> Scan {
    let files = files
        .iter()
        .enumerate()
        .map(|(i, source)| scan_file(source, &format!("f{i}.rs")).expect("valid tokens"))
        .collect();
    resolve(Scan::default(), files)
}

fn keys(scan: &Scan) -> Vec<&str> {
    scan.reads.keys().map(String::as_str).collect()
}

#[test]
fn finds_reads_in_code_in_html_and_on_routes() {
    let found = scan(&[r#"
        #[get("/new")]
        #[feature_flag("route_gate", fallback = other)]
        async fn new(flags: Flags) -> Markup {
            if flags.enabled("in_code") {}
            html! { div { @if flags.enabled("in_html") { p { "hi" } } } }
        }
        #[cfg_attr(feature = "beta", autumn_web::feature_flag("conditional"))]
        async fn beta(service: FeatureFlagService) {
            service.is_enabled("with_actor", Some("user:1"),);
            Flags::enabled(&flags, "by_path");
            FeatureFlagService::is_enabled(&service, "service_by_path", None);
        }
    "#]);
    assert_eq!(
        keys(&found),
        [
            "by_path",
            "conditional",
            "in_code",
            "in_html",
            "route_gate",
            "service_by_path",
            "with_actor",
        ]
    );
    assert_eq!(found.reads["in_html"][0].to_string(), "f0.rs:6");
    assert_eq!(found.reads["route_gate"][0].line, 3);
    assert!(found.unresolved.is_empty(), "{found:?}");
}

#[test]
fn text_that_only_looks_like_a_read_is_not_one() {
    let found = scan(&[r##"
        /// Try `flags.enabled("in_docs")`.
        // flags.enabled("in_comment")
        fn f() {
            let s = r#"flags.enabled("in_string")"#;
            enabled("free_function");
            tracing::enabled!("macro");
            Other::enabled("other_type");
            span.is_enabled();
            store.disable("seeded", None);
            button.enabled(true);
            let flag = Toggle { enabled: ("field") };
        }
    "##]);
    assert_eq!(keys(&found), <[&str; 0]>::default());
    assert!(found.unresolved.is_empty(), "{:?}", found.unresolved);
    assert!(found.literals.contains_key("seeded"));
}

#[test]
fn constants_are_looked_up_in_the_file_then_in_the_app() {
    let found = scan(&[
        r#"
            const LOCAL: &str = "local";
            const SHARED: &str = "one";
            fn f(flags: Flags) {
                flags.enabled(LOCAL);
                flags.enabled(crate::keys::REMOTE);
                flags.enabled(&Self::STATIC);
                flags.enabled(SHARED);
            }
        "#,
        r#"
            pub const REMOTE: &'static str = "remote";
            pub static STATIC: &str = "static";
            const SHARED: &str = "two";
        "#,
        "fn g(flags: Flags) { flags.enabled(SHARED); }",
    ]);
    assert_eq!(keys(&found), ["local", "one", "remote", "static"]);
    // The third file has no `SHARED` of its own, and two files disagree.
    assert_eq!(found.unresolved.len(), 1);
    assert_eq!(found.unresolved[0].file, "f2.rs");
}

#[test]
fn a_constant_with_two_values_in_one_file_is_unresolved() {
    let found = scan(&[r#"
        mod a { const KEY: &str = "a"; fn f(flags: Flags) { flags.enabled(KEY); } }
        mod b { const KEY: &str = "b"; fn f(flags: Flags) { flags.enabled(KEY); } }
    "#]);
    assert!(found.reads.is_empty(), "{found:?}");
    assert_eq!(found.unresolved.len(), 2);
}

#[test]
fn an_inner_test_attribute_covers_the_rest_of_its_module() {
    let found = scan(&[
        r#"
            #![cfg(test)]
            use super::*;
            fn f(flags: Flags) { flags.enabled("test_file"); }
        "#,
        r#"
            mod fixtures {
                #![cfg(test)]
                use super::*;
                fn f(flags: Flags) { flags.enabled("test_module"); }
            }
            fn f(flags: Flags) { flags.enabled("live"); }
        "#,
    ]);
    assert_eq!(keys(&found), ["live"]);
}

#[test]
fn a_key_worked_out_at_run_time_is_reported_as_unresolved() {
    let found = scan(&[r#"
        fn f(gate: &autumn_web::feature_flags::Flags, svc: Arc<FeatureFlagService>, key: &str) {
            gate.enabled(key);
            gate.enabled(&format!("beta_{key}"));
            svc.is_enabled(key, None);
            feature_flags.enabled(key);
            logger.enabled(level);
        }
    "#]);
    let lines: Vec<usize> = found.unresolved.iter().map(|site| site.line).collect();
    assert_eq!(lines, [3, 4, 5, 6]);
}

#[test]
fn test_code_does_not_count() {
    let found = scan(&[r#"
        #[cfg(test)]
        mod tests { fn t(flags: Flags) { flags.enabled("test_module"); } }
        #[cfg(all(test, feature = "db"))]
        #[allow(dead_code)]
        fn helper<A, B>(flags: Flags) -> bool { flags.enabled("test_helper") }
        #[tokio::test(start_paused = true)]
        async fn t() { flags.enabled("test_fn"); }
        #[cfg(test)]
        use super::thing;
        #[get("/fixture")]
        #[feature_flag("before_cfg")]
        #[cfg(test)]
        async fn fixture() { flags.enabled("after_cfg"); }
        #[cfg(not(test))]
        fn live(flags: Flags) { flags.enabled("not_test"); }
        #[cfg(any(test, feature = "demo"))]
        fn demo(flags: Flags) { flags.enabled("maybe_test"); }
        fn arms(flags: Flags) {
            match x {
                #[cfg(test)]
                1 => flags.enabled("test_arm"),
                _ => flags.enabled("live_arm"),
            }
        }
    "#]);
    assert_eq!(keys(&found), ["live_arm", "maybe_test", "not_test"]);
}

#[test]
fn declared_defaults_are_kept_apart_from_reads() {
    let found = scan(&[r#"
        fn f() { FeatureFlagService::new(store).with_default("checkout_v2", true); }
    "#]);
    assert!(found.reads.is_empty());
    assert_eq!(found.defaults.iter().collect::<Vec<_>>(), ["checkout_v2"]);
}

#[test]
fn walks_a_project_and_leaves_its_test_files_out() {
    let app = tempfile::tempdir().unwrap();
    let write = |path: &str, text: &str| {
        let path = app.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let read = |key: &str| format!("fn f(flags: Flags) {{ flags.enabled({key:?}); }}");
    write("Cargo.toml", "[package]");
    write(
        "src/main.rs",
        "#[cfg(test)]\nmod fixtures;\nmod shop;
         #[cfg(test)] mod inline { mod helper; }
         mod live { #[cfg(test)] mod nested; mod kept;
             #[path = \"../moved/in.rs\"] #[cfg(test)] mod a; }
         #[cfg(test)] #[path = \"moved/top.rs\"] mod b;",
    );
    write("src/fixtures.rs", &read("fixture"));
    write("src/shop.rs", "#[cfg(test)]\nmod checks;");
    write("src/shop/checks.rs", &read("nested_check"));
    write("src/shop/tests/lab.rs", &read("a_module_called_tests"));
    write("src/inner.rs", "#![cfg(test)]\nuse a::b;\nmod deep;");
    write("src/inner/deep.rs", &read("under_an_inner_attribute"));
    write("src/inline/helper.rs", &read("child_of_an_inline_module"));
    write("src/live/nested.rs", &read("nested_in_a_live_module"));
    write("src/live/kept.rs", &read("live"));
    write("src/moved/in.rs", &read("path_in_an_inline_module"));
    write("src/moved/top.rs", &read("path_at_the_top"));
    write("src/broken.rs", "fn f( {");
    write("tests/e2e.rs", &read("e2e"));
    write("benches/b.rs", &read("bench"));
    write("target/debug/gen.rs", &read("generated"));

    let root = app.path().to_path_buf();
    // The same root twice reads each file once.
    let found = scan_roots(&[root.clone(), root.join("src")]);
    assert_eq!(keys(&found), ["a_module_called_tests", "live"]);
    assert_eq!(found.reads["a_module_called_tests"].len(), 1);
    assert_eq!(found.files, 5, "{found:?}");
    assert_eq!(found.skipped.len(), 1);
    assert!(found.skipped[0].ends_with("src/broken.rs"));
}
