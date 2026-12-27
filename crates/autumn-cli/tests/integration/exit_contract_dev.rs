//! Pins the exit codes and stderr of `autumn dev`, `autumn dev --ui` and
//! the binary lookup `autumn serve` shares with them.
//!
//! Each command returns its result to one exit point in `main`. The tests
//! drive the real binary against small fixture apps, so they hold the code
//! and the message a user sees, whatever path the result takes inside the
//! CLI.

use std::path::PathBuf;
use std::process::{Command, Output};

/// A binary that prints nothing and exits 0.
const QUIET_MAIN: &str = "fn main() {}\n";

struct Project {
    root: tempfile::TempDir,
    dir: PathBuf,
}

impl Project {
    /// An empty directory: no `Cargo.toml`.
    fn empty() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let dir = root.path().join("app");
        std::fs::create_dir_all(&dir).expect("mkdir app");
        Self { root, dir }
    }

    /// A one-package workspace named `app`, with `src/main.rs` when `main`
    /// is given and a library only when it is not.
    fn app(main: Option<&str>) -> Self {
        Self::with_manifest("[workspace]\n", main)
    }

    fn with_manifest(workspace: &str, main: Option<&str>) -> Self {
        let project = Self::empty();
        std::fs::create_dir_all(project.dir.join("src")).expect("mkdir src");
        std::fs::write(
            project.dir.join("Cargo.toml"),
            format!(
                "[package]\nname = \"app\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n{workspace}"
            ),
        )
        .expect("write Cargo.toml");
        match main {
            Some(main) => std::fs::write(project.dir.join("src/main.rs"), main),
            None => std::fs::write(project.dir.join("src/lib.rs"), ""),
        }
        .expect("write source");
        project
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_autumn"));
        command
            .args(args)
            .current_dir(&self.dir)
            // An empty `CARGO_HOME` stops a user config from adding a triple or
            // a target directory the binary lookup would not expect.
            .env("CARGO_HOME", self.root.path().join("cargo-home"))
            .env("CARGO_TARGET_DIR", self.dir.join("target"))
            .env_remove("CARGO_BUILD_TARGET_DIR")
            .env_remove("CARGO_BUILD_TARGET")
            .env_remove("AUTUMN_ENV")
            .env_remove("AUTUMN_PROFILE")
            // Keep a daemon's pidfile, socket and log inside the fixture.
            .env("AUTUMN_RUNTIME_DIR", self.root.path().join("runtime"))
            .stdin(std::process::Stdio::null());
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("run autumn")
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

const NO_BINARY_HINT: &str = "\n  Hint: use -p <package> to specify the target package\n";

// ── autumn dev ───────────────────────────────────────────────────────

#[test]
fn dev_exits_1_when_cargo_metadata_fails() {
    let project = Project::empty();
    let output = project.run(&["dev"]);
    assert_exit(&output, 1, "\u{2717} Failed to read cargo metadata\n");
}

#[test]
fn dev_exits_1_with_a_hint_when_the_package_has_no_binary() {
    let project = Project::app(None);
    let output = project.run(&["dev"]);
    assert_exit(&output, 1, NO_BINARY_HINT);
}

#[test]
fn dev_exits_1_when_the_env_file_does_not_parse() {
    let project = Project::app(Some(QUIET_MAIN));
    std::fs::write(project.dir.join(".env"), "NOT A PAIR\n").expect("write .env");
    let output = project.run(&["dev"]);
    assert_exit(&output, 1, "  \u{274C} .env: ");
    assert!(
        stderr(&output).contains("expected KEY=VALUE"),
        "{}",
        describe(&output)
    );
}

#[test]
fn dev_ui_exits_1_when_there_is_no_ui_crate() {
    let project = Project::app(Some(QUIET_MAIN));
    let output = project.run(&["dev", "--ui"]);
    assert_exit(
        &output,
        1,
        "\u{2717} no UI crate found: add a `<app>-ui` workspace member, or set \
         `ui_package` under [dev] in autumn.toml\n",
    );
}

#[test]
fn dev_ui_exits_1_with_a_hint_when_the_ui_crate_has_no_binary() {
    let project = Project::with_manifest("[workspace]\nmembers = [\"app-ui\"]\n", Some(QUIET_MAIN));
    let ui = project.dir.join("app-ui");
    std::fs::create_dir_all(ui.join("src")).expect("mkdir app-ui");
    std::fs::write(
        ui.join("Cargo.toml"),
        "[package]\nname = \"app-ui\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
    )
    .expect("write app-ui manifest");
    std::fs::write(ui.join("src/lib.rs"), "").expect("write app-ui lib");
    let output = project.run(&["dev", "--ui"]);
    assert_exit(
        &output,
        1,
        "\n  Hint: give `app-ui` a binary that calls `autumn_ui::preview::run(catalogue())`\n",
    );
}

// ── autumn serve ─────────────────────────────────────────────────────

#[test]
fn serve_exits_1_with_a_hint_when_the_package_has_no_binary() {
    let project = Project::app(None);
    let output = project.run(&["serve"]);
    assert_exit(&output, 1, NO_BINARY_HINT);
}

#[cfg(unix)]
#[test]
fn serve_daemon_exits_1_with_a_hint_when_the_package_has_no_binary() {
    let project = Project::app(None);
    let output = project.run(&["serve", "--daemon"]);
    assert_exit(&output, 1, NO_BINARY_HINT);
}

#[test]
fn serve_runs_the_built_binary_and_returns_its_exit_code() {
    let project = Project::app(Some(
        "fn main() { eprintln!(\"fixture app ran\"); std::process::exit(3); }\n",
    ));
    let output = project.run(&["serve"]);
    assert_exit(&output, 3, "fixture app ran");
}

// ── a running `autumn dev` (unix: it stops on SIGINT) ────────────────

#[cfg(unix)]
mod running {
    use super::{Project, QUIET_MAIN};
    use std::io::{BufRead as _, BufReader};
    use std::process::{Child, Stdio};
    use std::sync::mpsc;
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(180);

    /// Start `autumn dev` and return it once it watches for changes, with
    /// the rest of its stderr.
    fn start(project: &Project) -> (Child, mpsc::Receiver<String>) {
        start_with(project, &["dev"])
    }

    /// Start `autumn` with `args` and return it once it watches for changes.
    fn start_with(project: &Project, args: &[&str]) -> (Child, mpsc::Receiver<String>) {
        let mut child = project
            .command(args)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn autumn dev");
        let stderr = child.stderr.take().expect("stderr");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        wait_for(&rx, "Watching for changes");
        (child, rx)
    }

    fn wait_for(rx: &mpsc::Receiver<String>, needle: &str) -> Vec<String> {
        let mut seen = Vec::new();
        loop {
            match rx.recv_timeout(WAIT) {
                Ok(line) => {
                    let found = line.contains(needle);
                    seen.push(line);
                    if found {
                        return seen;
                    }
                }
                Err(e) => panic!("no `{needle}` ({e}):\n{}", seen.join("\n")),
            }
        }
    }

    fn wait_exit(child: &mut Child) -> Option<i32> {
        let deadline = std::time::Instant::now() + WAIT;
        loop {
            if let Some(status) = child.try_wait().expect("try_wait") {
                return status.code();
            }
            if std::time::Instant::now() > deadline {
                let _ = child.kill();
                panic!("autumn dev did not exit");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    #[test]
    fn dev_exits_0_on_ctrl_c() {
        let project = Project::app(Some(QUIET_MAIN));
        let (mut child, _rx) = start(&project);
        let status = std::process::Command::new("kill")
            .args(["-INT", &child.id().to_string()])
            .status()
            .expect("run kill");
        assert!(status.success());
        assert_eq!(wait_exit(&mut child), Some(0));
    }

    #[test]
    fn dev_ui_runs_the_preview_and_exits_0_on_ctrl_c() {
        let project =
            Project::with_manifest("[workspace]\nmembers = [\"app-ui\"]\n", Some(QUIET_MAIN));
        let ui = project.dir.join("app-ui");
        std::fs::create_dir_all(ui.join("src")).expect("mkdir app-ui");
        std::fs::write(
            ui.join("Cargo.toml"),
            "[package]\nname = \"app-ui\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
        )
        .expect("write app-ui manifest");
        std::fs::write(ui.join("src/main.rs"), QUIET_MAIN).expect("write app-ui main");
        let (mut child, _rx) = start_with(&project, &["dev", "--ui"]);
        let status = std::process::Command::new("kill")
            .args(["-INT", &child.id().to_string()])
            .status()
            .expect("run kill");
        assert!(status.success());
        assert_eq!(wait_exit(&mut child), Some(0));
    }

    #[test]
    fn dev_exits_1_when_a_restart_finds_a_broken_env_file() {
        let project = Project::app(Some(QUIET_MAIN));
        let (mut child, rx) = start(&project);
        // Leave the start-up second behind, so the edit reads as a change.
        std::thread::sleep(Duration::from_millis(1100));
        std::fs::write(project.dir.join(".env"), "NOT A PAIR\n").expect("write .env");
        std::fs::write(
            project.dir.join("src/main.rs"),
            "fn main() { let _ = 1; }\n",
        )
        .expect("edit main.rs");
        let seen = wait_for(&rx, ".env: ");
        assert_eq!(wait_exit(&mut child), Some(1), "{}", seen.join("\n"));
    }
}
