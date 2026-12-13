//! Edge capsule preflight checks.

use super::types::{CheckResult, CheckStatus};

// ─── Edge capsule preflight (#1790) ──────────────────────────────────────────

/// The `src/bin/edge-capsule.rs` an app with `#[edge]` routes needs.
pub(super) const EDGE_CAPSULE_BIN: &str = "src/bin/edge-capsule.rs";

/// Cargo's other supported layout for the same target: a directory named
/// after the bin with its own `main.rs`, autobin-discovered or matched by a
/// pathless `[[bin]] name = "edge-capsule"` exactly like the flat-file form.
pub(super) const EDGE_CAPSULE_BIN_DIR: &str = "src/bin/edge-capsule/main.rs";

/// Whether `root`'s `Cargo.toml` is a virtual workspace root: it has a
/// `[workspace]` table but no `[package]` table. Real sources live under a
/// member crate in that case, so scanning `root` itself for `#[edge]` routes
/// would silently miss them. Returns `false`, not an error, when the
/// manifest is missing or unreadable — the separate `autumn_toml` check
/// already warns about that.
pub(super) fn edge_manifest_is_virtual_workspace_root(root: &std::path::Path) -> bool {
    let Ok(content) = std::fs::read_to_string(root.join("Cargo.toml")) else {
        return false;
    };
    let Ok(table) = toml::from_str::<toml::Table>(&content) else {
        return false;
    };
    // Parsed keys, not a text search: a comment or string mentioning "[package]" must not
    // read as a real one.
    table.contains_key("workspace") && !table.contains_key("package")
}

/// The shared `Warn` result for both edge checks when doctor runs from a
/// virtual workspace root. See [`edge_manifest_is_virtual_workspace_root`].
pub(super) fn edge_virtual_workspace_warn(name: &'static str) -> CheckResult {
    CheckResult {
        name,
        status: CheckStatus::Warn,
        detail: Some("Cargo.toml is a workspace root with no [package]".into()),
        hint: Some("Run `autumn doctor` from the member crate directory that owns your app"),
    }
}

/// Resolve the edge-capsule binary's real source path from the manifest, or
/// `None` when cargo could never build one.
///
/// Cargo builds an `edge-capsule` binary two ways: an explicit `[[bin]]`
/// entry named `edge-capsule` (any `path`), or — only when `autobins` is
/// not `false` — the conventional path, itself one of two layouts Cargo
/// accepts equally: the flat `src/bin/edge-capsule.rs`, or a directory
/// `src/bin/edge-capsule/main.rs`. A project that turns off `autobins` and
/// never declares the target explicitly cannot build the capsule, even if
/// one of these files exists on disk.
///
/// `pub` (not `pub(crate)`: `doctor` is a private module, so `pub` here
/// still stops at the crate boundary): `build.rs`'s own preflight scan uses
/// this too, to also scan the capsule bin's own source when it lives outside
/// `src/` (a custom `[[bin]] path`) — without it, a registration written
/// only there is invisible to `autumn build --edge` the same way it was to
/// `autumn doctor` before this function was shared (Codex review on #2739,
/// round 7).
pub fn resolve_edge_capsule_bin(root: &std::path::Path) -> Option<std::path::PathBuf> {
    let conventional = || conventional_edge_capsule_bin(root);
    let content = std::fs::read_to_string(root.join("Cargo.toml")).ok()?;
    let table = toml::from_str::<toml::Table>(&content).ok()?;

    // Cargo names the implicit `src/main.rs` bin after the package, so a package named
    // "edge-capsule" builds its capsule from there. A pathless `[[bin]] name = "edge-capsule"`
    // entry in that package resolves there too, so try it whether or not such an entry exists.
    let package_name_is_edge_capsule = table
        .get("package")
        .and_then(|package| package.get("name"))
        .and_then(toml::Value::as_str)
        == Some("edge-capsule");
    let pathless_target = || {
        if package_name_is_edge_capsule {
            let main_rs = root.join("src/main.rs");
            if main_rs.is_file() {
                return main_rs;
            }
        }
        conventional()
    };

    if let Some(bins) = table.get("bin").and_then(toml::Value::as_array) {
        for bin in bins {
            if bin.get("name").and_then(toml::Value::as_str) == Some("edge-capsule") {
                return Some(
                    bin.get("path")
                        .and_then(toml::Value::as_str)
                        .map_or_else(pathless_target, |path| root.join(path)),
                );
            }
        }
    }

    // `autobins = false` disables only implicit `src/bin/` discovery; an explicit `[[bin]]`
    // entry (handled above) still builds.
    let autobins_disabled = table
        .get("package")
        .and_then(|package| package.get("autobins"))
        .and_then(toml::Value::as_bool)
        == Some(false);
    if autobins_disabled {
        return None;
    }

    Some(pathless_target())
}

/// The conventional edge-capsule bin path Cargo would actually build: the
/// flat-file layout if it exists, else the directory layout if THAT exists,
/// else the flat-file path anyway (so a genuinely-missing capsule still
/// names the path a project is expected to create).
pub(super) fn conventional_edge_capsule_bin(root: &std::path::Path) -> std::path::PathBuf {
    let flat = root.join(EDGE_CAPSULE_BIN);
    if flat.exists() {
        return flat;
    }
    let dir_style = root.join(EDGE_CAPSULE_BIN_DIR);
    if dir_style.exists() { dir_style } else { flat }
}

/// Whether the project can compile its `#[edge]` routes at all: the
/// `wasm32-wasip1` standard library has to be installed for the active
/// toolchain, or `autumn build` cannot emit the edge capsule.
///
/// Pure and injectable: `scan` is the pre-resolved source scan and
/// `target_installed` the pre-resolved toolchain probe (both resolved inside the
/// task closure in [`run`]).
///
/// [`run`]: super::runner::run
pub fn check_edge_target_impl(
    scan: &crate::edge_scan::EdgeScan,
    target_installed: bool,
) -> CheckResult {
    const NAME: &str = "edge_target";
    if scan.is_empty() {
        return CheckResult {
            name: NAME,
            status: CheckStatus::Pass,
            detail: Some("no #[edge] routes".into()),
            hint: None,
        };
    }
    if target_installed {
        return CheckResult {
            name: NAME,
            status: CheckStatus::Pass,
            detail: Some(format!(
                "{} #[edge] route(s); the {} target is installed",
                scan.functions.len(),
                crate::build::EDGE_TARGET,
            )),
            hint: None,
        };
    }
    let mut files: Vec<&str> = scan.functions.iter().map(|f| f.file.as_str()).collect();
    files.sort_unstable();
    files.dedup();
    CheckResult {
        name: NAME,
        status: CheckStatus::Fail,
        detail: Some(format!(
            "{} #[edge] route(s) in {} need the {} target, which is not installed",
            scan.functions.len(),
            files.join(", "),
            crate::build::EDGE_TARGET,
        )),
        hint: Some(crate::build::EDGE_TARGET_HINT),
    }
}

/// Whether the project's `#[edge]` routes are wired the way the capsule needs.
///
/// Reported in precedence order, worst first, so the single line always names
/// the most urgent problem:
/// 1. an `#[edge]` handler that also carries an auth/rate-limit guard — the
///    `#[edge]` macro rejects that pair, so this is a build failure caught
///    before the build;
/// 2. a marked handler no `edge_routes![]` registers — it compiles, but the
///    capsule never serves it;
/// 3. edge routes with no `src/bin/edge-capsule.rs` — nothing to compile into.
///
/// Pure and injectable: `capsule_bin_exists` is resolved by the caller.
pub fn check_edge_routes_impl(
    scan: &crate::edge_scan::EdgeScan,
    capsule_bin_exists: bool,
) -> CheckResult {
    const NAME: &str = "edge_routes";
    if scan.is_empty() {
        return CheckResult {
            name: NAME,
            status: CheckStatus::Pass,
            detail: Some("no #[edge] routes".into()),
            hint: None,
        };
    }

    let guarded = scan.guarded();
    if !guarded.is_empty() {
        let lines: Vec<String> = guarded
            .iter()
            .map(|f| format!("{} also carries #[{}]", f.location(), f.guards.join("]/#[")))
            .collect();
        return CheckResult {
            name: NAME,
            status: CheckStatus::Fail,
            detail: Some(lines.join("\n")),
            hint: Some(
                "Remove #[edge] or the conflicting attribute: edge routes are unauthenticated \
                 read-path routes served without origin middleware — the capsule has no session, \
                 auth, or rate-limit state, and #[intercept] layers do not run there.",
            ),
        };
    }

    let unregistered = scan.unregistered();
    if !unregistered.is_empty() {
        let lines: Vec<String> = unregistered
            .iter()
            .map(|f| format!("{} is not registered", f.location()))
            .collect();
        return CheckResult {
            name: NAME,
            status: CheckStatus::Warn,
            detail: Some(lines.join("\n")),
            hint: Some(
                "Add the handler to edge_routes![] and pass it to the edge-capsule bin; \
                 an unregistered #[edge] route is only ever served by the origin.",
            ),
        };
    }

    if !capsule_bin_exists {
        return CheckResult {
            name: NAME,
            status: CheckStatus::Warn,
            detail: Some(format!(
                "{} #[edge] route(s) registered but {EDGE_CAPSULE_BIN} is missing",
                scan.functions.len()
            )),
            hint: Some(
                "Create src/bin/edge-capsule.rs calling autumn_edge::serve(...) with your \
                 edge_routes![] list so `autumn build` can compile the capsule.",
            ),
        };
    }

    CheckResult {
        name: NAME,
        status: CheckStatus::Pass,
        detail: Some(format!(
            "{} #[edge] route(s) registered with edge_routes![]",
            scan.registered_fns().len()
        )),
        hint: None,
    }
}

/// Whether every `#[edge]` route uses only what the edge can provide.
///
/// Flags an unknown `needs(...)` capability, a write method, an origin-only
/// extractor, or an undeclared `EdgeIdentity`. Each one also stops the build
/// in rustc; doctor names it before the build starts.
///
/// Warns, never fails. The scan is a best guess: it reads every file under
/// `src/` (also one no `mod` declares), cannot resolve target cfgs, and sees
/// names, not types. rustc is the authority, and `autumn build` stops on a
/// real case. `autumn doctor --strict` exits non-zero on the warning.
pub fn check_edge_capabilities_impl(scan: &crate::edge_scan::EdgeScan) -> CheckResult {
    const NAME: &str = "edge_capabilities";
    if scan.is_empty() {
        return CheckResult {
            name: NAME,
            status: CheckStatus::Pass,
            detail: Some("no #[edge] routes".into()),
            hint: None,
        };
    }
    let unsupported = scan.unsupported();
    if unsupported.is_empty() {
        return CheckResult {
            name: NAME,
            status: CheckStatus::Pass,
            detail: Some(format!(
                "{} #[edge] route(s) use only edge capabilities",
                scan.functions.len()
            )),
            hint: None,
        };
    }
    CheckResult {
        name: NAME,
        status: CheckStatus::Warn,
        detail: Some(crate::edge_scan::format_unsupported(&unsupported)),
        hint: Some(crate::edge_scan::EDGE_UNSUPPORTED_HINT),
    }
}

// ─── Tests ────────────────────────────────────────────────────────────────────
