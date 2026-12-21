//! The workspace's dependency graph is a DAG, dev-dependencies included.
//!
//! Cargo refuses a cycle of normal dependencies, but it builds a cycle that
//! closes through a `[dev-dependencies]` entry: crate A's tests may depend on
//! crate B while B depends on A. Such a cycle compiles A twice into one test
//! binary, and it pins the layering: the lower crate can never be used by
//! the higher one without closing the loop. This test reads every member's
//! manifest and fails on any cycle through `[dependencies]`,
//! `[dev-dependencies]`, `[build-dependencies]` or a `[target.….*]` table
//! (ADR 0060, amendment 3).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("autumn-cli lives in crates/ under the workspace root")
        .to_path_buf()
}

fn parse(path: &Path) -> toml::Value {
    let text =
        std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    toml::from_str(&text).unwrap_or_else(|e| panic!("parse {}: {e}", path.display()))
}

/// The package a dependency entry names: its `package = "…"` rename, the
/// rename on the `[workspace.dependencies]` entry it inherits, or its key.
fn package_of(key: &str, spec: &toml::Value, workspace_deps: &toml::Value) -> String {
    if let Some(package) = spec.get("package").and_then(toml::Value::as_str) {
        return package.to_owned();
    }
    if spec.get("workspace").and_then(toml::Value::as_bool) == Some(true)
        && let Some(package) = workspace_deps
            .get(key)
            .and_then(|inherited| inherited.get("package"))
            .and_then(toml::Value::as_str)
    {
        return package.to_owned();
    }
    key.to_owned()
}

/// Every package a manifest depends on, in any dependency table.
fn dependencies(manifest: &toml::Value, workspace_deps: &toml::Value) -> BTreeSet<String> {
    const TABLES: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];
    let mut tables: Vec<&toml::Value> = TABLES.iter().filter_map(|t| manifest.get(*t)).collect();
    if let Some(targets) = manifest.get("target").and_then(toml::Value::as_table) {
        for target in targets.values() {
            tables.extend(TABLES.iter().filter_map(|t| target.get(*t)));
        }
    }
    tables
        .into_iter()
        .filter_map(toml::Value::as_table)
        .flat_map(|table| {
            table
                .iter()
                .map(|(key, spec)| package_of(key, spec, workspace_deps))
        })
        .collect()
}

/// A cycle in `graph`, as the packages along it with the first repeated at
/// the end, or `None` when the graph is a DAG.
fn find_cycle(graph: &BTreeMap<String, BTreeSet<String>>) -> Option<Vec<String>> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Mark {
        Open,
        Done,
    }
    fn visit(
        node: &str,
        graph: &BTreeMap<String, BTreeSet<String>>,
        marks: &mut BTreeMap<String, Mark>,
        path: &mut Vec<String>,
    ) -> Option<Vec<String>> {
        match marks.get(node) {
            Some(Mark::Done) => return None,
            Some(Mark::Open) => {
                let start = path.iter().position(|p| p == node).unwrap_or(0);
                let mut cycle = path[start..].to_vec();
                cycle.push(node.to_owned());
                return Some(cycle);
            }
            None => {}
        }
        marks.insert(node.to_owned(), Mark::Open);
        path.push(node.to_owned());
        for next in graph.get(node).into_iter().flatten() {
            if let Some(cycle) = visit(next, graph, marks, path) {
                return Some(cycle);
            }
        }
        path.pop();
        marks.insert(node.to_owned(), Mark::Done);
        None
    }
    let mut marks = BTreeMap::new();
    graph
        .keys()
        .find_map(|node| visit(node, graph, &mut marks, &mut Vec::new()))
}

/// Each workspace member's package, and the members it depends on.
fn workspace_graph() -> BTreeMap<String, BTreeSet<String>> {
    let root = workspace_root();
    let manifest = parse(&root.join("Cargo.toml"));
    let workspace = &manifest["workspace"];
    let empty = toml::Value::Table(toml::map::Map::new());
    let workspace_deps = workspace.get("dependencies").unwrap_or(&empty);
    let members: Vec<toml::Value> = workspace["members"]
        .as_array()
        .expect("workspace.members is an array")
        .iter()
        .map(|dir| {
            let dir = dir.as_str().expect("a member is a path");
            parse(&root.join(dir).join("Cargo.toml"))
        })
        .collect();
    let names: BTreeSet<String> = members
        .iter()
        .map(|m| {
            m["package"]["name"]
                .as_str()
                .expect("a member has a package name")
                .to_owned()
        })
        .collect();
    members
        .iter()
        .map(|m| {
            let name = m["package"]["name"].as_str().unwrap_or_default().to_owned();
            let edges = dependencies(m, workspace_deps)
                .into_iter()
                .filter(|dep| names.contains(dep) && *dep != name)
                .collect();
            (name, edges)
        })
        .collect()
}

#[test]
fn the_workspace_dependency_graph_is_acyclic() {
    let graph = workspace_graph();
    assert!(
        graph.contains_key("autumn-web") && graph.contains_key("autumn-view"),
        "could not read the workspace members: {:?}",
        graph.keys().collect::<Vec<_>>()
    );
    if let Some(cycle) = find_cycle(&graph) {
        panic!(
            "the workspace's dependencies form a cycle: {}. Every edge counts, \
             dev-dependencies included; move what both sides need into a crate \
             below them both",
            cycle.join(" -> ")
        );
    }
}

/// The gate goes red on a cycle that closes only through a dev-dependency.
#[test]
fn a_dev_dependency_cycle_is_found() {
    let empty = toml::Value::Table(toml::map::Map::new());
    let low: toml::Value = toml::from_str(
        "[package]\nname = \"low\"\n[dev-dependencies]\nweb = { package = \"high\", path = \"../high\" }\n",
    )
    .expect("parse");
    let high: toml::Value = toml::from_str(
        "[package]\nname = \"high\"\n[target.'cfg(unix)'.dependencies]\nlow = { path = \"../low\" }\n",
    )
    .expect("parse");
    let mut graph = BTreeMap::new();
    graph.insert("low".to_owned(), dependencies(&low, &empty));
    graph.insert("high".to_owned(), dependencies(&high, &empty));
    assert_eq!(
        find_cycle(&graph),
        Some(vec!["high".to_owned(), "low".to_owned(), "high".to_owned()])
    );
    graph.insert("high".to_owned(), BTreeSet::new());
    assert_eq!(find_cycle(&graph), None);
}

/// A `workspace = true` entry takes its package from the workspace table.
#[test]
fn an_inherited_rename_is_resolved() {
    let workspace_deps: toml::Value =
        toml::from_str("web = { package = \"autumn-web\", path = \"crates/autumn-web\" }\n")
            .expect("parse");
    let member: toml::Value = toml::from_str(
        "[package]\nname = \"m\"\n[build-dependencies]\nweb = { workspace = true }\n",
    )
    .expect("parse");
    assert_eq!(
        dependencies(&member, &workspace_deps),
        BTreeSet::from(["autumn-web".to_owned()])
    );
}
