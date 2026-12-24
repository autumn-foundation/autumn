//! `cargo xtask runner` and `cargo xtask nextest`: the host steps of the CI
//! workflows.
//!
//! `runner` changes the host, mostly with `sudo`, so it refuses to run
//! outside CI. A developer machine keeps its SDKs. `nextest archive` builds
//! the test archives that the `test` and `trybuild` shards run from.
//!
//! A job that compiles nothing keeps its steps in YAML: the `test` and
//! `trybuild` shards run from an archive, and the gate jobs only read
//! `needs`. Building xtask there would add a compile to each of them.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use smop::sh::{self, CommandBuilder};

use crate::repo_root;

/// Each step of `cargo xtask runner`.
#[derive(Debug, Clone, Copy, Subcommand)]
pub enum RunnerStep {
    /// Free the runner disk before a heavy build.
    ///
    /// On Linux it removes the preinstalled toolchains that a Rust build
    /// never uses, and the cached Docker images. On macOS it removes the
    /// simulators, the Xcodes other than the selected one, and the SDKs.
    FreeDisk {
        /// Keep the hosted tool cache and the Docker images: remove only
        /// .NET, Android, GHC and `CodeQL`. For a job that sets up Node or
        /// Python, or that runs preloaded images.
        #[arg(long)]
        light: bool,
    },
    /// Put the `PostgreSQL` 16 client tools first on `PATH` for the later
    /// steps.
    ///
    /// The Docker tests restore into `postgres:11-alpine` and
    /// `postgres:16-alpine` with the host `pg_restore`. `pg_restore` 17 and
    /// later sends `SET transaction_timeout = 0`, which a server older than
    /// 17 refuses. Client 16 is the newest that restores into every server
    /// the tests start.
    ///
    /// apt runs only when client 16 is missing and the client on `PATH` is
    /// newer than 16 or absent. Ubuntu 26.04 has no client 16, so when apt
    /// cannot find the package, the PGDG helper of postgresql-common adds
    /// the repository first. A failed install fails a GitHub-hosted runner.
    /// A self-hosted runner gets a warning and keeps its client.
    /// `PG_CLIENT_16_BIN` overrides the client 16 directory.
    #[command(name = "pg-client-16")]
    PgClient16,
    /// Print the free disk of `RUNNER_TEMP` and the size of
    /// `CARGO_TARGET_DIR`. It never fails.
    DiskUsage,
    /// Add a swap file before a build that can pass the runner's memory.
    ///
    /// A GitHub-hosted Linux runner has 16 GiB of memory. The instrumented
    /// link of the largest test binaries can pass it. The kernel then stops
    /// the runner agent, and the job ends with "The runner has received a
    /// shutdown signal" and no error from cargo. Swap lets the link finish.
    /// A self-hosted runner, and a host that is not Linux, keeps its own
    /// memory setup.
    Swap {
        /// The size of the swap file, in GiB.
        #[arg(long, default_value_t = 16)]
        gib: u32,
    },
    /// Install `ssh` and `scp`, and with `--postgres` also `pg_dump` and
    /// `pg_restore`, when one is missing. apt runs only then. It prints the
    /// version of each tool.
    ClientTools {
        /// Also the `PostgreSQL` client tools.
        #[arg(long)]
        postgres: bool,
    },
    /// Start the Ledger plan server: `postgres:16-alpine` in Docker on port
    /// 15432, with trust auth, and wait until it is ready.
    ///
    /// Most testcontainers run Postgres 11, which cannot
    /// `EXPLAIN (GENERIC_PLAN)`. The capture asks this server for a plan.
    LedgerPlanServer,
}

/// Each step of `cargo xtask nextest`.
#[derive(Debug, Clone, Copy, Subcommand)]
pub enum NextestStep {
    /// Build every workspace test once and pack it for the `test` shards.
    ///
    /// It builds `integration_tests` first and alone, on Linux and macOS.
    /// Its rustc peaks at about 13.5 GB, and the runners have 14 to 16 GB.
    /// Beside other rustc processes the host reclaims the runner mid-build:
    /// exit 143, "The runner has received a shutdown signal", with no error
    /// from cargo. `--workspace` keeps the feature set of the archive, which
    /// then reuses the binary.
    ///
    /// Alone it can still pass 16 GB, so a Linux job runs `runner swap`
    /// first. This step removes that swap file after `integration_tests`:
    /// the rest of the build and the archive need the disk.
    Archive {
        /// Also pack `integration_tests` alone for the `trybuild` shards.
        /// The build is the same, so this only packs.
        #[arg(long)]
        trybuild: bool,
    },
}

/// The preinstalled trees on a hosted Ubuntu runner that a Rust build never
/// uses.
pub const LINUX_UNUSED: &[&str] = &[
    "/usr/share/dotnet",
    "/usr/local/lib/android",
    "/opt/ghc",
    "/opt/hostedtoolcache",
    "/usr/local/share/boost",
    "/usr/local/lib/node_modules",
    "/usr/share/swift",
];

/// What `--light` removes on Linux. The hosted tool cache stays, except
/// `CodeQL`.
pub const LINUX_LIGHT: &[&str] = &[
    "/usr/share/dotnet",
    "/usr/local/lib/android",
    "/opt/ghc",
    "/opt/hostedtoolcache/CodeQL",
];

/// The trees on a hosted macOS runner that a Rust build never uses. A
/// leading `~` is the home directory, and `$RUNNER_TOOL_CACHE` is the tool
/// cache.
pub const MACOS_UNUSED: &[&str] = &[
    "~/Library/Android",
    "$RUNNER_TOOL_CACHE",
    "~/.dotnet",
    "/usr/local/share/dotnet",
    "/usr/local/lib/node_modules",
    "/Library/Developer/CoreSimulator/Profiles/Runtimes",
    "~/Library/Developer/CoreSimulator",
];

/// The build of `integration_tests` alone, before the archive.
pub const INTEGRATION_ALONE: &[&str] = &[
    "test",
    "--workspace",
    "--no-run",
    "--test",
    "integration_tests",
];

/// The archive of every workspace test, under `RUNNER_TEMP`.
pub const WORKSPACE_ARCHIVE: &str = "nextest-archive/workspace-tests.tar.zst";
/// The archive of `integration_tests` alone, under `RUNNER_TEMP`.
pub const TRYBUILD_ARCHIVE: &str = "trybuild-archive/trybuild-tests.tar.zst";

fn is_ci() -> bool {
    ["CI", "GITHUB_ACTIONS"]
        .iter()
        .any(|name| std::env::var(name).is_ok_and(|v| v == "true"))
}

fn sudo() -> CommandBuilder {
    sh::cmd("sudo").echo()
}

fn df(path: Option<&str>) {
    let _ = sh::cmd("df").arg("-h").args(path).echo().run();
}

/// Runs one step of `cargo xtask runner`.
///
/// # Errors
///
/// Returns an error outside CI, or when a step fails.
pub fn runner(step: RunnerStep) -> Result<ExitCode> {
    if !is_ci() {
        bail!("`cargo xtask runner` changes the host; it runs only in CI");
    }
    match step {
        RunnerStep::FreeDisk { light } => {
            if cfg!(target_os = "macos") {
                free_disk_macos()?;
            } else if cfg!(target_os = "linux") {
                free_disk_linux(light)?;
            } else {
                println!("free-disk: nothing to do on this OS");
            }
        }
        RunnerStep::PgClient16 => pg_client_16()?,
        RunnerStep::DiskUsage => disk_usage(),
        RunnerStep::Swap { gib } => add_swap(gib)?,
        RunnerStep::ClientTools { postgres } => client_tools(postgres)?,
        RunnerStep::LedgerPlanServer => ledger_plan_server()?,
    }
    Ok(ExitCode::SUCCESS)
}

/// The default directory of the `PostgreSQL` 16 client tools on Ubuntu.
pub const PG_CLIENT_16_BIN: &str = "/usr/lib/postgresql/16/bin";

/// The PGDG helper of postgresql-common. It adds the PGDG apt source.
pub const PGDG_HELPER: &str = "/usr/share/postgresql-common/pgdg/apt.postgresql.org.sh";

/// The major version in the `--version` output of a `PostgreSQL` tool.
pub fn pg_major(version: &str) -> Option<u32> {
    let start = version.find(|c: char| c.is_ascii_digit())?;
    let digits: String = version[start..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok()
}

/// Whether the client on `PATH`, of major version `current`, needs client
/// 16 beside it.
pub const fn needs_client_16(current: Option<u32>) -> bool {
    match current {
        None => true,
        Some(major) => major > 16,
    }
}

/// Where [`ensure_client_16`] looks and writes.
#[derive(Debug, Clone)]
pub struct PgHost {
    /// The client 16 directory.
    pub bin: PathBuf,
    /// The `GITHUB_PATH` file, when the step runs in GitHub Actions.
    pub github_path: Option<PathBuf>,
    /// Whether the runner is GitHub-hosted. A failed install fails it.
    pub hosted: bool,
}

/// The tool `name` of `bin` when it exists, else `name` from `PATH`.
pub fn pg_tool(bin: &Path, name: &str) -> PathBuf {
    let local = bin.join(name);
    if local.is_file() {
        local
    } else {
        PathBuf::from(name)
    }
}

/// The message of a failed install, when the client on `PATH` is `current`.
pub fn install_failure(current: Option<u32>) -> String {
    let shown = current.map_or_else(|| "(none)".to_owned(), |v| v.to_string());
    format!("could not install postgresql-client-16; the tests use pg_restore {shown}")
}

/// Installs client 16 when it is needed, then puts its directory on
/// `GITHUB_PATH`.
///
/// `current` reads the major version of the `pg_restore` on `PATH`, and
/// `install` installs client 16. Each runs only when it is needed.
///
/// # Errors
///
/// Returns an error when the install fails on a GitHub-hosted runner, or
/// when `GITHUB_PATH` cannot be written.
pub fn ensure_client_16(
    host: &PgHost,
    current: impl FnOnce() -> Option<u32>,
    install: impl FnOnce() -> bool,
) -> Result<()> {
    if !host.bin.join("pg_restore").is_file() {
        let current = current();
        if needs_client_16(current) && !install() {
            let message = install_failure(current);
            if host.hosted {
                println!("::error::{message}");
                bail!("{message}");
            }
            println!("::warning::{message}");
        }
    }
    if host.bin.join("pg_restore").is_file()
        && let Some(path) = &host.github_path
    {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)
            .with_context(|| format!("opening {}", path.display()))?;
        writeln!(file, "{}", host.bin.display())?;
    }
    Ok(())
}

fn pg_client_16() -> Result<()> {
    let host = PgHost {
        bin: std::env::var_os("PG_CLIENT_16_BIN")
            .map_or_else(|| PathBuf::from(PG_CLIENT_16_BIN), PathBuf::from),
        github_path: std::env::var_os("GITHUB_PATH").map(PathBuf::from),
        hosted: std::env::var("RUNNER_ENVIRONMENT").is_ok_and(|v| v == "github-hosted"),
    };
    let current = || {
        sh::cmd("pg_restore")
            .arg("--version")
            .quiet()
            .output()
            .ok()
            .and_then(|v| pg_major(&v))
    };
    ensure_client_16(&host, current, install_client_16)?;
    sh::cmd(pg_tool(&host.bin, "pg_dump"))
        .arg("--version")
        .run()?;
    sh::cmd(pg_tool(&host.bin, "pg_restore"))
        .arg("--version")
        .run()
}

/// Installs `postgresql-client-16`. Returns whether it succeeded.
fn install_client_16() -> bool {
    let ok = |cmd: CommandBuilder| matches!(cmd.success(), Ok(true));
    if !ok(sudo().args(["apt-get", "update"])) {
        return false;
    }
    let listed = ok(sh::cmd("apt-cache")
        .args(["show", "postgresql-client-16"])
        .quiet());
    // The helper adds the PGDG source and runs `apt-get update` itself.
    let added = || Path::new(PGDG_HELPER).is_file() && ok(sudo().args([PGDG_HELPER, "-y"]));
    if !listed && !added() {
        return false;
    }
    ok(sudo().args(["apt-get", "install", "-y", "postgresql-client-16"]))
}

/// The apt packages that give each set of client tools.
pub const CLIENT_PACKAGES: &[(&[&str], &str, bool)] = &[
    (&["pg_dump", "pg_restore"], "postgresql-client", true),
    (&["ssh", "scp"], "openssh-client", false),
];

/// The packages to install: each one with a missing tool. A Postgres
/// package counts only with `postgres`.
pub fn missing_packages(postgres: bool, has: impl Fn(&str) -> bool) -> Vec<&'static str> {
    CLIENT_PACKAGES
        .iter()
        .filter(|(_, _, pg)| postgres || !pg)
        .filter(|(tools, _, _)| !tools.iter().all(|tool| has(tool)))
        .map(|(_, package, _)| *package)
        .collect()
}

/// Whether `tool` is a file in a directory of `path`, as `command -v`
/// finds it.
pub fn on_path(path: Option<&std::ffi::OsStr>, tool: &str) -> bool {
    path.is_some_and(|path| std::env::split_paths(path).any(|dir| dir.join(tool).is_file()))
}

fn has_tool(tool: &str) -> bool {
    on_path(std::env::var_os("PATH").as_deref(), tool)
}

fn client_tools(postgres: bool) -> Result<()> {
    client_tools_with(postgres, has_tool, Path::new(""))
}

/// `client_tools` with the tools in `bin`. An empty `bin` finds them on
/// `PATH`.
fn client_tools_with(postgres: bool, has: impl Fn(&str) -> bool, bin: &Path) -> Result<()> {
    let missing = missing_packages(postgres, has);
    if !missing.is_empty() {
        let sudo = || sh::cmd(bin.join("sudo")).echo();
        sudo().args(["apt-get", "update"]).run()?;
        sudo()
            .args(["apt-get", "install", "-y"])
            .args(&missing)
            .run()?;
    }
    if postgres {
        sh::cmd(bin.join("pg_dump")).arg("--version").echo().run()?;
        sh::cmd(bin.join("pg_restore"))
            .arg("--version")
            .echo()
            .run()?;
    }
    sh::cmd(bin.join("ssh")).arg("-V").echo().run()
}

/// The container of the Ledger plan server.
pub const LEDGER_PLAN: &str = "ledger-plan";

fn ledger_plan_server() -> Result<()> {
    ledger_plan_server_with("docker", 60, std::time::Duration::from_secs(1))
}

/// Start the plan server with `docker`, and poll it `tries` times.
///
/// The host port is below 32768, the start of the Linux ephemeral range. A
/// port in that range can be in use already, as the source port of any
/// outgoing connection.
fn ledger_plan_server_with(docker: &str, tries: u32, pause: std::time::Duration) -> Result<()> {
    sh::cmd(docker)
        .args(["run", "-d", "--name", LEDGER_PLAN, "-p", "15432:5432"])
        .args([
            "-e",
            "POSTGRES_HOST_AUTH_METHOD=trust",
            "postgres:16-alpine",
        ])
        .echo()
        .run()?;
    for _ in 0..tries {
        let ready = sh::cmd(docker)
            .args(["exec", LEDGER_PLAN, "pg_isready", "-U", "postgres", "-q"])
            .quiet()
            .success();
        if matches!(ready, Ok(true)) {
            return Ok(());
        }
        std::thread::sleep(pause);
    }
    println!("::error::the Ledger plan server did not start");
    bail!("the Ledger plan server did not start")
}

fn disk_usage() {
    let temp = std::env::var("RUNNER_TEMP").ok();
    df(temp.as_deref());
    if let Some(dir) = std::env::var_os("CARGO_TARGET_DIR") {
        let _ = sh::cmd("du").arg("-sh").arg(dir).echo().run();
    }
}

fn free_disk_linux(light: bool) -> Result<()> {
    let trees = if light { LINUX_LIGHT } else { LINUX_UNUSED };
    sudo().args(["rm", "-rf"]).args(trees).run()?;
    if !light {
        let pruned = sudo()
            .args(["docker", "image", "prune", "--all", "--force"])
            .success();
        if !matches!(pruned, Ok(true)) {
            println!("::warning::docker image prune failed");
        }
    }
    df(None);
    Ok(())
}

/// The swap file that [`RunnerStep::Swap`] adds.
pub const SWAP_FILE: &str = "/swapfile-xtask";

/// The commands that add a swap file of `gib` GiB at `path`.
pub fn swap_commands(path: &str, gib: u32) -> Vec<Vec<String>> {
    let size = format!("{gib}G");
    [
        vec!["fallocate", "-l", size.as_str(), path],
        vec!["chmod", "600", path],
        vec!["mkswap", path],
        vec!["swapon", path],
    ]
    .into_iter()
    .map(|cmd| cmd.into_iter().map(str::to_owned).collect())
    .collect()
}

/// Whether [`RunnerStep::Swap`] changes this host.
pub const fn swap_applies(linux: bool, hosted: bool, gib: u32) -> bool {
    linux && hosted && gib > 0
}

/// What [`RunnerStep::Swap`] sees of the host.
#[derive(Debug, Clone, Copy)]
pub struct SwapHost {
    /// Whether the host is Linux.
    pub linux: bool,
    /// Whether the runner is GitHub-hosted.
    pub hosted: bool,
    /// Whether [`SWAP_FILE`] exists already.
    pub exists: bool,
}

/// Adds the swap file on `host` through `run`, and returns the line to
/// print.
///
/// # Errors
///
/// Returns the first error from `run`.
pub fn add_swap_with(
    host: SwapHost,
    gib: u32,
    mut run: impl FnMut(Vec<String>) -> Result<()>,
) -> Result<String> {
    if !swap_applies(host.linux, host.hosted, gib) {
        return Ok("swap: not a GitHub-hosted Linux runner, nothing to do".to_owned());
    }
    if host.exists {
        return Ok(format!("swap: {SWAP_FILE} exists already"));
    }
    for cmd in swap_commands(SWAP_FILE, gib) {
        run(cmd)?;
    }
    Ok(format!("swap: added {gib} GiB at {SWAP_FILE}"))
}

/// Removes the swap file on `host` through `run`, and returns the line to
/// print. It returns `None` when [`RunnerStep::Swap`] added no file.
///
/// # Errors
///
/// Returns the first error from `run`. A file that `swapoff` cannot release
/// is not deleted.
pub fn remove_swap_with(
    host: SwapHost,
    mut run: impl FnMut(Vec<String>) -> Result<()>,
) -> Result<Option<String>> {
    if !(host.linux && host.hosted && host.exists) {
        return Ok(None);
    }
    for cmd in [["swapoff", SWAP_FILE].as_slice(), &["rm", "-f", SWAP_FILE]] {
        run(cmd.iter().map(|&arg| arg.to_owned()).collect())?;
    }
    Ok(Some(format!("swap: removed {SWAP_FILE}")))
}

/// The pages written to swap since boot, from the text of `/proc/vmstat`.
pub fn pages_swapped_out(vmstat: &str) -> Option<u64> {
    vmstat
        .lines()
        .find_map(|line| line.strip_prefix("pswpout "))
        .and_then(|pages| pages.trim().parse().ok())
}

fn swap_host() -> SwapHost {
    SwapHost {
        linux: cfg!(target_os = "linux"),
        hosted: std::env::var("RUNNER_ENVIRONMENT").is_ok_and(|v| v == "github-hosted"),
        exists: Path::new(SWAP_FILE).exists(),
    }
}

/// Removes the swap file as [`remove_swap_with`] does, and returns the lines
/// to print: the swap use from the `/proc/vmstat` text, then the result. The
/// build can go on with the file in place, so a failure is a warning.
pub fn swap_removal_report(
    host: SwapHost,
    vmstat: &str,
    run: impl FnMut(Vec<String>) -> Result<()>,
) -> Vec<String> {
    let removed = match remove_swap_with(host, run) {
        Ok(None) => return Vec::new(),
        Ok(Some(line)) => line,
        Err(err) => format!("::warning::could not remove {SWAP_FILE}: {err:#}"),
    };
    // A page is 4 KiB on the x86-64 runners.
    let used = pages_swapped_out(vmstat)
        .map(|pages| format!("swap: {} MiB written to swap so far", pages / 256));
    used.into_iter().chain([removed]).collect()
}

/// Gives the disk of the swap file back to the build.
fn remove_swap() {
    let vmstat = std::fs::read_to_string("/proc/vmstat").unwrap_or_default();
    for line in swap_removal_report(swap_host(), &vmstat, |cmd| sudo().args(cmd).run()) {
        println!("{line}");
    }
}

fn add_swap(gib: u32) -> Result<()> {
    println!(
        "{}",
        add_swap_with(swap_host(), gib, |cmd| sudo().args(cmd).run())?
    );
    let _ = sh::cmd("free").arg("-h").echo().run();
    Ok(())
}

/// Expands a leading `~` and `$RUNNER_TOOL_CACHE` in an entry of
/// [`MACOS_UNUSED`]. An entry whose variable is unset is skipped.
pub fn expand(entry: &str, home: Option<&Path>, tool_cache: Option<&Path>) -> Option<PathBuf> {
    if let Some(rest) = entry.strip_prefix("~/") {
        return home.map(|home| home.join(rest));
    }
    if entry == "$RUNNER_TOOL_CACHE" {
        return tool_cache.map(Path::to_path_buf);
    }
    Some(PathBuf::from(entry))
}

/// The `Xcode*.app` bundles in `apps` other than `selected`. A symlink is
/// skipped: it points at a bundle that the list holds already.
pub fn unselected_xcodes(apps: &Path, selected: Option<&Path>) -> Result<Vec<PathBuf>> {
    let mut doomed = Vec::new();
    for entry in std::fs::read_dir(apps).with_context(|| format!("reading {}", apps.display()))? {
        let path = entry?.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let app = path.extension().is_some_and(|ext| ext == "app");
        if !(name.starts_with("Xcode") && app) || path.is_symlink() {
            continue;
        }
        if path.canonicalize().ok().as_deref() == selected {
            continue;
        }
        doomed.push(path);
    }
    doomed.sort();
    Ok(doomed)
}

/// The entries of [`MACOS_UNUSED`] that resolve on this host.
pub fn macos_trees(home: Option<&Path>, tool_cache: Option<&Path>) -> Vec<PathBuf> {
    MACOS_UNUSED
        .iter()
        .filter_map(|e| expand(e, home, tool_cache))
        .collect()
}

/// Frees the macOS runner disk.
///
/// A cold build of every workspace test, and the restored cache, fill the
/// disk. The runner then stops answering with no log. The selected Xcode
/// stays, because ld-prime is in it.
fn free_disk_macos() -> Result<()> {
    df(Some("/"));
    if !matches!(
        sh::cmd("xcrun")
            .args(["simctl", "delete", "all"])
            .echo()
            .success(),
        Ok(true)
    ) {
        println!("::warning::xcrun simctl delete all failed");
    }
    let selected = sh::cmd("xcode-select")
        .arg("-p")
        .quiet()
        .output()
        .ok()
        .and_then(|developer| {
            Path::new(developer.trim())
                .join("../..")
                .canonicalize()
                .ok()
        });
    let mut doomed = unselected_xcodes(Path::new("/Applications"), selected.as_deref())?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let tool_cache = std::env::var_os("RUNNER_TOOL_CACHE").map(PathBuf::from);
    doomed.extend(macos_trees(home.as_deref(), tool_cache.as_deref()));
    // One `rm` per tree, side by side: each Xcode alone takes minutes.
    let children: Vec<_> = doomed
        .iter()
        .filter_map(|path| sudo().arg("rm").arg("-rf").arg(path).spawn().ok())
        .collect();
    for child in children {
        let _ = child.wait();
    }
    df(Some("/"));
    Ok(())
}

/// Runs one step of `cargo xtask nextest`.
///
/// # Errors
///
/// Returns an error when `RUNNER_TEMP` is unset or a build fails.
pub fn nextest(step: NextestStep) -> Result<ExitCode> {
    match step {
        NextestStep::Archive { trybuild } => archive(trybuild)?,
    }
    Ok(ExitCode::SUCCESS)
}

/// The `cargo` arguments that pack the tests into `file`. With
/// `only_integration`, the archive holds `integration_tests` alone.
pub fn archive_args(file: &Path, only_integration: bool) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = ["nextest", "archive", "--workspace"]
        .iter()
        .map(Into::into)
        .collect();
    if only_integration {
        args.extend(["--test", "integration_tests"].iter().map(Into::into));
    }
    args.push("--archive-file".into());
    args.push(file.into());
    args
}

fn archive(trybuild: bool) -> Result<()> {
    let temp = PathBuf::from(std::env::var_os("RUNNER_TEMP").context("RUNNER_TEMP is unset")?);
    let root = repo_root();
    if !cfg!(windows) {
        sh::cargo().args(INTEGRATION_ALONE).dir(root).echo().run()?;
        remove_swap();
    }
    let pack = |file: &str, only_integration: bool| -> Result<()> {
        let file = temp.join(file);
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        sh::cargo()
            .args(archive_args(&file, only_integration))
            .dir(root)
            .echo()
            .run()?;
        let size = std::fs::metadata(&file).map_or(0, |m| m.len());
        println!("{}: {} MiB", file.display(), size / (1024 * 1024));
        Ok(())
    };
    pack(WORKSPACE_ARCHIVE, false)?;
    if trybuild {
        pack(TRYBUILD_ARCHIVE, true)?;
    }
    if !cfg!(windows) {
        df(None);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_runner_steps_keep_their_workflow_names() {
        use clap::Parser;

        #[derive(Parser)]
        struct Cli {
            #[command(subcommand)]
            step: RunnerStep,
        }
        for name in ["free-disk", "pg-client-16", "disk-usage", "swap"] {
            assert!(
                Cli::try_parse_from(["runner", name]).is_ok(),
                "`cargo xtask runner {name}` must parse: a workflow calls it"
            );
        }
    }

    #[test]
    fn swap_makes_a_private_file_and_turns_it_on() {
        let cmds = swap_commands("/swapfile-test", 16);
        let joined: Vec<String> = cmds.iter().map(|c| c.join(" ")).collect();
        assert_eq!(
            joined,
            [
                "fallocate -l 16G /swapfile-test",
                "chmod 600 /swapfile-test",
                "mkswap /swapfile-test",
                "swapon /swapfile-test",
            ]
        );
    }

    #[test]
    fn swap_changes_only_a_github_hosted_linux_runner() {
        assert!(swap_applies(true, true, 16));
        assert!(
            !swap_applies(true, false, 16),
            "self-hosted keeps its setup"
        );
        assert!(!swap_applies(false, true, 16), "not Linux");
        assert!(!swap_applies(true, true, 0), "a zero size adds nothing");
    }

    fn fake_host(linux: bool, hosted: bool, exists: bool) -> SwapHost {
        SwapHost {
            linux,
            hosted,
            exists,
        }
    }

    #[test]
    fn swap_runs_its_commands_on_a_hosted_linux_runner() {
        let mut ran = Vec::new();
        let line = add_swap_with(fake_host(true, true, false), 8, |cmd| {
            ran.push(cmd.join(" "));
            Ok(())
        })
        .expect("adds swap");
        assert_eq!(line, format!("swap: added 8 GiB at {SWAP_FILE}"));
        assert_eq!(
            ran,
            swap_commands(SWAP_FILE, 8)
                .iter()
                .map(|c| c.join(" "))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn swap_runs_nothing_where_it_does_not_apply_or_exists() {
        let refuse = |_: Vec<String>| -> Result<()> { panic!("no command may run") };
        let line = add_swap_with(fake_host(true, false, false), 16, refuse).expect("skips");
        assert!(line.contains("nothing to do"), "{line}");
        let line = add_swap_with(fake_host(true, true, true), 16, refuse).expect("skips");
        assert!(line.contains("exists already"), "{line}");
    }

    #[test]
    fn swap_stops_at_the_first_failed_command() {
        let mut ran = 0;
        let err = add_swap_with(fake_host(true, true, false), 16, |_| {
            ran += 1;
            bail!("fallocate failed")
        })
        .expect_err("a failed command fails the step");
        assert_eq!(ran, 1);
        assert!(err.to_string().contains("fallocate failed"));
    }

    #[test]
    fn swap_removal_turns_the_file_off_and_deletes_it() {
        let mut ran = Vec::new();
        let line = remove_swap_with(fake_host(true, true, true), |cmd| {
            ran.push(cmd.join(" "));
            Ok(())
        })
        .expect("removes swap");
        assert_eq!(line, Some(format!("swap: removed {SWAP_FILE}")));
        assert_eq!(
            ran,
            [format!("swapoff {SWAP_FILE}"), format!("rm -f {SWAP_FILE}")]
        );
    }

    #[test]
    fn swap_removal_runs_nothing_without_the_file_or_off_a_hosted_runner() {
        let refuse = |_: Vec<String>| -> Result<()> { panic!("no command may run") };
        for host in [
            fake_host(true, true, false),
            fake_host(true, false, true),
            fake_host(false, true, true),
        ] {
            assert_eq!(remove_swap_with(host, refuse).expect("skips"), None);
        }
    }

    #[test]
    fn swap_removal_keeps_the_file_when_swapoff_fails() {
        let mut ran = 0;
        remove_swap_with(fake_host(true, true, true), |_| {
            ran += 1;
            bail!("swapoff failed")
        })
        .expect_err("reports the failure");
        assert_eq!(ran, 1, "a file in use is not deleted");
    }

    #[test]
    fn swap_removal_reports_the_use_and_the_result() {
        let vmstat = "pswpout 512\n";
        let ok = |_: Vec<String>| -> Result<()> { Ok(()) };
        assert_eq!(
            swap_removal_report(fake_host(true, true, true), vmstat, ok),
            [
                "swap: 2 MiB written to swap so far".to_owned(),
                format!("swap: removed {SWAP_FILE}"),
            ]
        );
        assert!(swap_removal_report(fake_host(true, true, false), vmstat, ok).is_empty());
    }

    #[test]
    fn swap_removal_failure_is_a_warning() {
        let lines = swap_removal_report(fake_host(true, true, true), "", |_| bail!("busy"));
        assert_eq!(
            lines,
            [format!("::warning::could not remove {SWAP_FILE}: busy")]
        );
    }

    #[test]
    fn swap_host_reads_this_host() {
        let host = swap_host();
        assert_eq!(host.linux, cfg!(target_os = "linux"));
        assert_eq!(host.exists, Path::new(SWAP_FILE).exists());
    }

    #[test]
    fn swapped_out_pages_come_from_vmstat() {
        let vmstat = "pswpin 7\npswpout 512\nzswpout 9\n";
        assert_eq!(pages_swapped_out(vmstat), Some(512));
        assert_eq!(pages_swapped_out("pswpin 7\n"), None);
    }

    #[test]
    fn swap_defaults_to_16_gib() {
        use clap::Parser;

        #[derive(Parser)]
        struct Cli {
            #[command(subcommand)]
            step: RunnerStep,
        }
        let cli = Cli::try_parse_from(["runner", "swap"]).expect("parses");
        assert!(matches!(cli.step, RunnerStep::Swap { gib: 16 }));
        let cli = Cli::try_parse_from(["runner", "swap", "--gib", "8"]).expect("parses");
        assert!(matches!(cli.step, RunnerStep::Swap { gib: 8 }));
    }

    fn pg_host(dir: &Path, with_restore: bool, hosted: bool) -> PgHost {
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).expect("bin dir");
        if with_restore {
            std::fs::write(bin.join("pg_restore"), "").expect("fake pg_restore");
        }
        PgHost {
            bin,
            github_path: Some(dir.join("github_path")),
            hosted,
        }
    }

    #[test]
    fn a_present_client_16_goes_on_the_path_without_an_install() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        let host = pg_host(dir.path(), true, true);
        ensure_client_16(
            &host,
            || panic!("no probe when client 16 exists"),
            || panic!("no install when client 16 exists"),
        )
        .expect("ok");
        let written = std::fs::read_to_string(dir.path().join("github_path")).expect("path file");
        assert_eq!(written.trim(), host.bin.display().to_string());
        assert_eq!(
            pg_tool(&host.bin, "pg_restore"),
            host.bin.join("pg_restore")
        );
        assert_eq!(pg_tool(&host.bin, "pg_dump"), PathBuf::from("pg_dump"));
    }

    #[test]
    fn an_old_enough_client_needs_no_install_and_no_path() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        let host = pg_host(dir.path(), false, true);
        ensure_client_16(&host, || Some(16), || panic!("16 restores everywhere")).expect("ok");
        assert!(!dir.path().join("github_path").exists());
    }

    #[test]
    fn on_path_finds_a_file_in_a_path_directory() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        std::fs::write(dir.path().join("ssh"), "").expect("write");
        let path = std::env::join_paths([Path::new("/no/such/dir"), dir.path()]).expect("join");
        assert!(on_path(Some(&path), "ssh"));
        assert!(!on_path(Some(&path), "scp"));
        assert!(!on_path(None, "ssh"));
    }

    #[cfg(unix)]
    #[test]
    fn client_tools_print_each_version_and_fail_on_a_broken_tool() {
        use crate::journey::fixture::script;
        let dir = smop::fs::temp_dir().expect("temp dir");
        for tool in ["pg_dump", "pg_restore", "ssh"] {
            script(&dir.path().join(tool), "echo \"$0 $1\"");
        }
        client_tools_with(true, |_| true, dir.path()).expect("every tool runs");
        client_tools_with(false, |_| true, dir.path()).expect("ssh runs");
        script(&dir.path().join("pg_restore"), "exit 1");
        assert!(client_tools_with(true, |_| true, dir.path()).is_err());
        client_tools_with(false, |_| true, dir.path()).expect("no postgres tools");
        let calls = dir.path().join("calls");
        script(
            &dir.path().join("sudo"),
            &format!("echo \"$@\" >> '{}'", calls.display()),
        );
        client_tools_with(false, |tool| tool != "scp", dir.path()).expect("installs");
        assert_eq!(
            std::fs::read_to_string(&calls).expect("calls"),
            "apt-get update\napt-get install -y openssh-client\n"
        );
        script(&dir.path().join("sudo"), "exit 100");
        assert!(client_tools_with(false, |_| false, dir.path()).is_err());
        assert!(has_tool("sh"));
        assert!(!has_tool("no-such-tool-for-xtask"));
    }

    #[cfg(unix)]
    #[test]
    fn the_plan_server_waits_for_pg_isready() {
        use crate::journey::fixture::script;
        let dir = smop::fs::temp_dir().expect("temp dir");
        let docker = dir.path().join("docker");
        let calls = dir.path().join("calls");
        script(
            &docker,
            &format!(
                "echo \"$@\" >> '{}'; [ \"$1\" = run ] && exit 0; [ -f '{}' ] && exit 0; touch '{}'; exit 1",
                calls.display(),
                dir.path().join("ready").display(),
                dir.path().join("ready").display()
            ),
        );
        let docker = docker.display().to_string();
        ledger_plan_server_with(&docker, 3, std::time::Duration::ZERO)
            .expect("ready on the second poll");
        let log = std::fs::read_to_string(&calls).expect("calls");
        assert!(
            log.starts_with("run -d --name ledger-plan -p 15432:5432"),
            "{log}"
        );
        assert_eq!(
            log.matches("exec ledger-plan pg_isready").count(),
            2,
            "{log}"
        );
        std::fs::remove_file(dir.path().join("ready")).expect("rm");
        let error = ledger_plan_server_with(&docker, 1, std::time::Duration::ZERO)
            .expect_err("never ready");
        assert!(error.to_string().contains("did not start"), "{error}");
        assert!(ledger_plan_server_with("/no/such/docker", 1, std::time::Duration::ZERO).is_err());
    }

    #[test]
    fn missing_packages_name_each_package_with_a_missing_tool() {
        let all = |_: &str| true;
        assert!(missing_packages(true, all).is_empty());
        let none = |_: &str| false;
        assert_eq!(
            missing_packages(true, none),
            ["postgresql-client", "openssh-client"]
        );
        assert_eq!(missing_packages(false, none), ["openssh-client"]);
        let no_restore = |tool: &str| tool != "pg_restore";
        assert_eq!(missing_packages(true, no_restore), ["postgresql-client"]);
        assert!(missing_packages(false, no_restore).is_empty());
    }

    #[test]
    fn a_failed_install_fails_a_hosted_runner_only() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        let hosted = pg_host(dir.path(), false, true);
        let err = ensure_client_16(&hosted, || Some(18), || false).expect_err("hosted fails");
        assert!(err.to_string().contains("pg_restore 18"), "{err}");
        let own = pg_host(dir.path(), false, false);
        ensure_client_16(&own, || None, || false).expect("self-hosted warns");
        assert_eq!(
            install_failure(None),
            "could not install postgresql-client-16; the tests use pg_restore (none)"
        );
    }

    #[test]
    fn an_install_puts_the_new_client_on_the_path() {
        let dir = smop::fs::temp_dir().expect("temp dir");
        let host = pg_host(dir.path(), false, true);
        let bin = host.bin.clone();
        ensure_client_16(
            &host,
            || Some(18),
            || std::fs::write(bin.join("pg_restore"), "").is_ok(),
        )
        .expect("ok");
        assert!(dir.path().join("github_path").is_file());
    }

    #[test]
    fn the_pg_major_is_the_first_number() {
        assert_eq!(pg_major("pg_restore (PostgreSQL) 18.1"), Some(18));
        assert_eq!(
            pg_major("pg_restore (PostgreSQL) 16.9 (Ubuntu 16.9-1)"),
            Some(16)
        );
        assert_eq!(pg_major("no version here"), None);
    }

    #[test]
    fn client_16_is_needed_when_the_client_is_newer_or_absent() {
        assert!(needs_client_16(None));
        assert!(needs_client_16(Some(18)));
        assert!(!needs_client_16(Some(16)));
        assert!(!needs_client_16(Some(14)));
    }

    #[test]
    fn a_macos_entry_expands_home_and_the_tool_cache() {
        let home = Path::new("/Users/runner");
        let cache = Path::new("/Users/runner/hostedtoolcache");
        assert_eq!(
            expand("~/.dotnet", Some(home), Some(cache)),
            Some(PathBuf::from("/Users/runner/.dotnet"))
        );
        assert_eq!(
            expand("$RUNNER_TOOL_CACHE", Some(home), Some(cache)),
            Some(cache.to_path_buf())
        );
        assert_eq!(expand("$RUNNER_TOOL_CACHE", Some(home), None), None);
        assert_eq!(expand("~/x", None, None), None);
        assert_eq!(
            expand("/usr/local/share/dotnet", None, None),
            Some(PathBuf::from("/usr/local/share/dotnet"))
        );
    }

    #[test]
    fn the_light_list_keeps_the_tool_cache() {
        assert!(!LINUX_LIGHT.contains(&"/opt/hostedtoolcache"));
        assert!(LINUX_UNUSED.contains(&"/opt/hostedtoolcache"));
        assert!(LINUX_LIGHT.iter().all(|p| p.starts_with('/')));
    }

    #[test]
    fn only_the_unselected_xcode_bundles_go() {
        let apps = smop::fs::temp_dir().unwrap();
        for name in ["Xcode_15.app", "Xcode_16.app", "Safari.app", "Xcode-notes"] {
            std::fs::create_dir(apps.path().join(name)).unwrap();
        }
        let selected = apps.path().join("Xcode_16.app").canonicalize().unwrap();
        let doomed = unselected_xcodes(apps.path(), Some(&selected)).unwrap();
        assert_eq!(doomed, [apps.path().join("Xcode_15.app")]);
        let all = unselected_xcodes(apps.path(), None).unwrap();
        assert_eq!(all.len(), 2);
        assert!(unselected_xcodes(&apps.path().join("missing"), None).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_xcode_is_not_removed_twice() {
        let apps = smop::fs::temp_dir().unwrap();
        std::fs::create_dir(apps.path().join("Xcode_16.app")).unwrap();
        std::os::unix::fs::symlink(
            apps.path().join("Xcode_16.app"),
            apps.path().join("Xcode.app"),
        )
        .unwrap();
        let doomed = unselected_xcodes(apps.path(), None).unwrap();
        assert_eq!(doomed, [apps.path().join("Xcode_16.app")]);
    }

    #[test]
    fn the_macos_trees_skip_an_unset_variable() {
        let home = Path::new("/Users/runner");
        let all = macos_trees(Some(home), Some(Path::new("/cache")));
        assert_eq!(all.len(), MACOS_UNUSED.len());
        assert!(all.contains(&PathBuf::from("/Users/runner/.dotnet")));
        let none = macos_trees(None, None);
        // Only the fixed paths stay. `is_absolute` would fail on Windows.
        assert!(none.iter().all(|p| p.starts_with("/")));
        assert_eq!(none.len(), MACOS_UNUSED.len() - 4);
    }

    #[test]
    fn the_trybuild_archive_holds_integration_tests_alone() {
        let file = Path::new("/tmp/a.tar.zst");
        let all = archive_args(file, false);
        assert_eq!(
            all,
            [
                "nextest",
                "archive",
                "--workspace",
                "--archive-file",
                "/tmp/a.tar.zst"
            ]
            .map(std::ffi::OsString::from)
        );
        let one = archive_args(file, true);
        assert_eq!(&one[3..5], ["--test", "integration_tests"]);
        assert_eq!(
            one.last().map(std::ffi::OsString::as_os_str),
            Some(file.as_os_str())
        );
    }

    #[test]
    fn the_archives_sit_in_their_own_directories() {
        assert!(WORKSPACE_ARCHIVE.starts_with("nextest-archive/"));
        assert!(TRYBUILD_ARCHIVE.starts_with("trybuild-archive/"));
    }
}
