//! Pins the exit codes and stderr of `autumn setup`, `sbom`, `aeo dns`,
//! `schema-org show`, `edge bundle` and `i18n check` when they fail.
//!
//! These commands return their failure to one exit point in `main`. The
//! tests run the real binary in an empty directory, so they hold the code
//! and the message a user sees.

use std::path::Path;
use std::process::{Command, Output};

fn autumn_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_autumn"))
        .args(args)
        .current_dir(dir)
        .env_remove("AUTUMN_ENV")
        .env_remove("AUTUMN_PROFILE")
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run autumn")
}

fn autumn(args: &[&str]) -> (tempfile::TempDir, Output) {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn_in(dir.path(), args);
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

fn assert_fails(output: &Output, code: i32, needle: &str) {
    assert_eq!(output.status.code(), Some(code), "{}", describe(output));
    assert!(stderr(output).contains(needle), "{}", describe(output));
}

#[test]
fn setup_outside_a_project_exits_1() {
    let (_dir, output) = autumn(&["setup"]);
    assert_fails(&output, 1, "Failed to read cargo metadata");
}

#[test]
fn sbom_outside_a_project_exits_1() {
    let (_dir, output) = autumn(&["sbom"]);
    assert_fails(&output, 1, "Error: cargo metadata failed: ");
}

#[test]
fn aeo_dns_without_a_base_url_exits_1() {
    let (_dir, output) = autumn(&["aeo", "dns"]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert_eq!(
        stderr(&output),
        "error: no base URL: pass --base-url or set [seo] base_url in autumn.toml\n",
        "{}",
        describe(&output)
    );
}

#[test]
fn aeo_dns_prints_the_zone_and_exits_0() {
    let (_dir, output) = autumn(&["aeo", "dns", "--base-url", "https://example.com"]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert!(!output.stdout.is_empty(), "{}", describe(&output));
}

#[test]
fn schema_org_show_of_an_unknown_type_exits_1() {
    let (_dir, output) = autumn(&["schema-org", "show", "NoSuchType"]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).starts_with("error: `NoSuchType` is not a schema.org type this CLI knows."),
        "{}",
        describe(&output)
    );
}

#[test]
fn schema_org_show_of_a_known_type_exits_0() {
    let (_dir, output) = autumn(&["schema-org", "show", "Article"]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
}

#[test]
fn edge_bundle_without_a_capsule_exits_1() {
    let (_dir, output) = autumn(&["edge", "bundle"]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).ends_with("  Run `autumn build` first, or give the path with --capsule.\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn i18n_check_with_a_missing_default_locale_exits_1() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[i18n]\ndefault_locale = \"en\"\n",
    )
    .expect("write autumn.toml");
    let output = autumn_in(dir.path(), &["i18n", "check"]);
    assert_fails(
        &output,
        1,
        "autumn i18n check: failed to load i18n bundle: ",
    );
}

#[test]
fn i18n_check_with_nothing_to_check_exits_0() {
    let (_dir, output) = autumn(&["i18n", "check"]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
}
