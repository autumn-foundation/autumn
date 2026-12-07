#![allow(
    unused_imports,
    reason = "these imports stand in for the `use super::*` glob of one file; a feature set that compiles a test out leaves its import unused"
)]

use super::database::{collect_unguarded_repository_writes, format_unguarded_repository_listing};
#[cfg(feature = "data-retention")]
use super::modes_env::{FrameworkRetentionMode, framework_purge_refusal};
use super::validation::{
    collect_unregistered_repository_handlers, format_missing_policy_listing,
    format_missing_scope_listing, is_mutating_method, is_production_profile,
    validate_repository_api_policies,
};

use super::*;
use crate::RepositoryApiMeta;

fn build_route(method: http::Method, path: &'static str, meta: Option<RepositoryApiMeta>) -> Route {
    Route {
        method,
        path,
        handler: axum::routing::any(|| async { "" }),
        name: "test_route",
        api_doc: crate::openapi::ApiDoc::default(),
        repository: meta,
        idempotency: crate::route::RouteIdempotency::Direct,
        timeout: crate::route::RouteTimeout::Inherit,
        criticality: crate::admission::Criticality::Default,
        seo: crate::seo::SeoRouteDefaults::EMPTY,
        api_version: None,
        sunset_opt_out: false,
        group: None,
    }
}

fn unguarded(path: &'static str, type_name: &'static str) -> RepositoryApiMeta {
    RepositoryApiMeta {
        resource_type_name: type_name,
        api_path: path,
        has_policy: false,
        policy_check: None,
        scope_check: None,
    }
}

/// Tests in this module historically used a duplicated copy of
/// the offender-collection logic. Now they call the production
/// helper directly so coverage tracks the real code path.
fn collect_offenders(routes: &[Route]) -> Vec<(String, String)> {
    collect_unguarded_repository_writes(routes, &[])
}

#[test]
fn read_only_mount_without_policy_is_not_an_offender() {
    let routes = vec![
        build_route(
            http::Method::GET,
            "/api/posts",
            Some(unguarded("/api/posts", "Post")),
        ),
        build_route(
            http::Method::GET,
            "/api/posts/{id}",
            Some(unguarded("/api/posts", "Post")),
        ),
    ];
    let offenders = collect_offenders(&routes);
    assert!(
        offenders.is_empty(),
        "read-only mounts should not trigger the unauthorized-repo guard"
    );
}

#[test]
fn write_mount_without_policy_is_an_offender() {
    let routes = vec![build_route(
        http::Method::POST,
        "/api/posts",
        Some(unguarded("/api/posts", "Post")),
    )];
    let offenders = collect_offenders(&routes);
    assert_eq!(offenders.len(), 1);
    assert_eq!(offenders[0].0, "Post");
    assert_eq!(offenders[0].1, "/api/posts");
}

#[test]
fn mixed_mount_only_dedups_one_offender_per_repository() {
    let routes = vec![
        build_route(
            http::Method::GET,
            "/api/posts",
            Some(unguarded("/api/posts", "Post")),
        ),
        build_route(
            http::Method::POST,
            "/api/posts",
            Some(unguarded("/api/posts", "Post")),
        ),
        build_route(
            http::Method::PUT,
            "/api/posts/{id}",
            Some(unguarded("/api/posts", "Post")),
        ),
        build_route(
            http::Method::DELETE,
            "/api/posts/{id}",
            Some(unguarded("/api/posts", "Post")),
        ),
    ];
    let offenders = collect_offenders(&routes);
    assert_eq!(offenders.len(), 1);
}

#[test]
fn is_mutating_method_classifies_methods() {
    assert!(is_mutating_method(&http::Method::POST));
    assert!(is_mutating_method(&http::Method::PUT));
    assert!(is_mutating_method(&http::Method::PATCH));
    assert!(is_mutating_method(&http::Method::DELETE));
    assert!(!is_mutating_method(&http::Method::GET));
    assert!(!is_mutating_method(&http::Method::HEAD));
    assert!(!is_mutating_method(&http::Method::OPTIONS));
}

// ── registry-aware validation (post-registration) ─────────────

use crate::authorization::{Policy, PolicyRegistry};

#[derive(Debug, Clone, PartialEq)]
struct TestPost;

#[derive(Default)]
struct TestPostPolicy;
impl Policy<TestPost> for TestPostPolicy {}

fn guarded_with_check(path: &'static str, type_name: &'static str) -> RepositoryApiMeta {
    RepositoryApiMeta {
        resource_type_name: type_name,
        api_path: path,
        has_policy: true,
        policy_check: Some(|registry: &PolicyRegistry| registry.has_policy::<TestPost>()),
        scope_check: None,
    }
}

fn collect_missing(routes: &[Route], registry: &PolicyRegistry) -> Vec<(String, String)> {
    let (missing_policies, _) = collect_unregistered_repository_handlers(routes, &[], registry);
    missing_policies
}

#[test]
fn registry_check_flags_routes_missing_their_policy_registration() {
    // The route declares `policy = X`, but the builder never called `.policy::<TestPost, _>`.
    let registry = PolicyRegistry::default();
    let routes = vec![build_route(
        http::Method::POST,
        "/api/posts",
        Some(guarded_with_check("/api/posts", "TestPost")),
    )];
    let missing = collect_missing(&routes, &registry);
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].0, "TestPost");
    assert_eq!(missing[0].1, "/api/posts");
}

#[test]
fn registry_check_passes_when_policy_is_registered() {
    let registry = PolicyRegistry::default();
    registry.register_policy::<TestPost, _>(TestPostPolicy);
    let routes = vec![build_route(
        http::Method::POST,
        "/api/posts",
        Some(guarded_with_check("/api/posts", "TestPost")),
    )];
    let missing = collect_missing(&routes, &registry);
    assert!(missing.is_empty(), "policy is registered, no offenders");
}

#[test]
fn registry_check_skips_routes_without_policy_check_fn() {
    // Routes without `policy = ...` are checked by `validate_repository_api_policies` instead.
    let registry = PolicyRegistry::default();
    let routes = vec![build_route(
        http::Method::POST,
        "/api/posts",
        Some(unguarded("/api/posts", "TestPost")),
    )];
    let missing = collect_missing(&routes, &registry);
    assert!(missing.is_empty());
}

#[test]
fn registry_check_dedups_one_offender_per_repository() {
    let registry = PolicyRegistry::default();
    let routes = vec![
        build_route(
            http::Method::GET,
            "/api/posts",
            Some(guarded_with_check("/api/posts", "TestPost")),
        ),
        build_route(
            http::Method::POST,
            "/api/posts",
            Some(guarded_with_check("/api/posts", "TestPost")),
        ),
        build_route(
            http::Method::DELETE,
            "/api/posts/{id}",
            Some(guarded_with_check("/api/posts", "TestPost")),
        ),
    ];
    let missing = collect_missing(&routes, &registry);
    assert_eq!(missing.len(), 1);
}

// ── Scope registration validation ─────────────────────────────

use crate::authorization::{BoxFuture, PolicyContext, Scope};

#[derive(Default)]
struct TestPostScope;
impl Scope<TestPost> for TestPostScope {
    fn list<'a>(
        &'a self,
        _ctx: &'a PolicyContext,
        _conn: &'a mut crate::db::RuntimeConnection,
    ) -> BoxFuture<'a, crate::AutumnResult<Vec<TestPost>>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

fn scope_only_meta(path: &'static str, type_name: &'static str) -> RepositoryApiMeta {
    RepositoryApiMeta {
        resource_type_name: type_name,
        api_path: path,
        has_policy: false,
        policy_check: None,
        scope_check: Some(|registry: &PolicyRegistry| registry.scope::<TestPost>().is_some()),
    }
}

fn collect_missing_scopes(routes: &[Route], registry: &PolicyRegistry) -> Vec<(String, String)> {
    let (_, missing_scopes) = collect_unregistered_repository_handlers(routes, &[], registry);
    missing_scopes
}

#[test]
fn scope_check_flags_unregistered_scope() {
    let registry = PolicyRegistry::default();
    let routes = vec![build_route(
        http::Method::GET,
        "/api/posts",
        Some(scope_only_meta("/api/posts", "TestPost")),
    )];
    let missing = collect_missing_scopes(&routes, &registry);
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].0, "TestPost");
}

#[test]
fn scope_check_passes_when_scope_is_registered() {
    let registry = PolicyRegistry::default();
    registry.register_scope::<TestPost, _>(TestPostScope);
    let routes = vec![build_route(
        http::Method::GET,
        "/api/posts",
        Some(scope_only_meta("/api/posts", "TestPost")),
    )];
    let missing = collect_missing_scopes(&routes, &registry);
    assert!(missing.is_empty());
}

#[test]
fn scope_check_skips_routes_without_scope_check_fn() {
    let registry = PolicyRegistry::default();
    let routes = vec![build_route(
        http::Method::POST,
        "/api/posts",
        Some(unguarded("/api/posts", "TestPost")),
    )];
    let missing = collect_missing_scopes(&routes, &registry);
    assert!(missing.is_empty());
}

// ── prod / production profile parity ────────────────────────

#[test]
fn purge_guard_uses_the_resolved_profile_and_the_force_flag() {
    use FrameworkRetentionMode::{Purge, Report};
    assert!(framework_purge_refusal(Purge, Some("prod"), None).is_some());
    assert!(framework_purge_refusal(Purge, None, None).is_some());
    assert!(framework_purge_refusal(Purge, Some("prod"), Some("0")).is_some());
    assert!(framework_purge_refusal(Purge, Some("prod"), Some("1")).is_none());
    assert!(framework_purge_refusal(Purge, Some("dev"), None).is_none());
    assert!(framework_purge_refusal(Report, Some("prod"), None).is_none());
}

#[test]
fn is_production_profile_matches_both_aliases() {
    assert!(is_production_profile("prod"));
    assert!(is_production_profile("production"));
    assert!(!is_production_profile("dev"));
    assert!(!is_production_profile("staging"));
    assert!(!is_production_profile("test"));
    assert!(!is_production_profile("default"));
    // Case-sensitive, like the framework's other profile checks.
    assert!(!is_production_profile("Prod"));
    assert!(!is_production_profile("Production"));
}

// ── Formatter helpers ─────────────────────────────────────────

#[test]
fn format_unguarded_listing_renders_one_bullet_per_offender() {
    let offenders = vec![
        ("Post".to_owned(), "/api/posts".to_owned()),
        ("Comment".to_owned(), "/api/comments".to_owned()),
    ];
    let listing = format_unguarded_repository_listing(&offenders);
    assert!(listing.contains("Post"));
    assert!(listing.contains("/api/posts"));
    assert!(listing.contains("Comment"));
    assert!(listing.contains("/api/comments"));
    assert_eq!(listing.matches("\n  - ").count() + 1, 2);
}

#[test]
fn format_unguarded_listing_empty_input_yields_empty_string() {
    let listing = format_unguarded_repository_listing(&[]);
    assert!(listing.is_empty());
}

#[test]
fn format_missing_policy_listing_includes_policy_call_hint() {
    let missing = vec![("Post".to_owned(), "/api/posts".to_owned())];
    let listing = format_missing_policy_listing(&missing);
    assert!(listing.contains("Post"));
    assert!(listing.contains("/api/posts"));
    assert!(listing.contains(".policy::<Post, _>"));
    assert!(listing.contains("policy = ..."));
}

#[test]
fn format_missing_scope_listing_includes_scope_call_hint() {
    let missing = vec![("Post".to_owned(), "/api/posts".to_owned())];
    let listing = format_missing_scope_listing(&missing);
    assert!(listing.contains("Post"));
    assert!(listing.contains("/api/posts"));
    assert!(listing.contains(".scope::<Post, _>"));
    assert!(listing.contains("scope = ..."));
}

// ── Scoped-groups path coverage ──────────────────────────────

#[test]
fn collect_unguarded_walks_scoped_groups() {
    // `#[repository(api = ...)]` mounts inside `.scoped(...)` must not escape the prod guard.
    let group_route = build_route(
        http::Method::POST,
        "/api/posts",
        Some(unguarded("/api/posts", "Post")),
    );
    let group = ScopedGroup {
        prefix: "/scoped".to_owned(),
        routes: vec![group_route],
        source: crate::route_listing::RouteSource::User,
        layer_guarded: false,
        apply_layer: Box::new(|r| r),
    };
    let offenders = collect_unguarded_repository_writes(&[], std::slice::from_ref(&group));
    assert_eq!(offenders.len(), 1);
    assert_eq!(offenders[0].0, "Post");
}

#[test]
fn scoped_guarded_marks_the_group_and_scoped_does_not() {
    let app = app()
        .scoped(
            "/open",
            tower::layer::util::Identity::new(),
            vec![build_route(http::Method::GET, "/a", None)],
        )
        .scoped_guarded(
            "/api",
            tower::layer::util::Identity::new(),
            vec![build_route(http::Method::GET, "/b", None)],
        );
    let flags: Vec<(&str, bool)> = app
        .scoped_groups
        .iter()
        .map(|g| (g.prefix.as_str(), g.layer_guarded))
        .collect();
    assert_eq!(flags, vec![("/open", false), ("/api", true)]);
}

#[test]
fn collect_unregistered_walks_scoped_groups() {
    let group_route = build_route(
        http::Method::POST,
        "/api/posts",
        Some(guarded_with_check("/api/posts", "TestPost")),
    );
    let group = ScopedGroup {
        prefix: "/scoped".to_owned(),
        routes: vec![group_route],
        source: crate::route_listing::RouteSource::User,
        layer_guarded: false,
        apply_layer: Box::new(|r| r),
    };
    let registry = PolicyRegistry::default();
    let (missing, _) =
        collect_unregistered_repository_handlers(&[], std::slice::from_ref(&group), &registry);
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].0, "TestPost");
}
