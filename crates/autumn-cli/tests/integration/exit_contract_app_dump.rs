//! Pins the exit codes and stderr of the commands that build the app and run
//! it in a one-shot mode: `autumn jobs manifest`, `autumn cache audit`,
//! `autumn search reindex` and `autumn replay`.
//!
//! Each command returns its result to one exit point in `main`. The tests
//! drive the real binary against a small fixture app, so they hold the code
//! and the message a user sees, whatever path the result takes inside the
//! CLI.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use autumn_web::cache::coherence::{
    COHERENCE_MANIFEST_MARKER, CachedRead, CoherenceManifest, DependencyProvenance, Mutation,
    ReadKind,
};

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

const BACKFILL_STARTED: &str = "autumn-search: backfill starting";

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
            "[package]\nname = \"exit_contract_dump_fixture\"\nversion = \"0.0.0\"\n\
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

fn assert_exit(output: &Output, code: i32, needle: &str) {
    assert_eq!(output.status.code(), Some(code), "{}", describe(output));
    assert!(stderr(output).contains(needle), "{}", describe(output));
}

fn path_str(path: &Path) -> &str {
    path.to_str().expect("utf-8 temp path")
}

// ── autumn jobs manifest ─────────────────────────────────────────────

#[test]
fn jobs_manifest_writes_the_manifest_and_exits_0() {
    let fixture = Fixture::new();
    let out = fixture.path("jobs.toml");
    let output = fixture.run(
        &["jobs", "manifest", path_str(&out)],
        &[("FIXTURE_STDOUT", "queues = [\"critical\"]")],
    );
    assert_exit(&output, 0, "\u{2713} Wrote jobs manifest \u{2192} ");
    assert_eq!(
        std::fs::read_to_string(&out).expect("manifest written"),
        "queues = [\"critical\"]\n"
    );
}

#[test]
fn jobs_manifest_exits_with_the_child_code_when_the_dump_fails() {
    let fixture = Fixture::new();
    let out = fixture.path("jobs.toml");
    let output = fixture.run(
        &["jobs", "manifest", path_str(&out)],
        &[("FIXTURE_EXIT", "4")],
    );
    assert_exit(&output, 4, "\u{2717} Binary exited with status ");
    assert!(
        stderr(&output).ends_with(" while dumping jobs manifest\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn jobs_manifest_refuses_output_that_is_not_a_manifest() {
    let fixture = Fixture::new();
    let out = fixture.path("jobs.toml");
    let output = fixture.run(
        &["jobs", "manifest", path_str(&out)],
        &[("FIXTURE_STDOUT", "starting up\nqueues = []")],
    );
    assert_exit(
        &output,
        1,
        "\u{2717} app did not emit a valid jobs manifest on stdout",
    );
    assert!(!out.exists(), "a bad manifest must not be written");
}

#[test]
fn jobs_manifest_exits_1_when_the_manifest_cannot_be_written() {
    let fixture = Fixture::new();
    // The target is a directory, so the write fails on every platform.
    let out = fixture.path("taken");
    std::fs::create_dir_all(&out).expect("mkdir");
    let output = fixture.run(
        &["jobs", "manifest", path_str(&out)],
        &[("FIXTURE_STDOUT", "queues = []")],
    );
    assert_exit(&output, 1, "\u{2717} Failed to write ");
}

// ── autumn cache audit ───────────────────────────────────────────────

fn manifest_line(manifest: &CoherenceManifest) -> String {
    format!(
        "{COHERENCE_MANIFEST_MARKER}{}",
        serde_json::to_string(manifest).expect("serialize manifest")
    )
}

fn stale_manifest() -> CoherenceManifest {
    let read = CachedRead {
        id: "posts".to_string(),
        kind: ReadKind::Cached,
        reads: vec!["Post".to_string()],
        provenance: DependencyProvenance::Declared,
        acknowledged_stale: None,
        location: "src/views.rs:10".to_string(),
    };
    let write = Mutation {
        repository: "PostRepository".to_string(),
        method: "save".to_string(),
        model: "Post".to_string(),
        table: "posts".to_string(),
        invalidates: Vec::new(),
        acknowledged_stale: None,
        location: "src/repo.rs:20".to_string(),
        cascades_into: None,
        cascade_recurses: false,
    };
    CoherenceManifest::build(&[read], &[write])
}

#[test]
fn cache_audit_exits_0_on_a_clean_manifest() {
    let fixture = Fixture::new();
    let line = manifest_line(&CoherenceManifest::build(&[], &[]));
    let output = fixture.run(&["cache", "audit"], &[("FIXTURE_STDOUT", &line)]);
    assert_exit(
        &output,
        0,
        "\u{2713} No cached read can be left stale by a repository write.",
    );
}

#[test]
fn cache_audit_exits_1_on_a_stale_read() {
    let fixture = Fixture::new();
    let line = manifest_line(&stale_manifest());
    let output = fixture.run(&["cache", "audit"], &[("FIXTURE_STDOUT", &line)]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        !stderr(&output).contains("\u{2713} No cached read"),
        "{}",
        describe(&output)
    );
}

#[test]
fn cache_audit_exits_1_and_shows_the_output_when_there_is_no_manifest() {
    let fixture = Fixture::new();
    let output = fixture.run(&["cache", "audit"], &[("FIXTURE_STDOUT", "hello")]);
    assert_exit(
        &output,
        1,
        "\u{2717} The app produced no cache-coherence manifest.",
    );
    assert!(
        stderr(&output).ends_with("will land here too.\nRaw output: hello\n\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn cache_audit_exits_with_the_child_code_when_the_dump_fails() {
    let fixture = Fixture::new();
    let output = fixture.run(&["cache", "audit"], &[("FIXTURE_EXIT", "3")]);
    assert_exit(&output, 3, "\u{2717} ");
}

#[test]
fn cache_audit_exits_1_when_the_manifest_cannot_be_written() {
    let fixture = Fixture::new();
    let line = manifest_line(&CoherenceManifest::build(&[], &[]));
    let out = fixture.path("taken");
    std::fs::create_dir_all(&out).expect("mkdir");
    let output = fixture.run(
        &["cache", "audit", "--manifest", path_str(&out)],
        &[("FIXTURE_STDOUT", &line)],
    );
    assert_exit(&output, 1, "\u{2717} Failed to write manifest to ");
}

// ── autumn search reindex ────────────────────────────────────────────

#[test]
fn search_reindex_exits_0_when_the_backfill_completes() {
    let fixture = Fixture::new();
    let output = fixture.run(
        &["search", "reindex"],
        &[("FIXTURE_STDOUT", BACKFILL_STARTED)],
    );
    assert_exit(&output, 0, "\u{2714} Reindex complete");
}

#[test]
fn search_reindex_exits_with_the_child_code_when_the_backfill_fails() {
    let fixture = Fixture::new();
    let output = fixture.run(
        &["search", "reindex"],
        &[("FIXTURE_STDOUT", BACKFILL_STARTED), ("FIXTURE_EXIT", "5")],
    );
    assert_exit(&output, 5, "\u{2717} Reindex failed (exit status ");
    assert!(
        stderr(&output).ends_with("Is the database reachable?\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn search_reindex_exits_1_when_the_app_never_starts_a_backfill() {
    let fixture = Fixture::new();
    // The app exits without the marker, as an app without `SearchPlugin` would
    // once it stops serving.
    let output = fixture.run(&["search", "reindex"], &[("FIXTURE_STDOUT", "serving")]);
    assert_exit(
        &output,
        1,
        "\n\u{2717} The application did not start a search backfill within 120s.",
    );
}

// ── autumn replay ────────────────────────────────────────────────────

fn capsule(fixture: &Fixture) -> PathBuf {
    let path = fixture.path("capsule.json");
    std::fs::write(&path, "{}").expect("write capsule");
    path
}

#[test]
fn replay_refuses_a_missing_capsule_with_exit_2() {
    let fixture = Fixture::new();
    let missing = fixture.path("nope.json");
    let output = fixture.run(&["replay", path_str(&missing)], &[]);
    assert_exit(&output, 2, "autumn replay: no capsule at ");
}

#[test]
fn replay_exits_with_the_verdict_of_the_app() {
    let fixture = Fixture::new();
    let capsule = capsule(&fixture);
    let reproduced = fixture.run(&["replay", path_str(&capsule)], &[]);
    assert_eq!(
        reproduced.status.code(),
        Some(0),
        "{}",
        describe(&reproduced)
    );

    let diverged = fixture.run(&["replay", path_str(&capsule)], &[("FIXTURE_EXIT", "1")]);
    assert_eq!(diverged.status.code(), Some(1), "{}", describe(&diverged));

    let refused = fixture.run(&["replay", path_str(&capsule)], &[("FIXTURE_EXIT", "2")]);
    assert_eq!(refused.status.code(), Some(2), "{}", describe(&refused));
}

#[test]
fn replay_exits_1_when_the_app_does_not_compile() {
    let fixture = Fixture::with_main("fn main() { not rust }\n");
    let capsule = capsule(&fixture);
    let output = fixture.run(&["replay", path_str(&capsule)], &[]);
    assert_exit(&output, 1, "\u{2717} Compilation failed\n");
}
