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
    }
    Ok(ExitCode::SUCCESS)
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
    let mut doomed: Vec<PathBuf> = Vec::new();
    for entry in std::fs::read_dir("/Applications").context("reading /Applications")? {
        let path = entry?.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let app = path.extension().is_some_and(|ext| ext == "app");
        if !(name.starts_with("Xcode") && app) || path.is_symlink() {
            continue;
        }
        if path.canonicalize().ok() == selected {
            continue;
        }
        doomed.push(path);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let tool_cache = std::env::var_os("RUNNER_TOOL_CACHE").map(PathBuf::from);
    doomed.extend(
        MACOS_UNUSED
            .iter()
            .filter_map(|e| expand(e, home.as_deref(), tool_cache.as_deref())),
    );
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

fn archive(trybuild: bool) -> Result<()> {
    let temp = PathBuf::from(std::env::var_os("RUNNER_TEMP").context("RUNNER_TEMP is unset")?);
    let root = repo_root();
    if !cfg!(windows) {
        sh::cargo().args(INTEGRATION_ALONE).dir(root).echo().run()?;
    }
    let pack = |file: &str, only_integration: bool| -> Result<()> {
        let file = temp.join(file);
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        sh::cargo()
            .args(["nextest", "archive", "--workspace"])
            .args(
                only_integration
                    .then_some(["--test", "integration_tests"])
                    .into_iter()
                    .flatten(),
            )
            .arg("--archive-file")
            .arg(&file)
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
    fn the_archives_sit_in_their_own_directories() {
        assert!(WORKSPACE_ARCHIVE.starts_with("nextest-archive/"));
        assert!(TRYBUILD_ARCHIVE.starts_with("trybuild-archive/"));
    }
}
