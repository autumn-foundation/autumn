//! `cargo xtask release package`: pack one CLI archive of
//! `cli-release.yml`, with its checksum.
//!
//! Linux and macOS get `autumn-<target>.tar.gz`. Windows gets
//! `autumn-<target>.zip`, packed with `PowerShell`, because Git Bash on
//! `windows-latest` has no `zip` (#2005). Each archive gets a checksum file
//! in the `sha256sum` format, `<hash>  <file>`, so one `sha256sum -c` checks
//! every asset.
//!
//! The asset names hold no version, so the `releases/latest/download/` URLs
//! of `scripts/install.sh` stay stable.
//!
//! `release.yml` keeps its steps in YAML. It is a `workflow_run` job with
//! `contents: write`, and it checks out no code by design.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use smop::sh;

use crate::repo_root;

/// Each step of `cargo xtask release`.
#[derive(Debug, Subcommand)]
pub enum ReleaseStep {
    /// Pack the built `autumn` of `target` and the license texts, then
    /// write the checksum file.
    Package {
        /// The Rust target triple of the build.
        #[arg(long)]
        target: String,
        /// The checkout that holds the build, when it is not this one. A
        /// rebuild of an older tag runs this tool from a second checkout.
        #[arg(long)]
        root: Option<PathBuf>,
    },
}

/// The license texts that each archive ships when they exist.
pub const LICENSES: [&str; 2] = ["LICENSE-MIT", "LICENSE-APACHE"];

/// Runs one step of `cargo xtask release`.
pub fn release(step: ReleaseStep) -> Result<ExitCode> {
    match step {
        ReleaseStep::Package { target, root } => {
            let root = match root {
                Some(root) => std::path::absolute(root)?,
                None => repo_root().to_path_buf(),
            };
            package(&root, &target)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Whether `target` packs as a `.zip`.
pub fn is_windows_target(target: &str) -> bool {
    target.contains("windows")
}

/// The asset name of `target`.
pub fn asset_name(target: &str) -> String {
    let ext = if is_windows_target(target) {
        "zip"
    } else {
        "tar.gz"
    };
    format!("autumn-{target}.{ext}")
}

/// The path of the built binary of `target`, relative to the root.
pub fn binary_path(target: &str) -> PathBuf {
    let exe = if is_windows_target(target) {
        "autumn.exe"
    } else {
        "autumn"
    };
    Path::new("target").join(target).join("release").join(exe)
}

/// The checksum line of `asset` in the `sha256sum` format.
pub fn checksum_line(hash: &str, asset: &str) -> Result<String> {
    let hash = hash.trim().to_ascii_lowercase();
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("not a SHA-256 hash for {asset}: {hash:?}");
    }
    Ok(format!("{hash}  {asset}\n"))
}

fn package(root: &Path, target: &str) -> Result<()> {
    let asset = asset_name(target);
    let staging = smop::fs::temp_dir()?;
    let binary = root.join(binary_path(target));
    let name = binary.file_name().context("the binary has a file name")?;
    std::fs::copy(&binary, staging.path().join(name))
        .with_context(|| format!("copying {}", binary.display()))?;
    for license in LICENSES {
        let path = root.join(license);
        if path.is_file() {
            std::fs::copy(&path, staging.path().join(license))
                .with_context(|| format!("copying {license}"))?;
        }
    }
    let out = root.join(&asset);
    if is_windows_target(target) {
        let script = format!(
            "Compress-Archive -Path (Join-Path '{}' '*') -DestinationPath '{}' -Force",
            staging.path().display(),
            out.display()
        );
        sh::cmd("pwsh")
            .args(["-NoProfile", "-Command", &script])
            .echo()
            .run()?;
    } else {
        sh::cmd("tar")
            .arg("-C")
            .arg(staging.path())
            .arg("-czf")
            .arg(&out)
            .arg(".")
            .echo()
            .run()?;
    }
    let line = checksum_line(&sha256(&out)?, &asset)?;
    std::fs::write(root.join(format!("{asset}.sha256")), &line)?;
    println!("--- checksum ---");
    print!("{line}");
    Ok(())
}

/// The SHA-256 of `file`, from the tool that the runner has.
///
/// macOS has `shasum` and no `sha256sum`. A probe that cannot spawn
/// `sha256sum` counts as a miss, so the `shasum` branch runs.
fn sha256(file: &Path) -> Result<String> {
    let output = if cfg!(windows) {
        let script = format!(
            "(Get-FileHash -Algorithm SHA256 -LiteralPath '{}').Hash",
            file.display()
        );
        sh::cmd("pwsh")
            .args(["-NoProfile", "-Command", &script])
            .output()?
    } else if sh::cmd("sha256sum")
        .arg("--version")
        .quiet()
        .success()
        .unwrap_or(false)
    {
        sh::cmd("sha256sum").arg(file).output()?
    } else {
        sh::cmd("shasum").args(["-a", "256"]).arg(file).output()?
    };
    output
        .split_whitespace()
        .next()
        .map(ToOwned::to_owned)
        .context("the hash tool printed nothing")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_packs_a_zip_and_the_rest_a_tarball() {
        assert_eq!(
            asset_name("x86_64-pc-windows-msvc"),
            "autumn-x86_64-pc-windows-msvc.zip"
        );
        assert_eq!(
            asset_name("aarch64-unknown-linux-musl"),
            "autumn-aarch64-unknown-linux-musl.tar.gz"
        );
        assert_eq!(
            binary_path("x86_64-pc-windows-msvc"),
            Path::new("target/x86_64-pc-windows-msvc/release/autumn.exe")
        );
        assert_eq!(
            binary_path("x86_64-apple-darwin"),
            Path::new("target/x86_64-apple-darwin/release/autumn")
        );
    }

    /// Packs a fake build in a temporary checkout, as the release step does,
    /// then checks the archive against its checksum file.
    #[cfg(unix)]
    #[test]
    fn package_writes_a_tarball_and_a_checksum_that_verifies() {
        let root = smop::fs::temp_dir().unwrap();
        let target = "x86_64-unknown-linux-musl";
        let bin = root.path().join(binary_path(target));
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        std::fs::write(&bin, b"binary").unwrap();
        std::fs::write(root.path().join("LICENSE-MIT"), b"mit").unwrap();
        release(ReleaseStep::Package {
            target: target.to_owned(),
            root: Some(root.path().to_path_buf()),
        })
        .unwrap();
        let asset = asset_name(target);
        let listing = sh::cmd("tar")
            .arg("-tzf")
            .arg(root.path().join(&asset))
            .quiet()
            .output()
            .unwrap();
        assert!(listing.contains("./autumn"), "{listing}");
        assert!(listing.contains("./LICENSE-MIT"), "{listing}");
        assert!(!listing.contains("LICENSE-APACHE"), "{listing}");
        let sums = std::fs::read_to_string(root.path().join(format!("{asset}.sha256"))).unwrap();
        assert!(sums.ends_with(&format!("  {asset}\n")), "{sums}");
        let hash = sha256(&root.path().join(&asset)).unwrap();
        assert!(sums.starts_with(&hash), "{sums} vs {hash}");
    }

    #[test]
    fn package_fails_without_the_built_binary() {
        let root = smop::fs::temp_dir().unwrap();
        let err = release(ReleaseStep::Package {
            target: "x86_64-apple-darwin".to_owned(),
            root: Some(root.path().to_path_buf()),
        })
        .unwrap_err();
        assert!(format!("{err:#}").contains("copying"), "{err:#}");
    }

    #[test]
    fn the_checksum_line_has_the_sha256sum_format() {
        let hash = "AB".repeat(32);
        assert_eq!(
            checksum_line(&hash, "autumn-x.zip").unwrap(),
            format!("{}  autumn-x.zip\n", "ab".repeat(32))
        );
        assert!(checksum_line("abc", "autumn-x.zip").is_err());
        assert!(checksum_line(&"zz".repeat(32), "autumn-x.zip").is_err());
    }
}
