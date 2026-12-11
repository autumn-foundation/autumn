//! Exit codes and messages of `autumn fleet`, through the real binary.
//!
//! Every failure prints `✗ <message>` after the banner and exits 1. The
//! default (Postgres) build only names the `SQLite` build. The `SQLite` build
//! also runs the refusals that come before any database is opened:
//!
//!   `cargo test -p autumn-cli --no-default-features --features sqlite --test cli_tests exit_contract_fleet`

use std::path::Path;
use std::process::{Command, Output};

const BANNER: &str = "\u{1F342} autumn fleet\n\n";

fn autumn(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_autumn"))
        .args(args)
        .current_dir(dir)
        .env("AUTUMN_ENV", "dev")
        .env("AUTUMN_MANIFEST_DIR", dir)
        .output()
        .expect("failed to run autumn")
}

/// Asserts exit 1 and that stderr is the banner, then exactly `message`.
fn assert_fails_with(output: &Output, message: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "stderr:\n{stderr}");
    assert_eq!(stderr, format!("{BANNER}\u{2717} {message}\n"));
}

#[cfg(not(feature = "sqlite"))]
#[test]
fn exit_contract_fleet_postgres_build_names_the_sqlite_build() {
    let tmp = tempfile::tempdir().unwrap();
    assert_fails_with(
        &autumn(tmp.path(), &["fleet", "list"]),
        "`autumn fleet` needs the SQLite build of the CLI.\n  Install it with \
         `cargo install autumn-cli --no-default-features --features sqlite`, or build it \
         with `cargo build -p autumn-cli --no-default-features --features sqlite`.",
    );
}

#[cfg(feature = "sqlite")]
mod sqlite {
    use super::{assert_fails_with, autumn};

    /// An app directory with `autumn.toml`. `fleet` is the `[database.fleet]`
    /// section, or empty for none. The fleet root is `fleet/` and is made
    /// when `make_root` is true.
    fn app(fleet: &str, make_root: bool) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("autumn.toml"),
            format!(
                "[database]\nurl = \"sqlite://{}\"\n\n{fleet}",
                tmp.path().join("control.db").display()
            ),
        )
        .unwrap();
        if make_root {
            std::fs::create_dir(tmp.path().join("fleet")).unwrap();
        }
        tmp
    }

    const FLEET: &str = "[database.fleet]\nmode = \"tenant\"\nroot = \"fleet\"\n";

    #[test]
    fn exit_contract_fleet_without_a_fleet_section() {
        let tmp = app("", false);
        assert_fails_with(
            &autumn(tmp.path(), &["fleet", "list"]),
            "No [database.fleet] section is configured.\n  Add one to autumn.toml, or set \
             AUTUMN_DATABASE__FLEET__MODE and AUTUMN_DATABASE__FLEET__ROOT.",
        );
    }

    #[test]
    fn exit_contract_fleet_with_a_missing_root() {
        let tmp = app(FLEET, false);
        assert_fails_with(
            &autumn(tmp.path(), &["fleet", "list"]),
            "database.fleet.root fleet does not exist.\n  Run this command from the app \
             directory. For a new volume, create the directory first.",
        );
    }

    #[test]
    fn exit_contract_fleet_delete_without_force() {
        let tmp = app(FLEET, true);
        let output = autumn(tmp.path(), &["fleet", "delete", "tenant:acme"]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "stderr:\n{stderr}");
        assert!(
            stderr.starts_with(&format!(
                "{}\u{2717} Delete stopped: this removes ",
                super::BANNER
            )),
            "{stderr}"
        );
        assert!(
            stderr.ends_with(
                " and its data (dev profile).\n  Run again with --force. To keep a copy, run \
                 `autumn fleet backup` first.\n"
            ),
            "{stderr}"
        );
    }

    #[test]
    fn exit_contract_fleet_restore_without_force() {
        let tmp = app(FLEET, true);
        assert_fails_with(
            &autumn(tmp.path(), &["fleet", "restore", "tenant:acme"]),
            "Restore stopped: this replaces the database file of tenant:acme with its replica \
             (dev profile).\n  Run again with --force.",
        );
    }

    #[test]
    fn exit_contract_fleet_with_a_bad_key() {
        let tmp = app(FLEET, true);
        let output = autumn(tmp.path(), &["fleet", "backup", "nope", "out.db"]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "stderr:\n{stderr}");
        assert!(
            stderr.starts_with(&format!(
                "{}\u{2717} \"nope\" is not a database name of this fleet: ",
                super::BANNER
            )),
            "{stderr}"
        );
        assert!(
            stderr.ends_with(
                "\n  Write tenant:<id> or slot:<nnnnn>, as `autumn fleet list` prints it.\n"
            ),
            "{stderr}"
        );
    }
}
