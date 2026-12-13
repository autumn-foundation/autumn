//! `cargo xtask conformance`: the test steps of `generator-conformance.yml`.
//!
//! Each gate there runs one `#[ignore]`d test of `autumn-cli`, which
//! scaffolds a fresh project and compiles it. `cargo test` exits 0 when an
//! `--exact` filter matches no test, so a renamed or removed test would pass
//! quietly (#2538). [`ConformanceStep::Run`] fails then.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use smop::sh;

/// Each step of `cargo xtask conformance`.
#[derive(Debug, Subcommand)]
pub enum ConformanceStep {
    /// Run one test of `autumn-cli`, and fail when no test ran.
    ///
    /// The output goes to the log and to
    /// `$RUNNER_TEMP/conformance-<name>.log`. The step needs a
    /// `test result: ok.` line with one passed test or more.
    Run {
        /// The test target of `autumn-cli`: `generate`, `e2e` or `cli_tests`.
        #[arg(long)]
        test: String,
        /// Build the test here. A flag beats `CARGO_TARGET_DIR`, which the
        /// generated apps then share.
        #[arg(long, value_name = "DIR")]
        target_dir: Option<PathBuf>,
        /// The test path, for example `generated_scaffold_cargo_checks`.
        filter: String,
        /// The libtest arguments after `--`, for example `--ignored --exact`.
        #[arg(last = true)]
        libtest: Vec<String>,
    },
    /// Fetch `totp-rs` into the Cargo registry.
    ///
    /// The TOTP scaffold depends on it, and the workspace `Cargo.lock` does
    /// not hold it.
    PrefetchTotp,
}

/// The manifest of the crate that [`ConformanceStep::PrefetchTotp`] fetches.
pub const TOTP_MANIFEST: &str = r#"[package]
name = "totp-prefetch"
version = "0.0.0"
edition = "2024"

[dependencies]
totp-rs = { version = "5", features = ["qr", "gen_secret", "otpauth"] }
"#;

/// Runs one step of `cargo xtask conformance`.
///
/// # Errors
///
/// Returns an error when the test fails or when no test ran.
pub fn conformance(step: ConformanceStep) -> Result<ExitCode> {
    match step {
        ConformanceStep::Run {
            test,
            target_dir,
            filter,
            libtest,
        } => run_gate(&test, target_dir.as_deref(), &filter, &libtest)?,
        ConformanceStep::PrefetchTotp => prefetch_totp()?,
    }
    Ok(ExitCode::SUCCESS)
}

/// The arguments of the `cargo test` call of one gate.
pub fn test_args(
    test: &str,
    target_dir: Option<&Path>,
    filter: &str,
    libtest: &[String],
) -> Vec<String> {
    let mut args = vec!["test".to_owned()];
    if let Some(dir) = target_dir {
        args.push("--target-dir".to_owned());
        args.push(dir.display().to_string());
    }
    args.extend(
        ["-p", "autumn-cli", "--test", test, filter]
            .iter()
            .map(|s| (*s).to_owned()),
    );
    if !libtest.is_empty() {
        args.push("--".to_owned());
        args.extend(libtest.iter().cloned());
    }
    args
}

/// The short name of a test path: its last `::` segment.
pub fn short_name(filter: &str) -> &str {
    filter.rsplit("::").next().unwrap_or(filter)
}

/// The number of passed tests in the `test result: ok.` lines of `log`.
pub fn passed(log: &str) -> u64 {
    log.lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix("test result: ok. ")?;
            let (count, tail) = rest.split_once(' ')?;
            tail.starts_with("passed")
                .then(|| count.parse::<u64>().ok())
                .flatten()
        })
        .sum()
}

fn run_gate(test: &str, target_dir: Option<&Path>, filter: &str, libtest: &[String]) -> Result<()> {
    // Hold the temp dir until the log is read. It is used outside CI only.
    let scratch;
    let dir = if let Some(dir) = std::env::var_os("RUNNER_TEMP") {
        PathBuf::from(dir)
    } else {
        scratch = smop::fs::temp_dir()?;
        scratch.path().to_path_buf()
    };
    let cargo = sh::cargo().args(test_args(test, target_dir, filter, libtest));
    run_logged(cargo, &dir, short_name(filter))
}

/// Runs `cmd`, tees its output to `dir/conformance-<name>.log`, and fails
/// unless the log shows one passed test or more.
///
/// # Errors
///
/// Returns an error when `cmd` fails or when no test passed.
pub fn run_logged(cmd: sh::CommandBuilder, dir: &Path, name: &str) -> Result<()> {
    let log = dir.join(format!("conformance-{name}.log"));
    cmd.stderr_to_stdout().log_stdout(&log).echo().run()?;
    let output =
        std::fs::read_to_string(&log).with_context(|| format!("reading {}", log.display()))?;
    if passed(&output) == 0 {
        println!("::error::no tests ran for {name}: the filter matched zero tests");
        bail!("no tests ran for {name}");
    }
    Ok(())
}

/// Writes the crate that [`ConformanceStep::PrefetchTotp`] fetches.
///
/// # Errors
///
/// Returns an error when a file cannot be written.
pub fn write_totp_crate(dir: &Path) -> Result<()> {
    std::fs::write(dir.join("Cargo.toml"), TOTP_MANIFEST)?;
    std::fs::create_dir_all(dir.join("src"))?;
    std::fs::write(dir.join("src/main.rs"), "fn main() {}\n")?;
    Ok(())
}

fn prefetch_totp() -> Result<()> {
    let dir = smop::fs::temp_dir()?;
    write_totp_crate(dir.path())?;
    sh::cargo()
        .arg("fetch")
        .arg("--manifest-path")
        .arg(dir.path().join("Cargo.toml"))
        .echo()
        .run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passed_counts_the_ok_lines() {
        let log = "running 1 test\n\
                   test generated_scaffold_cargo_checks ... ok\n\n\
                   test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 900 filtered out\n";
        assert_eq!(passed(log), 1);
    }

    #[test]
    fn a_filter_that_matched_nothing_passed_nothing() {
        let log = "running 0 tests\n\n\
                   test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 901 filtered out\n";
        assert_eq!(passed(log), 0);
        assert_eq!(passed(""), 0);
    }

    #[test]
    fn a_failed_result_is_not_counted() {
        let log = "test result: FAILED. 0 passed; 1 failed; 0 ignored\n";
        assert_eq!(passed(log), 0);
    }

    #[test]
    fn several_binaries_add_up() {
        let log = "test result: ok. 2 passed; 0 failed\n   test result: ok. 0 passed\n";
        assert_eq!(passed(log), 2);
    }

    #[test]
    fn the_short_name_is_the_last_segment() {
        assert_eq!(
            short_name("integration::api_scaffold::api_scaffold_cargo_checks"),
            "api_scaffold_cargo_checks"
        );
        assert_eq!(short_name("plain"), "plain");
    }

    #[test]
    fn the_test_args_keep_the_target_dir_and_libtest_flags() {
        let libtest = ["--ignored".to_owned(), "--exact".to_owned()];
        assert_eq!(
            test_args("e2e", Some(Path::new("target")), "a_test", &libtest),
            [
                "test",
                "--target-dir",
                "target",
                "-p",
                "autumn-cli",
                "--test",
                "e2e",
                "a_test",
                "--",
                "--ignored",
                "--exact"
            ]
        );
        assert_eq!(
            test_args("generate", None, "b", &[]),
            ["test", "-p", "autumn-cli", "--test", "generate", "b"]
        );
    }

    #[test]
    fn the_totp_crate_is_a_binary_crate() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        write_totp_crate(dir.path()).expect("write");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("Cargo.toml")).expect("manifest"),
            TOTP_MANIFEST
        );
        assert!(dir.path().join("src/main.rs").is_file());
    }

    #[cfg(unix)]
    fn shell(script: &str) -> sh::CommandBuilder {
        sh::cmd("sh").args(["-c", script])
    }

    #[cfg(unix)]
    #[test]
    fn a_gate_with_a_passed_test_passes_and_keeps_its_log() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        let cmd = shell("echo 'test result: ok. 1 passed; 0 failed' >&2");
        run_logged(cmd, dir.path(), "one").expect("one test passed");
        let log = std::fs::read_to_string(dir.path().join("conformance-one.log")).expect("log");
        assert!(log.contains("1 passed"), "stderr goes to the log: {log}");
    }

    #[cfg(unix)]
    #[test]
    fn a_gate_that_matched_nothing_fails() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        let cmd = shell("echo 'test result: ok. 0 passed; 0 failed; 900 filtered out'");
        let err = run_logged(cmd, dir.path(), "none").expect_err("zero tests");
        assert!(err.to_string().contains("no tests ran for none"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_test_command_fails_the_gate() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        let cmd = shell("echo 'test result: ok. 1 passed'; exit 101");
        assert!(run_logged(cmd, dir.path(), "bad").is_err());
    }

    #[test]
    fn the_totp_manifest_names_the_scaffold_features() {
        let manifest: toml::Table = TOTP_MANIFEST.parse().expect("valid TOML");
        let totp = &manifest["dependencies"]["totp-rs"];
        assert_eq!(totp["version"].as_str(), Some("5"));
        let features: Vec<_> = totp["features"]
            .as_array()
            .expect("features")
            .iter()
            .filter_map(toml::Value::as_str)
            .collect();
        assert_eq!(features, ["qr", "gen_secret", "otpauth"]);
    }
}
