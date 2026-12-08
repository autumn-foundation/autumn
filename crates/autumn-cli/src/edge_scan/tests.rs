use super::features::{
    enabled_features_from_manifest, enabled_features_from_manifest_for_resolver,
    resolver_v1_is_in_effect, rust_crate_name_from_manifest,
};
use super::resolve::{resolve_edge_scan, resolve_edge_scan_with_extra_file};
use super::sources::{collect_rs_files, lexically_normalize_path};
use std::path::{Path, PathBuf};

use super::*;

// "src/lib.rs", not "src/main.rs": the implicit `src/main.rs` binary has its own crate identity
// (`"bin:main"`), and the crate-name-qualified tests need the library crate root (`""`).
fn scan_one(src: &str) -> EdgeScan {
    scan_sources(&[("src/lib.rs", src)])
}

fn scan_one_with_features(src: &str, features: &[&str]) -> EdgeScan {
    let default_features: BTreeSet<String> = features.iter().map(|s| (*s).to_owned()).collect();
    scan_sources_with_features(&[("src/lib.rs", src)], &default_features)
}

#[test]
fn bare_edge_attribute_is_found() {
    let scan = scan_one(
        r#"
            #[get("/hello")]
            #[edge]
            pub async fn hello() -> &'static str { "hi" }
            "#,
    );
    assert_eq!(scan.names(), vec!["hello"]);
    assert_eq!(scan.functions[0].file, "src/lib.rs");
    assert!(scan.functions[0].guards.is_empty());
    assert!(!scan.is_empty());
}

#[test]
fn qualified_edge_paths_are_recognized() {
    let scan = scan_sources(&[
        ("src/a.rs", "#[autumn_web::edge]\nfn a() {}"),
        ("src/b.rs", "#[macros::edge]\nfn b() {}"),
        ("src/c.rs", "#[edge(needs(kv))]\nfn c() {}"),
    ]);
    assert_eq!(scan.names(), vec!["a", "b", "c"]);
    assert_eq!(scan.files_scanned, 3);
}

#[test]
fn unmarked_functions_are_ignored() {
    let scan = scan_one("#[get(\"/x\")]\nfn plain() {}\n#[edgy]\nfn other() {}");
    assert!(scan.is_empty(), "{:?}", scan.functions);
}

/// `#[cfg_attr(feature = "edge-routes", edge)]` expands to exactly
/// `#[edge]` once `edge-routes` is on — real, valid Rust — but this
/// scan's marker search previously only ever checked each attribute's
/// OWN top-level path, never looking inside `cfg_attr`'s payload, so a
/// handler whose ONLY `#[edge]` marker arrived this way was invisible
/// to the scan entirely (Codex review on #2739, round 27, P1).
#[test]
fn an_edge_marker_behind_an_active_cfg_attr_is_found() {
    let scan = scan_one_with_features(
        r#"
            #[cfg_attr(feature = "edge-routes", edge)]
            pub fn hello() {}
            "#,
        &["edge-routes"],
    );
    assert_eq!(scan.names(), vec!["hello"]);
}

/// Same shape, but the condition is off — the marker genuinely does not
/// apply, so the function must NOT be treated as an edge handler at
/// all.
#[test]
fn an_edge_marker_behind_an_inactive_cfg_attr_is_not_found() {
    let scan = scan_one_with_features(
        r#"
            #[cfg_attr(feature = "edge-routes", edge)]
            pub fn hello() {}
            "#,
        &[],
    );
    assert!(scan.is_empty(), "{:?}", scan.functions);
}

/// An unresolvable `cfg_attr` condition (a key this scan's `CfgPredicate`
/// grammar does not parse) stays conservative — the same "unresolvable
/// stays visible" direction `eval_cfg_meta` already uses for a plain
/// `#[cfg(...)]` — since wrongly hiding a real `#[edge]` marker is the
/// dangerous direction here, not wrongly keeping one.
#[test]
fn an_edge_marker_behind_an_unresolvable_cfg_attr_condition_is_still_found() {
    let scan = scan_one_with_features(
        r#"
            #[cfg_attr(target_os = "wasi", edge)]
            pub fn hello() {}
            "#,
        &[],
    );
    assert_eq!(scan.names(), vec!["hello"]);
}

/// A guard attribute conditionally applied the same way is recognized
/// too, since both go through the same attribute-name computation.
#[test]
fn a_guard_attribute_behind_an_active_cfg_attr_is_recorded() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            #[cfg_attr(feature = "strict-auth", secured)]
            pub fn hello() {}
            "#,
        &["strict-auth"],
    );
    assert_eq!(scan.functions[0].guards, vec!["secured".to_owned()]);
}

/// `#[cfg_attr(feature = "outer", cfg(feature = "inner"))]` injects a
/// real `#[cfg(feature = "inner")]` once `outer` is on — verified
/// directly via a real build reporting the function "configured out"
/// with only `outer` enabled and `inner` off. This scan's exclusion
/// check previously only ever looked at each attribute's own top-level
/// `cfg(...)`, never a `cfg(...)` injected through an active
/// `cfg_attr`, so it credited a phantom edge route the real build
/// strips out entirely (Codex review on #2739, round 29, P2).
#[test]
fn an_edge_fn_with_a_cfg_attr_injected_false_cfg_is_excluded() {
    let scan = scan_one_with_features(
        r#"
            #[cfg_attr(feature = "outer", cfg(feature = "inner"))]
            #[edge]
            pub fn hello() {}
            "#,
        &["outer"],
    );
    assert!(scan.is_empty(), "{:?}", scan.functions);
}

/// Same shape, but `inner` is ALSO on this time — the injected cfg
/// genuinely holds, so the function is a real edge handler.
#[test]
fn an_edge_fn_with_a_cfg_attr_injected_true_cfg_is_included() {
    let scan = scan_one_with_features(
        r#"
            #[cfg_attr(feature = "outer", cfg(feature = "inner"))]
            #[edge]
            pub fn hello() {}
            "#,
        &["outer", "inner"],
    );
    assert_eq!(scan.names(), vec!["hello"]);
}

/// The outer `cfg_attr` condition itself being off means the injected
/// `cfg(...)` never applies at all — the function must stay a real
/// edge handler, not be excluded by a cfg that was never really
/// present.
#[test]
fn an_edge_fn_with_an_inactive_cfg_attr_injected_cfg_is_included() {
    let scan = scan_one_with_features(
        r#"
            #[cfg_attr(feature = "outer", cfg(feature = "inner"))]
            #[edge]
            pub fn hello() {}
            "#,
        &[],
    );
    assert_eq!(scan.names(), vec!["hello"]);
}

/// `#[cfg_attr(feature = "a", cfg_attr(feature = "b", edge))]` — rustc
/// expands `cfg_attr` recursively (verified directly via a real build:
/// with both features on, a function marked ONLY this way and denying
/// `dead_code` still compiles clean because the nested `allow` reached
/// it too) — but this scan previously only ever collected the
/// IMMEDIATE payload's meta names, so a nested `cfg_attr`'s own `edge`
/// was never discovered, just the literal name `cfg_attr` (Codex review
/// on #2739, round 30, P1).
#[test]
fn an_edge_marker_behind_a_nested_cfg_attr_is_found() {
    let scan = scan_one_with_features(
        r#"
            #[cfg_attr(feature = "a", cfg_attr(feature = "b", edge))]
            pub fn hello() {}
            "#,
        &["a", "b"],
    );
    assert_eq!(scan.names(), vec!["hello"]);
}

/// Same nesting, but only the OUTER condition holds — the inner
/// `cfg_attr` never activates, so its `edge` marker never applies
/// either.
#[test]
fn an_edge_marker_behind_a_nested_cfg_attr_with_only_the_outer_condition_on_is_not_found() {
    let scan = scan_one_with_features(
        r#"
            #[cfg_attr(feature = "a", cfg_attr(feature = "b", edge))]
            pub fn hello() {}
            "#,
        &["a"],
    );
    assert!(scan.is_empty(), "{:?}", scan.functions);
}

/// The same nesting fix applies to an injected `cfg(...)` exclusion,
/// not just a marker: `#[cfg_attr(feature = "a", cfg_attr(feature =
/// "b", cfg(feature = "c")))]` with `a`/`b` on and `c` off must still
/// exclude the function.
#[test]
fn an_edge_fn_with_a_nested_cfg_attr_injected_false_cfg_is_excluded() {
    let scan = scan_one_with_features(
        r#"
            #[cfg_attr(feature = "a", cfg_attr(feature = "b", cfg(feature = "c")))]
            #[edge]
            pub fn hello() {}
            "#,
        &["a", "b"],
    );
    assert!(scan.is_empty(), "{:?}", scan.functions);
}

#[test]
fn guard_attributes_on_the_same_fn_are_recorded() {
    let scan = scan_one(
        r#"
            #[get("/dash")]
            #[edge]
            #[secured]
            fn dash() {}

            #[get("/t")]
            #[edge]
            #[autumn_web::throttle(per_minute = 5)]
            fn throttled() {}

            #[get("/ok")]
            #[edge]
            fn ok() {}
            "#,
    );
    let guarded: Vec<&str> = scan.guarded().iter().map(|f| f.name.as_str()).collect();
    assert_eq!(guarded, vec!["dash", "throttled"]);
    assert_eq!(scan.functions[0].guards, vec!["secured".to_owned()]);
    assert_eq!(scan.functions[1].guards, vec!["throttle".to_owned()]);
}

#[test]
fn every_guard_attribute_is_detected() {
    for guard in EDGE_GUARD_ATTRS {
        let scan = scan_one(&format!("#[edge]\n#[{guard}]\nfn g() {{}}"));
        assert_eq!(
            scan.guarded().len(),
            1,
            "#[{guard}] must be detected next to #[edge]"
        );
    }
}

#[test]
fn registrations_collect_handler_idents() {
    let scan = scan_one(
        r"
            #[edge]
            fn greet() {}
            #[edge]
            fn note() {}

            pub fn edge_routes() -> Vec<EdgeRoute> {
                autumn_edge::edge_routes![handlers::greet, note,]
            }
            ",
    );
    assert_eq!(scan.registrations, 1);
    // Full path text, not just the last segment, tagged with the
    // invocation's own crate (the library crate, `""`, for `src/lib.rs`).
    assert!(
        scan.registered
            .contains(&(String::new(), "handlers::greet".to_owned()))
    );
    assert!(
        scan.registered
            .contains(&(String::new(), "note".to_owned()))
    );
    // `greet` is genuinely declared at crate root here (`src/lib.rs`),
    // not inside a `handlers` module, so the qualified entry does not
    // match it — only the bare `note` entry does.
    let unregistered: Vec<&str> = scan
        .unregistered()
        .iter()
        .map(|f| f.name.as_str())
        .collect();
    assert_eq!(unregistered, vec!["greet"]);
    assert_eq!(
        scan.registered_fns()
            .iter()
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>(),
        vec!["note"]
    );
}

#[test]
fn a_function_named_edge_routes_is_not_a_registration() {
    let scan = scan_one(
        r"
            #[edge]
            fn greet() {}
            pub fn edge_routes() -> Vec<EdgeRoute> { Vec::new() }
            ",
    );
    assert_eq!(scan.registrations, 0);
    assert_eq!(
        scan.unregistered()
            .iter()
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>(),
        vec!["greet"]
    );
}

#[test]
fn unregistered_lists_only_the_missing_handlers() {
    let scan = scan_one(
        r"
            #[edge]
            fn greet() {}
            #[edge]
            fn stats() {}
            fn wire() { edge_routes![greet]; }
            ",
    );
    let missing: Vec<String> = scan.unregistered().iter().map(|f| f.location()).collect();
    assert_eq!(missing.len(), 1);
    assert!(missing[0].starts_with("stats @ src/lib.rs:"), "{missing:?}");
}

#[test]
fn inline_modules_are_scanned() {
    let scan = scan_one(
        r"
            mod routes {
                #[edge]
                pub fn nested() {}
            }
            ",
    );
    assert_eq!(scan.names(), vec!["nested"]);
}

#[test]
fn line_numbers_point_at_the_declaration() {
    let scan = scan_one("// header\n\n#[edge]\nfn marked() {}\n");
    assert_eq!(scan.functions[0].line, 4);
}

#[test]
fn unparseable_source_is_skipped() {
    let scan = scan_one("fn broken( {");
    assert!(scan.is_empty());
    assert_eq!(scan.registrations, 0);
}

#[test]
fn registrations_are_found_across_files() {
    let scan = scan_sources(&[
        ("src/handlers.rs", "#[edge]\nfn greet() {}"),
        (
            "src/lib.rs",
            "fn main() { autumn_edge::serve(edge_routes![greet]); }",
        ),
    ]);
    assert_eq!(scan.registrations, 1);
    assert!(scan.unregistered().is_empty());
}

#[test]
fn resolve_reads_src_tree_relative_to_project_root() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src/routes")).unwrap();
    std::fs::create_dir_all(dir.path().join("target")).unwrap();
    std::fs::write(
        dir.path().join("src/routes/home.rs"),
        "#[edge]\npub fn home() {}\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    // Build output must never be scanned.
    std::fs::write(dir.path().join("target/gen.rs"), "#[edge]\nfn gen() {}\n").unwrap();

    let scan = resolve_edge_scan(dir.path());
    assert_eq!(scan.names(), vec!["home"]);
    assert_eq!(scan.functions[0].file, "src/routes/home.rs");
    assert_eq!(scan.files_scanned, 2);
}

#[test]
fn resolve_without_src_is_empty() {
    let dir = tempfile::tempdir().unwrap();
    let scan = resolve_edge_scan(dir.path());
    assert!(scan.is_empty());
    assert_eq!(scan.files_scanned, 0);
}

// --- safe-direction #[cfg(...)] evaluation ---

#[test]
fn cfg_feature_gated_fn_excluded_when_feature_not_default() {
    let scan = scan_one_with_features(
        r#"
            #[cfg(feature = "unused")]
            #[edge]
            fn hidden() {}
            "#,
        &[],
    );
    assert!(scan.is_empty(), "{:?}", scan.functions);
}

/// A `#[cfg(...)]` on the *enclosing inline module*, not just the
/// function itself, must exclude the handler too — real Rust strips the
/// whole module (Codex review on #2739, round 11, P2).
#[test]
fn cfg_feature_gated_inline_module_excludes_its_handlers() {
    let scan = scan_one_with_features(
        r#"
            #[cfg(feature = "premium")]
            mod routes {
                #[edge]
                pub fn show() {}
            }
            "#,
        &[],
    );
    assert!(scan.is_empty(), "{:?}", scan.functions);
}

#[test]
fn cfg_feature_gated_inline_module_included_when_feature_is_default() {
    let scan = scan_one_with_features(
        r#"
            #[cfg(feature = "premium")]
            mod routes {
                #[edge]
                pub fn show() {}
            }
            "#,
        &["premium"],
    );
    assert_eq!(scan.names(), vec!["show"]);
}

/// A registration written inside a cfg'd-out inline module must not
/// count either — `edge_routes![crate::show]` inside
/// `#[cfg(feature = "premium")] mod wiring { ... }` does not exist in
/// the compiled capsule when `premium` is off, so `show` must report as
/// unregistered, not falsely served (Codex review on #2739, round 15,
/// P2).
#[test]
fn cfg_feature_gated_inline_module_registration_is_excluded_when_feature_is_off() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            #[cfg(feature = "premium")]
            mod wiring {
                fn wire() { edge_routes![crate::show]; }
            }
            "#,
        &[],
    );
    assert!(scan.unregistered().len() == 1, "{:?}", scan.unregistered());
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
}

/// Same setup, but with `premium` on: the registration genuinely exists
/// in the compiled capsule, so `show` must report as registered.
#[test]
fn cfg_feature_gated_inline_module_registration_is_included_when_feature_is_default() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            #[cfg(feature = "premium")]
            mod wiring {
                fn wire() { edge_routes![crate::show]; }
            }
            "#,
        &["premium"],
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(scan.registered_fns().len(), 1);
}

/// A `cfg(...)` INJECTED by an active `#[cfg_attr(condition,
/// cfg(inner))]` on an inline `mod` must exclude it entirely, the same
/// way a literal `#[cfg(...)]` already does — verified directly via a
/// real build (`#[cfg_attr(feature = "outer", cfg(feature = "inner"))]
/// mod premium { ... }` with only `outer` on fails to resolve
/// `premium` at all). Both the `#[edge]` handler discovery half
/// (`scan_items`'s inline-mod check) and the `edge_routes![]`
/// registration half (`collect_registrations`'s token-level check) must
/// honor it (Codex review on #2739, round 33, P2).
#[test]
fn cfg_attr_injected_false_cfg_on_an_inline_module_excludes_it_entirely() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            #[cfg_attr(feature = "outer", cfg(feature = "inner"))]
            mod premium {
                #[edge]
                pub fn extra() {}

                fn wire() { edge_routes![crate::show]; }
            }
            "#,
        &["outer"],
    );
    assert_eq!(
        scan.names(),
        vec!["show".to_owned()],
        "{:?}",
        scan.functions
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert_eq!(scan.unregistered()[0].name, "show");
}

/// Same setup, but with `inner` ALSO on: the injected cfg genuinely
/// holds, so the module (its handler and its registration both) is
/// real.
#[test]
fn cfg_attr_injected_true_cfg_on_an_inline_module_includes_it() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            #[cfg_attr(feature = "outer", cfg(feature = "inner"))]
            mod premium {
                #[edge]
                pub fn extra() {}

                fn wire() {
                    edge_routes![crate::show];
                    edge_routes![crate::premium::extra];
                }
            }
            "#,
        &["outer", "inner"],
    );
    assert_eq!(scan.functions.len(), 2, "{:?}", scan.functions);
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// Same idea, but the cfg'd-out module has a `pub` visibility modifier
/// between the attribute and `mod` — the `mod` special case looked
/// immediately before `mod` itself for the attribute, same as `fn`/
/// `impl` used to before they gained `skip_back_over_fn_modifiers`, so
/// `pub` hid the attribute and the registration was wrongly credited
/// (Codex review on #2739, round 27, P2).
#[test]
fn cfg_feature_gated_pub_inline_module_registration_is_excluded_when_feature_is_off() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            #[cfg(feature = "premium")]
            pub mod wiring {
                pub fn wire() { edge_routes![crate::show]; }
            }
            "#,
        &[],
    );
    assert!(scan.unregistered().len() == 1, "{:?}", scan.unregistered());
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
}

/// Same setup, but with `premium` on: the registration genuinely exists
/// in the compiled capsule, so `show` must report as registered.
#[test]
fn cfg_feature_gated_pub_inline_module_registration_is_included_when_feature_is_default() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            #[cfg(feature = "premium")]
            pub mod wiring {
                pub fn wire() { edge_routes![crate::show]; }
            }
            "#,
        &["premium"],
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(scan.registered_fns().len(), 1);
}

/// Same as the cfg'd-out inline module case above, but the
/// `edge_routes![]` call is inside a cfg'd-out `impl` block instead of a
/// `mod { ... }` — the catch-all `Group` branch only recognizes a cfg
/// attribute with NOTHING between it and the group, but an `impl`
/// block's brace is always preceded by at least the implementing type,
/// so without a dedicated `impl` special case (mirroring `mod` and
/// `fn`) this recursed unconditionally into a block real Rust strips
/// entirely with the feature off (Codex review on #2739, round 23, P2).
#[test]
fn cfg_feature_gated_impl_block_registration_is_excluded_when_feature_is_off() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            struct Routes;

            #[cfg(feature = "premium")]
            impl Routes {
                fn wire() { edge_routes![crate::show]; }
            }
            "#,
        &[],
    );
    assert!(scan.unregistered().len() == 1, "{:?}", scan.unregistered());
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
}

/// Same setup, but with `premium` on: the registration genuinely exists
/// in the compiled capsule, so `show` must report as registered.
#[test]
fn cfg_feature_gated_impl_block_registration_is_included_when_feature_is_default() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            struct Routes;

            #[cfg(feature = "premium")]
            impl Routes {
                fn wire() { edge_routes![crate::show]; }
            }
            "#,
        &["premium"],
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(scan.registered_fns().len(), 1);
}

/// The same arrow-inside-angle-brackets ambiguity `simple_fn_body_index`
/// guards against, but inside `simple_impl_body_index`'s own generic
/// parameter list this time (`impl<T: Fn() -> u8> Routes<T>`) — the
/// identical fix applies there too (Codex review on #2739, round 25,
/// P2).
#[test]
fn cfg_feature_gated_impl_block_with_an_arrow_bound_registration_is_excluded_when_feature_is_off() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            struct Routes<T>(T);

            #[cfg(feature = "premium")]
            impl<T: Fn() -> u8> Routes<T> {
                fn wire() { edge_routes![crate::show]; }
            }
            "#,
        &[],
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
}

/// Same as the cfg'd-out inline module case above, but the
/// `edge_routes![]` call is inside a cfg'd-out FUNCTION body instead of
/// a `mod { ... }` — the generic group recursion, not just the
/// dedicated `mod` pattern, must also honor a preceding `#[cfg(...)]`
/// (Codex review on #2739, round 16, P2).
#[test]
fn cfg_feature_gated_fn_registration_is_excluded_when_feature_is_off() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            #[cfg(feature = "premium")]
            fn wire() { edge_routes![crate::show]; }
            "#,
        &[],
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
}

/// `#[cfg(...)]` directly on the `edge_routes![...]` STATEMENT itself
/// (legal Rust: statement attributes apply to a macro-invocation
/// statement same as any other), inside an otherwise-ENABLED wiring
/// function — a different shape from a whole cfg'd-out `fn`/`mod`,
/// which this scan already handled. Without checking this position too,
/// a disabled route's registration was still credited (Codex review on
/// #2739, round 22, P2).
#[test]
fn cfg_feature_gated_registration_statement_is_excluded_when_feature_is_off() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            fn wire() {
                #[cfg(feature = "premium")]
                edge_routes![crate::show];
            }
            "#,
        &[],
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
}

/// Same idea, but the `edge_routes![...]` call is nested a level deeper
/// still — inside a method-call argument list — rather than being the
/// whole statement itself. The catch-all `Group` recursion only ever
/// checked whether the group it was about to recurse into was ITSELF
/// immediately preceded by the attribute; here the attribute sits before
/// `routes`, not before `extend(...)`'s parenthesized group, so that
/// check never saw it and recursed unconditionally (Codex review on
/// #2739, round 24, P2).
#[test]
fn cfg_feature_gated_statement_with_a_nested_registration_call_is_excluded_when_feature_is_off() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            fn wire(routes: &mut Vec<()>) {
                #[cfg(feature = "premium")]
                routes.extend(edge_routes![crate::show]);
            }
            "#,
        &[],
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
}

/// Same setup, but with `premium` on: the registration genuinely exists
/// in the compiled capsule, so `show` must report as registered.
#[test]
fn cfg_feature_gated_statement_with_a_nested_registration_call_is_included_when_feature_is_default()
{
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            fn wire(routes: &mut Vec<()>) {
                #[cfg(feature = "premium")]
                routes.extend(edge_routes![crate::show]);
            }
            "#,
        &["premium"],
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(scan.registered_fns().len(), 1);
}

/// A cfg'd-out `if` block used as a whole statement never ends in `;` —
/// so `skip_cfg_excluded_statement`'s fallback of scanning to the next
/// top-level `;` must not run through it into the FOLLOWING, still-real
/// statement. Before the fix, `#[cfg(feature = "premium")] if true {
/// edge_routes![premium]; }` followed by an active
/// `edge_routes![show];` had the excluded `if`'s scan swallow the real
/// statement too, stopping only at ITS semicolon — dropping `show`'s
/// genuine registration (Codex review on #2739, round 25, P2).
#[test]
fn cfg_feature_gated_if_statement_does_not_swallow_the_following_registration() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            #[edge]
            pub fn premium() {}

            fn wire() {
                #[cfg(feature = "premium")]
                if true {
                    edge_routes![crate::premium];
                }
                edge_routes![crate::show];
            }
            "#,
        &[],
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert_eq!(scan.unregistered()[0].name, "premium");
    assert_eq!(
        scan.registered_fns().len(),
        1,
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.registered_fns()[0].name, "show");
}

/// Same setup, but with `premium` on: both registrations genuinely
/// exist in the compiled capsule.
#[test]
fn cfg_feature_gated_if_statement_registration_is_included_when_feature_is_default() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            #[edge]
            pub fn premium() {}

            fn wire() {
                #[cfg(feature = "premium")]
                if true {
                    edge_routes![crate::premium];
                }
                edge_routes![crate::show];
            }
            "#,
        &["premium"],
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(
        scan.registered_fns().len(),
        2,
        "{:?}",
        scan.registered_fns()
    );
}

/// Same idea, but the excluded statement is a bare, anonymous `const {
/// ... }` block (stable since Rust 1.79) instead of an `if` — another
/// semicolon-free statement shape `skip_cfg_excluded_statement`'s
/// scan-to-`;` fallback cannot see the end of, so it would run right
/// through it into the next, still-real `edge_routes![show];` (Codex
/// review on #2739, round 28, P2).
#[test]
fn cfg_false_const_block_does_not_swallow_the_following_registration() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            #[edge]
            pub fn premium() {}

            fn wire() {
                #[cfg(feature = "premium")]
                const {
                    edge_routes![crate::premium];
                }
                edge_routes![crate::show];
            }
            "#,
        &[],
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert_eq!(scan.unregistered()[0].name, "premium");
    assert_eq!(
        scan.registered_fns().len(),
        1,
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.registered_fns()[0].name, "show");
}

/// Same idea again, but the excluded statement is a labeled loop
/// (`'label: loop { ... }`) — labeled blocks/loops share the exact same
/// "no `;` needed" property as their unlabeled form (Codex review on
/// #2739, round 28, P2).
#[test]
fn cfg_false_labeled_loop_does_not_swallow_the_following_registration() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            #[edge]
            pub fn premium() {}

            fn wire() {
                #[cfg(feature = "premium")]
                'outer: loop {
                    edge_routes![crate::premium];
                    break 'outer;
                }
                edge_routes![crate::show];
            }
            "#,
        &[],
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert_eq!(scan.unregistered()[0].name, "premium");
    assert_eq!(
        scan.registered_fns().len(),
        1,
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.registered_fns()[0].name, "show");
}

/// An ordinary `const NAME: TYPE = { ... };` ITEM (not the bare
/// anonymous block form) must still be recognized as ending in `;`, not
/// mistaken for the semicolon-free block form — its own name always
/// intervenes between `const` and any brace, so
/// `statement_without_semicolon_end`'s Brace-directly-after-`const`
/// check correctly declines it and the generic scan-to-`;` fallback
/// still applies, correctly skipping the WHOLE statement (including
/// the excluded `premium` registration nested inside its own braced
/// initializer) without ever recursing into it.
#[test]
fn cfg_false_const_item_with_a_braced_initializer_does_not_swallow_the_following_registration() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            #[edge]
            pub fn premium() {}

            fn wire() {
                #[cfg(feature = "premium")]
                const VALUE: () = { edge_routes![crate::premium]; };
                edge_routes![crate::show];
            }
            "#,
        &[],
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert_eq!(scan.unregistered()[0].name, "premium");
    assert_eq!(
        scan.registered_fns().len(),
        1,
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.registered_fns()[0].name, "show");
}

/// A cfg'd-out `struct` with a BRACED body has no trailing `;` — so the
/// generic scan-to-`;` fallback, having no way to know this item ends
/// at its own closing brace rather than a semicolon, would run right
/// through it into the next, unrelated, still-real
/// `edge_routes![show];` and consume that too (Codex review on #2739,
/// round 30, P2).
#[test]
fn cfg_false_struct_item_does_not_swallow_the_following_registration() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            fn wire() {
                #[cfg(feature = "premium")]
                struct Premium {
                    field: i32,
                }
                edge_routes![crate::show];
            }
            "#,
        &[],
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(
        scan.registered_fns().len(),
        1,
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.registered_fns()[0].name, "show");
}

/// Same idea for `pub enum` (a visibility modifier before the item
/// keyword, exercising `skip_forward_over_item_modifiers`) and `trait`,
/// both also braced-body items with no trailing `;`.
#[test]
fn cfg_false_pub_enum_and_trait_items_do_not_swallow_the_following_registration() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            fn wire() {
                #[cfg(feature = "premium")]
                pub enum Premium {
                    A,
                    B,
                }
                #[cfg(feature = "premium")]
                trait PremiumTrait {
                    fn method(&self);
                }
                edge_routes![crate::show];
            }
            "#,
        &[],
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(
        scan.registered_fns().len(),
        1,
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.registered_fns()[0].name, "show");
}

/// A tuple struct (`struct Foo(T);`) or unit struct (`struct Foo;`)
/// DOES need a trailing `;`, unlike the braced-body form above —
/// `braced_or_semicolon_item_end` must still find it correctly rather
/// than mistaking the tuple's own parenthesized group for a Brace body
/// it isn't.
#[test]
fn cfg_false_tuple_and_unit_struct_items_do_not_swallow_the_following_registration() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            fn wire() {
                #[cfg(feature = "premium")]
                struct Premium(i32);
                #[cfg(feature = "premium")]
                struct PremiumUnit;
                edge_routes![crate::show];
            }
            "#,
        &[],
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(
        scan.registered_fns().len(),
        1,
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.registered_fns()[0].name, "show");
}

/// A cfg'd-out `macro_rules! name { ... }` definition (the brace form)
/// has no trailing `;` — verified directly via a real build — so the
/// generic scan-to-`;` fallback would run right through it into the
/// next, unrelated, still-real `edge_routes![show]` invocation and
/// consume that too (Codex review on #2739, round 32, P2).
#[test]
fn cfg_false_macro_rules_brace_form_does_not_swallow_the_following_registration() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            fn wire() {
                #[cfg(feature = "premium")]
                macro_rules! unused {
                    () => {};
                }
                edge_routes![crate::show];
            }
            "#,
        &[],
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(
        scan.registered_fns().len(),
        1,
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.registered_fns()[0].name, "show");
}

/// The parenthesized `macro_rules! name(...);` form DOES need a
/// trailing `;`, unlike the brace form above — verified directly via a
/// real build — so `braced_or_semicolon_item_end` must still find it
/// correctly.
#[test]
fn cfg_false_macro_rules_paren_form_does_not_swallow_the_following_registration() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            fn wire() {
                #[cfg(feature = "premium")]
                macro_rules! unused(
                    () => {};
                );
                edge_routes![crate::show];
            }
            "#,
        &[],
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(
        scan.registered_fns().len(),
        1,
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.registered_fns()[0].name, "show");
}

/// An ordinary (non-`macro_rules!`) macro invocation using brace
/// delimiters (`configure! { ... }`) also has no trailing `;` — verified
/// directly via a real build — so a cfg'd-out one would let the generic
/// scan-to-`;` fallback run through it into the next, unrelated, still-
/// real `edge_routes![show]` invocation and consume that too (Codex
/// review on #2739, round 36, P2).
#[test]
fn cfg_false_brace_delimited_macro_invocation_does_not_swallow_the_following_registration() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            macro_rules! configure {
                ($($t:tt)*) => {};
            }

            fn wire() {
                #[cfg(feature = "premium")]
                configure! { a b c }
                edge_routes![crate::show];
            }
            "#,
        &[],
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(
        scan.registered_fns().len(),
        1,
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.registered_fns()[0].name, "show");
}

/// A grouped return type (`-> ()`, `-> Result<(), E>`, `-> [T; N]`) has
/// a non-brace `Group` token (a parenthesized or bracketed group) inside
/// it — previously unrecognized by the return-type/`where`-clause
/// tolerant loop, which only accepted bare `Ident`/`Punct`/`Literal`
/// tokens, so it fell through to `None` and the unprotected old
/// fallback scanned the body of what could be (and, here, is) a
/// `#[cfg(...)]`-excluded function (Codex review on #2739, round 22,
/// P2).
#[test]
fn cfg_feature_gated_fn_with_a_grouped_return_type_registration_is_excluded_when_feature_is_off() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            #[cfg(feature = "premium")]
            fn wire() -> Result<(), ()> { edge_routes![crate::show]; Ok(()) }
            "#,
        &[],
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
}

/// A braced const-generic expression in the return type (`-> R<{ 1 + 2
/// }>`) is legal, stable Rust and is itself a Brace-delimited `Group`
/// nested inside `<...>` — indistinguishable from the function's own
/// body by delimiter alone. Previously the return-type/`where`-clause
/// loop took the FIRST Brace group it saw as the body regardless of
/// angle-bracket nesting, misidentifying the const-generic expression's
/// braces as the body and leaving the function's REAL body (and its
/// `#[cfg(...)]`-gated `edge_routes![]` call) to be reached only via the
/// outer, cfg-blind fallback scan (Codex review on #2739, round 22, P2).
#[test]
fn cfg_feature_gated_fn_with_a_braced_const_generic_return_type_registration_is_excluded_when_feature_is_off()
 {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            struct R<const N: usize>;

            #[cfg(feature = "premium")]
            fn wire<const N: usize>() -> R<{ 1 + 2 }> { edge_routes![crate::show]; R }
            "#,
        &[],
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
}

/// A return type nesting its OWN arrow (`-> impl Fn() -> ()`) is legal,
/// ordinary Rust — no generics or const-generics involved at all. The
/// angle-bracket-depth tracking added to guard against braced
/// const-generics treated the inner arrow's `>` half as a closing angle
/// bracket, decrementing `angle_depth` below zero and wrongly returning
/// `None` for a function that has no angle brackets whatsoever, sending
/// it through the unprotected, cfg-blind fallback scan instead of being
/// correctly recognized and excluded (Codex review on #2739, round 25,
/// P2).
#[test]
fn cfg_feature_gated_fn_with_a_nested_arrow_return_type_registration_is_excluded_when_feature_is_off()
 {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            #[cfg(feature = "premium")]
            fn wire() -> impl Fn() -> () {
                edge_routes![crate::show];
                || ()
            }
            "#,
        &[],
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
}

/// `pub`/`async`/`const`/`unsafe` (and `pub(crate)`, `extern "C"`)
/// between the `#[cfg(...)]` and `fn` must not hide the attribute —
/// `preceding_cfg_excludes` has to look past every modifier, not just
/// immediately before `fn` itself (Codex review on #2739, round 18, P2).
#[test]
fn cfg_feature_gated_pub_async_fn_registration_is_excluded_when_feature_is_off() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            #[cfg(feature = "premium")]
            pub async fn wire() { edge_routes![crate::show]; }
            "#,
        &[],
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
}

#[test]
fn cfg_feature_gated_fn_registration_is_included_when_feature_is_default() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            #[cfg(feature = "premium")]
            fn wire() { edge_routes![crate::show]; }
            "#,
        &["premium"],
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(scan.registered_fns().len(), 1);
}

/// A body-less function signature (a trait method, here) must not be
/// mistaken for a function with a body belonging to some LATER,
/// unrelated item — `simple_fn_body_index` bails out rather than
/// forward-scanning for "the next brace group" (which would wrongly
/// grab `wiring`'s body), so the real registration inside `wiring`
/// still resolves relative to its own module, not the trait's.
#[test]
fn a_body_less_fn_signature_does_not_swallow_a_later_items_body() {
    let scan = scan_one(
        r"
            #[edge]
            pub fn show() {}

            trait Greeter {
                fn bar();
            }

            mod wiring {
                fn wire() { edge_routes![crate::show]; }
            }
            ",
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(scan.registered_fns().len(), 1);
}

/// A return type built only from plain path segments (no nested groups)
/// is also resolved, matching the shape a real wiring function tends to
/// have.
#[test]
fn cfg_feature_gated_fn_with_a_return_type_registration_is_excluded_when_feature_is_off() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            #[cfg(feature = "premium")]
            fn wire() -> Vec<String> { edge_routes![crate::show]; Vec::new() }
            "#,
        &[],
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
}

/// A generic wiring function (`fn wire<T>() { ... }`) must not defeat
/// `simple_fn_body_index`'s narrow token-shape match — falling through to
/// the old, unprotected fallback would wrongly credit a registration
/// whose enclosing function is cfg'd out (Codex review on #2739, round
/// 21, P2).
#[test]
fn cfg_feature_gated_generic_fn_registration_is_excluded_when_feature_is_off() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            #[cfg(feature = "premium")]
            fn wire<T: Default>() { edge_routes![crate::show]; }
            "#,
        &[],
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
}

/// A generic wiring function with a `where` clause and NO return type
/// (`fn wire<T>() where T: Default { ... }`) hits neither the
/// body-brace check nor the `->` branch right after its parameter list,
/// since the next token is `where`, not `{` or `-`. Previously this fell
/// through to `None`, letting the old, unprotected fallback scan the
/// body of a function that could be (and, here, is) `#[cfg(...)]`-
/// excluded, crediting a registration that does not really exist (Codex
/// review on #2739, round 22, P2 — the round-21 generic-parameter fix
/// covered `<T>` itself but not a trailing `where` clause with no
/// return type).
#[test]
fn cfg_feature_gated_generic_fn_with_a_where_clause_registration_is_excluded_when_feature_is_off() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            #[cfg(feature = "premium")]
            fn wire<T>() where T: Default { edge_routes![crate::show]; }
            "#,
        &[],
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
}

/// A generic BOUND nesting an arrow (`fn wire<T: Fn() -> U>()`) hits the
/// same ambiguity as a return type nesting one, but inside the
/// generic-parameter-list tolerance loop instead: that loop's own
/// angle-bracket depth tracking mistook the bound's `-> U`'s `>` half
/// for the generic list's real closing bracket, ending the loop one
/// token early and leaving the true `>` (and the parameter list after
/// it) as unexpected tokens this function could not parse, wrongly
/// returning `None` for an ordinary generic function (Codex review on
/// #2739, round 25, P2).
#[test]
fn cfg_feature_gated_generic_fn_with_an_arrow_bound_registration_is_excluded_when_feature_is_off() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            #[cfg(feature = "premium")]
            fn wire<T: Fn() -> u8>() { edge_routes![crate::show]; }
            "#,
        &[],
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
}

#[test]
fn cfg_feature_gated_fn_included_when_feature_is_default() {
    let scan = scan_one_with_features(
        r#"
            #[cfg(feature = "default-on")]
            #[edge]
            fn shown() {}
            "#,
        &["default-on"],
    );
    assert_eq!(scan.names(), vec!["shown"]);
}

#[test]
fn cfg_not_feature_included_when_feature_absent() {
    let scan = scan_one_with_features(
        r#"
            #[cfg(not(feature = "unused"))]
            #[edge]
            fn shown() {}
            "#,
        &[],
    );
    assert_eq!(scan.names(), vec!["shown"]);
}

/// `true`/`false` tokenize as a plain `Ident`, not a `syn::Lit`, and are
/// Cargo's own stable constant cfg predicates: `#[cfg(false)]` always
/// excludes, `#[cfg(true)]` never does. Previously unrecognized, falling
/// through to this scan's own safe-direction default ("unresolvable
/// stays included"), which for a `#[cfg(false)]` handler wrongly kept a
/// route the real build compiles out entirely (Codex review on #2739,
/// round 22, P2).
#[test]
fn cfg_false_excludes_and_cfg_true_includes() {
    let scan = scan_one(
        r"
            #[cfg(false)]
            #[edge]
            fn hidden() {}

            #[cfg(true)]
            #[edge]
            fn shown() {}
            ",
    );
    assert_eq!(scan.names(), vec!["shown"]);
}

/// The same `cfg(false)`/`cfg(true)` recognition on the WIRING side: a
/// `#[cfg(false)]`-disabled function's `edge_routes![...]` must not
/// credit a registration that the real build never compiles in (Codex
/// review on #2739, round 22, P2).
#[test]
fn cfg_false_excludes_a_registration() {
    let scan = scan_one(
        r"
            #[edge]
            pub fn show() {}

            #[cfg(false)]
            fn wire() { edge_routes![show]; }
            ",
    );
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
}

#[test]
fn cfg_any_included_when_one_default_feature_present() {
    let scan = scan_one_with_features(
        r#"
            #[cfg(any(feature = "a", feature = "unused"))]
            #[edge]
            fn shown() {}
            "#,
        &["a"],
    );
    assert_eq!(scan.names(), vec!["shown"]);
}

#[test]
fn cfg_all_excludes_when_one_branch_is_not_default() {
    let scan = scan_one_with_features(
        r#"
            #[cfg(all(feature = "a", feature = "unused"))]
            #[edge]
            fn hidden() {}
            "#,
        &["a"],
    );
    assert!(scan.is_empty(), "{:?}", scan.functions);
}

#[test]
fn cfg_non_feature_predicate_stays_conservative() {
    let scan = scan_one_with_features(
        r#"
            #[cfg(target_os = "linux")]
            #[edge]
            fn maybe() {}
            "#,
        &[],
    );
    assert_eq!(
        scan.names(),
        vec!["maybe"],
        "a non-feature cfg predicate must stay conservative (included)"
    );
}

#[test]
fn cfg_multiple_attributes_are_anded() {
    let scan = scan_one_with_features(
        r#"
            #[cfg(feature = "a")]
            #[cfg(feature = "unused")]
            #[edge]
            fn hidden() {}
            "#,
        &["a"],
    );
    assert!(scan.is_empty(), "{:?}", scan.functions);
}

#[test]
fn compute_default_features_expands_transitive_defaults() {
    let manifest = r#"
            [features]
            default = ["a"]
            a = ["b"]
            b = []
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(enabled.contains("a"));
    assert!(enabled.contains("b"));
}

#[test]
fn enabled_features_from_manifest_includes_a_requested_feature() {
    let manifest = r"
            [features]
            default = []
            other = []
        ";
    let enabled = enabled_features_from_manifest(manifest, &["premium"]);
    assert!(enabled.contains("premium"));
    assert!(!enabled.contains("other"));
}

/// `autumn build -p blog --features blog/extra-routes` forwards
/// `blog/extra-routes` here, Cargo's package-qualified `--features`
/// syntax. It must resolve to `extra-routes`, not be dropped as a
/// dependency-feature reference — dropping it would make the scan miss a
/// route the real build turns on.
#[test]
fn a_package_qualified_requested_feature_resolves_to_its_bare_name() {
    let manifest = r#"
            [package]
            name = "blog"

            [features]
            default = []
        "#;
    let enabled = enabled_features_from_manifest(manifest, &["blog/extra-routes"]);
    assert!(enabled.contains("extra-routes"));
    assert!(!enabled.iter().any(|f| f.contains('/')));
}

/// `dep/extra` on the command line turns on `extra` in the dependency
/// `dep`, not in this crate — even when this crate happens to declare its
/// own feature literally named `extra`. Stripping the qualifier here
/// would wrongly enable this crate's `#[cfg(feature = "extra")]` code
/// that Cargo actually left off.
#[test]
fn a_dependency_qualified_requested_feature_is_not_mistaken_for_a_local_one() {
    let manifest = r#"
            [package]
            name = "blog"

            [features]
            default = []
            extra = []
        "#;
    let enabled = enabled_features_from_manifest(manifest, &["dep/extra"]);
    assert!(!enabled.contains("extra"));
}

/// `default` is itself a real feature name when the manifest declares
/// `[features] default = [...]` — Cargo compiles a
/// `#[cfg(feature = "default")]` route in every ordinary build of such a
/// manifest, `autumn build` has no `--no-default-features` flag to turn
/// it off — so it must be in the enabled set even though it never
/// appears inside its own `default = [...]` list (Codex review on #2739,
/// round 9, P1).
#[test]
fn the_default_feature_itself_is_enabled_when_declared() {
    let manifest = r#"
            [features]
            default = ["a"]
            a = []
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(enabled.contains("default"));
    assert!(enabled.contains("a"));
}

/// Verified directly against `cargo rustc -- --print cfg`: with no
/// `[features]` table at all, Cargo never emits `feature = "default"` —
/// there is no implicit always-on `default` to seed. Round 9 assumed
/// otherwise and unconditionally seeded it, which made a
/// `#[cfg(feature = "default")]` route look included in a scan even
/// though Cargo genuinely compiles it out of such a manifest — a phantom
/// route, the same false-inclusion danger the round-11 module-cfg fix
/// closed for inline modules (Codex review on #2739, round 12, P2).
#[test]
fn the_default_feature_is_not_enabled_with_no_features_table() {
    let manifest = r#"
            [package]
            name = "blog"
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(!enabled.contains("default"));
}

/// Same as above for a `[features]` table that exists but never mentions
/// `default` at all — the missing key, not merely a missing table, is
/// what must gate this.
#[test]
fn the_default_feature_is_not_enabled_when_the_features_table_omits_it() {
    let manifest = r"
            [features]
            other = []
        ";
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(!enabled.contains("default"));
}

/// An explicit but empty `default = []` still counts as declared: Cargo
/// enables the (empty) `default` feature for such a manifest.
#[test]
fn the_default_feature_is_enabled_when_declared_empty() {
    let manifest = r"
            [features]
            default = []
            other = []
        ";
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(enabled.contains("default"));
    assert!(!enabled.contains("other"));
}

/// `default = ["dep/extra"]` (no `?`) also activates the optional
/// dependency `dep` itself — Cargo auto-generates a same-named local
/// feature for every optional dependency — so a `#[cfg(feature =
/// "dep")]` route this manifest gates that way is really compiled and
/// must not be scanned out.
#[test]
fn a_strong_dependency_feature_reference_also_enables_the_dependency_itself() {
    let manifest = r#"
            [dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(enabled.contains("dep"));
    assert!(!enabled.contains("extra"));
    assert!(!enabled.iter().any(|f| f.contains('/')));
}

/// Cargo only auto-generates a same-named local feature for an
/// *optional* dependency — a normal dependency shares no such link, so
/// `foo/extra` must not turn on an unrelated local feature that happens
/// to also be named `foo` (Codex review on #2739, round 7, P2).
#[test]
fn a_strong_reference_to_a_normal_dependency_does_not_enable_a_same_named_feature() {
    let manifest = r#"
            [dependencies]
            foo = { version = "1" }

            [features]
            default = ["foo/extra"]
            foo = []
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(!enabled.contains("foo"));
}

/// Verified directly against `cargo rustc -- --print cfg`: once any
/// feature entry anywhere in the manifest spells `dep:foo`, Cargo
/// suppresses `foo`'s implicit local feature crate-wide — even for an
/// unrelated `default = ["foo/bar"]` entry that would otherwise turn it
/// on. Missing this made `foo` look enabled here even though such a
/// manifest's real build never sets `cfg(feature = "foo")` (Codex review
/// on #2739, round 13, P2).
#[test]
fn a_dep_colon_reference_suppresses_the_implicit_feature_even_via_an_unrelated_entry() {
    let manifest = r#"
            [dependencies]
            foo = { version = "1", optional = true }

            [features]
            default = ["foo/bar"]
            explicit = ["dep:foo"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(!enabled.contains("foo"));
}

/// The `dep:foo`-anywhere suppression above is specific to the
/// AUTO-GENERATED implicit feature — it has no bearing on an EXPLICIT
/// `[features] foo = [...]` entry, which merely happens to share the
/// optional dependency's name. Verified directly against `cargo rustc
/// -- --print cfg`: `feature="foo"` is still active for exactly this
/// manifest shape (`default = ["foo/bar"]` + explicit `foo = []` +
/// unrelated `explicit = ["dep:foo"]`), unlike the previous test which
/// has no explicit `foo` entry at all. Missing this made the scan
/// treat a route gated on `foo` as compiled out even though a real
/// release build still sets `cfg(feature = "foo")` (Codex review on
/// #2739, round 34, P1).
#[test]
fn an_explicit_feature_sharing_an_optional_dependencys_name_is_still_enabled() {
    let manifest = r#"
            [dependencies]
            foo = { version = "1", optional = true }

            [features]
            default = ["foo/bar"]
            foo = []
            explicit = ["dep:foo"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(enabled.contains("foo"), "{enabled:?}");
}

/// Without any `dep:foo` in the picture, the strong form still enables
/// the optional dependency's implicit feature as usual — the suppression
/// is specific to `dep:foo` appearing somewhere, not a general change in
/// behavior.
#[test]
fn a_dep_colon_reference_to_an_unrelated_package_does_not_suppress_anything() {
    let manifest = r#"
            [dependencies]
            foo = { version = "1", optional = true }
            other = { version = "1", optional = true }

            [features]
            default = ["foo/bar"]
            explicit = ["dep:other"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(enabled.contains("foo"));
}

/// A `[target.'cfg(...)'.dependencies]` optional dependency's implicit
/// local feature turns on from a `dep/feat` reference the same as a
/// top-level one, when that target's predicate applies to the edge
/// capsule's own `wasm32-wasip1` build target. Missing this made a
/// target-only optional dependency look non-optional, so its implicit
/// feature never got queued and a `#[cfg(feature = "dep")]` route was
/// scanned out even though Cargo genuinely compiles it for the capsule
/// (Codex review on #2739, round 8, P1).
#[test]
fn a_target_specific_optional_dependency_feature_reference_also_enables_the_dependency() {
    let manifest = r#"
            [target.'cfg(target_arch = "wasm32")'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(enabled.contains("dep"));
}

/// The literal-triple form of a target table (no `cfg(...)` wrapper) is
/// recognized the same way when it names the capsule's own target
/// exactly.
#[test]
fn a_literal_wasm32_wasip1_target_table_also_enables_the_dependency() {
    let manifest = r#"
            [target.wasm32-wasip1.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(enabled.contains("dep"));
}

/// Verified directly against `cargo rustc -- --print cfg`: a
/// `[target.'cfg(...)'.dependencies]` table whose predicate can never
/// hold for the edge capsule's `wasm32-wasip1` build (here,
/// `cfg(windows)`) must NOT credit its optional dependency — Cargo never
/// sets that dependency's implicit feature for a build that isn't
/// Windows, so crediting it here would include a
/// `#[cfg(feature = "dep")]` route in the scan that the capsule build
/// never really compiles: a phantom route (Codex review on #2739, round
/// 13, P2, correcting round 8's unconditional target-table scan).
#[test]
fn a_target_specific_dependency_whose_target_cannot_be_the_edge_capsule_is_not_enabled() {
    let manifest = r#"
            [target.'cfg(windows)'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(!enabled.contains("dep"));
}

/// A `not(target_arch = "wasm32")` predicate is the direct opposite of
/// the capsule's own target and must not be credited either.
#[test]
fn a_not_wasm32_target_specific_dependency_is_not_enabled() {
    let manifest = r#"
            [target.'cfg(not(target_arch = "wasm32"))'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(!enabled.contains("dep"));
}

/// `windows` and `unix` are rustc's own bare-flag aliases for
/// `target_family = "windows"`/`"unix"` — always false for
/// wasm32-wasip1, whose only `target_family` is "wasm" — so
/// `not(windows)` is always TRUE for it: a common real pattern for a
/// dependency meant for every non-Windows target, capsule included
/// (Codex review on #2739, round 18, P1).
#[test]
fn a_not_windows_target_specific_dependency_also_enables_the_dependency() {
    let manifest = r#"
            [target.'cfg(not(windows))'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(enabled.contains("dep"));
}

/// The un-negated form must evaluate false, confirming `windows` really
/// resolves as an explicit `Leaf(false)`, not merely "unresolvable" by
/// coincidence of the same top-level answer.
#[test]
fn a_windows_target_specific_dependency_is_not_enabled() {
    let manifest = r#"
            [target.'cfg(windows)'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(!enabled.contains("dep"));
}

/// `[target.'cfg(true)'.dependencies]` applies unconditionally, to every
/// target including wasm32-wasip1 — verified directly against a real
/// `cargo rustc --target wasm32-wasip1` build. `true`/`false` tokenize
/// as a plain `Ident`, so the leading-identifier parse succeeds, but
/// neither the known-key nor the `not`/`all`/`any`/`windows`/`unix`
/// branches recognized it, falling through to the parse error this
/// evaluator treats as "does not match" (Codex review on #2739, round
/// 22, P1).
#[test]
fn a_literal_true_target_specific_dependency_also_enables_the_dependency() {
    let manifest = r#"
            [target.'cfg(true)'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(enabled.contains("dep"));
}

/// The `false` counterpart never applies to any target.
#[test]
fn a_literal_false_target_specific_dependency_is_not_enabled() {
    let manifest = r#"
            [target.'cfg(false)'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(!enabled.contains("dep"));
}

/// The same manifest as above, but under Cargo's feature resolver v1:
/// verified directly (`cargo rustc --target wasm32-wasip1 -- --print
/// cfg`, resolver v1) that `cfg(windows)`'s own optional dependency IS
/// unified in regardless of the actual build target — resolver v1
/// unifies target-specific dependency features "no matter where" they
/// are declared, a documented Cargo behavior, not a scanner heuristic
/// (Codex review on #2739, round 22, P1).
#[test]
fn a_windows_target_specific_dependency_is_enabled_under_resolver_v1() {
    let manifest = r#"
            [target.'cfg(windows)'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest_for_resolver(manifest, &[], true);
    assert!(enabled.contains("dep"));
}

/// `cfg(debug_assertions)` DOES enable a target-specific optional
/// dependency, even for the capsule's always-`--release` build —
/// verified directly (`cargo build --release --target wasm32-wasip1 -v`
/// on exactly this manifest shape): Cargo resolves a target-table
/// predicate's `debug_assertions` from its own fixed per-target cfg
/// database, always true, not from the profile's actual
/// `-C debug-assertions=off` flag — that flag only governs how the
/// crate's OWN source-level `#[cfg(debug_assertions)]` compiles, a
/// later and separate step. Round 20 treated this as unresolvable
/// (hence false) reasoning from the wrong pipeline; round 25 corrects
/// it (Codex review on #2739, round 25, P1).
#[test]
fn a_debug_assertions_target_specific_dependency_is_enabled() {
    let manifest = r#"
            [target.'cfg(debug_assertions)'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(enabled.contains("dep"), "{enabled:?}");
}

/// Same reasoning for `unix`.
#[test]
fn a_not_unix_target_specific_dependency_also_enables_the_dependency() {
    let manifest = r#"
            [target.'cfg(not(unix))'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(enabled.contains("dep"));
}

/// A custom/unrecognized bare cfg flag this scan has no value table for
/// (not `windows`/`unix`/`debug_assertions`, not a known `key =
/// "value"` key in bare form) must still compose correctly under
/// `not(...)` — verified directly (`cargo tree --target wasm32-wasip1`
/// on this exact manifest includes the dependency; the bare,
/// un-negated form of the same predicate does not): Cargo treats an
/// unknown bare flag as simply absent for the target, not as
/// "unparseable." Previously this fell through to a parse `Err`, which
/// fails the WHOLE enclosing `not(...)` (not just the leaf), evaluating
/// as unresolvable-so-false instead of the real true (Codex review on
/// #2739, round 26, P1).
#[test]
fn a_not_unknown_bare_flag_target_specific_dependency_also_enables_the_dependency() {
    let manifest = r#"
            [target.'cfg(not(my_custom_flag))'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(enabled.contains("dep"), "{enabled:?}");
}

/// The un-negated mirror: a bare unknown flag alone is false, so the
/// dependency stays disabled — confirming this is genuine "absent, not
/// unparseable" semantics, not "any unknown bare flag matches."
#[test]
fn an_unknown_bare_flag_target_specific_dependency_is_not_enabled() {
    let manifest = r#"
            [target.'cfg(my_custom_flag)'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(!enabled.contains("dep"), "{enabled:?}");
}

/// The same "unknown is absent, not unparseable" fix, but for a `key =
/// "value"` pair whose key this scan doesn't recognize, not just a bare
/// flag — verified directly the same way (`cargo tree --target
/// wasm32-wasip1` on `[target.'cfg(not(my_key = "x"))'.…]` includes the
/// dependency; the bare, un-negated form does not) (Codex review on
/// #2739, round 28, P1).
#[test]
fn a_not_unknown_valued_target_specific_dependency_also_enables_the_dependency() {
    let manifest = r#"
            [target.'cfg(not(my_key = "x"))'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(enabled.contains("dep"), "{enabled:?}");
}

/// The un-negated mirror: an unknown `key = "value"` pair alone is
/// false, so the dependency stays disabled.
#[test]
fn an_unknown_valued_target_specific_dependency_is_not_enabled() {
    let manifest = r#"
            [target.'cfg(my_key = "x")'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(!enabled.contains("dep"), "{enabled:?}");
}

// --- lexically_normalize_path ---

#[test]
fn lexically_normalize_path_collapses_a_parent_dir_component() {
    assert_eq!(
        lexically_normalize_path(Path::new("/project/src/sub/../app.rs")),
        Path::new("/project/src/app.rs")
    );
}

#[test]
fn lexically_normalize_path_collapses_multiple_parent_dir_components() {
    assert_eq!(
        lexically_normalize_path(Path::new("/project/a/b/../../c")),
        Path::new("/project/c")
    );
}

#[test]
fn lexically_normalize_path_keeps_a_leading_parent_dir_with_nothing_to_pop() {
    assert_eq!(
        lexically_normalize_path(Path::new("../a/b")),
        Path::new("../a/b")
    );
}

/// CONSECUTIVE leading `..` components must not cancel each other out —
/// `PathBuf::pop()` alone can't tell "a real directory name to cancel
/// against" from "an earlier unresolved `..` kept for lack of one," so
/// naively popping on `out.pop()`'s success wrongly cancelled the
/// second `..` against the first, normalizing `../../shared/lib.rs` to
/// `shared/lib.rs` — a different file entirely from the one a real
/// `rustc`/Cargo build resolves (Codex review on #2739, round 30, P2).
#[test]
fn lexically_normalize_path_keeps_consecutive_leading_parent_dir_components() {
    assert_eq!(
        lexically_normalize_path(Path::new("../../shared/lib.rs")),
        Path::new("../../shared/lib.rs")
    );
}

#[test]
fn lexically_normalize_path_drops_current_dir_components() {
    assert_eq!(
        lexically_normalize_path(Path::new("/project/./src/./app.rs")),
        Path::new("/project/src/app.rs")
    );
}

// --- resolver_v1_is_in_effect ---

#[test]
fn resolver_v1_is_in_effect_honors_an_explicit_resolver_field() {
    let table: toml::Table = toml::from_str(
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\nresolver = \"1\"\n",
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    assert!(resolver_v1_is_in_effect(dir.path(), Some(&table)));
}

#[test]
fn resolver_v1_is_in_effect_is_false_for_an_explicit_resolver_2_edition_2018() {
    let table: toml::Table = toml::from_str(
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2018\"\nresolver = \"2\"\n",
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    assert!(!resolver_v1_is_in_effect(dir.path(), Some(&table)));
}

#[test]
fn resolver_v1_is_in_effect_defaults_from_edition_2018() {
    let table: toml::Table =
        toml::from_str("[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2018\"\n")
            .unwrap();
    let dir = tempfile::tempdir().unwrap();
    assert!(resolver_v1_is_in_effect(dir.path(), Some(&table)));
}

#[test]
fn resolver_v1_is_in_effect_defaults_from_edition_2021() {
    let table: toml::Table =
        toml::from_str("[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n")
            .unwrap();
    let dir = tempfile::tempdir().unwrap();
    assert!(!resolver_v1_is_in_effect(dir.path(), Some(&table)));
}

#[test]
fn resolver_v1_is_in_effect_defaults_to_true_with_no_edition_at_all() {
    let table: toml::Table =
        toml::from_str("[package]\nname = \"demo\"\nversion = \"0.1.0\"\n").unwrap();
    let dir = tempfile::tempdir().unwrap();
    assert!(resolver_v1_is_in_effect(dir.path(), Some(&table)));
}

/// An ancestor workspace's own `resolver = "1"` governs the member
/// regardless of the member's own edition-2021-implied v2 (Codex review
/// on #2739, round 22, P1 — verified directly against a real `cargo
/// rustc --target wasm32-wasip1` build).
#[test]
fn resolver_v1_is_in_effect_honors_an_ancestor_workspaces_explicit_resolver() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"mainpkg\"]\nresolver = \"1\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("mainpkg")).unwrap();
    let member: toml::Table =
        toml::from_str("[package]\nname = \"mainpkg\"\nversion = \"0.1.0\"\nedition = \"2021\"\n")
            .unwrap();
    assert!(resolver_v1_is_in_effect(
        &dir.path().join("mainpkg"),
        Some(&member)
    ));
}

/// A package nested beneath a workspace but named in that workspace's
/// own `[workspace] exclude` is NOT governed by it at all — verified
/// directly against a real build (an excluded edition-2018 package
/// under a `resolver = "2"` ancestor still uses resolver v1, the
/// ancestor's setting entirely ignored). Falls back to the package's
/// own edition instead of adopting the ancestor's resolver (Codex
/// review on #2739, round 22, P1).
#[test]
fn resolver_v1_is_in_effect_ignores_an_ancestor_workspace_that_excludes_this_package() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"other\"]\nexclude = [\"mainpkg\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("mainpkg")).unwrap();
    let member: toml::Table =
        toml::from_str("[package]\nname = \"mainpkg\"\nversion = \"0.1.0\"\nedition = \"2018\"\n")
            .unwrap();
    assert!(resolver_v1_is_in_effect(
        &dir.path().join("mainpkg"),
        Some(&member)
    ));
}

/// Same shape, but the nested package is NOT excluded (only some other
/// directory is) — the ancestor workspace's resolver still governs.
#[test]
fn resolver_v1_is_in_effect_still_honors_an_ancestor_workspace_that_excludes_something_else() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"mainpkg\"]\nexclude = [\"other\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("mainpkg")).unwrap();
    let member: toml::Table =
        toml::from_str("[package]\nname = \"mainpkg\"\nversion = \"0.1.0\"\nedition = \"2018\"\n")
            .unwrap();
    assert!(!resolver_v1_is_in_effect(
        &dir.path().join("mainpkg"),
        Some(&member)
    ));
}

/// A `crates/*` glob-shaped `exclude` entry still covers a package
/// nested one segment under it.
#[test]
fn resolver_v1_is_in_effect_ignores_an_ancestor_workspace_excluding_via_a_glob() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[workspace]\nmembers = []\nexclude = [\"crates/*\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("crates/mainpkg")).unwrap();
    let member: toml::Table =
        toml::from_str("[package]\nname = \"mainpkg\"\nversion = \"0.1.0\"\nedition = \"2018\"\n")
            .unwrap();
    assert!(resolver_v1_is_in_effect(
        &dir.path().join("crates/mainpkg"),
        Some(&member)
    ));
}

/// A `members = ["crates/*"]` glob must NOT reach a package one segment
/// FURTHER than the pattern itself names — verified directly: `cargo
/// metadata` on this exact shape (only `crates/group/app` present, no
/// `crates/group` package) errors trying to load `crates/group` itself,
/// never even considering `crates/group/app` a candidate. Before this
/// fix, `any_glob_matches` treated `crates/*` as matching
/// `crates/group/app` by truncating the comparison to the pattern's own
/// two segments and ignoring the rel path's third — so the "explicit
/// membership overrides an overlapping exclude" check above (which must
/// run first) wrongly short-circuited on a member match that was never
/// real, and an `exclude = ["crates/group/app"]` entry sitting right
/// next to it was never even consulted (Codex review on #2739, round
/// 25, P1).
#[test]
fn resolver_v1_is_in_effect_does_not_extend_a_members_glob_across_an_extra_segment() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
            dir.path().join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\"]\nexclude = [\"crates/group/app\"]\nresolver = \"2\"\n",
        )
        .unwrap();
    std::fs::create_dir_all(dir.path().join("crates/group/app")).unwrap();
    let member: toml::Table =
        toml::from_str("[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n")
            .unwrap();
    assert!(resolver_v1_is_in_effect(
        &dir.path().join("crates/group/app"),
        Some(&member)
    ));
}

/// An explicit `[workspace] members` entry covering the package wins
/// over an OVERLAPPING `exclude` entry — verified directly: `members =
/// ["crates/app"]` alongside `exclude = ["crates"]` still governs
/// `crates/app` with the workspace's own resolver, Cargo's documented
/// precedence for this exact overlap shape. Checking `exclude` alone
/// (without checking `members` first) would wrongly treat the package
/// as excluded (Codex review on #2739, round 22, P2).
#[test]
fn resolver_v1_is_in_effect_lets_explicit_membership_override_an_overlapping_exclude() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/app\"]\nexclude = [\"crates\"]\nresolver = \"2\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("crates/app")).unwrap();
    let member: toml::Table =
        toml::from_str("[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2018\"\n")
            .unwrap();
    assert!(!resolver_v1_is_in_effect(
        &dir.path().join("crates/app"),
        Some(&member)
    ));
}

/// A virtual workspace (no `[package]` of its own) with no explicit
/// `resolver` field always defaults to `"1"`, regardless of any
/// member's own edition — verified directly against Cargo's own
/// warning for exactly this shape ("virtual workspace defaulting to
/// `resolver = \"1\"`...").
#[test]
fn resolver_v1_is_in_effect_defaults_true_for_a_virtual_workspace_with_no_explicit_resolver() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"mainpkg\"]\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("mainpkg")).unwrap();
    let member: toml::Table =
        toml::from_str("[package]\nname = \"mainpkg\"\nversion = \"0.1.0\"\nedition = \"2021\"\n")
            .unwrap();
    assert!(resolver_v1_is_in_effect(
        &dir.path().join("mainpkg"),
        Some(&member)
    ));
}

/// A NON-virtual workspace (it has its own `[package]`) with no explicit
/// `resolver` field defaults from the ROOT package's own edition, not
/// the member's — verified directly (a 2021-edition root plus a
/// 2018-edition member yields resolver v2).
#[test]
fn resolver_v1_is_in_effect_defaults_from_the_root_packages_edition_in_a_non_virtual_workspace() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"root\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\nmembers = [\"mainpkg\"]\n",
        )
        .unwrap();
    std::fs::create_dir_all(dir.path().join("mainpkg")).unwrap();
    let member: toml::Table =
        toml::from_str("[package]\nname = \"mainpkg\"\nversion = \"0.1.0\"\nedition = \"2018\"\n")
            .unwrap();
    assert!(!resolver_v1_is_in_effect(
        &dir.path().join("mainpkg"),
        Some(&member)
    ));
}

/// A non-virtual workspace's root package can spell its own edition as
/// `edition.workspace = true` (a TOML table, not a string) instead of a
/// literal edition string, inheriting from `[workspace.package]
/// edition` in that SAME manifest — a real, sanctioned Cargo pattern,
/// verified directly against a real build (a root package inheriting
/// edition `"2021"` this way resolves as v2). Reading the root
/// package's `edition` as a plain string alone would see `None` for a
/// table value and default to "no edition at all" (2015, v1) — silently
/// wrong here (Codex review on #2739, round 22, P2).
#[test]
fn resolver_v1_is_in_effect_resolves_the_root_packages_inherited_workspace_edition() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"root\"\nversion = \"0.1.0\"\nedition.workspace = true\n\n\
             [workspace]\nmembers = [\"mainpkg\"]\n\n\
             [workspace.package]\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("mainpkg")).unwrap();
    let member: toml::Table =
        toml::from_str("[package]\nname = \"mainpkg\"\nversion = \"0.1.0\"\nedition = \"2018\"\n")
            .unwrap();
    assert!(!resolver_v1_is_in_effect(
        &dir.path().join("mainpkg"),
        Some(&member)
    ));
}

/// The scanned package's own manifest can itself declare `[workspace]`
/// (a non-virtual workspace root that is also a package) — this must be
/// recognized without needing a filesystem walk at all.
#[test]
fn resolver_v1_is_in_effect_honors_a_self_owned_workspace_resolver() {
    let table: toml::Table = toml::from_str(
            "[package]\nname = \"root\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\nmembers = []\nresolver = \"1\"\n",
        )
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    assert!(resolver_v1_is_in_effect(dir.path(), Some(&table)));
}

/// Integration-level: a `#[cfg(feature = "dep")]`-gated `#[edge]`
/// handler, `dep` optional and declared ONLY under
/// `[target.'cfg(windows)'.dependencies]`, referenced via `default =
/// ["dep/extra"]` — under an edition-2018 (resolver v1) manifest, the
/// real wasm32-wasip1 build turns this feature on (verified directly),
/// so the scan must include the handler rather than treating it as
/// cfg'd-out (Codex review on #2739, round 22, P1).
#[test]
fn resolve_edge_scan_includes_a_resolver_v1_unified_target_specific_feature_route() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        r#"
            [package]
            name = "demo"
            version = "0.1.0"
            edition = "2018"

            [features]
            default = ["dep/extra"]

            [target.'cfg(windows)'.dependencies]
            dep = { version = "1", optional = true }
            "#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        r#"
            #[cfg(feature = "dep")]
            #[edge]
            pub fn show() {}
            "#,
    )
    .unwrap();

    let scan = resolve_edge_scan(dir.path());
    assert_eq!(scan.names(), vec!["show"]);
}

/// Same manifest, but edition 2021 (resolver v2): the real build never
/// turns `dep`'s feature on for wasm32-wasip1, so the handler stays
/// cfg'd-out — the existing, still-correct behavior this fix must not
/// regress.
#[test]
fn resolve_edge_scan_excludes_a_resolver_v2_target_specific_feature_route() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        r#"
            [package]
            name = "demo"
            version = "0.1.0"
            edition = "2021"

            [features]
            default = ["dep/extra"]

            [target.'cfg(windows)'.dependencies]
            dep = { version = "1", optional = true }
            "#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        r#"
            #[cfg(feature = "dep")]
            #[edge]
            pub fn show() {}
            "#,
    )
    .unwrap();

    let scan = resolve_edge_scan(dir.path());
    assert!(scan.is_empty());
}

/// Verified directly: a bare `#[cfg(target_has_atomic)]` (no value) does
/// NOT compile in even on a native target with real
/// `target_has_atomic = "..."` values — rustc never emits these keys as
/// a bare flag, only as `key = "value"` pairs — so it is always false,
/// and `not(target_has_atomic)` is always TRUE. Previously the bare form
/// failed to parse, which failed the WHOLE `not(...)` predicate rather
/// than resolving to `Leaf(false)` for just that one leaf (Codex review
/// on #2739, round 19, P1).
#[test]
fn a_bare_known_key_inside_not_also_enables_the_dependency() {
    let manifest = r#"
            [target.'cfg(not(target_has_atomic))'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(enabled.contains("dep"));
}

/// The un-negated bare form must evaluate false.
#[test]
fn a_bare_known_key_target_specific_dependency_is_not_enabled() {
    let manifest = r#"
            [target.'cfg(target_has_atomic)'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(!enabled.contains("dep"));
}

/// Verified directly against `rustc --print cfg --target wasm32-wasip1`:
/// that target reports `target_os = "wasi"`, a real and commonly used
/// predicate distinct from `target_arch = "wasm32"` — round 13's grammar
/// only recognized the latter, so this predicate evaluated as "does not
/// match" even though it genuinely does, excluding a route Cargo really
/// compiles for the capsule (Codex review on #2739, round 14, P1).
#[test]
fn a_target_os_wasi_target_specific_dependency_also_enables_the_dependency() {
    let manifest = r#"
            [target.'cfg(target_os = "wasi")'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(enabled.contains("dep"));
}

/// Same for `target_family = "wasm"`, wasm32-wasip1's third resolvable
/// key.
#[test]
fn a_target_family_wasm_target_specific_dependency_also_enables_the_dependency() {
    let manifest = r#"
            [target.'cfg(target_family = "wasm")'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(enabled.contains("dep"));
}

/// Verified directly against `rustc --print cfg --target wasm32-wasip1`:
/// that target reports `target_env = "p1"`, `target_pointer_width =
/// "32"`, and `target_vendor = "unknown"` — three more real predicates
/// round 14's grammar did not recognize (Codex review on #2739, round
/// 15, P1).
#[test]
fn further_wasm32_wasip1_target_cfg_keys_also_enable_the_dependency() {
    for cfg in [
        r#"target_env = "p1""#,
        r#"target_pointer_width = "32""#,
        r#"target_vendor = "unknown""#,
        r#"target_endian = "little""#,
    ] {
        let manifest = format!(
            r#"
                [target.'cfg({cfg})'.dependencies]
                dep = {{ version = "1", optional = true }}

                [features]
                default = ["dep/extra"]
                "#
        );
        let enabled = enabled_features_from_manifest(&manifest, &[]);
        assert!(
            enabled.contains("dep"),
            "cfg({cfg}) should match: {enabled:?}"
        );
    }
}

/// A recognized key with the WRONG value (wasm32-wasip1 is not Linux)
/// must evaluate as "does not match," not as unresolvable — the two
/// currently produce the same top-level answer, but only because the
/// wrong-value case is an explicit `Leaf(false)`, not a parse failure.
#[test]
fn a_target_os_linux_target_specific_dependency_is_not_enabled() {
    let manifest = r#"
            [target.'cfg(target_os = "linux")'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(!enabled.contains("dep"));
}

/// Verified directly against `rustc --print cfg --target wasm32-wasip1`:
/// `target_has_atomic` legitimately lists SEVERAL simultaneous values for
/// that target, and a real predicate checks membership —
/// `target_has_atomic = "32"` is satisfied by one of five reported
/// values, not because it is the target's only value (Codex review on
/// #2739, round 16, P1).
#[test]
fn multi_valued_wasm32_wasip1_target_cfg_keys_also_enable_the_dependency() {
    let manifest = r#"
            [target.'cfg(target_has_atomic = "32")'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(enabled.contains("dep"), "{enabled:?}");
}

/// Verified directly against a real Cargo build (`cargo tree --target
/// wasm32-wasip1`): a `[target.'cfg(target_feature = "crt-static")'.…]`
/// table pulls in NOTHING for wasm32-wasip1, even though rustc reports
/// `crt-static` as one of that target's own default features — Cargo's
/// dependency-table evaluator does not resolve `target_feature` against
/// real target data at all, unlike every other key here. Previously this
/// scan checked `target_feature` the same way as `target_has_atomic`
/// (real membership), wrongly enabling a dependency Cargo never actually
/// activates for the capsule (Codex review on #2739, round 23, P1).
#[test]
fn a_target_feature_target_specific_dependency_is_never_enabled() {
    let manifest = r#"
            [target.'cfg(target_feature = "crt-static")'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(!enabled.contains("dep"), "{enabled:?}");
}

/// The mirror image: `not(target_feature = "...")` is a real,
/// unconditionally-true predicate in Cargo's dependency-table evaluator
/// for every target, including wasm32-wasip1, once again verified
/// directly against a real `cargo tree --target wasm32-wasip1` (it
/// includes the dependency). A sole `#[cfg(feature = "dep")] #[edge]`
/// handler behind exactly this table must be scanned as enabled — Codex
/// review on #2739, round 23, P1.
#[test]
fn a_negated_target_feature_target_specific_dependency_is_always_enabled() {
    let manifest = r#"
            [target.'cfg(not(target_feature = "crt-static"))'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(enabled.contains("dep"), "{enabled:?}");
}

/// A value NOT among the target's real values for that key must still
/// evaluate as "does not match," confirming this is genuine set
/// membership, not "any value accepted once the key is known."
#[test]
fn a_target_has_atomic_value_the_target_does_not_report_is_not_enabled() {
    let manifest = r#"
            [target.'cfg(target_has_atomic = "128")'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(!enabled.contains("dep"));
}

/// Verified directly against `rustc --print cfg --target wasm32-wasip1`:
/// that target always reports `panic = "abort"` — not a target-arch
/// property like the rest of the table, but still a real, always-true
/// predicate for the capsule's own build (Codex review on #2739, round
/// 17, P1).
#[test]
fn a_panic_abort_target_specific_dependency_also_enables_the_dependency() {
    let manifest = r#"
            [target.'cfg(panic = "abort")'.dependencies]
            dep = { version = "1", optional = true }

            [features]
            default = ["dep/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(enabled.contains("dep"));
}

/// `dep?/extra` (the weak-dependency form) makes no promise that `dep`
/// itself is on — only that IF something else enables it, `extra`
/// comes along too — so it must not enable `dep`.
#[test]
fn a_weak_dependency_feature_reference_does_not_enable_the_dependency() {
    let manifest = r#"
            [features]
            default = ["dep?/extra"]
        "#;
    let enabled = enabled_features_from_manifest(manifest, &[]);
    assert!(!enabled.contains("dep"));
}

#[test]
fn cfg_transitive_default_feature_is_included() {
    let mut features = BTreeSet::new();
    // Mirrors `default = ["a"]`, `a = ["b"]` already expanded by
    // `enabled_features_from_manifest`.
    features.insert("a".to_owned());
    features.insert("b".to_owned());
    let scan = scan_sources_with_features(
        &[(
            "src/main.rs",
            r#"
                #[cfg(feature = "b")]
                #[edge]
                fn shown() {}
                "#,
        )],
        &features,
    );
    assert_eq!(scan.names(), vec!["shown"]);
}

#[test]
fn resolve_edge_scan_honors_cargo_toml_default_features() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        r#"
            [package]
            name = "demo"
            version = "0.1.0"

            [features]
            default = ["a"]
            a = ["b"]
            unused = []
            "#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/main.rs"),
        r#"
            #[cfg(feature = "b")]
            #[edge]
            fn shown() {}

            #[cfg(feature = "unused")]
            #[edge]
            fn hidden() {}
            "#,
    )
    .unwrap();

    let scan = resolve_edge_scan(dir.path());
    assert_eq!(scan.names(), vec!["shown"]);
}

/// A hyphenated package name (`my-app`) compiles to the Rust crate
/// identifier `my_app` — `-` is not legal in a Rust identifier — so
/// `edge_routes![my_app::show]` must match, not `edge_routes![my-app::show]`
/// (which is not even valid Rust and could never appear as written).
///
/// Written to `src/lib.rs`, not `src/main.rs`: the crate-name-qualified
/// form only means anything against a real library crate — real Rust has
/// no way for `src/main.rs` to reference itself by the package's own
/// name, only `crate::` does that (round 15, P2, see
/// `crate_context_from_file`'s own doc on why `src/main.rs` now gets a
/// distinct identity from the library's).
#[test]
fn resolve_edge_scan_derives_the_rust_crate_name_from_a_hyphenated_package() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        "#[edge]\npub fn show() {}\nfn wire() { edge_routes![my_app::show]; }\n",
    )
    .unwrap();

    let scan = resolve_edge_scan(dir.path());
    assert_eq!(scan.crate_name.as_deref(), Some("my_app"));
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

#[test]
fn rust_crate_name_from_manifest_converts_hyphens_to_underscores() {
    let table =
        toml::from_str::<toml::Table>("[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n")
            .unwrap();
    assert_eq!(
        rust_crate_name_from_manifest(&table).as_deref(),
        Some("my_app")
    );
}

#[test]
fn rust_crate_name_from_manifest_prefers_an_explicit_lib_name() {
    let table = toml::from_str::<toml::Table>(
            "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n\n[lib]\nname = \"totally_different\"\n",
        )
        .unwrap();
    assert_eq!(
        rust_crate_name_from_manifest(&table).as_deref(),
        Some("totally_different")
    );
}

/// `premium` just because `premium` is not in the manifest's own
/// `default = [...]` — the real build turns it on, so the scan must too
/// (Codex review on #2739, P1).
#[test]
fn resolve_edge_scan_with_extra_file_honors_explicitly_requested_features() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        r#"
            [package]
            name = "demo"
            version = "0.1.0"

            [features]
            default = []
            premium = []
            "#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/main.rs"),
        r#"
            #[cfg(feature = "premium")]
            #[edge]
            fn premium_only() {}
            "#,
    )
    .unwrap();

    // Without the requested feature, the route looks cfg'd-out.
    assert!(resolve_edge_scan(dir.path()).is_empty());
    // With it requested, exactly as `--features premium` would forward,
    // the route must be found.
    let scan = resolve_edge_scan_with_extra_file(dir.path(), &["premium"], None);
    assert_eq!(scan.names(), vec!["premium_only"]);
}

// --- qualified registration matching ---

#[test]
fn qualified_registration_does_not_match_a_same_named_fn_in_another_module() {
    let scan = scan_one(
        r"
            mod users {
                #[edge]
                pub fn show() {}
            }
            mod admin {
                #[edge]
                pub fn show() {}
            }

            fn wire() { edge_routes![users::show]; }
            ",
    );
    let unregistered: Vec<&EdgeFn> = scan.unregistered();
    assert_eq!(unregistered.len(), 1, "{unregistered:?}");
    assert_eq!(unregistered[0].name, "show");
    assert_eq!(unregistered[0].module_path, vec!["admin".to_owned()]);

    let registered: Vec<&str> = scan
        .registered_fns()
        .iter()
        .map(|f| f.name.as_str())
        .collect();
    assert_eq!(registered, vec!["show"]);
    assert_eq!(
        scan.registered_fns()[0].module_path,
        vec!["users".to_owned()]
    );
}

#[test]
fn qualified_registration_matches_a_genuinely_nested_fn() {
    let scan = scan_one(
        r"
            mod routes {
                #[edge]
                pub fn nested() {}
            }
            fn wire() { edge_routes![routes::nested]; }
            ",
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(scan.registered_fns().len(), 1);
}

/// `edge_routes![crate::users::show]` is the same route as `users::show`
/// — `crate::` is Cargo's own absolute-path prefix, not part of the
/// module chain `f.module_path` records. Without stripping it, this
/// registration would compare `["crate", "users"]` against `["users"]`,
/// never match, and wrongly warn that `show` is unregistered.
#[test]
fn a_crate_qualified_registration_matches_its_module_path() {
    let scan = scan_one(
        r"
            mod users {
                #[edge]
                pub fn show() {}
            }
            fn wire() { edge_routes![crate::users::show]; }
            ",
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(scan.registered_fns().len(), 1);
}

/// `show`'s module path is genuinely empty here — declared directly in
/// `src/lib.rs`, a crate root — not "unknown". A qualified registration
/// for a *different* module must not wildcard-match it just because its
/// path happens to be empty: that would let `edge_routes![users::show]`
/// silently satisfy this crate-root `show`, hiding that it is really
/// unregistered while a same-named `users::show` (if one existed) would
/// look doubly registered.
#[test]
fn a_qualified_registration_does_not_wildcard_match_a_crate_root_fn() {
    let scan = scan_one(
        r"
            #[edge]
            pub fn show() {}

            fn wire() { edge_routes![users::show]; }
            ",
    );
    let unregistered: Vec<&EdgeFn> = scan.unregistered();
    assert_eq!(unregistered.len(), 1, "{unregistered:?}");
    assert_eq!(unregistered[0].name, "show");
    assert!(unregistered[0].module_path.is_empty());
    assert!(scan.registered_fns().is_empty());
}

/// `edge_routes![self::show]` written inside `mod users { ... }` names
/// `users::show`, the same as writing `users::show` (or just `show`)
/// there — `self` is Cargo's own name for "the current module", not a
/// literal path segment to compare against `show`'s recorded module
/// path of `["users"]`.
#[test]
fn a_self_qualified_registration_resolves_to_its_enclosing_module() {
    let scan = scan_one(
        r"
            mod users {
                #[edge]
                pub fn show() {}

                fn wire() { edge_routes![self::show]; }
            }
            ",
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(scan.registered_fns().len(), 1);
}

/// `edge_routes![super::show]` written inside a nested `mod admin { ... }`
/// names the parent module's `show`, not a same-named `admin::show`.
#[test]
fn a_super_qualified_registration_resolves_to_the_parent_module() {
    let scan = scan_one(
        r"
            #[edge]
            pub fn show() {}

            mod admin {
                fn wire() { edge_routes![super::show]; }
            }
            ",
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(scan.registered_fns().len(), 1);
}

/// `edge_routes![my_crate::show]` — the crate's own `[package] name`
/// used as a path root — is Rust's other spelling for `crate::show`.
/// `scan.crate_name` is set the way `resolve_edge_scan_with_extra_file`
/// sets it from a real manifest; `scan_one`'s inline-source tests have
/// no manifest to read it from, so it is set directly here.
#[test]
fn a_crate_name_qualified_registration_matches_its_module_path() {
    let mut scan = scan_one(
        r"
            #[edge]
            pub fn show() {}

            fn wire() { edge_routes![edgeapp::show]; }
            ",
    );
    scan.crate_name = Some("edgeapp".to_owned());
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(scan.registered_fns().len(), 1);
}

/// A package name that collides with a Rust keyword (`name = "type"`)
/// compiles to a crate identifier only legal in path position spelled as
/// a raw identifier (`edge_routes![r#type::show]`) — the tokenizer keeps
/// that `r#` prefix verbatim, but `crate_name` itself never carries one,
/// so the comparison must normalize it away (Codex review on #2739,
/// round 22, P2).
#[test]
fn a_raw_identifier_crate_name_qualified_registration_matches_its_module_path() {
    let mut scan = scan_one(
        r"
            #[edge]
            pub fn show() {}

            fn wire() { edge_routes![r#type::show]; }
            ",
    );
    scan.crate_name = Some("type".to_owned());
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(scan.registered_fns().len(), 1);
}

/// A CONVENTIONAL library module declared `mod r#type;` at the crate
/// root: Rust loads `src/type.rs` (verified directly), so the ordinary
/// `src/` walk's `crate_context_from_file` derives module path `["type"]`
/// for that file — no `r#` at all, since it comes from the literal file
/// name — while a registration written as
/// `edge_routes![my_app::r#type::show]` tokenizes its qualifier with the
/// `r#` intact. The two spellings must still compare equal (Codex review
/// on #2739, round 22, P2).
#[test]
fn a_raw_identifier_modules_conventional_file_still_matches_its_registration() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        "mod r#type;\nfn wire() { edge_routes![my_app::r#type::show]; }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/type.rs"),
        "#[edge]\npub fn show() {}\n",
    )
    .unwrap();

    let scan = resolve_edge_scan(dir.path());
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(scan.registered_fns().len(), 1);
}

/// `edge_routes![::my_crate::show]` — the leading `::` anchors the path
/// to a crate root the same way an explicit `my_crate::show` already
/// does, ruling out a same-named local item shadowing the crate name.
/// It must match the same as the unanchored form, not fail to match at
/// all because of the leading separator (Codex review on #2739, round 9,
/// P2).
#[test]
fn a_leading_double_colon_qualified_registration_matches_its_module_path() {
    let mut scan = scan_one(
        r"
            #[edge]
            pub fn show() {}

            fn wire() { edge_routes![::edgeapp::show]; }
            ",
    );
    scan.crate_name = Some("edgeapp".to_owned());
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(scan.registered_fns().len(), 1);
}

/// A qualifier that is neither `crate` nor the scanned crate's own name
/// still does not wildcard-match a crate-root function — only the exact
/// `crate_name` earns the same treatment as `crate`.
#[test]
fn an_unrelated_qualifier_does_not_match_even_with_a_crate_name_set() {
    let mut scan = scan_one(
        r"
            #[edge]
            pub fn show() {}

            fn wire() { edge_routes![otherpkg::show]; }
            ",
    );
    scan.crate_name = Some("edgeapp".to_owned());
    assert_eq!(
        scan.registered_fns().len(),
        0,
        "{:?}",
        scan.registered_fns()
    );
}

/// `edge_routes![v1::show]` written inside `mod api { mod v1 { ... } }`
/// is an ordinary relative reference: real Rust resolves `v1` against
/// the invocation's own module first, giving `api::v1::show`. This
/// scanner deliberately does not resolve that — round 5 tried it and
/// round 6's Codex review found a real false positive it could cause
/// (see [`registration_candidates`]'s doc) — so this reports as a
/// false-positive "unregistered" warning, the documented safe direction,
/// rather than as a match.
#[test]
fn a_relative_child_module_registration_is_left_unresolved() {
    let scan = scan_one(
        r"
            mod api {
                mod v1 {
                    #[edge]
                    pub fn show() {}
                }
                fn wire() { edge_routes![v1::show]; }
            }
            ",
    );
    let unregistered: Vec<&EdgeFn> = scan.unregistered();
    assert_eq!(unregistered.len(), 1, "{unregistered:?}");
    assert_eq!(
        unregistered[0].module_path,
        vec!["api".to_owned(), "v1".to_owned()]
    );
    assert!(scan.registered_fns().is_empty());
}

/// A `pub use crate::handlers::*;` glob re-export makes `handlers::show`
/// also reachable as `api::show` in real Rust, but this scan does not
/// track `use` at all (see the module doc's "Recognition limits"), so a
/// registration written against the re-exported path reports the same
/// safe-direction false-positive "unregistered" warning as an unresolved
/// `use`-alias, rather than crediting `handlers::show` (Codex review on
/// #2739, round 22, P2 — investigated, not applied).
#[test]
fn a_glob_reexported_registration_is_left_unresolved() {
    let scan = scan_one(
        r"
            mod handlers {
                #[edge]
                pub fn show() {}
            }
            mod api {
                pub use crate::handlers::*;
            }
            fn wire() { edge_routes![api::show]; }
            ",
    );
    let unregistered: Vec<&EdgeFn> = scan.unregistered();
    assert_eq!(unregistered.len(), 1, "{unregistered:?}");
    assert_eq!(unregistered[0].module_path, vec!["handlers".to_owned()]);
    assert!(scan.registered_fns().is_empty());
}

/// Leaving a relative reference unresolved must not accidentally
/// wildcard-match either side of a sibling-module pair: with `mod a {
/// mod x { ... } }` and `mod b { mod x { ... } }`, `edge_routes![x::f]`
/// written inside `mod b` matches neither — the exact scenario the
/// exact-equality match in `is_registered` exists to keep from silently
/// muting a real "unregistered" warning.
#[test]
fn a_relative_child_module_registration_does_not_shadow_a_sibling() {
    let scan = scan_one(
        r"
            mod a {
                mod x {
                    #[edge]
                    pub fn f() {}
                }
            }
            mod b {
                mod x {
                    #[edge]
                    pub fn f() {}
                }
                fn wire() { edge_routes![x::f]; }
            }
            ",
    );
    assert_eq!(scan.unregistered().len(), 2, "{:?}", scan.unregistered());
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
}

/// `mod users;` / `mod admin;` (separate files, not inline `mod { }`
/// blocks) must derive the same module path from each file's location, so
/// a same-named `admin::show` cannot pass as a match for a registration of
/// `users::show`. This is the out-of-line counterpart to
/// `qualified_registration_does_not_match_a_same_named_fn_in_another_module`.
#[test]
fn module_path_is_derived_from_an_out_of_line_modules_file() {
    let scan = scan_sources(&[
        ("src/users.rs", "#[edge]\npub fn show() {}\n"),
        ("src/admin.rs", "#[edge]\npub fn show() {}\n"),
        (
            "src/lib.rs",
            "mod users; mod admin; fn wire() { edge_routes![users::show]; }",
        ),
    ]);

    let unregistered: Vec<&EdgeFn> = scan.unregistered();
    assert_eq!(unregistered.len(), 1, "{unregistered:?}");
    assert_eq!(unregistered[0].name, "show");
    assert_eq!(unregistered[0].module_path, vec!["admin".to_owned()]);

    let registered = scan.registered_fns();
    assert_eq!(registered.len(), 1, "{registered:?}");
    assert_eq!(registered[0].name, "show");
    assert_eq!(registered[0].module_path, vec!["users".to_owned()]);
}

/// `src/bin/<name>.rs` is Cargo's own crate root for that `[[bin]]`
/// target, not a `bin::edge_capsule` submodule of the app's library
/// crate — so a handler declared directly in it has an empty module
/// path, and `edge_routes![crate::show]` written in that same file
/// matches it.
#[test]
fn a_flat_bin_target_file_is_its_own_crate_root() {
    let scan = scan_sources(&[(
        "src/bin/edge-capsule.rs",
        "#[edge]\npub fn show() {}\nfn main() { edge_routes![crate::show]; }\n",
    )]);
    assert_eq!(scan.functions[0].module_path, Vec::<String>::new());
    assert_eq!(scan.functions[0].crate_root, "bin:edge-capsule");
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// `src/lib.rs` and `src/bin/edge-capsule.rs` can each declare a
/// crate-root `show` — both with an *empty* `module_path`, since each is
/// its own crate's root — so `edge_routes![crate::show]` written in the
/// capsule must credit only the capsule's own `show`, never the
/// library's unrelated same-named one (Codex review on #2739, round 7,
/// P2).
#[test]
fn crate_qualified_registrations_do_not_cross_a_bin_targets_crate_boundary() {
    let scan = scan_sources(&[
        ("src/lib.rs", "#[edge]\npub fn show() {}\n"),
        (
            "src/bin/edge-capsule.rs",
            "#[edge]\npub fn show() {}\nfn main() { edge_routes![crate::show]; }\n",
        ),
    ]);

    let unregistered: Vec<&EdgeFn> = scan.unregistered();
    assert_eq!(unregistered.len(), 1, "{unregistered:?}");
    assert_eq!(unregistered[0].file, "src/lib.rs");

    let registered = scan.registered_fns();
    assert_eq!(registered.len(), 1, "{registered:?}");
    assert_eq!(registered[0].file, "src/bin/edge-capsule.rs");
}

/// `src/main.rs` (the package's own implicit default binary) and
/// `src/lib.rs` are two separate crates too, exactly like a named
/// `[[bin]]` — `crate::show` written in `main.rs` must credit only
/// `main.rs`'s own `show`, never the library's unrelated same-named one
/// (Codex review on #2739, round 15, P2).
#[test]
fn crate_qualified_registrations_do_not_cross_the_default_binarys_crate_boundary() {
    let scan = scan_sources(&[
        ("src/lib.rs", "#[edge]\npub fn show() {}\n"),
        (
            "src/main.rs",
            "#[edge]\npub fn show() {}\nfn main() { edge_routes![crate::show]; }\n",
        ),
    ]);

    let unregistered: Vec<&EdgeFn> = scan.unregistered();
    assert_eq!(unregistered.len(), 1, "{unregistered:?}");
    assert_eq!(unregistered[0].file, "src/lib.rs");

    let registered = scan.registered_fns();
    assert_eq!(registered.len(), 1, "{registered:?}");
    assert_eq!(registered[0].file, "src/main.rs");
}

/// A crate-name-qualified registration (`my_app::show`) can only ever
/// mean the library crate in real Rust — a crate has no way to refer to
/// itself by its own external name, only `crate::` does that. Written
/// from within `src/main.rs`, `edgeapp::show` must reach the library's
/// `show`, not `main.rs`'s own same-named one — so `main.rs`'s `show`
/// stays unregistered even though a same-named function elsewhere was
/// credited.
#[test]
fn a_crate_name_qualified_registration_does_not_match_the_default_binarys_own_function() {
    let mut scan = scan_sources(&[
        ("src/lib.rs", "#[edge]\npub fn show() {}\n"),
        (
            "src/main.rs",
            "#[edge]\npub fn show() {}\nfn main() { edge_routes![edgeapp::show]; }\n",
        ),
    ]);
    scan.crate_name = Some("edgeapp".to_owned());

    let unregistered: Vec<&EdgeFn> = scan.unregistered();
    assert_eq!(unregistered.len(), 1, "{unregistered:?}");
    assert_eq!(unregistered[0].file, "src/main.rs");

    let registered = scan.registered_fns();
    assert_eq!(registered.len(), 1, "{registered:?}");
    assert_eq!(registered[0].file, "src/lib.rs");
}

/// Also verified through a real project directory (not just in-memory
/// sources): `src/main.rs`'s own `show`, registered there with a bare
/// `edge_routes![show]`, must not accidentally satisfy the library's
/// unrelated `show`.
#[test]
fn resolve_edge_scan_gives_src_main_rs_its_own_crate_identity() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("src/lib.rs"), "#[edge]\npub fn show() {}\n").unwrap();
    std::fs::write(
        dir.path().join("src/main.rs"),
        "#[edge]\npub fn show() {}\nfn main() { edge_routes![crate::show]; }\n",
    )
    .unwrap();

    let scan = resolve_edge_scan(dir.path());
    let unregistered: Vec<&EdgeFn> = scan.unregistered();
    assert_eq!(unregistered.len(), 1, "{unregistered:?}");
    assert_eq!(unregistered[0].file, "src/lib.rs");
}

/// A custom `[lib] path` (the library target compiled from a file other
/// than the conventional `src/lib.rs`) must be treated as the crate
/// root too — an empty module path, not one derived from its own file
/// name — the same way a custom `[[bin]] path` already is (Codex review
/// on #2739, round 20, P2).
#[test]
fn resolve_edge_scan_honors_a_custom_lib_path_as_the_crate_root() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n\n[lib]\npath = \"src/app.rs\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/app.rs"),
        "#[edge]\npub fn show() {}\nfn wire() { edge_routes![my_app::show]; }\n",
    )
    .unwrap();

    let scan = resolve_edge_scan(dir.path());
    assert_eq!(scan.functions[0].module_path, Vec::<String>::new());
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// A custom `[lib] path` nested under its own subdirectory
/// (`src/custom/app.rs`) whose root declares an out-of-line submodule
/// (`mod routes;`, resolving to `src/custom/routes.rs`) must resolve
/// that submodule's module path the same way real Rust does — relative
/// to the crate root (`routes`), not `crate_context_from_file`'s
/// directory-mirrors-module heuristic, which would invent a spurious
/// leading `custom` segment from the enclosing directory name (Codex
/// review on #2739, round 22, P2).
#[test]
fn resolve_edge_scan_resolves_a_nested_custom_lib_paths_own_submodule() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src/custom")).unwrap();
    std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n\n[lib]\npath = \"src/custom/app.rs\"\n",
        )
        .unwrap();
    std::fs::write(dir.path().join("src/custom/app.rs"), "mod routes;\n").unwrap();
    std::fs::write(
        dir.path().join("src/custom/routes.rs"),
        "#[edge]\npub fn show() {}\nfn wire() { edge_routes![my_app::routes::show]; }\n",
    )
    .unwrap();

    let scan = resolve_edge_scan(dir.path());
    assert_eq!(scan.functions.len(), 1, "{:?}", scan.functions);
    assert_eq!(scan.functions[0].module_path, vec!["routes".to_owned()]);
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// A custom `[lib] path`'s own out-of-line submodule can ALSO carry a
/// `#[path = "..."]` override — `scan_bin_crate_tree`'s BFS (following
/// `mod` declarations directly, since a non-conventional crate tree has
/// no directory convention to fall back on) previously never consulted
/// the attribute at all, so the redirected file was invisible to it
/// entirely: neither the ordinary `src/` walk's own `#[path]`-override
/// pass (round 31, scoped to that walk only) nor this BFS ever reached
/// it (Codex review on #2739, round 35, P1).
#[test]
fn resolve_edge_scan_follows_a_path_attribute_in_a_custom_lib_paths_crate_tree() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n\n[lib]\npath = \"src/app.rs\"\n",
    )
    .unwrap();
    std::fs::write(
            dir.path().join("src/app.rs"),
            "#[path = \"actual.rs\"]\nmod handlers;\nfn wire() { edge_routes![my_app::handlers::show]; }\n",
        )
        .unwrap();
    std::fs::write(
        dir.path().join("src/actual.rs"),
        "#[edge]\npub fn show() {}\n",
    )
    .unwrap();

    let scan = resolve_edge_scan(dir.path());
    assert_eq!(scan.functions.len(), 1, "{:?}", scan.functions);
    assert_eq!(scan.functions[0].module_path, vec!["handlers".to_owned()]);
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// With `[package] autobins = false` and no `[[bin]]` entry naming it,
/// `src/bin/foo.rs` is not compiled as its own crate at all — verified
/// directly via a real build (no binary is produced, and `cargo
/// metadata` lists no `bin` target). Here it is an ordinary library
/// submodule instead, reached via `mod bin { mod foo; }` in `src/lib.rs`
/// (a real, if coincidentally-named, inline module — Rust resolves its
/// own out-of-line `foo` at `src/bin/foo.rs` by the same
/// directory-mirrors-modules rule). Before this fix, the plain `src/`
/// walk unconditionally classified any file under `src/bin/` as its own
/// `bin:<name>` crate regardless of `autobins`, so `foo`'s real module
/// path (`bin::foo`) was never matched by `edge_routes![crate::bin::foo::show]`
/// (Codex review on #2739, round 35, P2).
#[test]
fn resolve_edge_scan_treats_an_unreal_src_bin_file_as_an_ordinary_library_submodule_when_autobins_is_off()
 {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src/bin")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\nautobins = false\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        r"
            mod bin {
                mod foo;
            }
            fn wire() { edge_routes![crate::bin::foo::show]; }
            ",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/bin/foo.rs"),
        "#[edge]\npub fn show() {}\n",
    )
    .unwrap();

    let scan = resolve_edge_scan(dir.path());
    assert_eq!(scan.functions.len(), 1, "{:?}", scan.functions);
    assert_eq!(scan.functions[0].crate_root, "");
    assert_eq!(
        scan.functions[0].module_path,
        vec!["bin".to_owned(), "foo".to_owned()]
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// Same idea, but an EXPLICIT `[[bin]] name = "foo"` entry names it —
/// `foo` genuinely is its own bin crate despite `autobins = false`, so
/// `src/bin/foo.rs` must still get the `bin:foo` identity.
#[test]
fn resolve_edge_scan_still_recognizes_an_explicitly_declared_bin_when_autobins_is_off() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src/bin")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\nautobins = false\n\n\
             [[bin]]\nname = \"foo\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/bin/foo.rs"),
        "#[edge]\npub fn show() {}\nfn wire() { edge_routes![show]; }\n",
    )
    .unwrap();

    let scan = resolve_edge_scan(dir.path());
    assert_eq!(scan.functions.len(), 1, "{:?}", scan.functions);
    assert_eq!(scan.functions[0].crate_root, "bin:foo");
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// The identical `autobins = false` mistake, but for `src/main.rs`
/// itself — verified directly via a real build that `autobins = false`
/// suppresses Cargo's automatic discovery of `src/main.rs` too, not
/// just `src/bin/*.rs` (a real build with no `[[bin]]` entry produces no
/// binary whatsoever). Without a real bin target, `src/main.rs` here
/// falls back to an ordinary (if inert) library-relative treatment
/// rather than the definitely-wrong `bin:main` identity.
#[test]
fn resolve_edge_scan_does_not_treat_src_main_as_its_own_crate_when_autobins_is_off_and_undeclared()
{
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\nautobins = false\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/main.rs"),
        "#[edge]\npub fn show() {}\nfn wire() { edge_routes![crate::show]; }\n",
    )
    .unwrap();

    let scan = resolve_edge_scan(dir.path());
    assert_eq!(scan.functions.len(), 1, "{:?}", scan.functions);
    assert_eq!(scan.functions[0].crate_root, "", "{:?}", scan.functions);
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// A `#[path = "actual.rs"] mod handlers;` declaration redirects which
/// FILE backs the module without renaming it — real Rust still resolves
/// `handlers::show`, never `actual::show`. Before this scan resolved
/// `#[path]` overrides, the ordinary `src/` walk (plain directory
/// listing, not `mod`-declaration following) found `src/actual.rs` and
/// guessed its module path straight from that filename instead (Codex
/// review on #2739, round 31, P2).
#[test]
fn resolve_edge_scan_resolves_a_path_attribute_out_of_line_modules_real_name() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
            dir.path().join("src/lib.rs"),
            "#[path = \"actual.rs\"]\nmod handlers;\nfn wire() { edge_routes![crate::handlers::show]; }\n",
        )
        .unwrap();
    std::fs::write(
        dir.path().join("src/actual.rs"),
        "#[edge]\npub fn show() {}\n",
    )
    .unwrap();

    let scan = resolve_edge_scan(dir.path());
    assert_eq!(scan.functions.len(), 1, "{:?}", scan.functions);
    assert_eq!(scan.functions[0].module_path, vec!["handlers".to_owned()]);
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// Same idea, but the `#[path]`-attributed `mod` is nested inside an
/// INLINE module — the override's real module path must include that
/// enclosing inline segment too, not just the mod's own name, AND the
/// target file must be resolved relative to the DIRECTORY THAT MODULE
/// PATH IMPLIES (`src/api/actual.rs`), not the declaring file's own
/// physical directory (`src/actual.rs`) — verified directly via a real
/// build that `mod api { #[path = "actual.rs"] mod handlers; }` in
/// `src/lib.rs` finds `src/api/actual.rs` (Codex review on #2739,
/// round 33, P2 — round 31's own fix joined `#[path]`'s value directly
/// onto the declaring file's directory, ignoring any enclosing inline
/// module).
#[test]
fn resolve_edge_scan_resolves_a_path_attribute_mod_nested_inside_an_inline_module() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src/api")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        r#"
            mod api {
                #[path = "actual.rs"]
                mod handlers;
            }
            fn wire() { edge_routes![crate::api::handlers::show]; }
            "#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/api/actual.rs"),
        "#[edge]\npub fn show() {}\n",
    )
    .unwrap();

    let scan = resolve_edge_scan(dir.path());
    assert_eq!(scan.functions.len(), 1, "{:?}", scan.functions);
    assert_eq!(
        scan.functions[0].module_path,
        vec!["api".to_owned(), "handlers".to_owned()]
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// Same idea again, but the enclosing inline module is declared inside
/// an already OUT-OF-LINE file (`src/foo.rs`, reached via a plain,
/// non-aliased `mod foo;`) rather than directly in `src/lib.rs` —
/// verified directly via a real build that `mod inline { #[path =
/// "actual.rs"] mod handlers; }` in `src/foo.rs` finds
/// `src/foo/inline/actual.rs`, never `src/inline/actual.rs`. The
/// declaring file's own physical PARENT directory (`src/`, from
/// `declaring_file.parent()`) is the wrong base for this fold: `foo.rs`
/// itself is not `src/lib.rs`, so its own conventional child directory
/// is `src/foo/`, not `src/` (Codex review on #2739, round 46, P2).
#[test]
fn resolve_edge_scan_resolves_a_path_attribute_mod_nested_inside_an_inline_module_of_an_out_of_line_file()
 {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src/foo/inline")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("src/lib.rs"), "mod foo;\n").unwrap();
    std::fs::write(
        dir.path().join("src/foo.rs"),
        r#"
            mod inline {
                #[path = "actual.rs"]
                mod handlers;
            }
            fn wire() { edge_routes![crate::foo::inline::handlers::show]; }
            "#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/foo/inline/actual.rs"),
        "#[edge]\npub fn show() {}\n",
    )
    .unwrap();

    let scan = resolve_edge_scan(dir.path());
    assert_eq!(scan.functions.len(), 1, "{:?}", scan.functions);
    assert_eq!(
        scan.functions[0].module_path,
        vec!["foo".to_owned(), "inline".to_owned(), "handlers".to_owned()]
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// Same as above, but the manifest spells the custom `[lib] path` with a
/// leading `./` (`./src/app.rs`) — a dot-component Cargo normalizes away
/// to the same `src/app.rs` target, so the scan's own crate-root
/// identity check must resolve the same way rather than comparing the
/// raw manifest string against the walk's already-normalized `rel`
/// (Codex review on #2739, round 21, P2).
#[test]
fn resolve_edge_scan_honors_a_dot_component_custom_lib_path() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n\n[lib]\npath = \"./src/app.rs\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/app.rs"),
        "#[edge]\npub fn show() {}\nfn wire() { edge_routes![my_app::show]; }\n",
    )
    .unwrap();

    let scan = resolve_edge_scan(dir.path());
    assert_eq!(scan.functions.len(), 1, "{:?}", scan.functions);
    assert_eq!(scan.functions[0].module_path, Vec::<String>::new());
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// Same as above, but the manifest spells the custom `[lib] path` with a
/// `..` component (`src/sub/../app.rs`) that lexically resolves to the
/// same `src/app.rs` the ordinary walk finds directly. Unlike a `.`
/// component, Rust's own `Path`/`PathBuf` equality does NOT collapse
/// `..` (verified directly), so without normalizing it first, the file
/// was scanned twice — once via `scan_bin_crate_tree` with the correct
/// crate-root identity, once via the ordinary walk with a wrong
/// library-submodule one — reporting the same handler as both
/// registered and (under its wrong identity) unregistered (Codex review
/// on #2739, round 22, P2).
#[test]
fn resolve_edge_scan_honors_a_dot_dot_component_custom_lib_path() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src/sub")).unwrap();
    std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n\n[lib]\npath = \"src/sub/../app.rs\"\n",
        )
        .unwrap();
    std::fs::write(
        dir.path().join("src/app.rs"),
        "#[edge]\npub fn show() {}\nfn wire() { edge_routes![my_app::show]; }\n",
    )
    .unwrap();

    let scan = resolve_edge_scan(dir.path());
    assert_eq!(scan.functions.len(), 1, "{:?}", scan.functions);
    assert_eq!(scan.functions[0].module_path, Vec::<String>::new());
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// Same as above, but the custom `[lib] path` points OUTSIDE `src/`
/// entirely — the ordinary `src/`-directory walk never reaches it at
/// all, so it needs its own dedicated scan via `scan_bin_crate_tree`
/// (Codex review on #2739, round 21, P1).
#[test]
fn resolve_edge_scan_honors_a_custom_lib_path_outside_src() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("lib")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n\n[lib]\npath = \"lib/app.rs\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("lib/app.rs"),
        "#[edge]\npub fn show() {}\nfn wire() { edge_routes![my_app::show]; }\n",
    )
    .unwrap();

    let scan = resolve_edge_scan(dir.path());
    assert_eq!(scan.functions.len(), 1, "{:?}", scan.functions);
    assert_eq!(scan.functions[0].module_path, Vec::<String>::new());
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// A custom `[lib] path` REPLACES the conventional `src/lib.rs` as this
/// crate's library root — Cargo never compiles `src/lib.rs` at all once
/// `[lib] path` points elsewhere, even when the file still exists on
/// disk with its own `#[edge]` handler — verified directly via a real
/// build (a `compile_error!` placed in such a `src/lib.rs` does not fail
/// the build). The ordinary `src/`-directory walk previously still
/// scanned that now-inactive file, reporting its stale, never-compiled
/// handler as a real but unregistered route and wrongly failing
/// preflight for an otherwise valid capsule (Codex review on #2739,
/// round 46, P2).
#[test]
fn resolve_edge_scan_excludes_the_inactive_conventional_lib_source() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n\n[lib]\npath = \"src/app.rs\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/app.rs"),
        "#[edge]\npub fn show() {}\nfn wire() { edge_routes![my_app::show]; }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        "#[edge]\npub fn stale() {}\n",
    )
    .unwrap();

    let scan = resolve_edge_scan(dir.path());
    assert_eq!(scan.functions.len(), 1, "{:?}", scan.functions);
    assert_eq!(scan.functions[0].name, "show");
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// A project combining an out-of-`src/` custom `[lib] path` AND an
/// out-of-tree custom `[[bin]]` path at once: both must get their own,
/// independent crate roots, and a bare `edge_routes![show]` inside the
/// bin crate must not be credited by the library's same-named function
/// (Codex review on #2739, round 21, P2).
#[test]
fn resolve_edge_scan_with_extra_file_honors_a_custom_lib_path_outside_src_alongside_a_custom_bin_path()
 {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("lib")).unwrap();
    std::fs::create_dir_all(dir.path().join("cmd")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        r#"
            [package]
            name = "demo"
            version = "0.1.0"

            [lib]
            path = "lib/app.rs"

            [[bin]]
            name = "edge-capsule"
            path = "cmd/edge.rs"
            "#,
    )
    .unwrap();
    std::fs::write(dir.path().join("lib/app.rs"), "#[edge]\npub fn show() {}\n").unwrap();
    std::fs::write(
        dir.path().join("cmd/edge.rs"),
        "#[edge]\npub fn show() {}\nfn main() { edge_routes![crate::show]; }\n",
    )
    .unwrap();

    let scan =
        resolve_edge_scan_with_extra_file(dir.path(), &[], Some(&dir.path().join("cmd/edge.rs")));

    let unregistered = scan.unregistered();
    assert_eq!(unregistered.len(), 1, "{unregistered:?}");
    assert_eq!(unregistered[0].file, "lib/app.rs");

    let registered = scan.registered_fns();
    assert_eq!(registered.len(), 1, "{registered:?}");
    assert_eq!(registered[0].file, "cmd/edge.rs");
}

/// A *bare* registration, unlike the `crate::`-qualified one above, DOES
/// cross a `[[bin]]` target's crate boundary: `use my_app::handlers::*;`
/// followed by a bare `edge_routes![show]` is ordinary, valid Rust this
/// scanner cannot see (it does not track `use` imports), so restricting
/// the match to the entry's own recorded crate turned that pattern into a
/// false "unregistered" scan — a hard, build-blocking error from
/// `run_edge_capsule_build` when it is the only route, not merely a
/// missed warning (Codex review on #2739, round 10, P2).
#[test]
fn a_bare_registration_crosses_a_bin_targets_crate_boundary() {
    let scan = scan_sources(&[
        ("src/lib.rs", "#[edge]\npub fn show() {}\n"),
        (
            "src/bin/edge-capsule.rs",
            "fn main() { edge_routes![show]; }\n",
        ),
    ]);
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(scan.registered_fns().len(), 1);
}

/// Same as above for the directory-style bin layout
/// (`src/bin/<name>/main.rs`), and its own sibling submodule
/// (`src/bin/<name>/routes.rs`) is relative to THAT crate's root, not to
/// `src/`.
#[test]
fn a_directory_style_bin_targets_own_submodule_is_relative_to_its_root() {
    let scan = scan_sources(&[
        (
            "src/bin/edge-capsule/main.rs",
            "mod routes; fn main() { edge_routes![routes::show]; }\n",
        ),
        (
            "src/bin/edge-capsule/routes.rs",
            "#[edge]\npub fn show() {}\n",
        ),
    ]);
    assert_eq!(scan.functions[0].module_path, vec!["routes".to_owned()]);
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// A custom `[[bin]] path` for the edge-capsule target pointing outside
/// `src/` (e.g. `path = "cmd/edge.rs"`) reaches the scan only through
/// `resolve_edge_scan_with_extra_file`'s `extra_file`. It must get its
/// own crate root, not the library crate's — a `crate::`-qualified
/// registration written in it should resolve to its own handler, never
/// to a same-named library-crate function (Codex review on #2739, round
/// 8, P2).
#[test]
fn a_custom_out_of_tree_bin_path_is_its_own_crate_root() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::create_dir_all(dir.path().join("cmd")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        r#"
            [package]
            name = "demo"
            version = "0.1.0"

            [[bin]]
            name = "edge-capsule"
            path = "cmd/edge.rs"
            "#,
    )
    .unwrap();
    // A same-named library-crate function must not be credited by the
    // capsule's own bare `edge_routes![crate::show]`.
    std::fs::write(dir.path().join("src/lib.rs"), "#[edge]\npub fn show() {}\n").unwrap();
    std::fs::write(
        dir.path().join("cmd/edge.rs"),
        "#[edge]\npub fn show() {}\nfn main() { edge_routes![crate::show]; }\n",
    )
    .unwrap();

    let scan =
        resolve_edge_scan_with_extra_file(dir.path(), &[], Some(&dir.path().join("cmd/edge.rs")));

    let unregistered = scan.unregistered();
    assert_eq!(unregistered.len(), 1, "{unregistered:?}");
    assert_eq!(unregistered[0].file, "src/lib.rs");

    let registered = scan.registered_fns();
    assert_eq!(registered.len(), 1, "{registered:?}");
    assert_eq!(registered[0].file, "cmd/edge.rs");
}

/// A custom `[[bin]] path` nested several segments under `src/bin/`
/// itself (`src/bin/tools/capsule.rs`) is NEITHER of Cargo's own two
/// auto-discovery shapes (`src/bin/<name>.rs`, `src/bin/<name>/main.rs`)
/// — `crate_context_from_file`'s heuristic would otherwise treat `tools`
/// as a phantom bin name and `capsule` as its submodule, so a bare
/// `crate::`-qualified registration in the real capsule root would never
/// match its own root-level handler (Codex review on #2739, round 22,
/// P2).
#[test]
fn a_custom_bin_path_nested_under_src_bin_is_its_own_crate_root() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src/bin/tools")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        r#"
            [package]
            name = "demo"
            version = "0.1.0"

            [[bin]]
            name = "edge-capsule"
            path = "src/bin/tools/capsule.rs"
            "#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/bin/tools/capsule.rs"),
        "#[edge]\npub fn show() {}\nfn main() { edge_routes![crate::show]; }\n",
    )
    .unwrap();

    let scan = resolve_edge_scan_with_extra_file(
        dir.path(),
        &[],
        Some(&dir.path().join("src/bin/tools/capsule.rs")),
    );

    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    let registered = scan.registered_fns();
    assert_eq!(registered.len(), 1, "{registered:?}");
    assert_eq!(registered[0].file, "src/bin/tools/capsule.rs");
}

/// Even a CONVENTIONAL flat capsule root (`src/bin/edge-capsule.rs`,
/// `autobins = false`) needs `scan_bin_crate_tree`'s treatment: its own
/// out-of-line submodule (`mod routes;`, resolving to
/// `src/bin/routes.rs`) is indistinguishable on disk from an unrelated
/// second flat bin file, so the ordinary walk's `crate_context_from_file`
/// heuristic credited it with a phantom `bin:routes` identity instead of
/// treating it as `edge-capsule`'s own `routes` submodule (Codex review
/// on #2739, round 22, P2).
#[test]
fn a_conventional_flat_capsule_roots_own_submodule_is_scanned() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src/bin")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nautobins = false\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/bin/edge-capsule.rs"),
        "mod routes;\nfn main() { edge_routes![crate::routes::show]; }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/bin/routes.rs"),
        "#[edge]\npub fn show() {}\n",
    )
    .unwrap();

    let scan = resolve_edge_scan_with_extra_file(
        dir.path(),
        &[],
        Some(&dir.path().join("src/bin/edge-capsule.rs")),
    );

    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    let registered = scan.registered_fns();
    assert_eq!(registered.len(), 1, "{registered:?}");
    assert_eq!(registered[0].file, "src/bin/routes.rs");
    assert_eq!(registered[0].module_path, vec!["routes".to_owned()]);
}

/// A custom `[[bin]] path` INSIDE `src/` but outside the conventional
/// `src/bin/` (e.g. `path = "src/edge.rs"`) must also get its own crate
/// root — the ordinary library `src/` walk would otherwise credit it to
/// a fictitious library module named `edge`, and a bare
/// `crate::`-qualified registration written there would then look like
/// it lives in the wrong module entirely (Codex review on #2739, round
/// 13, P2).
#[test]
fn a_custom_in_src_bin_path_is_its_own_crate_root() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        r#"
            [package]
            name = "demo"
            version = "0.1.0"

            [[bin]]
            name = "edge-capsule"
            path = "src/edge.rs"
            "#,
    )
    .unwrap();
    std::fs::write(dir.path().join("src/lib.rs"), "#[edge]\npub fn show() {}\n").unwrap();
    std::fs::write(
        dir.path().join("src/edge.rs"),
        "#[edge]\npub fn show() {}\nfn main() { edge_routes![crate::show]; }\n",
    )
    .unwrap();

    let scan =
        resolve_edge_scan_with_extra_file(dir.path(), &[], Some(&dir.path().join("src/edge.rs")));

    let unregistered = scan.unregistered();
    assert_eq!(unregistered.len(), 1, "{unregistered:?}");
    assert_eq!(unregistered[0].file, "src/lib.rs");

    let registered = scan.registered_fns();
    assert_eq!(registered.len(), 1, "{registered:?}");
    assert_eq!(registered[0].file, "src/edge.rs");
    assert_eq!(registered[0].module_path, Vec::<String>::new());
}

/// An out-of-tree custom bin's own `mod routes;` must be followed and
/// scanned with the same bin crate identity — a valid registration
/// written only in that submodule was previously invisible, since the
/// capsule was scanned as a single file with no submodule traversal at
/// all (Codex review on #2739, round 13, P2).
#[test]
fn a_custom_out_of_tree_bins_out_of_line_submodule_is_scanned() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::create_dir_all(dir.path().join("cmd")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        r#"
            [package]
            name = "demo"
            version = "0.1.0"

            [[bin]]
            name = "edge-capsule"
            path = "cmd/edge.rs"
            "#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("cmd/edge.rs"),
        "mod routes;\nfn main() { edge_routes![routes::show]; }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("cmd/routes.rs"),
        "#[edge]\npub fn show() {}\n",
    )
    .unwrap();

    let scan =
        resolve_edge_scan_with_extra_file(dir.path(), &[], Some(&dir.path().join("cmd/edge.rs")));

    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    let registered = scan.registered_fns();
    assert_eq!(registered.len(), 1, "{registered:?}");
    assert_eq!(registered[0].file, "cmd/routes.rs");
    assert_eq!(registered[0].module_path, vec!["routes".to_owned()]);
    assert_eq!(registered[0].crate_root, "bin:edge-capsule");
}

/// Same as above, but the out-of-line submodule is declared with a
/// keyword-escaping raw identifier (`mod r#type;`) — `syn::Ident::to_string()`
/// keeps the `r#` prefix verbatim, but Rust's own file-system
/// module-resolution convention strips it (`mod r#type;` resolves to
/// `type.rs`, never `r#type.rs`, verified directly against a real
/// build), so the file lookup must normalize it away even though the
/// registration path keeps it (Codex review on #2739, round 22, P2).
#[test]
fn a_custom_out_of_tree_bins_raw_identifier_submodule_is_scanned() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::create_dir_all(dir.path().join("cmd")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        r#"
            [package]
            name = "demo"
            version = "0.1.0"

            [[bin]]
            name = "edge-capsule"
            path = "cmd/edge.rs"
            "#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("cmd/edge.rs"),
        "mod r#type;\nfn main() { edge_routes![r#type::show]; }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("cmd/type.rs"),
        "#[edge]\npub fn show() {}\n",
    )
    .unwrap();

    let scan =
        resolve_edge_scan_with_extra_file(dir.path(), &[], Some(&dir.path().join("cmd/edge.rs")));

    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    let registered = scan.registered_fns();
    assert_eq!(registered.len(), 1, "{registered:?}");
    assert_eq!(registered[0].file, "cmd/type.rs");
}

/// `if let Foo { x } = value() { .. }` has a struct PATTERN of its own,
/// with its own brace group, before the real body's brace — unlike an
/// expression, Rust's grammar allows a bare struct pattern here, so the
/// naive "first Brace ends the block" rule finds the pattern's brace
/// instead of the body's. A cfg'd-out one previously credited
/// `edge_routes![show]` INSIDE the still-excluded body as if it were a
/// separate, live statement, registering a handler real Rust drops
/// along with the rest of the `if let` (Codex review on #2739, round 38,
/// P2).
#[test]
fn cfg_false_if_let_struct_pattern_does_not_leak_its_body_as_a_separate_statement() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            struct Foo {
                x: i32,
            }

            fn value() -> Foo {
                Foo { x: 1 }
            }

            fn wire() {
                #[cfg(feature = "premium")]
                if let Foo { x } = value() {
                    edge_routes![crate::show];
                }
            }
            "#,
        &[],
    );
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert_eq!(scan.unregistered()[0].name, "show");
}

/// A `for Foo { x } in items { .. }` loop has the identical struct-
/// pattern-brace ambiguity as the `if let` case above, in its own
/// pattern rather than a `let`.
#[test]
fn cfg_false_for_loop_struct_pattern_does_not_leak_its_body_as_a_separate_statement() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            struct Foo {
                x: i32,
            }

            fn items() -> Vec<Foo> {
                Vec::new()
            }

            fn wire() {
                #[cfg(feature = "premium")]
                for Foo { x } in items() {
                    edge_routes![crate::show];
                }
            }
            "#,
        &[],
    );
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert_eq!(scan.unregistered()[0].name, "show");
}

/// A cfg'd-out `extern "C" { ... }` foreign block (no leading `unsafe`)
/// has no trailing `;` — verified directly via a real build — and after
/// `skip_forward_over_item_modifiers` skips `extern`/the ABI literal,
/// nothing distinguishes it from an ordinary bare Brace: the old code
/// only recognized `struct`/`enum`/`union`/`trait` there, so the generic
/// scan-to-`;` fallback ran through the excluded block and matched the
/// FIRST semicolon inside it (or past it), consuming the still-real
/// `edge_routes![show];` that followed along with it (Codex review on
/// #2739, round 38, P2).
#[test]
fn cfg_false_extern_block_without_unsafe_does_not_swallow_the_following_registration() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            fn wire() {
                #[cfg(feature = "premium")]
                extern "C" {
                    fn premium_only();
                }
                edge_routes![crate::show];
            }
            "#,
        &[],
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(
        scan.registered_fns().len(),
        1,
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.registered_fns()[0].name, "show");
}

/// `unsafe extern "C" { ... }` already reaches its own brace correctly
/// through the `"unsafe"` branch at the top of
/// `statement_without_semicolon_end` (which hands off to
/// `control_flow_block_end`'s opaque scan) — this locks that in as a
/// regression test alongside the no-`unsafe` case above, which needed
/// the fix.
#[test]
fn cfg_false_extern_block_with_unsafe_does_not_swallow_the_following_registration() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            fn wire() {
                #[cfg(feature = "premium")]
                unsafe extern "C" {
                    fn premium_only();
                }
                edge_routes![crate::show];
            }
            "#,
        &[],
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(
        scan.registered_fns().len(),
        1,
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.registered_fns()[0].name, "show");
}

/// An unparenthesized or-pattern over struct-LIKE enum-variant patterns
/// (`E::A { x } | E::B { x }`, no wrapping tuple parens around the
/// brace, unlike a tuple-variant payload) has MULTIPLE top-level
/// struct-pattern braces, each followed by `|` except the last —
/// verified directly via a real build. The round-38 fix only recognized
/// `=`/`in` after a pattern's brace, so an or-pattern's first brace
/// (followed by `|`) was still mistaken for the real body, crediting
/// `edge_routes![show]` from inside the still-excluded `if let` body as
/// a separate, live statement (Codex review on #2739, round 39, P2).
#[test]
fn cfg_false_if_let_or_pattern_does_not_leak_its_body_as_a_separate_statement() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            enum E {
                A { x: i32 },
                B { x: i32 },
            }

            fn value() -> E {
                E::A { x: 1 }
            }

            fn wire() {
                #[cfg(feature = "premium")]
                if let E::A { x } | E::B { x } = value() {
                    edge_routes![crate::show];
                }
            }
            "#,
        &[],
    );
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert_eq!(scan.unregistered()[0].name, "show");
}

/// A cfg'd-out bodyless trait method with a return type (`fn disabled()
/// -> ();`) is legal Rust — verified directly via a real build.
/// `simple_fn_body_index`'s return-type-tolerant loop previously
/// accepted the declaration's own `;` as ordinary punctuation and kept
/// scanning past it, mistaking the NEXT method's body brace for
/// `disabled`'s own — so that unrelated, still-active method's body
/// (and its `edge_routes![show]` call) was treated as part of the
/// excluded declaration and never visited (Codex review on #2739,
/// round 39, P2).
#[test]
fn cfg_false_bodyless_trait_method_with_return_type_does_not_swallow_the_next_methods_body() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            trait Wiring {
                #[cfg(feature = "premium")]
                fn disabled() -> ();

                fn routes() {
                    edge_routes![crate::show];
                }
            }
            "#,
        &[],
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(
        scan.registered_fns().len(),
        1,
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.registered_fns()[0].name, "show");
}

/// A `#[path]` override nested inside an out-of-line child of a custom
/// capsule root — `cmd/edge.rs` has `mod wiring;`, and `cmd/wiring.rs`
/// itself has `#[path = "actual.rs"] mod handlers;` — resolves relative
/// to `wiring.rs`'s OWN directory (`cmd/`), never a subdirectory named
/// after its full logical module path (`cmd/wiring/`) — verified
/// directly via a real build. `scan_bin_crate_tree`'s BFS previously
/// folded the full accumulated `module_path` (correct for the
/// conventional, non-`#[path]` case, where it really does correspond to
/// nested subdirectories) onto `root_dir` for the `#[path]` case too,
/// so it searched `cmd/wiring/actual.rs` — a file that doesn't exist —
/// and never found `show` at all, rather than merely getting its module
/// path wrong (Codex review on #2739, round 39, P2).
#[test]
fn resolve_edge_scan_resolves_a_nested_path_attribute_in_a_custom_capsule_root() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("cmd")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n\n\
             [[bin]]\nname = \"edge-capsule\"\npath = \"cmd/edge.rs\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("cmd/edge.rs"),
        "mod wiring;\nfn main() {}\n",
    )
    .unwrap();
    std::fs::write(
            dir.path().join("cmd/wiring.rs"),
            "#[path = \"actual.rs\"]\nmod handlers;\nfn wire() { edge_routes![crate::wiring::handlers::show]; }\n",
        )
        .unwrap();
    std::fs::write(
        dir.path().join("cmd/actual.rs"),
        "#[edge]\npub fn show() {}\n",
    )
    .unwrap();

    let scan =
        resolve_edge_scan_with_extra_file(dir.path(), &[], Some(&dir.path().join("cmd/edge.rs")));
    assert_eq!(scan.functions.len(), 1, "{:?}", scan.functions);
    assert_eq!(scan.functions[0].file, "cmd/actual.rs");
    assert_eq!(
        scan.functions[0].module_path,
        vec!["wiring".to_owned(), "handlers".to_owned()]
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// `#[cfg_attr(feature = "alt", path = "actual.rs")] mod handlers;`
/// expands to a real `#[path = "actual.rs"]` once `alt` is enabled,
/// exactly like any other `cfg_attr`-gated attribute — verified
/// directly via a real build. Before this, only a literal `#[path]`
/// was recognized, so the scan fell back to the conventional
/// `handlers.rs` (which doesn't exist here) instead of the real
/// `actual.rs` (Codex review on #2739, round 40, P1).
#[test]
fn resolve_edge_scan_expands_a_path_attribute_introduced_by_cfg_attr() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n\n[features]\nalt = []\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        r#"
            #[cfg_attr(feature = "alt", path = "actual.rs")]
            mod handlers;
            fn wire() { edge_routes![crate::handlers::show]; }
            "#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/actual.rs"),
        "#[edge]\npub fn show() {}\n",
    )
    .unwrap();

    let scan = resolve_edge_scan_with_extra_file(dir.path(), &["alt"], None);
    assert_eq!(scan.functions.len(), 1, "{:?}", scan.functions);
    assert_eq!(scan.functions[0].file, "src/actual.rs");
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// `#[path = "../routes.rs"] mod handlers;` in `src/lib.rs` compiles a
/// file OUTSIDE `src/` entirely — verified directly via a real build.
/// The ordinary walk only ever reads files found under `project_root/src`
/// (`collect_rs_files`), so a target this far outside was recorded by
/// `path_attribute_module_paths` but never actually read or scanned at
/// all, and its sole `#[edge]` handler was invisible to the whole scan
/// (Codex review on #2739, round 40, P1).
#[test]
fn resolve_edge_scan_scans_a_path_attributes_target_outside_src() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        r#"
            #[path = "../routes.rs"]
            mod handlers;
            fn wire() { edge_routes![crate::handlers::show]; }
            "#,
    )
    .unwrap();
    std::fs::write(dir.path().join("routes.rs"), "#[edge]\npub fn show() {}\n").unwrap();

    let scan = resolve_edge_scan(dir.path());
    assert_eq!(scan.functions.len(), 1, "{:?}", scan.functions);
    assert_eq!(scan.functions[0].file, "routes.rs");
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// An external `#[path]` target can itself declare further out-of-line
/// children (`pub mod child;` inside `outside/shared.rs`, resolving to
/// the sibling `outside/child.rs`) — verified directly via a real build,
/// where `handlers::child::show` compiles from exactly this layout. The
/// external-path loop previously read and scanned only the target file
/// itself with a flat `scan_source_with_context` call, never following
/// its own further declarations, so a handler defined one level deeper
/// than the `#[path]` target was invisible to the whole scan (Codex
/// review on #2739, round 45, P1).
#[test]
fn resolve_edge_scan_follows_a_path_attributes_targets_own_child_module() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::create_dir_all(dir.path().join("outside")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        r#"
            #[path = "../outside/shared.rs"]
            mod handlers;
            fn wire() { edge_routes![crate::handlers::child::show]; }
            "#,
    )
    .unwrap();
    std::fs::write(dir.path().join("outside/shared.rs"), "pub mod child;\n").unwrap();
    std::fs::write(
        dir.path().join("outside/child.rs"),
        "#[edge]\npub fn show() {}\n",
    )
    .unwrap();

    let scan = resolve_edge_scan(dir.path());
    assert_eq!(scan.functions.len(), 1, "{:?}", scan.functions);
    assert_eq!(scan.functions[0].file, "outside/child.rs");
    assert_eq!(
        scan.functions[0].module_path,
        vec!["handlers".to_string(), "child".to_string()]
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// The same file can be `#[path]`-included under two different module
/// names — `#[path = "shared.rs"] mod a;` and `#[path = "shared.rs"]
/// mod b;` both compile `shared.rs`, once per name — verified directly
/// via a real build. `path_attribute_module_paths` previously kept only
/// ONE identity per target file (a plain map overwrite), so the file
/// was scanned as only `b`, and a registration naming the other
/// (`edge_routes![a::show]`) never matched (Codex review on #2739,
/// round 40, P2).
#[test]
fn resolve_edge_scan_preserves_every_identity_for_a_shared_path_attribute_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        r#"
            #[path = "shared.rs"]
            mod a;
            #[path = "shared.rs"]
            mod b;
            fn wire() {
                edge_routes![crate::a::show];
                edge_routes![crate::b::show];
            }
            "#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/shared.rs"),
        "#[edge]\npub fn show() {}\n",
    )
    .unwrap();

    let scan = resolve_edge_scan(dir.path());
    assert_eq!(scan.functions.len(), 2, "{:?}", scan.functions);
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    let module_paths: BTreeSet<Vec<String>> = scan
        .functions
        .iter()
        .map(|f| f.module_path.clone())
        .collect();
    assert!(
        module_paths.contains(&vec!["a".to_owned()]),
        "{module_paths:?}"
    );
    assert!(
        module_paths.contains(&vec!["b".to_owned()]),
        "{module_paths:?}"
    );
}

/// A qualified brace-delimited macro invocation (`crate::configure! {
/// ... }`, `self::configure! { ... }`) needs no trailing `;` either,
/// exactly like the unqualified form — verified directly via a real
/// build. The round-36 fix only recognized the bare `configure! { ...
/// }` shape (requiring `!` immediately after the first identifier), so
/// a cfg'd-out qualified invocation let the generic scan-to-`;`
/// fallback run through it into the next, unrelated, still-real
/// `edge_routes![show]` invocation and consume that too (Codex review
/// on #2739, round 41, P2).
#[test]
fn cfg_false_qualified_brace_delimited_macro_invocation_does_not_swallow_the_following_registration()
 {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            macro_rules! configure {
                ($($t:tt)*) => {};
            }

            fn wire() {
                #[cfg(feature = "premium")]
                crate::configure! { a b c }
                edge_routes![crate::show];
            }
            "#,
        &[],
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(
        scan.registered_fns().len(),
        1,
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.registered_fns()[0].name, "show");
}

/// A `#[cfg_attr]` NESTED inside another `#[cfg_attr]`'s own payload can
/// still introduce a `path = "..."` override once BOTH conditions hold
/// — verified directly via a real build. `path_attribute_value`'s
/// round-40 fix only checked the immediate payload's metas, not a
/// nested `cfg_attr` meta inside it, so this two-level form still fell
/// back to the conventional (nonexistent) `handlers.rs` instead of the
/// real `actual.rs` (Codex review on #2739, round 41, P1).
#[test]
fn resolve_edge_scan_expands_a_path_attribute_introduced_by_a_nested_cfg_attr() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n\n[features]\na = []\nb = []\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        r#"
            #[cfg_attr(feature = "a", cfg_attr(feature = "b", path = "actual.rs"))]
            mod handlers;
            fn wire() { edge_routes![crate::handlers::show]; }
            "#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/actual.rs"),
        "#[edge]\npub fn show() {}\n",
    )
    .unwrap();

    let scan = resolve_edge_scan_with_extra_file(dir.path(), &["a", "b"], None);
    assert_eq!(scan.functions.len(), 1, "{:?}", scan.functions);
    assert_eq!(scan.functions[0].file, "src/actual.rs");
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// A cfg'd-out MATCH ARM (`#[cfg(feature = "premium")] true =>
/// edge_routes![premium],`) is comma-delimited, not semicolon-delimited
/// — verified directly via a real build. The generic scan-to-`;`
/// fallback found no semicolon anywhere in the match's flattened arm
/// tokens and consumed every remaining arm, including a later,
/// unrelated, still-active one's own `edge_routes![show]` (Codex review
/// on #2739, round 42, P2).
#[test]
fn cfg_false_match_arm_does_not_swallow_the_following_arms_registration() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            fn wire(x: bool) {
                match x {
                    #[cfg(feature = "premium")]
                    true => edge_routes![crate::premium_thing],
                    _ => edge_routes![crate::show],
                }
            }
            "#,
        &[],
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    assert_eq!(
        scan.registered_fns().len(),
        1,
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.registered_fns()[0].name, "show");
}

/// The same file can be `#[path]`-included under two different module
/// names inside a CUSTOM crate tree (a `[[bin]] path` capsule root, not
/// just the ordinary `src/` walk) — verified directly via a real build.
/// `scan_bin_crate_tree`'s own BFS `visited` set deduped purely by file
/// path, so once `path_attribute_module_paths`'s round-40 fix let both
/// aliases reach the queue, whichever was dequeued second was silently
/// dropped — the file was scanned under only one of its two real
/// identities (Codex review on #2739, round 42, P2).
#[test]
fn resolve_edge_scan_preserves_every_identity_for_a_shared_path_file_in_a_custom_crate_tree() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("cmd")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n\n\
             [[bin]]\nname = \"edge-capsule\"\npath = \"cmd/edge.rs\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("cmd/edge.rs"),
        r#"
            #[path = "shared.rs"]
            mod a;
            #[path = "shared.rs"]
            mod b;
            fn main() {
                edge_routes![crate::a::show];
                edge_routes![crate::b::show];
            }
            "#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("cmd/shared.rs"),
        "#[edge]\npub fn show() {}\n",
    )
    .unwrap();

    let scan =
        resolve_edge_scan_with_extra_file(dir.path(), &[], Some(&dir.path().join("cmd/edge.rs")));
    assert_eq!(scan.functions.len(), 2, "{:?}", scan.functions);
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    let module_paths: BTreeSet<Vec<String>> = scan
        .functions
        .iter()
        .map(|f| f.module_path.clone())
        .collect();
    assert!(
        module_paths.contains(&vec!["a".to_owned()]),
        "{module_paths:?}"
    );
    assert!(
        module_paths.contains(&vec!["b".to_owned()]),
        "{module_paths:?}"
    );
}

/// A shared `#[path]`-included file's OWN out-of-line submodule is
/// re-traversed for EACH of the file's aliases, not just the first one
/// to reach it — verified directly via a real build: `shared.rs`'s own
/// `#[path = "child.rs"] mod child;` compiles as both `a::child` and
/// `b::child` when `shared.rs` itself is reached as both `mod a;` and
/// `mod b;`. Round 42's fix kept both of `shared.rs`'s own identities
/// but still discovered its children only once (via a single, global
/// per-file "children enqueued" set), so `child`'s module path came out
/// right for whichever alias reached it first and simply missing for
/// the other (Codex review on #2739, round 43, P2).
#[test]
fn resolve_edge_scan_traverses_a_shared_path_files_children_for_every_alias() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("cmd")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n\n\
             [[bin]]\nname = \"edge-capsule\"\npath = \"cmd/edge.rs\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("cmd/edge.rs"),
        r#"
            #[path = "shared.rs"]
            mod a;
            #[path = "shared.rs"]
            mod b;
            fn main() {
                edge_routes![crate::a::child::show];
                edge_routes![crate::b::child::show];
            }
            "#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("cmd/shared.rs"),
        "#[path = \"child.rs\"]\npub mod child;\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("cmd/child.rs"),
        "#[edge]\npub fn show() {}\n",
    )
    .unwrap();

    let scan =
        resolve_edge_scan_with_extra_file(dir.path(), &[], Some(&dir.path().join("cmd/edge.rs")));
    assert_eq!(scan.functions.len(), 2, "{:?}", scan.functions);
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    let module_paths: BTreeSet<Vec<String>> = scan
        .functions
        .iter()
        .map(|f| f.module_path.clone())
        .collect();
    assert!(
        module_paths.contains(&vec!["a".to_owned(), "child".to_owned()]),
        "{module_paths:?}"
    );
    assert!(
        module_paths.contains(&vec!["b".to_owned(), "child".to_owned()]),
        "{module_paths:?}"
    );
}

/// A genuine `#[path]`-induced module cycle (`a.rs` -> `#[path =
/// "b.rs"] mod b;` -> `b.rs` -> `#[path = "a.rs"] mod a;`, pointing
/// back) never compiles at all in real Rust (rustc rejects it as
/// "circular modules") — verified directly via a real build. This scan
/// must still terminate on such input rather than loop forever, the
/// same safety the old single global `visited`-by-file set gave before
/// round 43 replaced it with per-branch ancestor tracking to fix the
/// shared-alias case above.
#[test]
fn resolve_edge_scan_terminates_on_a_circular_path_attribute() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("cmd")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n\n\
             [[bin]]\nname = \"edge-capsule\"\npath = \"cmd/edge.rs\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("cmd/edge.rs"),
        "#[path = \"a.rs\"]\nmod a;\nfn main() {}\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("cmd/a.rs"), "#[path = \"b.rs\"]\nmod b;\n").unwrap();
    std::fs::write(dir.path().join("cmd/b.rs"), "#[path = \"a.rs\"]\nmod a;\n").unwrap();

    let scan =
        resolve_edge_scan_with_extra_file(dir.path(), &[], Some(&dir.path().join("cmd/edge.rs")));
    assert!(scan.functions.is_empty(), "{:?}", scan.functions);
}

/// A `#[path]`-overridden file's own CONVENTIONAL (non-`#[path]`) child
/// resolves relative to the overridden file's OWN physical directory,
/// never the logical module path used to reach it — verified directly
/// via a real build: `#[path = "shared.rs"] mod handlers;` where
/// `shared.rs` has a plain `mod child;` resolves `child` at
/// `child.rs`, sitting right beside `shared.rs`, not at
/// `handlers/child.rs`. Reconstructing the resolution base from
/// `root_dir` plus the full accumulated logical `module_path` (this
/// function's previous approach) only stayed correct up to the first
/// `#[path]` in the chain (Codex review on #2739, round 43, P1).
#[test]
fn resolve_edge_scan_resolves_a_conventional_child_of_a_path_overridden_module() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("cmd")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n\n\
             [[bin]]\nname = \"edge-capsule\"\npath = \"cmd/edge.rs\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("cmd/edge.rs"),
        r#"
            #[path = "shared.rs"]
            mod handlers;
            fn main() {
                edge_routes![crate::handlers::child::show];
            }
            "#,
    )
    .unwrap();
    std::fs::write(dir.path().join("cmd/shared.rs"), "mod child;\n").unwrap();
    std::fs::write(
        dir.path().join("cmd/child.rs"),
        "#[edge]\npub fn show() {}\n",
    )
    .unwrap();

    let scan =
        resolve_edge_scan_with_extra_file(dir.path(), &[], Some(&dir.path().join("cmd/edge.rs")));
    assert_eq!(scan.functions.len(), 1, "{:?}", scan.functions);
    assert_eq!(scan.functions[0].file, "cmd/child.rs");
    assert_eq!(
        scan.functions[0].module_path,
        vec!["handlers".to_owned(), "child".to_owned()]
    );
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// A brace-delimited macro invocation used as a match SCRUTINEE
/// (`match value!{} { .. }`) has its OWN brace group — the macro's
/// argument list — directly preceded by `!`, immediately before the
/// real match body's own brace. Verified directly via a real build:
/// the whole cfg'd-out match (scrutinee and all) drops its body along
/// with it. `control_flow_block_end` previously took the FIRST brace
/// group reached as the body unconditionally, so it mistook the
/// macro's own (here, empty) argument group for the body and credited
/// `edge_routes![show]` from the REAL body as a separate, live
/// statement (Codex review on #2739, round 44, P2).
#[test]
fn cfg_false_match_with_macro_scrutinee_does_not_leak_its_body_as_a_separate_statement() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            macro_rules! value {
                () => { 1 };
            }

            fn wire() {
                #[cfg(feature = "premium")]
                match value!{} {
                    _ => edge_routes![crate::show],
                }
            }
            "#,
        &[],
    );
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert_eq!(scan.unregistered()[0].name, "show");
}

/// The same physical file can be reached BOTH by the ordinary library
/// `src/` walk (`mod handlers;` in `src/lib.rs`) AND, independently, by
/// a capsule's own `[[bin]] path` tree via a `#[path]`-aliased
/// declaration (`#[path = "../handlers.rs"] mod local_handlers;` in
/// `src/bin/edge-capsule.rs`) — real Rust compiles it twice, once per
/// identity, verified directly via a real build. `resolve_edge_scan_impl`
/// filtered the ordinary `src/` walk's file list against `claimed` (the
/// SET OF PHYSICAL PATHS `scan_bin_crate_tree` touched), dropping the
/// file from the library scan entirely once the capsule tree touched it
/// under its own identity — losing the library's own separate
/// registration match (Codex review on #2739, round 44, P2).
#[test]
fn resolve_edge_scan_keeps_the_librarys_own_identity_for_a_file_the_capsule_also_touches() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src/bin")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        "mod handlers;\nfn wire() { edge_routes![my_app::handlers::show]; }\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/handlers.rs"),
        "#[edge]\npub fn show() {}\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/bin/edge-capsule.rs"),
        r#"
            #[path = "../handlers.rs"]
            mod local_handlers;
            fn main() { edge_routes![crate::local_handlers::show]; }
            "#,
    )
    .unwrap();

    let scan = resolve_edge_scan_with_extra_file(
        dir.path(),
        &[],
        Some(&dir.path().join("src/bin/edge-capsule.rs")),
    );
    assert_eq!(scan.functions.len(), 2, "{:?}", scan.functions);
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    let identities: BTreeSet<(String, Vec<String>)> = scan
        .functions
        .iter()
        .map(|f| (f.crate_root.clone(), f.module_path.clone()))
        .collect();
    assert!(
        identities.contains(&(String::new(), vec!["handlers".to_owned()])),
        "{identities:?}"
    );
    assert!(
        identities.contains(&(
            "bin:edge-capsule".to_owned(),
            vec!["local_handlers".to_owned()]
        )),
        "{identities:?}"
    );
}

/// An ungrouped generic-argument comma (`Result<(), ()>`) is ALSO a
/// top-level, ungrouped comma at this token-level scan's flat depth —
/// verified directly via a real build: the whole cfg'd-out `let _:
/// Result<(), ()> = { edge_routes![show]; Ok(()) };` drops the
/// registration inside its own initializer block along with it. The
/// round-42 comma-as-terminator fix (for match arms) didn't track
/// angle-bracket depth, so it stopped mid-type-argument-list instead of
/// at the statement's real end, recursing into the still-excluded
/// initializer block and crediting `show` (Codex review on #2739,
/// round 44, P2).
#[test]
fn cfg_false_let_with_generic_type_argument_comma_does_not_leak_its_initializer() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            fn wire() {
                #[cfg(feature = "premium")]
                let _: Result<(), ()> = {
                    edge_routes![crate::show];
                    Ok(())
                };
            }
            "#,
        &[],
    );
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert_eq!(scan.unregistered()[0].name, "show");
}

/// An ordinary comparison operator with no matching partner (`1 < 2`)
/// leaves the fallback's `angle_depth` counter elevated forever, since
/// nothing in an ordinary boolean expression ever supplies the closing
/// `>` half — verified directly via a real build: `#[cfg(false)] let
/// disabled = 1 < 2;` compiles fine, dropping the whole statement, and a
/// following ACTIVE statement compiles as its own, separate statement.
/// The round-44 angle-depth fix made the fallback's `;` case share the
/// same `angle_depth == 0` guard as its `,` case, so a `<` with no
/// matching `>` left the scan unable to ever recognize a genuine
/// terminating `;` again, running straight through the excluded
/// statement's own semicolon into a later, unrelated, still-active
/// `edge_routes![show];` and crediting it as part of the excluded
/// statement (Codex review on #2739, round 45, P2).
#[test]
fn cfg_false_let_with_unmatched_comparison_operator_does_not_swallow_the_next_statement() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            fn wire() {
                #[cfg(feature = "premium")]
                let disabled = 1 < 2;
                edge_routes![crate::show];
            }
            "#,
        &[],
    );
    assert_eq!(
        scan.registered_fns().len(),
        1,
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.registered_fns()[0].name, "show");
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// A cfg'd-out match arm ending in a bare comparison (`0 => 1 < 2,`) —
/// real, valid Rust verified directly via a real build — has an
/// unmatched `<` with no closing `>` anywhere ahead, the same shape that
/// broke semicolon-termination in round 45. Unlike a semicolon, a comma
/// still needs real angle-bracket depth tracking (a comma legitimately
/// occurs inside an open turbofish/generic argument list), so simply
/// making commas ignore depth entirely — round 45's semicolon fix —
/// would silently break `Result<(), ()>`. `matched_angle_bracket_positions`
/// instead confirms `<`/`>` belong to a real matched pair before they
/// affect depth, so a stray, never-closed `<` no longer raises it
/// forever and swallows the following, still-active arm's own
/// registration (Codex review on #2739, round 46, P2).
#[test]
fn cfg_false_match_arm_with_unmatched_comparison_operator_does_not_swallow_the_next_arm() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            fn wire(x: i32) {
                match x {
                    #[cfg(feature = "premium")]
                    0 => 1 < 2,
                    _ => edge_routes![crate::show],
                };
            }
            "#,
        &[],
    );
    assert_eq!(
        scan.registered_fns().len(),
        1,
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.registered_fns()[0].name, "show");
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// The round-46 fix scoped its bracket-matching to skip a match arm's
/// own `=>` as an atomic unit, which only ever fixed a stray `<`
/// spuriously pairing with the VERY NEXT arm's own fat arrow. Fresh
/// evidence beyond that is a stray `<` pairing with an entirely
/// unrelated real comparison several tokens further on, past the next
/// arm's own `=>` — `#[cfg(false)] 0 => 1 < 2, _ =>
/// edge_routes![show].len() > 0,` — verified directly via a real build
/// that this compiles with the second arm remaining real, active code.
/// A `=>` now clears every still-open stack entry outright (not just
/// skips past it), since a bare `=>` can never legitimately occur
/// inside a real generic argument list, bounding the match to at most
/// one arm's own tokens (Codex review on #2739, round 47, P2).
#[test]
fn cfg_false_match_arm_with_unmatched_comparison_operator_does_not_pair_across_the_next_arm() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() -> Vec<i32> { vec![] }

            fn wire(x: i32) {
                match x {
                    #[cfg(feature = "premium")]
                    0 => 1 < 2,
                    _ => edge_routes![crate::show].len() > 0,
                };
            }
            "#,
        &[],
    );
    assert_eq!(
        scan.registered_fns().len(),
        1,
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.registered_fns()[0].name, "show");
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
}

/// An async block used in the condition or scrutinee (`if async {
/// predicate().await }.await { .. }`) has its OWN brace group
/// immediately preceded by the `async` keyword itself — verified
/// directly via a real build. The round-44 fix for a macro's own brace
/// (preceded by `!`) didn't cover this shape, so a cfg'd-out `if` with
/// an async-block condition let the real body's own `edge_routes![show]`
/// get credited as a separate, live statement (Codex review on #2739,
/// round 45, P2).
#[test]
fn cfg_false_if_with_async_block_condition_does_not_leak_its_body_as_a_separate_statement() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            async fn predicate() -> bool { true }

            async fn wire() {
                #[cfg(feature = "premium")]
                if async { predicate().await }.await {
                    edge_routes![crate::show];
                }
            }
            "#,
        &[],
    );
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert_eq!(scan.unregistered()[0].name, "show");
}

/// `async move { .. }` (a moving async block) used in the condition or
/// scrutinee (`if async move { true }.await { .. }`, real, valid Rust —
/// verified directly via a real build) inserts `move` between the
/// keyword and the brace, so the brace is preceded by `move`, not
/// `async` directly. The round-45 async-block fix only checked for
/// `async` immediately preceding the brace, so it missed this shape and
/// mistook the condition block for the real body, leaving the actual
/// body an ordinary, unexcluded sibling group that credited `show`
/// (Codex review on #2739, round 46, P2).
#[test]
fn cfg_false_if_with_async_move_block_condition_does_not_leak_its_body_as_a_separate_statement() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            async fn wire() {
                #[cfg(feature = "premium")]
                if async move { true }.await {
                    edge_routes![crate::show];
                }
            }
            "#,
        &[],
    );
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert_eq!(scan.unregistered()[0].name, "show");
}

/// A bare block expression (`if { true } { .. }`) can stand as the
/// WHOLE `if` condition itself, with nothing else preceding it — real,
/// valid Rust verified directly via a real build (warned as
/// "unnecessary braces", not rejected), since Rust's "no struct literal
/// in condition" restriction forbids a `Path { .. }` literal, not a bare,
/// path-less block. `control_flow_block_end` previously treated the
/// FIRST Brace group reached as unambiguously the real body, so it
/// mistook this condition block for the body and left the actual body
/// an ordinary, unexcluded sibling group that credited `show` even
/// though the whole `if` sits behind an inactive `#[cfg(feature =
/// "premium")]` (Codex review on #2739, round 45, P2).
#[test]
fn cfg_false_if_with_bare_block_condition_does_not_leak_its_body_as_a_separate_statement() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            fn wire() {
                #[cfg(feature = "premium")]
                if { true } {
                    edge_routes![crate::show];
                }
            }
            "#,
        &[],
    );
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert_eq!(scan.unregistered()[0].name, "show");
}

/// An inline `const { .. }` block used as the WHOLE `if` condition
/// (`if const { true } { .. }`) is real, valid Rust verified directly
/// via a real build — its own brace group is immediately preceded by
/// the `const` keyword, the identical shape as the `async`/`async move`
/// cases. `control_flow_block_end` previously had no exception for
/// `const`, so it mistook this condition block for the real body,
/// leaving the actual body an ordinary, unexcluded sibling group that
/// credited `show` (Codex review on #2739, round 46, P2).
#[test]
fn cfg_false_if_with_inline_const_block_condition_does_not_leak_its_body_as_a_separate_statement() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            fn wire() {
                #[cfg(feature = "premium")]
                if const { true } {
                    edge_routes![crate::show];
                }
            }
            "#,
        &[],
    );
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert_eq!(scan.unregistered()[0].name, "show");
}

/// An `unsafe { .. }` block used as the WHOLE `if` condition (`if
/// unsafe { true } { .. }`) is real, valid Rust verified directly via a
/// real build (warned as "unnecessary `unsafe` block", not rejected) —
/// the identical shape as the `async`/`const` cases, except `unsafe` is
/// ALSO one of the six keywords `control_flow_block_end` is itself
/// dispatched for (a top-level `unsafe { .. }` statement has no
/// condition at all — its body brace comes immediately after the
/// keyword). `control_flow_block_end` previously had no exception for a
/// NESTED `unsafe` block condition, so it mistook this condition block
/// for the real body, leaving the actual body an ordinary, unexcluded
/// sibling group that credited `show` (Codex review on #2739, round 47,
/// P2).
#[test]
fn cfg_false_if_with_unsafe_block_condition_does_not_leak_its_body_as_a_separate_statement() {
    let scan = scan_one_with_features(
        r#"
            #[edge]
            pub fn show() {}

            fn wire() {
                #[cfg(feature = "premium")]
                if unsafe { true } {
                    edge_routes![crate::show];
                }
            }
            "#,
        &[],
    );
    assert!(
        scan.registered_fns().is_empty(),
        "{:?}",
        scan.registered_fns()
    );
    assert_eq!(scan.unregistered().len(), 1, "{:?}", scan.unregistered());
    assert_eq!(scan.unregistered()[0].name, "show");
}

/// A file reached both conventionally (`mod handlers;`) AND via a
/// `#[path]` alias (`#[path = "handlers.rs"] mod alias;`) is compiled
/// under BOTH names by real Rust — verified directly via a real build.
/// `path_attribute_module_paths` previously recorded only the alias
/// identity for such a file, so the conventional registration
/// (`edge_routes![crate::handlers::show]`) never matched (Codex review
/// on #2739, round 45, P2).
#[test]
fn resolve_edge_scan_keeps_the_conventional_identity_beside_a_path_alias() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"my-app\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/lib.rs"),
        r#"
            mod handlers;
            #[path = "handlers.rs"]
            mod alias;
            fn wire() {
                edge_routes![crate::handlers::show];
                edge_routes![crate::alias::show];
            }
            "#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("src/handlers.rs"),
        "#[edge]\npub fn show() {}\n",
    )
    .unwrap();

    let scan = resolve_edge_scan(dir.path());
    assert_eq!(scan.functions.len(), 2, "{:?}", scan.functions);
    assert!(scan.unregistered().is_empty(), "{:?}", scan.unregistered());
    let module_paths: BTreeSet<Vec<String>> = scan
        .functions
        .iter()
        .map(|f| f.module_path.clone())
        .collect();
    assert!(
        module_paths.contains(&vec!["handlers".to_owned()]),
        "{module_paths:?}"
    );
    assert!(
        module_paths.contains(&vec!["alias".to_owned()]),
        "{module_paths:?}"
    );
}

// ── Capability check (#1790 AC-5) ────────────────────────────────

fn unsupported_of(src: &str) -> Vec<String> {
    let scan = scan_one(src);
    assert_eq!(scan.functions.len(), 1, "{:?}", scan.functions);
    scan.functions[0]
        .unsupported
        .iter()
        .map(ToString::to_string)
        .collect()
}

#[test]
fn a_well_formed_edge_route_has_no_unsupported_capability() {
    let found = unsupported_of(
        r#"
            #[get("/note/{key}")]
            #[edge(needs(kv, identity))]
            pub async fn note(
                Path(key): Path<String>,
                Query(q): Query<Vec<(String, String)>>,
                headers: HeaderMap,
                cache: EdgeCache,
                who: EdgeIdentity,
                both: (Path<String>, HeaderMap),
            ) -> String { key }
            "#,
    );
    assert!(found.is_empty(), "{found:?}");
    assert!(scan_one("#[edge]\nfn f() {}").unsupported().is_empty());
}

#[test]
fn an_unknown_needs_capability_is_unsupported() {
    let found = unsupported_of("#[get(\"/x\")]\n#[edge(needs(kv, db))]\nfn f() {}");
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("needs(db)"), "{found:?}");
}

#[test]
fn a_write_method_is_unsupported() {
    let found = unsupported_of("#[post(\"/x\")]\n#[edge]\nfn f() {}");
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("#[post]"), "{found:?}");
}

#[test]
fn an_origin_only_extractor_is_unsupported() {
    let found = unsupported_of(
        r#"
            #[get("/x")]
            #[edge]
            pub async fn f(db: autumn_web::Db, s: Option<Session>, pair: (Path<u32>, Clock)) {}
            "#,
    );
    assert_eq!(found.len(), 3, "{found:?}");
    assert!(found[0].contains("`Db`"), "{found:?}");
    assert!(found[1].contains("`Session`"), "{found:?}");
    assert!(found[2].contains("`Clock`"), "{found:?}");
}

#[test]
fn a_name_the_module_defines_itself_is_not_flagged() {
    for definition in [
        "type Request = HeaderMap;",
        "use axum::http::HeaderMap as Session;",
        "struct Db;",
    ] {
        let name = ["Request", "Session", "Db"]
            .into_iter()
            .find(|name| definition.contains(name))
            .expect("a name");
        let scan = scan_one(&format!(
            "{definition}\n#[get(\"/x\")]\n#[edge]\nasync fn f(x: {name}) {{}}"
        ));
        assert!(
            scan.unsupported().is_empty(),
            "{definition}: {:?}",
            scan.functions
        );
    }
}

#[test]
fn a_qualified_framework_extractor_is_flagged_despite_a_local_name() {
    // Only a bare `Db` can mean the local type. A path, also one into this
    // crate, can be a re-export of the framework's `Db`.
    let scan = scan_one(
        "struct Db;\n#[get(\"/x\")]\n#[edge]\nasync fn f(a: autumn_web::Db, b: crate::origin::Db, mine: Db) {}",
    );
    let found: Vec<String> = scan.functions[0]
        .unsupported
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(
        found.iter().all(|reason| reason.contains("`Db`")),
        "{found:?}"
    );
}

/// Every extractor `autumn-web` defines is on the denylist, so a new one
/// cannot slip past doctor. `Path` and `Query` share their names with
/// the edge-safe axum extractors.
#[test]
fn the_denylist_covers_every_autumn_web_extractor() {
    const EDGE_SAFE_NAMES: &[&str] = &["Path", "Query"];
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../autumn-web/src");
    let mut files = Vec::new();
    collect_rs_files(&src, &mut files);
    let mut missing = BTreeSet::new();
    let mut parsed_files = Vec::new();
    let mut test_files = BTreeSet::new();
    for file in files {
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let Ok(parsed) = syn::parse_file(&text) else {
            continue;
        };
        collect_test_module_files(&file, &parsed.items, &mut test_files);
        parsed_files.push((file, parsed));
    }
    for (file, parsed) in &parsed_files {
        // The file of a `#[cfg(test)] mod name;` is test code too.
        if !test_files.contains(file) {
            collect_extractor_impls(&parsed.items, &mut missing);
        }
    }
    missing.retain(|name: &String| {
        !EDGE_SAFE_NAMES.contains(&name.as_str())
            && !ORIGIN_ONLY_EXTRACTORS
                .iter()
                .any(|(known, _)| known == name)
    });
    assert!(
        missing.is_empty(),
        "add to ORIGIN_ONLY_EXTRACTORS: {missing:?}"
    );
}

/// The `Self` type name of every `FromRequest`/`FromRequestParts` impl,
/// test modules excluded.
fn collect_extractor_impls(items: &[syn::Item], out: &mut BTreeSet<String>) {
    for item in items {
        match item {
            syn::Item::Impl(item_impl) => {
                let is_extractor = item_impl.trait_.as_ref().is_some_and(|(path, _)| {
                    path.segments
                        .last()
                        .is_some_and(|s| s.ident == "FromRequest" || s.ident == "FromRequestParts")
                });
                if is_extractor
                    && let syn::Type::Path(ty) = &*item_impl.self_ty
                    && let Some(last) = ty.path.segments.last()
                {
                    out.insert(last.ident.to_string());
                }
            }
            syn::Item::Mod(item_mod) => {
                if let (false, Some((_, inner))) =
                    (is_test_only(&item_mod.attrs), &item_mod.content)
                {
                    collect_extractor_impls(inner, out);
                }
            }
            _ => {}
        }
    }
}

/// Whether `attrs` hold a `cfg` that names `test`.
fn is_test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| match &attr.meta {
        syn::Meta::List(list) => {
            list.path.is_ident("cfg") && list.tokens.to_string().contains("test")
        }
        _ => false,
    })
}

/// The files of the `#[cfg(test)] mod name;` declarations in `file`:
/// `name.rs` and `name/mod.rs` next to it, or under its own directory.
fn collect_test_module_files(file: &Path, items: &[syn::Item], out: &mut BTreeSet<PathBuf>) {
    let (Some(parent), Some(stem)) = (file.parent(), file.file_stem()) else {
        return;
    };
    let base = if ["mod", "lib", "main"].iter().any(|own| stem == *own) {
        parent.to_path_buf()
    } else {
        parent.join(stem)
    };
    for item in items {
        if let syn::Item::Mod(item_mod) = item
            && item_mod.content.is_none()
            && is_test_only(&item_mod.attrs)
        {
            let name = item_mod.ident.to_string();
            out.insert(base.join(format!("{name}.rs")));
            out.insert(base.join(&name).join("mod.rs"));
        }
    }
}

/// A test module in its own file is test code: its extractors are not
/// the framework's.
#[test]
fn an_out_of_line_test_module_is_skipped() {
    let parent: syn::File = syn::parse_quote! {
        #[cfg(test)]
        mod tests;
        mod real;
    };
    let mut files = BTreeSet::new();
    collect_test_module_files(Path::new("src/fleet.rs"), &parent.items, &mut files);
    assert!(files.contains(Path::new("src/fleet/tests.rs")));
    assert!(files.contains(Path::new("src/fleet/tests/mod.rs")));
    assert!(!files.iter().any(|file| file.ends_with("real.rs")));
    let mut root = BTreeSet::new();
    collect_test_module_files(Path::new("src/lib.rs"), &parent.items, &mut root);
    assert!(root.contains(Path::new("src/tests.rs")));
}

#[test]
fn every_axum_extractor_outside_the_edge_list_is_unsupported() {
    for extractor in [
        "OriginalUri",
        "MatchedPath",
        "RawQuery",
        "Method",
        "Uri",
        "ConnectInfo<std::net::SocketAddr>",
        "Bytes",
        "String",
        "TypedHeader<Host>",
        "CookieJar",
        "WebSocketUpgrade",
    ] {
        let found = unsupported_of(&format!(
            "#[get(\"/x\")]\n#[edge]\nasync fn f(x: {extractor}) {{}}"
        ));
        assert_eq!(found.len(), 1, "{extractor}: {found:?}");
    }
}

#[test]
fn an_undeclared_identity_is_unsupported() {
    let found = unsupported_of("#[get(\"/me\")]\n#[edge]\nasync fn f(who: EdgeIdentity) {}");
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("needs(identity)"), "{found:?}");
}

#[test]
fn scan_lists_only_routes_with_an_unsupported_capability() {
    let scan = scan_one("#[edge]\nfn ok() {}\n#[edge(needs(fs))]\nfn bad() {}");
    let names: Vec<&str> = scan.unsupported().iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, vec!["bad"]);
}

/// Every shape the macro accepts must pass the scan: a false positive
/// stops a valid build.
#[test]
fn every_needs_shape_the_macro_accepts_is_read() {
    for attr in [
        "#[edge(needs(identity),)]",
        "#[edge(crate = \"autumn_web\", needs(identity))]",
        "#[edge(needs(r#identity))]",
        "#[cfg_attr(feature = \"edge\", edge(needs(identity)))]",
        "#[cfg_attr(feature = \"edge\", cfg_attr(feature = \"edge\", edge(needs(identity))))]",
    ] {
        let scan = scan_one_with_features(
            &format!("#[get(\"/me\")]\n{attr}\nasync fn me(who: EdgeIdentity) {{}}"),
            &["edge"],
        );
        assert_eq!(scan.functions.len(), 1, "{attr}");
        assert!(
            scan.unsupported().is_empty(),
            "{attr}: {:?}",
            scan.functions
        );
    }
}

#[test]
fn an_unreadable_edge_argument_adds_no_reason() {
    // The macro reports this one. The scan cannot tell what it declares.
    let found = unsupported_of(
        "#[get(\"/me\")]\n#[edge(needs(identity) junk)]\nfn me(who: EdgeIdentity) {}",
    );
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn an_edge_fn_without_a_route_is_not_checked_for_extractors() {
    // `#[edge]` alone emits no companion, so rustc accepts any extractor.
    let found = unsupported_of("#[edge]\nasync fn helper(db: Db, who: EdgeIdentity) {}");
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn a_route_kind_the_edge_refuses_is_unsupported() {
    for attr in [
        "static_get(\"/x\")",
        "ws(\"/x\")",
        "oauth2_callback(\"/x\")",
        "agent_operable",
    ] {
        let found = unsupported_of(&format!("#[{attr}]\n#[edge]\nfn f() {{}}"));
        assert_eq!(found.len(), 1, "{attr}: {found:?}");
        let name = attr.split('(').next().unwrap_or(attr);
        assert!(found[0].contains(&format!("#[{name}]")), "{found:?}");
    }
}
