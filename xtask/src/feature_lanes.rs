//! `cargo xtask feature-lane <lane>`: the suites of one `test-features` leg
//! of `ci.yml`.
//!
//! Each leg tests a feature that no default build turns on, so no other job
//! compiles its suites. Each run is written the way a shell reads it, so a
//! reviewer sees the exact command. A run marked [`Check::Passed`] fails
//! unless its output shows one passed test or more: `cargo test` exits 0
//! when a filter matches nothing, so a cfg drift that stopped compiling a
//! suite in would leave the leg green with no coverage.
//!
//! `ci.yml` keeps the reason for each leg in the comment above its step.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use smop::fs::TempDir;
use smop::sh;

use crate::argv;
use crate::conformance::passed;

/// What a run must show beside its exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Check {
    /// The exit code only.
    Exit,
    /// One passed test or more.
    Passed,
    /// One passed test or more, and this line in the output.
    PassedWith(&'static str),
    /// Exactly this many passed tests in one result line.
    PassedExactly(u64),
}

/// One `cargo test` call of a lane.
#[derive(Debug, Clone, Copy)]
pub struct Run {
    /// The command, as a shell reads it.
    pub line: &'static str,
    /// What the run must show.
    pub check: Check,
    /// The name of the suite in an error.
    pub label: &'static str,
}

pub const fn exit(line: &'static str) -> Run {
    Run {
        line,
        check: Check::Exit,
        label: "",
    }
}

pub const fn ran(line: &'static str, label: &'static str) -> Run {
    Run {
        line,
        check: Check::Passed,
        label,
    }
}

pub const fn ran_with(line: &'static str, label: &'static str, needle: &'static str) -> Run {
    Run {
        line,
        check: Check::PassedWith(needle),
        label,
    }
}

/// A run that needs exactly `count` passed tests.
pub const fn ran_exactly(line: &'static str, label: &'static str, count: u64) -> Run {
    Run {
        line,
        check: Check::PassedExactly(count),
        label,
    }
}

/// The autumn-web test that shows `markdown` forwards to autumn-constela's
/// `markdown` node kind.
const CONSTELA_MARKDOWN_CASE: &str =
    "constela::the_markdown_feature_turns_on_the_markdown_node ... ok";

/// Each lane and its runs, in order.
pub const LANES: &[(&str, &[Run])] = &[
    (
        "ledger-capture",
        // The normalization decides each query's fingerprint, and the Ledger
        // profile gate keys on that fingerprint.
        &[ran(
            "cargo test -p autumn-web --features ledger-capture --lib ledger_capture::",
            "ledger_capture unit tests",
        )],
    ),
    (
        "ledger-sqlite",
        // The same features as the SQLite capture of the lane, so the two
        // share one build of autumn-web.
        &[ran(
            r#"cargo test -p autumn-web --features "sqlite,test-support,storage,ledger-capture" --lib ledger_capture::"#,
            "ledger_capture unit tests",
        )],
    ),
    (
        "markdown",
        &[
            exit("cargo test -p autumn-web --features markdown --test integration_tests rich_text"),
            exit("cargo test -p autumn-web --features markdown --lib markdown::"),
            exit("cargo test -p autumn-web --features markdown --doc markdown::"),
            // The user-content sanitizer autumn-web re-exports: its unit
            // tests and doctests.
            ran("cargo test -p autumn-rich-text", "autumn-rich-text tests"),
        ],
    ),
    (
        "constela",
        &[
            // The engine, outside the workspace's feature unification:
            // `markdown` is off, so the `constela.feature_required` path runs.
            // Unit tests, the corpus, the memory gate (its own binary, with a
            // counting global allocator, #2626), the boundary and doctests.
            ran("cargo test -p autumn-constela", "autumn-constela tests"),
            // `markdown` makes the `markdown` node kind reachable.
            ran(
                "cargo test -p autumn-constela --features markdown",
                "autumn-constela tests with markdown",
            ),
            // autumn-web's side: the re-export, the 422, and `markdown`
            // forwarding to the engine. These few tests are autumn-web's only
            // Constela coverage, so a filter that matched nothing fails.
            ran(
                "cargo test -p autumn-web --features constela --test integration_tests constela",
                "autumn-web constela re-export and 422",
            ),
            ran_with(
                r#"cargo test -p autumn-web --features "constela,markdown" --test integration_tests constela"#,
                "autumn-web constela with markdown",
                CONSTELA_MARKDOWN_CASE,
            ),
        ],
    ),
    (
        "inbound-mail",
        &[
            exit(
                r#"cargo test -p autumn-web --features "inbound-mail,inbound-mailgun,inbound-ses,mail" --lib inbound_mail"#,
            ),
            exit(
                r#"cargo test -p autumn-web --features "inbound-mail,inbound-mailgun,inbound-ses,mail,test-support" --test integration_tests inbound_mail"#,
            ),
        ],
    ),
    (
        "i18n",
        &[
            exit("cargo test -p autumn-web --features i18n --lib i18n::"),
            exit(
                r#"cargo test -p autumn-web --features "i18n,test-support" --test integration_tests translatable"#,
            ),
            exit(
                r#"cargo test -p autumn-web --features "i18n,test-support" --test integration_tests nul_message_i18n"#,
            ),
            exit(
                r#"cargo test -p autumn-web --features "i18n,test-support" --test integration_tests guide_fences::i18n_"#,
            ),
        ],
    ),
    (
        "plugin-sandbox",
        &[
            exit("cargo test -p autumn-web --features plugin-sandbox --lib plugin_sandbox"),
            exit(
                r#"cargo test -p autumn-web --features "plugin-sandbox,test-support" --test integration_tests plugin_sandbox"#,
            ),
            exit("cargo test -p autumn-web --features plugin-sandbox --doc plugin_sandbox"),
        ],
    ),
    (
        "system-tests",
        &[
            exit("cargo test -p autumn-web --features system-tests --lib system_test::"),
            exit(
                "cargo test -p autumn-web --features system-tests --test integration_tests system_test_api",
            ),
        ],
    ),
    (
        "redis-tls",
        &[
            ran(
                r#"cargo test -p autumn-web --features "redis,ws" --lib redis_tls::"#,
                "autumn-web redis_tls unit tests",
            ),
            ran(
                "cargo test -p autumn-cache-redis --lib",
                "autumn-cache-redis unit tests",
            ),
            // The pure pagination arithmetic of the job-admin enqueued page
            // (#1186). It needs `redis` and no Docker, so the Docker sweep
            // skips it. The same features as above share one build.
            ran(
                r#"cargo test -p autumn-web --features "redis,ws" --lib job::tests::redis_page_spans"#,
                "redis_page_spans unit tests",
            ),
            // The Redis idempotency store on a current-thread runtime
            // (#3061). It points at a closed port and must fail closed.
            ran(
                r#"cargo test -p autumn-web --features "redis,ws" --lib idempotency::tests::redis_store_on_current_thread"#,
                "redis idempotency current-thread test",
            ),
            // The Redis PING health indicator (#3059), on fake RESP servers.
            ran(
                r#"cargo test -p autumn-web --features "redis,ws" --lib redis_health::"#,
                "redis_health unit tests",
            ),
        ],
    ),
    (
        "tls",
        &[
            ran(
                "cargo test -p autumn-web --features tls --lib tls::",
                "autumn-web tls unit tests",
            ),
            ran(
                r#"cargo test -p autumn-web --features "tls,ws,test-support" --test integration_tests tls_serving::"#,
                "tls_serving",
            ),
            ran(
                r#"cargo test -p autumn-web --features "tls,ws,test-support" --test integration_tests tls_app_surface::"#,
                "tls_app_surface",
            ),
            // ALPN `h2` and `wss://` over h2 extended CONNECT (#2321).
            ran(
                r#"cargo test -p autumn-web --features "tls,ws,test-support" --test integration_tests tls_alpn::"#,
                "tls_alpn",
            ),
            // The SNI resolver and certificate cache need `tls` (#1635). The
            // default `test` lane runs only the feature-free half.
            ran(
                r#"cargo test -p autumn-web --features "tls,ws,test-support" --test integration_tests custom_domains::"#,
                "custom_domains",
            ),
        ],
    ),
    (
        "http3",
        &[
            ran(
                r#"cargo test -p autumn-web --features "http3,test-support" --lib -- http3:: h3_server:: tls::tests::quic"#,
                "autumn-web http3 unit tests",
            ),
            ran(
                r#"cargo test -p autumn-web --features "http3,test-support" --test integration_tests http3_serving::"#,
                "http3_serving",
            ),
        ],
    ),
    (
        "iroh",
        &[
            // `mcp` compiles the MCP host guard test. That test and the
            // router test check a host that the iroh handshake verified.
            // `h3_server::` is the h3 core that iroh shares with `http3`.
            ran(
                r#"cargo test -p autumn-web --features "iroh,test-support,mcp" --lib -- iroh:: h3_server:: cluster::transport::iroh_transport:: config::tests::iroh config::tests::cluster_iroh config::tests::env_override_sets_iroh config::tests::parse_iroh config::tests::an_empty_relay config::tests::a_bad_iroh_section router::tests::trusted_host_accepts_a_host_the_transport_verified mcp::tests::the_host_guard_accepts_a_host_the_transport_verified"#,
                "autumn-web iroh unit tests",
            ),
            // No default build has the `iroh` feature of the CLI.
            ran(
                "cargo test -p autumn-cli --features iroh --bin autumn -- iroh::",
                "autumn-cli iroh unit tests",
            ),
        ],
    ),
    (
        "acme",
        &[
            ran(
                "cargo test -p autumn-web --features acme --lib acme::",
                "autumn-web acme unit tests",
            ),
            ran(
                "cargo test -p autumn-web --features acme --test integration_tests acme_end_to_end::",
                "acme_end_to_end",
            ),
            // Per-tenant issuance, renewal, offboarding and the retention
            // prune (#1635). Only `acme` compiles it.
            ran(
                r#"cargo test -p autumn-web --features "acme,test-support" --test integration_tests custom_domain_issuance::"#,
                "custom_domain_issuance",
            ),
        ],
    ),
    (
        "acme-pebble",
        // One ignored test, which binds the fixed HTTP-01 port of Pebble.
        &[ran(
            "cargo test -p autumn-web --features acme-pebble --test integration_tests acme_pebble:: -- --ignored",
            "acme_pebble",
        )],
    ),
    (
        "sla",
        &[
            ran(
                "cargo test -p autumn-web --features sla --lib sla::",
                "autumn-web sla unit tests",
            ),
            exit("cargo test -p autumn-web --features sla --doc sla"),
            ran(
                "cargo test -p autumn-web --features sla --test integration_tests sla_obligation_macro::",
                "sla_obligation_macro",
            ),
            // Determinism tests: one thread, as in the `sim` shard.
            ran(
                "cargo test -p autumn-web --features sla --test integration_tests sim_sla -- --test-threads=1",
                "sim_sla",
            ),
            ran(
                "cargo test -p autumn-web --features sla --test integration_tests compile_fail::obligation",
                "obligation_compile_fail_tests",
            ),
        ],
    ),
    (
        "webmcp",
        &[
            ran(
                "cargo test -p autumn-web --features webmcp --lib -- webmcp agent_authority",
                "autumn-web webmcp unit tests",
            ),
            // The shim cases run the served script under Node. The step sets
            // `AUTUMN_REQUIRE_NODE`, so a missing Node fails them.
            ran_with(
                "cargo test -p autumn-web --features webmcp --test integration_tests webmcp",
                "webmcp integration tests",
                "shim_behaviour_cases_pass_under_node ... ok",
            ),
        ],
    ),
    (
        "repl",
        &[
            ran(
                "cargo test -p autumn-web --features repl --lib repl::",
                "autumn-web repl unit tests",
            ),
            // `SQLite` cannot stop a running statement, so the prompt sets no
            // call limit there. Only this build compiles that branch.
            ran(
                r#"cargo test -p autumn-web --features "repl,sqlite" --lib repl::"#,
                "autumn-web repl unit tests on SQLite",
            ),
            // The Docker test reads a live Postgres table. The bare Docker
            // sweep does not build `repl`, so it runs here only.
            ran_with(
                r#"cargo test -p autumn-web --features "repl,test-support" --test integration_tests repl_ -- --include-ignored"#,
                "repl integration tests",
                "repl_reads_a_live_table ... ok",
            ),
        ],
    ),
];

/// The runs of `lane`.
pub fn lane(name: &str) -> Option<&'static [Run]> {
    LANES
        .iter()
        .find(|(lane, _)| *lane == name)
        .map(|(_, runs)| *runs)
}

/// Why `output` fails `check`, if it does.
pub fn verdict(check: Check, label: &str, output: &str) -> Option<String> {
    let needle = match check {
        Check::Exit => return None,
        Check::Passed => None,
        Check::PassedWith(needle) => Some(needle),
        Check::PassedExactly(count) => {
            return (!result_counts(output).contains(&count))
                .then(|| format!("{label}: expected {count} passed tests in one result line"));
        }
    };
    if passed(output) == 0 {
        return Some(format!(
            "no tests ran for {label}: the suite is no longer compiled in"
        ));
    }
    needle
        .filter(|needle| !output.contains(needle))
        .map(|needle| format!("{label}: `{needle}` is not in the output"))
}

/// The passed count of each `test result: ok.` line of `output`.
pub fn result_counts(output: &str) -> Vec<u64> {
    output.lines().map(passed).filter(|n| *n > 0).collect()
}

/// Runs every suite of `lane`.
///
/// # Errors
///
/// Returns an error for an unknown lane, a failed run or a failed check.
pub fn feature_lane(name: &str) -> Result<ExitCode> {
    let Some(runs) = lane(name) else {
        let names: Vec<_> = LANES.iter().map(|(lane, _)| *lane).collect();
        bail!("no lane `{name}`; the lanes are {}", names.join(", "));
    };
    run_logged(name, runs, &[])
}

/// The directory for the logs of a lane: `runner_temp` in CI, else a new
/// temp dir. Hold the returned guard until the logs are read.
///
/// # Errors
///
/// Returns an error when no temp dir can be made.
pub fn log_dir(runner_temp: Option<OsString>) -> Result<(Option<TempDir>, PathBuf)> {
    if let Some(dir) = runner_temp {
        return Ok((None, PathBuf::from(dir)));
    }
    let scratch = smop::fs::temp_dir()?;
    let dir = scratch.path().to_path_buf();
    Ok((Some(scratch), dir))
}

/// Run a lane like [`run_lane_with`], with its logs in [`log_dir`] of
/// `RUNNER_TEMP`.
///
/// # Errors
///
/// Returns an error when a command fails or a check does not hold.
pub fn run_logged(name: &str, runs: &[Run], vars: &[(&str, &str)]) -> Result<ExitCode> {
    let (_scratch, dir) = log_dir(std::env::var_os("RUNNER_TEMP"))?;
    run_lane_with(name, runs, &dir, vars)?;
    Ok(ExitCode::SUCCESS)
}

/// Run each command of a lane, with its output teed to a log in `dir`, and
/// `$NAME` in a word replaced by the value of `NAME` in `vars`.
///
/// # Errors
///
/// Returns an error when a command fails or a check does not hold.
pub fn run_lane_with(name: &str, runs: &[Run], dir: &Path, vars: &[(&str, &str)]) -> Result<()> {
    for (index, run) in runs.iter().enumerate() {
        let log = dir.join(format!("{name}-{index}.log"));
        run_one(run, &log, vars)?;
    }
    Ok(())
}

/// The words of `line`, with each `$NAME` of `vars` replaced by its value.
///
/// # Errors
///
/// Returns an error for a line that does not split, or a `$` that is left.
pub fn expand(line: &str, vars: &[(&str, &str)]) -> Result<Vec<String>> {
    let mut words = argv::split(line)?;
    for word in &mut words {
        for (name, value) in vars {
            *word = word.replace(&format!("${name}"), value);
        }
        if word.contains('$') {
            bail!("no value for a variable in `{word}`: {line}");
        }
    }
    Ok(words)
}

fn run_one(run: &Run, log: &Path, vars: &[(&str, &str)]) -> Result<()> {
    let words = expand(run.line, vars)?;
    let (program, args) = words.split_first().context("an empty command")?;
    let cmd = sh::cmd(program).args(args).echo();
    if run.check == Check::Exit {
        return cmd.run();
    }
    cmd.stderr_to_stdout().log_stdout(log).run()?;
    let output =
        std::fs::read_to_string(log).with_context(|| format!("reading {}", log.display()))?;
    if let Some(message) = verdict(run.check, run.label, &output) {
        println!("::error::{message}");
        bail!("{message}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expand_replaces_each_named_variable_and_refuses_the_rest() {
        let words = expand(
            r#"cargo test --features "$A,x" -- $B"#,
            &[("A", "a,b"), ("B", "f")],
        )
        .expect("both are named");
        assert_eq!(words, ["cargo", "test", "--features", "a,b,x", "--", "f"]);
        assert!(expand("cargo test $C", &[("A", "a")]).is_err());
        assert_eq!(
            expand("cargo test", &[]).expect("no variables"),
            ["cargo", "test"]
        );
    }

    #[test]
    fn the_constructors_set_the_check_and_the_label() {
        assert_eq!(exit("a").check, Check::Exit);
        assert_eq!(ran("a", "l").check, Check::Passed);
        assert_eq!(ran_with("a", "l", "n").check, Check::PassedWith("n"));
        let exact = ran_exactly("a", "l", 3);
        assert_eq!(
            (exact.line, exact.label, exact.check),
            ("a", "l", Check::PassedExactly(3))
        );
    }

    #[test]
    fn log_dir_uses_the_runner_temp_or_a_new_temp_dir() {
        let (guard, dir) = log_dir(Some(OsString::from("/runner/temp"))).expect("a dir");
        assert!(guard.is_none());
        assert_eq!(dir, PathBuf::from("/runner/temp"));
        let (guard, dir) = log_dir(None).expect("a temp dir");
        let guard = guard.expect("a guard");
        assert_eq!(guard.path(), dir);
        assert!(dir.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn run_logged_runs_each_command_and_reports_success() {
        let runs = [
            exit("sh -c true"),
            ran(r#"sh -c "echo 'test result: ok. 1 passed'""#, "one"),
        ];
        assert!(run_logged("probe", &runs, &[]).is_ok());
        assert!(run_logged("probe", &[exit("sh -c false")], &[]).is_err());
    }

    #[test]
    fn every_run_is_one_cargo_test_command() {
        for (name, runs) in LANES {
            assert!(!runs.is_empty(), "lane `{name}` has no runs");
            for run in *runs {
                let words = argv::split(run.line).expect("a valid command");
                assert_eq!(words[..2], ["cargo", "test"], "{name}: {}", run.line);
                if run.check != Check::Exit {
                    assert!(!run.label.is_empty(), "{name}: a checked run needs a label");
                }
            }
        }
    }

    #[test]
    fn ci_runs_every_lane_and_names_no_other() {
        let ci = std::fs::read_to_string(crate::repo_root().join(".github/workflows/ci.yml"))
            .expect("read ci.yml")
            .replace("\r\n", "\n");
        let called: Vec<&str> = ci
            .lines()
            .filter_map(|l| l.trim().strip_prefix("run: cargo xtask feature-lane "))
            .collect();
        for (name, _) in LANES {
            assert!(
                called.contains(name),
                "ci.yml runs no `feature-lane {name}`"
            );
        }
        for name in called {
            assert!(lane(name).is_some(), "ci.yml runs an unknown lane `{name}`");
        }
    }

    #[test]
    fn lane_names_are_unique() {
        let mut names: Vec<_> = LANES.iter().map(|(name, _)| *name).collect();
        names.sort_unstable();
        let count = names.len();
        names.dedup();
        assert_eq!(names.len(), count);
    }

    #[test]
    fn an_unknown_lane_names_the_lanes() {
        let err = feature_lane("no-such-lane").expect_err("unknown");
        assert!(err.to_string().contains("tls"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn a_lane_runs_in_order_and_stops_at_a_failure() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        let runs = [
            ran(r#"sh -c "echo 'test result: ok. 1 passed'""#, "first"),
            exit("sh -c false"),
            ran(r#"sh -c "echo 'test result: ok. 1 passed'""#, "never"),
        ];
        assert!(run_lane_with("demo", &runs, dir.path(), &[]).is_err());
        assert!(dir.path().join("demo-0.log").is_file());
        assert!(
            !dir.path().join("demo-2.log").exists(),
            "it stops at the failure"
        );
        run_lane_with("ok", &runs[..1], dir.path(), &[]).expect("one passed");
    }

    #[test]
    fn lane_finds_a_known_lane_only() {
        assert!(lane("tls").is_some_and(|runs| runs.len() == 5));
        assert!(lane("no-such-lane").is_none());
    }

    #[test]
    fn a_suite_that_ran_nothing_fails_its_check() {
        let none = "test result: ok. 0 passed; 0 failed; 12 filtered out\n";
        let one = "test x ... ok\ntest result: ok. 1 passed; 0 failed\n";
        assert!(verdict(Check::Exit, "x", none).is_none());
        assert!(verdict(Check::Passed, "tls", one).is_none());
        let message = verdict(Check::Passed, "tls", none).expect("fails");
        assert!(message.starts_with("no tests ran for tls"), "{message}");
    }

    #[test]
    fn an_exact_count_needs_one_matching_result_line() {
        let check = Check::PassedExactly(4);
        assert!(verdict(check, "pg", "test result: ok. 4 passed; 0 failed\n").is_none());
        let three = verdict(check, "pg", "test result: ok. 3 passed\n").expect("fails");
        assert!(three.contains("expected 4"), "{three}");
        assert!(verdict(check, "pg", "test result: ok. 40 passed\n").is_some());
        assert!(verdict(check, "pg", "").is_some());
    }

    /// autumn-web's few Constela tests are its only proof of the re-export
    /// and the `422`, so a run that matched nothing must fail the lane, and
    /// the `markdown` run must show the forwarding test compiled in.
    #[test]
    fn every_constela_run_must_show_its_tests_ran() {
        let runs = lane("constela").expect("the constela lane");
        for run in runs {
            assert_ne!(run.check, Check::Exit, "{}", run.line);
        }
        assert!(
            runs.iter()
                .any(|run| run.line.contains(r#""constela,markdown""#)
                    && run.check == Check::PassedWith(CONSTELA_MARKDOWN_CASE)),
            "the `constela,markdown` run must name {CONSTELA_MARKDOWN_CASE}"
        );
    }

    #[test]
    fn a_named_case_must_be_in_the_output() {
        let check = Check::PassedWith("test shim ... ok");
        let without = "test other ... ok\ntest result: ok. 1 passed\n";
        let with = "test shim ... ok\ntest result: ok. 1 passed\n";
        assert!(verdict(check, "webmcp", with).is_none());
        let message = verdict(check, "webmcp", without).expect("fails");
        assert!(message.contains("`test shim ... ok`"), "{message}");
    }

    #[cfg(unix)]
    #[test]
    fn run_one_checks_the_teed_output() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        let log = dir.path().join("a.log");
        let good = Run {
            line: r#"sh -c "echo 'test result: ok. 2 passed'""#,
            check: Check::Passed,
            label: "good",
        };
        run_one(&good, &log, &[]).expect("two passed");
        assert!(
            std::fs::read_to_string(&log)
                .expect("log")
                .contains("2 passed")
        );
        let empty = Run {
            line: r#"sh -c "echo 'test result: ok. 0 passed'""#,
            check: Check::Passed,
            label: "empty",
        };
        assert!(run_one(&empty, &log, &[]).is_err());
        assert!(run_one(&exit("sh -c true"), &log, &[]).is_ok());
        assert!(run_one(&exit("sh -c false"), &log, &[]).is_err());
    }
}
