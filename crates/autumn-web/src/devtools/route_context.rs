//! `/route`: one route's slice of the architecture graph.
//!
//! The graph is the one the application serves at `/actuator/graph`
//! ([`crate::graph::served`]). This module finds the route node for a method
//! and pattern, and reads its auth facts and the tables its edges reach.

use std::collections::{BTreeSet, HashMap};

use autumn_devtools_core::protocol::{AuthPosture, RouteContext};

use crate::graph::Access;
use crate::graph::manifest::{ArchitectureGraph, GraphNode};

/// `module::handler` for a route node.
fn handler_name(node: &GraphNode) -> String {
    if node.module.is_empty() {
        node.name.clone()
    } else {
        format!("{}::{}", node.module, node.name)
    }
}

/// Every mounted `(METHOD, pattern)` the graph knows, with its handler.
///
/// The graph also keeps routes that are declared but not mounted here (a
/// handler left out of `routes![]`, or one only another process role serves).
/// Those never answer a request in this app, so they are left out.
pub(super) fn handler_index(graph: &ArchitectureGraph) -> HashMap<(String, String), String> {
    let mut index = HashMap::new();
    for node in &graph.nodes {
        let Some(route) = node.route.as_ref().filter(|route| route.mounted) else {
            continue;
        };
        let method = route.method.to_ascii_uppercase();
        for path in std::iter::once(&route.path).chain(&route.also_mounted_at) {
            index
                .entry((method.clone(), path.clone()))
                .or_insert_with(|| handler_name(node));
        }
    }
    index
}

/// The mounted route node serving `method` at `pattern`. An unmounted
/// declaration of the same route is not the one serving requests.
fn find_route<'g>(
    graph: &'g ArchitectureGraph,
    method: &str,
    pattern: &str,
) -> Option<&'g GraphNode> {
    graph.nodes.iter().find(|node| {
        node.route.as_ref().is_some_and(|route| {
            route.mounted
                && route.method.eq_ignore_ascii_case(method)
                && (route.path == pattern || route.also_mounted_at.iter().any(|p| p == pattern))
        })
    })
}

/// The table behind a model or repository node.
fn table_of(node: &GraphNode) -> Option<&str> {
    node.model
        .as_ref()
        .map(|model| model.table.as_str())
        .or_else(|| node.repository.as_ref().map(|repo| repo.table.as_str()))
        .filter(|table| !table.is_empty())
}

/// What the graph knows about `method pattern`, or `None` when no route node
/// serves it.
pub(super) fn route_context(
    graph: &ArchitectureGraph,
    method: &str,
    pattern: &str,
    impact_link: &str,
) -> Option<RouteContext> {
    let node = find_route(graph, method, pattern)?;
    let route = node.route.as_ref()?;
    let by_id: HashMap<&str, &GraphNode> = graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();

    let mut reads = BTreeSet::new();
    let mut writes = BTreeSet::new();
    for edge in graph.edges.iter().filter(|edge| edge.from == node.id) {
        let Some(table) = by_id
            .get(edge.to.as_str())
            .and_then(|target| table_of(target))
        else {
            continue;
        };
        match edge.access {
            Access::Read => {
                reads.insert(table.to_owned());
            }
            Access::Write => {
                writes.insert(table.to_owned());
            }
            Access::ReadWrite => {
                reads.insert(table.to_owned());
                writes.insert(table.to_owned());
            }
        }
    }

    Some(RouteContext {
        method: route.method.to_ascii_uppercase(),
        pattern: pattern.to_owned(),
        handler: Some(handler_name(node)),
        location: (!node.location.is_empty()).then(|| node.location.clone()),
        auth: route.auth.as_ref().map(|auth| AuthPosture {
            secured: auth.secured,
            roles: auth.roles.clone(),
            scopes: auth.scopes.clone(),
            policy: auth.policy,
        }),
        reads: reads.into_iter().collect(),
        writes: writes.into_iter().collect(),
        impact_link: impact_link.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::manifest::{
        Completeness, GraphEdge, ModelFacts, RepositoryFacts, RouteFacts,
    };
    use crate::graph::{NodeKind, Provenance, RouteAuth};

    fn node(id: &str, kind: NodeKind, name: &str) -> GraphNode {
        GraphNode {
            id: id.to_owned(),
            kind,
            name: name.to_owned(),
            module: "app::posts".to_owned(),
            location: "src/posts.rs:12".to_owned(),
            route: None,
            model: None,
            repository: None,
            job: None,
            background: None,
        }
    }

    fn edge(from: &str, to: &str, access: Access) -> GraphEdge {
        GraphEdge {
            from: from.to_owned(),
            to: to.to_owned(),
            access,
            provenance: Provenance::Body,
            symbol: String::new(),
        }
    }

    fn graph() -> ArchitectureGraph {
        let mut upvote = node("route:app::posts::upvote", NodeKind::Route, "upvote");
        upvote.route = Some(RouteFacts {
            method: "POST".to_owned(),
            path: "/posts/{post_id}/upvote".to_owned(),
            mounted: true,
            auth: Some(RouteAuth {
                secured: true,
                roles: vec!["member".to_owned()],
                ..RouteAuth::default()
            }),
            also_mounted_at: vec!["/p/{post_id}/upvote".to_owned()],
            generated_by: None,
        });
        let mut post = node("app::posts::Post", NodeKind::Model, "Post");
        post.model = Some(ModelFacts {
            table: "posts".to_owned(),
            relations: Vec::new(),
        });
        let mut votes = node(
            "repository:app::posts::VoteRepo",
            NodeKind::Repository,
            "VoteRepo",
        );
        votes.repository = Some(RepositoryFacts {
            implementation: "PgVoteRepo".to_owned(),
            model: "Vote".to_owned(),
            table: "votes".to_owned(),
            api: None,
        });
        ArchitectureGraph {
            schema_version: 1,
            edges: vec![
                edge(&upvote.id, &post.id, Access::Read),
                edge(&upvote.id, &votes.id, Access::ReadWrite),
                edge("route:other", &post.id, Access::Write),
            ],
            nodes: vec![upvote, post, votes],
            completeness: Completeness::default(),
            limits: Vec::new(),
        }
    }

    #[test]
    fn a_route_reads_and_writes_the_tables_its_edges_reach() {
        let context = route_context(
            &graph(),
            "post",
            "/posts/{post_id}/upvote",
            "/actuator/graph",
        )
        .expect("route");
        assert_eq!(context.method, "POST");
        assert_eq!(context.handler.as_deref(), Some("app::posts::upvote"));
        assert_eq!(context.location.as_deref(), Some("src/posts.rs:12"));
        assert_eq!(context.reads, ["posts", "votes"]);
        assert_eq!(context.writes, ["votes"]);
        let auth = context.auth.expect("auth");
        assert!(auth.secured);
        assert_eq!(auth.roles, ["member"]);
        assert_eq!(context.impact_link, "/actuator/graph");
    }

    #[test]
    fn a_second_mount_finds_the_same_route() {
        let context = route_context(&graph(), "POST", "/p/{post_id}/upvote", "/g").expect("route");
        assert_eq!(context.pattern, "/p/{post_id}/upvote");
        assert_eq!(context.handler.as_deref(), Some("app::posts::upvote"));
    }

    #[test]
    fn an_unknown_route_or_method_has_no_context() {
        assert_eq!(
            route_context(&graph(), "GET", "/posts/{post_id}/upvote", "/g"),
            None
        );
        assert_eq!(route_context(&graph(), "POST", "/nope", "/g"), None);
    }

    /// An unmounted declaration of the same route, listed first, is not the
    /// route that serves requests.
    #[test]
    fn an_unmounted_declaration_never_answers_for_the_route() {
        let mut graph = graph();
        let mut stale = node("route:app::old::upvote", NodeKind::Route, "upvote");
        stale.module = "app::old".to_owned();
        stale.route = Some(RouteFacts {
            method: "POST".to_owned(),
            path: "/posts/{post_id}/upvote".to_owned(),
            mounted: false,
            auth: None,
            also_mounted_at: Vec::new(),
            generated_by: None,
        });
        graph.nodes.insert(0, stale);

        let context =
            route_context(&graph, "POST", "/posts/{post_id}/upvote", "/g").expect("route");
        assert_eq!(context.handler.as_deref(), Some("app::posts::upvote"));
        assert!(context.auth.is_some_and(|auth| auth.secured));
        assert_eq!(
            handler_index(&graph).get(&("POST".to_owned(), "/posts/{post_id}/upvote".to_owned())),
            Some(&"app::posts::upvote".to_owned())
        );

        // With only the unmounted declaration, the route has no context.
        graph
            .nodes
            .retain(|n| n.module == "app::old" || n.route.is_none());
        assert_eq!(
            route_context(&graph, "POST", "/posts/{post_id}/upvote", "/g"),
            None
        );
        assert!(handler_index(&graph).is_empty());
    }

    #[test]
    fn the_handler_index_covers_every_mount() {
        let index = handler_index(&graph());
        assert_eq!(index.len(), 2);
        assert_eq!(
            index.get(&("POST".to_owned(), "/p/{post_id}/upvote".to_owned())),
            Some(&"app::posts::upvote".to_owned())
        );
    }
}
