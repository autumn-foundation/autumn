//! Every ignored Redis job-admin test must stay named in CI (issue #1186).
//!
//! `crates/autumn-web/src/job/tests.rs`'s job-admin Docker tests are `--lib` unit tests: they
//! drive crate-private types, so the consolidated `integration_tests` sweep
//! cannot reach them. The Docker sweep (`xtask/src/docker_sweep.rs`) names them by two prefix filters
//! instead. A test renamed off those prefixes would compile, pass locally, and
//! never run in CI — the pass-count check beside the invocation only catches
//! the whole lane going empty, not one test dropping out.

use std::path::{Path, PathBuf};

/// Prefixes the Docker sweep (`xtask/src/docker_sweep.rs`) passes as libtest filters.
/// The list of runs of the `test-docker` job.
const SWEEP: &str = "xtask/src/docker_sweep.rs";

const CI_FILTERS: [&str; 2] = ["job::tests::redis_admin_", "job::tests::redis_job_admin_"];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

/// Names of `#[ignore]`d test functions in `job/tests.rs` that look like job-admin
/// Redis tests: a `redis_` name mentioning the admin dashboard.
fn ignored_redis_job_admin_tests(source: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut ignored = false;
    for line in source.lines() {
        let line = line.trim();
        if line.starts_with("#[ignore") {
            ignored = true;
            continue;
        }
        let Some(rest) = line
            .strip_prefix("async fn ")
            .or_else(|| line.strip_prefix("fn "))
        else {
            // Attributes between `#[ignore]` and the signature keep the flag.
            if !line.starts_with('#') && !line.is_empty() {
                ignored = false;
            }
            continue;
        };
        let name = rest.split('(').next().unwrap_or_default().to_owned();
        if ignored && name.starts_with("redis_") && name.contains("admin") {
            names.push(name);
        }
        ignored = false;
    }
    names
}

#[test]
fn ignored_redis_job_admin_tests_are_named_in_ci() {
    let root = workspace_root();
    let source = std::fs::read_to_string(root.join("crates/autumn-web/src/job/tests.rs"))
        .expect("read job/tests.rs");
    let ci = std::fs::read_to_string(root.join(SWEEP)).expect("read the Docker sweep");

    for filter in CI_FILTERS {
        assert!(
            ci.contains(filter),
            "{SWEEP} no longer passes the `{filter}` libtest filter"
        );
    }

    let tests = ignored_redis_job_admin_tests(&source);
    assert!(
        tests.len() >= 5,
        "expected the job-admin Redis Docker tests — did job/tests.rs change shape? found {tests:?}"
    );

    let uncovered: Vec<&String> = tests
        .iter()
        .filter(|name| {
            !CI_FILTERS
                .iter()
                .any(|filter| name.starts_with(filter.trim_start_matches("job::tests::")))
        })
        .collect();
    assert!(
        uncovered.is_empty(),
        "these ignored job-admin Redis tests match no filter of {SWEEP}, so they run nowhere: \
         {uncovered:?}. Rename them back under a covered prefix, or add a filter there."
    );
}

/// Issue #3055: the dead-letter limit Docker tests are `--lib` tests too.
#[test]
fn ignored_redis_dead_letter_limit_tests_are_named_in_ci() {
    const FILTER: &str = "job::tests::redis_dead_letter_limit_";
    let root = workspace_root();
    // A Windows checkout can have CRLF line ends.
    let source = std::fs::read_to_string(root.join("crates/autumn-web/src/job/tests.rs"))
        .expect("read job/tests.rs")
        .replace("\r\n", "\n");
    let ci = std::fs::read_to_string(root.join(SWEEP)).expect("read the Docker sweep");

    assert!(
        ci.contains(FILTER),
        "{SWEEP} no longer passes the `{FILTER}` libtest filter"
    );
    let marker =
        "#[ignore = \"requires Docker (testcontainers)\"]\nasync fn redis_dead_letter_limit_";
    assert!(
        source.matches(marker).count() >= 4,
        "expected 4 ignored `redis_dead_letter_limit_` Docker tests in job/tests.rs"
    );
}

/// Issue #3051: the claim-renewal Docker test is a `--lib` test too.
#[test]
fn ignored_redis_claim_renewal_tests_are_named_in_ci() {
    const FILTER: &str = "job::tests::redis_claim_renewal_";
    let root = workspace_root();
    // A Windows checkout can have CRLF line ends.
    let source = std::fs::read_to_string(root.join("crates/autumn-web/src/job/tests.rs"))
        .expect("read job/tests.rs")
        .replace("\r\n", "\n");
    let ci = std::fs::read_to_string(root.join(SWEEP)).expect("read the Docker sweep");

    assert!(
        ci.contains(FILTER),
        "{SWEEP} no longer passes the `{FILTER}` libtest filter"
    );
    let marker = "#[ignore = \"requires Docker (testcontainers)\"]\nasync fn redis_claim_renewal_";
    assert!(
        source.matches(marker).count() >= 1,
        "expected an ignored `redis_claim_renewal_` Docker test in job/tests.rs"
    );
}
