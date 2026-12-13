//! `autumn-csrf.js` under `node --test` (`tests/js/csrf.test.mjs`).
//!
//! Needs `node` on `PATH`, or `NODE` naming it. Without one the test is
//! skipped locally and fails in CI, where `CI` is set.

use std::path::Path;
use std::process::Command;

fn node() -> Option<String> {
    let binary = std::env::var("NODE").unwrap_or_else(|_| "node".to_owned());
    let found = Command::new(&binary)
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success());
    if found {
        return Some(binary);
    }
    assert!(
        std::env::var_os("CI").is_none(),
        "`{binary}` was not found: the autumn-csrf.js suite needs Node in CI"
    );
    eprintln!("skipping: `{binary}` is not on PATH (set NODE to run the autumn-csrf.js suite)");
    None
}

#[test]
fn the_csrf_script_suite_passes() {
    let Some(node) = node() else {
        return;
    };
    let suite = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("js")
        .join("csrf.test.mjs");
    // TAP, so the pass count below reads the same on every Node release.
    let output = Command::new(node)
        .arg("--test")
        .arg("--test-reporter=tap")
        .arg(suite)
        .output()
        .expect("run node --test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "the autumn-csrf.js suite failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // A path mistake that runs nothing must not read as a pass.
    assert!(
        stdout.lines().any(|line| {
            let line = line.trim_start();
            line.starts_with("# pass ") && !line.trim_end().ends_with(" 0")
        }),
        "the autumn-csrf.js suite ran no tests:\n{stdout}"
    );
}
