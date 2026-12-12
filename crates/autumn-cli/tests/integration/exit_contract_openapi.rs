//! Pins the exit codes and stderr of `autumn openapi export`.
//!
//! The command returns its failures to one exit point in `main`. The tests
//! drive the real binary against a small fixture app, so they hold the code
//! and the message a user sees, whatever path the failure takes inside the
//! CLI.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The fixture binary. `FIXTURE_MODE` selects what it prints in the
/// `OpenAPI` dump mode: `spec` a small document, `opaque` a document with an
/// opaque component, `feature` or `config` the unavailable marker for that
/// cause, `junk` a line that is not JSON, and `exit:<n>` exits with `n`.
const FIXTURE_MAIN: &str = r#"fn main() {
    if std::env::var("AUTUMN_DUMP_OPENAPI").as_deref() != Ok("1") {
        std::process::exit(9);
    }
    let marker = "[autumn:openapi-unavailable] ";
    match std::env::var("FIXTURE_MODE").unwrap_or_default().as_str() {
        "spec" => print!("{}", SPEC),
        "opaque" => print!("{}", OPAQUE),
        "feature" => eprintln!("{marker}this binary was built without the `openapi` feature"),
        "config" => eprintln!("{marker}this app never called `.openapi(..)`"),
        "junk" => println!("not json"),
        mode => std::process::exit(mode.strip_prefix("exit:").unwrap().parse().unwrap()),
    }
}

const SPEC: &str = r#SPEC#;
const OPAQUE: &str = r#OPAQUE#;
"#;

const SPEC: &str = r#"{"openapi":"3.1.0","info":{"title":"T","version":"1"},"paths":{"/a":{"get":{"operationId":"a","tags":[],"parameters":[],"responses":{},"security":[],"x-required-scopes":[]}}}}"#;

const OPAQUE: &str = r#"{"openapi":"3.1.0","info":{"title":"T","version":"1"},"paths":{},"components":{"schemas":{"Blob":{"type":"object"}},"securitySchemes":{}}}"#;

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
            "[package]\nname = \"exit_contract_openapi_fixture\"\nversion = \"0.0.0\"\n\
             edition = \"2021\"\n\n[workspace]\n",
        )
        .expect("write Cargo.toml");
        let main_rs = FIXTURE_MAIN
            .replace("r#SPEC#", &format!("r##\"{SPEC}\"##"))
            .replace("r#OPAQUE#", &format!("r##\"{OPAQUE}\"##"));
        std::fs::write(app.join("src/main.rs"), main_rs).expect("write main.rs");
        Self { root, app }
    }

    fn export(&self, extra: &[&str], mode: &str) -> Output {
        let mut args = vec!["openapi", "export"];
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
            .env("FIXTURE_MODE", mode)
            .output()
            .expect("run autumn")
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

fn assert_fails(output: &Output, code: i32, tail: &str) {
    assert_eq!(output.status.code(), Some(code), "{}", describe(output));
    assert!(stderr(output).ends_with(tail), "{}", describe(output));
}

fn arg(path: &Path) -> &str {
    path.to_str().expect("utf-8 path")
}

#[test]
fn a_spec_goes_to_stdout_and_exits_0() {
    let fixture = Fixture::new();
    let output = fixture.export(&[], "spec");
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert_eq!(String::from_utf8_lossy(&output.stdout), SPEC);
}

#[test]
fn out_writes_the_spec_and_exits_0() {
    let fixture = Fixture::new();
    let out = fixture.path("nested/openapi.json");
    let output = fixture.export(&["--out", arg(&out)], "spec");
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert_eq!(std::fs::read_to_string(&out).expect("read"), SPEC);
}

#[test]
fn out_under_a_file_exits_1() {
    let fixture = Fixture::new();
    let blocker = fixture.path("blocker");
    std::fs::write(&blocker, "").expect("write blocker");
    let out = blocker.join("openapi.json");
    let output = fixture.export(&["--out", arg(&out)], "spec");
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    let last = stderr(&output)
        .lines()
        .last()
        .unwrap_or_default()
        .to_owned();
    assert!(
        last.starts_with(&format!(
            "\u{2717} Failed to create {}: ",
            blocker.display()
        )),
        "{}",
        describe(&output)
    );
}

#[test]
fn a_binary_without_the_feature_exits_1_with_the_feature_remedy() {
    let fixture = Fixture::new();
    let output = fixture.export(&[], "feature");
    assert_fails(
        &output,
        1,
        "\u{2717} No OpenAPI spec to export: this binary was built without the `openapi` \
         feature.\n\n  Enable it in the app's Cargo.toml:\n      autumn-web = { version = \
         \"..\", features = [\"openapi\"] }\n",
    );
}

#[test]
fn an_app_without_openapi_config_exits_1_with_the_config_remedy() {
    let fixture = Fixture::new();
    let output = fixture.export(&[], "config");
    assert_fails(
        &output,
        1,
        "\u{2717} No OpenAPI spec to export: this app never called `.openapi(..)`.\n\n  \
         Configure it in main():\n      .openapi(OpenApiConfig::new(\"My API\", \"1.0.0\"))\n",
    );
}

#[test]
fn a_failed_dump_exits_with_the_child_code() {
    let fixture = Fixture::new();
    let output = fixture.export(&[], "exit:3");
    assert_eq!(output.status.code(), Some(3), "{}", describe(&output));
    assert!(
        stderr(&output).ends_with(" while dumping the OpenAPI spec\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn a_dump_that_is_not_json_exits_1() {
    let fixture = Fixture::new();
    let output = fixture.export(&[], "junk");
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    let last = stderr(&output)
        .lines()
        .last()
        .unwrap_or_default()
        .to_owned();
    assert!(
        last.starts_with("\u{2717} Failed to parse the emitted OpenAPI document: "),
        "{}",
        describe(&output)
    );
}

#[test]
fn check_without_the_committed_file_exits_1_with_the_fix() {
    let fixture = Fixture::new();
    let committed = fixture.path("missing.json");
    let output = fixture.export(&["--check", arg(&committed)], "spec");
    assert_fails(
        &output,
        1,
        &format!(
            "  Write it first: autumn openapi export --out {}\n",
            committed.display()
        ),
    );
}

#[test]
fn check_against_a_file_that_is_not_json_exits_1() {
    let fixture = Fixture::new();
    let committed = fixture.path("openapi.json");
    std::fs::write(&committed, "nope").expect("write");
    let output = fixture.export(&["--check", arg(&committed)], "spec");
    assert_fails(
        &output,
        1,
        &format!("\u{2717} {} is not valid JSON\n", committed.display()),
    );
}

#[test]
fn check_with_drift_exits_1_and_names_the_operation() {
    let fixture = Fixture::new();
    let committed = fixture.path("openapi.json");
    std::fs::write(
        &committed,
        r#"{"openapi":"3.1.0","info":{"title":"T","version":"1"},"paths":{}}"#,
    )
    .expect("write");
    let output = fixture.export(&["--check", arg(&committed)], "spec");
    assert_fails(
        &output,
        1,
        &format!(
            "\u{2717} {} is out of date \u{2014} the API contract changed.\n    + GET /a\n\n  \
             Regenerate and review the diff: autumn openapi export --out {}\n",
            committed.display(),
            committed.display()
        ),
    );
}

#[test]
fn check_up_to_date_exits_0() {
    let fixture = Fixture::new();
    let committed = fixture.path("openapi.json");
    std::fs::write(&committed, format!("{SPEC}\n")).expect("write");
    let output = fixture.export(&["--check", arg(&committed)], "spec");
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert!(
        stderr(&output).ends_with(&format!("\u{2713} {} is up to date\n", committed.display())),
        "{}",
        describe(&output)
    );
}

#[test]
fn strict_with_an_opaque_component_exits_1() {
    let fixture = Fixture::new();
    let output = fixture.export(&["--strict"], "opaque");
    assert_fails(
        &output,
        1,
        "\u{2717} --strict: 1 opaque component schema(s) in the exported spec\n",
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), OPAQUE);
}

#[test]
fn check_strict_with_an_opaque_component_exits_1() {
    let fixture = Fixture::new();
    let committed = fixture.path("openapi.json");
    std::fs::write(&committed, OPAQUE).expect("write");
    let output = fixture.export(&["--check", arg(&committed), "--strict"], "opaque");
    assert_fails(
        &output,
        1,
        "\u{2717} --strict: 1 opaque component schema(s) in the exported spec\n",
    );
}
