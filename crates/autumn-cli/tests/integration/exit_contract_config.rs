//! Pins the exit code and stderr of each command that reads `autumn.toml`
//! or `.env` through the shared config resolvers, when that file exists but
//! cannot be used.
//!
//! The resolvers return the error to the command, and the command returns it
//! to one exit point in `main`. Each message is the one the resolver printed
//! before it did, so the tests hold that text whatever path it takes.

use std::path::Path;
use std::process::{Command, Output};

const BROKEN_TOML: &str = "this is not = = toml\n";

/// A project directory: a `Cargo.toml`, so the schema commands accept it.
fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"config-fixture\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n\
         [dependencies]\nautumn-web = \"0.12\"\n\n[workspace]\n",
    )
    .expect("write Cargo.toml");
    std::fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    std::fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").expect("write main.rs");
    dir
}

fn autumn(dir: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_autumn"));
    command
        .args(args)
        .current_dir(dir)
        .env_remove("AUTUMN_ENV")
        .env_remove("AUTUMN_PROFILE")
        .env_remove("AUTUMN_MANIFEST_DIR")
        .env_remove("AUTUMN_DOTENV")
        .env_remove("DATABASE_URL")
        .stdin(std::process::Stdio::null());
    for (key, _) in std::env::vars() {
        if key.starts_with("AUTUMN_DATABASE__") {
            command.env_remove(key);
        }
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

fn assert_exit(output: &Output, code: i32, needle: &str) {
    assert_eq!(output.status.code(), Some(code), "{}", describe(output));
    assert!(stderr(output).contains(needle), "{}", describe(output));
}

/// Run `args` in a project whose `autumn.toml` does not parse, and check the
/// resolver's message and exit 1.
fn refuses_a_broken_autumn_toml(args: &[&str]) {
    let dir = project();
    std::fs::write(dir.path().join("autumn.toml"), BROKEN_TOML).expect("write autumn.toml");
    let output = autumn(dir.path(), args);
    assert_exit(&output, 1, "\u{2717} Failed to parse ");
    assert!(
        stderr(&output).contains("autumn.toml: "),
        "{}",
        describe(&output)
    );
}

#[test]
fn migrate_refuses_a_broken_autumn_toml() {
    refuses_a_broken_autumn_toml(&["migrate", "status"]);
}

#[test]
fn db_create_refuses_a_broken_autumn_toml() {
    refuses_a_broken_autumn_toml(&["db", "create"]);
}

#[test]
fn db_pull_refuses_a_broken_autumn_toml() {
    refuses_a_broken_autumn_toml(&["db", "pull"]);
}

#[test]
fn db_backup_refuses_a_broken_autumn_toml() {
    refuses_a_broken_autumn_toml(&["db", "backup"]);
}

#[test]
fn db_replica_refuses_a_broken_autumn_toml() {
    refuses_a_broken_autumn_toml(&["db", "replica", "status"]);
}

#[test]
fn test_refuses_a_broken_autumn_toml() {
    refuses_a_broken_autumn_toml(&["test"]);
}

#[test]
fn schema_migrate_refuses_a_broken_autumn_toml() {
    refuses_a_broken_autumn_toml(&["schema", "migrate"]);
}

#[test]
fn schema_pull_refuses_a_broken_autumn_toml() {
    refuses_a_broken_autumn_toml(&["schema", "pull"]);
}

#[test]
fn schema_doctor_refuses_a_broken_autumn_toml() {
    refuses_a_broken_autumn_toml(&["schema", "doctor"]);
}

#[test]
fn shard_move_slot_refuses_a_broken_autumn_toml() {
    refuses_a_broken_autumn_toml(&[
        "shard",
        "move-slot",
        "--from",
        "a",
        "--to",
        "b",
        "--table",
        "items",
        "--tenant",
        "t1",
    ]);
}

#[test]
fn aeo_dns_refuses_a_broken_autumn_toml() {
    refuses_a_broken_autumn_toml(&["aeo", "dns"]);
}

#[test]
fn generate_refuses_a_broken_autumn_toml() {
    refuses_a_broken_autumn_toml(&["generate", "migration", "add_things"]);
}

#[test]
fn an_unreadable_profile_overlay_is_refused() {
    let dir = project();
    // A directory where the overlay file goes: it exists, but it cannot be read.
    std::fs::create_dir_all(dir.path().join("autumn-dev.toml")).expect("mkdir overlay");
    let output = autumn(dir.path(), &["db", "create"]);
    assert_exit(&output, 1, "\u{2717} Failed to read ");
    assert!(
        stderr(&output).contains("autumn-dev.toml: "),
        "{}",
        describe(&output)
    );
}

#[test]
fn a_broken_env_file_is_refused() {
    let dir = project();
    std::fs::write(dir.path().join(".env"), "NOT A PAIR\n").expect("write .env");
    let output = autumn(dir.path(), &["db", "create"]);
    assert_exit(&output, 1, "  \u{274C} .env: ");
}

#[test]
fn a_malformed_shard_is_refused() {
    let dir = project();
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[database]\nprimary_url = \"postgres://127.0.0.1:1/app\"\n\n\
         [[database.shards]]\nprimary_url = \"postgres://127.0.0.1:1/s\"\n",
    )
    .expect("write autumn.toml");
    let output = autumn(dir.path(), &["migrate", "status"]);
    assert_exit(&output, 1, "\u{2717} ");
    assert!(stderr(&output).contains("name"), "{}", describe(&output));
}

#[test]
fn db_grants_refuses_a_broken_autumn_toml() {
    let dir = project();
    std::fs::write(dir.path().join("autumn.toml"), BROKEN_TOML).expect("write autumn.toml");
    std::fs::write(
        dir.path().join("boundaries.toml"),
        "[boundaries.app]\nmodules = [\"app\"]\nrole = \"app_role\"\n",
    )
    .expect("write boundaries.toml");
    let output = autumn(dir.path(), &["db", "grants"]);
    assert_exit(&output, 1, "\u{2717} Failed to parse ");
    assert!(
        !stderr(&output).contains("autumn db grants:"),
        "{}",
        describe(&output)
    );
}

#[test]
fn generate_controller_refuses_a_broken_autumn_toml() {
    // The controller generator reads no database setting. Its plan still
    // records the backend, so the run stops on the config.
    refuses_a_broken_autumn_toml(&["generate", "controller", "pages", "home"]);
}

#[test]
fn a_dry_run_refuses_a_broken_autumn_toml() {
    refuses_a_broken_autumn_toml(&["generate", "controller", "pages", "home", "--dry-run"]);
}

#[test]
fn schema_snapshot_refuses_a_broken_autumn_toml() {
    let dir = project();
    std::fs::write(dir.path().join("autumn.toml"), BROKEN_TOML).expect("write autumn.toml");
    std::fs::create_dir_all(dir.path().join("src/models")).expect("mkdir models");
    std::fs::write(dir.path().join("src/models/mod.rs"), "").expect("write models");
    let output = autumn(dir.path(), &["schema", "snapshot", "--stdout"]);
    assert_exit(&output, 1, "\u{2717} Failed to parse ");
}

#[test]
fn schema_diff_refuses_a_broken_autumn_toml() {
    let dir = project();
    std::fs::write(dir.path().join("autumn.toml"), BROKEN_TOML).expect("write autumn.toml");
    std::fs::create_dir_all(dir.path().join("src/models")).expect("mkdir models");
    std::fs::write(dir.path().join("src/models/mod.rs"), "").expect("write models");
    let output = autumn(dir.path(), &["schema", "diff"]);
    assert_exit(&output, 1, "\u{2717} Failed to parse ");
}

#[test]
fn destroy_migration_refuses_a_malformed_shard() {
    let dir = project();
    let generated = autumn(dir.path(), &["generate", "migration", "add_things"]);
    assert_eq!(generated.status.code(), Some(0), "{}", describe(&generated));
    // The backend reads only the primary URL, so the shard list is read
    // first when destroy asks whether the migration was applied.
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[[database.shards]]\nprimary_url = \"postgres://127.0.0.1:1/s\"\n",
    )
    .expect("write autumn.toml");
    let output = autumn(dir.path(), &["destroy", "migration", "add_things"]);
    assert_exit(&output, 1, "\u{2717} ");
    assert!(stderr(&output).contains("name"), "{}", describe(&output));
    assert!(
        !stderr(&output).contains("Error: "),
        "{}",
        describe(&output)
    );
}
