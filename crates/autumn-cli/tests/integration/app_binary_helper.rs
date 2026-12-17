//! The helper that builds a generated app and finds its binary.
//!
//! The tests that boot a generated app start this binary, not `cargo run`.
//! Then the readiness timeout measures the boot alone, and no compile.

use std::process::Command;

use crate::common::{bin_executables, build_app_binary};

#[test]
fn bin_executables_keeps_only_bin_targets() {
    let messages = [
        r#"{"reason":"compiler-artifact","target":{"kind":["lib"]},"executable":null}"#,
        r#"{"reason":"compiler-artifact","target":{"kind":["custom-build"]},"executable":"/t/build/app-1/build-script-build"}"#,
        r#"{"reason":"build-script-executed","package_id":"app"}"#,
        r#"{"reason":"compiler-artifact","target":{"kind":["bin"]},"executable":"/t/debug/app"}"#,
        r#"{"reason":"build-finished","success":true}"#,
        "not json",
    ]
    .join("\n");
    assert_eq!(
        bin_executables(&messages),
        vec![std::path::PathBuf::from("/t/debug/app")]
    );
}

#[test]
fn bin_executables_is_empty_without_a_bin_target() {
    let messages = r#"{"reason":"compiler-artifact","target":{"kind":["lib"]},"executable":null}"#;
    assert!(bin_executables(messages).is_empty());
}

#[test]
fn build_app_binary_returns_a_binary_that_runs() {
    let dir = tempfile::tempdir().expect("temp dir");
    let project = dir.path();
    std::fs::write(
        project.join("Cargo.toml"),
        "[package]\nname = \"helper_fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n",
    )
    .expect("write Cargo.toml");
    std::fs::create_dir(project.join("src")).expect("create src");
    std::fs::write(
        project.join("src/main.rs"),
        "fn main() { println!(\"fixture ran\"); }\n",
    )
    .expect("write main.rs");

    let binary = build_app_binary(project);
    assert!(binary.is_file(), "{} must exist", binary.display());

    let output = Command::new(&binary).output().expect("run the binary");
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "fixture ran"
    );
}
