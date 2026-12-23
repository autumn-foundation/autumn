//! The Bolt and Ledger profile gates must stay wired into CI.
//!
//! `docs/perf/README.md` promises that a new workload or query fails CI until
//! it has a profile. The promise holds only while ci.yml runs both gates and
//! the Docker sweep builds with `ledger-capture`. A sweep without the
//! feature writes no capture, and the ledger gate then has nothing to check.

use super::pg_relative_delay_ci_coverage::workspace_root;

fn ci() -> String {
    std::fs::read_to_string(workspace_root().join(".github/workflows/ci.yml"))
        .expect("read ci.yml")
        .replace("\r\n", "\n")
}

/// The `lint-shard` jobs run the `lint` lane, one shard each; the Bolt gate
/// is a step of that lane in `xtask/src/lanes.rs`. xtask's own tests prove the
/// shard matrix names every shard.
#[test]
fn bolt_gate_runs_in_ci() {
    assert!(
        ci().lines()
            .any(|l| l.trim_start() == "run: cargo xtask ci lint --shard ${{ matrix.shard }}"),
        "ci.yml's `lint-shard` job must run `cargo xtask ci lint --shard ${{{{ matrix.shard }}}}`"
    );
    let lanes = std::fs::read_to_string(workspace_root().join("xtask/src/lanes.rs"))
        .expect("read xtask/src/lanes.rs");
    let lint = lanes
        .split("pub fn lint() -> Lane")
        .nth(1)
        .and_then(|rest| rest.split("pub fn pre_push() -> Lane").next())
        .expect("xtask/src/lanes.rs defines the lint lane before the pre-push lane");
    let lint: String = lint.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        lint.contains("\"check-perf-profiles.py\",&[\"bolt\"]"),
        "the xtask `lint` lane must run `scripts/check-perf-profiles.py bolt`"
    );
}

#[test]
fn docker_sweep_builds_with_ledger_capture_and_gates_it() {
    let ci = ci();
    let runs = std::fs::read_to_string(workspace_root().join("xtask/src/docker_sweep.rs"))
        .expect("read xtask/src/docker_sweep.rs");
    let sweep = runs
        .lines()
        .find(|l| {
            l.contains("--test integration_tests -- --ignored")
                && l.contains("cargo test -p autumn-web")
        })
        .expect("xtask/src/docker_sweep.rs has the integration_tests Docker sweep");
    assert!(
        sweep.contains("ledger-capture"),
        "the Docker sweep must build with `ledger-capture`: {sweep}"
    );
    assert!(
        ci.contains("run: cargo xtask docker-sweep"),
        "the Docker step must run `cargo xtask docker-sweep`"
    );
    assert!(
        ci.contains("AUTUMN_LEDGER_CAPTURE_DIR: ${{ runner.temp }}/ledger-capture"),
        "the Docker step must set AUTUMN_LEDGER_CAPTURE_DIR"
    );
    // Most testcontainers run Postgres 11, which cannot `EXPLAIN (GENERIC_PLAN)`.
    // Without a plan server their statements get no plan.
    // `cargo xtask runner ledger-plan-server` and `cargo xtask ledger-gate`
    // run these steps: xtask/src/host.rs and xtask/src/docker_sweep.rs.
    let host = std::fs::read_to_string(workspace_root().join("xtask/src/host.rs"))
        .expect("read xtask/src/host.rs");
    assert!(
        ci.contains("AUTUMN_LEDGER_PLAN_URL: postgres://postgres@127.0.0.1:15432/postgres")
            && ci.contains("run: cargo xtask runner ledger-plan-server")
            && host.contains(r#"pub const LEDGER_PLAN: &str = "ledger-plan";"#)
            && host.contains(r#""-p", "15432:5432""#),
        "the Docker job must start the Ledger plan server and point the capture at it"
    );
    assert!(
        ci.contains("run: cargo xtask ledger-gate")
            && runs.contains(r#".args(["scripts/check-perf-profiles.py", "ledger"])"#)
            && runs.contains(r#".join("ledger-capture")"#),
        "ci.yml must run the ledger gate on the sweep's capture"
    );
}

#[test]
fn every_bench_has_a_manifest_entry() {
    // The CI gate uses `cargo metadata`. This is the cheap local mirror: every
    // `crates/autumn-web/benches/*.rs` file must appear in the manifest.
    let root = workspace_root();
    let manifest = std::fs::read_to_string(root.join("docs/perf/bolt/workloads.toml"))
        .expect("read docs/perf/bolt/workloads.toml");
    for entry in std::fs::read_dir(root.join("crates/autumn-web/benches"))
        .expect("read crates/autumn-web/benches")
    {
        let path = entry.expect("dir entry").path();
        if path.extension().is_some_and(|e| e == "rs") {
            let bench = path
                .file_stem()
                .and_then(|s| s.to_str())
                .expect("utf-8 name");
            assert!(
                manifest.contains(&format!("bench = \"{bench}\"")),
                "crates/autumn-web/benches/{bench}.rs has no entry in docs/perf/bolt/workloads.toml"
            );
        }
    }
}

/// Statements that run only under `sqlite` never reach the Docker sweep. The
/// `ledger-sqlite` lane captures the `SQLite` suites and gates them.
#[test]
fn sqlite_suites_are_captured_and_gated() {
    let ci = ci();
    assert!(
        ci.lines().any(|l| l.trim() == "ledger-sqlite,"),
        "the `test-features` matrix must list the `ledger-sqlite` lane"
    );
    assert!(
        ci.lines()
            .any(|l| l.trim() == "run: scripts/ledger-profile-sqlite.sh --check"),
        "the `ledger-sqlite` lane must run `scripts/ledger-profile-sqlite.sh --check`"
    );
    let script = std::fs::read_to_string(workspace_root().join("scripts/ledger-profile-sqlite.sh"))
        .expect("read scripts/ledger-profile-sqlite.sh");
    assert!(
        script.contains("features=\"sqlite,test-support,storage,ledger-capture\""),
        "the SQLite capture must build with `sqlite` and `ledger-capture`"
    );
    assert!(
        script.contains("python3 scripts/check-perf-profiles.py ledger \"$capture\""),
        "the SQLite capture must run the ledger gate"
    );
}

/// The `SQLite` plan reader has fixed cases. The lint lane runs them.
#[test]
fn ledger_catalog_self_test_runs_in_ci() {
    let lanes = std::fs::read_to_string(workspace_root().join("xtask/src/lanes.rs"))
        .expect("read xtask/src/lanes.rs");
    let lanes: String = lanes.chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        lanes.contains("\"perf/ledger_catalog.py\",&[\"self-test\"]"),
        "the xtask `lint` lane must run `scripts/perf/ledger_catalog.py self-test`"
    );
}
