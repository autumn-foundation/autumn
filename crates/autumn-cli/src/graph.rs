//! `autumn graph` — query the application's architecture graph (issue #1747).
//!
//! Runs the app's own binary in architecture-graph dump mode
//! (`AUTUMN_DUMP_GRAPH=1`), reads back the graph the framework assembles from
//! every `#[route]`, `#[static_get]`, `#[model]`, `#[repository]`, `#[job]`,
//! `#[scheduled]` and `#[task]` in the binary, and answers structural questions
//! against it.
//!
//! Why run the binary rather than parse the sources: what an application
//! *contains* is a whole-binary, feature-resolved fact. A model declared in one
//! crate can be written by a route declared in another, or in a plugin the app
//! merely depends on, and link-time `inventory` collection is the only place
//! all of those registrations exist together. Same shape as `autumn data-flow`
//! (#1654), `autumn agents manifest` (#1691) and `autumn routes audit` (#1604).
//!
//! Three verbs:
//!
//! * `autumn graph show` — the whole graph, as a report or as JSON;
//! * `autumn graph touches <NAME>` — which routes and jobs reach a model, table
//!   or repository;
//! * `autumn graph impact <NAME>` — the transitive set a change to it would
//!   affect, repositories included.
//!
//! `--check` compares against a committed copy and fails on drift, which is
//! what makes a route quietly losing its access to a table — or a declared
//! element vanishing from the graph — something a reviewer must approve.
//!
//! See `docs/guide/architecture-graph.md`.

use autumn_web::graph::manifest::{
    ArchitectureGraph, Completeness, DeclaredMount, parse_manifest_dump,
};
use autumn_web::graph::query;

use crate::exit::Exit;
use crate::routes::{self, AppBinaryError};

/// Why `autumn graph` failed.
#[derive(Debug, thiserror::Error)]
pub enum GraphError {
    /// The app could not be built or run.
    #[error(transparent)]
    App(#[from] AppBinaryError),
    /// The app exited 0 and printed no graph.
    #[error(
        "The app produced no architecture graph. Either it was built against an \
         autumn-web without `autumn graph` support, or it took a different startup path \
         first \u{2014} `AUTUMN_BUILD_STATIC`, `AUTUMN_DUMP_ROUTES`, \
         `AUTUMN_DUMP_CACHE_COHERENCE`, `AUTUMN_DUMP_DATA_FLOW` and \
         `AUTUMN_DUMP_AGENT_AUTHORITY` are all handled before the graph dump and are \
         cleared for this run, so an app that exits earlier for its own reasons will land \
         here too."
    )]
    NoGraph {
        /// What the app printed.
        raw: String,
    },
    /// The `--check` file cannot be read.
    #[error("Failed to read {path}: {source}")]
    ReadCommitted {
        /// The file.
        path: String,
        /// Why.
        #[source]
        source: std::io::Error,
    },
    /// The `--check` file is not a graph.
    #[error("{path} is not an architecture graph: {source}")]
    NotAGraph {
        /// The file.
        path: String,
        /// The parse error.
        #[source]
        source: serde_json::Error,
    },
    /// The `--manifest` file cannot be written.
    #[error("Failed to write the graph to {path}: {source}")]
    WriteManifest {
        /// The file.
        path: String,
        /// Why.
        #[source]
        source: std::io::Error,
    },
    /// Nothing in the graph has the queried name.
    #[error("Nothing in this application answers to {name:?}.")]
    Unresolved {
        /// The name.
        name: String,
        /// The names a query can use.
        known: Vec<String>,
    },
    /// The graph differs from the `--check` file.
    #[error(
        "{drift}\n\nIf the change is intended, re-run with `--manifest {path}` and commit the result."
    )]
    Drift {
        /// The difference, as `format_drift` writes it.
        drift: String,
        /// The `--check` file.
        path: String,
    },
}

impl From<GraphError> for Exit {
    fn from(error: GraphError) -> Self {
        match error {
            GraphError::App(app) => app.into(),
            GraphError::NoGraph { ref raw } => {
                Self::failure(format!("\u{2717} {error}\nRaw output: {raw}"))
            }
            GraphError::Unresolved { ref known, .. } => {
                let hint = if known.is_empty() {
                    "This binary declares no `#[model]` or `#[repository]`, so there is nothing \
                     to query yet."
                        .to_owned()
                } else {
                    format!(
                        "Known models, tables and repositories: {}",
                        known.join(", ")
                    )
                };
                Self::failure(format!("\u{2717} {error}\n{hint}"))
            }
            GraphError::Drift { .. } => Self::failure(error.to_string()),
            other => Self::failure(format!("\u{2717} {other}")),
        }
    }
}

/// The env var selecting the app binary's architecture-graph dump mode.
///
/// Re-exported from the framework rather than spelled again here: the CLI sets
/// this string and `AppBuilder::run` reads it, so two independent literals
/// would be a protocol that could silently drift apart at a typo.
pub const DUMP_ENV: &str = autumn_web::graph::manifest::DUMP_ENV;

/// Which question `autumn graph` is being asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Query {
    /// The whole graph.
    Show,
    /// Which routes and jobs reach the named element.
    Touches(String),
    /// The transitive set a change to the named element would affect.
    Impact(String),
}

/// Options controlling `autumn graph`.
pub struct GraphOptions<'a> {
    /// The question being asked.
    pub query: Query,
    /// Cargo package to build and run.
    pub package: Option<&'a str>,
    /// Binary target name for packages that expose multiple bin targets.
    pub bin: Option<&'a str>,
    /// Write the JSON graph to this path (in addition to any stdout).
    pub manifest: Option<&'a str>,
    /// Emit JSON to stdout instead of the human report, for every verb.
    pub json: bool,
    /// Compare against a committed graph and fail on drift.
    pub check: Option<&'a str>,
    /// Cargo feature selection the inspected binary is built under.
    ///
    /// The graph describes the binary that produced it. A model, route or job
    /// behind a non-default feature is simply not compiled in, so it cannot
    /// appear in the graph.
    pub features: routes::CargoFeatures,
    /// Build and inspect the release binary rather than the debug one.
    pub release: bool,
}

/// Render the human report for a graph.
///
/// The graph's own summary: the CLI has no second opinion about what the
/// document says, and two renderings that could disagree is exactly the drift
/// these commands exist to catch.
#[must_use]
pub fn format_report(graph: &ArchitectureGraph) -> String {
    graph.summary()
}

/// The identity of a node, for the drift report.
fn node_key(node: &autumn_web::graph::manifest::GraphNode) -> &str {
    &node.id
}

/// A copy of the graph with every `file:line` blanked.
///
/// Locations are worth having in the document — they point a reader at the
/// declaration — but they are not worth *gating* on: adding a blank line above
/// a handler would fail `--check` with a diff the report cannot explain, and a
/// gate that cries wolf on every cosmetic line shift gets regenerated
/// reflexively, which is exactly how a `#[secured]` → `#[public]` flip rides
/// along unreviewed.
fn without_locations(graph: &ArchitectureGraph) -> ArchitectureGraph {
    let mut copy = graph.clone();
    for node in &mut copy.nodes {
        node.location = String::new();
    }
    copy
}

/// Name each completeness field that moved.
///
/// Per-field, because a new opaque or unmodelled served surface is *exactly*
/// how this section changes, and reporting only the declared/mounted counts
/// printed an apparently no-op transition (`39 / 39 -> 39 / 39`) for the one
/// case a reviewer most needs to see (Codex round 4).
fn completeness_changes(committed: &Completeness, current: &Completeness) -> Vec<String> {
    let mut lines = Vec::new();
    let mut count = |label: &str, before: usize, after: usize| {
        if before != after {
            lines.push(format!("  completeness {label} {before} -> {after}"));
        }
    };
    count(
        "declared routes",
        committed.declared_routes,
        current.declared_routes,
    );
    count(
        "mounted routes",
        committed.mounted_routes,
        current.mounted_routes,
    );
    count("models", committed.models, current.models);
    count("repositories", committed.repositories, current.repositories);
    count("jobs", committed.jobs, current.jobs);
    count(
        "background tasks",
        committed.background_tasks,
        current.background_tasks,
    );
    count(
        "repository auto-API routes",
        committed.generated_routes,
        current.generated_routes,
    );
    count(
        "unenumerable mounted routers",
        committed.opaque_mounted_routers,
        current.opaque_mounted_routers,
    );
    let mut list = |label: &str, before: &[String], after: &[String]| {
        for entry in after {
            if !before.contains(entry) {
                lines.push(format!("  + {label} {entry}"));
            }
        }
        for entry in before {
            if !after.contains(entry) {
                lines.push(format!("  - {label} {entry}"));
            }
        }
    };
    list(
        "route declared but not mounted",
        &committed.unmounted_routes,
        &current.unmounted_routes,
    );
    list(
        "route mounted by another role",
        &committed.mounted_elsewhere,
        &current.mounted_elsewhere,
    );
    list(
        "mounted with no macro declaration",
        &committed.unmodelled_mounted_routes,
        &current.unmodelled_mounted_routes,
    );
    for mount in &current.declared_mounts {
        let key = |m: &&DeclaredMount| m.method == mount.method && m.path == mount.path;
        match committed.declared_mounts.iter().find(key) {
            None => lines.push(format!(
                "  + declared mount {} {} (auth {})",
                mount.method,
                mount.path,
                mount.auth.label()
            )),
            Some(before) if before.auth != mount.auth => lines.push(format!(
                "  ~ declared mount {} {}: auth {} -> {}",
                mount.method,
                mount.path,
                before.auth.label(),
                mount.auth.label()
            )),
            Some(_) => {}
        }
    }
    for mount in &committed.declared_mounts {
        if !current
            .declared_mounts
            .iter()
            .any(|m| m.method == mount.method && m.path == mount.path)
        {
            lines.push(format!(
                "  - declared mount {} {} (auth {})",
                mount.method,
                mount.path,
                mount.auth.label()
            ));
        }
    }
    lines
}

/// The symbol that resolved an edge, or `declared` for a declaration edge.
const fn symbol_or_declared(symbol: &str) -> &str {
    if symbol.is_empty() {
        "declared"
    } else {
        symbol
    }
}

/// Name each secondary mount a route gained or lost.
fn also_mounted_changes(
    before: &autumn_web::graph::manifest::GraphNode,
    after: &autumn_web::graph::manifest::GraphNode,
    lines: &mut Vec<String>,
) {
    let paths = |n: &autumn_web::graph::manifest::GraphNode| -> Vec<String> {
        n.route
            .as_ref()
            .map(|r| r.also_mounted_at.clone())
            .unwrap_or_default()
    };
    let (old, new) = (paths(before), paths(after));
    for path in new.iter().filter(|p| !old.contains(p)) {
        lines.push(format!("      + also mounted at {path}"));
    }
    for path in old.iter().filter(|p| !new.contains(p)) {
        lines.push(format!("      - also mounted at {path}"));
    }
}

/// Describe the difference between a committed graph and a fresh one.
///
/// Returns `None` when they agree. The report names *which* elements and edges
/// moved, because "the graph changed" is not reviewable but "`front_page` lost
/// its read of `posts`" is the one line a reviewer needs.
#[must_use]
pub fn format_drift(committed: &ArchitectureGraph, current: &ArchitectureGraph) -> Option<String> {
    let (committed, current) = (&without_locations(committed), &without_locations(current));
    if committed == current {
        return None;
    }
    let mut lines: Vec<String> = Vec::new();

    if committed.schema_version != current.schema_version {
        lines.push(format!(
            "  graph schema version {} -> {}",
            committed.schema_version, current.schema_version
        ));
    }

    for node in &current.nodes {
        match committed
            .nodes
            .iter()
            .find(|c| node_key(c) == node_key(node))
        {
            None => lines.push(format!("  + {} {}", node.kind, node.label())),
            Some(before) if before != node => {
                lines.push(format!("  ~ {} {}", node.kind, node.label()));
                if before.label() != node.label() {
                    lines.push(format!("      {} -> {}", before.label(), node.label()));
                }
                also_mounted_changes(before, node, &mut lines);
                let (before_auth, after_auth) = (
                    before.route.as_ref().and_then(|r| r.auth.as_ref()),
                    node.route.as_ref().and_then(|r| r.auth.as_ref()),
                );
                if before_auth != after_auth {
                    lines.push(format!(
                        "      auth {} -> {}",
                        before_auth.map_or_else(
                            || "unmounted".to_owned(),
                            autumn_web::graph::RouteAuth::label,
                        ),
                        after_auth.map_or_else(
                            || "unmounted".to_owned(),
                            autumn_web::graph::RouteAuth::label,
                        ),
                    ));
                }
            }
            Some(_) => {}
        }
    }
    for node in &committed.nodes {
        if !current.nodes.iter().any(|c| node_key(c) == node_key(node)) {
            lines.push(format!("  - {} {}", node.kind, node.label()));
        }
    }

    for edge in &current.edges {
        if !committed
            .edges
            .iter()
            .any(|c| c.from == edge.from && c.to == edge.to)
        {
            lines.push(format!("  + {} {} -> {}", edge.access, edge.from, edge.to));
        }
    }
    for edge in &committed.edges {
        match current
            .edges
            .iter()
            .find(|c| c.from == edge.from && c.to == edge.to)
        {
            None => lines.push(format!("  - {} {} -> {}", edge.access, edge.from, edge.to)),
            Some(after) if after.access != edge.access => lines.push(format!(
                "  ~ {} -> {}: {} -> {}",
                edge.from, edge.to, edge.access, after.access
            )),
            // Same edge and access, but weaker evidence (e.g. extractor -> body mention) or a
            // different resolving symbol. Name the change rather than report an unnamed diff.
            Some(after) if after.provenance != edge.provenance => lines.push(format!(
                "  ~ {} -> {}: evidence {} ({}) -> {} ({})",
                edge.from,
                edge.to,
                edge.provenance,
                symbol_or_declared(&edge.symbol),
                after.provenance,
                symbol_or_declared(&after.symbol),
            )),
            Some(after) if after.symbol != edge.symbol => lines.push(format!(
                "  ~ {} -> {}: resolved by {} -> {}",
                edge.from,
                edge.to,
                symbol_or_declared(&edge.symbol),
                symbol_or_declared(&after.symbol),
            )),
            Some(_) => {}
        }
    }

    lines.extend(completeness_changes(
        &committed.completeness,
        &current.completeness,
    ));

    if lines.is_empty() {
        lines.push("  (the documents differ in a field this report does not name)".to_string());
    }
    Some(format!(
        "\u{2717} The architecture graph has drifted from the committed copy:\n{}",
        lines.join("\n")
    ))
}

/// Answer the query against the graph, or `None` when the name resolves to
/// nothing.
#[must_use]
pub fn answer(graph: &ArchitectureGraph, query: &Query) -> Option<String> {
    match query {
        Query::Show => Some(format_report(graph)),
        Query::Touches(name) => query::touches(graph, name)
            .as_ref()
            .map(query::format_touches),
        Query::Impact(name) => query::impact(graph, name)
            .as_ref()
            .map(query::format_impact),
    }
}

/// Answer the query as JSON, so `--json` means the same thing for every verb.
///
/// A flag the command accepts and silently ignores is worse than one it
/// rejects: a script piping `autumn graph impact Post --json` into `jq` would
/// otherwise get a human report and no error.
#[must_use]
pub fn answer_json(graph: &ArchitectureGraph, query: &Query) -> Option<String> {
    let ids = |nodes: &[&autumn_web::graph::manifest::GraphNode]| -> Vec<String> {
        nodes.iter().map(|n| n.id.clone()).collect()
    };
    let value = match query {
        Query::Show => serde_json::to_value(graph).ok()?,
        Query::Touches(name) => {
            let a = query::touches(graph, name)?;
            serde_json::json!({
                "target": a.target,
                "routes": ids(&a.routes),
                "jobs": ids(&a.jobs),
            })
        }
        Query::Impact(name) => {
            let a = query::impact(graph, name)?;
            serde_json::json!({
                "target": a.target,
                "repositories": ids(&a.repositories),
                "routes": ids(&a.routes),
                "jobs": ids(&a.jobs),
            })
        }
    };
    serde_json::to_string_pretty(&value).ok()
}

/// The error for a name nothing answers to.
fn unresolved(graph: &ArchitectureGraph, query: &Query) -> GraphError {
    let name = match query {
        Query::Show => "",
        Query::Touches(name) | Query::Impact(name) => name,
    };
    GraphError::Unresolved {
        name: name.to_owned(),
        known: queryable_names(graph),
    }
}

/// The names a failed query could have meant, for the "did you mean" line.
#[must_use]
pub fn queryable_names(graph: &ArchitectureGraph) -> Vec<String> {
    let mut names: Vec<String> = graph
        .nodes
        .iter()
        .filter(|n| n.model.is_some() || n.repository.is_some())
        .flat_map(|n| {
            let mut out = vec![n.name.clone()];
            if let Some(model) = &n.model {
                out.push(model.table.clone());
            }
            out
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Write the graph to a file, creating parent directories as needed.
fn write_manifest(graph: &ArchitectureGraph, path: &std::path::Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, format!("{}\n", graph.to_json()))
}

/// How to build the app whose graph is read.
pub struct BuildTarget<'a> {
    /// Cargo package to build and run.
    pub package: Option<&'a str>,
    /// Binary target name for packages that expose multiple bin targets.
    pub bin: Option<&'a str>,
    /// Cargo feature selection the inspected binary is built under.
    pub features: routes::CargoFeatures,
    /// Build and inspect the release binary rather than the debug one.
    pub release: bool,
}

/// Build the app, run it in dump mode and read its graph.
///
/// # Errors
///
/// [`GraphError::App`] when the app cannot be built or run, and
/// [`GraphError::NoGraph`] when it prints no graph.
pub fn dump(target: &BuildTarget<'_>) -> Result<ArchitectureGraph, GraphError> {
    if !target.features.is_default() {
        eprintln!("Building with {}\n", target.features.to_args().join(" "));
    }
    if target.release {
        eprintln!("Building the release profile\n");
    }
    let profile = routes::CargoProfile::from_release(target.release);
    routes::compile_binary_with(target.package, target.bin, &target.features, &profile)?;
    let binary = routes::find_binary_in_profile(target.package, target.bin, &profile)?;
    let stdout = routes::run_dump_mode(&binary, DUMP_ENV, "the architecture graph")?;
    parse_manifest_dump(&stdout).ok_or(GraphError::NoGraph { raw: stdout })
}

/// Read a graph that `autumn graph show --manifest` wrote.
///
/// # Errors
///
/// [`GraphError::ReadCommitted`] or [`GraphError::NotAGraph`].
pub fn read_committed(path: &str) -> Result<ArchitectureGraph, GraphError> {
    let text = std::fs::read_to_string(path).map_err(|source| GraphError::ReadCommitted {
        path: path.to_owned(),
        source,
    })?;
    serde_json::from_str(&text).map_err(|source| GraphError::NotAGraph {
        path: path.to_owned(),
        source,
    })
}

/// Run `autumn graph`.
///
/// # Errors
///
/// A [`GraphError`] when the graph cannot be read, the name is unknown, or the
/// graph differs from the `--check` file.
pub fn run(opts: &GraphOptions<'_>) -> Result<(), GraphError> {
    eprintln!("\u{1F342} autumn graph\n");
    let graph = dump(&BuildTarget {
        package: opts.package,
        bin: opts.bin,
        features: opts.features.clone(),
        release: opts.release,
    })?;
    report(&graph, opts)
}

/// Answer the query on `graph`, write `--manifest` and compare with `--check`.
fn report(graph: &ArchitectureGraph, opts: &GraphOptions<'_>) -> Result<(), GraphError> {
    // Read the committed copy before writing anything, or `--manifest P --check P` would compare
    // against the copy this run just wrote and always pass.
    let committed = opts.check.map(read_committed).transpose()?;

    if let Some(path) = opts.manifest {
        write_manifest(graph, std::path::Path::new(path)).map_err(|source| {
            GraphError::WriteManifest {
                path: path.to_owned(),
                source,
            }
        })?;
        eprintln!("\u{2713} Wrote architecture graph \u{2192} {path}");
    }

    if opts.json {
        let json = answer_json(graph, &opts.query).ok_or_else(|| unresolved(graph, &opts.query))?;
        println!("{json}");
    } else {
        let report = answer(graph, &opts.query).ok_or_else(|| unresolved(graph, &opts.query))?;
        print!("{report}");
    }

    if let (Some(path), Some(committed)) = (opts.check, committed) {
        if let Some(drift) = format_drift(&committed, graph) {
            return Err(GraphError::Drift {
                drift,
                path: path.to_owned(),
            });
        }
        eprintln!("\u{2713} The architecture graph matches {path}.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use autumn_web::graph::manifest::build;
    use autumn_web::graph::{
        JobGraphDescriptor, JobKind, ModelGraphDescriptor, RepositoryGraphDescriptor,
        RouteGraphDescriptor,
    };

    use super::*;

    /// A new background task shows in the `--check` drift report (#3545).
    #[test]
    fn completeness_changes_reports_background_tasks() {
        let committed = Completeness::default();
        let current = Completeness {
            background_tasks: 2,
            ..Completeness::default()
        };
        let lines = completeness_changes(&committed, &current);
        assert!(
            lines
                .iter()
                .any(|l| l == "  completeness background tasks 0 -> 2"),
            "{lines:?}"
        );
    }

    /// A route that moves to another role shows in the `--check` drift
    /// report (#3544).
    #[test]
    fn completeness_changes_reports_mounted_elsewhere() {
        let committed = Completeness::default();
        let current = Completeness {
            mounted_elsewhere: vec!["route:app::desk".to_owned()],
            ..Completeness::default()
        };
        let lines = completeness_changes(&committed, &current);
        assert!(
            lines
                .iter()
                .any(|l| l == "  + route mounted by another role route:app::desk"),
            "{lines:?}"
        );
    }

    const MODELS: &[ModelGraphDescriptor] = &[ModelGraphDescriptor {
        model: "Post",
        model_path: "app::models::Post",
        table: "posts",
        relations: &[],
        module_path: "app::models",
        file: "src/models.rs",
        line: 1,
        crate_version: "0.1.0",
    }];

    const REPOSITORIES: &[RepositoryGraphDescriptor] = &[RepositoryGraphDescriptor {
        repository: "PostRepository",
        implementation: "PgPostRepository",
        model: "Post",
        table: "posts",
        api: "",
        module_path: "app::repositories",
        file: "src/repositories.rs",
        line: 1,
        crate_version: "0.1.0",
    }];

    const ROUTES: &[RouteGraphDescriptor] = &[RouteGraphDescriptor {
        handler: "index",
        module_path: "app::routes::posts",
        method: "GET",
        path: "/posts",
        static_route: false,
        file: "src/routes/posts.rs",
        line: 1,
        crate_version: "0.1.0",
        signature_symbols: &["PgPostRepository"],
        body_symbols: &[],
        sql_symbols: &[],
    }];

    const JOBS: &[JobGraphDescriptor] = &[JobGraphDescriptor {
        name: "digest",
        kind: JobKind::Job,
        handler: "digest",
        module_path: "app::jobs",
        schedule: "",
        mutating: true,
        mutating_symbols: &[],
        file: "src/jobs.rs",
        line: 1,
        crate_version: "0.1.0",
        signature_symbols: &[],
        signature_bindings: &[],
        dot_mutation_receivers: &[],
        body_symbols: &["posts"],
        sql_symbols: &[],
    }];

    /// `ROUTES[0]` with its extractor gone: the route no longer reaches the
    /// repository at all.
    const STRIPPED: &[RouteGraphDescriptor] = &[RouteGraphDescriptor {
        signature_symbols: &[],
        ..ROUTES[0]
    }];

    /// `ROUTES[0]` reaching the repository by name in the body rather than by
    /// declaring it as an extractor: same edge, weaker evidence.
    const BODY_ONLY: &[RouteGraphDescriptor] = &[RouteGraphDescriptor {
        signature_symbols: &[],
        body_symbols: &["PgPostRepository"],
        ..ROUTES[0]
    }];

    fn graph() -> ArchitectureGraph {
        build(&[], 0, ROUTES, MODELS, REPOSITORIES, JOBS)
    }

    #[test]
    fn show_renders_the_graphs_own_summary() {
        let g = graph();
        assert_eq!(answer(&g, &Query::Show).expect("show"), g.summary());
    }

    #[test]
    fn touches_answers_for_a_table_name() {
        let report = answer(&graph(), &Query::Touches("posts".to_owned())).expect("posts");
        assert!(report.contains("GET /posts"), "{report}");
        assert!(report.contains("digest"), "{report}");
    }

    #[test]
    fn impact_answers_for_a_model_name() {
        let report = answer(&graph(), &Query::Impact("Post".to_owned())).expect("Post");
        assert!(report.contains("Changing model Post"), "{report}");
        assert!(report.contains("PostRepository"), "{report}");
    }

    #[test]
    fn an_unknown_name_has_no_answer() {
        assert!(answer(&graph(), &Query::Impact("Nope".to_owned())).is_none());
    }

    #[test]
    fn the_suggestion_list_names_models_tables_and_repositories() {
        assert_eq!(
            queryable_names(&graph()),
            vec!["Post", "PostRepository", "posts"]
        );
    }

    #[test]
    fn an_identical_graph_has_no_drift() {
        assert!(format_drift(&graph(), &graph()).is_none());
    }

    #[test]
    fn a_removed_node_is_named_in_the_drift_report() {
        let before = graph();
        let after = build(&[], 0, &[], MODELS, REPOSITORIES, JOBS);
        let drift = format_drift(&before, &after).expect("removing a route is drift");
        assert!(drift.contains("- route"), "{drift}");
        assert!(drift.contains("GET /posts"), "{drift}");
    }

    #[test]
    fn a_lost_edge_is_named_in_the_drift_report() {
        let before = graph();
        let after = build(&[], 0, STRIPPED, MODELS, REPOSITORIES, JOBS);
        let drift = format_drift(&before, &after).expect("losing an edge is drift");
        assert!(
            drift.contains("- read route:app::routes::posts::index"),
            "{drift}"
        );
    }

    #[test]
    fn a_weakened_edge_evidence_is_named_in_the_drift_report() {
        // The route reaches the repository by naming it in the body instead of as an extractor:
        // same endpoints and access, but the evidence changed and must be named.
        let before = graph();
        let after = build(&[], 0, BODY_ONLY, MODELS, REPOSITORIES, JOBS);
        let drift = format_drift(&before, &after).expect("weakened evidence is drift");
        assert!(drift.contains("evidence signature"), "{drift}");
        assert!(drift.contains("-> body"), "{drift}");
    }

    #[test]
    fn a_new_unenumerable_router_is_named_in_the_drift_report() {
        // Route and model counts are unchanged; only the opaque-router count moved, and the
        // report must say so.
        let before = graph();
        let after = build(&[], 2, ROUTES, MODELS, REPOSITORIES, JOBS);
        let drift = format_drift(&before, &after).expect("a new opaque router is drift");
        assert!(
            drift.contains("unenumerable mounted routers 0 -> 2"),
            "{drift}"
        );
    }

    #[test]
    fn a_new_unmodelled_mount_is_named_in_the_drift_report() {
        let before = graph();
        let mounted = autumn_web::graph::MountedRoute {
            method: "WS".to_owned(),
            path: "/ws/feed".to_owned(),
            handler: "feed".to_owned(),
            module_path: "app::live".to_owned(),
            auth: autumn_web::graph::RouteAuth::default(),
            repository_api: None,
            auth_declared: false,
        };
        let after = build(&[mounted], 0, ROUTES, MODELS, REPOSITORIES, JOBS);
        let drift = format_drift(&before, &after).expect("a new opaque mount is drift");
        assert!(
            drift.contains("+ mounted with no macro declaration WS /ws/feed"),
            "{drift}"
        );
    }

    #[test]
    fn a_cosmetic_line_move_is_not_drift() {
        // `location` is not gated: a gate that fails on every added blank line gets regenerated
        // reflexively, and a real auth change would ride along unreviewed.
        let before = graph();
        let mut after = graph();
        for node in &mut after.nodes {
            node.location = format!("{}:999", node.location);
        }
        assert!(format_drift(&before, &after).is_none());
    }

    fn with_also_mounted(paths: &[&str]) -> ArchitectureGraph {
        let mut g = graph();
        let route = g
            .nodes
            .iter_mut()
            .find_map(|n| n.route.as_mut())
            .expect("a route node");
        route.also_mounted_at = paths.iter().map(|p| (*p).to_owned()).collect();
        g
    }

    fn with_declared_mounts(mounts: &[(&str, &str, bool)]) -> ArchitectureGraph {
        let mut g = graph();
        g.completeness.declared_mounts = mounts
            .iter()
            .map(
                |(method, path, secured)| autumn_web::graph::manifest::DeclaredMount {
                    method: (*method).to_owned(),
                    path: (*path).to_owned(),
                    auth: autumn_web::graph::RouteAuth {
                        secured: *secured,
                        public: !*secured,
                        ..autumn_web::graph::RouteAuth::default()
                    },
                },
            )
            .collect();
        g
    }

    #[test]
    fn a_flipped_declared_mount_auth_is_named_in_the_drift_report() {
        let before = with_declared_mounts(&[("GET", "/admin/p", true)]);
        let after = with_declared_mounts(&[("GET", "/admin/p", false)]);
        let drift = format_drift(&before, &after).expect("an auth flip is drift");
        assert!(drift.contains("declared mount GET /admin/p"), "{drift}");
        assert!(drift.contains("auth "), "{drift}");
        assert!(!drift.contains("does not name"), "{drift}");
    }

    #[test]
    fn added_and_removed_declared_mounts_are_named_in_the_drift_report() {
        let before = with_declared_mounts(&[("GET", "/old", true)]);
        let after = with_declared_mounts(&[("GET", "/new", true)]);
        let drift = format_drift(&before, &after).expect("a moved mount is drift");
        assert!(drift.contains("+ declared mount GET /new"), "{drift}");
        assert!(drift.contains("- declared mount GET /old"), "{drift}");
    }

    #[test]
    fn a_changed_secondary_mount_is_named_in_the_drift_report() {
        let before = with_also_mounted(&["/old"]);
        let after = with_also_mounted(&["/new"]);
        let drift = format_drift(&before, &after).expect("a moved secondary mount is drift");
        assert!(drift.contains("      + also mounted at /new"), "{drift}");
        assert!(drift.contains("      - also mounted at /old"), "{drift}");
        assert!(!drift.contains("does not name"), "{drift}");
    }

    #[test]
    fn an_unchanged_secondary_mount_is_not_named() {
        let before = with_also_mounted(&["/same"]);
        let after = with_also_mounted(&["/same"]);
        assert!(format_drift(&before, &after).is_none());
    }

    #[test]
    fn a_changed_auth_posture_is_named_in_the_drift_report() {
        let mounted = |secured: bool| autumn_web::graph::MountedRoute {
            method: "GET".to_owned(),
            path: "/posts".to_owned(),
            handler: "index".to_owned(),
            module_path: "app::routes::posts".to_owned(),
            auth: autumn_web::graph::RouteAuth {
                secured,
                ..autumn_web::graph::RouteAuth::default()
            },
            repository_api: None,
            auth_declared: false,
        };
        let before = build(&[mounted(true)], 0, ROUTES, MODELS, REPOSITORIES, JOBS);
        let after = build(&[mounted(false)], 0, ROUTES, MODELS, REPOSITORIES, JOBS);
        let drift = format_drift(&before, &after).expect("dropping #[secured] is drift");
        assert!(drift.contains("auth secured -> none"), "{drift}");
    }

    #[test]
    fn an_unknown_name_lists_the_known_ones() {
        let exit = crate::exit::Exit::from(GraphError::Unresolved {
            name: "Pst".into(),
            known: vec!["Post".into(), "posts".into()],
        });
        assert_eq!(exit.code(), 1);
        assert_eq!(
            exit.message(),
            Some(
                "\u{2717} Nothing in this application answers to \"Pst\".\n\
                 Known models, tables and repositories: Post, posts"
            )
        );
    }

    #[test]
    fn an_unknown_name_in_an_empty_graph_says_there_is_nothing_to_query() {
        let exit = crate::exit::Exit::from(GraphError::Unresolved {
            name: "Post".into(),
            known: Vec::new(),
        });
        assert_eq!(
            exit.message(),
            Some(
                "\u{2717} Nothing in this application answers to \"Post\".\n\
                 This binary declares no `#[model]` or `#[repository]`, so there is nothing \
                 to query yet."
            )
        );
    }

    #[test]
    fn drift_prints_the_diff_then_the_hint_with_no_cross() {
        let exit = crate::exit::Exit::from(GraphError::Drift {
            drift: "- route GET /a".into(),
            path: "graph.json".into(),
        });
        assert_eq!(exit.code(), 1);
        assert_eq!(
            exit.message(),
            Some(
                "- route GET /a\n\n\
                 If the change is intended, re-run with `--manifest graph.json` and commit the \
                 result."
            )
        );
    }

    #[test]
    fn a_missing_check_file_names_the_path() {
        let error = read_committed("/nonexistent/graph.json").expect_err("no such file");
        let exit = crate::exit::Exit::from(error);
        assert_eq!(exit.code(), 1);
        assert!(
            exit.message()
                .is_some_and(|m| m.starts_with("\u{2717} Failed to read /nonexistent/graph.json: ")),
            "{exit}"
        );
    }

    #[test]
    fn no_graph_shows_the_raw_output() {
        let exit = crate::exit::Exit::from(GraphError::NoGraph {
            raw: "hello\n".into(),
        });
        let message = exit.message().expect("message");
        assert!(message.starts_with("\u{2717} The app produced no architecture graph."));
        assert!(message.ends_with("here too.\nRaw output: hello\n"));
    }

    fn opts<'a>(
        query: Query,
        json: bool,
        manifest: Option<&'a str>,
        check: Option<&'a str>,
    ) -> GraphOptions<'a> {
        GraphOptions {
            query,
            package: None,
            bin: None,
            manifest,
            json,
            check,
            features: routes::CargoFeatures::default(),
            release: false,
        }
    }

    #[test]
    fn report_writes_the_manifest_and_matches_its_own_check() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested/graph.json");
        let path = path.to_str().expect("utf-8");
        report(&graph(), &opts(Query::Show, false, Some(path), None)).expect("writes");
        report(&graph(), &opts(Query::Show, true, None, Some(path))).expect("no drift");
    }

    #[test]
    fn report_fails_on_drift_from_the_check_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("graph.json");
        let empty = build(&[], 0, &[], &[], &[], &[]);
        std::fs::write(&path, empty.to_json()).expect("write");
        let error =
            report(&graph(), &opts(Query::Show, false, None, path.to_str())).expect_err("drift");
        assert!(matches!(error, GraphError::Drift { .. }), "{error}");
    }

    #[test]
    fn report_fails_on_a_check_file_that_is_not_a_graph() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("graph.json");
        std::fs::write(&path, "not json").expect("write");
        let error =
            report(&graph(), &opts(Query::Show, false, None, path.to_str())).expect_err("bad file");
        assert!(matches!(error, GraphError::NotAGraph { .. }), "{error}");
        let exit = crate::exit::Exit::from(error);
        assert!(
            exit.message()
                .is_some_and(|m| m.contains("is not an architecture graph"))
        );
    }

    #[test]
    fn report_fails_when_the_manifest_cannot_be_written() {
        let dir = tempfile::tempdir().expect("tempdir");
        // A file where the parent directory should be.
        let blocker = dir.path().join("file");
        std::fs::write(&blocker, "").expect("write");
        let path = blocker.join("graph.json");
        let error = report(&graph(), &opts(Query::Show, false, path.to_str(), None))
            .expect_err("cannot write");
        assert!(matches!(error, GraphError::WriteManifest { .. }), "{error}");
    }

    #[test]
    fn report_fails_on_an_unknown_name_in_both_formats() {
        for json in [false, true] {
            let error = report(
                &graph(),
                &opts(Query::Impact("Nope".into()), json, None, None),
            )
            .expect_err("unknown");
            assert!(
                matches!(&error, GraphError::Unresolved { name, known } if name == "Nope" && !known.is_empty()),
                "{error}"
            );
        }
    }

    #[test]
    fn report_answers_a_known_name() {
        report(
            &graph(),
            &opts(Query::Touches("Post".into()), false, None, None),
        )
        .expect("known");
        report(
            &graph(),
            &opts(Query::Impact("posts".into()), true, None, None),
        )
        .expect("known");
    }
}
