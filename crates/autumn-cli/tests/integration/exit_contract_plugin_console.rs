//! Pins the exit codes and stderr of `autumn plugin-check`,
//! `autumn plugin package`, `autumn plugin inspect` and `autumn console`.
//!
//! Each command returns its result to one exit point in `main`. The tests
//! drive the real binary, so they hold the code and the message a user sees,
//! whatever path the result takes inside the CLI.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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

fn autumn(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_autumn"))
        .args(args)
        .current_dir(dir)
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run autumn")
}

// ── autumn plugin-check ──────────────────────────────────────────────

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

struct App {
    root: tempfile::TempDir,
    app: PathBuf,
}

impl App {
    fn new() -> Self {
        Self::with_main(FIXTURE_MAIN)
    }

    fn with_main(main: &str) -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let app = root.path().join("app");
        std::fs::create_dir_all(app.join("src")).expect("mkdir src");
        std::fs::write(
            app.join("Cargo.toml"),
            "[package]\nname = \"exit_contract_plugin_fixture\"\nversion = \"0.0.0\"\n\
             edition = \"2021\"\n\n[workspace]\n",
        )
        .expect("write Cargo.toml");
        std::fs::write(app.join("src/main.rs"), main).expect("write main.rs");
        Self { root, app }
    }

    fn plugin_check(&self, env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_autumn"));
        command
            .args(["plugin-check", "--plugin-name", "fixture"])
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
}

#[test]
fn plugin_check_exits_1_when_the_app_does_not_compile() {
    let app = App::with_main("fn main() { this does not compile }\n");
    let output = app.plugin_check(&[]);
    assert_exit(&output, 1, "\u{2717} Compilation failed");
}

#[test]
fn plugin_check_carries_the_app_code_when_the_dump_fails() {
    let app = App::new();
    let output = app.plugin_check(&[("FIXTURE_EXIT", "6")]);
    assert_exit(&output, 6, "\u{2717} Binary exited with status ");
    assert!(
        stderr(&output).contains(" while dumping routes"),
        "{}",
        describe(&output)
    );
}

#[test]
fn plugin_check_exits_1_and_shows_the_output_when_the_listing_is_not_json() {
    let app = App::new();
    let output = app.plugin_check(&[("FIXTURE_STDOUT", "booting")]);
    assert_exit(&output, 1, "\u{2717} Failed to parse route listing JSON: ");
    assert!(
        stderr(&output).ends_with("\nRaw output: booting\n\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn plugin_check_exits_1_when_the_report_fails() {
    let app = App::new();
    // No routes and no `--no-routes`: route attribution cannot pass.
    let output = app.plugin_check(&[("FIXTURE_STDOUT", "[]")]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(!stdout(&output).is_empty(), "{}", describe(&output));
}

// ── autumn plugin package / inspect ──────────────────────────────────

const MODULE: &str = r#"
(module
  (import "wasi_snapshot_preview1" "fd_write"
    (func $fd_write (param i32 i32 i32 i32) (result i32)))
  (memory (export "memory") 1)
  (func (export "_start") (nop))
)
"#;

fn manifest_toml(name: &str, prefix: &str) -> String {
    format!(
        r#"
name = "{name}"
version = "0.1.0"
wire_version = 1
prefix = "{prefix}"
capabilities = ["http-request"]
sha256 = "{digest}"

[[routes]]
method = "GET"
path = "{prefix}/greet"
"#,
        digest = "0".repeat(64)
    )
}

/// Package a plugin in `dir`. Returns the run and the artifact path.
fn package(dir: &Path, stem: &str, manifest: &str) -> (Output, PathBuf) {
    let manifest_path = dir.join(format!("{stem}.toml"));
    let module = dir.join(format!("{stem}.wasm"));
    let out = dir.join(format!("{stem}.autumn-plugin"));
    std::fs::write(&manifest_path, manifest).expect("write manifest");
    std::fs::write(&module, wat::parse_str(MODULE).expect("valid WAT")).expect("write module");
    let output = autumn(
        dir,
        &[
            "plugin",
            "package",
            "--manifest",
            path_str(&manifest_path),
            "--module",
            path_str(&module),
            "--out",
            path_str(&out),
        ],
    );
    (output, out)
}

#[test]
fn plugin_package_exits_1_when_the_manifest_is_missing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("missing.toml");
    let output = autumn(
        dir.path(),
        &[
            "plugin",
            "package",
            "--manifest",
            path_str(&missing),
            "--module",
            path_str(&missing),
            "--out",
            path_str(&dir.path().join("out.autumn-plugin")),
        ],
    );
    assert_exit(&output, 1, "\u{2717} ");
    assert!(
        stderr(&output).contains("missing.toml"),
        "{}",
        describe(&output)
    );
}

#[test]
fn plugin_package_and_inspect_exit_0_for_a_good_plugin() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (output, artifact) = package(
        dir.path(),
        "hello",
        &manifest_toml("autumn-plugin-hello", "/hello"),
    );
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert!(
        stdout(&output).contains("\nWrote "),
        "{}",
        describe(&output)
    );

    let output = autumn(dir.path(), &["plugin", "inspect", path_str(&artifact)]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    let output = autumn(
        dir.path(),
        &["plugin", "inspect", path_str(&artifact), "--format", "json"],
    );
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert!(
        stdout(&output).trim_start().starts_with('{'),
        "{}",
        describe(&output)
    );
    let output = autumn(
        dir.path(),
        &[
            "plugin",
            "inspect",
            path_str(&artifact),
            "--against",
            path_str(&artifact),
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
}

#[test]
fn plugin_inspect_exits_1_when_the_baseline_is_missing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_, artifact) = package(
        dir.path(),
        "hello",
        &manifest_toml("autumn-plugin-hello", "/hello"),
    );
    let missing = dir.path().join("missing.autumn-plugin");
    let output = autumn(
        dir.path(),
        &[
            "plugin",
            "inspect",
            path_str(&artifact),
            "--against",
            path_str(&missing),
        ],
    );
    assert_exit(&output, 1, "\u{2717} ");
    assert!(
        stderr(&output).contains("missing.autumn-plugin"),
        "{}",
        describe(&output)
    );
}

#[test]
fn plugin_inspect_exits_1_when_the_baseline_is_another_plugin() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_, artifact) = package(
        dir.path(),
        "hello",
        &manifest_toml("autumn-plugin-hello", "/hello"),
    );
    let (_, other) = package(
        dir.path(),
        "other",
        &manifest_toml("autumn-plugin-other", "/other"),
    );
    let output = autumn(
        dir.path(),
        &[
            "plugin",
            "inspect",
            path_str(&artifact),
            "--against",
            path_str(&other),
        ],
    );
    assert_exit(
        &output,
        1,
        "\u{2717} --against names `autumn-plugin-other`, but this artifact is \
         `autumn-plugin-hello`; an upgrade is compared against an earlier build of the same \
         plugin\n",
    );
}

#[test]
fn plugin_inspect_exits_1_when_an_upgrade_asks_for_more() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_, baseline) = package(
        dir.path(),
        "v1",
        &manifest_toml("autumn-plugin-hello", "/hello"),
    );
    let (output, upgrade) = package(
        dir.path(),
        "v2",
        &manifest_toml("autumn-plugin-hello", "/hello")
            .replace(r#"["http-request"]"#, r#"["http-request", "kv"]"#),
    );
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    let output = autumn(
        dir.path(),
        &[
            "plugin",
            "inspect",
            path_str(&upgrade),
            "--against",
            path_str(&baseline),
        ],
    );
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(!stdout(&output).is_empty(), "{}", describe(&output));
}

// ── autumn console ───────────────────────────────────────────────────

const AUTUMN_MANIFEST: &str = "[package]\nname = \"console-fixture\"\nversion = \"0.1.0\"\n\
                               edition = \"2024\"\n\n[dependencies]\nautumn-web = \"0.12\"\n\n\
                               [workspace]\n";

fn console_project(manifest: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    std::fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").expect("write main.rs");
    std::fs::write(dir.path().join("Cargo.toml"), manifest).expect("write Cargo.toml");
    dir
}

#[test]
fn console_exits_1_for_an_unknown_package() {
    let dir = console_project(AUTUMN_MANIFEST);
    let output = autumn(
        dir.path(),
        &["console", "--scaffold-only", "-p", "no-such-package"],
    );
    assert_exit(&output, 1, "\u{2717} ");
    assert!(
        stderr(&output).contains("no-such-package"),
        "{}",
        describe(&output)
    );
}

#[test]
fn console_exits_1_outside_a_project() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn(dir.path(), &["console", "--scaffold-only"]);
    assert_exit(&output, 1, "\u{2717} ");
}

#[test]
fn console_exits_1_for_an_unparsable_manifest() {
    let dir = console_project("this is not = = toml\n");
    let output = autumn(dir.path(), &["console", "--scaffold-only"]);
    assert_exit(&output, 1, "\u{2717} could not parse Cargo.toml: ");
}

#[test]
fn console_exits_1_without_an_autumn_web_dependency() {
    let dir = console_project(
        "[package]\nname = \"plain\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n",
    );
    let output = autumn(dir.path(), &["console", "--scaffold-only"]);
    assert_exit(&output, 1, "autumn-web");
}

#[test]
fn console_exits_1_when_the_playground_path_leaves_the_package() {
    let manifest = format!(
        "{AUTUMN_MANIFEST}\n[features]\nplayground = [\"autumn-web/test-support\"]\n\n\
         [[bin]]\nname = \"playground\"\npath = \"../outside.rs\"\n\
         required-features = [\"playground\"]\n"
    );
    let dir = console_project(&manifest);
    let output = autumn(dir.path(), &["console", "--scaffold-only"]);
    assert_exit(&output, 1, "\u{2717} ");
    assert!(
        stderr(&output).contains("../outside.rs"),
        "{}",
        describe(&output)
    );
}

#[test]
fn console_exits_1_when_the_playground_directory_is_a_file() {
    let dir = console_project(AUTUMN_MANIFEST);
    // `src/bin` is a file, so the playground cannot be written under it.
    std::fs::write(dir.path().join("src/bin"), "not a directory").expect("write");
    let output = autumn(dir.path(), &["console", "--scaffold-only"]);
    assert_exit(&output, 1, "\u{2717} ");
}

#[cfg(unix)]
#[test]
fn console_exits_1_when_force_would_follow_a_symlink() {
    let dir = console_project(AUTUMN_MANIFEST);
    let output = autumn(dir.path(), &["console", "--scaffold-only"]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    let playground = dir.path().join("src/bin/playground.rs");
    let target = dir.path().join("elsewhere.rs");
    std::fs::rename(&playground, &target).expect("move playground");
    std::os::unix::fs::symlink(&target, &playground).expect("symlink");
    let output = autumn(dir.path(), &["console", "--scaffold-only", "--force"]);
    assert_exit(
        &output,
        1,
        "\u{2717} src/bin/playground.rs is a symlink; refusing to --force through it.",
    );
}

#[test]
fn console_scaffold_only_exits_0_and_names_the_next_step() {
    let dir = console_project(AUTUMN_MANIFEST);
    let output = autumn(dir.path(), &["console", "--scaffold-only"]);
    assert_exit(
        &output,
        0,
        "\u{2713} Playground ready. Edit src/bin/playground.rs, then run `autumn console`.",
    );
    let output = autumn(dir.path(), &["console", "--scaffold-only", "--repl"]);
    assert_exit(&output, 0, "then run `autumn console --repl`.");
}

#[test]
fn console_carries_the_code_of_a_playground_that_does_not_build() {
    // A path dependency that does not exist fails cargo before it builds
    // anything, so the run is quick and has no network.
    let manifest = AUTUMN_MANIFEST.replace(
        "autumn-web = \"0.12\"",
        "autumn-web = { path = \"no-such-autumn-web\" }",
    );
    let dir = console_project(&manifest);
    let output = Command::new(env!("CARGO_BIN_EXE_autumn"))
        .args(["console"])
        .current_dir(dir.path())
        .env("CARGO_HOME", dir.path().join("cargo-home"))
        .env("CARGO_TARGET_DIR", dir.path().join("target"))
        .stdin(std::process::Stdio::null())
        .output()
        .expect("run autumn");
    // Cargo exits 101 when it cannot load the manifest.
    assert_exit(
        &output,
        101,
        "\u{2717} Playground exited with a non-zero status (101).",
    );
}
