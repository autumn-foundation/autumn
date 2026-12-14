//! The scaffold phases: paths, `autumn new`, `doctor`, `setup`, the build,
//! and the tier policy.

use std::path::Path;

use anyhow::{Context, Result, bail};
use regex::Regex;

use super::{Journey, append, capture, child, group, read_or_empty, run, tail};

/// Export the journey paths. Both live under `RUNNER_TEMP`, outside the
/// checkout: a project nested under this repo inherits `.cargo/config.toml`
/// and the workspace `[patch.crates-io]` by directory ancestry, which would
/// change what the journey tests. The managed cluster's data dir is there
/// too, so its sibling secrets (`.autumn-pg-superuser`, `.autumn-pg-url`)
/// stay out of any uploaded artifact.
///
/// The data dir is pinned, not left to resolve under `%LOCALAPPDATA%`, so the
/// boot and shutdown checks look at a known path. Re-deriving autumn's own
/// resolution would make the test agree with a bug.
///
/// # Errors
///
/// Returns an error when `GITHUB_ENV` cannot be written.
pub fn paths(temp: &Path, github_env: &Path) -> Result<()> {
    let journey = temp.join("journey");
    let pg = temp.join("tier1-pg");
    append(
        github_env,
        &format!(
            "JOURNEY_DIR={}\nAUTUMN_MANAGED_PG_DATA_DIR={}\n",
            journey.display(),
            pg.display()
        ),
    )
}

/// `autumn new tier1_app --bundled-pg`, then a `[patch.crates-io]` that
/// builds the scaffold against this commit's autumn-web. Without the patch
/// the job would gate the last release instead of the pull request.
///
/// The scaffold sets `[profile.dev] debug = "line-tables-only"` (issue
/// #2448). This phase does not override it: the job must test the scaffold.
///
/// # Errors
///
/// Returns an error when the scaffold is not made.
pub fn new(journey: &Journey) -> Result<()> {
    std::fs::create_dir_all(&journey.dir)
        .with_context(|| format!("creating {}", journey.dir.display()))?;
    let mut cmd = child(&journey.autumn);
    cmd.args(["new", "tier1_app", "--bundled-pg"])
        .current_dir(&journey.dir);
    run(&mut cmd, "autumn new")?;
    let manifest = journey.app_dir().join("Cargo.toml");
    if !manifest.is_file() {
        bail!("scaffold produced no Cargo.toml");
    }
    let web = journey.workspace.join("crates").join("autumn-web");
    append(&manifest, &patch_section(&web))?;
    group(
        "generated Cargo.toml tail",
        &tail(&read_or_empty(&manifest), 12),
    );
    Ok(())
}

/// The `[patch.crates-io]` section for the autumn-web at `web`, with forward
/// slashes so that TOML reads a Windows path as it is.
#[must_use]
pub fn patch_section(web: &Path) -> String {
    let path = web.display().to_string().replace('\\', "/");
    format!("\n[patch.crates-io]\nautumn-web = {{ path = \"{path}\" }}\n")
}

/// `autumn doctor --json` runs the `platform_support` check, which reports
/// both tiers and passes.
///
/// The JSON is graded, not the exit code: this scaffold warns on purpose,
/// with no database configured yet. Only standard output is read, so
/// subprocess noise on standard error cannot break the JSON.
///
/// # Errors
///
/// Returns an error when the check is missing or does not hold.
pub fn doctor(journey: &Journey) -> Result<()> {
    let ran = capture(&mut journey.autumn(&["doctor", "--json"]))?;
    println!("{}", ran.stdout);
    grade_doctor(&ran.stdout)
}

/// The `platform_support` grade of a `doctor --json` report.
///
/// # Errors
///
/// Returns an error naming the clause that does not hold.
pub fn grade_doctor(json: &str) -> Result<()> {
    let check = doctor_check(json, "platform_support")?
        .context("doctor did not run the platform_support check")?;
    let detail = check.detail;
    if !matches(r"(?i)Tier 1", &detail) {
        bail!("platform_support did not report Tier 1: {detail}");
    }
    if !matches(r"(?i)Tier 2", &detail) {
        bail!("platform_support did not report Tier 2: {detail}");
    }
    if matches(r"(?i)vcpkg", &detail) {
        bail!(
            "platform_support still asks for vcpkg/OpenSSL, which webauthn-rs 0.6 does not need: {detail}"
        );
    }
    // `doctor` is itself a Tier 1 command, and `--strict` must not reject a
    // machine for being a Windows one. So the check passes, not warns.
    // `CheckStatus` serializes lowercase.
    if !check.status.eq_ignore_ascii_case("pass") {
        bail!(
            "platform_support must pass so it cannot fail --strict: {}",
            check.status
        );
    }
    Ok(())
}

/// One check of a `doctor --json` report.
#[derive(Debug, PartialEq, Eq)]
pub struct DoctorCheck {
    /// Its `status`.
    pub status: String,
    /// Its `detail`.
    pub detail: String,
}

/// The check `name` of a `doctor --json` report, if it ran.
///
/// # Errors
///
/// Returns an error when the report is not JSON.
pub fn doctor_check(json: &str, name: &str) -> Result<Option<DoctorCheck>> {
    let report: serde_json::Value =
        serde_json::from_str(json.trim()).context("doctor --json printed no JSON report")?;
    let Some(checks) = report.get("checks").and_then(serde_json::Value::as_array) else {
        return Ok(None);
    };
    let text = |check: &serde_json::Value, key: &str| {
        check
            .get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    Ok(checks
        .iter()
        .find(|check| check.get("name").and_then(serde_json::Value::as_str) == Some(name))
        .map(|check| DoctorCheck {
            status: text(check, "status"),
            detail: text(check, "detail"),
        }))
}

/// `autumn setup`.
///
/// # Errors
///
/// Returns an error when it exits non-zero.
pub fn setup(journey: &Journey) -> Result<()> {
    run(&mut journey.autumn(&["setup"]), "autumn setup")
}

/// The scaffold builds against this commit, and its build consumed the
/// Tailwind CLI that `setup` installed.
///
/// The build output goes to `app-build.log` too, so a failure is shown in
/// this step and uploaded as an artifact. The Actions logs API truncates.
///
/// # Errors
///
/// Returns an error when the build fails or a check does not hold.
pub fn build(journey: &Journey) -> Result<()> {
    disk_free();
    let log = journey.dir.join("app-build.log");
    let mut cargo = smop::sh::cmd(&journey.cargo)
        .arg("build")
        .dir(journey.app_dir());
    for (key, _) in std::env::vars_os() {
        if super::is_cargo_run_var(&key) {
            cargo = cargo.env_remove(key);
        }
    }
    let status = cargo.stderr_to_stdout().log_stdout(&log).status()?;
    disk_free();
    if !status.success() {
        group(
            "cargo build output (last 150 lines)",
            &tail(&read_or_empty(&log), 150),
        );
        let code = super::code_text(status.code());
        println!(
            "::error::the scaffolded app did not build (cargo exit {code}) - see the group above and the windows-tier1-logs artifact"
        );
        bail!("the scaffolded app did not build (cargo exit {code})");
    }
    let lock = std::fs::read_to_string(journey.app_dir().join("Cargo.lock"))
        .context("reading the scaffold's Cargo.lock")?;
    check_patched(&lock)?;
    check_tailwind(journey)
}

/// The free space of drive D, where the shared target dir lives. A full
/// disk shows up as an unrelated compiler error.
fn disk_free() {
    if !cfg!(windows) {
        return;
    }
    let mut cmd = std::process::Command::new("cmd");
    cmd.args(["/C", "dir", "D:\\"]);
    if let Ok(ran) = capture(&mut cmd)
        && let Some(line) = ran.stdout.lines().rfind(|line| line.contains("bytes free"))
    {
        println!("D: {}", line.trim());
    }
}

/// Cargo does not fail on an unused `[patch.crates-io]`: it warns and builds
/// against the registry. So the `[[package]]` entry of autumn-web must have
/// no `source`. Only that entry is read: a pattern over the whole file
/// would run on to the next registry package and fail a good build.
///
/// # Errors
///
/// Returns an error when autumn-web is missing or came from a registry.
pub fn check_patched(lock: &str) -> Result<()> {
    let name = Regex::new(r#"(?m)^\s*name\s*=\s*"autumn-web"\s*$"#)?;
    let source = Regex::new(r"(?m)^\s*source\s*=")?;
    let block = lock
        .split("[[package]]")
        .find(|block| name.is_match(block))
        .context("autumn-web is not in Cargo.lock at all")?;
    if source.is_match(block) {
        bail!(
            "autumn-web resolved from a registry - the [patch.crates-io] override did not take. Its lock entry: {block}"
        );
    }
    Ok(())
}

/// `setup` installed Tailwind where `autumn dev` and `build.rs` look for it,
/// and `build.rs` ran it (issue #2457). `static/css/autumn.css` ships in no
/// template, so only a real Tailwind run makes it. A missing CLI is treated
/// as optional by the build, which is the silent failure this catches.
fn check_tailwind(journey: &Journey) -> Result<()> {
    let bin = journey
        .target_dir
        .join("autumn")
        .join(format!("tailwindcss{}", std::env::consts::EXE_SUFFIX));
    if !bin.is_file() {
        bail!(
            "autumn setup did not install Tailwind where autumn dev/build.rs look for it: {}",
            bin.display()
        );
    }
    let css = journey
        .app_dir()
        .join("static")
        .join("css")
        .join("autumn.css");
    let Ok(meta) = std::fs::metadata(&css) else {
        bail!(
            "build.rs never ran Tailwind: {} was not generated",
            css.display()
        );
    };
    if meta.len() < 100 {
        bail!(
            "generated {} is suspiciously small ({} bytes) - Tailwind likely did not run against real content",
            css.display(),
            meta.len()
        );
    }
    println!(
        "Tailwind CLI consumed from {}; generated {} ({} bytes)",
        bin.display(),
        css.display(),
        meta.len()
    );
    Ok(())
}

/// A Tier 2 command fails fast on native Windows and names the tier and
/// WSL2. A Tier 1 command is not refused.
///
/// # Errors
///
/// Returns an error naming the clause that does not hold.
pub fn policy(journey: &Journey) -> Result<()> {
    let status = capture(&mut journey.autumn(&["serve", "status"]))?;
    println!("{}", status.both());
    let deploy = capture(&mut journey.autumn(&["deploy", "up"]))?;
    println!("{}", deploy.both());
    let check = capture(&mut journey.autumn(&["deploy", "check"]))?;
    println!("{}", check.both());
    grade_policy(&status.both(), deploy.ok(), &deploy.both(), &check.both())
}

/// The grade of the three policy commands.
///
/// The daemon lifecycle was Tier 2 until #1639 and is Tier 1 now, so its
/// refusal must be gone. `deploy up` is Tier 2 and must refuse. `deploy
/// check` is Tier 1 (it grades config and probes reachability with a
/// portable TCP connect), so it must run. It still exits non-zero here,
/// because the scaffold configures no `[deploy] host`: the point is which
/// failure it is.
///
/// # Errors
///
/// Returns an error naming the clause that does not hold.
pub fn grade_policy(status: &str, deploy_ok: bool, deploy: &str, check: &str) -> Result<()> {
    if matches(r"(?i)Tier 2", status) {
        bail!("the daemon lifecycle must not refuse on native Windows: {status}");
    }
    if matches(r"(?i)WSL2", status) {
        bail!("the daemon lifecycle must not point at WSL2: {status}");
    }
    if deploy_ok {
        bail!("autumn deploy up must not succeed on native Windows");
    }
    if !matches(r"(?i)Tier 2", deploy) {
        bail!("the deploy refusal did not name the tier: {deploy}");
    }
    if !matches(r"(?i)WSL2", deploy) {
        bail!("the deploy refusal did not name WSL2: {deploy}");
    }
    if matches(r"(?i)failed to load configuration", deploy) {
        bail!("the refusal must not masquerade as a config error: {deploy}");
    }
    if matches(r"(?i)Tier 2", check) {
        bail!("autumn deploy check is Tier 1 and must run natively: {check}");
    }
    if !matches(r"(?i)\[deploy\] host", check) {
        bail!("deploy check did not reach its config grading: {check}");
    }
    Ok(())
}

/// True when `pattern` matches `text`. The patterns are constants, so a bad
/// one is a bug that the tests catch.
#[must_use]
pub fn matches(pattern: &str, text: &str) -> bool {
    Regex::new(pattern).is_ok_and(|re| re.is_match(text))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::journey::fixture;

    fn doctor_json(status: &str, detail: &str) -> String {
        serde_json::json!({
            "checks": [
                {"name": "rust", "status": "pass", "detail": "ok"},
                {"name": "platform_support", "status": status, "detail": detail},
            ]
        })
        .to_string()
    }

    #[test]
    fn the_doctor_grade() {
        let good = "Windows: Tier 1 for new, dev; Tier 2 for deploy (use WSL2)";
        assert!(grade_doctor(&doctor_json("pass", good)).is_ok());
        assert!(grade_doctor(&doctor_json("PASS", good)).is_ok());
        for (status, detail, needle) in [
            ("pass", "Tier 2 only", "Tier 1"),
            ("pass", "Tier 1 only", "Tier 2"),
            ("pass", "Tier 1, Tier 2, install vcpkg", "vcpkg"),
            ("warn", good, "must pass"),
        ] {
            let error = grade_doctor(&doctor_json(status, detail)).expect_err(needle);
            assert!(error.to_string().contains(needle), "{error}");
        }
        let none = grade_doctor(r#"{"checks": []}"#).expect_err("no check");
        assert!(none.to_string().contains("did not run"), "{none}");
        assert!(grade_doctor("not json").is_err());
        assert_eq!(doctor_check("{}", "x").expect("json"), None);
    }

    #[test]
    fn the_patch_check_reads_only_the_autumn_web_entry() {
        let patched = "[[package]]\nname = \"autumn-web\"\nversion = \"0.12.0\"\n\n[[package]]\nname = \"serde\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
        assert!(check_patched(patched).is_ok());
        let registry = "[[package]]\nname = \"autumn-web\"\nsource = \"registry+x\"\n";
        let error = check_patched(registry).expect_err("from a registry");
        assert!(error.to_string().contains("did not take"), "{error}");
        assert!(check_patched("[[package]]\nname = \"serde\"\n").is_err());
        assert_eq!(
            patch_section(Path::new(r"D:\a\autumn\crates\autumn-web")),
            "\n[patch.crates-io]\nautumn-web = { path = \"D:/a/autumn/crates/autumn-web\" }\n"
        );
    }

    #[test]
    fn the_policy_grade() {
        let refused = "error: autumn deploy up is Tier 2 on native Windows; use WSL2";
        let checked = "error: [deploy] host is not set";
        assert!(grade_policy("no daemon running", false, refused, checked).is_ok());
        for (status, ok, deploy, check, needle) in [
            (
                "Tier 2 on Windows",
                false,
                refused,
                checked,
                "must not refuse",
            ),
            ("use wsl2", false, refused, checked, "WSL2"),
            ("", true, refused, checked, "must not succeed"),
            ("", false, "use WSL2", checked, "name the tier"),
            ("", false, "Tier 2", checked, "name WSL2"),
            (
                "",
                false,
                "Tier 2 WSL2 failed to load configuration",
                checked,
                "masquerade",
            ),
            ("", false, refused, "Tier 2", "must run natively"),
            ("", false, refused, "ok", "config grading"),
        ] {
            let error = grade_policy(status, ok, deploy, check).expect_err(needle);
            assert!(error.to_string().contains(needle), "{needle}: {error}");
        }
    }

    #[test]
    fn paths_exports_both_dirs() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        let env = dir.path().join("env");
        paths(Path::new("/tmp/rt"), &env).expect("paths");
        assert_eq!(
            read_or_empty(&env),
            "JOURNEY_DIR=/tmp/rt/journey\nAUTUMN_MANAGED_PG_DATA_DIR=/tmp/rt/tier1-pg\n"
        );
    }

    #[test]
    fn new_scaffolds_and_patches() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        let journey = fixture::journey(dir.path());
        fixture::autumn(
            &journey,
            r#"test "$1 $2 $3" = "new tier1_app --bundled-pg" || exit 9
mkdir -p tier1_app && echo '[package]' > tier1_app/Cargo.toml"#,
        );
        new(&journey).expect("new");
        let manifest = read_or_empty(&journey.app_dir().join("Cargo.toml"));
        assert!(
            manifest.contains("[patch.crates-io]\nautumn-web = { path ="),
            "{manifest}"
        );
        fixture::autumn(&journey, "exit 0");
        std::fs::remove_file(journey.app_dir().join("Cargo.toml")).expect("rm");
        let error = new(&journey).expect_err("no manifest");
        assert!(error.to_string().contains("no Cargo.toml"), "{error}");
        fixture::autumn(&journey, "exit 2");
        assert!(new(&journey).is_err());
    }

    #[test]
    fn doctor_setup_and_policy_run_the_cli() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        let journey = fixture::journey(dir.path());
        let json = doctor_json("pass", "Tier 1 and Tier 2");
        fixture::autumn(
            &journey,
            &format!(
                r#"case "$1 $2" in
"doctor --json") echo '{json}'; echo noise >&2 ;;
"setup ") exit 0 ;;
"serve status") echo "no daemon running"; exit 3 ;;
"deploy up") echo "deploy up is Tier 2 here; use WSL2" >&2; exit 1 ;;
"deploy check") echo "[deploy] host is missing" >&2; exit 1 ;;
*) exit 9 ;;
esac"#
            ),
        );
        doctor(&journey).expect("doctor");
        setup(&journey).expect("setup");
        policy(&journey).expect("policy");
        fixture::autumn(&journey, "exit 1");
        assert!(setup(&journey).is_err());
        assert!(doctor(&journey).is_err());
        assert!(policy(&journey).is_err());
    }

    #[test]
    fn build_checks_the_lock_and_tailwind() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        let journey = fixture::journey(dir.path());
        let bin = dir.path().join("bin");
        let app = journey.app_dir();
        // A fake `cargo`: the build passes, then fails when it is rewritten.
        fixture::script(&bin.join("cargo"), "echo building");
        let tailwind = journey
            .target_dir
            .join("autumn")
            .join(format!("tailwindcss{}", std::env::consts::EXE_SUFFIX));
        std::fs::create_dir_all(tailwind.parent().expect("parent")).expect("mkdir");
        std::fs::write(&tailwind, "").expect("tailwind");
        std::fs::create_dir_all(app.join("static/css")).expect("mkdir");
        std::fs::write(app.join("static/css/autumn.css"), "x".repeat(200)).expect("css");
        std::fs::write(
            app.join("Cargo.lock"),
            "[[package]]\nname = \"autumn-web\"\n",
        )
        .expect("lock");
        build(&journey).expect("build passes");
        assert!(read_or_empty(&journey.dir.join("app-build.log")).contains("building"));
        std::fs::write(app.join("static/css/autumn.css"), "x").expect("css");
        let small = build(&journey).expect_err("small css");
        assert!(small.to_string().contains("suspiciously small"), "{small}");
        std::fs::remove_file(app.join("static/css/autumn.css")).expect("rm");
        let missing = build(&journey).expect_err("no css");
        assert!(
            missing.to_string().contains("never ran Tailwind"),
            "{missing}"
        );
        std::fs::remove_file(&tailwind).expect("rm");
        let no_cli = build(&journey).expect_err("no tailwind");
        assert!(
            no_cli.to_string().contains("did not install Tailwind"),
            "{no_cli}"
        );
        fixture::script(&bin.join("cargo"), "echo broken; exit 101");
        let failed = build(&journey).expect_err("build fails");
        assert!(failed.to_string().contains("cargo exit 101"), "{failed}");
    }
}
