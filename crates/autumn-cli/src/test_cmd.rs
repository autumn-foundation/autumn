//! `autumn test` — provision the test database, migrate it, then run the suite.
//!
//! `autumn test` is a thin, safety-first wrapper around `cargo test` for
//! projects that talk to a real Postgres database. It:
//!
//!   1. Resolves the **test-profile** database URL the exact same way
//!      `autumn migrate` does (`autumn.toml` → `AUTUMN_DATABASE__*` →
//!      `DATABASE_URL`), forcing the `test` profile (`AUTUMN_ENV=test`).
//!   2. Derives a **test** database from that URL: if the resolved database
//!      name is not already test-shaped (`test` or `*_test`), it appends
//!      `_test` — so a bare base URL of `…/myapp` targets `…/myapp_test`.
//!   3. Creates that database if it is missing (leaving existing data intact
//!      unless `--reset` drops and recreates it first).
//!   4. Runs all pending app + framework migrations against it, reusing the
//!      existing `autumn migrate` path (no separate migration engine).
//!   5. Shells out to `cargo test` with `AUTUMN_ENV=test` and the resolved
//!      test `DATABASE_URL` exported, forwarding any trailing arguments to the
//!      test harness after a `--` separator (mirroring `cargo test -- <args>`),
//!      so `autumn test -- --nocapture some_test` runs
//!      `cargo test -- --nocapture some_test`. In a root package with
//!      workspace members and no `default-members`, it adds `--workspace`, so
//!      the members' tests run too.
//!
//! The command refuses to run against a database whose name cannot be made
//! test-shaped, mirroring the production-safety guardrails of `autumn migrate`
//! / `autumn db`. Its exit code is the `cargo test` exit code, so a failing
//! suite fails the command.

// This module still calls `process::exit`. Return errors to `main` instead,
// then remove this line.
#![allow(clippy::exit)]

use std::process::Command;

use crate::migrate;

/// Entry point dispatched from `main`. Provisions and migrates the test
/// database, then execs `cargo test`, and never returns: it always exits with
/// either a non-zero setup-failure code or the exact `cargo test` exit code.
pub fn run(reset: bool, cargo_args: &[String]) -> ! {
    eprintln!("\u{1F342} autumn test\n");

    // Resolve under the `test` profile with `autumn migrate`'s precedence, so an
    // `autumn-test.toml` / `[profile.test.database]` overlay applies.
    let Some(base_url) = migrate::resolve_primary_url(Some("test")) else {
        eprintln!("\u{2717} No test database URL found.");
        eprintln!(
            "  Set database.primary_url (or database.url) in autumn.toml (optionally under \
             [profile.test.database]), or set AUTUMN_DATABASE__PRIMARY_URL / \
             AUTUMN_DATABASE__URL / DATABASE_URL."
        );
        std::process::exit(1);
    };

    // Derive the `*_test` URL. This is also the guard: a URL whose database name cannot be made
    // test-shaped is refused here.
    let (test_url, db_name) = match derive_test_url(&base_url) {
        Ok(derived) => derived,
        Err(e) => {
            eprintln!("\u{2717} {e}");
            std::process::exit(1);
        }
    };
    eprintln!("  Test database: {db_name:?}");
    eprintln!("  Profile:       test (AUTUMN_ENV=test)\n");

    // Provision and migrate by self-invoking this binary with the test URL pinned, as
    // `autumn db reset` does.
    if reset {
        // `--force` is redundant under the test profile but stays correct if the child resolves
        // the profile differently.
        run_step("drop", &["db", "drop", "--force"], &test_url);
    }
    // Create-if-missing: without `--reset` an existing database is left intact.
    run_step("create", &["db", "create"], &test_url);

    run_step("migrate", &["migrate"], &test_url);

    // `autumn.toml` is read from the current directory, so `Cargo.toml` is too.
    let workspace = std::fs::read_to_string("Cargo.toml").is_ok_and(|m| needs_workspace_flag(&m));
    eprintln!("\u{2500}\u{2500} cargo test \u{2500}\u{2500}");
    let status = Command::new("cargo")
        .args(cargo_test_args(cargo_args, workspace))
        .env("AUTUMN_ENV", "test")
        .env("DATABASE_URL", &test_url)
        .env("AUTUMN_DATABASE__PRIMARY_URL", &test_url)
        .status();

    match status {
        Ok(status) => {
            // Killed by a signal: no code, so report a failure.
            std::process::exit(status.code().unwrap_or(1));
        }
        Err(e) => {
            eprintln!("\u{2717} Failed to run `cargo test`: {e}");
            std::process::exit(1);
        }
    }
}

/// Build the arguments passed to `cargo`, forwarding the user's trailing args to
/// the test *harness* (libtest) after a `--` separator — mirroring
/// `cargo test -- <harness-args>`.
///
/// clap strips the leading `--` from `autumn test -- --nocapture some_test`, so
/// `user_args` arrives as `["--nocapture", "some_test"]`. Passing those straight
/// to `cargo test` would make cargo reject `--nocapture` as an unknown flag; the
/// `--` separator must be reinserted so they reach the harness instead. When
/// there are no user args, no `--` is added.
///
/// `workspace` adds `--workspace` before the `--`, so every member's tests run.
fn cargo_test_args(user_args: &[String], workspace: bool) -> Vec<String> {
    let mut args = vec!["test".to_owned()];
    if workspace {
        args.push("--workspace".to_owned());
    }
    if !user_args.is_empty() {
        args.push("--".to_owned());
        args.extend(user_args.iter().cloned());
    }
    args
}

/// Whether `autumn test` must add `--workspace` for the `Cargo.toml` text
/// `manifest`. True for a root package with workspace members and no
/// `default-members`, such as an app made by `autumn new --ui`: there a bare
/// `cargo test` tests only the root package.
pub fn needs_workspace_flag(manifest: &str) -> bool {
    let Ok(manifest) = manifest.parse::<toml::Table>() else {
        return false;
    };
    let Some(workspace) = manifest.get("workspace").and_then(toml::Value::as_table) else {
        return false;
    };
    manifest.contains_key("package")
        && !workspace.contains_key("default-members")
        && workspace
            .get("members")
            .and_then(toml::Value::as_array)
            .is_some_and(|members| !members.is_empty())
}

/// Run one provisioning step by self-invoking the `autumn` binary with the test
/// environment pinned. Exits non-zero (naming the step) if the child fails.
fn run_step(name: &str, args: &[&str], test_url: &str) {
    eprintln!("\u{2500}\u{2500} {name} \u{2500}\u{2500}");
    let exe = std::env::current_exe().unwrap_or_else(|e| {
        eprintln!("\u{2717} Could not locate the autumn executable: {e}");
        std::process::exit(1);
    });
    let status = Command::new(exe)
        .args(args)
        .env("AUTUMN_ENV", "test")
        .env("AUTUMN_DATABASE__PRIMARY_URL", test_url)
        .env("DATABASE_URL", test_url)
        .status();
    match status {
        Ok(status) if status.success() => {}
        Ok(status) => {
            eprintln!(
                "\u{2717} `autumn {}` failed ({}).",
                args.join(" "),
                status.code().map_or_else(
                    || "terminated by signal".to_owned(),
                    |c| format!("exit {c}")
                ),
            );
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("\u{2717} Failed to spawn `autumn {}`: {e}", args.join(" "));
            std::process::exit(1);
        }
    }
}

/// Whether a database name already satisfies the test-database convention:
/// exactly `test`, or any name ending in `_test`.
fn is_test_db_name(name: &str) -> bool {
    name == "test" || name.ends_with("_test")
}

/// Assert that a database name is test-shaped, producing a credential-free,
/// `migrate`-toned refusal otherwise (AC-6).
fn ensure_test_db_name(name: &str) -> Result<(), String> {
    if is_test_db_name(name) {
        Ok(())
    } else {
        Err(format!(
            "Refusing to run tests against the non-test database {name:?}.\n  \
             `autumn test` only operates on a database named `test` or ending in `_test`."
        ))
    }
}

/// Derive the `(test_url, test_db_name)` pair from a resolved base URL.
///
/// The database name is the first path segment (percent-decoded, mirroring
/// `db::maintenance_target`). When it is not already test-shaped, `_test` is
/// appended — so a base URL of `…/myapp` yields `…/myapp_test` (AC-1's `_test`
/// defaulting). The derived name is then guarded to be test-shaped (AC-6).
///
/// Returns `Err` (a human-readable message) when the URL cannot be parsed or
/// names no database — such a target cannot be made test-safe, so the command
/// refuses rather than guessing.
fn derive_test_url(base_url: &str) -> Result<(String, String), String> {
    let mut parsed = url::Url::parse(base_url)
        .map_err(|_| "The resolved test database URL could not be parsed.".to_owned())?;

    let name = parsed
        .path_segments()
        .and_then(|mut segments| segments.next())
        .map(decode_percent)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| {
            "The resolved test database URL does not name a database (nothing to make test-safe)."
                .to_owned()
        })?;

    let test_name = if is_test_db_name(&name) {
        name
    } else {
        format!("{name}_test")
    };
    // Always passes today; guards against a future derivation targeting a non-test database.
    ensure_test_db_name(&test_name)?;

    parsed.set_path(&format!("/{test_name}"));
    Ok((parsed.to_string(), test_name))
}

/// Minimal percent-decoding for a URL path segment (database name), matching
/// `db::maintenance_target`'s handling so the derived name equals the name the
/// `db`/`migrate` paths will operate on.
///
/// Duplicated byte-for-byte from `db::decode_percent` rather than shared,
/// but pinned equal to it by `tests::decode_percent_matches_db_decode_percent`
/// below — update both, or that test fails.
fn decode_percent(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hi, lo)
                && let Ok(byte) = u8::try_from(hi * 16 + lo)
            {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_test_args_empty_input_is_plain_test() {
        assert_eq!(cargo_test_args(&[], false), vec!["test".to_owned()]);
    }

    #[test]
    fn cargo_test_args_forwards_harness_args_after_separator() {
        let user = vec!["--nocapture".to_owned(), "some_test".to_owned()];
        assert_eq!(
            cargo_test_args(&user, false),
            vec!["test", "--", "--nocapture", "some_test"]
        );
    }

    #[test]
    fn cargo_test_args_forwards_single_filter_after_separator() {
        let user = vec!["my_filter".to_owned()];
        assert_eq!(
            cargo_test_args(&user, false),
            vec!["test", "--", "my_filter"]
        );
    }

    #[test]
    fn cargo_test_args_put_workspace_before_the_separator() {
        assert_eq!(cargo_test_args(&[], true), vec!["test", "--workspace"]);
        let user = vec!["my_filter".to_owned()];
        assert_eq!(
            cargo_test_args(&user, true),
            vec!["test", "--workspace", "--", "my_filter"]
        );
    }

    #[test]
    fn a_root_package_with_members_needs_workspace_flag() {
        let manifest = "[package]\nname = \"shop\"\n\n[workspace]\nmembers = [\"shop-ui\"]\n";
        assert!(needs_workspace_flag(manifest));
    }

    #[test]
    fn manifests_without_skipped_members_keep_a_bare_cargo_test() {
        for manifest in [
            // A standalone app: the scaffold's empty workspace table.
            "[package]\nname = \"shop\"\n\n[workspace]\n",
            // A member of a larger workspace.
            "[package]\nname = \"shop\"\n",
            // A virtual workspace already tests every member.
            "[workspace]\nmembers = [\"a\", \"b\"]\n",
            // The app chose its default members.
            "[package]\nname = \"shop\"\n[workspace]\nmembers = [\"shop-ui\"]\ndefault-members = [\".\"]\n",
            "[package]\nname = \"shop\"\n[workspace]\nmembers = []\n",
            "not toml [",
            "",
        ] {
            assert!(!needs_workspace_flag(manifest), "{manifest}");
        }
    }

    #[test]
    fn decode_percent_matches_db_decode_percent() {
        // The two decoders are separate copies that must derive the same database name from the
        // same URL; this catches one changing without the other.
        for segment in [
            "my_app",
            "my%20app",
            "already_test",
            "%6d%79_app",
            "%5F_leading_underscore",
            "MIXED%5fCase%2Fname",
            "trailing%2",
            "trailing%",
            "100%25done",
            "",
            "%zz-not-hex",
        ] {
            assert_eq!(
                decode_percent(segment),
                crate::db::decode_percent(segment),
                "decode_percent and db::decode_percent disagree on {segment:?}"
            );
        }
    }

    #[test]
    fn is_test_db_name_accepts_test_and_underscore_test() {
        assert!(is_test_db_name("test"));
        assert!(is_test_db_name("myapp_test"));
        assert!(is_test_db_name("a_b_c_test"));
    }

    #[test]
    fn is_test_db_name_rejects_non_test_names() {
        assert!(!is_test_db_name("myapp"));
        assert!(!is_test_db_name("production"));
        assert!(!is_test_db_name("testing")); // does not end in `_test`
        assert!(!is_test_db_name("test_db"));
    }

    #[test]
    fn ensure_test_db_name_refuses_non_test_name() {
        let err = ensure_test_db_name("production").unwrap_err();
        assert!(err.contains("Refusing"), "message: {err}");
        assert!(err.contains("production"), "message: {err}");
        assert!(err.contains("_test"), "message: {err}");
    }

    #[test]
    fn ensure_test_db_name_allows_test_shaped_names() {
        assert!(ensure_test_db_name("test").is_ok());
        assert!(ensure_test_db_name("myapp_test").is_ok());
    }

    #[test]
    fn derive_appends_test_suffix_to_bare_name() {
        let (url, name) = derive_test_url("postgres://user:pw@db.example.com:6543/myapp").unwrap();
        assert_eq!(name, "myapp_test");
        assert!(url.ends_with("/myapp_test"), "url: {url}");
        assert!(url.contains("db.example.com:6543"), "url: {url}");
    }

    #[test]
    fn derive_keeps_already_test_shaped_names() {
        let (url, name) = derive_test_url("postgres://localhost/myapp_test").unwrap();
        assert_eq!(name, "myapp_test");
        assert!(url.ends_with("/myapp_test"), "url: {url}");

        let (url, name) = derive_test_url("postgres://localhost/test").unwrap();
        assert_eq!(name, "test");
        assert!(url.ends_with("/test"), "url: {url}");
    }

    #[test]
    fn derive_decodes_percent_encoded_name_before_suffixing() {
        let (_url, name) = derive_test_url("postgres://localhost/my%5Fapp").unwrap();
        // %5F is `_`; decoded name is `my_app`, which is not test-shaped.
        assert_eq!(name, "my_app_test");
    }

    #[test]
    fn derive_refuses_url_without_database_name() {
        let err = derive_test_url("postgres://localhost/").unwrap_err();
        assert!(err.contains("does not name a database"), "message: {err}");
    }

    #[test]
    fn derive_refuses_unparsable_url() {
        let err = derive_test_url("not a url").unwrap_err();
        assert!(err.contains("could not be parsed"), "message: {err}");
    }
}
