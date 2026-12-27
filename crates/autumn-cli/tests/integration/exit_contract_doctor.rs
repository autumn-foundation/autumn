//! Pins the exit code of `autumn doctor`: 0 unless a check fails, or warns
//! under `--strict`, and then 1 with nothing more on stderr. The report on
//! stdout is complete either way.

use std::path::Path;
use std::process::{Command, Output};

fn doctor(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_autumn"))
        .arg("doctor")
        .args(args)
        .current_dir(dir)
        .env_remove("AUTUMN_ENV")
        .env_remove("AUTUMN_PROFILE")
        .env_remove("DATABASE_URL")
        .env("AUTUMN_RUNTIME_DIR", dir.join(".runtime"))
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run autumn doctor")
}

fn describe(output: &Output) -> String {
    format!(
        "exit={:?}\nstdout: {}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    )
}

/// An empty directory. It has no `deny.toml`, so at least one check warns.
fn empty_dir() -> tempfile::TempDir {
    tempfile::tempdir().expect("tempdir")
}

#[test]
fn doctor_exits_1_only_when_a_check_fails() {
    // Whether a check fails depends on the machine (its toolchain, its
    // disk), so the code is checked against the report's own count.
    let dir = empty_dir();
    let output = doctor(dir.path(), &["--json"]);
    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("doctor --json prints one JSON document");
    let failed = report["summary"]["failed"].as_u64().expect("failed count");
    let expected = i32::from(failed > 0);
    assert_eq!(
        output.status.code(),
        Some(expected),
        "{}",
        describe(&output)
    );
    assert!(output.stderr.is_empty(), "{}", describe(&output));
}

#[test]
fn doctor_strict_exits_1_on_a_warning_after_the_full_report() {
    let dir = empty_dir();
    let output = doctor(dir.path(), &["--strict"]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(output.stderr.is_empty(), "{}", describe(&output));
    let stdout = String::from_utf8_lossy(&output.stdout);
    let summary = stdout.lines().last().unwrap_or_default();
    assert!(summary.contains("warn"), "{}", describe(&output));
}

#[test]
fn doctor_json_strict_exits_1_with_a_whole_json_report() {
    let dir = empty_dir();
    let output = doctor(dir.path(), &["--json", "--strict"]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(output.stderr.is_empty(), "{}", describe(&output));
    let report: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("doctor --json prints one JSON document");
    // No `deny.toml` always warns, so `--strict` fails here whatever else the
    // machine reports (a busy port, say, fails a check of its own).
    let warned = report["summary"]["warned"].as_u64().unwrap_or_default();
    assert!(warned > 0, "{}", describe(&output));
}
