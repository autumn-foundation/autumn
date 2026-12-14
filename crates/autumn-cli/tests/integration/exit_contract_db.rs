//! Pins the exit codes and stderr of the `autumn db` commands.
//!
//! These commands return their failures to one exit point in `main`. The
//! tests drive the real binary in an empty directory, or against a small
//! fixture app for `autumn db retention`, so they hold the code and the
//! message a user sees, whatever path the failure takes inside the CLI.

use std::path::Path;
use std::process::{Command, Output};

const NO_URL: &str = "\u{2717} No database URL found.\n  Set database.primary_url (or \
                      database.url) in autumn.toml, or set AUTUMN_DATABASE__PRIMARY_URL / \
                      AUTUMN_DATABASE__URL / DATABASE_URL.\n";

/// The retention fixture binary. `FIXTURE_MODE` selects what it does:
/// `exit:<n>` exits with `n` and prints no report, `bad-report` prints a
/// report line that is not JSON, `report:<n>` prints an empty report and
/// exits with `n`.
const RETENTION_MAIN: &str = r#"fn main() {
    let mode = std::env::var("FIXTURE_MODE").unwrap_or_default();
    if let Some(code) = mode.strip_prefix("exit:") {
        std::process::exit(code.parse().unwrap());
    }
    if mode == "bad-report" {
        println!("AUTUMN_DB_RETENTION_REPORT=not json");
    }
    if let Some(code) = mode.strip_prefix("report:") {
        println!("AUTUMN_DB_RETENTION_REPORT=[]");
        std::process::exit(code.parse().unwrap());
    }
}
"#;

fn autumn_in(dir: &Path, args: &[&str], mode: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_autumn"));
    command
        .args(args)
        .current_dir(dir)
        // An empty `CARGO_HOME` stops a user config from adding a triple or a
        // target directory the binary lookup would not expect.
        .env("CARGO_HOME", dir.join("cargo-home"))
        .env("CARGO_TARGET_DIR", dir.join("target"))
        .env_remove("CARGO_BUILD_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET")
        .env("FIXTURE_MODE", mode);
    for (key, _) in std::env::vars_os() {
        let key = key.to_string_lossy();
        if key == "DATABASE_URL"
            || key.starts_with("AUTUMN_DATABASE")
            || key.starts_with("AUTUMN_REPLICATION")
            || key.starts_with("AUTUMN_BACKUP")
            || key == "AUTUMN_ENV"
            || key == "AUTUMN_PROFILE"
        {
            command.env_remove(key.as_ref());
        }
    }
    command.output().expect("run autumn")
}

fn autumn(args: &[&str]) -> (tempfile::TempDir, Output) {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn_in(dir.path(), args, "");
    (dir, output)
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

fn assert_stderr(output: &Output, code: i32, expected: &str) {
    assert_eq!(output.status.code(), Some(code), "{}", describe(output));
    assert_eq!(stderr(output), expected, "{}", describe(output));
}

#[test]
fn db_create_without_a_url_exits_1() {
    let (_dir, output) = autumn(&["db", "create"]);
    assert_stderr(&output, 1, &format!("\u{1F342} autumn db\n\n{NO_URL}"));
}

#[test]
fn db_pull_without_a_url_exits_1() {
    let (_dir, output) = autumn(&["db", "pull"]);
    assert_stderr(&output, 1, &format!("\u{1F342} autumn db pull\n\n{NO_URL}"));
}

#[test]
fn db_backup_without_a_url_exits_1() {
    let (_dir, output) = autumn(&["db", "backup"]);
    assert_stderr(
        &output,
        1,
        &format!("\u{1F342} autumn db backup\n\n{NO_URL}"),
    );
}

#[test]
fn db_backup_with_an_unknown_format_exits_2() {
    let (_dir, output) = autumn(&["db", "backup", "--format", "bogus"]);
    assert_stderr(
        &output,
        2,
        "\u{2717} unknown backup format \"bogus\" (expected `custom` or `plain`)\n",
    );
}

#[test]
fn db_restore_of_a_missing_artifact_exits_1() {
    let (_dir, output) = autumn(&["db", "restore", "nope.dump"]);
    assert_stderr(
        &output,
        1,
        "\u{1F342} autumn db restore\n\n\u{2717} Cannot restore: nope.dump does not exist\n",
    );
}

#[test]
fn db_offsite_list_without_a_destination_exits_1() {
    let (_dir, output) = autumn(&["db", "offsite", "list"]);
    assert_stderr(
        &output,
        1,
        "\u{1F342} autumn db offsite list\n\n\u{2717} No offsite destination is configured.\n  \
         Add a [backup.offsite] section (with [backup.offsite.s3] bucket/region/endpoint and \
         *_env credential indirection) to autumn.toml, or set AUTUMN_BACKUP__OFFSITE__* env \
         vars.\n",
    );
}

#[test]
fn db_replica_status_without_replication_exits_1() {
    let (_dir, output) = autumn(&["db", "replica", "status"]);
    assert_stderr(
        &output,
        1,
        "\u{1F342} autumn db replica\n\n\u{2717} No [replication] section is configured.\n  \
         Add one (with [replication.s3] bucket/region/endpoint and *_env credential \
         indirection, or a `path` directory) to autumn.toml, or set AUTUMN_REPLICATION__* \
         env vars.\n",
    );
}

#[test]
fn db_grants_without_boundaries_exits_1() {
    let (_dir, output) = autumn(&["db", "grants"]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    let err = stderr(&output);
    assert!(
        err.starts_with("\u{2717} autumn db grants: cannot read boundaries.toml: ")
            && err.ends_with('\n')
            && err.lines().count() == 1,
        "{}",
        describe(&output)
    );
}

#[test]
fn db_scrub_outside_a_project_exits_1() {
    let (_dir, output) = autumn(&["db", "scrub"]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).starts_with(
            "\u{1F342} autumn db scrub\n\n\u{2717} No `src/` tree was found, so the scrub \
             cannot tell which columns are #[encrypted].\n"
        ),
        "{}",
        describe(&output)
    );
    assert!(output.stdout.is_empty(), "{}", describe(&output));
}

/// A malformed `.env` stops each command that reads it, with its location.
#[test]
fn a_malformed_dotenv_exits_1_and_names_the_line() {
    for (args, banner) in [
        (&["db", "backup"][..], "autumn db backup"),
        (&["db", "offsite", "list"][..], "autumn db offsite list"),
        (&["db", "replica", "status"][..], "autumn db replica"),
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join(".env"), "BAD LINE\n").expect("write .env");
        let output = autumn_in(dir.path(), args, "");
        assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
        let err = stderr(&output);
        assert!(
            err.starts_with(&format!("\u{1F342} {banner}\n\n  \u{274C} .env: "))
                && err.ends_with(".env:1: expected KEY=VALUE, found `BAD LINE`\n"),
            "{args:?}: {}",
            describe(&output)
        );
    }
}

/// `db scrub` reads `.env` after it scans `src/`, and prints the same `.env`
/// line as the other `autumn db` commands.
#[test]
fn db_scrub_with_a_malformed_dotenv_prints_the_shared_dotenv_line() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(dir.path().join("src")).expect("mkdir src");
    std::fs::write(dir.path().join(".env"), "BAD LINE\n").expect("write .env");
    let output = autumn_in(dir.path(), &["db", "scrub", "--check"], "");
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    let err = stderr(&output);
    assert!(
        err.starts_with("\u{1F342} autumn db scrub\n\n")
            && err.contains("\n  \u{274C} .env: ")
            && err.ends_with(".env:1: expected KEY=VALUE, found `BAD LINE`\n"),
        "{}",
        describe(&output)
    );
    assert!(output.stdout.is_empty(), "{}", describe(&output));
}

#[test]
fn db_retention_purge_against_prod_is_refused() {
    let (_dir, output) = autumn(&["db", "retention", "--purge", "--profile", "prod"]);
    assert_stderr(
        &output,
        1,
        "\u{1F342} autumn db retention\n\n\u{2717} Refusing to purge framework data against \
         the \"prod\" profile.\n  The configured [retention] policy already runs \
         automatically inside the app; re-run with --force if you really mean to purge now.\n",
    );
}

struct RetentionApp {
    root: tempfile::TempDir,
}

impl RetentionApp {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(root.path().join("src")).expect("mkdir src");
        std::fs::write(
            root.path().join("Cargo.toml"),
            "[package]\nname = \"exit_contract_db_fixture\"\nversion = \"0.0.0\"\n\
             edition = \"2021\"\n\n[workspace]\n",
        )
        .expect("write Cargo.toml");
        std::fs::write(root.path().join("src/main.rs"), RETENTION_MAIN).expect("write main.rs");
        Self { root }
    }

    fn retention(&self, mode: &str) -> Output {
        autumn_in(self.root.path(), &["db", "retention"], mode)
    }
}

#[test]
fn db_retention_carries_the_app_exit_code_and_its_report() {
    let app = RetentionApp::new();

    let output = app.retention("exit:3");
    assert_eq!(output.status.code(), Some(3), "{}", describe(&output));
    assert!(
        stderr(&output).contains(
            "Failed to find the retention report in the binary's output.\nLast output from the \
             app:\n"
        ),
        "{}",
        describe(&output)
    );

    // An app that exits 0 without the report never looks like a success.
    let output = app.retention("");
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).contains("Failed to find the retention report in the binary's output."),
        "{}",
        describe(&output)
    );

    let output = app.retention("bad-report");
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    let err = stderr(&output);
    assert!(
        err.contains("\nFailed to parse the retention report JSON: ")
            && err.ends_with("\nRaw output: AUTUMN_DB_RETENTION_REPORT=not json\n\n"),
        "{}",
        describe(&output)
    );

    let output = app.retention("report:4");
    assert_eq!(output.status.code(), Some(4), "{}", describe(&output));

    let output = app.retention("report:0");
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
}
