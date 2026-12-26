//! Pins the exit codes and stderr of the commands that build the app and read
//! one report from it: `autumn data capsule`, `autumn retention --dry-run` and
//! `autumn data-flow`.
//!
//! Each command returns its result to one exit point in `main`. The tests
//! drive the real binary against a small fixture app, so they hold the code
//! and the message a user sees, whatever path the result takes inside the
//! CLI.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The fixture binary prints `FIXTURE_STDOUT` and exits with `FIXTURE_EXIT`
/// (default 0), whatever mode the CLI starts it in.
const FIXTURE_MAIN: &str = r#"fn main() {
    if let Ok(out) = std::env::var("FIXTURE_STDOUT") {
        println!("{out}");
    }
    let code = std::env::var("FIXTURE_EXIT").ok().and_then(|c| c.parse().ok()).unwrap_or(0);
    std::process::exit(code);
}
"#;

const CAPSULE_REPORT: &str = "AUTUMN_DATA_CAPSULE_REPORT=";
const RETENTION_REPORT: &str = "AUTUMN_RETENTION_DRY_RUN_REPORT=";
const DATA_FLOW_MARKER: &str = "[autumn:data-flow] ";
const EMPTY_MANIFEST: &str = r#"{"schema_version":1,"gated_sinks":[],"fields":[]}"#;

struct Fixture {
    root: tempfile::TempDir,
    app: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        Self::with_main(FIXTURE_MAIN)
    }

    fn with_main(main: &str) -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let app = root.path().join("app");
        std::fs::create_dir_all(app.join("src")).expect("mkdir src");
        std::fs::write(
            app.join("Cargo.toml"),
            "[package]\nname = \"exit_contract_modes_fixture\"\nversion = \"0.0.0\"\n\
             edition = \"2021\"\n\n[workspace]\n",
        )
        .expect("write Cargo.toml");
        std::fs::write(app.join("src/main.rs"), main).expect("write main.rs");
        Self { root, app }
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_autumn"));
        command
            .args(args)
            .current_dir(&self.app)
            // An empty `CARGO_HOME` stops a user config from adding a triple or
            // a target directory the binary lookup would not expect.
            .env("CARGO_HOME", self.root.path().join("cargo-home"))
            .env("CARGO_TARGET_DIR", self.app.join("target"))
            .env_remove("CARGO_BUILD_TARGET_DIR")
            .env_remove("CARGO_BUILD_TARGET")
            .env_remove("FIXTURE_STDOUT")
            .env_remove("FIXTURE_EXIT")
            .stdin(std::process::Stdio::null());
        for (key, value) in env {
            command.env(key, value);
        }
        command.output().expect("run autumn")
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }
}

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

fn path_str(path: &Path) -> &str {
    path.to_str().expect("utf-8 temp path")
}

// ── autumn data capsule ──────────────────────────────────────────────

#[test]
fn data_capsule_import_into_prod_is_refused_with_exit_1() {
    let fixture = Fixture::new();
    let output = fixture.run(
        &["data", "capsule", "import", "capsule", "--profile", "prod"],
        &[],
    );
    assert_exit(
        &output,
        1,
        "\u{2717} Refusing to import a capsule into the \"prod\" profile.\n  \
         Import writes records. Re-run with --force if you mean it.\n",
    );
    assert!(
        !fixture.app.join("target").exists(),
        "a refused import must not build the app"
    );
}

#[test]
fn data_capsule_refuses_an_empty_path_with_exit_1() {
    let fixture = Fixture::new();
    let output = fixture.run(&["data", "capsule", "verify", ""], &[]);
    assert_exit(&output, 1, "\u{2717} Bad path : ");
}

#[test]
fn data_capsule_exits_1_when_the_app_does_not_compile() {
    let fixture = Fixture::with_main("fn main() { this does not compile }\n");
    let output = fixture.run(&["data", "capsule", "verify", "capsule"], &[]);
    assert_exit(&output, 1, "\u{2717} Compilation failed");
}

#[test]
fn data_capsule_exits_1_when_a_clean_app_gives_no_report() {
    let fixture = Fixture::new();
    let output = fixture.run(&["data", "capsule", "verify", "capsule"], &[]);
    assert_exit(
        &output,
        1,
        "Failed to find the capsule report in the binary's output.\n",
    );
}

#[test]
fn data_capsule_carries_the_app_code_when_it_fails_with_no_report() {
    let fixture = Fixture::new();
    let output = fixture.run(
        &["data", "capsule", "verify", "capsule"],
        &[("FIXTURE_EXIT", "5")],
    );
    assert_exit(
        &output,
        5,
        "Failed to find the capsule report in the binary's output.\n",
    );
}

#[test]
fn data_capsule_prints_a_failed_report_and_carries_the_app_code() {
    let fixture = Fixture::new();
    let report = format!(r#"{CAPSULE_REPORT}{{"ok":false,"error":"bad signature"}}"#);
    let output = fixture.run(
        &["data", "capsule", "verify", "capsule"],
        &[("FIXTURE_STDOUT", &report), ("FIXTURE_EXIT", "3")],
    );
    assert_eq!(output.status.code(), Some(3), "{}", describe(&output));
    assert!(
        stdout(&output).contains("\u{2717} bad signature"),
        "{}",
        describe(&output)
    );
}

#[test]
fn data_capsule_prints_the_raw_report_with_json_and_exits_0() {
    let fixture = Fixture::new();
    let json = r#"{"ok":true,"mode":"verify","report":{}}"#;
    let report = format!("{CAPSULE_REPORT}{json}");
    let output = fixture.run(
        &["data", "capsule", "verify", "capsule", "--json"],
        &[("FIXTURE_STDOUT", &report)],
    );
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert_eq!(
        stdout(&output),
        format!("{json}\n"),
        "{}",
        describe(&output)
    );
}

// ── autumn retention ─────────────────────────────────────────────────

#[test]
fn retention_without_dry_run_exits_1_before_it_builds() {
    let fixture = Fixture::new();
    let output = fixture.run(&["retention"], &[]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert_eq!(
        stderr(&output),
        "autumn retention: only --dry-run is supported today.\n\
         Declared policies already run on their own fleet-coordinated schedule inside \
         the app the moment it boots; there is no separate command to trigger a real \
         sweep by hand.\n"
    );
}

#[test]
fn retention_exits_1_when_the_app_does_not_compile() {
    let fixture = Fixture::with_main("fn main() { this does not compile }\n");
    let output = fixture.run(&["retention", "--dry-run"], &[]);
    assert_exit(&output, 1, "\u{2717} Compilation failed");
}

#[test]
fn retention_carries_the_app_code_when_the_dry_run_fails() {
    let fixture = Fixture::new();
    let output = fixture.run(&["retention", "--dry-run"], &[("FIXTURE_EXIT", "4")]);
    assert_exit(&output, 4, "\u{2717} Binary exited with status ");
    assert!(
        stderr(&output).ends_with(" while running the retention dry-run\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn retention_exits_1_when_the_app_gives_no_report() {
    let fixture = Fixture::new();
    let output = fixture.run(
        &["retention", "--dry-run"],
        &[("FIXTURE_STDOUT", "booting")],
    );
    assert_exit(
        &output,
        1,
        "Failed to find the retention dry-run report in the binary's output.\n\
         Raw output: booting\n",
    );
}

#[test]
fn retention_exits_1_when_the_report_is_not_json() {
    let fixture = Fixture::new();
    let report = format!("{RETENTION_REPORT}nope");
    let output = fixture.run(&["retention", "--dry-run"], &[("FIXTURE_STDOUT", &report)]);
    assert_exit(&output, 1, "Failed to parse retention dry-run JSON: ");
    assert!(
        stderr(&output).contains(&format!("\nRaw output: {report}\n")),
        "{}",
        describe(&output)
    );
}

#[test]
fn retention_prints_an_empty_report_and_exits_0() {
    let fixture = Fixture::new();
    let report = format!("{RETENTION_REPORT}[]");
    let output = fixture.run(&["retention", "--dry-run"], &[("FIXTURE_STDOUT", &report)]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert_eq!(
        stdout(&output),
        "No retention(...) policies are registered.\n"
    );
}

// ── autumn data-flow ─────────────────────────────────────────────────

fn manifest_line(json: &str) -> String {
    format!("{DATA_FLOW_MARKER}{json}")
}

#[test]
fn data_flow_exits_1_when_the_app_does_not_compile() {
    let fixture = Fixture::with_main("fn main() { this does not compile }\n");
    let output = fixture.run(&["data-flow"], &[]);
    assert_exit(&output, 1, "\u{2717} Compilation failed");
}

#[test]
fn data_flow_carries_the_app_code_when_the_dump_fails() {
    let fixture = Fixture::new();
    let output = fixture.run(&["data-flow"], &[("FIXTURE_EXIT", "6")]);
    assert_exit(&output, 6, "\u{2717} Binary exited with status ");
}

#[test]
fn data_flow_exits_1_and_shows_the_output_when_there_is_no_manifest() {
    let fixture = Fixture::new();
    let output = fixture.run(&["data-flow"], &[("FIXTURE_STDOUT", "booting")]);
    assert_exit(
        &output,
        1,
        "\u{2717} The app produced no data-flow manifest.",
    );
    assert!(
        stderr(&output).ends_with("land here too.\nRaw output: booting\n\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn data_flow_writes_the_manifest_and_exits_0_when_it_matches_the_check() {
    let fixture = Fixture::new();
    let out = fixture.path("data-flow.json");
    let output = fixture.run(
        &[
            "data-flow",
            "--manifest",
            path_str(&out),
            "--check",
            path_str(&out),
        ],
        &[("FIXTURE_STDOUT", &manifest_line(EMPTY_MANIFEST))],
    );
    // The first run writes the file. `--check` reads it before the write,
    // so it fails on a missing file.
    assert_exit(&output, 1, "\u{2717} Failed to read ");
    let output = fixture.run(
        &["data-flow", "--manifest", path_str(&out)],
        &[("FIXTURE_STDOUT", &manifest_line(EMPTY_MANIFEST))],
    );
    assert_exit(&output, 0, "\u{2713} Wrote data-flow manifest \u{2192} ");
    let output = fixture.run(
        &["data-flow", "--json", "--check", path_str(&out)],
        &[("FIXTURE_STDOUT", &manifest_line(EMPTY_MANIFEST))],
    );
    assert_exit(&output, 0, "\u{2713} The data-flow manifest matches ");
}

#[test]
fn data_flow_exits_1_when_the_check_file_is_not_a_manifest() {
    let fixture = Fixture::new();
    let committed = fixture.path("data-flow.json");
    std::fs::write(&committed, "nope").expect("write");
    let output = fixture.run(
        &["data-flow", "--check", path_str(&committed)],
        &[("FIXTURE_STDOUT", &manifest_line(EMPTY_MANIFEST))],
    );
    assert_exit(&output, 1, " is not a data-flow manifest: ");
}

#[test]
fn data_flow_exits_1_when_the_manifest_cannot_be_written() {
    let fixture = Fixture::new();
    // The target is a directory, so the write fails on every platform.
    let out = fixture.path("taken");
    std::fs::create_dir_all(&out).expect("mkdir");
    let output = fixture.run(
        &["data-flow", "--manifest", path_str(&out)],
        &[("FIXTURE_STDOUT", &manifest_line(EMPTY_MANIFEST))],
    );
    assert_exit(&output, 1, "\u{2717} Failed to write manifest to ");
}

#[test]
fn data_flow_exits_1_when_the_manifest_drifted() {
    let fixture = Fixture::new();
    let committed = fixture.path("data-flow.json");
    std::fs::write(
        &committed,
        r#"{"schema_version":2,"gated_sinks":[],"fields":[]}"#,
    )
    .expect("write");
    let output = fixture.run(
        &["data-flow", "--check", path_str(&committed)],
        &[("FIXTURE_STDOUT", &manifest_line(EMPTY_MANIFEST))],
    );
    assert_exit(
        &output,
        1,
        "\u{2717} The data-flow manifest has drifted from the committed copy:\n  \
         manifest schema version 2 -> 1\n\nIf the change is intended, re-run with \
         `--manifest ",
    );
    assert!(
        stderr(&output).ends_with("` and commit the result.\n"),
        "{}",
        describe(&output)
    );
}
