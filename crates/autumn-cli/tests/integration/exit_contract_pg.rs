//! Pins the exit codes and stderr of `autumn config`, `flags` and
//! `experiments` when they fail before a query runs.
//!
//! These commands return their failure to one exit point in `main`. The
//! tests run the real binary with no database, so they hold the code and
//! the message a user sees: 1 with no database URL or a bad argument, 2
//! when the database cannot be reached. The `config`, `flags` and
//! `experiments` test binaries cover the failures that need a database.

use std::path::Path;
use std::process::{Command, Output};

/// A Postgres URL on a port that refuses at once.
const REFUSED: &str = "postgres://autumn@127.0.0.1:1/autumn";

const NO_URL: &str = "\u{2717} No database URL found.\n  Set database.primary_url (or \
                      database.url) in autumn.toml, autumn-<profile>.toml, or set \
                      AUTUMN_DATABASE__PRIMARY_URL / AUTUMN_DATABASE__URL / DATABASE_URL.\n";

fn autumn(dir: &Path, args: &[&str], database_url: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_autumn"));
    command
        .args(args)
        .current_dir(dir)
        .env_remove("AUTUMN_ENV")
        .env_remove("AUTUMN_PROFILE")
        .env_remove("DATABASE_URL")
        .stdin(std::process::Stdio::null());
    for (key, _) in std::env::vars() {
        if key.starts_with("AUTUMN_DATABASE__") {
            command.env_remove(key);
        }
    }
    if let Some(url) = database_url {
        command.env("DATABASE_URL", url);
    }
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

/// One invocation of each command that reaches the database.
const COMMANDS: &[&[&str]] = &[
    &["config", "list"],
    &["config", "get", "k"],
    &["config", "set", "k", "v"],
    &["config", "unset", "k"],
    &["config", "history", "k"],
    &["flags", "list"],
    &["flags", "enable", "k"],
    &["flags", "disable", "k"],
    &["flags", "set-rollout", "k", "50"],
    &["flags", "allow", "k", "actor-1"],
    &["experiments", "list"],
    &["experiments", "status", "e"],
    &["experiments", "set-weights", "e", "a=1,b=1"],
    &["experiments", "conclude", "e", "a"],
    &["experiments", "override", "e", "actor-1", "a"],
    &["experiments", "srm", "e"],
];

#[test]
fn each_command_without_a_database_url_exits_1() {
    let dir = tempfile::tempdir().expect("tempdir");
    for args in COMMANDS {
        let output = autumn(dir.path(), args, None);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{args:?}: {}",
            describe(&output)
        );
        assert_eq!(stderr(&output), NO_URL, "{args:?}");
    }
}

#[test]
fn each_command_that_cannot_reach_the_database_exits_2() {
    let dir = tempfile::tempdir().expect("tempdir");
    for args in COMMANDS {
        let output = autumn(dir.path(), args, Some(REFUSED));
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?}: {}",
            describe(&output)
        );
        let label = format!(
            "autumn {} {}: failed to connect to the database: ",
            args[0], args[1]
        );
        assert!(
            stderr(&output).contains(&label),
            "{args:?}: {}",
            describe(&output)
        );
    }
}

#[test]
fn experiments_set_weights_with_a_bad_spec_exits_1_before_it_connects() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = autumn(
        dir.path(),
        &["experiments", "set-weights", "e", "a=heavy"],
        Some(REFUSED),
    );
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert_eq!(
        stderr(&output),
        "autumn experiments set-weights: malformed weight spec \"a=heavy\": weight must be a \
         non-negative integer\n"
    );
}
