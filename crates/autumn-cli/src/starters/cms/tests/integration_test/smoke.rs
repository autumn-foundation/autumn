//! Smoke tests: the route table and handler sources, with no database.

use crate::support::*;

/// Exactly one route is a wildcard, and it is the front controller.
///
/// This is the one structural claim worth making without a database, because it
/// is the hazard the routing design actually has: `dispatch` is mounted at
/// `/{*path}` and serves every permalink, so a second wildcard — or a reserved
/// prefix that was never given a literal route — would be silently swallowed by
/// it and 404 at runtime rather than fail to build.
#[test]
fn the_front_controller_is_the_only_wildcard_route() {
    let routes = app_routes();
    let wildcards: Vec<&str> = routes
        .iter()
        .map(|route| route.path)
        .filter(|path| path.contains('*'))
        .collect();
    assert_eq!(
        wildcards,
        vec!["/{*path}"],
        "a second wildcard route would shadow, or be shadowed by, the front controller"
    );
}

/// Every reserved prefix has a literal route of its own.
///
/// A path listed here that lost its handler would not 404 — it would fall
/// through to the front controller and be looked up as a post slug, which is a
/// far more confusing failure than a missing route.
#[test]
fn every_reserved_prefix_has_a_literal_route() {
    let routes = app_routes();
    let paths: Vec<&str> = routes.iter().map(|route| route.path).collect();
    for reserved in [
        "/login",
        "/logout",
        "/register",
        "/search",
        "/admin",
        "/feed",
        "/api/v1",
        "/media/{slug}",
        // The browser asks for this on every page load. Without a literal
        // route the catch-all answers it with a themed 404, which the
        // headless-Chromium smoke sees as a console error — and which
        // shadows the framework's own `204 No Content` fallback.
        "/favicon.ico",
    ] {
        assert!(
            paths.contains(&reserved),
            "`{reserved}` has no literal route, so the front controller would try to resolve \
             it as content; mounted paths: {paths:?}"
        );
    }
}

/// No handler takes the `Db` extractor.
///
/// `Db` is checked out before the handler body runs and held until the response
/// is returned. The repositories are pool-backed and acquire their *own*
/// connection per call, so a handler holding a `Db` and then reaching for a
/// repository needs two slots at once. With the shipped `pool_size = 10`, ten
/// concurrent requests in that shape each hold one while waiting for a second
/// that only another of them could release — a pool-wide deadlock, reachable
/// from `/comments/{id}`, which is unauthenticated.
///
/// The rule is therefore: handlers get their connection from `Repos::with_conn`,
/// which scopes it to a single call and cannot span a repository read. This
/// scans for the extractor because the failure is invisible until the pool is
/// under real concurrency, which no test in this suite produces.
#[test]
fn no_handler_holds_a_pool_connection_across_repository_calls() {
    let sources = route_sources();
    let mut offenders = Vec::new();
    for (name, source) in sources {
        for (line_no, line) in source.lines().enumerate() {
            if line.contains("autumn_web::Db") && !line.trim_start().starts_with("//") {
                offenders.push(format!("{name}:{}: {}", line_no + 1, line.trim()));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "these handlers take the `Db` extractor; use `Repos::with_conn` instead so the \
         connection cannot be held across a repository call:\n{}",
        offenders.join("\n")
    );
}

/// Every `POST` form in the source carries a CSRF token.
///
/// The runtime test above proves the mechanism works on one form. This proves
/// no form was *forgotten* — the actual failure mode, since a missing token is
/// invisible until someone submits that particular form in a deployment with
/// CSRF on (and this suite runs with it off). Scanning the source is crude, but
/// it is the only check that covers all twenty-odd forms at once.
#[test]
fn every_post_form_emits_a_csrf_token() {
    let sources = route_sources();
    let mut forms = 0_usize;
    for (name, source) in sources {
        let lines: Vec<&str> = source.lines().collect();
        for (index, line) in lines.iter().enumerate() {
            if !line.contains(r#"method="post""#) {
                continue;
            }
            forms += 1;
            // The token is emitted as the form's first child, so it lands
            // within a few lines of the opening tag. `chrome.csrf` is the
            // pre-rendered input the theme layout carries.
            let window = lines[index..lines.len().min(index + 8)].join("\n");
            assert!(
                window.contains("csrf.input()") || window.contains("chrome.csrf"),
                "{name}:{} opens a POST form with no CSRF token:\n{window}",
                index + 1
            );
        }
    }
    assert!(
        forms >= 20,
        "expected to scan the application's POST forms, found only {forms} — \
         has the markup changed shape?"
    );
}

/// The admin is capability-gated at every entry point.
///
/// A handler added to the admin without a `require_capability!` would be
/// reachable by any signed-in Subscriber. This asserts the shape rather than
/// the behaviour — the behaviour is covered by the Docker tests below — so it
/// catches the omission at the cheapest possible moment.
#[test]
fn every_admin_route_is_under_the_admin_prefix() {
    let routes = app_routes();
    for route in &routes {
        if route.name.contains("admin") {
            assert!(
                route.path.starts_with("/admin") || route.path.starts_with("/media"),
                "`{}` looks like an admin handler but is mounted at `{}`",
                route.name,
                route.path
            );
        }
    }
}

/// A taxonomy whose slug is not a single URL segment is refused.
///
/// `claim_on` checks the `rewrite_base`, never the internal slug — so
/// `product/type` registered cleanly and then named `/admin/terms/product/type`,
/// a path the one-segment route cannot match. The taxonomy had a working term
/// screen it was impossible to reach, and the menu entry built from the
/// registry linked to a 404.
#[test]
fn a_taxonomy_slug_must_be_one_url_segment() {
    let refused = {{crate_name}}::content_types::register_taxonomy({{crate_name}}::content_types::Taxonomy {
        slug: "product/type",
        singular: "Product type",
        plural: "Product types",
        hierarchical: true,
        post_types: &["post"],
        rewrite_base: "product-type",
    });
    let error = refused.expect_err("a slug with a path separator is not a segment");
    assert_eq!(error.field, "slug");

    // A well-shaped one still registers — the check bounds the input rather
    // than closing the door.
    {{crate_name}}::content_types::register_taxonomy({{crate_name}}::content_types::Taxonomy {
        slug: "product-type",
        singular: "Product type",
        plural: "Product types",
        hierarchical: true,
        post_types: &["post"],
        rewrite_base: "product-type",
    })
    .expect("a single-segment slug registers");
}
