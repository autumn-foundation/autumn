//! Pins the exit codes and stderr of `autumn contracts export`,
//! `autumn contracts check` and `autumn agents manifest`.
//!
//! Each command returns its result to one exit point in `main`. The tests
//! drive the real binary, so they hold the code and the message a user sees,
//! whatever path the result takes inside the CLI.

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

const AGENTS_MARKER: &str = "[autumn:agent-authority] ";
const EMPTY_MANIFEST: &str = r#"{"schema_version":1,"provenance":"fixture","audit":{"sink_configured":true},"actions":[],"grants":[],"ungoverned_tools":[],"excluded":[]}"#;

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
            "[package]\nname = \"exit_contract_agents_fixture\"\nversion = \"0.0.0\"\n\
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

// ── autumn contracts ─────────────────────────────────────────────────

fn release_bundle() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/contracts/release-1.json")
}

fn contracts(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_autumn"))
        .current_dir(dir)
        .arg("contracts")
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run autumn")
}

#[test]
fn contracts_export_exits_4_when_the_source_bundle_is_missing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("missing.json");
    let output = contracts(dir.path(), &["export", "--from", path_str(&missing)]);
    assert_exit(&output, 4, "\u{2717} ");
}

#[test]
fn contracts_export_writes_the_bundle_to_stdout_and_exits_0() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bundle = release_bundle();
    let output = contracts(dir.path(), &["export", "--from", path_str(&bundle)]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert!(
        stdout(&output).contains("\"endpoints\""),
        "{}",
        describe(&output)
    );
}

#[test]
fn contracts_export_writes_the_bundle_file_and_exits_0() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bundle = release_bundle();
    let out = dir.path().join("nested/bundle.json");
    let output = contracts(
        dir.path(),
        &[
            "export",
            "--from",
            path_str(&bundle),
            "--out",
            path_str(&out),
        ],
    );
    assert_exit(&output, 0, "Wrote ");
    assert!(out.is_file(), "{}", describe(&output));
}

#[test]
fn contracts_export_exits_4_when_the_bundle_cannot_be_written() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bundle = release_bundle();
    // The target is a directory, so the write fails on every platform.
    let out = dir.path().join("taken");
    std::fs::create_dir_all(&out).expect("mkdir");
    let output = contracts(
        dir.path(),
        &[
            "export",
            "--from",
            path_str(&bundle),
            "--out",
            path_str(&out),
        ],
    );
    assert_exit(&output, 4, "\u{2717} write ");
}

#[test]
fn contracts_export_avro_check_exits_1_when_the_export_is_stale() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bundle = release_bundle();
    let out = dir.path().join("avro");
    let args = [
        "export",
        "--from",
        path_str(&bundle),
        "--avro",
        "--endpoints",
        "--out",
        path_str(&out),
    ];
    let mut check = args.to_vec();
    check.push("--check");
    let output = contracts(dir.path(), &check);
    assert_exit(&output, 1, "The Avro export is not up to date.");
    let output = contracts(dir.path(), &args);
    assert_exit(&output, 0, "Wrote the Avro export to ");
    let output = contracts(dir.path(), &check);
    assert_exit(&output, 0, "The Avro export is up to date.");
}

#[test]
fn contracts_export_proto_check_exits_1_when_the_export_is_stale() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bundle = release_bundle();
    let out = dir.path().join("proto");
    let args = [
        "export",
        "--from",
        path_str(&bundle),
        "--proto",
        "--out",
        path_str(&out),
    ];
    let mut check = args.to_vec();
    check.push("--check");
    let output = contracts(dir.path(), &check);
    assert_exit(&output, 1, "The proto export is not up to date.");
    let output = contracts(dir.path(), &args);
    assert_exit(&output, 0, "Wrote the proto export to ");
    let output = contracts(dir.path(), &check);
    assert_exit(&output, 0, "The proto export and its lock are up to date.");
}

#[test]
fn contracts_check_exits_0_for_an_unchanged_release() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bundle = release_bundle();
    let output = contracts(
        dir.path(),
        &[
            "check",
            "--against",
            path_str(&bundle),
            "--current",
            path_str(&bundle),
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
}

#[test]
fn contracts_check_exits_4_when_the_current_bundle_is_missing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bundle = release_bundle();
    let missing = dir.path().join("missing.json");
    let output = contracts(
        dir.path(),
        &[
            "check",
            "--against",
            path_str(&bundle),
            "--current",
            path_str(&missing),
        ],
    );
    assert_exit(&output, 4, "\u{2717} ");
}

#[test]
fn contracts_check_exits_4_when_the_deployed_bundle_is_not_a_bundle() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bad = dir.path().join("bad.json");
    std::fs::write(&bad, b"{\"not\": \"a bundle\"}").expect("write");
    let bundle = release_bundle();
    let output = contracts(
        dir.path(),
        &[
            "check",
            "--against",
            path_str(&bad),
            "--current",
            path_str(&bundle),
        ],
    );
    assert_exit(&output, 4, "not a contract bundle");
}

// ── autumn agents manifest ───────────────────────────────────────────

fn manifest_line(json: &str) -> String {
    format!("{AGENTS_MARKER}{json}")
}

#[test]
fn agents_manifest_exits_1_when_the_app_does_not_compile() {
    let fixture = Fixture::with_main("fn main() { this does not compile }\n");
    let output = fixture.run(&["agents", "manifest"], &[]);
    assert_exit(&output, 1, "\u{2717} Compilation failed");
}

#[test]
fn agents_manifest_carries_the_app_code_when_the_dump_fails() {
    let fixture = Fixture::new();
    let output = fixture.run(&["agents", "manifest"], &[("FIXTURE_EXIT", "6")]);
    assert_exit(&output, 6, "\u{2717} Binary exited with status ");
}

#[test]
fn agents_manifest_exits_1_and_shows_the_output_when_there_is_no_manifest() {
    let fixture = Fixture::new();
    let output = fixture.run(&["agents", "manifest"], &[("FIXTURE_STDOUT", "booting")]);
    assert_exit(
        &output,
        1,
        "\u{2717} The app produced no agent-authority manifest.",
    );
    assert!(
        stderr(&output).ends_with("land here too.\nRaw output: booting\n\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn agents_manifest_writes_the_manifest_and_exits_0_when_it_matches_the_check() {
    let fixture = Fixture::new();
    let out = fixture.path("agents.json");
    let line = manifest_line(EMPTY_MANIFEST);
    let output = fixture.run(
        &[
            "agents",
            "manifest",
            "--manifest",
            path_str(&out),
            "--check",
            path_str(&out),
        ],
        &[("FIXTURE_STDOUT", &line)],
    );
    // `--check` reads the file before the write, so it fails on a missing
    // file.
    assert_exit(&output, 1, "\u{2717} Failed to read ");
    let output = fixture.run(
        &["agents", "manifest", "--manifest", path_str(&out)],
        &[("FIXTURE_STDOUT", &line)],
    );
    assert_exit(
        &output,
        0,
        "\u{2713} Wrote agent-authority manifest \u{2192} ",
    );
    let output = fixture.run(
        &["agents", "manifest", "--json", "--check", path_str(&out)],
        &[("FIXTURE_STDOUT", &line)],
    );
    assert_exit(&output, 0, "\u{2713} The agent-authority manifest matches ");
}

#[test]
fn agents_manifest_exits_1_when_the_check_file_is_not_a_manifest() {
    let fixture = Fixture::new();
    let committed = fixture.path("agents.json");
    std::fs::write(&committed, "nope").expect("write");
    let output = fixture.run(
        &["agents", "manifest", "--check", path_str(&committed)],
        &[("FIXTURE_STDOUT", &manifest_line(EMPTY_MANIFEST))],
    );
    assert_exit(&output, 1, " is not an agent-authority manifest: ");
}

#[test]
fn agents_manifest_exits_1_when_the_manifest_cannot_be_written() {
    let fixture = Fixture::new();
    // The target is a directory, so the write fails on every platform.
    let out = fixture.path("taken");
    std::fs::create_dir_all(&out).expect("mkdir");
    let output = fixture.run(
        &["agents", "manifest", "--manifest", path_str(&out)],
        &[("FIXTURE_STDOUT", &manifest_line(EMPTY_MANIFEST))],
    );
    assert_exit(&output, 1, "\u{2717} Failed to write manifest to ");
}

#[test]
fn agents_manifest_exits_1_when_the_manifest_drifted() {
    let fixture = Fixture::new();
    let committed = fixture.path("agents.json");
    std::fs::write(
        &committed,
        EMPTY_MANIFEST.replace("\"schema_version\":1", "\"schema_version\":2"),
    )
    .expect("write");
    let output = fixture.run(
        &["agents", "manifest", "--check", path_str(&committed)],
        &[("FIXTURE_STDOUT", &manifest_line(EMPTY_MANIFEST))],
    );
    assert_exit(&output, 1, "  manifest schema version 2 -> 1");
    assert!(
        stderr(&output).ends_with("` and commit the result.\n"),
        "{}",
        describe(&output)
    );
}
