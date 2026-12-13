#![allow(
    unused_imports,
    reason = "these imports stand in for the `use super::*` glob of one file; a feature set that compiles a test out leaves its import unused"
)]

use super::modes_env::{AgentExposure, agent_authority_route_summary};

use super::*;

fn route_with(path: &'static str, mcp_tool: bool) -> Route {
    let mut api_doc = crate::openapi::ApiDoc {
        method: "GET",
        path,
        operation_id: "list_items",
        mcp_tool,
        ..crate::openapi::ApiDoc::default()
    };
    // Only a route with a JSON response schema can be a tool.
    api_doc.response = Some(crate::openapi::SchemaEntry {
        name: "Item",
        kind: crate::openapi::SchemaKind::Ref,
        identity: None,
    });
    Route {
        method: http::Method::GET,
        path,
        handler: axum::routing::any(|| async { "" }),
        name: "list_items",
        api_doc,
        repository: None,
        idempotency: crate::route::RouteIdempotency::Direct,
        timeout: crate::route::RouteTimeout::Inherit,
        criticality: crate::admission::Criticality::Default,
        seo: crate::seo::SeoRouteDefaults::EMPTY,
        api_version: None,
        sunset_opt_out: false,
        group: None,
    }
}

#[test]
fn a_scoped_route_records_the_path_an_agent_actually_calls() {
    // A scoped child carries only its own path; the prefix is applied at mount time.
    let route = route_with("/items", true);
    let summary = agent_authority_route_summary(&route, Some("/api/v1"), AgentExposure::default());
    assert_eq!(summary.path, "/api/v1/items");
    assert_eq!(summary.method, "GET");
    assert!(summary.mcp_tool);

    let top = agent_authority_route_summary(&route, None, AgentExposure::default());
    assert_eq!(top.path, "/items");
}

#[test]
fn a_scoped_root_route_joins_the_way_the_openapi_collector_does() {
    // Trailing slashes must join exactly as `join_nested_path` does for the spec.
    let root = route_with("/", true);
    let summary = agent_authority_route_summary(&root, Some("/api"), AgentExposure::default());
    assert_eq!(
        summary.path,
        crate::router::join_nested_path("/api", "/"),
        "the manifest must join paths exactly as the spec does"
    );
}

#[test]
fn the_operation_id_names_the_tool_and_exposure_says_why() {
    use crate::agent_authority::manifest::McpExposedBy;

    let tagged =
        agent_authority_route_summary(&route_with("/items", true), None, AgentExposure::default());
    assert_eq!(tagged.operation_id, "list_items");
    assert_eq!(tagged.exposed_by, Some(McpExposedBy::Attribute));

    // Untagged and no hatch: not a tool at all.
    let plain =
        agent_authority_route_summary(&route_with("/items", false), None, AgentExposure::default());
    assert!(!plain.mcp_tool);
    assert_eq!(plain.exposed_by, None);

    // Untagged, but the whole-API hatch sweeps up a read-only verb.
    let hatched = agent_authority_route_summary(
        &route_with("/items", false),
        None,
        AgentExposure {
            mcp_expose_all: true,
            webmcp_expose_all: false,
        },
    );
    assert!(hatched.mcp_tool);
    assert_eq!(hatched.exposed_by, Some(McpExposedBy::Hatch));
    assert!(
        !hatched.webmcp_tool,
        "the MCP hatch is not the WebMCP hatch"
    );
}

#[test]
fn webmcp_exposure_is_reported_apart_from_mcp() {
    use crate::agent_authority::manifest::McpExposedBy;

    let mut route = route_with("/items", true);
    route.api_doc.webmcp_tool = true;
    let both = agent_authority_route_summary(&route, None, AgentExposure::default());
    assert!(both.mcp_tool && both.webmcp_tool);
    assert_eq!(both.webmcp_exposed_by, Some(McpExposedBy::Attribute));

    let web_hatch = agent_authority_route_summary(
        &route_with("/items", false),
        None,
        AgentExposure {
            mcp_expose_all: false,
            webmcp_expose_all: true,
        },
    );
    assert!(!web_hatch.mcp_tool);
    assert_eq!(web_hatch.webmcp_exposed_by, Some(McpExposedBy::Hatch));

    let mut excluded = route_with("/items", false);
    excluded.api_doc.webmcp_exclude = true;
    let excluded = agent_authority_route_summary(
        &excluded,
        None,
        AgentExposure {
            mcp_expose_all: false,
            webmcp_expose_all: true,
        },
    );
    assert!(!excluded.webmcp_tool);
}
