//! Pins the exit codes and stderr of `autumn build`.
//!
//! The command returns its failures to one exit point in `main`. The tests
//! drive the real binary against a small fixture app, so they hold the code
//! and the message a user sees, whatever path the failure takes inside the
//! CLI.

use std::path::PathBuf;
use std::process::{Command, Output};

/// The fixture binary. In the static render mode it exits with
/// `FIXTURE_RENDER_EXIT`, or 0 when that is not set.
const FIXTURE_MAIN: &str = r#"fn main() {
    if std::env::var("AUTUMN_BUILD_STATIC").as_deref() != Ok("1") {
        std::process::exit(9);
    }
    let code = std::env::var("FIXTURE_RENDER_EXIT").unwrap_or_default();
    std::process::exit(code.parse().unwrap_or(0));
}
"#;

/// A `main.rs` that does not compile.
const BROKEN_MAIN: &str = "fn main() { this is not rust }\n";

struct Fixture {
    root: tempfile::TempDir,
    app: PathBuf,
}

impl Fixture {
    fn new(main_rs: &str) -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let app = root.path().join("app");
        std::fs::create_dir_all(app.join("src")).expect("mkdir src");
        std::fs::write(
            app.join("Cargo.toml"),
            "[package]\nname = \"exit_contract_build_fixture\"\nversion = \"0.0.0\"\n\
             edition = \"2021\"\n\n[workspace]\n",
        )
        .expect("write Cargo.toml");
        std::fs::write(app.join("src/main.rs"), main_rs).expect("write main.rs");
        Self { root, app }
    }

    fn build(&self, extra: &[&str], render_exit: &str) -> Output {
        let mut args = vec!["build", "--debug"];
        args.extend_from_slice(extra);
        Command::new(env!("CARGO_BIN_EXE_autumn"))
            .args(&args)
            .current_dir(&self.app)
            // An empty `CARGO_HOME` stops a user config from adding a triple or
            // a target directory the binary lookup would not expect.
            .env("CARGO_HOME", self.root.path().join("cargo-home"))
            .env("CARGO_TARGET_DIR", self.app.join("target"))
            .env_remove("CARGO_BUILD_TARGET_DIR")
            .env_remove("CARGO_BUILD_TARGET")
            .env_remove("AUTUMN_BUILD_STATIC_ALLOW_EMPTY")
            .env("FIXTURE_RENDER_EXIT", render_exit)
            .output()
            .expect("run autumn")
    }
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

fn assert_fails(output: &Output, code: i32, tail: &str) {
    assert_eq!(output.status.code(), Some(code), "{}", describe(output));
    assert!(stderr(output).ends_with(tail), "{}", describe(output));
}

#[test]
fn a_build_that_renders_exits_0() {
    let fixture = Fixture::new(FIXTURE_MAIN);
    let output = fixture.build(&[], "0");
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert!(
        stderr(&output).ends_with("\n\u{1F342} Build complete!\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn a_failed_static_render_exits_1() {
    let fixture = Fixture::new(FIXTURE_MAIN);
    let output = fixture.build(&[], "3");
    assert_fails(&output, 1, "\n\u{2717} Static build failed\n");
}

#[test]
fn a_compile_error_exits_1() {
    let fixture = Fixture::new(BROKEN_MAIN);
    let output = fixture.build(&[], "0");
    assert_fails(&output, 1, "\u{2717} Compilation failed\n");
}

#[test]
fn an_unknown_bin_exits_1_before_the_compile() {
    let fixture = Fixture::new(FIXTURE_MAIN);
    let output = fixture.build(&["--bin", "nosuch"], "0");
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    let err = stderr(&output);
    let last = err.lines().last().unwrap_or_default();
    assert!(last.starts_with("\u{2717} "), "{}", describe(&output));
    assert!(last.contains("nosuch"), "{}", describe(&output));
    assert!(!err.contains("Compiling ("), "{}", describe(&output));
}

#[test]
fn edge_without_edge_routes_exits_1() {
    let fixture = Fixture::new(FIXTURE_MAIN);
    let output = fixture.build(&["--edge"], "0");
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    let last = stderr(&output)
        .lines()
        .last()
        .unwrap_or_default()
        .to_owned();
    assert!(last.starts_with("\u{2717} "), "{}", describe(&output));
    assert!(last.contains("#[edge]"), "{}", describe(&output));
}

#[test]
fn an_embed_build_with_a_compile_error_exits_1() {
    let fixture = Fixture::new(BROKEN_MAIN);
    let output = fixture.build(&["--embed"], "0");
    assert_fails(&output, 1, "\u{2717} Compilation failed\n");
}
