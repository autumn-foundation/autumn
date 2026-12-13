//! The Postgres claim Docker tests must stay named in CI (#1720, #3182).
//!
//! These tests are `--lib` tests in the `mod pg` of `job/tests.rs`. The consolidated
//! sweep cannot run them, so the Docker sweep (`xtask/src/docker_sweep.rs`)
//! and the coverage step of ci.yml name each test by full path. If a test
//! gets a new name, their count checks fail only after a Docker run. This
//! test finds the new name without Docker.

use super::pg_relative_delay_ci_coverage::{SWEEP, pg_tests_module, workspace_root};

/// Full test paths that the Docker sweep and ci.yml give as libtest filters.
const CI_FILTERS: [&str; 4] = [
    "job::tests::pg::pg_deferred_claim_skips_parked_names_and_keeps_run_at_order",
    "job::tests::pg::pg_claim_drains_higher_priority_queue_first",
    "job::tests::pg::pg_multi_queue_claim_does_not_lock_lower_queue_heads",
    "job::tests::pg::pg_multi_queue_claim_cost_stays_flat_as_the_backlog_grows",
];

/// The log of the coverage run of these tests in ci.yml.
const COVERAGE_LOG: &str = "/pg-claim-cov.log\"";

#[test]
fn pg_claim_tests_are_named_in_ci() {
    let root = workspace_root();
    let source = std::fs::read_to_string(root.join("crates/autumn-web/src/job/tests.rs"))
        .expect("read job/tests.rs")
        .replace("\r\n", "\n");
    let ci = std::fs::read_to_string(root.join(".github/workflows/ci.yml"))
        .expect("read ci.yml")
        .replace("\r\n", "\n");
    let sweep = std::fs::read_to_string(root.join(SWEEP))
        .expect("read the Docker sweep")
        .replace("\r\n", "\n");
    let pg_mod = pg_tests_module(&source);

    // The Docker sweep names all four in one run that needs exactly four
    // passes.
    let run = sweep
        .split("ran_exactly(")
        .skip(1)
        .filter_map(|tail| tail.split_once("\n    ),").map(|(run, _)| run))
        .find(|run| run.contains(CI_FILTERS[0]))
        .unwrap_or_else(|| panic!("{SWEEP} has no exact-count run of the pg claim tests"));
    assert!(
        run.trim_end().ends_with(&format!("{},", CI_FILTERS.len())),
        "the pg claim run in {SWEEP} must need exactly {} passes: {run}",
        CI_FILTERS.len()
    );

    for filter in CI_FILTERS {
        let test_name = filter.rsplit("::").next().expect("a test name");
        assert!(
            pg_mod.contains(&format!("async fn {test_name}(")),
            "job/tests.rs's `mod pg` has no test `{test_name}`. Update CI_FILTERS and the sweep"
        );
        assert!(
            run.contains(filter),
            "the pg claim run in {SWEEP} must name `{filter}`"
        );
        assert!(
            ci.contains(&format!("{filter} \\")),
            "ci.yml must name `{filter}` in the coverage step"
        );
    }

    let passes = format!("ok\\. {} passed", CI_FILTERS.len());
    let check = ci
        .lines()
        .find(|line| line.contains("grep") && line.contains(COVERAGE_LOG))
        .unwrap_or_else(|| panic!("ci.yml has no pass-count check on `{COVERAGE_LOG}`"));
    assert!(
        check.contains(&passes),
        "the check on `{COVERAGE_LOG}` must expect `{passes}`: {check}"
    );
}
