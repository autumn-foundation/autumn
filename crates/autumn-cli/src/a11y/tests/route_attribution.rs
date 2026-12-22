//! Route attribution.

use super::*;

// ── Route attribution (issue #1706) ────────────────────────────────────

#[test]
fn finding_in_a_route_handler_is_keyed_to_that_route() {
    let src = r#"
            #[get("/settings")]
            async fn settings() -> Markup {
                html! { img src="/logo.png"; }
            }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("views.rs", src)]),
        vec!["GET /settings".to_owned()]
    );
}

#[test]
fn finding_in_a_called_helper_inherits_the_route() {
    let src = r#"
            #[get("/settings")]
            async fn settings() -> Markup {
                html! { main { (sidebar()) } }
            }

            fn sidebar() -> Markup {
                html! { img src="/logo.png"; }
            }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("views.rs", src)]),
        vec!["GET /settings".to_owned()]
    );
}

#[test]
fn attribution_crosses_files() {
    let handler = r#"
            #[post("/settings")]
            async fn save() -> Markup {
                html! { main { (sidebar()) } }
            }
        "#;
    let partial = r#"
            fn sidebar() -> Markup {
                html! { img src="/logo.png"; }
            }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("routes.rs", handler), ("partials.rs", partial)]),
        vec!["POST /settings".to_owned()]
    );
}

#[test]
fn a_helper_reached_from_two_routes_lists_both() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup { html! { (sidebar()) } }

            #[get("/b")]
            async fn b() -> Markup { html! { (sidebar()) } }

            fn sidebar() -> Markup {
                html! { img src="/logo.png"; }
            }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("views.rs", src)]),
        vec!["GET /a".to_owned(), "GET /b".to_owned()]
    );
}

#[test]
fn an_ambiguous_helper_name_is_not_traversed() {
    // Two functions share the name, so a bare `sidebar()` call is dropped rather
    // than guessed.
    let handler = r#"
            #[get("/a")]
            async fn a() -> Markup { html! { (sidebar()) } }
        "#;
    let one = r#"
            fn sidebar() -> Markup { html! { img src="/logo.png"; } }
        "#;
    let two = r#"
            fn sidebar() -> Markup { html! { span { "hi" } } }
        "#;
    assert!(
        routes_of_only_finding(&[("a.rs", handler), ("one.rs", one), ("two.rs", two)]).is_empty()
    );
}

#[test]
fn a_finding_outside_any_route_has_no_route() {
    let src = r#"
            fn orphan() -> Markup { html! { img src="/logo.png"; } }
        "#;
    let report = report_for(&[("views.rs", src)]);
    assert!(
        report.findings[0].routes.is_empty(),
        "{:?}",
        report.findings
    );
    assert_eq!(report.summary.unrouted, 1);
}

#[test]
fn mutually_recursive_helpers_terminate() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup { html! { (left()) } }

            fn left() -> Markup { html! { (right()) } }

            fn right() -> Markup { html! { (left()) img src="/logo.png"; } }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("views.rs", src)]),
        vec!["GET /a".to_owned()]
    );
}

#[test]
fn method_calls_are_not_resolved_as_helpers() {
    // `page.sidebar()` is a method call, not a call to the free `sidebar`.
    let src = r#"
            #[get("/a")]
            async fn a(page: Page) -> Markup { html! { (page.sidebar()) } }

            fn sidebar() -> Markup { html! { img src="/logo.png"; } }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

#[test]
fn routes_section_reports_per_route_status() {
    let src = r#"
            #[get("/settings")]
            async fn settings() -> Markup { html! { img src="/logo.png"; } }

            #[get("/about")]
            async fn about() -> Markup { html! { img src="/logo.png" alt="Logo"; } }
        "#;
    let report = report_for(&[("views.rs", src)]);
    let paths: Vec<_> = report
        .routes
        .iter()
        .map(|r| (r.path.as_str(), r.findings, r.status))
        .collect();
    assert_eq!(paths, vec![("/about", 0, "pass"), ("/settings", 1, "fail")]);
    assert_eq!(report.routes[1].method, "GET");
    assert_eq!(report.routes[1].handler, "settings");
    assert_eq!(report.routes[1].file, "views.rs");
    assert_eq!(report.summary.routes, 2);
    assert_eq!(report.summary.routes_failing, 1);
}

#[test]
fn a_route_without_markup_is_still_listed_as_passing() {
    let src = r#"
            #[get("/api/todos")]
            async fn list() -> Json<Vec<Todo>> { Json(vec![]) }
        "#;
    let report = report_for(&[("api.rs", src)]);
    assert_eq!(report.routes.len(), 1);
    assert_eq!(report.routes[0].status, "pass");
}

#[test]
fn a_nested_fn_is_not_a_target_for_a_bare_call() {
    // Rust makes a nested item visible only inside its enclosing block, so
    // an unrelated route's bare `render()` cannot reach it.
    let src = r#"
            fn outer() -> Markup {
                fn render() -> Markup { html! { img src="/x.png"; } }
                html! { span { "hi" } }
            }

            #[get("/a")]
            async fn a() -> Markup { html! { (render()) } }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

#[test]
fn an_associated_fn_is_not_a_target_for_a_bare_call() {
    // A method is reached through a receiver or a type-qualified path,
    // neither of which this scan resolves.
    let src = r#"
            impl Card {
                fn render(&self) -> Markup { html! { img src="/x.png"; } }
            }

            #[get("/a")]
            async fn a() -> Markup { html! { (render()) } }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

#[test]
fn a_module_level_fn_is_still_a_target_for_a_bare_call() {
    // Items in a module are reachable by a bare name through a `use`, so
    // scoping must not cost the ordinary case.
    let src = r#"
            mod views {
                fn sidebar() -> Markup { html! { img src="/x.png"; } }
            }

            #[get("/a")]
            async fn a() -> Markup { html! { (sidebar()) } }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("views.rs", src)]),
        vec!["GET /a".to_owned()]
    );
}

#[test]
fn a_route_on_an_associated_fn_is_still_a_route() {
    let src = r#"
            impl Dashboard {
                #[get("/a")]
                async fn show(&self) -> Markup { html! { img src="/x.png"; } }
            }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("views.rs", src)]),
        vec!["GET /a".to_owned()]
    );
}

#[test]
fn a_shadowing_parameter_is_not_resolved_as_a_helper() {
    // The handler calls its own parameter, not the free function that
    // happens to share the name.
    let src = r#"
            #[get("/a")]
            async fn a(view: impl Fn() -> Markup) -> Markup { html! { (view()) } }

            fn view() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

#[test]
fn a_shadowing_local_is_not_resolved_as_a_helper() {
    let src = r#"
            #[get("/a")]
            async fn a() -> Markup {
                let view = || html! { span { "local" } };
                html! { (view()) }
            }

            fn view() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

#[test]
fn a_shadowing_closure_parameter_is_not_resolved_as_a_helper() {
    let src = r#"
            #[get("/a")]
            async fn a(rows: Vec<Row>) -> Markup {
                html! { @for row in rows { (rows.iter().map(|view| view()).count()) } }
            }

            fn view() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

#[test]
fn shadowing_in_one_handler_does_not_hide_a_real_call_in_another() {
    // Bindings are per function: `b` really does call the free `sidebar`.
    let src = r#"
            #[get("/a")]
            async fn a(sidebar: impl Fn() -> Markup) -> Markup { html! { (sidebar()) } }

            #[get("/b")]
            async fn b() -> Markup { html! { (sidebar()) } }

            fn sidebar() -> Markup { html! { img src="/x.png"; } }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("views.rs", src)]),
        vec!["GET /b".to_owned()]
    );
}

#[test]
fn type_qualified_associated_calls_are_not_resolved_as_helpers() {
    // `Metrics::render()` is an associated function on a type this scan
    // cannot see. Resolving its bare name would blame the route for markup
    // in an unrelated free `render`.
    let src = r#"
            #[get("/dash")]
            async fn dash() -> Markup { html! { (Metrics::render()) } }

            fn render() -> Markup { html! { img src="/logo.png"; } }
        "#;
    assert!(routes_of_only_finding(&[("views.rs", src)]).is_empty());
}

#[test]
fn module_qualified_calls_are_resolved_as_helpers() {
    // A module path is the ordinary way to reach a view helper, so it must
    // still resolve — only type-qualified calls are dropped.
    let src = r#"
            #[get("/dash")]
            async fn dash() -> Markup { html! { (crate::views::sidebar()) } }

            fn sidebar() -> Markup { html! { img src="/logo.png"; } }
        "#;
    assert_eq!(
        routes_of_only_finding(&[("views.rs", src)]),
        vec!["GET /dash".to_owned()]
    );
}
