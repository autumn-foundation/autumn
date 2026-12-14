//! `cargo xtask journey <phase>`: the steps of the `windows-tier1` job of
//! `ci.yml`, the Windows Tier 1 journey (issue #1616, and #1639 for the
//! daemon lifecycle).
//!
//! Each phase is one named step of the job, so a red run names the broken
//! journey step in the Actions UI. The phases run in order and share state
//! through files under `JOURNEY_DIR` and through `GITHUB_ENV`.
//!
//! The grading is in pure functions with unit tests. The process glue takes
//! the path of each program it runs, so the tests drive it with fake
//! programs on any host.

mod daemon;
mod runtime;
mod scaffold;

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Output, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::ValueEnum;

/// One step of the journey.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Phase {
    /// Export `JOURNEY_DIR` and `AUTUMN_MANAGED_PG_DATA_DIR` for the later steps.
    Paths,
    /// `autumn new tier1_app --bundled-pg`, patched to this commit's autumn-web.
    New,
    /// `autumn doctor --json` reports the platform tiers and passes.
    Doctor,
    /// `autumn setup`.
    Setup,
    /// The scaffold builds, against this commit, with Tailwind consumed.
    Build,
    /// Managed Postgres boots and shuts down cleanly through the signal file.
    ManagedPg,
    /// `autumn dev` rebuilds, reloads and stops the app cleanly.
    Dev,
    /// The daemon starts, is discoverable and serves.
    Daemon,
    /// `autumn serve stop` drains and stops Postgres cleanly.
    Stop,
    /// `autumn serve restart` brings the daemon back as a new process.
    Restart,
    /// A boot-start service survives a crash and uninstalls cleanly.
    Service,
    /// Tier 2 commands fail fast, and Tier 1 commands are not refused.
    Policy,
}

/// Run one phase.
///
/// # Errors
///
/// Returns an error when the phase does not hold.
pub fn journey(phase: Phase) -> Result<ExitCode> {
    if phase == Phase::Paths {
        let temp = env_path("RUNNER_TEMP")?;
        let github_env = env_path("GITHUB_ENV")?;
        scaffold::paths(&temp, &github_env)?;
        return Ok(ExitCode::SUCCESS);
    }
    let journey = Journey::from_env()?;
    match phase {
        Phase::Paths => unreachable!("handled above"),
        Phase::New => scaffold::new(&journey)?,
        Phase::Doctor => scaffold::doctor(&journey)?,
        Phase::Setup => scaffold::setup(&journey)?,
        Phase::Build => scaffold::build(&journey)?,
        Phase::ManagedPg => runtime::managed_pg(&journey)?,
        Phase::Dev => runtime::dev(&journey)?,
        Phase::Daemon => daemon::daemon(&journey)?,
        Phase::Stop => daemon::stop(&journey)?,
        Phase::Restart => daemon::restart(&journey)?,
        Phase::Service => daemon::service(&journey)?,
        Phase::Policy => scaffold::policy(&journey)?,
    }
    Ok(ExitCode::SUCCESS)
}

fn env_path(name: &str) -> Result<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .with_context(|| format!("{name} is not set: run the `paths` phase first, in CI"))
}

/// The paths and programs that a phase uses.
#[derive(Debug, Clone)]
pub struct Journey {
    /// The `autumn` binary of this commit.
    pub autumn: PathBuf,
    /// The checkout.
    pub workspace: PathBuf,
    /// The shared `CARGO_TARGET_DIR` of the workspace and the scaffold.
    pub target_dir: PathBuf,
    /// `JOURNEY_DIR`: the scaffold and the logs.
    pub dir: PathBuf,
    /// `AUTUMN_MANAGED_PG_DATA_DIR`: the managed cluster of the app.
    pub pg_data: PathBuf,
    /// `AUTUMN_RUNTIME_DIR`, once the daemon phase has set it.
    pub runtime_dir: Option<PathBuf>,
    /// `DAEMON_ADDR_FILE`: the daemon's discovery file, once found.
    pub addr_file: Option<PathBuf>,
    /// `DAEMON_ENDPOINT`: the address in the discovery file.
    pub endpoint: Option<String>,
    /// `GITHUB_ENV`, to pass values to the later steps.
    pub github_env: Option<PathBuf>,
    /// The Windows service control program.
    pub sc: PathBuf,
    /// The `cargo` that builds the scaffold: the rustup proxy, so that the
    /// scaffold's own `rust-toolchain.toml` picks the toolchain.
    pub cargo: PathBuf,
    /// Where `autumn dev` serves the app.
    pub dev_endpoint: String,
    /// The time limits of the phase.
    pub limits: Limits,
}

/// The time limits of the phases. The tests make them short.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// The first boot of the managed cluster, with its initdb.
    pub pg_boot: Duration,
    /// A clean shutdown of the app.
    pub shutdown: Duration,
    /// A cold build under `autumn dev`.
    pub build: Duration,
    /// The poll interval of every wait.
    pub poll: Duration,
    /// The prestop grace that the daemon and service steps configure. A
    /// stop shorter than this was a kill, not a drain.
    pub grace: Duration,
    /// The Service Control Manager stop. A start may take twice as long, and
    /// a supervised restart after a crash three times as long.
    pub scm: Duration,
}

impl Limits {
    /// The limits that CI uses.
    pub const CI: Self = Self {
        pg_boot: Duration::from_mins(8),
        shutdown: Duration::from_mins(3),
        build: Duration::from_mins(30),
        poll: Duration::from_millis(500),
        grace: Duration::from_secs(8),
        scm: Duration::from_mins(5),
    };
}

impl Journey {
    fn from_env() -> Result<Self> {
        let workspace = std::env::var_os("GITHUB_WORKSPACE")
            .map_or_else(|| crate::repo_root().to_path_buf(), PathBuf::from);
        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map_or_else(|| workspace.join("target"), PathBuf::from);
        Ok(Self {
            autumn: exe(&target_dir, "autumn"),
            workspace,
            target_dir,
            dir: env_path("JOURNEY_DIR")?,
            pg_data: env_path("AUTUMN_MANAGED_PG_DATA_DIR")?,
            runtime_dir: std::env::var_os("AUTUMN_RUNTIME_DIR").map(PathBuf::from),
            addr_file: std::env::var_os("DAEMON_ADDR_FILE").map(PathBuf::from),
            endpoint: std::env::var("DAEMON_ENDPOINT").ok(),
            github_env: std::env::var_os("GITHUB_ENV").map(PathBuf::from),
            sc: PathBuf::from("sc.exe"),
            cargo: PathBuf::from("cargo"),
            dev_endpoint: "127.0.0.1:3000".to_owned(),
            limits: Limits::CI,
        })
    }

    /// The scaffolded app.
    #[must_use]
    pub fn app_dir(&self) -> PathBuf {
        self.dir.join("tier1_app")
    }

    /// The postmaster pidfile of the managed cluster.
    #[must_use]
    pub fn pg_pidfile(&self) -> PathBuf {
        self.pg_data.join("postmaster.pid")
    }

    /// `autumn <args>` in the app directory.
    #[must_use]
    pub fn autumn(&self, args: &[&str]) -> Command {
        let mut cmd = child(&self.autumn);
        cmd.args(args).current_dir(self.app_dir());
        if let Some(dir) = &self.runtime_dir {
            cmd.env("AUTUMN_RUNTIME_DIR", dir);
        }
        cmd
    }

    /// Pass `key=value` to the later steps of the job.
    ///
    /// # Errors
    ///
    /// Returns an error when `GITHUB_ENV` cannot be written.
    pub fn export(&self, key: &str, value: &str) -> Result<()> {
        if let Some(path) = &self.github_env {
            append(path, &format!("{key}={value}\n"))?;
        }
        Ok(())
    }
}

/// `dir/debug/<name>` with the executable suffix of the host.
#[must_use]
pub fn exe(target_dir: &Path, name: &str) -> PathBuf {
    target_dir
        .join("debug")
        .join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

/// A command for `program`, without the variables that `cargo run` sets for
/// xtask itself.
///
/// The scaffold pins its own toolchain in `rust-toolchain.toml`, and
/// `RUSTUP_TOOLCHAIN` would override that pin. The `CARGO_PKG_*` and
/// manifest variables describe xtask, not the program that runs.
#[must_use]
pub fn child(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut cmd = Command::new(program);
    for (key, _) in std::env::vars_os() {
        if is_cargo_run_var(&key) {
            cmd.env_remove(key);
        }
    }
    cmd
}

fn is_cargo_run_var(key: &OsString) -> bool {
    let Some(key) = key.to_str() else {
        return false;
    };
    key == "RUSTUP_TOOLCHAIN"
        || key == "CARGO_MANIFEST_DIR"
        || key == "CARGO_MANIFEST_PATH"
        || key == "CARGO_CRATE_NAME"
        || key == "CARGO_BIN_NAME"
        || key == "CARGO_PRIMARY_PACKAGE"
        || key.starts_with("CARGO_PKG_")
}

/// The exit code and the text of a finished command.
#[derive(Debug)]
pub struct Ran {
    /// The exit code, or `None` when a signal ended the process.
    pub code: Option<i32>,
    /// Standard output.
    pub stdout: String,
    /// Standard error.
    pub stderr: String,
}

impl Ran {
    /// Standard output, then standard error.
    #[must_use]
    pub fn both(&self) -> String {
        format!("{}{}", self.stdout, self.stderr)
    }

    /// True when the command exited 0.
    #[must_use]
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }
}

/// Run `cmd` to its end and keep its output.
///
/// # Errors
///
/// Returns an error when the program cannot start.
pub fn capture(cmd: &mut Command) -> Result<Ran> {
    let output: Output = cmd
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("running {cmd:?}"))?;
    Ok(Ran {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// Run `cmd` with its output on the job log, and fail on a non-zero exit.
///
/// # Errors
///
/// Returns an error when the program cannot start or exits non-zero.
pub fn run(cmd: &mut Command, what: &str) -> Result<()> {
    let status = cmd
        .stdin(Stdio::null())
        .status()
        .with_context(|| format!("running {cmd:?}"))?;
    if !status.success() {
        bail!("{what} failed with {}", code_text(status.code()));
    }
    Ok(())
}

/// An exit code as text, `signal` when there is none.
#[must_use]
pub fn code_text(code: Option<i32>) -> String {
    code.map_or_else(|| "signal".to_owned(), |code| code.to_string())
}

/// Start `cmd` with standard output and standard error in two files.
///
/// # Errors
///
/// Returns an error when a file cannot be made or the program cannot start.
pub fn spawn_logged(cmd: &mut Command, out: &Path, err: &Path) -> Result<std::process::Child> {
    let out = File::create(out).with_context(|| format!("creating {}", out.display()))?;
    let err = File::create(err).with_context(|| format!("creating {}", err.display()))?;
    cmd.stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .spawn()
        .with_context(|| format!("starting {cmd:?}"))
}

/// Poll `ready` until it is true, or fail with `what` at the deadline.
///
/// `ready` returns an error to stop the wait at once.
///
/// # Errors
///
/// Returns the error of `ready`, or an error when the deadline passes.
pub fn wait_until(
    limit: Duration,
    poll: Duration,
    what: &str,
    mut ready: impl FnMut() -> Result<bool>,
) -> Result<()> {
    let deadline = Instant::now() + limit;
    loop {
        if ready()? {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("timed out after {}s waiting for {what}", limit.as_secs());
        }
        std::thread::sleep(poll);
    }
}

/// The text of a file, or an empty string when it is not there yet.
#[must_use]
pub fn read_or_empty(path: &Path) -> String {
    let mut text = String::new();
    if let Ok(mut file) = File::open(path) {
        let mut bytes = Vec::new();
        if file.read_to_end(&mut bytes).is_ok() {
            text = String::from_utf8_lossy(&bytes).into_owned();
        }
    }
    text
}

/// Append `text` to the file at `path`.
///
/// # Errors
///
/// Returns an error when the file cannot be opened or written.
pub fn append(path: &Path, text: &str) -> Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    file.write_all(text.as_bytes())
        .with_context(|| format!("writing {}", path.display()))
}

/// Print `text` in a collapsed group of the job log.
pub fn group(title: &str, text: &str) {
    println!("::group::{title}");
    println!("{text}");
    println!("::endgroup::");
}

/// The last `count` lines of `text`.
#[must_use]
pub fn tail(text: &str, count: usize) -> String {
    let lines: Vec<_> = text.lines().collect();
    lines[lines.len().saturating_sub(count)..].join("\n")
}

/// The status code of `GET http://{endpoint}{path}`, or `None` when no
/// answer comes: a refused connection, a timeout or a broken reply.
///
/// A 503 is an answer. Only a server that does not answer gives `None`.
#[must_use]
pub fn http_status(endpoint: &str, path: &str, timeout: Duration) -> Option<u16> {
    let addr = endpoint.to_socket_addrs().ok()?.next()?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout).ok()?;
    stream.set_read_timeout(Some(timeout)).ok()?;
    stream.set_write_timeout(Some(timeout)).ok()?;
    let request = format!("GET {path} HTTP/1.1\r\nHost: {endpoint}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).ok()?;
    let mut head = [0_u8; 64];
    let mut len = 0;
    while len < head.len() {
        match stream.read(&mut head[len..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                len += n;
                if head[..len].contains(&b'\n') {
                    break;
                }
            }
        }
    }
    status_of(&String::from_utf8_lossy(&head[..len]))
}

/// The status code in the first line of an HTTP/1.x reply.
#[must_use]
pub fn status_of(reply: &str) -> Option<u16> {
    let line = reply.lines().next()?;
    let mut words = line.split_whitespace();
    if !words.next()?.starts_with("HTTP/1.") {
        return None;
    }
    words.next()?.parse().ok()
}

/// Kill the process `pid`, without a clean shutdown. Its children live on.
///
/// # Errors
///
/// Returns an error when the kill program cannot start.
pub fn kill(pid: u32) -> Result<bool> {
    let mut cmd = if cfg!(windows) {
        let mut cmd = Command::new("taskkill");
        cmd.args(["/F", "/PID", &pid.to_string()]);
        cmd
    } else {
        let mut cmd = Command::new("kill");
        cmd.args(["-9", &pid.to_string()]);
        cmd
    };
    Ok(capture(&mut cmd)?.ok())
}

/// Kill every process with the image `name`, and wait up to 30s for them
/// to go. A later step starts Postgres on the same data directory, and that
/// start fails while an old postmaster still holds it.
pub fn kill_all(name: &str) {
    if !cfg!(windows) {
        return;
    }
    let image = format!("{name}.exe");
    let _ = capture(Command::new("taskkill").args(["/F", "/IM", &image]));
    let _ = wait_until(
        Duration::from_secs(30),
        Duration::from_millis(500),
        "the processes to exit",
        || {
            let list = capture(Command::new("tasklist").args([
                "/FI",
                &format!("IMAGENAME eq {image}"),
                "/NH",
            ]))?;
            Ok(!list.stdout.contains(&image))
        },
    );
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn status_of_reads_the_first_line_only() {
        assert_eq!(status_of("HTTP/1.1 200 OK\r\nx: y\r\n"), Some(200));
        assert_eq!(status_of("HTTP/1.0 503 Service Unavailable\r\n"), Some(503));
        assert_eq!(status_of("SSH-2.0\r\n"), None);
        assert_eq!(status_of(""), None);
        assert_eq!(status_of("HTTP/1.1 abc\r\n"), None);
    }

    #[test]
    fn http_status_gets_an_answer_or_none() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let endpoint = listener.local_addr().expect("addr").to_string();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("accept");
            let mut request = [0_u8; 256];
            let n = socket.read(&mut request).expect("read");
            let request = String::from_utf8_lossy(&request[..n]).into_owned();
            socket
                .write_all(b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\n\r\n")
                .expect("write");
            request
        });
        let status = http_status(&endpoint, "/health", Duration::from_secs(5));
        let request = server.join().expect("server");
        assert_eq!(status, Some(503));
        assert!(request.starts_with("GET /health HTTP/1.1\r\n"), "{request}");
        // Nothing listens on a port that was just freed.
        let closed = TcpListener::bind("127.0.0.1:0").expect("bind");
        let gone = closed.local_addr().expect("addr").to_string();
        drop(closed);
        assert_eq!(http_status(&gone, "/", Duration::from_secs(1)), None);
        assert_eq!(
            http_status("not an address", "/", Duration::from_secs(1)),
            None
        );
    }

    #[test]
    fn wait_until_returns_on_ready_and_fails_at_the_deadline() {
        let mut calls = 0;
        wait_until(Duration::from_secs(5), Duration::ZERO, "x", || {
            calls += 1;
            Ok(calls == 3)
        })
        .expect("ready on the third call");
        assert_eq!(calls, 3);
        let error = wait_until(Duration::ZERO, Duration::ZERO, "nothing", || Ok(false))
            .expect_err("never ready");
        assert!(error.to_string().contains("waiting for nothing"), "{error}");
        let stop = wait_until(Duration::from_secs(5), Duration::ZERO, "x", || {
            bail!("gone")
        })
        .expect_err("stopped");
        assert_eq!(stop.to_string(), "gone");
    }

    #[test]
    fn the_text_helpers() {
        assert_eq!(tail("a\nb\nc", 2), "b\nc");
        assert_eq!(tail("a", 5), "a");
        assert_eq!(code_text(Some(3)), "3");
        assert_eq!(code_text(None), "signal");
        let dir = smop::fs::temp_dir().expect("temp dir");
        let file = dir.path().join("log");
        assert_eq!(read_or_empty(&file), "");
        append(&file, "a=1\n").expect("append");
        append(&file, "b=2\n").expect("append");
        assert_eq!(read_or_empty(&file), "a=1\nb=2\n");
    }

    #[test]
    fn cargo_run_vars_are_not_passed_on() {
        for key in ["RUSTUP_TOOLCHAIN", "CARGO_PKG_NAME", "CARGO_MANIFEST_DIR"] {
            assert!(is_cargo_run_var(&OsString::from(key)), "{key}");
        }
        for key in ["CARGO_TARGET_DIR", "CARGO_HOME", "PATH", "CARGO"] {
            assert!(!is_cargo_run_var(&OsString::from(key)), "{key}");
        }
    }

    #[test]
    fn capture_and_run_report_the_exit_code() {
        let ran = capture(Command::new("sh").args(["-c", "echo out; echo err >&2; exit 3"]))
            .expect("sh runs");
        assert_eq!(ran.code, Some(3));
        assert!(!ran.ok());
        assert_eq!(ran.both(), "out\nerr\n");
        assert!(run(Command::new("sh").args(["-c", "true"]), "true").is_ok());
        let error = run(Command::new("sh").args(["-c", "exit 4"]), "four").expect_err("fails");
        assert_eq!(error.to_string(), "four failed with 4");
        assert!(capture(&mut Command::new("/no/such/program")).is_err());
    }

    #[test]
    fn spawn_logged_writes_both_streams() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        let (out, err) = (dir.path().join("o"), dir.path().join("e"));
        let mut child = spawn_logged(
            Command::new("sh").args(["-c", "echo a; echo b >&2"]),
            &out,
            &err,
        )
        .expect("spawn");
        assert!(child.wait().expect("wait").success());
        assert_eq!(read_or_empty(&out), "a\n");
        assert_eq!(read_or_empty(&err), "b\n");
    }

    #[test]
    fn export_appends_to_github_env_when_it_is_set() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        let mut journey = fixture::journey(dir.path());
        journey.export("A", "1").expect("no file is fine");
        let env = dir.path().join("github_env");
        journey.github_env = Some(env.clone());
        journey.export("A", "1").expect("export");
        assert_eq!(read_or_empty(&env), "A=1\n");
        assert_eq!(
            exe(Path::new("t"), "x"),
            Path::new("t").join("debug").join("x")
        );
    }

    #[test]
    fn kill_ends_a_process() {
        let mut child = Command::new("sleep").arg("30").spawn().expect("sleep");
        assert!(kill(child.id()).expect("kill runs"));
        assert!(!child.wait().expect("wait").success());
        kill_all("no-such-image");
    }
}

/// Shared test fixtures: a journey in a temp dir with fake programs.
#[cfg(all(test, unix))]
pub mod fixture {
    use super::{Journey, Limits};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    /// Short limits for the tests.
    pub const FAST: Limits = Limits {
        pg_boot: Duration::from_secs(5),
        shutdown: Duration::from_secs(5),
        build: Duration::from_secs(5),
        poll: Duration::from_millis(20),
        grace: Duration::from_secs(3),
        scm: Duration::from_secs(5),
    };

    /// A journey under `root`, with `autumn` and `sc` as fake scripts.
    #[must_use]
    pub fn journey(root: &Path) -> Journey {
        let journey = Journey {
            autumn: root.join("bin/autumn"),
            workspace: root.join("workspace"),
            target_dir: root.join("target"),
            dir: root.join("journey"),
            pg_data: root.join("pg"),
            runtime_dir: None,
            addr_file: None,
            endpoint: None,
            github_env: None,
            sc: root.join("bin/sc"),
            cargo: root.join("bin/cargo"),
            dev_endpoint: "127.0.0.1:9".to_owned(),
            limits: FAST,
        };
        for dir in [
            root.join("bin"),
            journey.app_dir(),
            journey.pg_data.clone(),
            journey.target_dir.join("debug"),
        ] {
            std::fs::create_dir_all(dir).expect("mkdir");
        }
        journey
    }

    /// Write an executable `sh` script at `path`.
    pub fn script(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).expect("write script");
        let mut perms = std::fs::metadata(path).expect("stat").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).expect("chmod");
    }

    /// The fake `autumn` of `journey`.
    pub fn autumn(journey: &Journey, body: &str) -> PathBuf {
        script(&journey.autumn, body);
        journey.autumn.clone()
    }
}
