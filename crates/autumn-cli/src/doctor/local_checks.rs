//! Config file, version, port, toolchain, Tailwind and Postgres tool checks.

use std::collections::{HashMap, HashSet};

use super::types::{CheckResult, CheckStatus};

// ─── Check implementations ────────────────────────────────────────────────────

/// Recursively validates TOML content against the derived schema.
/// Returns a list of errors: (`dotted_path`, `option_suggestion`)
pub fn validate_toml_content(
    content: &str,
    schema: &HashMap<String, HashSet<String>>,
) -> Vec<(String, Option<String>)> {
    autumn_web::config::AutumnConfig::validate_toml(content, schema)
}

pub(super) fn find_all_profile_files() -> Vec<(String, std::path::PathBuf)> {
    let mut files = Vec::new();
    if let Ok(entries) = std::fs::read_dir(".") {
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if let Some(filename) = path.file_name().and_then(|n| n.to_str()) {
                let is_profile = path.is_file()
                    && filename.starts_with("autumn-")
                    && std::path::Path::new(filename)
                        .extension()
                        .is_some_and(|ext| ext.eq_ignore_ascii_case("toml"));
                if is_profile {
                    let profile =
                        filename["autumn-".len()..filename.len() - ".toml".len()].to_string();
                    files.push((profile, path));
                }
            }
        }
    }
    files
}

/// Check that `autumn.toml` content parses cleanly (pure, injectable for tests).
pub fn check_toml_content(content: &str) -> CheckResult {
    if let Err(e) = toml::from_str::<toml::Table>(content) {
        CheckResult {
            name: "autumn_toml",
            status: CheckStatus::Fail,
            detail: Some(e.to_string()),
            hint: Some("Fix the syntax error in autumn.toml"),
        }
    } else {
        let schema = autumn_web::config::AutumnConfig::get_schema_keys();
        let mut errors = Vec::new();

        let base_errors = validate_toml_content(content, &schema);
        for (path, sug) in base_errors {
            errors.push(format!(
                "autumn.toml: unknown key \"{path}\"{}",
                sug.map(|s| format!(" — did you mean \"{s}\"?"))
                    .unwrap_or_default()
            ));
        }

        let profile_files = find_all_profile_files();
        for (_, path) in profile_files {
            if let Ok(file_content) = std::fs::read_to_string(&path) {
                let profile_errors = validate_toml_content(&file_content, &schema);
                let filename = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("profile config");
                for (path, sug) in profile_errors {
                    errors.push(format!(
                        "{filename}: unknown key \"{path}\"{}",
                        sug.map(|s| format!(" — did you mean \"{s}\"?"))
                            .unwrap_or_default()
                    ));
                }
            }
        }

        if errors.is_empty() {
            CheckResult {
                name: "autumn_toml",
                status: CheckStatus::Pass,
                detail: Some("autumn.toml and profile configurations are valid".into()),
                hint: None,
            }
        } else {
            CheckResult {
                name: "autumn_toml",
                status: CheckStatus::Warn,
                detail: Some(errors.join(", ")),
                hint: Some("Remove or rename unrecognised keys in configuration files"),
            }
        }
    }
}

/// Compare CLI version against the project's `autumn-web` version (pure, injectable for tests).
///
/// For semver < 1.0 (`0.MINOR.PATCH`), a minor-version mismatch is treated as
/// a breaking incompatibility (Fail); a patch-only mismatch is a warning.
pub fn check_version_compat(cli_version: &str, web_version: &str) -> CheckResult {
    let parse = |v: &str| -> Option<(u64, u64, u64)> {
        let v = v.trim().trim_start_matches(['=', '^', '~', ' ']);
        let parts: Vec<&str> = v.split('.').collect();
        if parts.len() < 2 {
            return None;
        }
        let major: u64 = parts[0].parse().ok()?;
        let minor: u64 = parts[1].parse().ok()?;
        let patch: u64 = if parts.len() >= 3 {
            parts[2]
                .split(|c: char| !c.is_ascii_digit())
                .next()
                .unwrap_or("0")
                .parse()
                .unwrap_or(0)
        } else {
            0
        };
        Some((major, minor, patch))
    };

    let Some(cli) = parse(cli_version) else {
        return CheckResult {
            name: "version_compat",
            status: CheckStatus::Warn,
            detail: Some(format!("cannot parse CLI version: {cli_version}")),
            hint: Some("Reinstall autumn-cli"),
        };
    };
    let Some(web) = parse(web_version) else {
        return CheckResult {
            name: "version_compat",
            status: CheckStatus::Warn,
            detail: Some(format!("cannot parse autumn-web version: {web_version}")),
            hint: Some("Check autumn-web version in Cargo.toml"),
        };
    };

    if cli.0 != web.0 || cli.1 != web.1 {
        CheckResult {
            name: "version_compat",
            status: CheckStatus::Fail,
            detail: Some(format!(
                "autumn-cli {cli_version} is incompatible with autumn-web {web_version}"
            )),
            hint: Some(
                "Run `cargo install --path autumn-cli` to match your project's autumn-web version",
            ),
        }
    } else if cli.2 != web.2 {
        CheckResult {
            name: "version_compat",
            status: CheckStatus::Warn,
            detail: Some(format!(
                "autumn-cli {cli_version} vs autumn-web {web_version} (patch skew)"
            )),
            hint: Some("Consider updating either the CLI or your project's autumn-web dependency"),
        }
    } else {
        CheckResult {
            name: "version_compat",
            status: CheckStatus::Pass,
            detail: Some(format!(
                "autumn-cli {cli_version} matches autumn-web {web_version}"
            )),
            hint: None,
        }
    }
}

/// Check whether a port is bindable using an injectable binding function.
pub fn check_port_bindable_impl(port: u16, try_bind: impl Fn(u16) -> bool) -> CheckResult {
    if try_bind(port) {
        CheckResult {
            name: "port_bindable",
            status: CheckStatus::Pass,
            detail: Some(format!("port {port} is available")),
            hint: None,
        }
    } else {
        CheckResult {
            name: "port_bindable",
            status: CheckStatus::Fail,
            detail: Some(format!("port {port} is already in use")),
            hint: Some("Kill the process using that port, or change server.port in autumn.toml"),
        }
    }
}

/// Compare version strings for the Rust toolchain check (pure, injectable for tests).
pub fn check_rust_toolchain_impl(current_output: &str, required: &str) -> CheckResult {
    let parse_ver = |s: &str| -> Option<(u64, u64, u64)> {
        let s = s.trim();
        let s = s
            .strip_prefix("rustc ")
            .map_or(s, |rest| rest.split_whitespace().next().unwrap_or(rest));
        let parts: Vec<&str> = s.split('.').collect();
        if parts.len() < 3 {
            return None;
        }
        let major: u64 = parts[0].parse().ok()?;
        let minor: u64 = parts[1].parse().ok()?;
        let patch: u64 = parts[2]
            .split(|c: char| !c.is_ascii_digit())
            .next()
            .unwrap_or("0")
            .parse()
            .unwrap_or(0);
        Some((major, minor, patch))
    };

    let Some(cur) = parse_ver(current_output) else {
        return CheckResult {
            name: "rust_toolchain",
            status: CheckStatus::Warn,
            detail: Some(format!("cannot parse rustc version: {current_output}")),
            hint: Some("Run `rustup update` to ensure a known Rust version"),
        };
    };
    let Some(req) = parse_ver(required) else {
        return CheckResult {
            name: "rust_toolchain",
            status: CheckStatus::Warn,
            detail: Some(format!("cannot parse MSRV: {required}")),
            hint: None,
        };
    };

    if cur >= req {
        CheckResult {
            name: "rust_toolchain",
            status: CheckStatus::Pass,
            detail: Some(format!(
                "rustc {}.{}.{} ≥ MSRV {}.{}.{}",
                cur.0, cur.1, cur.2, req.0, req.1, req.2
            )),
            hint: None,
        }
    } else {
        CheckResult {
            name: "rust_toolchain",
            status: CheckStatus::Fail,
            detail: Some(format!(
                "rustc {}.{}.{} < MSRV {}.{}.{}",
                cur.0, cur.1, cur.2, req.0, req.1, req.2
            )),
            hint: Some("Run `rustup update stable` to upgrade your Rust toolchain"),
        }
    }
}

// ─── IO-dependent checks ──────────────────────────────────────────────────────

pub(super) fn check_rust_toolchain(msrv: &str) -> CheckResult {
    // `rustc` is rustup's shim and doctor runs checks concurrently. A pinned toolchain this machine
    // lacks must error rather than install: concurrent installs leave it half-installed.
    let mut rustc = std::process::Command::new("rustc");
    rustc.arg("--version");
    crate::deps::no_toolchain_installs(&mut rustc);
    match rustc.output() {
        Ok(out) if out.status.success() => {
            let ver = String::from_utf8_lossy(&out.stdout).into_owned();
            check_rust_toolchain_impl(ver.trim(), msrv)
        }
        Ok(out) => rust_toolchain_failure(&String::from_utf8_lossy(&out.stderr)),
        Err(_) => CheckResult {
            name: "rust_toolchain",
            status: CheckStatus::Fail,
            detail: Some("`rustc --version` failed".into()),
            hint: Some("Install Rust via https://rustup.rs/"),
        },
    }
}

/// The `rust_toolchain` result when `rustc --version` exits non-zero.
///
/// Rust can be installed while the project's pinned toolchain is not: rustup
/// then says "toolchain '…' is not installed". That needs `rustup toolchain
/// install`, not a fresh Rust install.
pub(super) fn rust_toolchain_failure(stderr: &str) -> CheckResult {
    let reason = stderr.lines().map(str::trim).find(|line| !line.is_empty());
    CheckResult {
        name: "rust_toolchain",
        status: CheckStatus::Fail,
        detail: Some(reason.map_or_else(
            || "`rustc --version` failed".to_owned(),
            |reason| format!("`rustc --version` failed: {reason}"),
        )),
        hint: Some(if stderr.contains("is not installed") {
            "Run `rustup toolchain install` in this project to install its pinned toolchain"
        } else {
            "Install Rust via https://rustup.rs/"
        }),
    }
}

pub(super) fn check_port_bindable(port: u16) -> CheckResult {
    check_port_bindable_impl(port, |p| {
        std::net::TcpListener::bind(("127.0.0.1", p)).is_ok()
    })
}

/// Check whether the Tailwind binary is present and executable without launching it.
pub fn check_tailwind_binary_at(path: &std::path::Path) -> CheckResult {
    check_tailwind_binary_at_with_executable_probe(path, tailwind_file_is_executable)
}

pub(super) fn check_tailwind_binary_at_with_executable_probe(
    path: &std::path::Path,
    executable_probe: impl Fn(&std::path::Path, &std::fs::Metadata) -> bool,
) -> CheckResult {
    let symlink_metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return CheckResult {
                name: "tailwind_binary",
                status: CheckStatus::Fail,
                detail: Some(format!("{} not found", path.display())),
                hint: Some("Run `autumn setup` to download the Tailwind CSS binary"),
            };
        }
        Err(e) => {
            return CheckResult {
                name: "tailwind_binary",
                status: CheckStatus::Fail,
                detail: Some(format!("cannot inspect {}: {e}", path.display())),
                hint: Some("Run `autumn setup --force` to re-download the Tailwind CSS binary"),
            };
        }
    };

    let metadata = match path.metadata() {
        Ok(metadata) => metadata,
        Err(_) if symlink_metadata.file_type().is_symlink() => {
            return CheckResult {
                name: "tailwind_binary",
                status: CheckStatus::Fail,
                detail: Some(format!("{} is a broken symlink", path.display())),
                hint: Some("Run `autumn setup --force` to re-download the Tailwind CSS binary"),
            };
        }
        Err(e) => {
            return CheckResult {
                name: "tailwind_binary",
                status: CheckStatus::Fail,
                detail: Some(format!("cannot inspect {}: {e}", path.display())),
                hint: Some("Run `autumn setup --force` to re-download the Tailwind CSS binary"),
            };
        }
    };

    if !metadata.is_file() {
        let kind = if metadata.is_dir() {
            "directory"
        } else {
            "non-file filesystem entry"
        };
        return CheckResult {
            name: "tailwind_binary",
            status: CheckStatus::Fail,
            detail: Some(format!("{} is a {kind}, not a file", path.display())),
            hint: Some("Run `autumn setup --force` to re-download the Tailwind CSS binary"),
        };
    }

    if !executable_probe(path, &metadata) {
        return CheckResult {
            name: "tailwind_binary",
            status: CheckStatus::Fail,
            detail: Some(format!("{} exists but is not executable", path.display())),
            hint: Some("Run `autumn setup --force` to re-download the Tailwind CSS binary"),
        };
    }

    CheckResult {
        name: "tailwind_binary",
        status: CheckStatus::Pass,
        detail: Some(format!("{} is present and executable", path.display())),
        hint: None,
    }
}

#[cfg(unix)]
pub(super) fn tailwind_file_is_executable(
    path: &std::path::Path,
    _metadata: &std::fs::Metadata,
) -> bool {
    nix::unistd::access(path, nix::unistd::AccessFlags::X_OK).is_ok()
}

#[cfg(windows)]
pub(super) fn tailwind_file_is_executable(
    path: &std::path::Path,
    _metadata: &std::fs::Metadata,
) -> bool {
    use std::io::{Read as _, Seek as _};

    if !path
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
    {
        return false;
    }

    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut dos_header = [0_u8; 64];
    if file.read_exact(&mut dos_header).is_err() || &dos_header[0..2] != b"MZ" {
        return false;
    }

    let pe_offset = u32::from_le_bytes([
        dos_header[0x3c],
        dos_header[0x3d],
        dos_header[0x3e],
        dos_header[0x3f],
    ]);
    if file
        .seek(std::io::SeekFrom::Start(u64::from(pe_offset)))
        .is_err()
    {
        return false;
    }

    let mut pe_signature = [0_u8; 4];
    file.read_exact(&mut pe_signature).is_ok() && pe_signature == *b"PE\0\0"
}

#[cfg(not(any(unix, windows)))]
pub(super) fn tailwind_file_is_executable(
    _path: &std::path::Path,
    _metadata: &std::fs::Metadata,
) -> bool {
    true
}

pub(super) fn check_tailwind_binary() -> CheckResult {
    // The same `<target_dir>/autumn` that `autumn setup` writes and `autumn dev` reads, so
    // `CARGO_TARGET_DIR` is honoured (#2457). The tolerant resolver, not the hard-exit one: one
    // failed check must not abort the rest.
    let binary = |target_dir: std::path::PathBuf| {
        target_dir.join("autumn").join(if cfg!(windows) {
            "tailwindcss.exe"
        } else {
            "tailwindcss"
        })
    };
    crate::dev::try_resolve_target_directory().map_or_else(tailwind_not_evaluated, |target_dir| {
        check_tailwind_binary_at(&binary(target_dir))
    })
}

/// The Tailwind check when `cargo metadata` could not name the target
/// directory, for example because the pinned toolchain is not installed.
///
/// Any path doctor picked instead would be a guess: Cargo also reads
/// `CARGO_TARGET_DIR`, `CARGO_BUILD_TARGET_DIR` and `[build] target-dir` from
/// every `.cargo/config.toml` up the tree. Whatever is or is not at a guessed
/// path says nothing about the binary `autumn setup` installed, so the check
/// is not evaluated.
pub(super) fn tailwind_not_evaluated() -> CheckResult {
    CheckResult {
        name: "tailwind_binary",
        status: CheckStatus::Pass,
        detail: Some(
            "not evaluated — `cargo metadata` could not name the target directory".to_owned(),
        ),
        hint: Some(
            "Fix what stops `cargo metadata` (see the `rust_toolchain` check), then run `autumn doctor` again",
        ),
    }
}

pub(super) fn check_stale_artifacts() -> CheckResult {
    let cargo_lock = std::path::Path::new("Cargo.lock");
    let dist = std::path::Path::new("dist");
    let target = std::path::Path::new("target");

    let lock_mtime = cargo_lock.metadata().and_then(|m| m.modified()).ok();

    let dir_older_than_lock = |dir: &std::path::Path| -> bool {
        let Some(lock_t) = lock_mtime else {
            return false;
        };
        dir.metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|dir_t| dir_t < lock_t)
    };

    let dist_stale = dist.exists() && dir_older_than_lock(dist);
    let target_stale = target.exists() && dir_older_than_lock(target);

    if dist_stale || target_stale {
        let which: Vec<&str> = [
            dist_stale.then_some("dist/"),
            target_stale.then_some("target/"),
        ]
        .into_iter()
        .flatten()
        .collect();
        CheckResult {
            name: "stale_artifacts",
            status: CheckStatus::Warn,
            detail: Some(format!(
                "{} may be stale relative to Cargo.lock",
                which.join(", ")
            )),
            hint: Some("Run `cargo build` or `autumn build` to refresh artifacts"),
        }
    } else {
        CheckResult {
            name: "stale_artifacts",
            status: CheckStatus::Pass,
            detail: Some("artifacts look fresh".into()),
            hint: None,
        }
    }
}

/// Result of probing for the `PostgreSQL` client tools, factored out so the
/// pass/warn logic is unit-testable without touching PATH.
pub(super) fn check_pg_client_tools_impl(missing: &[&str]) -> CheckResult {
    if missing.is_empty() {
        CheckResult {
            name: "pg_client_tools",
            status: CheckStatus::Pass,
            detail: Some("pg_dump and pg_restore found".into()),
            hint: None,
        }
    } else {
        CheckResult {
            name: "pg_client_tools",
            status: CheckStatus::Warn,
            detail: Some(format!(
                "{} not found (checked AUTUMN_PG_BIN_DIR, the managed-Postgres bundle, and PATH); `autumn db backup` / `autumn db restore` need it",
                missing.join(", ")
            )),
            hint: Some(
                "Install the PostgreSQL client tools (e.g. `postgresql-client`) or set AUTUMN_PG_BIN_DIR to their bin directory",
            ),
        }
    }
}

/// Warn when the `PostgreSQL` client tools behind `autumn db backup` /
/// `autumn db restore` aren't on PATH. Mirrors the diesel-CLI nudge in
/// [`check_pending_migrations`]: a soft warning (managed-Postgres apps bundle
/// these and not every project runs backups), never a hard failure.
///
/// [`check_pending_migrations`]: super::topology::check_pending_migrations
pub(super) fn check_pg_client_tools() -> CheckResult {
    // `db backup`/`restore`'s own locator, so the precedence (`AUTUMN_PG_BIN_DIR`, the
    // managed-Postgres bundle, then PATH) cannot drift.
    check_pg_client_tools_with(&crate::db::backup::PgTools::locate())
}

/// Compute the pg-client-tools check result for a given (already-configured)
/// locator. Split from [`check_pg_client_tools`] so the discovery/resolution
/// path is unit-testable against an explicit `bin` directory.
pub(super) fn check_pg_client_tools_with(tools: &crate::db::backup::PgTools) -> CheckResult {
    let missing: Vec<&str> = ["pg_dump", "pg_restore"]
        .into_iter()
        .filter(|tool| tools.require(tool).is_err())
        .collect();
    check_pg_client_tools_impl(&missing)
}

/// `SQLite`-target variant of the pg-client-tools check (`SQLite` foundation,
/// issue #1614). `pg_dump`/`pg_restore` are Postgres-only, so their absence is
/// not a problem for a `SQLite` app — warning about them would be misleading.
///
/// Since #1909 this is a Pass on the merits, not a deferral. `autumn db backup`
/// snapshots the data file with `VACUUM INTO`; `restore` replaces the file. Both
/// run in-process, so a `SQLite` app needs no external tools.
pub(super) fn check_pg_client_tools_sqlite() -> CheckResult {
    CheckResult {
        name: "pg_client_tools",
        status: CheckStatus::Pass,
        detail: Some(
            "SQLite app: `autumn db backup` / `restore` work on the data file in-process; \
             no PostgreSQL client tools required"
                .into(),
        ),
        hint: None,
    }
}

/// Read the `rust-version` MSRV from the nearest workspace/package `Cargo.toml`.
pub(super) fn read_msrv() -> Option<String> {
    let content = std::fs::read_to_string("Cargo.toml").ok()?;
    let table: toml::Table = toml::from_str(&content).ok()?;

    if let Some(ver) = table
        .get("workspace")
        .and_then(|w| w.get("package"))
        .and_then(|p| p.get("rust-version"))
        .and_then(|v| v.as_str())
    {
        return Some(ver.to_owned());
    }

    table
        .get("package")
        .and_then(|p| p.get("rust-version"))
        .and_then(|v| v.as_str())
        .map(std::borrow::ToOwned::to_owned)
}

/// Read the `autumn-web` version requirement from the project's `Cargo.toml`.
pub(super) fn read_autumn_web_version() -> Option<String> {
    read_autumn_web_version_at(std::path::Path::new("."))
}

/// How a manifest declares `autumn-web`, if it does.
///
/// `autumn upgrade` needs the middle case told apart from the absent one: a
/// `{ path = "../autumn-web" }` or `{ git = "..." }` dependency *is* a declaration,
/// it just carries no version to compare. Treating it as "not declared" lets a
/// sibling manifest pick the floor for a crate whose version is unknown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutumnWebDependency {
    /// The manifest does not mention `autumn-web`.
    Absent,
    /// Declared with a version requirement.
    Version(String),
    /// Declared, but with no version to read — a path or git entry.
    WithoutVersion,
    /// The manifest exists but could not be read or parsed.
    ///
    /// Distinct from [`Self::Absent`] on purpose: a crate whose manifest cannot
    /// be read may well be the oldest in the workspace, and reading it as
    /// "declares nothing" lets a newer sibling decide the floor while this
    /// crate's sources are scanned and rewritten anyway.
    Unreadable,
    /// `{ workspace = true }`: the version lives in the enclosing workspace's
    /// `[workspace.dependencies]`, which may be in an *ancestor* directory when
    /// the command is pointed at a member rather than the workspace root.
    ///
    /// Carries the *key* the member used, because that is the only handle on
    /// the entry: under Cargo's renamed form the member writes `autumn =
    /// { workspace = true }` and nothing but the workspace entry it points at
    /// says the package is `autumn-web`. Resolve it with
    /// [`workspace_dependency_for`].
    Inherited(String),
}

/// Read the `autumn-web` version requirement from the `Cargo.toml` at `root`.
///
/// The first readable version across every dependency table. Callers that need
/// *all* of them — `autumn upgrade`, which takes the oldest floor — use
/// [`autumn_web_declarations_at`] instead.
pub fn read_autumn_web_version_at(root: &std::path::Path) -> Option<String> {
    autumn_web_declarations_at(root)
        .into_iter()
        .find_map(|declaration| match declaration {
            AutumnWebDependency::Version(version) => Some(version),
            AutumnWebDependency::Absent
            | AutumnWebDependency::Unreadable
            | AutumnWebDependency::WithoutVersion
            | AutumnWebDependency::Inherited(_) => None,
        })
}

/// Every `autumn-web` declaration in the `Cargo.toml` at `root`.
///
/// All of them, not the first: a manifest can declare the dependency under
/// `[dependencies]`, `[workspace.dependencies]`, and any number of
/// `[target.'cfg(…)'.dependencies]` tables, and Cargo honours each. Returning
/// the first match let a newer target-specific requirement hide an older one
/// while the older target's `#[cfg]` code was still scanned and rewritten.
///
/// Both spellings are recognised: the literal `autumn-web` key, and Cargo's
/// renamed form `autumn_web = { package = "autumn-web", version = "…" }`.
///
/// An empty result means the manifest does not mention `autumn-web` at all.
pub fn autumn_web_declarations_at(root: &std::path::Path) -> Vec<AutumnWebDependency> {
    /// Every dependency-table kind Cargo reads. `dev-` and `build-` count: a
    /// crate depending on autumn-web only for its tests or its `build.rs` still
    /// has those sources scanned and rewritten, so it gets a vote on the
    /// version.
    const KINDS: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];

    /// Whether this dependency entry is `autumn-web`, under either spelling.
    fn is_autumn_web(key: &str, entry: &toml::Value) -> bool {
        key == "autumn-web"
            || entry
                .get("package")
                .and_then(toml::Value::as_str)
                .is_some_and(|package| package == "autumn-web")
    }

    /// Whether this entry defers to the enclosing workspace.
    fn is_inherited(entry: &toml::Value) -> bool {
        entry
            .get("workspace")
            .and_then(toml::Value::as_bool)
            .unwrap_or(false)
    }

    fn classify(key: &str, entry: &toml::Value) -> AutumnWebDependency {
        match entry {
            toml::Value::String(version) => AutumnWebDependency::Version(version.clone()),
            toml::Value::Table(table) => table
                .get("version")
                .and_then(toml::Value::as_str)
                .map_or_else(
                    || {
                        if table.get("workspace").and_then(toml::Value::as_bool) == Some(true) {
                            // Resolved against the enclosing workspace, which
                            // is not necessarily inside the scanned tree.
                            AutumnWebDependency::Inherited(key.to_owned())
                        } else {
                            // A path or git entry: declared, no version to read.
                            AutumnWebDependency::WithoutVersion
                        }
                    },
                    |version| AutumnWebDependency::Version(version.to_owned()),
                ),
            _ => AutumnWebDependency::WithoutVersion,
        }
    }

    let manifest = root.join("Cargo.toml");
    let Ok(content) = std::fs::read_to_string(&manifest) else {
        // No manifest at all is a directory that is not a crate. One that
        // exists and cannot be read is a crate whose version is unknown.
        return if manifest.exists() {
            vec![AutumnWebDependency::Unreadable]
        } else {
            Vec::new()
        };
    };
    let Ok(table) = toml::from_str::<toml::Table>(&content) else {
        return vec![AutumnWebDependency::Unreadable];
    };

    // Every dependency table Cargo reads: the package's own, the workspace's,
    // and one per target predicate — in each of the three kinds.
    let mut tables: Vec<&toml::Value> = Vec::new();
    for kind in KINDS {
        tables.extend(table.get(kind));
        tables.extend(
            table
                .get("workspace")
                .and_then(|workspace| workspace.get(kind)),
        );
    }
    if let Some(targets) = table.get("target").and_then(toml::Value::as_table) {
        for target in targets.values() {
            for kind in KINDS {
                tables.extend(target.get(kind));
            }
        }
    }

    tables
        .into_iter()
        .filter_map(toml::Value::as_table)
        .flat_map(|deps| {
            deps.iter()
                // Keep inherited entries under any key: `autumn = { workspace = true }` names
                // neither `autumn-web` nor a `package`. The caller resolves them against the
                // workspace and drops other crates.
                .filter(|(key, entry)| is_autumn_web(key, entry) || is_inherited(entry))
                .map(|(key, entry)| classify(key, entry))
        })
        .filter(|declaration| *declaration != AutumnWebDependency::Absent)
        .collect()
}

/// The `[workspace.dependencies]` entry named `key` in the `Cargo.toml` at
/// `dir`, but only when that entry resolves to `autumn-web`.
///
/// Used to resolve `{ workspace = true }` when `autumn upgrade` is pointed at a
/// member directory: Cargo walks up to the workspace root, and so must this.
/// The lookup is by the member's key rather than by the crate name because a
/// renamed workspace entry — `autumn = { package = "autumn-web", … }` — is the
/// only place the real package is written down. `None` means the workspace does
/// not define `key`, or defines it as a different crate.
pub fn workspace_dependency_for(dir: &std::path::Path, key: &str) -> Option<AutumnWebDependency> {
    let content = std::fs::read_to_string(dir.join("Cargo.toml")).ok()?;
    let table = toml::from_str::<toml::Table>(&content).ok()?;
    let entry = table
        .get("workspace")?
        .get("dependencies")?
        .as_table()?
        .iter()
        .find(|(candidate, entry)| {
            *candidate == key
                && (key == "autumn-web"
                    || entry
                        .get("package")
                        .and_then(toml::Value::as_str)
                        .is_some_and(|package| package == "autumn-web"))
        })
        .map(|(_, entry)| entry)?;
    Some(match entry {
        toml::Value::String(version) => AutumnWebDependency::Version(version.clone()),
        toml::Value::Table(table) => table
            .get("version")
            .and_then(toml::Value::as_str)
            .map_or(AutumnWebDependency::WithoutVersion, |version| {
                AutumnWebDependency::Version(version.to_owned())
            }),
        _ => AutumnWebDependency::WithoutVersion,
    })
}

/// Try to TCP-connect to a host:port within a short timeout.
pub(super) fn tcp_reachable(host: &str, port: u16) -> bool {
    use std::net::ToSocketAddrs;
    use std::time::Duration;
    let addrs: Vec<_> = match format!("{host}:{port}").to_socket_addrs() {
        Ok(a) => a.collect(),
        Err(_) => return false,
    };
    addrs
        .iter()
        .any(|addr| std::net::TcpStream::connect_timeout(addr, Duration::from_secs(1)).is_ok())
}
