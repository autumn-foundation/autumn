//! Pins the exit codes and stderr of the `autumn migrate` failures that need
//! no database.
//!
//! `autumn migrate` returns these failures to one exit point in `main`. The
//! tests run the real binary in a temporary project, so they hold the code
//! and the last lines a user sees, whatever path the failure takes inside
//! the CLI.

use std::path::Path;
use std::process::{Command, Output};

/// Every variable that can give `autumn migrate` a database or a profile.
const CLEARED_ENV: &[&str] = &[
    "DATABASE_URL",
    "AUTUMN_DATABASE__URL",
    "AUTUMN_DATABASE__PRIMARY_URL",
    "AUTUMN_ENV",
    "AUTUMN_PROFILE",
];

fn autumn(dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_autumn"));
    command.args(args).current_dir(dir);
    for key in CLEARED_ENV {
        command.env_remove(key);
    }
    command.envs(envs.iter().copied());
    command.output().expect("run autumn")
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

fn write_migration(root: &Path, name: &str, up_sql: &str) {
    let dir = root.join("migrations").join(name);
    std::fs::create_dir_all(&dir).expect("mkdir migration");
    std::fs::write(dir.join("up.sql"), up_sql).expect("write up.sql");
    std::fs::write(dir.join("down.sql"), "SELECT 1;\n").expect("write down.sql");
}

fn assert_fails(output: &Output, code: i32, tail: &str) {
    assert_eq!(output.status.code(), Some(code), "{}", describe(output));
    assert!(stderr(output).ends_with(tail), "{}", describe(output));
}

#[test]
fn check_without_a_migrations_directory_exits_1() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let output = autumn(tmp.path(), &["migrate", "check"], &[]);
    assert_fails(
        &output,
        1,
        "\u{2717} Migrations directory not found: migrations/\n  Create it with `diesel \
         setup` or `diesel migration generate <name>`.\n",
    );
}

#[test]
fn check_with_an_unsafe_migration_exits_1() {
    let tmp = tempfile::tempdir().expect("tempdir");
    write_migration(
        tmp.path(),
        "20990101000000_drop_posts",
        "DROP TABLE posts;\n",
    );
    let output = autumn(tmp.path(), &["migrate", "check"], &[]);
    assert_fails(
        &output,
        1,
        "\u{2717} One or more migrations contain operations that are unsafe for a live \
         rolling deploy.\n  Review the findings above, apply the expand/contract pattern \
         where needed,\n  or coordinate a maintenance window before deploying these \
         migrations.\n",
    );
}

#[test]
fn a_malformed_dotenv_exits_1_before_any_database_work() {
    let tmp = tempfile::tempdir().expect("tempdir");
    write_migration(tmp.path(), "20990101000000_create_posts", "SELECT 1;\n");
    std::fs::write(tmp.path().join(".env"), "NOT A VALID LINE\n").expect("write .env");
    let output = autumn(tmp.path(), &["migrate"], &[]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    let err = stderr(&output);
    let last = err.lines().last().unwrap_or_default();
    assert!(
        last.starts_with("  \u{274C} .env: "),
        "{}",
        describe(&output)
    );
}

#[test]
fn migrate_without_a_database_url_exits_1_with_guidance() {
    let tmp = tempfile::tempdir().expect("tempdir");
    write_migration(tmp.path(), "20990101000000_create_posts", "SELECT 1;\n");
    let output = autumn(tmp.path(), &["migrate"], &[]);
    assert_fails(
        &output,
        1,
        "\u{2717} No database URL found.\n  Set database.primary_url (or database.url) in \
         autumn.toml, or set AUTUMN_DATABASE__PRIMARY_URL / AUTUMN_DATABASE__URL / \
         DATABASE_URL.\n",
    );
}

#[test]
fn down_in_production_without_confirmation_exits_1() {
    let tmp = tempfile::tempdir().expect("tempdir");
    write_migration(tmp.path(), "20990101000000_create_posts", "SELECT 1;\n");
    let output = autumn(
        tmp.path(),
        &["migrate", "down", "--steps", "1"],
        &[("AUTUMN_ENV", "prod")],
    );
    assert_fails(
        &output,
        1,
        "\u{2717} Production profile detected.\n  Rolling back migrations in production \
         requires explicit confirmation.\n  Re-run with --yes-i-mean-prod to proceed.\n",
    );
}

#[test]
fn status_without_the_diesel_cli_exits_1_with_install_steps() {
    let tmp = tempfile::tempdir().expect("tempdir");
    write_migration(tmp.path(), "20990101000000_create_posts", "SELECT 1;\n");
    let output = autumn(
        tmp.path(),
        &["migrate", "status"],
        &[
            ("AUTUMN_DATABASE__URL", "postgres://u:p@127.0.0.1:1/db"),
            ("PATH", "/nonexistent"),
        ],
    );
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).contains("\u{2717} diesel CLI not found on PATH.\n"),
        "{}",
        describe(&output)
    );
}

#[test]
fn new_with_a_bad_name_exits_2() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(tmp.path().join("migrations")).expect("mkdir");
    let output = autumn(tmp.path(), &["migrate", "new", "Bad-Name"], &[]);
    assert_fails(
        &output,
        2,
        "error: 'Bad-Name' is not a snake_case name starting with a letter (lowercase \
         letters, digits and single underscores)\n",
    );
}

#[test]
fn new_without_a_migrations_directory_exits_1() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let output = autumn(tmp.path(), &["migrate", "new", "add_posts"], &[]);
    assert_fails(
        &output,
        1,
        "\u{2717} Migrations directory not found: migrations/\n  Create it with `diesel \
         setup`.\n",
    );
}

#[test]
fn new_creates_the_migration_and_exits_0() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(tmp.path().join("migrations")).expect("mkdir");
    let output = autumn(tmp.path(), &["migrate", "new", "add_posts"], &[]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    let printed = String::from_utf8_lossy(&output.stdout);
    assert!(
        printed.trim_end().ends_with("_add_posts"),
        "{}",
        describe(&output)
    );
    assert!(
        !tmp.path()
            .join("migrations/.autumn-migrate-new.lock")
            .exists(),
        "the lock file is removed"
    );
}
