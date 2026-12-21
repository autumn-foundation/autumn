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

/// A Postgres URL that refuses the connection at once.
const UNREACHABLE: &str = "postgres://u:p@127.0.0.1:1/db";

/// The last line of stderr.
fn last_line(output: &Output) -> String {
    stderr(output).lines().last().unwrap_or_default().to_owned()
}

/// A project with one migration that has an `up.sql` and a `down.sql`.
fn project() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().expect("tempdir");
    write_migration(tmp.path(), "20990101000000_create_posts", "SELECT 1;\n");
    tmp
}

/// A directory holding a `diesel` that reports a version and fails every
/// other command, and a `PATH` that finds it first.
#[cfg(unix)]
fn failing_diesel() -> (tempfile::TempDir, String) {
    use std::os::unix::fs::PermissionsExt as _;

    let bin = tempfile::tempdir().expect("tempdir");
    let diesel = bin.path().join("diesel");
    std::fs::write(
        &diesel,
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo \"diesel 2.2.0\"; exit 0; fi\nexit 3\n",
    )
    .expect("write diesel");
    std::fs::set_permissions(&diesel, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let path = format!("{}:/usr/bin:/bin", bin.path().display());
    (bin, path)
}

#[test]
fn down_on_an_unreachable_database_fails_the_preflight() {
    let tmp = project();
    let output = autumn(
        tmp.path(),
        &["migrate", "down", "--steps", "1"],
        &[("AUTUMN_DATABASE__URL", UNREACHABLE)],
    );
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).contains("\u{2717} Could not preflight rollback for control: "),
        "{}",
        describe(&output)
    );
}

#[test]
fn down_refuses_a_scope_directory() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(tmp.path().join("migrations")).expect("mkdir");
    let scoped = tmp
        .path()
        .join("migrations-control/20990101000000_create_posts");
    std::fs::create_dir_all(&scoped).expect("mkdir");
    std::fs::write(scoped.join("up.sql"), "SELECT 1;\n").expect("write up.sql");
    let output = autumn(
        tmp.path(),
        &["migrate", "down", "--steps", "1"],
        &[("AUTUMN_DATABASE__URL", UNREACHABLE)],
    );
    assert_fails(
        &output,
        1,
        "\u{2717} `autumn migrate down` reads migrations/ only, and migrations-control/ \
         exists.\n  It cannot revert a migration of that directory. Revert it by hand.\n",
    );
}

#[test]
fn baseline_on_an_unreachable_database_names_the_target() {
    let tmp = project();
    let output = autumn(
        tmp.path(),
        &["migrate", "baseline"],
        &[("AUTUMN_DATABASE__URL", UNREACHABLE)],
    );
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).contains("\u{274C} Baseline failed for control: "),
        "{}",
        describe(&output)
    );
}

#[test]
fn a_forced_baseline_on_an_unreachable_database_names_the_target() {
    let tmp = project();
    let output = autumn(
        tmp.path(),
        &["migrate", "baseline", "--force", "20990101000000"],
        &[("AUTUMN_DATABASE__URL", UNREACHABLE)],
    );
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).contains("\u{274C} Re-baseline failed for control: "),
        "{}",
        describe(&output)
    );
}

#[test]
fn status_on_sqlite_says_it_is_not_supported() {
    let tmp = project();
    let output = autumn(
        tmp.path(),
        &["migrate", "status"],
        &[("AUTUMN_DATABASE__URL", "sqlite://app.db")],
    );
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).contains("`autumn migrate status` is not supported under the SQLite"),
        "{}",
        describe(&output)
    );
}

#[test]
fn migrate_without_a_migrations_directory_exits_1() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let output = autumn(
        tmp.path(),
        &["migrate"],
        &[("AUTUMN_DATABASE__URL", UNREACHABLE)],
    );
    assert_fails(
        &output,
        1,
        "\u{2717} Migrations directory not found: migrations/\n  Create it with `diesel \
         setup` or `diesel migration generate <name>`.\n",
    );
}

#[test]
fn a_sharded_sqlite_topology_is_refused() {
    let tmp = project();
    std::fs::write(
        tmp.path().join("autumn.toml"),
        "[database]\nurl = \"sqlite://app.db\"\n\n[[database.shards]]\nname = \"eu\"\n\
         primary_url = \"postgres://u:p@127.0.0.1:1/eu\"\n",
    )
    .expect("write autumn.toml");
    let output = autumn(tmp.path(), &["migrate"], &[]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        last_line(&output).starts_with("\u{2717} SQLite deployments do not support sharding."),
        "{}",
        describe(&output)
    );
}

#[cfg(unix)]
#[test]
fn migrate_on_an_unreachable_database_reports_the_failed_target() {
    let tmp = project();
    let (_bin, path) = failing_diesel();
    let output = autumn(
        tmp.path(),
        &["migrate", "--with-maintenance"],
        &[("AUTUMN_DATABASE__URL", UNREACHABLE), ("PATH", &path)],
    );
    assert_fails(
        &output,
        1,
        "  \u{26A0}\u{FE0F}  Migration failed \u{2014} maintenance mode left ON for safety.\n      \
         Fix the migration then run `autumn migrate` to retry.\n      Run `autumn maintenance \
         off` to re-open traffic manually.\n",
    );
    assert!(
        stderr(&output).contains("\u{2717} control \u{2014} FAILED"),
        "{}",
        describe(&output)
    );
}

#[cfg(unix)]
#[test]
fn maintenance_that_cannot_be_written_exits_1() {
    let tmp = project();
    // The maintenance flag lives under `tmp/`; a file there blocks the directory.
    std::fs::write(tmp.path().join("tmp"), "").expect("write tmp");
    let (_bin, path) = failing_diesel();
    let output = autumn(
        tmp.path(),
        &["migrate", "--with-maintenance"],
        &[("AUTUMN_DATABASE__URL", UNREACHABLE), ("PATH", &path)],
    );
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        last_line(&output).starts_with("\u{274C} Failed to enable maintenance mode: "),
        "{}",
        describe(&output)
    );
}

// A SQLite build refuses a Postgres target before it runs `diesel`.
#[cfg(all(unix, not(feature = "sqlite")))]
#[test]
fn status_when_diesel_fails_names_the_directory() {
    let tmp = project();
    let (_bin, path) = failing_diesel();
    let output = autumn(
        tmp.path(),
        &["migrate", "status"],
        &[("AUTUMN_DATABASE__URL", UNREACHABLE), ("PATH", &path)],
    );
    assert_fails(
        &output,
        1,
        "\n\u{2717} Failed to check migration status for migrations.\n",
    );
}

#[test]
fn check_with_safe_migrations_exits_0() {
    let tmp = project();
    let output = autumn(tmp.path(), &["migrate", "check"], &[]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
    assert!(
        stderr(&output).contains("\u{2713} All 1 migration(s) are safe for a rolling deploy."),
        "{}",
        describe(&output)
    );
}

#[test]
fn check_with_an_empty_migrations_directory_exits_0() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(tmp.path().join("migrations")).expect("mkdir");
    let output = autumn(tmp.path(), &["migrate", "check"], &[]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
}

#[test]
fn an_unknown_shard_exits_1() {
    let tmp = project();
    let output = autumn(
        tmp.path(),
        &["migrate", "--shard", "eu"],
        &[("AUTUMN_DATABASE__URL", UNREACHABLE)],
    );
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).contains("\u{2717} Unknown shard \"eu\"."),
        "{}",
        describe(&output)
    );
}

#[test]
fn check_collisions_without_a_migrations_directory_exits_0() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let output = autumn(tmp.path(), &["migrate", "check-collisions"], &[]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
}

#[test]
fn check_collisions_with_unique_versions_exits_0() {
    let tmp = project();
    let output = autumn(tmp.path(), &["migrate", "check-collisions"], &[]);
    assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
}

#[test]
fn check_collisions_with_a_shared_version_exits_1() {
    let tmp = project();
    write_migration(tmp.path(), "20990101000000_create_comments", "SELECT 1;\n");
    let output = autumn(tmp.path(), &["migrate", "check-collisions"], &[]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
}
