//! Shared helpers for the `flags` / `config` / `experiments` integration
//! tests (issue #1243). These prove the CLI talks to Postgres natively
//! instead of shelling out to `psql` — they run with `PATH` pointed at an
//! empty directory so a `Command::new("psql")` call would fail immediately.

#![allow(dead_code)]

use std::path::Path;
use std::process::Command;

use tempfile::TempDir;

/// A distinctive password so tests can assert it never leaks into output.
pub const SECRET_PW: &str = "s3cr3t_pw_do_not_leak";

pub const fn autumn_bin() -> &'static str {
    env!("CARGO_BIN_EXE_autumn")
}

/// A `PATH` with no directories on it, so `Command::new("psql")` fails with
/// "program not found" instead of accidentally finding the system psql.
/// This is the Windows-parity check available on this (Linux) CI host: the
/// old psql-shelling implementation cannot function under this PATH.
///
/// Returns the `TempDir` guard itself (not just its path) so the caller
/// keeps it alive only for as long as it's needed — dropping it cleans the
/// directory up normally, rather than leaking it via `TempDir::keep()`.
fn psql_free_path() -> TempDir {
    tempfile::tempdir().unwrap()
}

/// Run the autumn binary with `args` and env overrides, with `PATH` pointed
/// at a directory containing no binaries (in particular, no `psql`).
pub fn run_autumn(
    dir: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
) -> (String, String, Option<i32>) {
    let empty_path = psql_free_path();
    let output = Command::new(autumn_bin())
        .args(args)
        .current_dir(dir)
        .env("PATH", empty_path.path())
        .envs(envs.iter().copied())
        .output()
        .expect("failed to run autumn");
    // `empty_path` is dropped here, after the subprocess has already
    // exited, cleaning up the directory instead of leaking it.
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.code(),
    )
}

pub fn run_autumn_ok(dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> (String, String) {
    let (stdout, stderr, code) = run_autumn(dir, args, envs);
    assert_eq!(
        code,
        Some(0),
        "autumn {args:?} failed (exit={code:?})\nstdout: {stdout}\nstderr: {stderr}",
    );
    (stdout, stderr)
}

pub fn run_autumn_fail(dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> (String, String) {
    let (stdout, stderr, code) = run_autumn(dir, args, envs);
    assert_ne!(
        code,
        Some(0),
        "autumn {args:?} should have failed but exited 0\nstdout: {stdout}\nstderr: {stderr}",
    );
    (stdout, stderr)
}

/// Start a Postgres container with a distinctive password and return its
/// `host:port` alongside the container handle (keep it alive for the test's
/// duration).
pub async fn start_postgres() -> (
    testcontainers::ContainerAsync<testcontainers_modules::postgres::Postgres>,
    String,
    u16,
) {
    use testcontainers::runners::AsyncRunner as _;
    use testcontainers_modules::postgres::Postgres;

    let container = Postgres::default()
        .with_password(SECRET_PW)
        .start()
        .await
        .expect("failed to start Postgres testcontainer — is Docker running?");
    let host = container.get_host().await.unwrap().to_string();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    (container, host, port)
}

/// Apply one or more `up.sql` migration bodies against `url` using a native
/// `tokio_postgres` connection (test setup only — production code under test
/// must never shell out to psql, but test *fixtures* connecting directly are
/// fine and in fact mirror the very driver the CLI now uses).
pub async fn apply_sql(url: &str, statements: &[&str]) {
    let (client, connection) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .expect("failed to connect to test Postgres database");
    tokio::spawn(async move {
        if let Err(e) = connection.await {
            eprintln!("test fixture connection error: {e}");
        }
    });
    for sql in statements {
        client
            .batch_execute(sql)
            .await
            .unwrap_or_else(|e| panic!("failed to apply fixture SQL: {e}\nSQL: {sql}"));
    }
}

/// Query a single text column back out for assertions.
pub async fn query_one_text(
    url: &str,
    sql: &str,
    params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
) -> Option<String> {
    let (client, connection) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .expect("failed to connect to test Postgres database");
    tokio::spawn(async move {
        if let Err(e) = connection.await {
            eprintln!("test fixture connection error: {e}");
        }
    });
    let rows = client.query(sql, params).await.expect("query failed");
    rows.first().map(|r| r.get::<_, String>(0))
}

/// Run a single parameterized statement (unlike `apply_sql`'s
/// `batch_execute`, which only takes a bare SQL string with no bound
/// parameters — fine for fixed DDL, but the wrong tool for inserting
/// caller-supplied values, which must go through `$n` binding rather than
/// string interpolation).
pub async fn execute_params(
    url: &str,
    sql: &str,
    params: &[&(dyn tokio_postgres::types::ToSql + Sync)],
) {
    let (client, connection) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .expect("failed to connect to test Postgres database");
    tokio::spawn(async move {
        if let Err(e) = connection.await {
            eprintln!("test fixture connection error: {e}");
        }
    });
    client
        .execute(sql, params)
        .await
        .unwrap_or_else(|e| panic!("failed to execute fixture SQL: {e}\nSQL: {sql}"));
}

/// Build the Cargo project in `project` and return the path of its binary.
///
/// A test that boots a generated app starts this binary, not `cargo run`.
/// `cargo run` checks the build again, and the build script of a generated
/// app can make it compile the app crate again. That compile is not part of
/// the boot, and a slow compiler wrapper can use all of a readiness timeout.
///
/// # Panics
///
/// Panics when the build fails, or when the build gives not exactly one
/// binary.
pub fn build_app_binary(project: &Path) -> std::path::PathBuf {
    let output = Command::new("cargo")
        .args(["build", "--message-format=json-render-diagnostics"])
        .current_dir(project)
        .output()
        .expect("failed to run cargo build");
    assert!(
        output.status.success(),
        "cargo build failed:\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr),
    );
    let mut binaries = bin_executables(&String::from_utf8_lossy(&output.stdout));
    assert_eq!(
        binaries.len(),
        1,
        "the build must give exactly one binary: {binaries:?}"
    );
    binaries.remove(0)
}

/// The executables of the `bin` targets in the JSON messages of
/// `cargo build --message-format=json`. Build scripts and tests are not
/// `bin` targets, so they are not in the list.
pub fn bin_executables(messages: &str) -> Vec<std::path::PathBuf> {
    messages
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|message| message["reason"] == "compiler-artifact")
        .filter(|message| {
            message["target"]["kind"]
                .as_array()
                .is_some_and(|kinds| kinds.iter().any(|kind| kind == "bin"))
        })
        .filter_map(|message| message["executable"].as_str().map(std::path::PathBuf::from))
        .collect()
}
