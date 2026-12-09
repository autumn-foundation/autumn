//! Pins the exit codes and stderr of `autumn task` and `autumn routes`, and of
//! the shared build step they run first.
//!
//! These commands return their failures to one exit point in `main`. The
//! tests drive the real binary against a small fixture app, so they hold the
//! code and the message a user sees, whatever path the failure takes inside
//! the CLI.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The fixture binary. `FIXTURE_MODE` selects what it does:
/// `exit:<n>` exits with `n`, `junk` prints a line that is not JSON, anything
/// else exits 0 with no output.
const FIXTURE_MAIN: &str = r#"fn main() {
    let mode = std::env::var("FIXTURE_MODE").unwrap_or_default();
    if let Some(code) = mode.strip_prefix("exit:") {
        std::process::exit(code.parse().unwrap());
    }
    if mode == "junk" {
        println!("not json");
    }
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
            "[package]\nname = \"exit_contract_fixture\"\nversion = \"0.0.0\"\n\
             edition = \"2021\"\n\n[workspace]\n",
        )
        .expect("write Cargo.toml");
        std::fs::write(app.join("src/main.rs"), main_rs).expect("write main.rs");
        Self { root, app }
    }

    fn autumn(&self, args: &[&str], mode: &str) -> Output {
        autumn_in(&self.app, self.root.path(), args, mode)
    }
}

fn autumn_in(app: &Path, root: &Path, args: &[&str], mode: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_autumn"))
        .args(args)
        .current_dir(app)
        // An empty `CARGO_HOME` stops a user config from adding a triple or a
        // target directory the binary lookup would not expect.
        .env("CARGO_HOME", root.join("cargo-home"))
        .env("CARGO_TARGET_DIR", app.join("target"))
        .env_remove("CARGO_BUILD_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET")
        .env("FIXTURE_MODE", mode)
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

#[test]
fn task_without_a_name_exits_1_with_a_hint() {
    let fixture = Fixture::new(FIXTURE_MAIN);
    let output = fixture.autumn(&["task"], "");
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).ends_with(
            "autumn task: missing task name\nTry `autumn task --list` to see registered tasks.\n"
        ),
        "{}",
        describe(&output)
    );
}

#[test]
fn task_run_propagates_the_task_exit_code() {
    let fixture = Fixture::new(FIXTURE_MAIN);
    let output = fixture.autumn(&["task", "cleanup"], "exit:7");
    assert_eq!(output.status.code(), Some(7), "{}", describe(&output));
}

#[test]
fn task_run_that_succeeds_exits_0() {
    let fixture = Fixture::new(FIXTURE_MAIN);
    let output = fixture.autumn(&["task", "cleanup"], "");
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
}

#[test]
fn task_list_propagates_a_failed_listing_and_names_it() {
    let fixture = Fixture::new(FIXTURE_MAIN);
    let output = fixture.autumn(&["task", "--list"], "exit:3");
    assert_eq!(output.status.code(), Some(3), "{}", describe(&output));
    let err = stderr(&output);
    assert!(
        err.contains("\nBinary exited with status ") && err.ends_with(" while listing tasks\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn task_list_with_bad_json_exits_1_and_shows_the_raw_output() {
    let fixture = Fixture::new(FIXTURE_MAIN);
    let output = fixture.autumn(&["task", "--list"], "junk");
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    let err = stderr(&output);
    assert!(
        err.contains("\nFailed to parse task listing JSON: ")
            && err.ends_with("\nRaw output: not json\n\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn routes_propagates_a_failed_dump_and_names_it() {
    let fixture = Fixture::new(FIXTURE_MAIN);
    let output = fixture.autumn(&["routes"], "exit:4");
    assert_eq!(output.status.code(), Some(4), "{}", describe(&output));
    let err = stderr(&output);
    assert!(
        err.contains("\n\u{2717} Binary exited with status ")
            && err.ends_with(" while dumping routes\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn routes_with_bad_json_exits_1_and_shows_the_raw_output() {
    let fixture = Fixture::new(FIXTURE_MAIN);
    let output = fixture.autumn(&["routes"], "junk");
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    let err = stderr(&output);
    assert!(
        err.contains("\n\u{2717} Failed to parse route listing JSON: ")
            && err.ends_with("\nRaw output: not json\n\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn a_build_that_does_not_compile_exits_1() {
    let fixture = Fixture::new(BROKEN_MAIN);
    for args in [
        &["task", "--list"][..],
        &["routes"][..],
        &["graph", "show"][..],
    ] {
        let output = fixture.autumn(args, "");
        assert_eq!(
            output.status.code(),
            Some(1),
            "`autumn {}`: {}",
            args.join(" "),
            describe(&output)
        );
        assert!(
            stderr(&output).ends_with("\u{2717} Compilation failed\n"),
            "`autumn {}`: {}",
            args.join(" "),
            describe(&output)
        );
    }
}
