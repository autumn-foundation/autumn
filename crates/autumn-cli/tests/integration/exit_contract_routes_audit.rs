//! Pins the exit codes and stderr of `autumn routes audit`.
//!
//! The command returns its result to one exit point in `main`. The tests
//! drive the real binary against a small fixture app, so they hold the code
//! and the message a user sees, whatever path the result takes inside the
//! CLI.

use std::path::PathBuf;
use std::process::{Command, Output};

/// The fixture binary. In the route dump mode it prints the JSON in
/// `FIXTURE_ROUTES`, or exits with `n` for `FIXTURE_ROUTES=exit:<n>`.
const FIXTURE_MAIN: &str = r#"fn main() {
    if std::env::var("AUTUMN_DUMP_ROUTES").as_deref() != Ok("1") {
        std::process::exit(9);
    }
    let routes = std::env::var("FIXTURE_ROUTES").unwrap_or_default();
    if let Some(code) = routes.strip_prefix("exit:") {
        std::process::exit(code.parse().unwrap());
    }
    println!("{routes}");
}
"#;

const PUBLIC: &str = r#"[{"method":"GET","path":"/","handler":"index","classification":"public"}]"#;

const UNCLASSIFIED: &str =
    r#"[{"method":"POST","path":"/w","handler":"create","classification":"unclassified"}]"#;

const TWICE: &str = r#"[{"method":"GET","path":"/health","handler":"mine","classification":"public"},{"method":"GET","path":"/health","handler":"health","classification":"framework"}]"#;

struct Fixture {
    root: tempfile::TempDir,
    app: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let app = root.path().join("app");
        std::fs::create_dir_all(app.join("src")).expect("mkdir src");
        std::fs::write(
            app.join("Cargo.toml"),
            "[package]\nname = \"exit_contract_audit_fixture\"\nversion = \"0.0.0\"\n\
             edition = \"2021\"\n\n[workspace]\n",
        )
        .expect("write Cargo.toml");
        std::fs::write(app.join("src/main.rs"), FIXTURE_MAIN).expect("write main.rs");
        Self { root, app }
    }

    fn audit(&self, extra: &[&str], routes: &str) -> Output {
        let mut args = vec!["routes", "audit"];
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
            .env("FIXTURE_ROUTES", routes)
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

#[test]
fn classified_routes_exit_0() {
    let fixture = Fixture::new();
    let output = fixture.audit(&[], PUBLIC);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert!(
        stderr(&output).ends_with("\u{2713} All routes are classified.\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn an_unclassified_route_exits_1() {
    let fixture = Fixture::new();
    let output = fixture.audit(&[], UNCLASSIFIED);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(stderr(&output).contains("create"), "{}", describe(&output));
}

#[test]
fn a_failed_dump_exits_with_the_child_code() {
    let fixture = Fixture::new();
    let output = fixture.audit(&[], "exit:4");
    assert_eq!(output.status.code(), Some(4), "{}", describe(&output));
    assert!(
        stderr(&output).ends_with(" while dumping routes\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn a_listing_that_is_not_json_exits_1_and_shows_it() {
    let fixture = Fixture::new();
    let output = fixture.audit(&[], "not json");
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    let err = stderr(&output);
    assert!(
        err.contains("\u{2717} Failed to parse route listing JSON: "),
        "{}",
        describe(&output)
    );
    assert!(
        err.ends_with("Raw output: not json\n\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn a_route_listed_twice_exits_1() {
    let fixture = Fixture::new();
    let output = fixture.audit(&[], TWICE);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    let last = stderr(&output)
        .lines()
        .last()
        .unwrap_or_default()
        .to_owned();
    assert!(last.starts_with("\u{2717} "), "{}", describe(&output));
    assert!(last.contains("more than once"), "{}", describe(&output));
}

#[test]
fn a_manifest_that_cannot_be_written_exits_1() {
    let fixture = Fixture::new();
    let dir = fixture.root.path().join("is-a-dir");
    std::fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.to_str().expect("utf-8").to_owned();
    let output = fixture.audit(&["--manifest", &path], PUBLIC);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    let last = stderr(&output)
        .lines()
        .last()
        .unwrap_or_default()
        .to_owned();
    assert!(
        last.starts_with(&format!("\u{2717} Failed to write manifest to {path}: ")),
        "{}",
        describe(&output)
    );
}

#[test]
fn a_manifest_is_written_and_exits_0() {
    let fixture = Fixture::new();
    let path = fixture.root.path().join("routes.json");
    let output = fixture.audit(&["--manifest", path.to_str().expect("utf-8")], PUBLIC);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert!(
        std::fs::read_to_string(&path)
            .expect("manifest")
            .ends_with("}\n")
    );
}
