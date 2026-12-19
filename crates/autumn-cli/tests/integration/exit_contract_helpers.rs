//! Pins the exit codes and stderr of the failures that the dispatcher's
//! helpers and `autumn generate` / `autumn destroy` report: argument checks,
//! a plan that cannot apply, and a deploy that fails.
//!
//! These failures return to one exit point in `main`. The tests drive the
//! real binary in an empty directory, so they hold the code and the message
//! a user sees, whatever path the failure takes inside the CLI.

use std::process::{Command, Output};

fn autumn(args: &[&str]) -> (tempfile::TempDir, Output) {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = Command::new(env!("CARGO_BIN_EXE_autumn"))
        .args(args)
        .current_dir(dir.path())
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run autumn");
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

const NOT_A_PROJECT: &str =
    "Error: not inside an Autumn project (no Cargo.toml found in current directory)\n";

#[test]
fn plugin_check_with_an_unknown_format_exits_1() {
    assert_stderr(
        &["plugin-check", "--plugin-name", "x", "--format", "bogus"],
        1,
        "autumn plugin-check: unknown format 'bogus'; expected 'text' or 'json'\n",
    );
}

#[test]
fn plugin_check_with_a_malformed_sensitive_route_exits_1() {
    assert_stderr(
        &[
            "plugin-check",
            "--plugin-name",
            "x",
            "--sensitive-route",
            "nocolon",
        ],
        1,
        "autumn plugin-check: invalid --sensitive-route 'nocolon'; expected PATH:DESCRIPTION\n",
    );
}

#[test]
fn release_init_with_an_unknown_target_exits_1() {
    assert_stderr(
        &["release", "init", "--target", "bogus"],
        1,
        "autumn release init: unknown target 'bogus'; expected 'fly', 'docker-compose', \
         'azure-container-apps', 'aws-app-runner', 'aws-ecs', 'gcp-cloud-run', or 'kubernetes'\n",
    );
}

#[test]
fn deploy_maintenance_on_with_a_malformed_bypass_header_exits_1() {
    assert_stderr(
        &["deploy", "maintenance", "on", "--bypass-header", "bogus"],
        1,
        "autumn deploy maintenance on: invalid --bypass-header 'bogus'; expected NAME:VALUE \
         (e.g. X-Autumn-Maintenance-Bypass:my-token)\n",
    );
}

#[test]
fn a_failed_deploy_check_exits_1() {
    let (_dir, output) = autumn(&["deploy", "check"]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).contains("autumn deploy: "),
        "{}",
        describe(&output)
    );
}

#[test]
fn check_deprecations_outside_a_crate_exits_1() {
    let (_dir, output) = autumn(&["check", "deprecations"]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).ends_with("\u{2717} Compilation failed\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn generate_model_with_an_unknown_id_exits_1() {
    assert_stderr(
        &["generate", "model", "Foo", "name:String", "--id", "bogus"],
        1,
        "Error: unknown --id value 'bogus'; accepted values are: uuid, bigint\n",
    );
}

#[test]
fn generate_scaffold_with_a_missing_config_exits_1() {
    let (_dir, output) = autumn(&["generate", "scaffold", "Foo", "--config", "missing.toml"]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).starts_with("Error: missing.toml: "),
        "{}",
        describe(&output)
    );
}

#[test]
fn generate_and_destroy_outside_a_project_exit_1() {
    for args in [
        &["generate", "model", "Foo", "name:String"][..],
        &["destroy", "model", "Foo", "name:String"],
        &["generate", "tauri"],
        &["generate", "tauri-mobile"],
        &["generate", "plugin", "Foo"],
        &["generate", "migration", "add_foo"],
        &["generate", "ui", "Foo"],
        &["generate", "task", "Foo"],
        &["generate", "job", "Foo"],
        &["generate", "mailer", "Foo"],
        &["generate", "policy", "Foo"],
        &["destroy", "policy", "Foo"],
        &["generate", "teams"],
        &["generate", "channel", "Foo"],
        &["generate", "notifications"],
        &["generate", "auth", "User"],
        &["generate", "admin", "Foo"],
        &["generate", "inbound-mail", "Foo"],
        &["generate", "webhook", "generic", "Foo"],
        &["generate", "system-test", "Foo"],
        &["generate", "pwa"],
        &["generate", "wizard", "Foo"],
        &["generate", "controller", "pages", "home"],
        &["generate", "scaffold", "Foo", "name:String"],
        &["destroy", "scaffold", "Foo", "name:String"],
    ] {
        assert_stderr(args, 1, NOT_A_PROJECT);
    }
}

/// Runs `autumn` in `dir`.
fn autumn_in(dir: &std::path::Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_autumn"))
        .args(args)
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run autumn")
}

/// A directory that `autumn generate` takes for a project.
fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"proj\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [dependencies]\nautumn-web = \"0.1\"\n",
    )
    .expect("write Cargo.toml");
    std::fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").expect("write main.rs");
    dir
}

#[test]
fn a_dry_run_generate_in_a_project_exits_0() {
    let dir = project();
    for args in [
        &["generate", "task", "Foo", "--dry-run"][..],
        &["generate", "job", "Foo", "--dry-run"],
        &["generate", "mailer", "Foo", "--dry-run"],
        &["generate", "migration", "add_foo", "--dry-run"],
    ] {
        let output = autumn_in(dir.path(), args);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{args:?}: {}",
            describe(&output)
        );
    }
}

#[test]
fn a_malformed_generate_config_exits_1() {
    let dir = project();
    std::fs::write(
        dir.path().join("autumn.generate.toml"),
        "not = [valid toml\n",
    )
    .expect("write autumn.generate.toml");
    let output = autumn_in(dir.path(), &["generate", "model", "Foo", "name:String"]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).starts_with("Error reading autumn.generate.toml: "),
        "{}",
        describe(&output)
    );
    let output = autumn_in(dir.path(), &["generate", "scaffold", "Foo", "name:String"]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).starts_with("Error: "),
        "{}",
        describe(&output)
    );
}

#[test]
fn release_init_in_a_project_exits_0() {
    let dir = project();
    let output = autumn_in(dir.path(), &["release", "init"]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
}

#[test]
fn new_without_plugins_exits_0() {
    let (_dir, output) = autumn(&["new", "demo"]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
}

#[test]
fn deploy_maintenance_with_a_valid_bypass_header_reaches_the_deploy() {
    let dir = project();
    let output = autumn_in(
        dir.path(),
        &[
            "deploy",
            "maintenance",
            "on",
            "--bypass-header",
            "X-Bypass:abc",
        ],
    );
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).contains("autumn deploy: "),
        "{}",
        describe(&output)
    );
}

#[test]
fn new_from_a_local_starter_without_yes_exits_1() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("starter")).expect("mkdir starter");
    let output = autumn_in(dir.path(), &["new", "demo", "--starter", "./starter"]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).ends_with("re-run with --yes to proceed non-interactively\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn new_with_an_unknown_plugin_exits_1_before_writing() {
    let (dir, output) = autumn(&["new", "demo", "--with", "definitely-not-a-plugin-xyz"]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).starts_with("autumn new: unknown plugin `definitely-not-a-plugin-xyz`"),
        "{}",
        describe(&output)
    );
    assert!(!dir.path().join("demo").exists(), "no project is written");
}
