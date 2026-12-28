//! `autumn seed` -- run the project's seed binary to populate the database.
//!
//! Delegates to `cargo run --bin <seed-bin>` after:
//!   1. Verifying `src/bin/seed.rs` exists.
//!   2. Resolving the seed binary's *target name* from `cargo metadata` (the
//!      target may be renamed, e.g. `todo-app-seed`; autumn #2639).
//!   3. Blocking a `--count`/`--model` fake-seed request against a
//!      `prod`/`production` profile unless `--yes-i-mean-prod` is given.
//!   4. Checking for pending migrations via the diesel CLI.
//!
//! The seed binary receives the active profile through the `AUTUMN_ENV`
//! environment variable, matching how the rest of the framework resolves
//! configuration profiles.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::exit::Exit;
use crate::migrate::{self, is_production_profile_name};

/// Errors surfaced by the seed runner.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum SeedError {
    #[error(
        "no seed binary found; create `src/bin/seed.rs`\n\
         See: https://autumn.rs/guide/seeding"
    )]
    MissingSeedBinary,

    #[error("pending migrations detected; run `autumn migrate` before `autumn seed`")]
    PendingMigrations,

    #[error(
        "`--count` and `--model` must be used together: pass both to generate \
         faked rows (e.g. `autumn seed --count 200 --model Post`), or neither \
         to run the project seed binary"
    )]
    IncompleteFakeFlags,

    #[error("no primary database URL configured")]
    NoDatabaseUrl,

    /// A config file that exists but cannot be used.
    #[error("{0}")]
    Config(String),

    #[error(
        "production profile detected; generating faked rows in production requires \
         explicit confirmation\n  Re-run with --yes-i-mean-prod to proceed."
    )]
    ProductionFakeSeedBlocked,
}

/// Resolve the `--count`/`--model` pair into the fake-seed request, if any.
///
/// - Both absent → `Ok(None)`: preserve today's behavior (run the seed binary).
/// - Both present → `Ok(Some((count, model)))`: forward to the seed binary so
///   it generates faked rows for that model.
/// - Exactly one present → [`SeedError::IncompleteFakeFlags`].
fn resolve_fake_request(
    count: Option<usize>,
    model: Option<&str>,
) -> Result<Option<(usize, String)>, SeedError> {
    match (count, model) {
        (None, None) => Ok(None),
        (Some(count), Some(model)) => Ok(Some((count, model.to_owned()))),
        _ => Err(SeedError::IncompleteFakeFlags),
    }
}

/// Returns `true` if the seed binary source file exists at `path`.
fn seed_binary_exists_at(path: &Path) -> bool {
    path.is_file()
}

/// Resolve the seed binary's cargo target name for a project.
///
/// The convention is that the seed binary's source lives at
/// `<project_dir>/src/bin/seed.rs`, but its *target name* may differ from
/// `seed` (e.g. `todo-app-seed` after autumn #2639 renamed colliding example
/// targets). This finds the bin target whose `src_path` is the seed source
/// and returns its name, so `cargo run --bin` invokes the right target.
/// Returns `None` when cargo metadata cannot be read or no such target exists;
/// callers fall back to the conventional `seed` name.
fn resolve_seed_bin_name(project_dir: &Path, package: Option<&str>) -> Option<String> {
    let output = Command::new("cargo")
        .args(["metadata", "--format-version=1", "--no-deps"])
        .current_dir(project_dir)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    seed_bin_name_from_metadata(&metadata, project_dir, package)
}

/// Pure core of [`resolve_seed_bin_name`]: given parsed `cargo metadata --no-deps`
/// output, find the bin target whose source is `<project_dir>/src/bin/seed.rs`.
fn seed_bin_name_from_metadata(
    metadata: &serde_json::Value,
    project_dir: &Path,
    package: Option<&str>,
) -> Option<String> {
    let seed_src = project_dir.join("src/bin/seed.rs");
    let packages = metadata["packages"].as_array()?;
    let pkg = match package {
        Some(name) => packages.iter().find(|p| p["name"].as_str() == Some(name))?,
        None => packages.iter().find(|p| {
            p["manifest_path"]
                .as_str()
                .and_then(|manifest| Path::new(manifest).parent())
                .is_some_and(|dir| dir == project_dir)
        })?,
    };
    pkg["targets"].as_array()?.iter().find_map(|t| {
        let is_bin = t["kind"]
            .as_array()
            .is_some_and(|kinds| kinds.iter().any(|k| k == "bin"));
        let src_matches = t["src_path"]
            .as_str()
            .is_some_and(|src| Path::new(src) == seed_src);
        if is_bin && src_matches {
            t["name"].as_str().map(str::to_owned)
        } else {
            None
        }
    })
}

/// Guard against accidentally mass-inserting faked rows into a production
/// database. Only fires for an actual fake-seed request (`--count`/`--model`
/// both given) targeting a `prod`/`production` profile without
/// `--yes-i-mean-prod` — a plain `autumn seed` (running the project's own
/// seed binary) is unaffected, matching `autumn migrate`'s existing
/// production guard scope (see `is_production_profile_name`).
fn check_production_guard(
    profile: &str,
    fake_request: Option<&(usize, String)>,
    yes_i_mean_prod: bool,
) -> Result<(), SeedError> {
    if fake_request.is_some() && is_production_profile_name(profile) && !yes_i_mean_prod {
        return Err(SeedError::ProductionFakeSeedBlocked);
    }
    Ok(())
}

/// Locate the directory of a Cargo package by name using `cargo metadata`.
///
/// Returns the directory containing the package's `Cargo.toml`, or `None` if
/// the package cannot be found or `cargo metadata` fails.
///
/// Shared with `autumn console` (see `crate::console`) so both `--package`
/// flags resolve a workspace member the same way.
pub fn find_package_dir(package: &str) -> Option<PathBuf> {
    let output = Command::new("cargo")
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    let manifest_path = metadata["packages"]
        .as_array()?
        .iter()
        .find(|p| p["name"].as_str() == Some(package))?["manifest_path"]
        .as_str()?
        .to_owned();
    Path::new(&manifest_path).parent().map(Path::to_path_buf)
}

/// The primary database URL the seed binary will use, resolved as `autumn
/// migrate` resolves it, from the config files in `base_dir`.
///
/// `autumn_web::seed` resolves it again in the seed binary. Its order must stay
/// the one of [`migrate::resolve_primary_database_url_from_sources`].
fn resolve_database_url_with_env<F>(
    env_var: F,
    base_dir: &Path,
    profile: &str,
) -> Result<String, SeedError>
where
    F: Fn(&str) -> Result<String, std::env::VarError>,
{
    let table = migrate::read_autumn_toml_table_with_profile_in(base_dir, Some(profile))
        .map_err(|error| SeedError::Config(error.to_string()))?;
    migrate::resolve_primary_database_url_from_sources(env_var, table.as_ref())
        .ok_or(SeedError::NoDatabaseUrl)
}

/// [`resolve_database_url_with_env`] with the real environment over the
/// project's `.env`.
fn resolve_database_url(base_dir: &Path, profile: &str) -> Result<String, SeedError> {
    use autumn_web::config::Env as _;

    let env =
        autumn_web::dotenv::os_env_with_dotenv_in(base_dir, &migrate::canonical_profile(profile))
            .map_err(|error| SeedError::Config(error.to_string()))?;
    resolve_database_url_with_env(|key| env.var(key), base_dir, profile)
}

/// Check whether there are pending (unapplied) migrations.
///
/// Runs `diesel migration list` and scans for `[ ]` markers that indicate
/// unapplied migrations. Returns `Ok(())` if all migrations are applied or
/// if diesel CLI is unavailable (in which case a warning is printed).
fn check_pending_migrations(database_url: &str, migrations_dir: &str) -> Result<(), SeedError> {
    let output = Command::new("diesel")
        .args(["migration", "list", "--migration-dir", migrations_dir])
        .env("DATABASE_URL", database_url)
        .output();

    if let Ok(out) = output {
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let combined = format!("{stdout}{stderr}");
        if combined.lines().any(|line| line.contains("[ ]")) {
            return Err(SeedError::PendingMigrations);
        }
    } else {
        eprintln!(
            "  \u{26a0} diesel CLI not found; skipping pending-migration check.\n{}",
            crate::migrate::DIESEL_CLI_INSTALL_STEPS
        );
    }
    Ok(())
}

/// Entry point for `autumn seed`.
///
/// When both `count` and `model` are supplied, the seed binary is asked (via the
/// `AUTUMN_SEED_COUNT`/`AUTUMN_SEED_MODEL` environment variables) to generate
/// that many faked rows for the named model instead of running its hand-written
/// seed body. Supplying only one of the two is an error; supplying neither
/// preserves the original behavior (run the project seed binary).
///
/// A fake-seed request (`--count`/`--model`) targeting a `prod`/`production`
/// profile is blocked unless `yes_i_mean_prod` is set, mirroring `autumn
/// migrate`'s production guard — generating hundreds of faked rows in
/// production by accident (e.g. a copy-pasted `--profile prod`) should require
/// explicit confirmation, not a typo-away default.
///
/// # Errors
///
/// An [`Exit`] with code 1 for bad flags, a refused production request, a
/// missing seed binary, pending migrations, or a seed run that fails.
pub fn run(
    profile: &str,
    package: Option<&str>,
    count: Option<usize>,
    model: Option<&str>,
    yes_i_mean_prod: bool,
) -> Result<(), Exit> {
    eprintln!("\u{1F342} autumn seed\n");
    eprintln!("  Profile: {profile}");

    let fake_request = resolve_fake_request(count, model).map_err(failure)?;
    check_production_guard(profile, fake_request.as_ref(), yes_i_mean_prod).map_err(failure)?;
    if let Some((count, model)) = &fake_request {
        // Do not claim the rows were created: only a seed binary that calls
        // `autumn_web::seed::maybe_fake_seed` performs the request and reports the count.
        eprintln!(
            "  Requesting fake seed: {count} row(s) of model `{model}` \
             (delegated to the seed binary; requires a seed binary from a \
             current `autumn new` scaffold)"
        );
    }

    let project_dir: PathBuf = package
        .and_then(find_package_dir)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    let seed_path = project_dir.join("src/bin/seed.rs");
    if !seed_binary_exists_at(&seed_path) {
        return Err(failure(SeedError::MissingSeedBinary));
    }

    // Best-effort pending migration check when diesel CLI and migrations dir are available.
    let migrations_dir = project_dir.join("migrations");
    if migrations_dir.is_dir() {
        match resolve_database_url(&project_dir, profile) {
            Ok(db_url) => check_pending_migrations(&db_url, &migrations_dir.to_string_lossy())
                .map_err(failure)?,
            // The seed binary reports a missing URL itself, and may not need one.
            Err(SeedError::NoDatabaseUrl) => {}
            Err(e) => return Err(failure(e)),
        }
    }

    eprintln!("  Running seed binary...\n");

    // A project may rename the target of `src/bin/seed.rs` (e.g. `<crate>-seed`,
    // #2639), so read its name from cargo metadata.
    let seed_bin =
        resolve_seed_bin_name(&project_dir, package).unwrap_or_else(|| "seed".to_owned());
    let mut cmd = Command::new("cargo");
    cmd.args(["run", "--bin", &seed_bin]);
    if let Some(pkg) = package {
        cmd.args(["--package", pkg]);
    }
    cmd.env("AUTUMN_ENV", profile);
    cmd.env("AUTUMN_PROFILE", profile);
    // With no request, remove the vars so an inherited `AUTUMN_SEED_MODEL` /
    // `AUTUMN_SEED_COUNT` cannot trigger a fake seed nobody asked for.
    if let Some((count, model)) = &fake_request {
        cmd.env("AUTUMN_SEED_COUNT", count.to_string());
        cmd.env("AUTUMN_SEED_MODEL", model);
    } else {
        cmd.env_remove("AUTUMN_SEED_COUNT");
        cmd.env_remove("AUTUMN_SEED_MODEL");
    }
    // The seed binary's `SeedContext` reads autumn.toml from its working directory,
    // so run it from the package root, not the workspace root.
    cmd.current_dir(&project_dir);

    let status = cmd
        .status()
        .map_err(|e| failure(format!("Failed to run cargo: {e}")))?;
    if !status.success() {
        return Err(Exit::failure(
            "\n\u{2717} Seed binary exited with a non-zero status.",
        ));
    }
    eprintln!("\n\u{2713} Seed completed successfully.");
    Ok(())
}

/// Exit 1 with `\u{2717} <error>`.
fn failure(error: impl std::fmt::Display) -> Exit {
    Exit::failure(format!("\u{2717} {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use tempfile::TempDir;

    // ── SeedError messages ─────────────────────────────────────────────────

    #[test]
    fn missing_seed_binary_error_mentions_src_bin_seed() {
        let msg = SeedError::MissingSeedBinary.to_string();
        assert!(
            msg.contains("src/bin/seed.rs"),
            "error should mention src/bin/seed.rs, got: {msg}"
        );
    }

    #[test]
    fn missing_seed_binary_error_mentions_seeding_guide_url() {
        let msg = SeedError::MissingSeedBinary.to_string();
        assert!(
            msg.contains("autumn.rs/guide/seeding"),
            "error should link to the seeding guide, got: {msg}"
        );
    }

    #[test]
    fn pending_migrations_error_mentions_autumn_migrate() {
        let msg = SeedError::PendingMigrations.to_string();
        assert!(
            msg.contains("autumn migrate"),
            "error should mention `autumn migrate`, got: {msg}"
        );
    }

    #[test]
    fn pending_migrations_error_mentions_pending() {
        let msg = SeedError::PendingMigrations.to_string();
        assert!(
            msg.contains("pending"),
            "error should mention pending migrations, got: {msg}"
        );
    }

    // ── check_production_guard (production-fake-seed confirmation) ──────────

    #[test]
    fn production_guard_blocks_fake_seed_without_confirmation() {
        let req = Some((200, "Post".to_string()));
        assert_eq!(
            check_production_guard("prod", req.as_ref(), false),
            Err(SeedError::ProductionFakeSeedBlocked)
        );
    }

    #[test]
    fn production_guard_accepts_production_spelling() {
        let req = Some((200, "Post".to_string()));
        assert_eq!(
            check_production_guard("production", req.as_ref(), false),
            Err(SeedError::ProductionFakeSeedBlocked)
        );
    }

    #[test]
    fn production_guard_is_case_insensitive() {
        let req = Some((200, "Post".to_string()));
        assert_eq!(
            check_production_guard("PROD", req.as_ref(), false),
            Err(SeedError::ProductionFakeSeedBlocked)
        );
    }

    #[test]
    fn production_guard_allows_fake_seed_with_confirmation() {
        let req = Some((200, "Post".to_string()));
        assert_eq!(check_production_guard("prod", req.as_ref(), true), Ok(()));
    }

    #[test]
    fn production_guard_allows_non_production_profiles() {
        let req = Some((200, "Post".to_string()));
        assert_eq!(check_production_guard("dev", req.as_ref(), false), Ok(()));
        assert_eq!(check_production_guard("demo", req.as_ref(), false), Ok(()));
    }

    #[test]
    fn production_guard_ignores_plain_seed_without_fake_request() {
        // Without --count/--model this guard does not apply.
        assert_eq!(check_production_guard("prod", None, false), Ok(()));
    }

    #[test]
    fn production_fake_seed_blocked_error_mentions_flag() {
        let msg = SeedError::ProductionFakeSeedBlocked.to_string();
        assert!(
            msg.contains("--yes-i-mean-prod"),
            "error should mention --yes-i-mean-prod, got: {msg}"
        );
    }

    // ── resolve_fake_request (--count / --model) ──────────────────────────

    #[test]
    fn resolve_fake_request_none_when_both_absent() {
        assert_eq!(resolve_fake_request(None, None), Ok(None));
    }

    #[test]
    fn resolve_fake_request_some_when_both_present() {
        assert_eq!(
            resolve_fake_request(Some(200), Some("Post")),
            Ok(Some((200, "Post".to_string())))
        );
    }

    #[test]
    fn resolve_fake_request_errors_on_count_without_model() {
        assert_eq!(
            resolve_fake_request(Some(200), None),
            Err(SeedError::IncompleteFakeFlags)
        );
    }

    #[test]
    fn resolve_fake_request_errors_on_model_without_count() {
        assert_eq!(
            resolve_fake_request(None, Some("Post")),
            Err(SeedError::IncompleteFakeFlags)
        );
    }

    #[test]
    fn incomplete_fake_flags_error_is_actionable() {
        let msg = SeedError::IncompleteFakeFlags.to_string();
        assert!(
            msg.contains("--count") && msg.contains("--model"),
            "error should mention both flags, got: {msg}"
        );
    }

    // ── seed_binary_exists_at ──────────────────────────────────────────────

    #[test]
    fn seed_binary_exists_at_returns_false_for_missing_path() {
        assert!(!seed_binary_exists_at(Path::new(
            "/nonexistent/src/bin/seed.rs"
        )));
    }

    #[test]
    fn seed_binary_exists_at_returns_true_when_file_present() {
        let tmp = TempDir::new().unwrap();
        let seed_path = tmp.path().join("src/bin/seed.rs");
        std::fs::create_dir_all(seed_path.parent().unwrap()).unwrap();
        std::fs::write(&seed_path, "fn main() {}").unwrap();
        assert!(seed_binary_exists_at(&seed_path));
    }

    #[test]
    fn seed_binary_exists_at_returns_false_for_directory() {
        let tmp = TempDir::new().unwrap();
        let seed_dir = tmp.path().join("src/bin/seed.rs");
        std::fs::create_dir_all(&seed_dir).unwrap();
        assert!(!seed_binary_exists_at(&seed_dir));
    }

    // ── seed_bin_name_from_metadata ───────────────────────────────────────

    fn seed_metadata() -> serde_json::Value {
        serde_json::json!({
            "packages": [
                {
                    "name": "todo-app",
                    "manifest_path": "/projects/todo-app/Cargo.toml",
                    "targets": [
                        { "name": "todo-app-seed", "kind": ["bin"], "src_path": "/projects/todo-app/src/bin/seed.rs" },
                        { "name": "todo-app", "kind": ["bin"], "src_path": "/projects/todo-app/src/main.rs" }
                    ]
                },
                {
                    "name": "other",
                    "manifest_path": "/projects/other/Cargo.toml",
                    "targets": [
                        { "name": "seed", "kind": ["bin"], "src_path": "/projects/other/src/bin/seed.rs" }
                    ]
                }
            ]
        })
    }

    #[test]
    fn seed_bin_name_resolves_renamed_target_by_src_path() {
        // #2639: the target name may differ from `seed`.
        let name =
            seed_bin_name_from_metadata(&seed_metadata(), Path::new("/projects/todo-app"), None);
        assert_eq!(name.as_deref(), Some("todo-app-seed"));
    }

    #[test]
    fn seed_bin_name_resolves_conventional_seed_target() {
        let name =
            seed_bin_name_from_metadata(&seed_metadata(), Path::new("/projects/other"), None);
        assert_eq!(name.as_deref(), Some("seed"));
    }

    #[test]
    fn seed_bin_name_package_filter_selects_the_package() {
        // With --package, run() resolves project_dir to the package's own
        // directory via find_package_dir, so pass that directory here.
        let name = seed_bin_name_from_metadata(
            &seed_metadata(),
            Path::new("/projects/todo-app"),
            Some("todo-app"),
        );
        assert_eq!(name.as_deref(), Some("todo-app-seed"));
    }

    #[test]
    fn seed_bin_name_returns_none_when_project_has_no_seed_target() {
        let name =
            seed_bin_name_from_metadata(&seed_metadata(), Path::new("/projects/missing"), None);
        assert_eq!(name, None);
    }

    #[test]
    fn seed_bin_name_ignores_non_bin_seed_target() {
        let metadata = serde_json::json!({
            "packages": [{
                "name": "lib-only",
                "manifest_path": "/projects/lib-only/Cargo.toml",
                "targets": [
                    { "name": "seed", "kind": ["lib"], "src_path": "/projects/lib-only/src/bin/seed.rs" }
                ]
            }]
        });
        let name = seed_bin_name_from_metadata(&metadata, Path::new("/projects/lib-only"), None);
        assert_eq!(name, None);
    }

    // ── resolve_database_url_with_env ──────────────────────────────────────

    #[test]
    fn resolve_db_url_prefers_autumn_database_url() {
        let env = |key: &str| match key {
            "AUTUMN_DATABASE__URL" => Ok("postgres://autumn:5432/db".to_string()),
            "DATABASE_URL" => Ok("postgres://plain:5432/db".to_string()),
            _ => Err(std::env::VarError::NotPresent),
        };
        let url = resolve_database_url_with_env(env, Path::new("."), "dev").unwrap();
        assert_eq!(url, "postgres://autumn:5432/db");
    }

    #[test]
    fn resolve_db_url_prefers_primary_database_url_env() {
        let env = |key: &str| match key {
            "AUTUMN_DATABASE__PRIMARY_URL" => Ok("postgres://primary:5432/db".to_string()),
            "AUTUMN_DATABASE__URL" => Ok("postgres://legacy:5432/db".to_string()),
            "DATABASE_URL" => Ok("postgres://plain:5432/db".to_string()),
            _ => Err(std::env::VarError::NotPresent),
        };
        let url = resolve_database_url_with_env(env, Path::new("."), "dev").unwrap();
        assert_eq!(url, "postgres://primary:5432/db");
    }

    #[test]
    fn resolve_db_url_falls_back_to_database_url() {
        let env = |key: &str| match key {
            "DATABASE_URL" => Ok("postgres://fallback:5432/db".to_string()),
            _ => Err(std::env::VarError::NotPresent),
        };
        let url = resolve_database_url_with_env(env, Path::new("."), "dev").unwrap();
        assert_eq!(url, "postgres://fallback:5432/db");
    }

    #[test]
    fn resolve_db_url_returns_err_when_no_env_no_toml() {
        let tmp = TempDir::new().unwrap();
        let env =
            |_: &str| -> Result<String, std::env::VarError> { Err(std::env::VarError::NotPresent) };
        assert!(resolve_database_url_with_env(env, tmp.path(), "dev").is_err());
    }

    #[test]
    fn resolve_db_url_ignores_empty_env_var() {
        let env = |key: &str| match key {
            "AUTUMN_DATABASE__URL" => Ok(String::new()),
            "DATABASE_URL" => Ok("postgres://real:5432/db".to_string()),
            _ => Err(std::env::VarError::NotPresent),
        };
        let url = resolve_database_url_with_env(env, Path::new("."), "dev").unwrap();
        assert_eq!(url, "postgres://real:5432/db");
    }

    #[test]
    fn resolve_db_url_reads_database_url_from_base_dir_toml() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(
            tmp.path().join("autumn.toml"),
            "[database]\nurl = \"postgres://toml:5432/db\"\n",
        )
        .unwrap();
        let env =
            |_: &str| -> Result<String, std::env::VarError> { Err(std::env::VarError::NotPresent) };
        let url = resolve_database_url_with_env(env, tmp.path(), "dev").unwrap();
        assert_eq!(url, "postgres://toml:5432/db");
    }

    #[test]
    fn resolve_db_url_reads_primary_url_from_base_dir_toml() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(
            tmp.path().join("autumn.toml"),
            "[database]\nprimary_url = \"postgres://primary-toml:5432/db\"\n\
             url = \"postgres://legacy-toml:5432/db\"\n",
        )
        .unwrap();
        let env =
            |_: &str| -> Result<String, std::env::VarError> { Err(std::env::VarError::NotPresent) };
        let url = resolve_database_url_with_env(env, tmp.path(), "dev").unwrap();
        assert_eq!(url, "postgres://primary-toml:5432/db");
    }

    #[test]
    fn resolve_db_url_ignores_toml_in_wrong_base_dir() {
        // autumn.toml exists only in a different directory; base_dir has none.
        let tmp_with_toml = TempDir::new().unwrap();
        std::fs::write(
            tmp_with_toml.path().join("autumn.toml"),
            "[database]\nurl = \"postgres://wrong:5432/db\"\n",
        )
        .unwrap();
        let tmp_empty = TempDir::new().unwrap();
        let env =
            |_: &str| -> Result<String, std::env::VarError> { Err(std::env::VarError::NotPresent) };
        assert!(resolve_database_url_with_env(env, tmp_empty.path(), "dev").is_err());
    }

    #[test]
    fn resolve_db_url_uses_profile_specific_section_from_toml() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(
            tmp.path().join("autumn.toml"),
            "[database]\nurl = \"postgres://default:5432/db\"\n\
             [profile.demo.database]\nurl = \"postgres://demo:5432/demo_db\"\n",
        )
        .unwrap();
        let env =
            |_: &str| -> Result<String, std::env::VarError> { Err(std::env::VarError::NotPresent) };
        let url = resolve_database_url_with_env(env, tmp.path(), "demo").unwrap();
        assert_eq!(url, "postgres://demo:5432/demo_db");
    }

    #[test]
    fn resolve_db_url_uses_profile_specific_primary_url_from_toml() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(
            tmp.path().join("autumn.toml"),
            "[database]\nprimary_url = \"postgres://default:5432/db\"\n\
             [profile.demo.database]\nprimary_url = \"postgres://demo:5432/demo_db\"\n",
        )
        .unwrap();
        let env =
            |_: &str| -> Result<String, std::env::VarError> { Err(std::env::VarError::NotPresent) };
        let url = resolve_database_url_with_env(env, tmp.path(), "demo").unwrap();
        assert_eq!(url, "postgres://demo:5432/demo_db");
    }

    #[test]
    fn resolve_db_url_falls_back_to_top_level_when_profile_section_absent() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(
            tmp.path().join("autumn.toml"),
            "[database]\nurl = \"postgres://default:5432/db\"\n",
        )
        .unwrap();
        let env =
            |_: &str| -> Result<String, std::env::VarError> { Err(std::env::VarError::NotPresent) };
        let url = resolve_database_url_with_env(env, tmp.path(), "demo").unwrap();
        assert_eq!(url, "postgres://default:5432/db");
    }

    /// Every project here has one database for `autumn migrate` and one it must
    /// not use, `postgres://base/db`.
    #[test]
    fn resolve_db_url_reads_the_same_layers_as_migrate() {
        const BASE: &str = "[database]\nurl = \"postgres://base/db\"\n";
        const RIGHT: &str = "[database]\nurl = \"postgres://right/db\"\n";
        let inline =
            format!("{BASE}[profile.production.database]\nurl = \"postgres://right/db\"\n");
        let projects: [(&str, &str, Vec<(&str, &str)>); 5] = [
            (
                "override file",
                "prod",
                vec![("autumn.toml", BASE), ("autumn-prod.toml", RIGHT)],
            ),
            ("no base file", "prod", vec![("autumn-prod.toml", RIGHT)]),
            (
                "file alias",
                "prod",
                vec![("autumn.toml", BASE), ("autumn-production.toml", RIGHT)],
            ),
            ("section alias", "prod", vec![("autumn.toml", &inline)]),
            (
                ".env",
                "dev",
                vec![
                    ("autumn.toml", BASE),
                    (".env", "AUTUMN_DATABASE__URL=postgres://right/db\n"),
                ],
            ),
        ];
        for (name, profile, files) in projects {
            let tmp = TempDir::new().unwrap();
            for (file, contents) in files {
                std::fs::write(tmp.path().join(file), contents).unwrap();
            }
            let url = temp_env::with_vars(
                [
                    ("AUTUMN_DOTENV", None::<&str>),
                    ("AUTUMN_DATABASE__PRIMARY_URL", None),
                    ("AUTUMN_DATABASE__URL", None),
                    ("DATABASE_URL", None),
                ],
                || resolve_database_url(tmp.path(), profile),
            );
            assert_eq!(url.as_deref(), Ok("postgres://right/db"), "{name}");
        }
    }

    #[test]
    fn resolve_db_url_refuses_a_broken_override_file() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(
            tmp.path().join("autumn.toml"),
            "[database]\nurl = \"postgres://base/db\"\n",
        )
        .unwrap();
        std::fs::write(tmp.path().join("autumn-prod.toml"), "[database\n").unwrap();
        let env =
            |_: &str| -> Result<String, std::env::VarError> { Err(std::env::VarError::NotPresent) };
        let error = resolve_database_url_with_env(env, tmp.path(), "prod").unwrap_err();
        assert!(
            matches!(&error, SeedError::Config(m) if m.contains("autumn-prod.toml")),
            "{error}"
        );
    }
}
