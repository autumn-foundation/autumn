//! Pins the exit codes and stderr of `autumn token`.
//!
//! The command returns its failure to one exit point in `main`. The tests
//! run the real binary with no database. On unix a stand-in `psql` script on
//! `PATH` plays the database, so each command and each way it can fail runs
//! without one.

use std::path::Path;
use std::process::{Command, Output};

const NO_URL: &str = "\u{2717} No database URL found.\n  Set database.primary_url (or \
                      database.url) in autumn.toml, autumn-<profile>.toml, or set \
                      AUTUMN_DATABASE__PRIMARY_URL / AUTUMN_DATABASE__URL / DATABASE_URL.\n";

const COMMANDS: [&[&str]; 4] = [
    &[
        "token",
        "issue",
        "user-1",
        "--name",
        "ci",
        "--scope",
        "posts:read",
    ],
    &["token", "list", "user-1"],
    &["token", "rotate", "raw-token"],
    &["token", "revoke", "raw-token"],
];

fn autumn(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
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
    for (key, value) in env {
        command.env(key, value);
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

#[test]
fn token_commands_exit_1_with_no_database_url() {
    let dir = tempfile::tempdir().expect("tempdir");
    for args in COMMANDS {
        let output = autumn(dir.path(), args, &[]);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{args:?}\n{}",
            describe(&output)
        );
        assert_eq!(stderr(&output), NO_URL, "{args:?}");
    }
}

#[cfg(unix)]
mod with_stub_psql {
    use super::*;

    /// A `psql` that answers `--version` and then exits 0, or 1 with
    /// `STUB_FAIL=query`. With `STUB_FAIL=spawn` it takes away its own
    /// execute bit on `--version`, so the next start of `psql` fails.
    const STUB_PSQL: &str = r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  if [ "$STUB_FAIL" = spawn ]; then PATH=/usr/bin:/bin chmod -x "$0"; fi
  echo "psql (stub) 16"
  exit 0
fi
if [ "$STUB_FAIL" = query ]; then echo "ERROR: stub query failed" >&2; exit 1; fi
exit 0
"#;

    struct Stub {
        dir: tempfile::TempDir,
        path: String,
    }

    impl Stub {
        fn new() -> Self {
            use std::os::unix::fs::PermissionsExt as _;
            let dir = tempfile::tempdir().expect("tempdir");
            let bin = dir.path().join("bin");
            std::fs::create_dir_all(&bin).expect("mkdir bin");
            let psql = bin.join("psql");
            std::fs::write(&psql, STUB_PSQL).expect("write psql");
            std::fs::set_permissions(&psql, std::fs::Permissions::from_mode(0o755))
                .expect("chmod psql");
            let path = format!(
                "{}:{}",
                bin.display(),
                std::env::var("PATH").unwrap_or_default()
            );
            Self { dir, path }
        }

        fn run(&self, args: &[&str], fail: Option<&str>) -> Output {
            let mut env = vec![
                ("PATH", self.path.as_str()),
                ("DATABASE_URL", "postgres://stub/db"),
            ];
            if let Some(step) = fail {
                env.push(("STUB_FAIL", step));
            }
            autumn(self.dir.path(), args, &env)
        }
    }

    #[test]
    fn issue_prints_only_the_token_on_stdout_and_exits_0() {
        let stub = Stub::new();
        let output = stub.run(COMMANDS[0], None);
        assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(stdout.lines().count(), 1, "{}", describe(&output));
        assert!(
            stderr(&output).ends_with("\u{2713} Token issued for principal: user-1\n"),
            "{}",
            describe(&output)
        );
    }

    #[test]
    fn each_command_exits_0_when_psql_succeeds() {
        let stub = Stub::new();
        for (args, done) in [
            (COMMANDS[1], "  Using psql (stub) 16\n"),
            (COMMANDS[2], "\u{2713} Token rotated.\n"),
            (COMMANDS[3], "\u{2713} Token revoked.\n"),
        ] {
            let output = stub.run(args, None);
            assert_eq!(
                output.status.code(),
                Some(0),
                "{args:?}\n{}",
                describe(&output)
            );
            assert!(
                stderr(&output).ends_with(done),
                "{args:?}\n{}",
                describe(&output)
            );
        }
    }

    #[test]
    fn each_command_exits_1_when_psql_fails() {
        let stub = Stub::new();
        for args in COMMANDS {
            let output = stub.run(args, Some("query"));
            assert_eq!(
                output.status.code(),
                Some(1),
                "{args:?}\n{}",
                describe(&output)
            );
            assert!(
                stderr(&output)
                    .ends_with("\u{2717} psql command failed. Check the output above.\n"),
                "{args:?}\n{}",
                describe(&output)
            );
            if args[1] != "list" {
                assert!(output.stdout.is_empty(), "{args:?}\n{}", describe(&output));
            }
        }
    }

    #[test]
    fn a_psql_that_cannot_start_exits_1() {
        let stub = Stub::new();
        // Only the stub is on `PATH`, so no other `psql` stands in for it.
        let bin = stub.dir.path().join("bin");
        let output = autumn(
            stub.dir.path(),
            COMMANDS[3],
            &[
                ("PATH", bin.to_str().expect("utf-8 path")),
                ("DATABASE_URL", "postgres://stub/db"),
                ("STUB_FAIL", "spawn"),
            ],
        );
        assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
        assert!(
            stderr(&output).contains("\u{2717} Failed to run psql: "),
            "{}",
            describe(&output)
        );
    }

    #[test]
    fn no_psql_on_path_exits_1() {
        let stub = Stub::new();
        let empty = stub.dir.path().join("empty");
        std::fs::create_dir_all(&empty).expect("mkdir empty");
        let output = autumn(
            stub.dir.path(),
            COMMANDS[1],
            &[
                ("PATH", empty.to_str().expect("utf-8 path")),
                ("DATABASE_URL", "postgres://stub/db"),
            ],
        );
        assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
        assert_eq!(
            stderr(&output),
            "\u{2717} psql not found on PATH.\n  Install PostgreSQL client tools \
             (e.g. `apt install postgresql-client`).\n"
        );
    }
}
