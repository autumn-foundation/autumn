//! Live measurement driver for the warm `autumn dev-loop-bench` (issue #601).
//!
//! It copies the example out of the repository, runs `autumn dev` in the copy,
//! edits one file at a time, and times each edit until a browser on the page
//! would show it. All of that is subprocess, HTTP and filesystem work, so this
//! file is excluded from coverage like `cold_start_driver.rs`. The pure halves
//! are [`crate::dev_loop_fixture`] (the copy and the edits) and
//! [`crate::dev_loop_bench`] (statistics, budgets and the report).

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::cold_start_driver::{cached_autumn_web, reserve_free_port};
use crate::dev_loop_bench::{
    BenchMode, ChangeClass, ClassOutcome, ReportSink, budget_for, build_latency_report,
    emit_report, format_latency_budget_table,
};
use crate::dev_loop_fixture::{
    ASSET_FILE, ASSET_URL, DEFAULT_TAILWIND_INPUT, ExampleSpec, ReloadState, STYLESHEET_URL,
    TAILWIND_INPUT, WATCH_FILE, edit_config, edit_css, edit_route, example_spec, marker,
    measured_classes, parse_reload_state, standalone_manifest, with_watch_dir,
};

/// How often the driver looks for the result of an edit.
const POLL: Duration = Duration::from_millis(50);

/// How long the live-reload version must stay the same before the next edit.
/// `autumn dev` waits 500 ms for more events, and one edit can write a second
/// file: Tailwind writes the stylesheet. The reload for that file must not
/// pass for the result of the next edit.
const QUIET: Duration = Duration::from_millis(1500);

/// The limit for the first build, which compiles every dependency.
const FIRST_BUILD_LIMIT: Duration = Duration::from_mins(30);

/// The line that `autumn dev` prints when its file watches are in place. An
/// edit before it can be lost.
const WATCHING: &str = "Watching for changes";

/// Run the warm `autumn dev-loop-bench` command and return its exit code.
///
/// `--dry-run` prints the budget table and starts nothing.
pub fn run_latency(example: &str, runs: u32, sink: ReportSink<'_>, mode: BenchMode) -> i32 {
    if mode == BenchMode::DryRun {
        print!("{}", format_latency_budget_table());
        return 0;
    }
    if runs == 0 {
        eprintln!("Error: --runs must be at least 1.");
        return 1;
    }

    eprintln!("autumn dev-loop-bench: measuring {example} ({runs} run(s) per change class)");
    eprintln!("This builds a copy of the example first — expect minutes.\n");
    match measure(example, runs) {
        Ok(outcomes) => emit_report(&build_latency_report(example, &outcomes), sink),
        Err(e) => {
            eprintln!("Error: dev-loop measurement failed: {e}");
            1
        }
    }
}

/// Measure each class of the example.
///
/// A class that fails gives its reason, and the next class starts on a fresh
/// `autumn dev`. `Err` means that no class can be measured.
fn measure(example: &str, runs: u32) -> Result<Vec<(ChangeClass, ClassOutcome)>, String> {
    let project = Project::create(example)?;

    eprintln!("  First build (not in the samples)…");
    DevServer::start(&project, FIRST_BUILD_LIMIT)?.stop();

    let mut server = None;
    let mut outcomes = Vec::new();
    for class in measured_classes(&project.spec) {
        eprintln!("  {}…", class.journey_name());
        let outcome = if class == ChangeClass::InitialBoot {
            measure_boot(&project, runs)
        } else {
            measure_edits(&project, &mut server, class, runs)
        };
        match &outcome {
            Ok(samples) => eprintln!("    → {samples:?} ms"),
            Err(e) => {
                eprintln!("    not measured: {e}\n{}", project.log_tail());
                server = None;
            }
        }
        outcomes.push((class, outcome));
    }
    Ok(outcomes)
}

/// The time from the start of `autumn dev` to the first page, in a project
/// that is already built.
fn measure_boot(project: &Project, runs: u32) -> ClassOutcome {
    (0..runs)
        .map(|_| {
            let server = DevServer::start(project, time_limit(ChangeClass::InitialBoot))?;
            let elapsed = server.first_page;
            server.stop();
            Ok(millis(elapsed))
        })
        .collect()
}

/// Time `runs` edits of one class against a running `autumn dev`, which this
/// starts when `server` has none.
fn measure_edits(
    project: &Project,
    server: &mut Option<DevServer>,
    class: ChangeClass,
    runs: u32,
) -> ClassOutcome {
    let server = match server {
        Some(server) => server,
        None => server.insert(DevServer::start(
            project,
            time_limit(ChangeClass::InitialBoot),
        )?),
    };
    (1..=runs)
        .map(|n| {
            let marker = marker(n);
            let edit = project.edit(class, &marker)?;
            let before = server.wait_until_quiet()?;
            let saved = Instant::now();
            write(&project.dir.join(edit.file), &edit.content)?;
            server.wait_for_reload(before, &edit, saved, time_limit(class))
        })
        .collect()
}

/// A class with no result in twice its `max` budget is not measured.
const fn time_limit(class: ChangeClass) -> Duration {
    Duration::from_millis(budget_for(class).max_ms * 2)
}

fn millis(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

/// One change to a file of the copy, and where its result shows.
struct Edit {
    /// The file to write, from the app directory.
    file: &'static str,
    content: String,
    /// The page or asset that must answer 200.
    url: &'static str,
    /// Text that the answer must contain. `None` for an edit that only
    /// restarts the server.
    shows: Option<String>,
}

/// The copy of the example in a temporary directory.
struct Project {
    /// Holds the copy and the log. Dropped last, so it goes after the server.
    root: tempfile::TempDir,
    dir: PathBuf,
    spec: ExampleSpec,
    /// The directory of the Tailwind CLI, or `None` when there is none.
    tailwind_dir: Option<PathBuf>,
    route_source: String,
    css_source: String,
    config_source: String,
}

impl Project {
    /// Copy the example and add the files that the edits need.
    fn create(example: &str) -> Result<Self, String> {
        let autumn_web = cached_autumn_web().ok_or(
            "could not locate the workspace autumn-web crate; \
             set AUTUMN_BENCH_AUTUMN_WEB_PATH to its directory",
        )?;
        let workspace = autumn_web
            .ancestors()
            .skip(1)
            .find(|dir| dir.join("Cargo.lock").is_file())
            .ok_or("could not find the workspace root of autumn-web")?;
        let source = std::fs::canonicalize(workspace.join(example))
            .map_err(|e| format!("open the example {example}: {e}"))?;

        let member = read_toml(&source.join("Cargo.toml"))?;
        let spec = example_spec(&member)?;
        let manifest = standalone_manifest(
            &member,
            &read_toml(&workspace.join("Cargo.toml"))?,
            &source,
            workspace,
        )?;

        let root = tempfile::tempdir().map_err(|e| format!("create temp dir: {e}"))?;
        let dir = root.path().join("app");
        copy_dir(&source, &dir)?;
        write(&dir.join("Cargo.toml"), &manifest.to_string())?;
        // The versions that the workspace tests. Cargo drops the unused entries.
        std::fs::copy(workspace.join("Cargo.lock"), dir.join("Cargo.lock"))
            .map_err(|e| format!("copy Cargo.lock: {e}"))?;

        let config_source = with_watch_dir(&read_or(&dir.join("autumn.toml"), "")?)?;
        let css_source = read_or(&dir.join(TAILWIND_INPUT), DEFAULT_TAILWIND_INPUT)?;
        let route_source = read(&dir.join(spec.route_file))?;
        write(&dir.join("autumn.toml"), &config_source)?;
        write(&dir.join(TAILWIND_INPUT), &css_source)?;
        // As in a new app. Without it, Tailwind scans the build output for class names, which
        // takes longer than any budget.
        write(&dir.join(".gitignore"), "/target\n")?;
        write(&dir.join(ASSET_FILE), "")?;
        write(&dir.join(WATCH_FILE), "")?;

        Ok(Self {
            root,
            dir,
            spec,
            tailwind_dir: crate::dev::find_tailwind_cli()
                .and_then(|cli| Some(std::fs::canonicalize(cli).ok()?.parent()?.to_path_buf())),
            route_source,
            css_source,
            config_source,
        })
    }

    /// The edit of `class` that makes `marker` visible.
    fn edit(&self, class: ChangeClass, marker: &str) -> Result<Edit, String> {
        let shows = Some(marker.to_owned());
        Ok(match class {
            ChangeClass::RustRouteEditHello | ChangeClass::RustRouteEditDb => Edit {
                file: self.spec.route_file,
                content: edit_route(&self.route_source, &self.spec, marker)?,
                url: self.spec.route,
                shows,
            },
            ChangeClass::CssTailwind if self.tailwind_dir.is_none() => {
                return Err("the Tailwind CLI is missing; run `autumn setup`".to_owned());
            }
            ChangeClass::CssTailwind => Edit {
                file: TAILWIND_INPUT,
                content: edit_css(&self.css_source, marker),
                url: STYLESHEET_URL,
                shows,
            },
            ChangeClass::StaticAsset => Edit {
                file: ASSET_FILE,
                content: marker.to_owned(),
                url: ASSET_URL,
                shows,
            },
            ChangeClass::ConfigEdit => Edit {
                file: "autumn.toml",
                content: edit_config(&self.config_source, marker),
                url: self.spec.route,
                shows: None,
            },
            ChangeClass::WatchDirEdit => Edit {
                file: WATCH_FILE,
                content: marker.to_owned(),
                url: self.spec.route,
                shows: None,
            },
            other => return Err(format!("{} is not an edit of this run", other.key())),
        })
    }

    fn log_path(&self) -> PathBuf {
        self.root.path().join("autumn-dev.log")
    }

    /// The last lines that `autumn dev` and the app printed.
    fn log_tail(&self) -> String {
        const LINES: usize = 30;
        let log = std::fs::read(self.log_path()).unwrap_or_default();
        let log = String::from_utf8_lossy(&log);
        let lines: Vec<_> = log.lines().collect();
        lines[lines.len().saturating_sub(LINES)..].join("\n")
    }

    /// `autumn dev` in the copy, on `port`.
    ///
    /// CI turns incremental builds off, by `CARGO_INCREMENTAL=0` or by `CI`
    /// alone, and a developer's machine does not, so the variable is set. The
    /// inherited `AUTUMN_*` settings go, except the database ones: they can
    /// change the port or the profile, or make the app exit without serving.
    fn dev_command(&self, port: u16) -> Result<Command, String> {
        let cli = std::env::current_exe().map_err(|e| format!("find the autumn binary: {e}"))?;
        let mut command = Command::new(cli);
        command.arg("dev").current_dir(&self.dir);
        for (key, _) in std::env::vars_os() {
            let name = key.to_string_lossy();
            if name.starts_with("AUTUMN_") && !name.starts_with("AUTUMN_DATABASE__") {
                command.env_remove(&key);
            }
        }
        command
            .env_remove("CARGO_BUILD_TARGET_DIR")
            .env_remove("CARGO_BUILD_TARGET")
            .env("CARGO_TARGET_DIR", self.dir.join("target"))
            .env("CARGO_INCREMENTAL", "1")
            // The driver's own polls would fill the log that a failure prints.
            .env("AUTUMN_LOG__LEVEL", "warn")
            .env("AUTUMN_SERVER__HOST", "127.0.0.1")
            .env("AUTUMN_SERVER__PORT", port.to_string());
        if let Some(tailwind) = &self.tailwind_dir {
            // `autumn setup` installs the CLI in the workspace's target directory, which the
            // copy does not use.
            let path = std::env::var_os("PATH").unwrap_or_default();
            let dirs = std::iter::once(tailwind.clone()).chain(std::env::split_paths(&path));
            let path = std::env::join_paths(dirs).map_err(|e| format!("extend PATH: {e}"))?;
            command.env("PATH", path);
        }
        Ok(command)
    }
}

/// A running `autumn dev`. Dropping it stops the server and the app.
struct DevServer {
    child: Child,
    port: u16,
    client: reqwest::blocking::Client,
    /// From the start of `autumn dev` to the first page.
    first_page: Duration,
}

impl DevServer {
    /// Start `autumn dev` and wait until the page answers and the file watches
    /// are in place.
    fn start(project: &Project, limit: Duration) -> Result<Self, String> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(5))
            .no_proxy()
            .build()
            .map_err(|e| format!("build the HTTP client: {e}"))?;
        let port = reserve_free_port()?;
        let log = std::fs::File::create(project.log_path())
            .map_err(|e| format!("create the log file: {e}"))?;
        let log_too = log
            .try_clone()
            .map_err(|e| format!("share the log file: {e}"))?;
        let mut command = project.dev_command(port)?;
        command.stdin(Stdio::null()).stdout(log).stderr(log_too);

        let started = Instant::now();
        let child = command
            .spawn()
            .map_err(|e| format!("start `autumn dev`: {e}"))?;
        let mut server = Self {
            child,
            port,
            client,
            first_page: Duration::ZERO,
        };
        server.poll(started, limit, "the first page", |server| {
            Ok(server.get(project.spec.route).map(|_| ()))
        })?;
        server.first_page = started.elapsed();
        server.poll(started, limit, "the file watches", |_| {
            let log = std::fs::read(project.log_path()).unwrap_or_default();
            Ok(String::from_utf8_lossy(&log)
                .contains(WATCHING)
                .then_some(()))
        })?;
        Ok(server)
    }

    /// The body of a page that answers 200.
    fn get(&self, path: &str) -> Option<String> {
        let url = format!("http://127.0.0.1:{}{path}", self.port);
        let response = self.client.get(url).send().ok()?;
        (response.status() == reqwest::StatusCode::OK)
            .then(|| response.text().ok())
            .flatten()
    }

    fn reload_state(&self) -> Option<ReloadState> {
        parse_reload_state(&self.get(autumn_ui::scripts::LIVE_RELOAD_PATH)?)
    }

    /// Call `ready` every [`POLL`] until it gives a value.
    fn poll<T>(
        &mut self,
        start: Instant,
        limit: Duration,
        what: &str,
        mut ready: impl FnMut(&Self) -> Result<Option<T>, String>,
    ) -> Result<T, String> {
        loop {
            if let Some(value) = ready(self)? {
                return Ok(value);
            }
            if let Ok(Some(status)) = self.child.try_wait() {
                return Err(format!("`autumn dev` stopped ({status}) before {what}"));
            }
            if start.elapsed() > limit {
                return Err(format!("no sign of {what} in {} ms", limit.as_millis()));
            }
            std::thread::sleep(POLL);
        }
    }

    /// Wait until the last edit causes no more reloads. Returns the version of
    /// the live-reload state.
    fn wait_until_quiet(&mut self) -> Result<u64, String> {
        const LIMIT: Duration = Duration::from_mins(1);
        let mut last: Option<(u64, Instant)> = None;
        self.poll(Instant::now(), LIMIT, "a quiet dev loop", |server| {
            let Some(state) = server.reload_state() else {
                last = None;
                return Ok(None);
            };
            match last {
                Some((version, since)) if version == state.version => {
                    Ok((since.elapsed() >= QUIET).then_some(version))
                }
                _ => {
                    last = Some((state.version, Instant::now()));
                    Ok(None)
                }
            }
        })
    }

    /// The milliseconds from `saved` until the browser is told to reload and
    /// the page shows the edit.
    ///
    /// The reload comes first. `/static` is read from disk on each request, so
    /// an asset shows the edit before `autumn dev` sees it. An edit that
    /// restarts the app is announced only after the old process has stopped,
    /// so a page after it comes from the new process.
    fn wait_for_reload(
        &mut self,
        before: u64,
        edit: &Edit,
        saved: Instant,
        limit: Duration,
    ) -> Result<u64, String> {
        self.poll(saved, limit, "the edit in the browser", |server| {
            let Some(state) = server.reload_state().filter(|s| s.version > before) else {
                return Ok(None);
            };
            if state.build_failed {
                return Err("the edited example does not build".to_owned());
            }
            let shown = server.get(edit.url).is_some_and(|body| {
                edit.shows
                    .as_deref()
                    .is_none_or(|marker| body.contains(marker))
            });
            Ok(shown.then(|| millis(saved.elapsed())))
        })
    }

    /// Stop `autumn dev` as Ctrl+C does, so it stops the app too.
    fn stop(self) {
        drop(self);
    }
}

impl Drop for DevServer {
    fn drop(&mut self) {
        // `SIGTERM` would end `autumn dev` at once and leave the app running.
        #[cfg(unix)]
        if let Some(pid) = crate::process::validate_pid_for_kill(self.child.id()) {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(pid),
                nix::sys::signal::Signal::SIGINT,
            );
        }
        // A hidden Windows process gets no Ctrl+C. Stop it and the app under it.
        #[cfg(windows)]
        crate::process::force_kill_group(self.child.id());

        let limit = Duration::from_secs(20);
        if crate::process::wait_with_timeout(&mut self.child, limit).is_err() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))
}

/// The file's text, or `default` when there is no file.
fn read_or(path: &Path, default: &str) -> Result<String, String> {
    if path.exists() {
        read(path)
    } else {
        Ok(default.to_owned())
    }
}

fn read_toml(path: &Path) -> Result<toml::Table, String> {
    read(path)?
        .parse()
        .map_err(|e| format!("parse {}: {e}", path.display()))
}

/// Write a file, and the directories above it.
fn write(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    std::fs::write(path, content).map_err(|e| format!("write {}: {e}", path.display()))
}

/// Copy a directory tree, without its `target/`.
fn copy_dir(from: &Path, to: &Path) -> Result<(), String> {
    let context = |e: std::io::Error| format!("copy {}: {e}", from.display());
    std::fs::create_dir_all(to).map_err(context)?;
    for entry in std::fs::read_dir(from).map_err(context)? {
        let entry = entry.map_err(context)?;
        let source = entry.path();
        if source.is_dir() {
            if entry.file_name() != "target" {
                copy_dir(&source, &to.join(entry.file_name()))?;
            }
        } else {
            std::fs::copy(&source, to.join(entry.file_name())).map_err(context)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dry_run_starts_nothing() {
        let sink = ReportSink::default();
        assert_eq!(run_latency("none", 0, sink, BenchMode::DryRun), 0);
    }

    #[test]
    fn a_run_that_can_measure_nothing_fails() {
        for (example, runs) in [
            ("examples/hello", 0),
            ("examples/none", 1),
            ("examples/blog", 1),
        ] {
            let sink = ReportSink::default();
            assert_eq!(
                run_latency(example, runs, sink, BenchMode::Measure),
                1,
                "{example}"
            );
        }
    }

    /// Each copy is complete, and each edit changes its file.
    #[test]
    fn the_copy_has_a_file_for_each_edit() {
        for spec in crate::dev_loop_fixture::EXAMPLES {
            let project =
                Project::create(&format!("examples/{}", spec.package)).expect("the copy works");
            for class in measured_classes(spec) {
                if class == ChangeClass::InitialBoot
                    || (class == ChangeClass::CssTailwind && project.tailwind_dir.is_none())
                {
                    continue;
                }
                let edit = project.edit(class, "marker").expect("an edit");
                let before = read(&project.dir.join(edit.file)).expect("the file exists");
                assert_ne!(before, edit.content, "{class:?}");
            }
            assert!(
                project
                    .dir
                    .join(crate::dev_loop_fixture::WATCH_DIR)
                    .is_dir()
            );
            assert!(!project.dir.join("target").exists());
        }
    }

    #[test]
    fn a_missing_tailwind_cli_is_the_reason_for_no_css_samples() {
        let mut project = Project::create("examples/hello").expect("the copy works");
        project.tailwind_dir = None;
        let error = project
            .edit(ChangeClass::CssTailwind, "marker")
            .err()
            .expect("no CLI, no edit");
        assert!(error.contains("autumn setup"), "{error}");
    }

    /// CI turns incremental builds off, and `autumn dev` on a developer's
    /// machine does not.
    #[test]
    fn autumn_dev_builds_incrementally_in_its_own_target() {
        let project = Project::create("examples/hello").expect("the copy works");
        let command = project.dev_command(4321).expect("a command");
        let value = |name: &str| {
            command
                .get_envs()
                .find(|(key, _)| *key == name)
                .and_then(|(_, value)| value)
                .map(std::ffi::OsStr::to_os_string)
        };
        assert_eq!(value("CARGO_INCREMENTAL"), Some("1".into()));
        assert_eq!(value("AUTUMN_SERVER__PORT"), Some("4321".into()));
        assert_eq!(
            value("CARGO_TARGET_DIR"),
            Some(project.dir.join("target").into_os_string())
        );
    }
}
