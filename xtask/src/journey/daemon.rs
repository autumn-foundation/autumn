//! The daemon lifecycle phases (#1639): start and discovery, the draining
//! stop, restart, and the boot-start Windows service.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use regex::Regex;

use super::runtime::check_cluster_stopped;
use super::scaffold::{doctor_check, matches};
use super::{Journey, append, capture, group, http_status, kill, read_or_empty, run, wait_until};

/// The first match of `pattern`'s group 1 in `text`.
#[must_use]
pub fn field(pattern: &str, text: &str) -> Option<String> {
    Regex::new(pattern)
        .ok()?
        .captures(text)?
        .get(1)
        .map(|found| found.as_str().to_owned())
}

/// The `address` of a `serve.addr` file.
#[must_use]
pub fn address(addr: &str) -> Option<String> {
    field(r#"address\s*=\s*"([^"]+)""#, addr)
}

/// The `pid` of a `serve.addr` file.
#[must_use]
pub fn pid(addr: &str) -> Option<u32> {
    field(r"pid\s*=\s*(\d+)", addr)?.parse().ok()
}

/// The `stop_budget_secs` of a `serve.addr` file.
#[must_use]
pub fn stop_budget(addr: &str) -> Option<u64> {
    field(r"stop_budget_secs\s*=\s*(\d+)", addr)?.parse().ok()
}

/// The first file named `name` under `root`, depth first.
#[must_use]
pub fn find_file(root: &Path, name: &str) -> Option<PathBuf> {
    let mut entries: Vec<_> = std::fs::read_dir(root).ok()?.flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_file(&path, name) {
                return Some(found);
            }
        } else if entry.file_name() == name {
            return Some(path);
        }
    }
    None
}

/// The resolved stop budget must cover the configured prestop grace, or a
/// drain timed against it proves nothing.
fn check_budget(addr: &str, grace: Duration, whose: &str) -> Result<()> {
    let Some(budget) = stop_budget(addr) else {
        bail!("{whose} recorded no stop budget: {addr}");
    };
    if budget < grace.as_secs() {
        bail!(
            "{whose} resolved a {budget}s drain budget; the {}s prestop grace did not reach it, so the drain timing proves nothing",
            grace.as_secs()
        );
    }
    Ok(())
}

/// The daemon starts, is discoverable, and serves (AC-1 of #1639): a
/// readiness-gated start, a discovery file that names the transport and
/// address, a status exit code, a served request, and a single-instance
/// guard.
///
/// It reuses the cluster that the earlier steps made: the CLI overrides
/// `AUTUMN_MANAGED_PG_DATA_DIR` only for a bundled start. The app still
/// supervises it, which is what makes the stop step's teardown check mean
/// something.
///
/// # Errors
///
/// Returns an error naming the clause that does not hold.
pub fn daemon(journey: &Journey) -> Result<()> {
    let state = journey
        .dir
        .parent()
        .unwrap_or(&journey.dir)
        .join("daemon-state");
    journey.export("AUTUMN_RUNTIME_DIR", &state.display().to_string())?;
    let mut journey = journey.clone();
    journey.runtime_dir = Some(state.clone());

    run(
        &mut journey.autumn(&["serve", "--daemon"]),
        "autumn serve --daemon",
    )?;

    // Find the discovery file without re-deriving autumn's namespacing,
    // which would make the test agree with a bug.
    let addr_file = find_file(&state, "serve.addr")
        .with_context(|| format!("no serve.addr was written under {}", state.display()))?;
    let addr = read_or_empty(&addr_file);
    println!("--- serve.addr ---\n{addr}");
    if !matches(r#"(?i)transport\s*=\s*"tcp""#, &addr) {
        bail!("serve.addr did not record a tcp transport: {addr}");
    }
    let endpoint =
        address(&addr).with_context(|| format!("serve.addr recorded no address: {addr}"))?;
    journey.export("DAEMON_ADDR_FILE", &addr_file.display().to_string())?;
    journey.export("DAEMON_ENDPOINT", &endpoint)?;

    let status = super::capture(&mut journey.autumn(&["serve", "status"]))?;
    println!("{}", status.both());
    if !status.ok() {
        bail!(
            "serve status exited {} while running",
            super::code_text(status.code)
        );
    }
    if !matches(r"(?i)running", &status.both()) {
        bail!("serve status did not report running: {}", status.both());
    }
    if !status.both().contains(&endpoint) {
        bail!(
            "serve status did not name the recorded endpoint: {}",
            status.both()
        );
    }

    // Readiness is gated on startup, so this needs no retry. If it does, the
    // gate is broken.
    let code = http_status(&endpoint, "/health", Duration::from_secs(10));
    if code != Some(200) {
        bail!("GET /health returned {code:?}");
    }

    let second = capture(&mut journey.autumn(&["serve", "--daemon"]))?;
    println!("{}", second.both());
    if second.ok() {
        bail!("a second `--daemon` start must be rejected");
    }
    if !matches(r"(?i)already running", &second.both()) {
        bail!("the rejection did not say why: {}", second.both());
    }
    Ok(())
}

/// The daemon's discovery file and endpoint, from the daemon step.
fn daemon_env(journey: &Journey) -> Result<(PathBuf, String)> {
    let addr_file = journey
        .addr_file
        .clone()
        .context("DAEMON_ADDR_FILE is not set: run the daemon phase first")?;
    let endpoint = journey
        .endpoint
        .clone()
        .context("DAEMON_ENDPOINT is not set: run the daemon phase first")?;
    Ok((addr_file, endpoint))
}

/// One probe line: seconds since the probe began, and both answers.
#[must_use]
pub fn probe_line(at: Duration, hello: Option<u16>, health: Option<u16>) -> String {
    let code = |code: Option<u16>| code.map_or_else(|| "REFUSED".to_owned(), |c| c.to_string());
    format!(
        "{:.3},hello={},health={}",
        at.as_secs_f64(),
        code(hello),
        code(health)
    )
}

/// Probe `/hello` and `/health` every 200ms until `done`. Each line holds
/// both outcomes, timed from `origin`.
///
/// `/hello`, an application route, grades the drain. `/health` is an alias
/// for the readiness probe, which phase 2 of the shutdown flips to 503 on
/// purpose, strictly before the listener closes, so a load balancer
/// deregisters the replica while real traffic is still served. A 503 is an
/// answer: only a refused connection is `REFUSED`.
fn probe(endpoint: &str, origin: Instant, done: &AtomicBool, log: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    let deadline = origin + Duration::from_mins(1);
    while !done.load(Ordering::SeqCst) && Instant::now() < deadline {
        let at = origin.elapsed();
        let hello = http_status(endpoint, "/hello", Duration::from_secs(5));
        let health = http_status(endpoint, "/health", Duration::from_secs(5));
        let line = probe_line(at, hello, health);
        let _ = append(log, &format!("{line}\n"));
        lines.push(line);
        std::thread::sleep(Duration::from_millis(200));
    }
    lines
}

/// The grade of a drain: the probe lines, the second the stop began and
/// how long the stop took, all from the probe's origin.
///
/// Each clause alone has a hole. The stop must take at least the prestop
/// grace (a hard kill returns at once). Application requests sent after the
/// stop began must succeed in one unbroken run that covers the grace (the
/// issue's metric: 0 failed in-flight requests; one success somewhere would
/// be far too weak). Readiness must report 503 in that window (so this is a
/// drain, not a slow death).
///
/// # Errors
///
/// Returns an error naming the clause that does not hold.
pub fn grade_drain(
    lines: &[String],
    began: f64,
    took: Duration,
    grace: Duration,
) -> Result<String> {
    let grace_secs = grace.as_secs_f64();
    if took.as_secs_f64() < grace_secs - 1.0 {
        bail!(
            "stop returned in {:.1}s, faster than the {grace_secs}s prestop grace - it did not drain",
            took.as_secs_f64()
        );
    }
    let at = |line: &String| {
        line.split(',')
            .next()
            .and_then(|stamp| stamp.parse::<f64>().ok())
            .unwrap_or(f64::NEG_INFINITY)
    };
    let during: Vec<_> = lines.iter().filter(|line| at(line) > began).collect();
    let served = |line: &&String| line.contains("hello=200,");
    if !during.iter().any(served) {
        bail!(
            "no application request succeeded after the stop began - the server stopped accepting immediately instead of draining"
        );
    }
    let run: Vec<_> = during.iter().take_while(|line| served(line)).collect();
    let Some(last) = run.last() else {
        bail!(
            "the very first request after the stop began failed - the listener was dropped, not drained"
        );
    };
    let served_for = at(last) - began;
    if served_for < grace_secs - 2.0 {
        bail!(
            "the server stopped accepting {served_for:.1}s into a {grace_secs}s prestop grace - in-flight requests were cut"
        );
    }
    let flipped = during
        .iter()
        .filter(|line| line.contains("health=503"))
        .count();
    if flipped == 0 {
        bail!(
            "readiness never flipped to 503 during the drain - the prestop deregistration window did not happen"
        );
    }
    Ok(format!(
        "served for {served_for:.1}s after the stop began ({} requests, 0 failed in flight); readiness reported 503 on {flipped} probes",
        run.len()
    ))
}

/// `autumn serve stop` drains in-flight requests and stops Postgres cleanly
/// (AC-2 of #1639, and its metric: a graceful stop under probing records 0
/// failed in-flight requests).
///
/// # Errors
///
/// Returns an error naming the clause that does not hold.
pub fn stop(journey: &Journey) -> Result<()> {
    let (addr_file, endpoint) = daemon_env(journey)?;
    if !journey.pg_pidfile().exists() {
        bail!("managed Postgres was not running before the stop");
    }
    // The daemon resolved the grace that the daemon step's `env:` set, so
    // the timing below cannot pass or fail for another reason.
    check_budget(
        &read_or_empty(&addr_file),
        journey.limits.grace,
        "the daemon",
    )?;

    // The route that grades the drain must serve 200 before the stop. Else
    // a scaffold whose sample route moved would fail below as though the
    // drain were broken.
    let pre = http_status(&endpoint, "/hello", Duration::from_secs(10));
    if pre != Some(200) {
        bail!(
            "GET /hello returned {pre:?} before any stop - the drain probe would grade the wrong thing"
        );
    }

    let log = journey.dir.join("drain-probe.log");
    let _ = std::fs::remove_file(&log);
    let origin = Instant::now();
    let done = Arc::new(AtomicBool::new(false));
    let prober = {
        let done = Arc::clone(&done);
        std::thread::spawn(move || probe(&endpoint, origin, &done, &log))
    };
    // A baseline of successes before the stop.
    std::thread::sleep(Duration::from_secs(2).min(journey.limits.grace));

    let began = origin.elapsed().as_secs_f64();
    let started = Instant::now();
    let stopped = capture(&mut journey.autumn(&["serve", "stop"]))?;
    let took = started.elapsed();
    done.store(true, Ordering::SeqCst);
    let lines = prober.join().unwrap_or_default();
    println!("{}", stopped.both());
    if !stopped.ok() {
        bail!(
            "autumn serve stop exited {}",
            super::code_text(stopped.code)
        );
    }
    println!("stop took {:.1}s", took.as_secs_f64());
    group("drain probe log", &lines.join("\n"));
    println!(
        "{}",
        grade_drain(&lines, began, took, journey.limits.grace)?
    );

    // The app's on_shutdown hook ran, so the cluster stopped itself and
    // removed its pidfile. A survivor is the orphan #1616 and #1639 forbid.
    check_cluster_stopped(&journey.pg_data, "stop")?;
    if addr_file.exists() {
        bail!("serve.addr survived the stop");
    }
    let status = capture(&mut journey.autumn(&["serve", "status"]))?;
    println!("{}", status.both());
    if status.code != Some(3) {
        bail!(
            "serve status must exit 3 when stopped, got {}",
            super::code_text(status.code)
        );
    }
    Ok(())
}

/// `autumn serve restart` brings the daemon back as a new process.
///
/// # Errors
///
/// Returns an error naming the clause that does not hold.
pub fn restart(journey: &Journey) -> Result<()> {
    let (addr_file, _) = daemon_env(journey)?;
    run(
        &mut journey.autumn(&["serve", "--daemon"]),
        "serve --daemon",
    )?;
    let before = read_or_empty(&addr_file);
    let pid_before = pid(&before).with_context(|| format!("no pid in serve.addr: {before}"))?;
    run(&mut journey.autumn(&["serve", "restart"]), "serve restart")?;
    let after = read_or_empty(&addr_file);
    let pid_after =
        pid(&after).with_context(|| format!("no pid in serve.addr after restart: {after}"))?;
    // A restart that reported success without replacing the process would
    // pass every other check here.
    if pid_after == pid_before {
        bail!("restart left the original process (pid {pid_before}) running");
    }
    let endpoint = address(&after).with_context(|| format!("no address after restart: {after}"))?;
    let code = http_status(&endpoint, "/health", Duration::from_secs(10));
    if code != Some(200) {
        bail!("the restarted daemon returned {code:?}");
    }
    run(
        &mut journey.autumn(&["serve", "stop"]),
        "serve stop after restart",
    )
}

/// `sc.exe <args>`, output and errors together.
fn sc(journey: &Journey, args: &[&str]) -> Result<String> {
    let ran = capture(super::child(&journey.sc).args(args))?;
    Ok(ran.both())
}

/// The service name and state in the `daemon_service` detail of `doctor`.
///
/// The name comes from `doctor`, not from autumn's own naming, so a
/// mismatch between what install registered and what doctor looks for
/// fails here.
///
/// # Errors
///
/// Returns an error when no service is reported, or it is not running.
pub fn grade_service_check(detail: &str) -> Result<String> {
    let re = Regex::new(r"service `(autumn-[^`]+)` is (\w+)")?;
    let found = re
        .captures(detail)
        .with_context(|| format!("doctor did not report a registered service: {detail}"))?;
    let name = found[1].to_owned();
    if !found[2].eq_ignore_ascii_case("Running") {
        bail!("doctor reports {name} as {}, not Running", &found[2]);
    }
    // The negative detail is "no daemon running for this project", which
    // contains "daemon running", so the check names the whole phrase.
    if matches(r"(?i)no daemon running", detail) {
        bail!("doctor did not see the service's app: {detail}");
    }
    Ok(name)
}

/// Register a boot-start service that survives a crash (AC-4 and AC-6 of
/// #1639): boot start, crash restart, what `doctor` reports, and a clean
/// removal.
///
/// `--bundled-pg` here, unlike the daemon steps: the service host points
/// the app at a data dir under the state dir that the installing user made,
/// so the run also proves that a Local System service reaches state an
/// ordinary user's ACL protects. That is a first-boot initdb.
///
/// # Errors
///
/// Returns an error naming the clause that does not hold.
pub fn service(journey: &Journey) -> Result<()> {
    let (addr_file, _) = daemon_env(journey)?;
    let state = journey
        .runtime_dir
        .clone()
        .context("AUTUMN_RUNTIME_DIR is not set: run the daemon phase first")?;
    let limits = journey.limits;

    // The grace goes in the app's config, not this step's environment: the
    // Service Control Manager starts the host with the system environment
    // block. The dev profile, because the service is installed without
    // `--release`.
    append(
        &journey.app_dir().join("autumn.toml"),
        &format!(
            "\n[profile.dev.server]\nprestop_grace_secs = {}\n",
            limits.grace.as_secs()
        ),
    )?;
    // `--bundled-pg` is an argument of `serve`, so it comes before the
    // subcommand: clap gives everything after a subcommand name to it.
    run(
        &mut journey.autumn(&["serve", "--bundled-pg", "install-service"]),
        "autumn serve install-service",
    )?;
    let svc_addr = read_or_empty(&addr_file);
    println!("--- service serve.addr ---\n{svc_addr}");
    check_budget(&svc_addr, limits.grace, "the service's daemon")?;

    // `doctor` must report the service (AC-6).
    let report = capture(&mut journey.autumn(&["doctor", "--json"]))?;
    let check = doctor_check(&report.stdout, "daemon_service")?
        .context("doctor did not run the daemon_service check")?;
    println!("daemon_service: {}", check.detail);
    let svc = grade_service_check(&check.detail)?;

    // Boot start, and visible to native Windows tooling.
    let qc = sc(journey, &["qc", &svc])?;
    println!("{qc}");
    if !matches("(?i)AUTO_START", &qc) {
        bail!("the service is not configured to start at boot: {qc}");
    }
    let qf = sc(journey, &["qfailure", &svc])?;
    println!("{qf}");
    if !matches("(?i)RESTART", &qf) {
        bail!("no restart-on-failure action is configured: {qf}");
    }

    // AC-3: `sc.exe stop` is the OS service manager asking, and the host
    // must turn it into the same cooperative drain as `autumn serve stop`,
    // not a termination. A host that killed its app would reach STOPPED in
    // well under the grace.
    let began = Instant::now();
    println!("{}", sc(journey, &["stop", &svc])?);
    wait_until(
        limits.scm,
        limits.poll,
        "the service to reach STOPPED",
        || Ok(matches("(?i)STOPPED", &sc(journey, &["query", &svc])?)),
    )?;
    let took = began.elapsed().as_secs_f64();
    println!("sc.exe stop took {took:.1}s");
    if took < limits.grace.as_secs_f64() - 2.0 {
        bail!(
            "sc.exe stop returned in {took:.1}s, faster than the {}s prestop grace - the app was terminated, not drained",
            limits.grace.as_secs()
        );
    }
    if let Some(orphan) = find_file(&state, "postmaster.pid") {
        bail!(
            "an SCM stop orphaned the managed cluster: {}",
            orphan.display()
        );
    }
    println!("{}", sc(journey, &["start", &svc])?);
    wait_until(
        limits.scm * 2,
        limits.poll * 4,
        "the service to restart",
        || Ok(matches("(?i)RUNNING", &sc(journey, &["query", &svc])?)),
    )?;

    // Kill the app, not the host: the host's own supervision then reports a
    // failure to the SCM, which is what fires the restart policy.
    let addr = read_or_empty(&addr_file);
    let crashed = pid(&addr).with_context(|| format!("no pid in serve.addr: {addr}"))?;
    println!("force-killing the service's app (pid {crashed})");
    kill(crashed)?;
    // The first restart delay is 5s, plus a cold managed-Postgres boot.
    let restarted = wait_until(
        limits.scm * 3,
        limits.poll * 10,
        "a supervised restart",
        || Ok(pid(&read_or_empty(&addr_file)).is_some_and(|now| now != crashed)),
    );
    if restarted.is_err() {
        println!("{}", sc(journey, &["query", &svc])?);
        bail!("the service did not restart the app after it was killed");
    }
    let now = pid(&read_or_empty(&addr_file)).unwrap_or_default();
    println!("supervised restart observed: pid {now} replaced {crashed}");

    // Clean removal: no service entry, no leftover state, and the operator's
    // database left where it was.
    run(
        &mut journey.autumn(&["serve", "uninstall-service"]),
        "autumn serve uninstall-service",
    )?;
    let after = sc(journey, &["query", &svc])?;
    println!("{after}");
    grade_removal(&after, &addr_file, &state)
}

/// The service is gone and left nothing running, and the cluster's data
/// survived. 1060 is `ERROR_SERVICE_DOES_NOT_EXIST`. The service ran
/// `--bundled-pg`, so its cluster lives under the state dir: a surviving
/// `postmaster.pid` is the orphan, and a missing `PG_VERSION` means that
/// uninstall deleted the operator's database, which it promises not to do.
///
/// # Errors
///
/// Returns an error naming the clause that does not hold.
pub fn grade_removal(query: &str, addr_file: &Path, state: &Path) -> Result<()> {
    if !query.contains("1060") {
        bail!("the service entry survived uninstall: {query}");
    }
    if addr_file.exists() {
        bail!("serve.addr survived uninstall");
    }
    if let Some(record) = find_file(state, "serve.service.toml") {
        bail!(
            "the service record survived uninstall: {}",
            record.display()
        );
    }
    if let Some(orphan) = find_file(state, "postmaster.pid") {
        bail!(
            "uninstall left a managed Postgres running: {}",
            orphan.display()
        );
    }
    if find_file(state, "PG_VERSION").is_none() {
        bail!(
            "uninstall removed the managed cluster's data dir; the operator's database must survive"
        );
    }
    if cfg!(windows) {
        let list = capture(std::process::Command::new("tasklist").args([
            "/FI",
            "IMAGENAME eq postgres.exe",
            "/NH",
        ]))?;
        if list.stdout.contains("postgres.exe") {
            bail!(
                "a postgres process survived uninstall: {}",
                list.stdout.trim()
            );
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::journey::fixture;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn the_addr_fields() {
        let addr = "transport = \"tcp\"\naddress = \"127.0.0.1:51234\"\npid = 4242\nstop_budget_secs = 38\n";
        assert_eq!(address(addr).as_deref(), Some("127.0.0.1:51234"));
        assert_eq!(pid(addr), Some(4242));
        assert_eq!(stop_budget(addr), Some(38));
        assert_eq!(pid("none"), None);
        assert!(check_budget(addr, Duration::from_secs(8), "d").is_ok());
        let low =
            check_budget("stop_budget_secs = 2", Duration::from_secs(8), "d").expect_err("low");
        assert!(low.to_string().contains("2s drain budget"), "{low}");
        assert!(check_budget("", Duration::from_secs(8), "d").is_err());
    }

    #[test]
    fn find_file_searches_depth_first() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        assert_eq!(find_file(dir.path(), "serve.addr"), None);
        let nested = dir.path().join("a/b");
        std::fs::create_dir_all(&nested).expect("mkdir");
        std::fs::write(nested.join("serve.addr"), "x").expect("write");
        assert_eq!(
            find_file(dir.path(), "serve.addr"),
            Some(nested.join("serve.addr"))
        );
        assert_eq!(find_file(&dir.path().join("missing"), "x"), None);
    }

    fn lines(spec: &[(f64, &str, &str)]) -> Vec<String> {
        spec.iter()
            .map(|(at, hello, health)| format!("{at:.3},hello={hello},health={health}"))
            .collect()
    }

    #[test]
    fn the_drain_grade() {
        let grace = Duration::from_secs(8);
        let took = Duration::from_secs(9);
        let good = lines(&[
            (1.0, "200", "200"),
            (2.5, "200", "503"),
            (6.0, "200", "503"),
            (9.0, "200", "503"),
            (10.0, "REFUSED", "REFUSED"),
        ]);
        let report = grade_drain(&good, 2.0, took, grace).expect("a drain");
        assert!(report.contains("3 requests"), "{report}");
        for (probes, took, needle) in [
            (good, Duration::from_secs(2), "did not drain"),
            (
                lines(&[(3.0, "REFUSED", "REFUSED")]),
                took,
                "stopped accepting immediately",
            ),
            (
                lines(&[(3.0, "REFUSED", "503"), (4.0, "200", "503")]),
                took,
                "very first request",
            ),
            (
                lines(&[(3.0, "200", "503"), (4.0, "REFUSED", "REFUSED")]),
                took,
                "in-flight requests were cut",
            ),
            (
                lines(&[(3.0, "200", "200"), (9.0, "200", "200")]),
                took,
                "never flipped to 503",
            ),
        ] {
            let error = grade_drain(&probes, 2.0, took, grace).expect_err(needle);
            assert!(error.to_string().contains(needle), "{needle}: {error}");
        }
        assert_eq!(
            probe_line(Duration::from_millis(1500), Some(200), None),
            "1.500,hello=200,health=REFUSED"
        );
    }

    #[test]
    fn the_service_check_and_removal() {
        let name = grade_service_check("service `autumn-tier1-app` is Running; daemon running")
            .expect("running");
        assert_eq!(name, "autumn-tier1-app");
        assert!(grade_service_check("nothing").is_err());
        assert!(grade_service_check("service `autumn-x` is Stopped").is_err());
        assert!(
            grade_service_check("service `autumn-x` is Running; no daemon running for it").is_err()
        );

        let dir = smop::fs::temp_dir().expect("temp dir");
        let state = dir.path();
        let addr = state.join("serve.addr");
        let pg = state.join("pg");
        std::fs::create_dir_all(&pg).expect("mkdir");
        std::fs::write(pg.join("PG_VERSION"), "16").expect("write");
        grade_removal("FAILED 1060", &addr, state).expect("clean");
        assert!(grade_removal("RUNNING", &addr, state).is_err());
        for (file, needle) in [
            (addr.clone(), "serve.addr survived"),
            (state.join("serve.service.toml"), "service record"),
            (pg.join("postmaster.pid"), "left a managed Postgres"),
        ] {
            std::fs::write(&file, "x").expect("write");
            let error = grade_removal("1060", &addr, state).expect_err(needle);
            assert!(error.to_string().contains(needle), "{error}");
            std::fs::remove_file(&file).expect("rm");
        }
        std::fs::remove_file(pg.join("PG_VERSION")).expect("rm");
        assert!(grade_removal("1060", &addr, state).is_err());
    }

    /// A fake daemon: `/hello` answers 200 until `closed` exists, and
    /// `/health` answers 503 once `draining` exists.
    fn serve_daemon(flags: PathBuf) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let endpoint = listener.local_addr().expect("addr").to_string();
        std::thread::spawn(move || {
            for socket in listener.incoming().flatten() {
                let mut socket = socket;
                if flags.join("closed").exists() {
                    continue;
                }
                let mut buf = [0_u8; 512];
                let n = socket.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]);
                let status =
                    if request.starts_with("GET /health") && flags.join("draining").exists() {
                        "503 Service Unavailable"
                    } else {
                        "200 OK"
                    };
                let _ = socket.write_all(
                    format!("HTTP/1.1 {status}\r\ncontent-length: 0\r\n\r\n").as_bytes(),
                );
            }
        });
        endpoint
    }

    #[test]
    fn the_daemon_lifecycle_against_a_fake_cli() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        let mut journey = fixture::journey(dir.path());
        let flags = dir.path().join("flags");
        std::fs::create_dir_all(&flags).expect("mkdir");
        let endpoint = serve_daemon(flags.clone());
        let state = dir.path().join("daemon-state");
        let addr_file = state.join("ns/serve.addr");
        let github_env = dir.path().join("github_env");
        journey.github_env = Some(github_env.clone());
        let pg = journey.pg_data.display().to_string();
        std::fs::write(journey.pg_pidfile(), "1").expect("pidfile");
        std::fs::write(journey.pg_data.join("PG_VERSION"), "16").expect("pg");
        let flags_s = flags.display().to_string();
        let addr_s = addr_file.display().to_string();
        fixture::autumn(
            &journey,
            &format!(
                r#"write_addr() {{
  mkdir -p "$(dirname "{addr_s}")"
  printf 'transport = "tcp"\naddress = "{endpoint}"\npid = %s\nstop_budget_secs = 3\n' "$1" > "{addr_s}"
}}
case "$*" in
"serve --daemon")
  if [ -f "{flags_s}/up" ]; then echo "already running" >&2; exit 1; fi
  touch "{flags_s}/up"; write_addr 100 ;;
"serve status")
  if [ -f "{flags_s}/up" ]; then echo "running at {endpoint}"; else exit 3; fi ;;
"serve stop")
  touch "{flags_s}/draining"; sleep 2.5; touch "{flags_s}/closed"
  rm -f "{pg}/postmaster.pid" "{addr_s}" "{flags_s}/up" ;;
"serve restart") write_addr 200 ;;
*) exit 9 ;;
esac"#
            ),
        );
        daemon(&journey).expect("the daemon step");
        let exported = read_or_empty(&github_env);
        assert!(exported.contains("DAEMON_ENDPOINT="), "{exported}");
        journey.runtime_dir = Some(state);
        journey.addr_file = Some(addr_file);
        journey.endpoint = Some(endpoint);
        stop(&journey).expect("the drain holds");
        assert!(read_or_empty(&journey.dir.join("drain-probe.log")).contains("health=503"));

        for flag in ["closed", "draining"] {
            std::fs::remove_file(flags.join(flag)).expect("reopen");
        }
        restart(&journey).expect("a new pid");
    }

    #[test]
    fn the_phases_need_the_daemon_env() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        let journey = fixture::journey(dir.path());
        for result in [stop(&journey), restart(&journey), service(&journey)] {
            let error = result.expect_err("no env");
            assert!(error.to_string().contains("daemon phase first"), "{error}");
        }
    }

    #[test]
    fn the_service_against_fake_tools() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        let mut journey = fixture::journey(dir.path());
        let state = dir.path().join("state");
        let addr_file = state.join("serve.addr");
        std::fs::create_dir_all(state.join("pg")).expect("mkdir");
        std::fs::write(state.join("pg/PG_VERSION"), "16").expect("pg");
        journey.runtime_dir = Some(state);
        journey.addr_file = Some(addr_file.clone());
        journey.endpoint = Some("127.0.0.1:9".to_owned());
        let addr_s = addr_file.display().to_string();
        let flags = dir.path().join("svc");
        std::fs::create_dir_all(&flags).expect("mkdir");
        let flags_s = flags.display().to_string();
        let detail = "service `autumn-tier1-app` is Running";
        let json = serde_json::json!({"checks": [{"name": "daemon_service", "status": "pass", "detail": detail}]});
        fixture::autumn(
            &journey,
            &format!(
                r#"case "$*" in
"serve --bundled-pg install-service")
  # The host: it starts the app, and starts a new one when the app dies.
  (
    sleep 30 & app=$!
    printf 'pid = %s\nstop_budget_secs = 3\n' "$app" > "{addr_s}"
    wait "$app"
    sleep 5 & printf 'pid = %s\n' "$!" > "{addr_s}"
  ) >/dev/null 2>&1 &
  while [ ! -s "{addr_s}" ]; do sleep 0.02; done ;;
"doctor --json") echo '{json}' ;;
"serve uninstall-service") rm -f "{addr_s}"; touch "{flags_s}/gone" ;;
*) exit 9 ;;
esac"#
            ),
        );
        fixture::script(
            &journey.sc,
            &format!(
                r#"case "$1" in
qc) echo "START_TYPE : 2 AUTO_START" ;;
qfailure) echo "FAILURE_ACTIONS : RESTART -- Delay = 5000" ;;
stop) touch "{flags_s}/stopped"; sleep 1.5 ;;
start) rm -f "{flags_s}/stopped" ;;
query)
  if [ -f "{flags_s}/gone" ]; then echo "FAILED 1060"; exit 1; fi
  if [ -f "{flags_s}/stopped" ]; then echo "STATE : 1 STOPPED"; else echo "STATE : 4 RUNNING"; fi ;;
esac"#
            ),
        );
        service(&journey).expect("the service step");
        let toml = read_or_empty(&journey.app_dir().join("autumn.toml"));
        assert!(toml.contains("prestop_grace_secs = 3"), "{toml}");
    }
}
