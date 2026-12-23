//! Pins the exit codes and stderr of `autumn graph check-boundaries`,
//! `autumn slo generate`, `autumn schema-org audit` and `autumn serve`
//! where they fail before or after the report.
//!
//! The commands return their result to one exit point in `main`. The tests
//! run the real binary, so they hold the code and the message a user sees.

use std::path::Path;
use std::process::{Command, Output};

fn autumn(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_autumn"))
        .args(args)
        .current_dir(dir)
        .env_remove("AUTUMN_ENV")
        .env_remove("AUTUMN_PROFILE")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run autumn")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n")
}

fn describe(output: &Output) -> String {
    format!(
        "exit={:?}\nstdout: {}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        stderr(output),
    )
}

fn assert_exit(output: &Output, code: i32, needle: &str) {
    assert_eq!(output.status.code(), Some(code), "{}", describe(output));
    assert!(stderr(output).contains(needle), "{}", describe(output));
}

// ── autumn graph check-boundaries ────────────────────────────────────

const BOUNDARIES: &str = "[boundaries.core]\nowns = [\"contacts\"]\ncrates = [\"core\"]\n";

#[test]
fn check_boundaries_exits_1_without_a_config() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn(
        dir.path(),
        &["graph", "check-boundaries", "--graph", "graph.json"],
    );
    assert_exit(&output, 1, "\u{2717} ");
    assert!(
        stderr(&output).contains("boundaries.toml"),
        "{}",
        describe(&output)
    );
}

#[test]
fn check_boundaries_refuses_update_baseline_with_no_baseline() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("boundaries.toml"), BOUNDARIES).expect("write config");
    let output = autumn(
        dir.path(),
        &[
            "graph",
            "check-boundaries",
            "--graph",
            "graph.json",
            "--update-baseline",
        ],
    );
    assert_exit(
        &output,
        1,
        "\u{2717} --update-baseline needs --baseline PATH or `baseline` in boundaries.toml\n",
    );
}

#[test]
fn check_boundaries_exits_1_when_the_graph_cannot_be_read() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("boundaries.toml"), BOUNDARIES).expect("write config");
    let output = autumn(
        dir.path(),
        &["graph", "check-boundaries", "--graph", "missing.json"],
    );
    assert_exit(&output, 1, "\u{2717} ");
    assert!(
        stderr(&output).contains("missing.json"),
        "{}",
        describe(&output)
    );
}

// ── autumn slo generate ──────────────────────────────────────────────

#[test]
fn slo_generate_exits_1_on_a_config_it_cannot_load() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("autumn.toml"), "[server\n").expect("write toml");
    let output = autumn(dir.path(), &["slo", "generate"]);
    assert_exit(&output, 1, "Error: failed to load configuration: ");
}

#[test]
fn slo_generate_exits_1_with_no_slos() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("autumn.toml"), "[server]\nport = 3000\n").expect("write");
    let output = autumn(dir.path(), &["slo", "generate"]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).starts_with("Error: "),
        "{}",
        describe(&output)
    );
    assert!(
        stderr(&output).contains("no [[slo]] tables"),
        "{}",
        describe(&output)
    );
}

// ── autumn schema-org audit ──────────────────────────────────────────

const ARTICLE: &str = r#"<script type="application/ld+json">{"@context":"https://schema.org","@type":"Article","headline":"Hello","author":{"@type":"Person","name":"Ada"},"datePublished":"2026-01-01","image":"https://example.com/a.png"}</script>"#;

#[test]
fn schema_org_audit_exits_1_on_a_missing_target() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn(dir.path(), &["schema-org", "audit", "nope.html"]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert_eq!(
        stderr(&output),
        "error: nope.html: no such file, directory or http(s) URL\n"
    );
}

#[test]
fn schema_org_audit_exits_1_on_a_directory_with_no_html() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("site")).expect("mkdir");
    let output = autumn(dir.path(), &["schema-org", "audit", "site"]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert_eq!(
        stderr(&output),
        "error: site: no .html files under this directory\n"
    );
}

#[test]
fn schema_org_audit_exit_code_follows_the_report() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("good.html"), ARTICLE).expect("write good");
    std::fs::write(
        dir.path().join("bad.html"),
        r#"<script type="application/ld+json">{"@context":"https://schema.org","@type":"Article"}</script>"#,
    )
    .expect("write bad");

    let good = autumn(dir.path(), &["schema-org", "audit", "good.html"]);
    assert_eq!(good.status.code(), Some(0), "{}", describe(&good));

    // The bad page only has warnings, which fail under `--strict`.
    let bad = autumn(dir.path(), &["schema-org", "audit", "bad.html", "--strict"]);
    assert_eq!(bad.status.code(), Some(1), "{}", describe(&bad));
    assert!(stderr(&bad).is_empty(), "{}", describe(&bad));
}

// ── autumn serve ─────────────────────────────────────────────────────

/// Runs `autumn serve` with its runtime state in `dir`, so no test touches
/// the user's data directory.
fn serve(dir: &Path, args: &[&str]) -> Output {
    let mut full = vec!["serve"];
    full.extend_from_slice(args);
    Command::new(env!("CARGO_BIN_EXE_autumn"))
        .args(&full)
        .current_dir(dir)
        .env("AUTUMN_RUNTIME_DIR", dir.join("runtime"))
        .env_remove("AUTUMN_ENV")
        .env_remove("AUTUMN_PROFILE")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run autumn serve")
}

#[test]
fn serve_stop_with_nothing_running_exits_0() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = serve(dir.path(), &["stop"]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
        "autumn serve: not running\n"
    );
}

#[test]
fn serve_exits_1_when_the_build_fails() {
    // No `Cargo.toml`, so the build fails at once, in the foreground and as a
    // daemon.
    for args in [&[][..], &["--daemon"]] {
        let dir = tempfile::tempdir().expect("tempdir");
        let output = serve(dir.path(), args);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{args:?}\n{}",
            describe(&output)
        );
        assert!(
            stderr(&output).ends_with("\u{2717} Build failed. Fix the errors above and retry.\n"),
            "{args:?}\n{}",
            describe(&output)
        );
    }
}
