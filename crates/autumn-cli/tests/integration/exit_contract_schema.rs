//! Exit codes and messages of `autumn schema`, through the real binary.
//!
//! Every failure prints `error: <message>` on stderr and exits 1.

use std::path::Path;
use std::process::{Command, Output};

fn autumn(dir: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_autumn"));
    cmd.args(args).current_dir(dir).env("AUTUMN_ENV", "dev");
    for (key, _) in std::env::vars_os() {
        let key = key.to_string_lossy().into_owned();
        if key == "DATABASE_URL" || key.starts_with("AUTUMN_DATABASE") {
            cmd.env_remove(key);
        }
    }
    cmd.output().expect("failed to run autumn")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Asserts exit 1 and that stderr ends with `error: <message>`.
fn assert_fails_with(output: &Output, message: &str) {
    let stderr = stderr(output);
    assert_eq!(output.status.code(), Some(1), "stderr:\n{stderr}");
    assert!(
        stderr.ends_with(&format!("error: {message}\n")),
        "stderr:\n{stderr}"
    );
}

#[test]
fn exit_contract_schema_width_of_a_missing_directory() {
    let tmp = tempfile::tempdir().unwrap();
    assert_fails_with(
        &autumn(tmp.path(), &["schema", "width", "nope"]),
        "nope is not a directory",
    );
}

#[test]
fn exit_contract_schema_width_over_the_cap() {
    let tmp = tempfile::tempdir().unwrap();
    let migration = tmp
        .path()
        .join("app/migrations/2026-01-01-000000_create_wide");
    std::fs::create_dir_all(&migration).unwrap();
    let columns: Vec<String> = (0..40).map(|i| format!("  c{i} INTEGER")).collect();
    std::fs::write(
        migration.join("up.sql"),
        format!("CREATE TABLE wide (\n{}\n);\n", columns.join(",\n")),
    )
    .unwrap();
    let output = autumn(tmp.path(), &["schema", "width", "app"]);
    let stderr = stderr(&output);
    assert_eq!(output.status.code(), Some(1), "stderr:\n{stderr}");
    assert!(
        stderr.starts_with("error: Diesel table width: findings over the 32-column cap\n"),
        "stderr:\n{stderr}"
    );
    assert!(stderr.contains("wide"), "stderr:\n{stderr}");
}

#[test]
fn exit_contract_schema_parse_of_a_missing_file() {
    let tmp = tempfile::tempdir().unwrap();
    assert_fails_with(
        &autumn(tmp.path(), &["schema", "parse", "missing.rs"]),
        "failed to read missing.rs: expected a `.rs` model file or a directory of model files",
    );
}

#[test]
fn exit_contract_schema_migrate_outside_a_project() {
    let tmp = tempfile::tempdir().unwrap();
    assert_fails_with(
        &autumn(tmp.path(), &["schema", "migrate"]),
        "not inside an Autumn project (no Cargo.toml found in current directory)",
    );
}

#[test]
fn exit_contract_schema_snapshot_outside_a_project() {
    let tmp = tempfile::tempdir().unwrap();
    assert_fails_with(
        &autumn(tmp.path(), &["schema", "snapshot"]),
        "cannot auto-detect the database backend outside the project root — run from the \
         project root or pass --backend pg|sqlite",
    );
}

#[test]
fn exit_contract_schema_doctor_reports_then_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let output = autumn(tmp.path(), &["schema", "doctor"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.starts_with("Schema doctor:\n"), "stdout:\n{stdout}");
    assert_fails_with(
        &output,
        "schema doctor found 2 error check(s): project-root, snapshot-present",
    );
}
