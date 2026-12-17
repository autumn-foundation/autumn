//! Pins the exit codes and stderr of the failures `autumn`'s command
//! dispatcher reports itself: argument checks, unknown `--format` values, and
//! codes that a command returns and the dispatcher passes on.
//!
//! These failures return to one exit point in `main`. The tests drive the
//! real binary in an empty directory, so they hold the code and the message
//! a user sees, whatever path the failure takes inside the CLI.

use std::process::{Command, Output};

fn autumn(args: &[&str]) -> (tempfile::TempDir, Output) {
    autumn_with(args, &[])
}

fn autumn_with(args: &[&str], env: &[(&str, &str)]) -> (tempfile::TempDir, Output) {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut command = Command::new(env!("CARGO_BIN_EXE_autumn"));
    command
        .args(args)
        .current_dir(dir.path())
        .stdin(std::process::Stdio::null());
    for (key, value) in env {
        command.env(key, value);
    }
    let output = command.output().expect("run autumn");
    (dir, output)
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

fn assert_stderr(args: &[&str], code: i32, expected: &str) {
    let (_dir, output) = autumn(args);
    assert_eq!(
        output.status.code(),
        Some(code),
        "{args:?}: {}",
        describe(&output)
    );
    assert_eq!(stderr(&output), expected, "{args:?}: {}", describe(&output));
}

#[test]
fn new_without_a_name_exits_1() {
    assert_stderr(
        &["new"],
        1,
        "Error: a project name is required (e.g. `autumn new my-app`), unless \
         --list-starters is given\n",
    );
}

#[test]
fn new_with_a_starter_and_a_composition_flag_exits_1() {
    assert_stderr(
        &["new", "x", "--starter", "blog", "--with-seed"],
        1,
        "Error: --starter cannot be combined with --with-i18n, --with-seed, --daemon, \
         --bundled-pg, --api, or --ui (a starter brings its own composition)\n",
    );
}

#[test]
fn check_without_a_flag_exits_1() {
    assert_stderr(
        &["check"],
        1,
        "autumn check: specify at least one check flag (e.g. --a11y, --config) or a \
         subcommand (e.g. deprecations)\n",
    );
}

#[test]
fn check_config_outside_a_project_exits_1() {
    assert_stderr(
        &["check", "--config"],
        1,
        "Configuration check failed:\nautumn.toml not found\n",
    );
}

#[test]
fn an_unknown_format_exits_2() {
    for (args, expected) in [
        (
            &["i18n", "check", "--format", "bogus"][..],
            "autumn i18n check: unknown --format `bogus` (expected `text` or `json`)\n",
        ),
        (
            &["a11y", "verify", "--format", "bogus"][..],
            "autumn a11y verify: unknown --format `bogus` (expected `text` or `json`)\n",
        ),
        (
            &["lifecycle", "check", "--format", "bogus"][..],
            "autumn lifecycle check: unknown --format `bogus` (expected `text` or `json`)\n",
        ),
        (
            &["lifecycle", "diagram", "--format", "bogus"][..],
            "autumn lifecycle diagram: unknown --format `bogus` (expected `mermaid` or `dot`)\n",
        ),
    ] {
        assert_stderr(args, 2, expected);
    }
}

#[test]
fn plugin_inspect_with_an_unknown_format_exits_1() {
    assert_stderr(
        &["plugin", "inspect", "nope", "--format", "bogus"],
        1,
        "autumn plugin inspect: unknown format 'bogus'; expected 'text' or 'json'\n",
    );
}

#[test]
fn maintenance_on_with_a_bad_bypass_header_exits_1() {
    assert_stderr(
        &["maintenance", "on", "--bypass-header", "bogus"],
        1,
        "autumn maintenance on: invalid --bypass-header 'bogus'; expected NAME:VALUE (e.g. \
         X-Autumn-Maintenance-Bypass:my-token)\n",
    );
}

// `false` is a Unix utility. A Windows install without Unix tools has none.
#[cfg(unix)]
#[test]
fn credentials_edit_with_a_failing_editor_exits_1() {
    let (_dir, output) = autumn_with(
        &["credentials", "edit"],
        &[("VISUAL", "false"), ("EDITOR", "false")],
    );
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).ends_with(
            "autumn credentials edit: credentials I/O error: editor exited with non-zero \
             status\n"
        ),
        "{}",
        describe(&output)
    );
}

/// A command that returns a code has it passed on, and a zero is a success.
#[test]
fn a_returned_code_is_the_exit_code() {
    for sub in ["check", "diagram"] {
        let (_dir, output) = autumn(&["lifecycle", sub, "/nope/x"]);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{sub}: {}",
            describe(&output)
        );
        assert!(
            stderr(&output).starts_with("error: cannot read scan path '/nope/x': "),
            "{sub}: {}",
            describe(&output)
        );
    }
    let (_dir, output) = autumn(&["lifecycle", "check"]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    let (_dir, output) = autumn(&["plugin", "inspect", "nope"]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).contains("\u{2717} sandboxed plugin artifact I/O failure at nope: "),
        "{}",
        describe(&output)
    );
}

#[test]
fn new_daemon_with_a_plugin_exits_1() {
    assert_stderr(
        &["new", "x", "--daemon", "--with", "foo"],
        1,
        "Error: incompatible options: --daemon scaffolds a database-free app, so --with is \
         not supported. Plugins enable the database features again. Use --bundled-pg for a \
         daemon with a managed Postgres, or remove --with\n",
    );
}

#[test]
fn slo_replay_without_slos_exits_1() {
    assert_stderr(
        &["slo", "replay", "--log", "missing.log"],
        1,
        "Error: autumn.toml declares no [[slo]] table; see docs/guide/slo.md\n",
    );
}

#[test]
fn routes_posture_digest_of_a_missing_manifest_exits_2() {
    let (_dir, output) = autumn(&["routes", "posture", "digest", "--manifest", "missing.json"]);
    assert_eq!(output.status.code(), Some(2), "{}", describe(&output));
    assert!(
        stderr(&output).starts_with("\u{2717} cannot read missing.json: "),
        "{}",
        describe(&output)
    );
}

#[test]
fn check_a11y_with_violations_exits_1() {
    let (_dir, output) = autumn(&[
        "check",
        "--a11y",
        "--html",
        "<html><body><img src=\"x.png\"></body></html>",
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
}

#[test]
fn serve_status_of_a_stopped_app_exits_3() {
    let (_dir, output) = autumn(&["serve", "status"]);
    assert_eq!(output.status.code(), Some(3), "{}", describe(&output));
}

/// `autumn check patch` exits 0 on a clean tree, 1 on a problem and 2 on a
/// path that does not exist.
#[test]
fn check_patch_exit_codes() {
    let (_dir, output) = autumn(&["check", "patch"]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));

    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("api.rs"),
        "#[derive(Deserialize)] struct Edit { title: Patch<String> }",
    )
    .expect("write");
    let path = dir.path().to_str().expect("utf-8 path");
    let (_cwd, output) = autumn(&["check", "patch", path]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .contains("api.rs:1: Edit.title: no `#[serde(default)]`"),
        "{}",
        describe(&output)
    );

    assert_stderr(
        &["check", "patch", "missing"],
        2,
        "autumn check patch: `missing` does not exist\n",
    );
}
