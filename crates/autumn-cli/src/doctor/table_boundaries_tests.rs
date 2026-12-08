use autumn_web::graph::boundaries::{Baseline, BoundaryConfig, CrateGraph};
use autumn_web::graph::manifest::build;
use autumn_web::graph::{ModelGraphDescriptor, RouteGraphDescriptor};

use super::{CheckStatus, check_table_boundaries_impl};
use crate::boundaries::CargoFacts;

const MODELS: &[ModelGraphDescriptor] = &[ModelGraphDescriptor {
    model: "Contact",
    model_path: "core::Contact",
    table: "contacts",
    relations: &[],
    module_path: "core::models",
    file: "src/models.rs",
    line: 1,
    crate_version: "0.1.0",
}];

const ROUTES: &[RouteGraphDescriptor] = &[RouteGraphDescriptor {
    handler: "report",
    module_path: "marketing::routes",
    method: "GET",
    path: "/report",
    static_route: false,
    file: "src/routes.rs",
    line: 1,
    crate_version: "0.1.0",
    signature_symbols: &[],
    body_symbols: &["contacts"],
    sql_symbols: &[],
}];

fn config() -> BoundaryConfig {
    BoundaryConfig::parse(
        "[boundaries.core]\nowns = [\"contacts\"]\nmodules = [\"core\"]\n\
             [boundaries.marketing]\nmodules = [\"marketing\"]\n",
    )
    .expect("valid")
}

fn facts() -> CargoFacts {
    CargoFacts {
        crates: CrateGraph::default(),
        plugins: Vec::new(),
    }
}

fn graph() -> autumn_web::graph::manifest::ArchitectureGraph {
    build(&[], 0, ROUTES, MODELS, &[], &[])
}

#[test]
fn a_violation_warns_so_strict_fails() {
    let result = check_table_boundaries_impl(config(), Some(Ok(graph())), Ok(facts()), Ok(None));
    assert_eq!(result.status, CheckStatus::Warn);
    let detail = result.detail.expect("detail");
    assert!(detail.contains("marketing -> core"), "{detail}");
    assert!(detail.contains("GET /report"), "{detail}");
}

#[test]
fn a_baselined_violation_passes() {
    let report =
        autumn_web::graph::boundaries::check(&config(), Some(&graph()), None).expect("runs");
    let baseline = Baseline::from_violations(&report.violations);
    let result =
        check_table_boundaries_impl(config(), Some(Ok(graph())), Ok(facts()), Ok(Some(baseline)));
    assert_eq!(result.status, CheckStatus::Pass, "{:?}", result.detail);
}

#[test]
fn a_rule_that_cannot_run_warns() {
    let result = check_table_boundaries_impl(config(), None, Ok(facts()), Ok(None));
    assert_eq!(result.status, CheckStatus::Warn);
    assert!(
        result
            .detail
            .expect("detail")
            .contains("graph rule not run")
    );
    let result = check_table_boundaries_impl(
        config(),
        Some(Ok(graph())),
        Err("no cargo".into()),
        Ok(None),
    );
    assert!(
        result
            .detail
            .expect("detail")
            .contains("crate rule not run")
    );
}

#[test]
fn a_baseline_without_a_graph_lists_nothing_as_fixed() {
    let report =
        autumn_web::graph::boundaries::check(&config(), Some(&graph()), None).expect("runs");
    let baseline = Baseline::from_violations(&report.violations);
    let result = check_table_boundaries_impl(config(), None, Ok(facts()), Ok(Some(baseline)));
    let detail = result.detail.expect("detail");
    assert!(!detail.contains("no longer occur"), "{detail}");
    assert!(detail.contains("graph rule not run"), "{detail}");
}

#[test]
fn the_wrapper_reads_paths_relative_to_the_config() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config_path = dir.path().join("boundaries.toml");
    std::fs::write(
        &config_path,
        "graph = \"architecture-graph.json\"\nbaseline = \"baseline.json\"\n\
             [boundaries.core]\nowns = [\"contacts\"]\nmodules = [\"core\"]\n\
             [boundaries.marketing]\nmodules = [\"marketing\"]\n",
    )
    .expect("write config");
    std::fs::write(
        dir.path().join("architecture-graph.json"),
        graph().to_json(),
    )
    .expect("write graph");
    // The temp dir is no Cargo project, so the crate rule cannot run.
    let result = super::check_table_boundaries(&config_path);
    assert_eq!(result.status, CheckStatus::Warn);
    let detail = result.detail.expect("detail");
    assert!(detail.contains("GET /report"), "{detail}");
    assert!(detail.contains("crate rule not run"), "{detail}");
    assert!(!detail.contains("graph rule not run"), "{detail}");
}

#[test]
fn a_bad_config_file_fails() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config_path = dir.path().join("boundaries.toml");
    std::fs::write(&config_path, "[boundaries.core]\nowns = 3\n").expect("write");
    let result = super::check_table_boundaries(&config_path);
    assert_eq!(result.status, CheckStatus::Fail);
}

#[test]
fn an_ambiguous_config_fails() {
    let config = BoundaryConfig::parse(
        "[boundaries.a]\nowns = [\"contacts\"]\n[boundaries.b]\nowns = [\"contacts\"]\n",
    )
    .expect("valid");
    let result = check_table_boundaries_impl(config, Some(Ok(graph())), Ok(facts()), Ok(None));
    assert_eq!(result.status, CheckStatus::Fail);
}
