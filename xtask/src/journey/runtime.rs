//! The runtime phases: managed Postgres through the shutdown signal file,
//! and the `autumn dev` reload loop.

use std::path::Path;
use std::process::Child;
use std::time::Duration;

use anyhow::{Context, Result, bail};

use super::{
    Journey, append, child, code_text, exe, group, http_status, kill, kill_all, read_or_empty,
    spawn_logged, wait_until,
};

/// A child process that is killed when the phase ends, pass or fail.
///
/// A postmaster left holding the data dir would fail the next step for a
/// reason that has nothing to do with it, and hide this step's cause.
struct Reaped(Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = wait_exit(&mut self.0, Duration::from_secs(30));
        }
    }
}

/// How a wait for a child ended.
#[derive(Debug, PartialEq, Eq)]
enum Exit {
    /// It exited, with this code (`None`: killed by a signal).
    Code(Option<i32>),
    /// It was still running at the limit.
    Running,
}

/// Wait up to `limit` for `child` to exit.
fn wait_exit(child: &mut Child, limit: Duration) -> Exit {
    let mut code = None;
    let waited = wait_until(limit, Duration::from_millis(100), "an exit", || {
        code = child.try_wait()?.map(|status| status.code());
        Ok(code.is_some())
    });
    match code {
        Some(code) if waited.is_ok() => Exit::Code(code),
        _ => Exit::Running,
    }
}

/// The exit code of `child` if it has exited, as an error for a wait.
fn exited(child: &mut Child) -> Result<Option<String>> {
    Ok(child.try_wait()?.map(|status| code_text(status.code())))
}

/// Managed Postgres boots and shuts down cleanly. This is the regression
/// the whole job exists to prevent (#1616), tested at the runtime seam.
///
/// The app starts the way `autumn dev` starts it on Windows, with
/// `AUTUMN_SHUTDOWN_SIGNAL_FILE` set, and stops the way `autumn dev` stops
/// it: by creating that file. A clean shutdown means the app's
/// `on_shutdown` hook ran, so the managed cluster was stopped, not
/// orphaned. Before #1616 the only stop was `TerminateProcess`, which
/// skipped the hook and left a postmaster holding the data dir.
///
/// # Errors
///
/// Returns an error naming the clause that does not hold.
pub fn managed_pg(journey: &Journey) -> Result<()> {
    let app = exe(&journey.target_dir, "tier1_app");
    if !app.is_file() {
        bail!("app binary not found at {}", app.display());
    }
    let signal = journey.dir.join("stop.signal");
    let _ = std::fs::remove_file(&signal);
    let pidfile = journey.pg_pidfile();
    let err_log = journey.dir.join("app.err");
    let mut cmd = child(&app);
    cmd.env("AUTUMN_SHUTDOWN_SIGNAL_FILE", &signal)
        .current_dir(journey.app_dir());
    let mut app = Reaped(spawn_logged(
        &mut cmd,
        &journey.dir.join("app.out"),
        &err_log,
    )?);

    // First boot provisions the cluster (initdb), so the limit allows for it.
    wait_until(
        journey.limits.pg_boot,
        journey.limits.poll,
        "managed Postgres to boot",
        || {
            if let Some(code) = exited(&mut app.0)? {
                println!("{}", read_or_empty(&err_log));
                bail!("the app exited (code {code}) before managed Postgres booted");
            }
            Ok(pidfile.exists())
        },
    )?;
    println!("managed Postgres booted: {}", pidfile.display());

    // The limit is generous: a cold Windows `pg_ctl stop` under the
    // provider's own 60s ceiling is not something to race.
    std::fs::write(&signal, "").with_context(|| format!("creating {}", signal.display()))?;
    let Exit::Code(code) = wait_exit(&mut app.0, journey.limits.shutdown) else {
        bail!("the app ignored AUTUMN_SHUTDOWN_SIGNAL_FILE and did not drain");
    };
    if code != Some(0) {
        bail!("the app exited {}, not cleanly", code_text(code));
    }
    check_cluster_stopped(&journey.pg_data, "shutdown")?;
    println!("managed Postgres shut down cleanly and its data dir survived");
    Ok(())
}

/// A cluster stopped through `pg_ctl` removes its own pidfile, so a
/// surviving one is the orphan. The data dir must survive too: a "clean
/// shutdown" that lost the database would pass the first check for the
/// wrong reason.
pub(super) fn check_cluster_stopped(pg_data: &Path, after: &str) -> Result<()> {
    let pidfile = pg_data.join("postmaster.pid");
    if pidfile.exists() {
        bail!(
            "managed Postgres was left running: {} still exists after {after}",
            pidfile.display()
        );
    }
    if !pg_data.join("PG_VERSION").exists() {
        bail!("the managed cluster's data dir did not survive {after}");
    }
    Ok(())
}

/// The number of times `needle` is in `log`.
#[must_use]
pub fn count(log: &str, needle: &str) -> usize {
    log.matches(needle).count()
}

/// `autumn dev` rebuilds, reloads and stops the app cleanly: the end-to-end
/// half of the managed Postgres guarantee, through the real command.
///
/// The checks are about new output and a live server after the reload. A
/// whole-log match would be met by the first boot's own lines and would
/// gate nothing.
///
/// # Errors
///
/// Returns an error naming the clause that does not hold.
pub fn dev(journey: &Journey) -> Result<()> {
    let log = journey.dir.join("dev.log");
    let mut cmd = journey.autumn(&["dev"]);
    let dev = spawn_logged(&mut cmd, &journey.dir.join("dev.out"), &log)?;
    let pid = dev.id();
    let mut dev = Reaped(dev);
    let result = dev_loop(journey, &mut dev.0, &log);
    // There is no supported way to interrupt a foreground `autumn dev` from
    // a step that is not interactive, so the harness kills it. Then the app
    // and the cluster, and it waits for them to go: the next step starts
    // Postgres on this data dir again.
    let _ = kill(pid);
    kill_all("tier1_app");
    kill_all("postgres");
    if result.is_err() {
        println!("{}", read_or_empty(&log));
    }
    result
}

fn dev_loop(journey: &Journey, dev: &mut Child, log: &Path) -> Result<()> {
    let limits = journey.limits;
    let mut wait_for = |needle: &str, at_least: usize, limit: Duration, what: &str| {
        wait_until(limit, limits.poll, what, || {
            if let Some(code) = exited(dev)? {
                bail!("autumn dev exited ({code}) while waiting for {what}");
            }
            Ok(count(&read_or_empty(log), needle) >= at_least)
        })
    };

    // `autumn dev` reaches the watch loop even after a failed first build,
    // so the build must have been green too.
    wait_for(
        "Watching for changes",
        1,
        limits.build,
        "the initial build and watch",
    )?;
    if read_or_empty(log)
        .to_lowercase()
        .contains("initial build failed")
    {
        bail!("the initial dev build failed");
    }
    wait_for(
        "Starting server",
        1,
        Duration::from_mins(1),
        "the first server start",
    )?;

    let pidfile = journey.pg_pidfile();
    wait_until(
        limits.pg_boot.min(Duration::from_mins(5)),
        limits.poll,
        "managed Postgres to boot under autumn dev",
        || Ok(pidfile.exists()),
    )?;

    // Count the starts before the edit and require one more. A fixed count
    // passes when `autumn dev` started twice for another reason, and the
    // check below would then be answered by the old process.
    let starts_before = count(&read_or_empty(log), "Starting server");
    println!("restarts before the edit: {starts_before}");

    // A comment is a real recompile, and it cannot change behaviour and
    // hide a failure.
    append(
        &journey.app_dir().join("src").join("main.rs"),
        "\n// tier1 journey edit\n",
    )?;
    wait_for("Changed:", 1, limits.shutdown, "the edit to be detected")?;
    // On Windows `autumn dev` stops the old binary before it builds, so this
    // line comes only when the cooperative stop released the exe lock and
    // the rebuild linked over it.
    wait_for(
        "Starting server",
        starts_before + 1,
        limits.build,
        "the rebuild and restart",
    )?;

    // A force-stop skips the `on_shutdown` hook and orphans the cluster: the
    // #1616 regression. `autumn dev` says so when it has to.
    if read_or_empty(log).to_lowercase().contains("force-stopped") {
        bail!("autumn dev had to force-stop the app: shutdown hooks were skipped");
    }

    // The reloaded server answers only when the old one released the data
    // dir. An orphaned postmaster would hold it, and the new app would exit
    // at boot.
    let endpoint = journey.dev_endpoint.as_str();
    wait_until(
        limits.shutdown,
        limits.poll,
        "the reloaded server to answer GET /health",
        || Ok(http_status(endpoint, "/health", Duration::from_secs(5)) == Some(200)),
    )
    .context("the reloaded server never answered GET /health")?;
    println!("dev loop: edit -> cooperative stop -> rebuild -> restart -> 200 OK");
    group("autumn dev output", &read_or_empty(log));
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::journey::fixture;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn count_counts_each_line() {
        assert_eq!(
            count("Starting server\nx\nStarting server\n", "Starting server"),
            2
        );
        assert_eq!(count("", "Changed:"), 0);
    }

    fn fake_app(journey: &Journey, body: &str) {
        fixture::script(&exe(&journey.target_dir, "tier1_app"), body);
    }

    #[test]
    fn managed_pg_boots_and_stops_on_the_signal() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        let journey = fixture::journey(dir.path());
        let pg = journey.pg_data.display().to_string();
        let boot = format!(
            r#"touch "{pg}/postmaster.pid" "{pg}/PG_VERSION"
while [ ! -f "$AUTUMN_SHUTDOWN_SIGNAL_FILE" ]; do sleep 0.02; done"#
        );
        let clean = format!("{boot}\nrm \"{pg}/postmaster.pid\"");
        let missing = managed_pg(&journey).expect_err("no app");
        assert!(
            missing.to_string().contains("app binary not found"),
            "{missing}"
        );

        fake_app(&journey, &clean);
        managed_pg(&journey).expect("clean shutdown");

        fake_app(&journey, &format!("{clean}\nexit 3"));
        let error = managed_pg(&journey).expect_err("exit 3");
        assert!(error.to_string().contains("exited 3"), "{error}");

        fake_app(&journey, &boot);
        let orphan = managed_pg(&journey).expect_err("orphan");
        assert!(orphan.to_string().contains("left running"), "{orphan}");
        std::fs::remove_file(journey.pg_pidfile()).expect("rm");

        fake_app(&journey, "echo boom >&2; exit 4");
        let early = managed_pg(&journey).expect_err("early exit");
        assert!(
            early.to_string().contains("before managed Postgres booted"),
            "{early}"
        );

        fake_app(
            &journey,
            &format!(r#"touch "{pg}/postmaster.pid"; sleep 30"#),
        );
        let ignored = managed_pg(&journey).expect_err("ignores the signal");
        assert!(ignored.to_string().contains("did not drain"), "{ignored}");
    }

    #[test]
    fn the_cluster_check_needs_no_pidfile_and_a_data_dir() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        let pg = dir.path();
        let lost = check_cluster_stopped(pg, "x").expect_err("no PG_VERSION");
        assert!(lost.to_string().contains("did not survive x"), "{lost}");
        std::fs::write(pg.join("PG_VERSION"), "16").expect("write");
        check_cluster_stopped(pg, "x").expect("stopped");
    }

    /// Answer every request with `200 OK` until the test ends.
    fn serve_ok() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let endpoint = listener.local_addr().expect("addr").to_string();
        std::thread::spawn(move || {
            for socket in listener.incoming().flatten() {
                let mut socket = socket;
                let mut buf = [0_u8; 512];
                let _ = socket.read(&mut buf);
                let _ = socket.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n");
            }
        });
        endpoint
    }

    #[test]
    fn dev_sees_the_edit_the_restart_and_a_live_server() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        let mut journey = fixture::journey(dir.path());
        journey.dev_endpoint = serve_ok();
        let pg = journey.pg_data.display().to_string();
        std::fs::create_dir_all(journey.app_dir().join("src")).expect("mkdir");
        std::fs::write(journey.app_dir().join("src/main.rs"), "fn main() {}\n").expect("main");
        let good = format!(
            r#"echo "Watching for changes" >&2
echo "Starting server" >&2
touch "{pg}/postmaster.pid"
while ! grep -q "tier1 journey edit" src/main.rs; do sleep 0.02; done
echo "Changed: src/main.rs" >&2
echo "Starting server" >&2
sleep 30"#
        );
        fixture::autumn(&journey, &good);
        dev(&journey).expect("the loop holds");

        std::fs::write(journey.app_dir().join("src/main.rs"), "fn main() {}\n").expect("main");
        fixture::autumn(
            &journey,
            &good.replace(
                "echo \"Changed:",
                "echo \"app force-stopped\" >&2; echo \"Changed:",
            ),
        );
        let forced = dev(&journey).expect_err("force stop");
        assert!(forced.to_string().contains("force-stop"), "{forced}");

        fixture::autumn(
            &journey,
            "echo 'Initial build failed' >&2; echo 'Watching for changes' >&2; sleep 30",
        );
        let failed = dev(&journey).expect_err("red build");
        assert!(
            failed.to_string().contains("initial dev build failed"),
            "{failed}"
        );

        fixture::autumn(&journey, "exit 2");
        let gone = dev(&journey).expect_err("exits");
        assert!(gone.to_string().contains("autumn dev exited (2)"), "{gone}");
    }
}
