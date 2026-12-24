//! Pins the exit codes and stderr of `autumn new`, `autumn new --starter`,
//! `autumn release init` and `autumn assets`.
//!
//! The commands return their result to one exit point in `main`. The tests
//! run the real binary in a temporary directory, with no network, so they
//! hold the code and the message a user sees.

use std::path::Path;
use std::process::{Command, Output};

fn autumn(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_autumn"))
        .args(args)
        .current_dir(dir)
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

fn assert_fails(output: &Output, tail: &str) {
    assert_eq!(output.status.code(), Some(1), "{}", describe(output));
    assert!(stderr(output).ends_with(tail), "{}", describe(output));
}

fn assert_fails_with(output: &Output, prefix: &str) {
    assert_eq!(output.status.code(), Some(1), "{}", describe(output));
    assert!(stderr(output).contains(prefix), "{}", describe(output));
}

// ── autumn new ───────────────────────────────────────────────────────

#[test]
fn new_scaffolds_a_project_and_exits_0() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn(dir.path(), &["new", "fresh"]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert!(dir.path().join("fresh/Cargo.toml").is_file());
}

#[test]
fn new_refuses_a_directory_that_exists() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join("taken")).expect("mkdir");
    let output = autumn(dir.path(), &["new", "taken"]);
    assert_fails(&output, "Error: directory 'taken' already exists\n");
}

#[test]
fn new_with_a_starter_scaffolds_it_and_exits_0() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn(dir.path(), &["new", "shop", "--starter", "saas"]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert!(dir.path().join("shop/Cargo.toml").is_file());
}

#[test]
fn new_refuses_a_starter_it_cannot_read() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn(dir.path(), &["new", "s1", "--starter", "no-such-starter"]);
    assert_fails(
        &output,
        "Error: 'no-such-starter' is not a valid starter source \u{2014} expected a built-in \
         name, a local path, a full git URL, or an 'owner/repo' GitHub shorthand\n",
    );
}

// ── autumn release init ──────────────────────────────────────────────

#[test]
fn release_init_exits_1_without_a_cargo_toml() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn(dir.path(), &["release", "init"]);
    assert_fails_with(&output, "Error: failed to read Cargo.toml: ");
}

#[test]
fn release_init_writes_once_and_then_refuses_without_force() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("write Cargo.toml");

    let first = autumn(dir.path(), &["release", "init"]);
    assert_eq!(first.status.code(), Some(0), "{}", describe(&first));
    assert!(dir.path().join("Dockerfile").is_file());

    let second = autumn(dir.path(), &["release", "init"]);
    assert_fails(
        &second,
        "Error: 'Dockerfile' already exists \u{2014} run with --force to overwrite\n",
    );
}

// ── autumn assets ────────────────────────────────────────────────────

#[test]
fn assets_list_with_no_manifest_exits_0() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn(dir.path(), &["assets", "list"]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
        "No vendored assets. Run `autumn assets add <name>@<version>` to add one.\n"
    );
}

#[test]
fn assets_commands_exit_1_on_a_broken_manifest() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join("static")).expect("mkdir static");
    std::fs::write(dir.path().join("static/.autumn-assets.json"), "nope").expect("write");
    for (args, prefix) in [
        (
            &["assets", "list"][..],
            "Error loading manifest: manifest parse error: ",
        ),
        (&["assets", "verify"], "Error: manifest parse error: "),
        (&["assets", "update"], "Error: manifest parse error: "),
    ] {
        let output = autumn(dir.path(), args);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{args:?}\n{}",
            describe(&output)
        );
        assert!(
            stderr(&output).starts_with(prefix),
            "{args:?}\n{}",
            describe(&output)
        );
    }
}

#[test]
fn assets_add_refuses_a_bad_spec() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn(dir.path(), &["assets", "add", "bad spec"]);
    assert_fails(
        &output,
        "Error: bad spec `bad spec`: expected `<name>@<version>` (e.g. `htmx@2.0.4`)\n",
    );
}

#[test]
fn assets_update_refuses_an_unknown_package() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn(dir.path(), &["assets", "update", "nosuch"]);
    assert_fails_with(&output, "Error: unknown package `nosuch`");
}
