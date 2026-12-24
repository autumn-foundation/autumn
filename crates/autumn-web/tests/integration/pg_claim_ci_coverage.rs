//! The Postgres claim Docker tests must stay named in CI (#1720, #3182).
//!
//! These tests are `--lib` tests in the `mod pg` of `job/tests.rs`. The consolidated
//! sweep cannot run them, so the Docker sweep (`xtask/src/docker_sweep.rs`)
//! and the coverage lanes (`xtask/src/coverage.rs`) name each test by full path. If a test
//! gets a new name, their count checks fail only after a Docker run. This
//! test finds the new name without Docker.

use super::pg_relative_delay_ci_coverage::{SWEEP, pg_tests_module, workspace_root};

/// Full test paths that the Docker sweep and the coverage lanes give as libtest filters.
const CI_FILTERS: [&str; 5] = [
    "job::tests::pg::pg_deferred_claim_skips_parked_names_and_keeps_run_at_order",
    "job::tests::pg::pg_claim_drains_higher_priority_queue_first",
    "job::tests::pg::pg_multi_queue_claim_does_not_lock_lower_queue_heads",
    "job::tests::pg::pg_multi_queue_claim_cost_stays_flat_as_the_backlog_grows",
    "job::tests::pg::pg_blocked_survey_counts_full_groups_and_reads_running_jobs_once",
];

/// The coverage lanes of ci.yml, which name the same tests.
const COVERAGE: &str = "xtask/src/coverage.rs";

/// The exact-count run of `list` that names the first claim test.
fn exact_run<'a>(list: &'a str, path: &str) -> &'a str {
    let run = list
        .split("ran_exactly(")
        .skip(1)
        .filter_map(|tail| tail.split_once("\n    ),").map(|(run, _)| run))
        .find(|run| run.contains(CI_FILTERS[0]))
        .unwrap_or_else(|| panic!("{path} has no exact-count run of the pg claim tests"));
    assert!(
        run.trim_end().ends_with(&format!("{},", CI_FILTERS.len())),
        "the pg claim run in {path} must need exactly {} passes: {run}",
        CI_FILTERS.len()
    );
    run
}

#[test]
fn pg_claim_tests_are_named_in_ci() {
    let root = workspace_root();
    let read = |path: &str| {
        std::fs::read_to_string(root.join(path))
            .unwrap_or_else(|error| panic!("read {path}: {error}"))
            .replace("\r\n", "\n")
    };
    let source = read("crates/autumn-web/src/job/tests.rs");
    let sweep = read(SWEEP);
    let coverage = read(COVERAGE);
    let pg_mod = pg_tests_module(&source);

    // The Docker sweep and the `db-ignored` coverage lane each name all five
    // in one run that needs exactly five passes.
    let runs = [
        (SWEEP, exact_run(&sweep, SWEEP)),
        (COVERAGE, exact_run(&coverage, COVERAGE)),
    ];

    for filter in CI_FILTERS {
        let test_name = filter.rsplit("::").next().expect("a test name");
        assert!(
            pg_mod.contains(&format!("async fn {test_name}(")),
            "job/tests.rs's `mod pg` has no test `{test_name}`. Update CI_FILTERS, the sweep and the coverage lane"
        );
        for (path, run) in runs {
            assert!(
                run.contains(filter),
                "the pg claim run in {path} must name `{filter}`"
            );
        }
    }
}
