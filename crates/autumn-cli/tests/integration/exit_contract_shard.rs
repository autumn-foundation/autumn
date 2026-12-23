//! Pins the exit codes and stderr of `autumn shard move-slot`.
//!
//! The command returns its failure to one exit point in `main`. The tests
//! run the real binary in a directory whose `autumn.toml` names two shards.
//! On unix a stand-in `psql` script on `PATH` plays both shards, so each
//! step of a move, and each way it can fail, runs without a database.

use std::path::Path;
use std::process::{Command, Output};

const TWO_SHARDS: &str = r#"
[[database.shards]]
name = "a"
primary_url = "postgres://stub/src"

[[database.shards]]
name = "b"
primary_url = "postgres://stub/dst"
"#;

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

fn assert_fails(output: &Output, prefix: &str) {
    assert_eq!(output.status.code(), Some(1), "{}", describe(output));
    assert!(stderr(output).contains(prefix), "{}", describe(output));
}

fn move_slot(dir: &Path, extra: &[&str], env: &[(&str, &str)]) -> Output {
    let mut args = vec!["shard", "move-slot", "--table", "items", "--tenant", "t1"];
    args.extend_from_slice(extra);
    let mut command = Command::new(env!("CARGO_BIN_EXE_autumn"));
    command
        .args(&args)
        .current_dir(dir)
        .env_remove("AUTUMN_ENV")
        .env_remove("AUTUMN_PROFILE")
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

fn shard_dir(toml: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("autumn.toml"), toml).expect("write autumn.toml");
    dir
}

#[test]
fn move_slot_refuses_bad_arguments_before_it_runs_psql() {
    let dir = shard_dir(TWO_SHARDS);
    for (args, prefix) in [
        (
            &["--from", "a", "--to", "a"][..],
            "\u{2717} --from and --to must be different shards",
        ),
        (
            &["--from", "a", "--to", "b", "--key-column", "a.b.c"],
            "\u{2717} --key-column \"a.b.c\" must be a plain or schema-qualified SQL identifier \
             (e.g. `bookmarks` or `public.bookmarks`)",
        ),
        (
            &["--from", "a", "--to", "b", "--id-column", "id;drop"],
            "\u{2717} --id-column \"id;drop\" must be a plain or schema-qualified SQL identifier \
             ([A-Za-z_][A-Za-z0-9_]* parts)",
        ),
        (
            &["--from", "a", "--to", "zz"],
            "\u{2717} unknown shard \"zz\". Known shards: a, b",
        ),
    ] {
        let output = move_slot(dir.path(), args, &[]);
        assert_fails(&output, prefix);
    }
}

#[test]
fn move_slot_refuses_two_names_for_one_database() {
    let dir = shard_dir(&TWO_SHARDS.replace("postgres://stub/dst", "postgres://stub/src"));
    let output = move_slot(dir.path(), &["--from", "a", "--to", "b"], &[]);
    assert_fails(
        &output,
        "\u{2717} --from and --to resolve to the same database URL",
    );
}

#[test]
fn move_slot_refuses_a_shard_with_no_url() {
    let dir = shard_dir("[[database.shards]]\nname = \"a\"\n");
    let output = move_slot(dir.path(), &["--from", "a", "--to", "b"], &[]);
    assert_eq!(output.status.code(), Some(1), "{}", describe(&output));
    assert!(
        stderr(&output).contains("\u{2717} "),
        "{}",
        describe(&output)
    );
}

#[cfg(unix)]
mod with_stub_psql {
    use super::*;

    /// A `psql` that plays two shards from files in `$STUB_DIR`.
    ///
    /// The source holds `$STUB_ROWS` rows (default 2). The destination holds
    /// them once a copy ran, or from the start with `STUB_DST_HAS=1`. After a
    /// delete the source holds `$STUB_LEFT` rows (default 0). `STUB_FAIL`
    /// names one step that fails: `query`, `copy`, `lose`, `seq` or `delete`.
    const STUB_PSQL: &str = r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo "psql (stub) 16"; exit 0; fi
url="$1"; shift
all="$*"
rows="${STUB_ROWS:-2}"
fp() { i=1; while [ "$i" -le "$rows" ]; do echo "fp$i$1"; i=$((i+1)); done; }
case "$all" in
  *"-At"*)
    if [ "$STUB_FAIL" = query ]; then echo "ERROR: stub query failed" >&2; exit 1; fi
    case "$all" in
      *"count(*)"*)
        if [ -f "$STUB_DIR/deleted" ]; then echo "${STUB_LEFT:-0}"; else echo "$rows"; fi ;;
      *"'|'"*) i=1; while [ "$i" -le "$rows" ]; do echo "fp$i|$i"; i=$((i+1)); done ;;
      *)
        if [ "$url" = postgres://stub/dst ]; then
          if [ -f "$STUB_DIR/copied" ] || [ "$STUB_DST_HAS" = 1 ]; then fp; fi
        fi ;;
    esac ;;
  *"TO STDOUT"*) echo "row" ;;
  *"__autumn_move_staging"*)
    cat > /dev/null
    if [ "$STUB_FAIL" = copy ]; then exit 1; fi
    if [ "$STUB_FAIL" != lose ]; then touch "$STUB_DIR/copied"; fi ;;
  *"__autumn_del_ids"*)
    cat > "$STUB_DIR/entries"
    if [ "$STUB_FAIL" = delete ]; then exit 1; fi
    touch "$STUB_DIR/deleted" ;;
  *"setval"*)
    if [ "$STUB_FAIL" = seq ]; then exit 1; fi ;;
esac
exit 0
"#;

    struct Stub {
        dir: tempfile::TempDir,
        path: String,
    }

    impl Stub {
        fn new() -> Self {
            use std::os::unix::fs::PermissionsExt;
            let dir = shard_dir(TWO_SHARDS);
            let bin = dir.path().join("bin");
            std::fs::create_dir(&bin).expect("mkdir bin");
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

        fn run(&self, extra: &[&str], env: &[(&str, &str)]) -> Output {
            let mut args = vec!["--from", "a", "--to", "b"];
            args.extend_from_slice(extra);
            let state = self.dir.path().display().to_string();
            let mut all = vec![("PATH", self.path.as_str()), ("STUB_DIR", state.as_str())];
            all.extend_from_slice(env);
            move_slot(self.dir.path(), &args, &all)
        }
    }

    #[test]
    fn without_psql_on_path_it_exits_1() {
        let dir = shard_dir(TWO_SHARDS);
        let empty = tempfile::tempdir().expect("tempdir");
        let path = empty.path().display().to_string();
        let output = move_slot(
            dir.path(),
            &["--from", "a", "--to", "b"],
            &[("PATH", &path)],
        );
        assert_fails(&output, "\u{2717} `psql` not found on PATH.");
    }

    #[test]
    fn a_dry_run_copies_verifies_and_keeps_the_source() {
        let stub = Stub::new();
        let output = stub.run(&[], &[]);
        assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
        let err = stderr(&output);
        assert!(err.contains("\u{2192} Copying rows"), "{err}");
        assert!(
            err.contains("\u{2713} Verified: destination contains all source rows."),
            "{err}"
        );
        assert!(
            err.contains("source rows were KEPT (no --confirm)"),
            "{err}"
        );
        assert!(!stub.dir.path().join("deleted").exists());
    }

    #[test]
    fn a_confirmed_move_deletes_the_verified_rows() {
        let stub = Stub::new();
        let output = stub.run(&["--confirm"], &[("STUB_DST_HAS", "1")]);
        assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
        let err = stderr(&output);
        assert!(err.contains("skipping copy"), "{err}");
        assert!(err.contains("\u{2713} Done. Source rows removed"), "{err}");
        let entries = std::fs::read_to_string(stub.dir.path().join("entries")).expect("delete ran");
        assert_eq!(entries, "fp1|1\nfp2|2\n");
    }

    #[test]
    fn a_confirmed_move_with_no_source_rows_deletes_nothing() {
        let stub = Stub::new();
        let output = stub.run(&["--confirm"], &[("STUB_ROWS", "0")]);
        assert_eq!(output.status.code(), Some(0), "{}", describe(&output));
        let err = stderr(&output);
        assert!(err.contains("No rows found on source shard"), "{err}");
        assert!(err.contains("nothing deleted"), "{err}");
    }

    #[test]
    fn each_failed_step_exits_1() {
        for (env, prefix) in [
            (
                &[("STUB_FAIL", "query")][..],
                "\u{2717} psql query failed (see output above)",
            ),
            (
                &[("STUB_FAIL", "copy")],
                "\u{2717} copy failed (see psql output above). No rows deleted.",
            ),
            (
                &[("STUB_FAIL", "lose")],
                "\u{2717} verification FAILED: destination does not contain all source rows.",
            ),
            (
                &[("STUB_FAIL", "seq")],
                "\u{2717} psql command failed (see output above)",
            ),
        ] {
            let stub = Stub::new();
            let output = stub.run(&[], env);
            assert_fails(&output, prefix);
        }
    }

    #[test]
    fn a_confirmed_move_that_cannot_delete_exits_1() {
        let stub = Stub::new();
        let output = stub.run(
            &["--confirm"],
            &[("STUB_DST_HAS", "1"), ("STUB_FAIL", "delete")],
        );
        assert_fails(
            &output,
            "\u{2717} source delete failed (see psql output above).",
        );
    }

    #[test]
    fn a_confirmed_move_that_leaves_rows_exits_1() {
        let stub = Stub::new();
        let output = stub.run(&["--confirm"], &[("STUB_DST_HAS", "1"), ("STUB_LEFT", "1")]);
        assert_fails(
            &output,
            "\u{2717} 1 moved-tenant row(s) still remain on source shard \"a\" after delete.",
        );
    }
}
