//! Pins the exit codes and stderr of `autumn seed`, `autumn capsule test` and
//! `autumn capsule verify`.
//!
//! Each command returns its result to one exit point in `main`. The tests
//! drive the real binary, so they hold the code and the message a user sees,
//! whatever path the result takes inside the CLI.

use std::path::Path;
use std::process::{Command, Output};

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n")
}

fn describe(output: &Output) -> String {
    format!(
        "exit={:?}\nstdout: {}\nstderr: {}",
        output.status.code(),
        stdout(output),
        stderr(output),
    )
}

fn assert_exit(output: &Output, code: i32, needle: &str) {
    assert_eq!(output.status.code(), Some(code), "{}", describe(output));
    assert!(stderr(output).contains(needle), "{}", describe(output));
}

/// Run `autumn <args>` in `dir`, with cargo kept inside `home`.
fn autumn(dir: &Path, home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_autumn"))
        .args(args)
        .current_dir(dir)
        // An empty `CARGO_HOME` stops a user config from changing the build.
        .env("CARGO_HOME", home.join("cargo-home"))
        .env("CARGO_TARGET_DIR", home.join("target"))
        .env_remove("CARGO_BUILD_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET")
        .env_remove("DATABASE_URL")
        .env_remove("AUTUMN_DATABASE__URL")
        .env_remove("AUTUMN_DATABASE__PRIMARY_URL")
        .env_remove("AUTUMN_SEED_COUNT")
        .env_remove("AUTUMN_SEED_MODEL")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run autumn")
}

// ── autumn seed ──────────────────────────────────────────────────────

/// A project in `root/app` whose seed binary exits with `code`.
fn seed_project(root: &Path, code: i32) -> std::path::PathBuf {
    let app = root.join("app");
    std::fs::create_dir_all(app.join("src/bin")).expect("mkdir src/bin");
    std::fs::write(
        app.join("Cargo.toml"),
        "[package]\nname = \"exit_contract_seed_fixture\"\nversion = \"0.0.0\"\n\
         edition = \"2021\"\n\n[workspace]\n",
    )
    .expect("write Cargo.toml");
    std::fs::write(app.join("src/main.rs"), "fn main() {}\n").expect("write main.rs");
    std::fs::write(
        app.join("src/bin/seed.rs"),
        format!("fn main() {{ std::process::exit({code}); }}\n"),
    )
    .expect("write seed.rs");
    app
}

#[test]
fn seed_refuses_fake_rows_in_production_with_exit_1() {
    let root = tempfile::tempdir().expect("tempdir");
    let app = seed_project(root.path(), 0);
    let output = autumn(
        &app,
        root.path(),
        &[
            "seed",
            "--profile",
            "prod",
            "--count",
            "2",
            "--model",
            "Post",
        ],
    );
    assert_exit(
        &output,
        1,
        "\u{2717} production profile detected; generating faked rows in production \
         requires explicit confirmation\n  Re-run with --yes-i-mean-prod to proceed.\n",
    );
}

#[test]
fn seed_exits_1_without_a_seed_binary() {
    let root = tempfile::tempdir().expect("tempdir");
    let output = autumn(root.path(), root.path(), &["seed"]);
    assert_exit(
        &output,
        1,
        "\u{2717} no seed binary found; create `src/bin/seed.rs`\nSee: \
         https://autumn.rs/guide/seeding\n",
    );
}

#[test]
fn seed_exits_1_when_the_seed_binary_fails() {
    let root = tempfile::tempdir().expect("tempdir");
    let app = seed_project(root.path(), 3);
    let output = autumn(&app, root.path(), &["seed"]);
    assert_exit(
        &output,
        1,
        "\n\u{2717} Seed binary exited with a non-zero status.\n",
    );
}

#[test]
fn seed_exits_0_when_the_seed_binary_succeeds() {
    let root = tempfile::tempdir().expect("tempdir");
    let app = seed_project(root.path(), 0);
    let output = autumn(
        &app,
        root.path(),
        &["seed", "--count", "2", "--model", "Post"],
    );
    assert_exit(&output, 0, "\n\u{2713} Seed completed successfully.\n");
}

// ── autumn capsule ───────────────────────────────────────────────────

fn capsule_json(id: &str, truncated: bool) -> String {
    serde_json::json!({
        "format_version": autumn_web::capsule::CAPSULE_FORMAT_VERSION,
        "id": id,
        "captured_at": "2026-08-27T10:00:00Z",
        "autumn_version": "0.7.0",
        "app": {"name": "shop", "profile": "prod", "debug_assertions": true},
        "request": {
            "method": "GET",
            "uri": "/orders",
            "route": "/orders",
            "http_version": "HTTP/1.1",
            "headers": [["authorization", "[FILTERED]"]],
            "body": "absent",
            "redacted_keys": ["header:authorization"],
        },
        "outcome": {"status": {"code": 500, "message": "boom"}},
        "truncated": truncated,
    })
    .to_string()
}

#[test]
fn capsule_test_refuses_a_missing_capsule_with_exit_2() {
    let root = tempfile::tempdir().expect("tempdir");
    let output = autumn(root.path(), root.path(), &["capsule", "test", "nope.json"]);
    assert_exit(
        &output,
        2,
        "autumn capsule test: could not read nope.json: ",
    );
}

#[test]
fn capsule_verify_refuses_a_missing_corpus_with_exit_2() {
    let root = tempfile::tempdir().expect("tempdir");
    let output = autumn(root.path(), root.path(), &["capsule", "verify"]);
    assert_exit(&output, 2, "autumn capsule verify: ");
}

#[test]
fn capsule_verify_exits_1_on_an_unusable_capsule() {
    let root = tempfile::tempdir().expect("tempdir");
    let corpus = root.path().join("tests/capsules");
    std::fs::create_dir_all(&corpus).expect("mkdir corpus");
    std::fs::write(corpus.join("cut.json"), capsule_json("req-cut", true)).expect("write");
    let output = autumn(
        root.path(),
        root.path(),
        &["capsule", "verify", "--check-only"],
    );
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
}

#[test]
fn capsule_test_then_verify_runs_the_corpus_and_carries_the_cargo_code() {
    let root = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        root.path().join("capsule.json"),
        capsule_json("req-1", false),
    )
    .expect("write capsule");
    let output = autumn(
        root.path(),
        root.path(),
        &["capsule", "test", "capsule.json"],
    );
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));

    let output = autumn(
        root.path(),
        root.path(),
        &["capsule", "verify", "--check-only"],
    );
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));

    // No `Cargo.toml` here, so `cargo test capsule_` fails, and verify exits
    // with its code.
    let output = autumn(root.path(), root.path(), &["capsule", "verify"]);
    assert_eq!(output.status.code(), Some(101), "{}", describe(&output));
    assert!(
        !stdout(&output).contains("the corpus replays clean"),
        "{}",
        describe(&output)
    );
}
