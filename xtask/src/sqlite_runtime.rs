//! `cargo xtask sqlite <suite>`: the scripted steps of the `sqlite-runtime`
//! and `sqlite-fleet-windows` jobs of `ci.yml`.
//!
//! Each suite runs its `cargo test` calls with a pass-count check: `cargo
//! test` exits 0 when a filter matches nothing, so a renamed module or an
//! `#[ignore]` change would leave the step green and test nothing.
//! `sqlite-only` builds autumn-web with `SQLITE_ONLY_FEATURES` and proves
//! that its dependency tree has `SQLite` and no Postgres client (#2605).

use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use smop::sh;

use crate::feature_lanes::{Run, exit, expand, ran, run_logged};

/// The suites of the job, in the order of its steps.
pub const SUITES: &[(&str, &[Run])] = &[
    (
        "mail-suppression",
        &[ran(
            r#"cargo test -p autumn-web --features "sqlite,mail" --lib mail::db_suppression::"#,
            "the mail suppression sqlite tests",
        )],
    ),
    (
        "admin-plugin",
        &[ran(
            "cargo test -p autumn-admin-plugin --features autumn-web/sqlite --test custom_admin_model -- --ignored",
            "the admin-plugin sqlite tests (the #[ignore] or the target name changed)",
        )],
    ),
    (
        "billing",
        &[ran(
            "cargo test -p autumn-billing --features autumn-web/sqlite --test mirror_sqlite -- --ignored",
            "the billing mirror sqlite tests (the #[ignore] or the target name changed)",
        )],
    ),
    (
        "cli-schema",
        &[
            ran(
                "cargo test -p autumn-cli --no-default-features --features sqlite --bin autumn schema::",
                "the autumn-cli sqlite schema unit tests",
            ),
            ran(
                "cargo test -p autumn-cli --no-default-features --features sqlite --test cli_tests schema_",
                "the autumn-cli sqlite schema integration tests",
            ),
        ],
    ),
    (
        "fleet",
        &[
            ran(
                "cargo test -p autumn-cli --no-default-features --features sqlite --bin autumn fleet::imp::tests",
                "the autumn fleet unit tests",
            ),
            ran(
                "cargo test -p autumn-cli --no-default-features --features sqlite --test cli_tests fleet_cli",
                "the autumn fleet integration tests",
            ),
        ],
    ),
    (
        "fleet-windows-unit",
        // The `sqlite-fleet-windows` job runs this suite and the next one on
        // Windows, where the fleet's file locks differ.
        &[ran(
            r#"cargo test -p autumn-web --features "sqlite,test-support" --lib db::fleet"#,
            "the fleet unit tests",
        )],
    ),
    (
        "fleet-windows-integration",
        &[
            ran(
                r#"cargo test -p autumn-web --features "sqlite,test-support" --test sqlite_fleet"#,
                "sqlite_fleet",
            ),
            ran(
                r#"cargo test -p autumn-web --features "sqlite,test-support" --test sqlite_fleet_sweeper"#,
                "sqlite_fleet_sweeper",
            ),
            ran(
                r#"cargo test -p autumn-web --features "sqlite,test-support" --test sqlite_fleet_conformance"#,
                "sqlite_fleet_conformance",
            ),
        ],
    ),
    (
        "migrate",
        &[ran(
            "cargo test -p autumn-cli --no-default-features --features sqlite --test cli_tests migrate_sqlite",
            "the autumn migrate sqlite tests",
        )],
    ),
];

/// The clippy run of the `SQLite`-only graph.
const SQLITE_ONLY_CLIPPY: Run = exit(
    r#"cargo clippy -p autumn-web --no-default-features --features "$SQLITE_ONLY_FEATURES" --lib -- -D warnings"#,
);

/// The dependency tree of the `SQLite`-only graph: one package per line.
const SQLITE_ONLY_TREE: &str = r#"cargo tree -p autumn-web --no-default-features --features "$SQLITE_ONLY_FEATURES" -e normal,build --prefix none --format {p}"#;

/// Crates that only the Postgres backend needs. `sqlite_postgres_free.rs`
/// checks this list against its own.
pub const POSTGRES_CRATES: &[&str] = &[
    "pq-sys",
    "pq-src",
    "tokio-postgres",
    "tokio-postgres-rustls",
    "postgresql_embedded",
];

/// The names of the packages in `cargo tree --prefix none --format '{p}'`
/// output: the first word of each line.
fn packages(tree: &str) -> impl Iterator<Item = &str> {
    tree.lines()
        .filter_map(|line| line.split_whitespace().next())
}

/// Check the tree of a `SQLite`-only build: it links `libsqlite3-sys`, and no
/// crate of [`POSTGRES_CRATES`].
///
/// # Errors
///
/// Returns an error naming the clause that does not hold.
pub fn grade_tree(tree: &str) -> Result<()> {
    if !packages(tree).any(|name| name == "libsqlite3-sys") {
        bail!("the SQLite-only tree has no libsqlite3-sys; the check is broken");
    }
    let mut linked: Vec<&str> = packages(tree)
        .filter(|name| POSTGRES_CRATES.contains(name))
        .collect();
    linked.sort_unstable();
    linked.dedup();
    if !linked.is_empty() {
        bail!(
            "a SQLite-only build links a Postgres crate (#2605): {}",
            linked.join(", ")
        );
    }
    Ok(())
}

/// Clippy, then the tree check, of autumn-web with `features`.
fn sqlite_only(features: &str) -> Result<ExitCode> {
    sqlite_only_with("cargo", features)?;
    Ok(ExitCode::SUCCESS)
}

/// [`sqlite_only`], with `cargo` as the program of both commands.
fn sqlite_only_with(cargo: &str, features: &str) -> Result<()> {
    let vars = [("SQLITE_ONLY_FEATURES", features)];
    let clippy = expand(SQLITE_ONLY_CLIPPY.line, &vars)?;
    sh::cmd(cargo).args(&clippy[1..]).echo().run()?;
    let tree = expand(SQLITE_ONLY_TREE, &vars)?;
    let tree = sh::cmd(cargo).args(&tree[1..]).echo().output()?;
    if let Err(error) = grade_tree(&tree) {
        println!("::error::{error}");
        return Err(error);
    }
    println!("the SQLite-only tree links libsqlite3-sys and no Postgres crate");
    Ok(())
}

/// The runs of `name`.
fn suite(name: &str) -> Option<&'static [Run]> {
    SUITES
        .iter()
        .find(|(suite, _)| *suite == name)
        .map(|(_, runs)| *runs)
}

/// Runs one suite. `sqlite-only` reads `SQLITE_ONLY_FEATURES`.
///
/// # Errors
///
/// Returns an error for an unknown suite, a failed run or a failed check.
pub fn sqlite(name: &str) -> Result<ExitCode> {
    if name == "sqlite-only" {
        let features = std::env::var("SQLITE_ONLY_FEATURES")
            .context("SQLITE_ONLY_FEATURES is not set: the step's `env:` sets it")?;
        return sqlite_only(&features);
    }
    let Some(runs) = suite(name) else {
        let mut names: Vec<_> = SUITES.iter().map(|(suite, _)| *suite).collect();
        names.push("sqlite-only");
        bail!("no suite `{name}`; the suites are {}", names.join(", "));
    };
    run_logged(name, runs, &[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::argv;

    #[test]
    fn the_tree_grade() {
        let good = "autumn-web v0.11.0\nlibsqlite3-sys v0.30.1\ndiesel v2.2.0\n";
        grade_tree(good).expect("sqlite and no postgres");
        let none = grade_tree("autumn-web v0.11.0\n").expect_err("no sqlite");
        assert!(none.to_string().contains("check is broken"), "{none}");
        let leaked = grade_tree(&format!(
            "{good}pq-sys v0.6.0\ntokio-postgres v0.7.0\npq-sys v0.6.0\n"
        ))
        .expect_err("postgres");
        assert!(
            leaked.to_string().ends_with("pq-sys, tokio-postgres"),
            "{leaked}"
        );
        // A crate whose name only starts with a Postgres crate's name is fine.
        grade_tree(&format!("{good}pq-sys-extra v1.0.0\n")).expect("another crate");
    }

    #[test]
    fn every_suite_is_checked_cargo_tests() {
        for (name, runs) in SUITES {
            assert!(!runs.is_empty(), "suite `{name}` has no runs");
            for run in *runs {
                let words = argv::split(run.line).expect("a valid command");
                assert_eq!(words[..2], ["cargo", "test"], "{name}: {}", run.line);
                assert!(!run.label.is_empty(), "{name}: a checked run needs a label");
            }
        }
        assert_eq!(suite("fleet").map(<[Run]>::len), Some(2));
        assert!(suite("nope").is_none());
    }

    /// A fake `cargo`: clippy passes, and `tree` prints `tree`.
    #[cfg(unix)]
    fn fake_cargo(dir: &std::path::Path, tree: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("cargo");
        std::fs::write(
            &path,
            format!("#!/bin/sh\nif [ \"$1\" = tree ]; then printf '{tree}'; fi\n"),
        )
        .expect("write the fake");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        path.display().to_string()
    }

    #[cfg(unix)]
    #[test]
    fn sqlite_only_runs_clippy_then_grades_the_tree() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        let good = fake_cargo(dir.path(), "libsqlite3-sys v0.30.1\\n");
        sqlite_only_with(&good, "sqlite").expect("a clean tree");
        let bad = fake_cargo(dir.path(), "libsqlite3-sys v0.30.1\\npq-sys v0.6.0\\n");
        let error = sqlite_only_with(&bad, "sqlite").expect_err("postgres");
        assert!(error.to_string().contains("pq-sys"), "{error}");
        let missing = dir.path().join("missing").display().to_string();
        assert!(sqlite_only_with(&missing, "sqlite").is_err());
    }

    #[test]
    fn sqlite_only_needs_its_features() {
        if std::env::var_os("SQLITE_ONLY_FEATURES").is_none() {
            let error = sqlite("sqlite-only").expect_err("no features");
            assert!(
                error.to_string().contains("SQLITE_ONLY_FEATURES"),
                "{error}"
            );
        }
    }

    #[test]
    fn an_unknown_suite_names_the_suites() {
        let error = sqlite("nope").expect_err("unknown");
        assert!(error.to_string().contains("mail-suppression"), "{error}");
        assert!(error.to_string().contains("sqlite-only"), "{error}");
    }

    #[test]
    fn ci_runs_every_suite_and_names_no_other() {
        let ci = std::fs::read_to_string(crate::repo_root().join(".github/workflows/ci.yml"))
            .expect("read ci.yml")
            .replace("\r\n", "\n");
        let called: Vec<&str> = ci
            .lines()
            .filter_map(|l| l.trim().strip_prefix("run: cargo xtask sqlite "))
            .collect();
        let mut known: Vec<&str> = SUITES.iter().map(|(suite, _)| *suite).collect();
        known.push("sqlite-only");
        for name in &known {
            assert!(called.contains(name), "ci.yml runs no `sqlite {name}`");
        }
        for name in &called {
            assert!(
                known.contains(name),
                "ci.yml runs an unknown suite `{name}`"
            );
        }
        // The clippy and tree lines keep the text `sqlite_postgres_free.rs` reads.
        let tree =
            expand(SQLITE_ONLY_TREE, &[("SQLITE_ONLY_FEATURES", "sqlite")]).expect("a command");
        assert_eq!(tree[..3], ["cargo", "tree", "-p"]);
        assert_eq!(tree.last().map(String::as_str), Some("{p}"));
        assert!(SQLITE_ONLY_CLIPPY.line.contains(
            r#"cargo clippy -p autumn-web --no-default-features --features "$SQLITE_ONLY_FEATURES" --lib"#
        ));
    }
}
