//! The app's `#[ignore]`d Docker tests must run in CI (issue #2454).
//!
//! `cargo test --workspace` compiles them but skips them.
//! The Docker sweep (`cargo xtask docker-sweep`) must run them with a bare
//! `--ignored`. Then a new test needs no edit to the sweep.

use std::path::Path;

fn read(relative: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(relative);
    // A Windows checkout may use CRLF line endings.
    std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("read {relative}: {e}"))
        .replace("\r\n", "\n")
}

/// The reddit-clone run of the sweep: its command, check and label.
fn sweep(runs: &str) -> Option<String> {
    let start = runs.find("cargo test -p reddit-clone --lib --tests")?;
    let begin = runs[..start].rfind("ran(").unwrap_or(start);
    let end = runs[start..].find("),")? + start;
    Some(runs[begin..end].to_owned())
}

#[test]
fn ci_runs_the_ignored_tests_of_this_app() {
    let ci = read(".github/workflows/ci.yml");
    assert!(
        ci.contains("run: cargo xtask docker-sweep"),
        "ci.yml must run `cargo xtask docker-sweep`"
    );
    let runs = read("xtask/src/docker_sweep.rs");
    let sweep =
        sweep(&runs).expect("the Docker sweep must run `cargo test -p reddit-clone --lib --tests`");

    // `ran(` is the pass-count check: a run that matches no test fails.
    for needle in [
        "ran(",
        "--ignored",
        "--test-threads=1",
        "reddit-clone Docker",
    ] {
        assert!(sweep.contains(needle), "sweep lacks `{needle}`:\n{sweep}");
    }
}

#[test]
fn the_app_has_ignored_tests_to_run() {
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let ignored = std::fs::read_dir(tests)
        .expect("read tests dir")
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "rs"))
        .filter(|entry| {
            std::fs::read_to_string(entry.path()).is_ok_and(|src| src.contains("#[ignore"))
        })
        .count();

    assert!(
        ignored >= 5,
        "expected the Docker tests in tests/ — did the layout change? found {ignored}"
    );
}
