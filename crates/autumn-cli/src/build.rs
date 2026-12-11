//! `autumn build` -- compile the app and pre-render static routes.
//!
//! Orchestrates three steps:
//! 1. `cargo build [--release] [-p <package>]` to compile the user's binary.
//! 2. In release mode: fingerprint every file under `static/`, write
//!    content-hashed copies alongside the originals, and emit
//!    `static/.autumn-manifest.json` so the static renderer can resolve
//!    fingerprinted URLs when pre-rendering HTML pages.
//! 3. Run the binary with `AUTUMN_BUILD_STATIC=1` so the runtime renders
//!    static routes to `dist/` instead of starting the HTTP server.
//!
//! Projects with `#[edge]` routes (issue #1790) get a fourth step between 2 and
//! 3: a second `cargo build --target wasm32-wasip1 --release --bin edge-capsule`
//! that emits the portable edge artifact. It sits *before* the static renderer
//! so a project without `#[static_get]` routes still gets its capsule, and the
//! `.wasm` is never copied into `dist/` or `static/` — it is a deploy artifact
//! for the edge host, not a served asset.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

use crate::edge_scan::{EdgeFn, EdgeScan};
use crate::exit::Exit;
use crate::routes::AppBinaryError;

/// The cargo profile of an `autumn build`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BuildProfile {
    /// `--debug`: the `dev` profile.
    Debug,
    /// The default: `--release`.
    #[default]
    Release,
}

impl BuildProfile {
    /// The profile `--debug` selects.
    #[must_use]
    pub const fn from_debug_flag(debug: bool) -> Self {
        if debug { Self::Debug } else { Self::Release }
    }

    /// `true` for [`Self::Debug`].
    #[must_use]
    pub const fn is_debug(self) -> bool {
        matches!(self, Self::Debug)
    }
}

/// Whether `autumn build` was asked for the edge capsule.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EdgeRequest {
    /// No `--edge`: a release build makes the capsule when there are edge routes.
    #[default]
    Auto,
    /// `--edge`: make the capsule, also in a debug build.
    Forced,
}

impl EdgeRequest {
    /// The request `--edge` selects.
    #[must_use]
    pub const fn from_flag(edge: bool) -> Self {
        if edge { Self::Forced } else { Self::Auto }
    }
}

/// The flags of one `autumn build`.
#[derive(Debug, Clone, Copy, Default)]
pub struct BuildOptions<'a> {
    /// `--debug`.
    pub profile: BuildProfile,
    /// `--embed`: bake `static/` and the i18n locales into the binary.
    pub embed: bool,
    /// `--edge`.
    pub edge: EdgeRequest,
    /// `--package`.
    pub package: Option<&'a str>,
    /// `--bin`.
    pub bin: Option<&'a str>,
    /// `--features`.
    pub features: Option<&'a str>,
    /// `--auditable`: compile through `cargo auditable`.
    pub auditable: bool,
}

/// Build the `cargo build` command for the static pipeline.
///
/// Factored out so the flags are unit-testable. With `embed`, the
/// `autumn-web/embed-assets` feature is enabled so the binary bakes in the
/// `static/` tree (and its manifest) plus i18n locales.
fn build_cargo_command(opts: &BuildOptions<'_>) -> Command {
    let BuildOptions {
        profile,
        embed,
        package,
        bin,
        features: extra_features,
        auditable,
        ..
    } = *opts;
    let mut cargo = Command::new("cargo");
    // `cargo auditable build` embeds the resolved dependency list in the binary (a `.dep-v0`
    // section), so a deployed binary can report its crate versions with no source tree or
    // lockfile. See `autumn sbom --binary` and docs/guide/supply-chain.md.
    //
    // It must go through the subcommand: `cargo-auditable` enters wrapper mode only when
    // `CARGO_AUDITABLE_ORIG_ARGS` is set, which only `cargo auditable` does. As a bare
    // RUSTC_WORKSPACE_WRAPPER it exits 1 on cargo's first `rustc -vV` probe.
    if auditable {
        cargo.arg("auditable");
    }
    cargo.arg("build");
    if !profile.is_debug() {
        cargo.arg("--release");
    }
    if let Some(pkg) = package {
        cargo.args(["-p", pkg]);
    }
    if let Some(b) = bin {
        cargo.args(["--bin", b]);
    }
    // `embed-assets` is added in the embed phase. `extra_features` (e.g.
    // `autumn-web/managed-pg-bundled`) goes to both phases, so apps wiring
    // ManagedPostgresPoolProvider compile in each.
    match (embed, extra_features) {
        (true, Some(extra)) => {
            cargo.args(["--features", &format!("embed-assets,{extra}")]);
        }
        (true, None) => {
            cargo.args(["--features", "embed-assets"]);
        }
        (false, Some(extra)) => {
            cargo.args(["--features", extra]);
        }
        (false, None) => {}
    }
    cargo
}

// ── Edge capsule (issue #1790) ───────────────────────────────────────────────

/// The WASI target the edge capsule is compiled for.
pub const EDGE_TARGET: &str = "wasm32-wasip1";

/// Convention name of the `[[bin]]` target that hosts the edge capsule, and of
/// the source file that declares it.
const EDGE_BIN: &str = "edge-capsule";

/// `--edge` was passed but the project has no edge routes to compile.
const EDGE_NO_ROUTES_ERROR: &str =
    "no #[edge] routes found; add #[edge] to a GET handler and register it with edge_routes![]";

/// Remediation for a missing WASI target, quoted verbatim by doctor's
/// `edge_target` check.
pub const EDGE_TARGET_HINT: &str = "Run `rustup target add wasm32-wasip1`";

/// What the edge step should do for one `autumn build` invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgePlan {
    /// No edge routes: do nothing.
    Skip,
    /// Edge routes exist but this is a plain `--debug` build: print a note.
    SkipDebug,
    /// Compile the capsule.
    Build,
}

/// The variable autumn-edge's build script reads: the path of the asset map
/// to bake into the capsule.
pub const EDGE_ASSET_MAP_ENV: &str = "AUTUMN_EDGE_ASSET_MAP";

/// The variable that makes the app binary write its asset map to a path and
/// exit. Read by `autumn_web::assets::DUMP_ASSET_MAP_ENV`.
const DUMP_ASSET_MAP_ENV: &str = "AUTUMN_DUMP_ASSET_MAP";

/// How long the app binary has to write its asset map. An app built on an
/// autumn-web that does not know the variable starts its server instead; the
/// build stops it after this time.
const ASSET_MAP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// The env var selecting the app binary's static-build mode. The first mode
/// `AppBuilder::run` checks, so no other mode ever needs to clear it before
/// setting its own.
pub const BUILD_STATIC_ENV: &str = "AUTUMN_BUILD_STATIC";

/// Tells the static renderer that an empty route set is not an error. Read by
/// `autumn-web`'s static build.
const STATIC_ALLOW_EMPTY_ENV: &str = "AUTUMN_BUILD_STATIC_ALLOW_EMPTY";

/// Whether the static renderer may find no static routes. True when the build
/// also makes an edge capsule: the capsule is then the build's output.
fn static_render_allows_empty(plan: EdgePlan) -> bool {
    plan == EdgePlan::Build
}

/// Decide whether this invocation builds an edge capsule.
///
/// Pure so the whole flag matrix is unit-tested; `run` performs the printing and
/// the exit. Evaluated **before** the native `cargo build` so a flag conflict
/// costs milliseconds instead of a full compile.
///
/// `--embed` does not change the plan: the capsule follows the embed build.
pub const fn plan_edge_step(
    has_edge_routes: bool,
    edge: EdgeRequest,
    profile: BuildProfile,
) -> Result<EdgePlan, &'static str> {
    let edge_flag = matches!(edge, EdgeRequest::Forced);
    let debug = profile.is_debug();
    if edge_flag && !has_edge_routes {
        return Err(EDGE_NO_ROUTES_ERROR);
    }
    if !has_edge_routes {
        return Ok(EdgePlan::Skip);
    }
    if debug && !edge_flag {
        return Ok(EdgePlan::SkipDebug);
    }
    Ok(EdgePlan::Build)
}

/// The `--features` value for the capsule build.
///
/// An embed build adds `embed-assets`, as `build_cargo_command` does for the
/// native build. A route gated on that feature is then in both lanes.
fn edge_capsule_features(features: Option<&str>, embed: bool) -> Option<String> {
    match (embed, features) {
        (true, Some(extra)) => Some(format!("embed-assets,{extra}")),
        (true, None) => Some("embed-assets".to_owned()),
        (false, extra) => extra.map(str::to_owned),
    }
}

/// Build the `cargo build` command for the edge capsule.
///
/// Always `--release`: the capsule is a deploy artifact whose size and
/// determinism matter, and a debug wasm build is neither smaller nor faster to
/// iterate on. `--bin edge-capsule` selects the app's capsule entrypoint.
/// `features` is the same set the native build received: a feature-gated edge
/// route must be compiled into both lanes or the capsule would silently lack
/// (or fail to compile) a route the origin serves.
///
/// `asset_map` is the file [`write_edge_asset_map`] wrote. autumn-edge's
/// build script bakes it into the capsule. Without one, the variable is
/// removed, so a value from the caller's shell cannot bake in a stale map.
fn build_edge_cargo_command(
    package: Option<&str>,
    features: Option<&str>,
    asset_map: Option<&Path>,
) -> Command {
    let mut cargo = Command::new("cargo");
    match asset_map {
        Some(path) => cargo.env(EDGE_ASSET_MAP_ENV, path),
        None => cargo.env_remove(EDGE_ASSET_MAP_ENV),
    };
    cargo.arg("build");
    cargo.args(["--target", EDGE_TARGET]);
    cargo.arg("--release");
    cargo.args(["--bin", EDGE_BIN]);
    if let Some(pkg) = package {
        cargo.args(["-p", pkg]);
    }
    if let Some(extra) = features {
        cargo.args(["--features", extra]);
    }
    cargo
}

/// Grade the `rustc --print target-libdir --target wasm32-wasip1` probe.
///
/// `rustc` happily prints the libdir path for *any* known triple whether or not
/// its standard library is installed, so a successful exit proves nothing on its
/// own — the directory has to exist.
pub fn edge_target_installed_from_probe(probe_ok: bool, libdir: &Path) -> bool {
    probe_ok && libdir.is_dir()
}

/// Grade `rustup target list --installed` output — the fallback probe for
/// toolchains where the `rustc` call cannot run.
pub fn rustup_list_has_edge_target(stdout: &str) -> bool {
    stdout.lines().any(|line| line.trim() == EDGE_TARGET)
}

/// Whether the `wasm32-wasip1` standard library is installed for the active
/// toolchain. I/O half: runs `rustc`, falling back to `rustup` when `rustc`
/// cannot be spawned.
pub fn edge_target_installed() -> bool {
    if let Ok(out) = Command::new("rustc")
        .args(["--print", "target-libdir", "--target", EDGE_TARGET])
        .output()
    {
        let libdir = String::from_utf8_lossy(&out.stdout);
        return edge_target_installed_from_probe(out.status.success(), Path::new(libdir.trim()));
    }
    Command::new("rustup")
        .args(["target", "list", "--installed"])
        .output()
        .is_ok_and(|out| {
            out.status.success()
                && rustup_list_has_edge_target(&String::from_utf8_lossy(&out.stdout))
        })
}

/// The resolved edge-capsule bin target of the selected package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeCapsuleTarget {
    /// `<target_directory>/wasm32-wasip1/release/edge-capsule.wasm`.
    pub artifact: PathBuf,
    /// Name of the package that owns the bin target.
    pub package: String,
}

/// The exact `src/bin/edge-capsule.rs` an app needs, as printed by the
/// missing-target error. `krate` is the package name in `use` form.
fn edge_bin_snippet(krate: &str) -> String {
    format!("fn main() {{\n    autumn_edge::serve({krate}::handlers::edge_routes());\n}}")
}

/// Locate the `edge-capsule` bin target in `cargo metadata` output.
///
/// Mirrors [`resolve_binary_from_metadata`]'s package selection (`-p <pkg>`, else
/// every package whose manifest lives under the CWD) and works on the same JSON,
/// so both resolvers agree about which package a build refers to.
fn resolve_edge_capsule_from_metadata(
    metadata: &serde_json::Value,
    package: Option<&str>,
    cwd: &Path,
) -> Result<EdgeCapsuleTarget, String> {
    let target_dir = metadata["target_directory"]
        .as_str()
        .ok_or("target_directory missing from cargo metadata")?;
    let packages = metadata["packages"]
        .as_array()
        .ok_or("packages missing from cargo metadata")?;

    let matching: Vec<_> = package.map_or_else(
        || crate::dev::packages_under(packages, cwd),
        |pkg_name| {
            packages
                .iter()
                .filter(|pkg| pkg["name"].as_str() == Some(pkg_name))
                .collect()
        },
    );

    let owner = matching
        .iter()
        .find(|pkg| pkg_owns_bin(pkg, EDGE_BIN))
        .and_then(|pkg| pkg["name"].as_str());

    let Some(owner) = owner else {
        // Name the package we *did* select so the author knows where the file
        // goes, and print the file itself — this is the whole wiring.
        let krate = matching
            .first()
            .and_then(|pkg| pkg["name"].as_str())
            .or(package)
            .unwrap_or("your_crate")
            .replace('-', "_");
        return Err(format!(
            "this project has #[edge] routes but no `{EDGE_BIN}` binary target.\n\
             Create src/bin/{EDGE_BIN}.rs:\n\n{}\n\n\
             and declare `[[bin]] name = \"{EDGE_BIN}\"` if your package needs it.",
            edge_bin_snippet(&krate)
        ));
    };

    let mut artifact = PathBuf::from(target_dir);
    artifact.push(EDGE_TARGET);
    artifact.push("release");
    artifact.push(format!("{EDGE_BIN}.wasm"));

    Ok(EdgeCapsuleTarget {
        artifact,
        package: owner.to_owned(),
    })
}

/// The `#[edge]` handlers that no `edge_routes![]` registers, formatted as a
/// warning. Registering a handler that is *not* marked is not reported: it is a
/// compile error (no `__autumn_edge_route_*` companion exists to collect).
fn format_unregistered_warning(unregistered: &[&EdgeFn]) -> String {
    let list = unregistered
        .iter()
        .map(|f| f.location())
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "\u{26A0} {} #[edge] handler(s) are not registered and will not be served at the edge: {list}\n  \
         Add them to edge_routes![] in the list passed to autumn_edge::serve().",
        unregistered.len()
    )
}

/// The warning for `#[edge]` routes that need what the edge cannot provide,
/// or `None` when there are none. The same text as doctor's
/// `edge_capabilities`.
fn format_unsupported_warning(unsupported: &[&EdgeFn]) -> Option<String> {
    if unsupported.is_empty() {
        return None;
    }
    Some(format!(
        "\u{26A0} {} #[edge] route(s) need what the edge cannot provide. The compiler \
         stops on each one:\n{}\n  {}",
        unsupported.len(),
        crate::edge_scan::format_unsupported(unsupported),
        crate::edge_scan::EDGE_UNSUPPORTED_HINT,
    ))
}

/// The success line printed after the capsule compiles.
fn format_edge_success(names: &[&str], artifact: &Path, size_bytes: Option<u64>) -> String {
    let size = size_bytes.map_or_else(
        || "size unknown".to_owned(),
        |bytes| format!("{} KB", bytes.div_ceil(1024)),
    );
    format!(
        "\u{1F342} Edge capsule: {} route(s) ({}) \u{2192} {} ({size})",
        names.len(),
        names.join(", "),
        artifact.display(),
    )
}

/// Why `autumn build` failed.
#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    /// Cargo could not build the app, or the app could not be run.
    #[error(transparent)]
    App(#[from] AppBinaryError),
    /// The edge flag and the `#[edge]` scan disagree.
    #[error("\u{2717} {0}")]
    EdgePlan(&'static str),
    /// The capsule needs the WASI target, and it is not installed.
    #[error(
        "\u{2717} the `{EDGE_TARGET}` target is not installed, so the edge capsule cannot be \
         compiled.\n  {EDGE_TARGET_HINT}"
    )]
    EdgeTargetMissing,
    /// The app has `#[edge]` handlers and registers none of them.
    #[error(
        "\n\u{2717} found {count} #[edge] handler(s) but none are registered with \
         edge_routes![]; the capsule would serve nothing.\n  Register them \
         (`edge_routes![{names}]`) and pass the result to autumn_edge::serve() in \
         src/bin/{EDGE_BIN}.rs."
    )]
    EdgeNotRegistered {
        /// How many handlers the scan found.
        count: usize,
        /// Their names, joined with `, `.
        names: String,
    },
    /// The capsule binary target cannot be found.
    #[error("\n\u{2717} {0}")]
    EdgeCapsule(String),
    /// `cargo metadata` names no single binary to run.
    #[error("\u{2717} {0}")]
    Binary(String),
    /// The static renderer ran and failed. It has printed why.
    #[error("\n\u{2717} Static build failed")]
    StaticRender,
}

impl From<BuildError> for Exit {
    fn from(error: BuildError) -> Self {
        match error {
            BuildError::App(app) => app.into(),
            other => Self::failure(other.to_string()),
        }
    }
}

/// The working directory.
fn current_dir() -> Result<PathBuf, BuildError> {
    std::env::current_dir().map_err(|e| AppBinaryError::CurrentDir(e).into())
}

/// The built app binary and how the static renderer would run it.
struct OriginBinary<'a> {
    binary: &'a Path,
    debug: bool,
    package: Option<&'a str>,
    bin: Option<&'a str>,
    resolved_pkg: Option<&'a str>,
    manifest_dir: Option<&'a PathBuf>,
}

/// Ask the app binary for its asset map and write it under `target/`.
///
/// The capsule bakes the map in, so an `EdgeAssets` page links the same URLs
/// on both lanes. If the app cannot give the map, this prints a warning and
/// returns `None`: the capsule then has no map, and those pages fall through
/// to the origin. Only a failed `cargo metadata` is an error.
fn write_edge_asset_map(origin: &OriginBinary<'_>) -> Result<Option<PathBuf>, BuildError> {
    let metadata = read_cargo_metadata()?;
    Ok(asset_map_in(&metadata, origin))
}

/// [`write_edge_asset_map`] after `cargo metadata` has run.
fn asset_map_in(metadata: &serde_json::Value, origin: &OriginBinary<'_>) -> Option<PathBuf> {
    let target = metadata["target_directory"].as_str()?;
    let path = Path::new(target).join("autumn").join("edge-asset-map.txt");
    if let Some(dir) = path.parent()
        && let Err(err) = std::fs::create_dir_all(dir)
    {
        eprintln!("warning: cannot create {}: {err}", dir.display());
        return None;
    }
    let _ = std::fs::remove_file(&path);

    let mut cmd = Command::new(origin.binary);
    cmd.env(DUMP_ASSET_MAP_ENV, &path);
    cmd.env_remove(BUILD_STATIC_ENV);
    cmd.stdout(std::process::Stdio::null());
    apply_renderer_env(
        &mut cmd,
        origin.debug,
        origin.package,
        origin.bin,
        origin.resolved_pkg,
        origin.manifest_dir,
    );
    match run_with_timeout(&mut cmd, ASSET_MAP_TIMEOUT) {
        Ok(true) => {}
        Ok(false) => {
            eprintln!(
                "warning: {} did not write its asset map; edge pages that link assets fall \
                 through to the origin",
                origin.binary.display()
            );
            return None;
        }
        Err(err) => {
            eprintln!("warning: cannot run {}: {err}", origin.binary.display());
            return None;
        }
    }
    let text = std::fs::read_to_string(&path).ok()?;
    if asset_map_is_valid(&text) {
        Some(path)
    } else {
        eprintln!(
            "warning: {} is not an asset map; edge pages that link assets fall through to the \
             origin",
            path.display()
        );
        None
    }
}

/// `true` when `text` is an asset map. The capsule's build script checks it
/// again and stops the build on a bad map.
fn asset_map_is_valid(text: &str) -> bool {
    autumn_ui::assets::AssetMap::parse(text).is_ok()
}

/// Run `cmd` and wait at most `limit`. `Ok(true)` when it exits with
/// success; `Ok(false)` when it fails or runs past `limit` (it is then
/// stopped).
fn run_with_timeout(cmd: &mut Command, limit: std::time::Duration) -> std::io::Result<bool> {
    let mut child = cmd.spawn()?;
    let start = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.success());
        }
        if start.elapsed() >= limit {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(false);
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Write the origin's asset map, then build the capsule with it baked in.
///
/// The capsule belongs to the package `find_binary` resolved.
fn build_capsule_with_asset_map(
    opts: &BuildOptions<'_>,
    (binary, manifest_dir, resolved_pkg): (&Path, Option<&PathBuf>, Option<&str>),
    scan: &EdgeScan,
    features: Option<&str>,
) -> Result<(), BuildError> {
    let origin = OriginBinary {
        binary,
        debug: opts.profile.is_debug(),
        package: opts.package,
        bin: opts.bin,
        resolved_pkg,
        manifest_dir,
    };
    let asset_map = write_edge_asset_map(&origin)?;
    run_edge_capsule_build(
        scan,
        origin.package.or(origin.resolved_pkg),
        features,
        asset_map.as_deref(),
    )
}

/// Compile the edge capsule: validate registrations, resolve the bin target,
/// run cargo, report the artifact. `run` checks the WASI target first.
///
/// Every failure names the exact next action.
fn run_edge_capsule_build(
    scan: &EdgeScan,
    package: Option<&str>,
    features: Option<&str>,
    asset_map: Option<&Path>,
) -> Result<(), BuildError> {
    let served: Vec<&str> = scan
        .registered_fns()
        .iter()
        .map(|f| f.name.as_str())
        .collect();
    if served.is_empty() {
        return Err(BuildError::EdgeNotRegistered {
            count: scan.functions.len(),
            names: scan.names().join(", "),
        });
    }

    let unregistered = scan.unregistered();
    if !unregistered.is_empty() {
        eprintln!("\n{}", format_unregistered_warning(&unregistered));
    }

    let metadata = read_cargo_metadata()?;
    let cwd = current_dir()?;
    let capsule = resolve_edge_capsule_from_metadata(&metadata, package, &cwd)
        .map_err(BuildError::EdgeCapsule)?;

    eprintln!("\nCompiling edge capsule ({EDGE_TARGET}, release profile)...");
    run_cargo(build_edge_cargo_command(
        package.or(Some(capsule.package.as_str())),
        features,
        asset_map,
    ))?;

    let size = std::fs::metadata(&capsule.artifact).ok().map(|m| m.len());
    eprintln!(
        "\n{}",
        format_edge_success(&served, &capsule.artifact, size)
    );
    Ok(())
}

/// The feature names to pass to the edge scan for one build invocation: the
/// user's own `--features` list, split on `,`/whitespace like Cargo's own
/// flag, plus `embed-assets` when `embed` is set — the same feature
/// `build_cargo_command` unconditionally injects for an `--embed` build.
/// Factored out of [`resolve_project_edge_scan`] so this part is
/// unit-testable without a real project directory.
fn edge_scan_requested_features(features: Option<&str>, embed: bool) -> Vec<&str> {
    let mut requested: Vec<&str> = features
        .map(|value| {
            value
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|name| !name.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if embed {
        requested.push("embed-assets");
    }
    requested
}

/// Scan the project's sources for `#[edge]` routes.
///
/// A selector-free invocation whose CWD has a `src/` scans it directly — the
/// pure source-reading path the preflight guarantee depends on: flag/scan
/// conflicts (`--edge` with no routes) must be reportable without spawning
/// cargo at all, and the CLI integration tests pin that by running with an
/// empty `PATH`. Every other shape resolves the scanned directory through
/// [`find_binary`] — `-p`/`--bin` select a member whose sources live elsewhere, and a selector-free CWD *without* `src/` is
/// a virtual workspace root, where only `find_binary`'s resolution matches
/// the package every later build step operates on.
///
/// `features` is the same `--features` value the native and capsule builds
/// receive (see `build_cargo_command`/`build_edge_cargo_command`); the scan
/// needs it too, or a route gated on a feature this invocation explicitly
/// requests — but that is not in the manifest's own `default = [...]` —
/// would look cfg'd-out here even though the build about to run turns it on.
///
/// `embed` mirrors `build_cargo_command`'s own unconditional `embed-assets`
/// feature injection for an `--embed` build. Without it, a sole
/// `#[cfg(feature = "embed-assets")] #[edge]` handler looks scanned-out and
/// the embed build makes no capsule for it (Codex review on #2739, round 10).
fn resolve_project_edge_scan(opts: &BuildOptions<'_>) -> Result<EdgeScan, BuildError> {
    let BuildOptions {
        profile,
        embed,
        package,
        bin,
        features,
        ..
    } = *opts;
    let debug = profile.is_debug();
    let cwd = current_dir()?;
    let root = if package.is_none() && bin.is_none() && cwd.join("src").is_dir() {
        cwd
    } else {
        find_binary(debug, package, bin)?
            .1
            .unwrap_or_else(|| cwd.clone())
    };
    let requested = edge_scan_requested_features(features, embed);
    // A custom `[[bin]] path` for the capsule can live outside `src/`, which the scan's own
    // `src/` walk never reaches; see `resolve_edge_scan_with_extra_file`.
    let capsule_bin = crate::doctor::resolve_edge_capsule_bin(&root);
    Ok(crate::edge_scan::resolve_edge_scan_with_extra_file(
        &root,
        &requested,
        capsule_bin.as_deref(),
    ))
}

/// Run a cargo build command.
///
/// Records the executables Cargo reports, so [`find_binary`] finds a binary
/// under `<target>/<triple>/` (#2638).
fn run_cargo(mut cargo: Command) -> Result<(), AppBinaryError> {
    let status =
        crate::built_artifact::run_build(&mut cargo).map_err(AppBinaryError::BuildSpawn)?;
    if !status.success() {
        return Err(AppBinaryError::BuildFailed);
    }
    Ok(())
}

/// Build a self-contained release binary with `static/` (and its fingerprint
/// manifest) plus i18n locales embedded.
///
/// Three phases so the embedded tree is complete and consistent:
/// 1. Compile **without** the embed feature so the app's build scripts (e.g.
///    Tailwind CSS generation) populate `static/` first.
/// 2. Fingerprint the now-complete `static/` tree of the **selected package**
///    (not the CLI cwd), writing the manifest + hashed copies.
/// 3. Recompile **with** the embed feature so `include_dir!` bakes the
///    fingerprinted tree into the binary.
///
/// `run` builds the edge capsule after this, when the plan asks for it.
fn build_embedded(opts: &BuildOptions<'_>, profile: &str) -> Result<(), BuildError> {
    let (debug, package, bin) = (opts.profile.is_debug(), opts.package, opts.bin);
    // Resolve the selected package's directory so `-p <pkg>` fingerprints that
    // package's `static/` (which `embed_static!` reads via $CARGO_MANIFEST_DIR),
    // not whatever `static/` happens to sit next to the CLI's cwd.
    let (_, manifest_dir, _) = find_binary(debug, package, bin)?;
    let static_dir = match manifest_dir {
        Some(dir) => dir,
        None => current_dir()?,
    }
    .join("static");

    eprintln!("Compiling ({profile} profile)...");
    // Phase 1: compile without embed-assets so build scripts populate static/. Extra features
    // are passed here too, or apps wiring ManagedPostgresPoolProvider fail to compile.
    run_cargo(build_cargo_command(&BuildOptions {
        embed: false,
        ..*opts
    }))?;

    eprintln!("\nFingerprinting static assets for embedding...");
    fingerprint_assets_in(&static_dir);

    eprintln!("\nEmbedding assets and locales into the binary...");
    // Phase 3: recompile WITH embed-assets so include_dir! bakes the tree in.
    run_cargo(build_cargo_command(&BuildOptions {
        embed: true,
        ..*opts
    }))?;

    eprintln!("\n\u{1F342} Build complete! Assets and locales embedded into the binary.");
    Ok(())
}

/// Set up environment variables for the static-renderer command.
///
/// Factored out of [`run`] so the env-setup logic is unit-testable without
/// invoking `cargo build` or the app binary.
fn apply_renderer_env(
    cmd: &mut Command,
    debug: bool,
    package: Option<&str>,
    bin: Option<&str>,
    resolved_pkg: Option<&str>,
    manifest_dir: Option<&PathBuf>,
) {
    // Clear any inherited attach URL so a stale value can't redirect the static
    // renderer to the wrong database; re-set below only when a live cluster is
    // discovered.
    cmd.env_remove(crate::serve::MANAGED_PG_ATTACH_URL_ENV);
    // When --bin selects a workspace member without -p, use the resolved package
    // name so the renderer shares that member's cluster, not the workspace root's.
    let effective_pkg = effective_package(package, bin, resolved_pkg);
    if let Some(pg) = crate::serve::managed_pg_env(effective_pkg) {
        cmd.env(crate::serve::MANAGED_PG_DATA_DIR_ENV, &pg.data_dir);
        if let Some(url) = pg.attach_url {
            cmd.env(crate::serve::MANAGED_PG_ATTACH_URL_ENV, url);
        }
    }
    // Mirror cargo's profile selection so dev builds skip production-only
    // validation and release builds apply prod config overrides.
    // Users can override by setting AUTUMN_PROFILE explicitly.
    if std::env::var("AUTUMN_PROFILE").is_err() {
        cmd.env("AUTUMN_PROFILE", if debug { "dev" } else { "prod" });
    }
    // Pin CWD to the package directory so config loading and dist/ output are
    // relative to the correct project root when -p <package> points to a subdir.
    if let Some(dir) = manifest_dir {
        let cwd = std::env::current_dir().expect("current dir");
        if dir != &cwd {
            cmd.current_dir(dir);
        }
    }
}

/// The package a `-p`-less invocation actually selected, for the renderer.
///
/// `-p <package>` always wins; otherwise `--bin <app>` in a multi-package
/// workspace resolves to the package owning that bin (via [`find_binary`]),
/// and the renderer's cluster selection must follow that resolution. A
/// selector-free invocation keeps `None` here — the renderer's historical
/// workspace-root semantics — while the edge capsule build follows
/// `find_binary`'s resolution unconditionally (see the call in [`run`]).
fn effective_package<'a>(
    package: Option<&'a str>,
    bin: Option<&'a str>,
    resolved_pkg: Option<&'a str>,
) -> Option<&'a str> {
    package.or_else(|| bin.and(resolved_pkg))
}

/// Run the static build pipeline.
///
/// # Errors
///
/// A [`BuildError`] when a compile, the edge capsule or the static render
/// fails.
pub fn run(opts: &BuildOptions<'_>) -> Result<(), BuildError> {
    let BuildOptions {
        profile: build_profile,
        embed,
        edge,
        package,
        bin,
        features,
        ..
    } = *opts;
    let debug = build_profile.is_debug();
    eprintln!("\u{1F342} autumn build\n");

    // ── Diesel table width ───────────────────────────────────────────────────
    // A warning, never a stop: a table over 32 columns forces diesel's `64-column-tables` on the
    // whole graph, costing every diesel crate compile time and memory. The app may want that
    // table anyway, but should know the price. Checked before the compile so it is seen early.
    if let Some(warning) =
        crate::schema::width::format_build_warning(&crate::schema::width::scan(Path::new(".")))
    {
        eprintln!("{warning}\n");
    }

    let profile = if debug { "dev" } else { "release" };

    // ── Edge preflight (issue #1790) ─────────────────────────────────────────
    // Before any cargo invocation: the scan is pure source reading, so a flag/scan conflict
    // (`--edge` with nothing to compile) is reported in milliseconds, not after a full native
    // build. `run_edge_capsule_build` compiles the capsule later.
    let edge_scan = resolve_project_edge_scan(opts)?;
    // A warning, not a stop: the scan reads every file under `src/`, also one
    // that no `mod` declares. rustc stops a real case with the macro's error.
    if let Some(warning) = format_unsupported_warning(&edge_scan.unsupported()) {
        eprintln!("{warning}\n");
    }
    let plan =
        plan_edge_step(!edge_scan.is_empty(), edge, build_profile).map_err(BuildError::EdgePlan)?;
    // Check the WASI target before any cargo build. Without it, the capsule
    // step fails only after the full native build.
    if plan == EdgePlan::Build && !edge_target_installed() {
        return Err(BuildError::EdgeTargetMissing);
    }
    if plan == EdgePlan::SkipDebug {
        eprintln!(
            "note: {} #[edge] route(s) found; skipping the edge capsule in a debug build \
             (pass --edge to build it)\n",
            edge_scan.functions.len()
        );
    }

    // Embedding builds a self-contained binary, not a static site: it skips the static renderer
    // (which needs `#[static_get]` routes and runtime state), so dynamic-server apps get a
    // single binary without a database or pre-render step.
    if embed {
        build_embedded(opts, profile)?;
        if plan == EdgePlan::Build {
            let (binary, manifest_dir, resolved_pkg) = find_binary(debug, package, bin)?;
            build_capsule_with_asset_map(
                opts,
                (&binary, manifest_dir.as_ref(), resolved_pkg.as_deref()),
                &edge_scan,
                edge_capsule_features(features, true).as_deref(),
            )?;
        }
        return Ok(());
    }

    eprintln!("Compiling ({profile} profile)...");
    run_cargo(build_cargo_command(opts))?;

    // Resolve the selected package's directory before fingerprinting so that
    // when --bin selects a member of a workspace without -p, we fingerprint
    // that member's static/ tree rather than the workspace root's.
    let (binary, manifest_dir, resolved_pkg) = find_binary(debug, package, bin)?;

    // Release builds only. The runtime reads the manifest from disk, so fingerprinting after the
    // compile is fine, and the static renderer below then sees the hashed URLs.
    if !debug {
        eprintln!("\nFingerprinting static assets...");
        let static_dir = manifest_dir.as_deref().map_or_else(
            || std::path::Path::new("static").to_owned(),
            |d| d.join("static"),
        );
        fingerprint_assets_in(&static_dir);
    }

    // The edge capsule is built after the native binary and the fingerprint pass
    // but INDEPENDENTLY of the static renderer below: an app with `#[edge]`
    // routes and no `#[static_get]` routes must still get its capsule, and a
    // static-render failure must not silently drop it.
    if plan == EdgePlan::Build {
        // Follow find_binary's package resolution even without a selector: the capsule belongs to
        // the member whose sources were scanned. If that member lacks the bin, the missing-target
        // error names it.
        build_capsule_with_asset_map(
            opts,
            (&binary, manifest_dir.as_ref(), resolved_pkg.as_deref()),
            &edge_scan,
            features,
        )?;
    }

    eprintln!("\nRunning static renderer...\n");

    let mut cmd = Command::new(&binary);
    cmd.env(BUILD_STATIC_ENV, "1");
    if static_render_allows_empty(plan) {
        cmd.env(STATIC_ALLOW_EMPTY_ENV, "1");
    } else {
        // A value from the caller's environment must not hide a missing route.
        cmd.env_remove(STATIC_ALLOW_EMPTY_ENV);
    }
    apply_renderer_env(
        &mut cmd,
        debug,
        package,
        bin,
        resolved_pkg.as_deref(),
        manifest_dir.as_ref(),
    );
    let status = cmd.status().map_err(|source| AppBinaryError::Spawn {
        binary: binary.clone(),
        source,
    })?;

    if !status.success() {
        return Err(BuildError::StaticRender);
    }

    eprintln!("\n\u{1F342} Build complete!");
    Ok(())
}

/// Core fingerprinting implementation.
///
/// Accepts an explicit `static_dir` so both production code (which passes
/// `Path::new("static")` relative to CWD) and tests (which pass an absolute
/// temp-dir path) can exercise the same logic without changing the process CWD.
///
/// For each file `<static_dir>/css/autumn.css` the function:
/// 1. Computes the SHA-256 digest of its contents.
/// 2. Truncates the digest to 8 lowercase hex characters.
/// 3. Writes a copy named `<static_dir>/css/autumn.<hash8>.css`.
/// 4. Records `"css/autumn.css" -> "css/autumn.<hash8>.css"` in the manifest.
///
/// Existing fingerprinted copies recorded in the previous manifest are removed
/// first so stale hashes don't accumulate across builds.
fn fingerprint_assets_in(static_dir: &Path) {
    if !static_dir.exists() {
        return;
    }

    // Remove only the fingerprinted copies recorded in the previous manifest
    // so we never accidentally delete user-authored assets whose names happen
    // to match the `<stem>.<8hex>.<ext>` pattern (e.g. vendor.deadbeef.js).
    remove_previous_fingerprints(static_dir);

    let mut manifest_files: HashMap<String, String> = HashMap::new();
    collect_and_fingerprint(static_dir, static_dir, &mut manifest_files);

    let manifest = serde_json::json!({
        "version": "1",
        "files": manifest_files,
    });

    let manifest_path = static_dir.join(".autumn-manifest.json");
    match serde_json::to_string_pretty(&manifest) {
        Ok(json) => {
            if let Err(e) = std::fs::write(&manifest_path, json) {
                eprintln!("\u{2717} Failed to write asset manifest: {e}");
            } else {
                eprintln!(
                    "  \u{2713} Fingerprinted {} asset(s) \u{2192} {}",
                    manifest_files.len(),
                    manifest_path.display()
                );
            }
        }
        Err(e) => eprintln!("\u{2717} Failed to serialize asset manifest: {e}"),
    }
}

/// Walk `dir` recursively, hash each regular file, write a fingerprinted copy,
/// and record the mapping in `out`.
fn collect_and_fingerprint(root: &Path, dir: &Path, out: &mut HashMap<String, String>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("  \u{26A0} Could not read {}: {e}", dir.display());
            return;
        }
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let file_name = entry.file_name();
        let name_str = file_name.to_string_lossy();

        // Skip hidden files (the manifest itself, .DS_Store, etc.).
        if name_str.starts_with('.') {
            continue;
        }

        if path.is_dir() {
            collect_and_fingerprint(root, &path, out);
            continue;
        }

        // Skip files that already look fingerprinted (safety guard).
        if is_fingerprinted_filename(&name_str) {
            continue;
        }

        let contents = match std::fs::read(&path) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("  \u{26A0} Could not read {}: {e}", path.display());
                continue;
            }
        };

        let hash = {
            let mut hasher = Sha256::new();
            hasher.update(&contents);
            let result = hasher.finalize();
            hex::encode(&result[..4]) // 4 bytes = 8 hex chars
        };

        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let ext = path
            .extension()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let fp_name = if ext.is_empty() {
            format!("{stem}.{hash}")
        } else {
            format!("{stem}.{hash}.{ext}")
        };
        let fp_path = path.with_file_name(&fp_name);

        if let Err(e) = std::fs::write(&fp_path, &contents) {
            eprintln!("  \u{26A0} Could not write {}: {e}", fp_path.display());
            continue;
        }

        // Record logical path -> fingerprinted path (both relative to static/).
        if let (Ok(logical), Ok(fingerprinted)) =
            (path.strip_prefix(root), fp_path.strip_prefix(root))
        {
            out.insert(
                logical.to_string_lossy().replace('\\', "/"),
                fingerprinted.to_string_lossy().replace('\\', "/"),
            );
        }
    }
}

/// Delete only the fingerprinted copies that were written by the previous
/// build, identified by the values listed in `static/.autumn-manifest.json`.
///
/// This avoids accidentally removing user-authored assets whose filenames
/// happen to match the `<stem>.<8hex>.<ext>` pattern (e.g. `vendor.deadbeef.js`).
fn remove_previous_fingerprints(static_dir: &Path) {
    let manifest_path = static_dir.join(".autumn-manifest.json");
    let Ok(contents) = std::fs::read_to_string(&manifest_path) else {
        return; // No previous manifest — nothing to clean up.
    };
    let Ok(manifest) = serde_json::from_str::<serde_json::Value>(&contents) else {
        return;
    };
    let Some(files) = manifest["files"].as_object() else {
        return;
    };
    for fingerprinted_rel in files.values() {
        if let Some(rel) = fingerprinted_rel.as_str() {
            // This tool never writes traversal components; guard against a tampered manifest.
            if rel.contains("..") || Path::new(rel).is_absolute() {
                continue;
            }
            let fp_path = static_dir.join(rel);
            if fp_path.exists() {
                let _ = std::fs::remove_file(&fp_path);
            }
        }
    }
}

/// Returns `true` when `filename` matches either fingerprinted pattern:
/// - `<stem>.<8hex>.<ext>` for files with an extension
/// - `<stem>.<8hex>` for extensionless files (e.g. `CNAME`)
fn is_fingerprinted_filename(filename: &str) -> bool {
    let parts: Vec<&str> = filename.split('.').collect();
    let hash_candidate = match parts.len() {
        n if n >= 3 => parts[n - 2],
        2 => parts[1],
        _ => return false,
    };
    hash_candidate.len() == 8
        && hash_candidate
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Locate the compiled binary and its package manifest directory.
///
/// When `package` is `Some`, matches by package name directly.
/// Otherwise falls back to matching the package whose manifest is in
/// the current directory.
///
/// When `bin` is `Some`, it is used as the binary name directly instead of
/// resolving via `default-run` or target scanning — mirrors the `--bin` flag
/// passed to `cargo build`.
///
/// Returns `(binary_path, manifest_dir)` so the caller can set
/// `AUTUMN_MANIFEST_DIR` when the binary is run from a different CWD
/// (e.g. `autumn build -p reddit-clone` from the workspace root).
fn find_binary(
    debug: bool,
    package: Option<&str>,
    bin: Option<&str>,
) -> Result<BinaryLocation, BuildError> {
    let metadata = read_cargo_metadata()?;
    let cwd = current_dir()?;

    let (path, manifest_dir, pkg) =
        resolve_binary_from_metadata(&metadata, debug, package, bin, &cwd)
            .map_err(BuildError::Binary)?;
    // `build.target` moves the artifact under `<triple>/`; use Cargo's own path.
    Ok((crate::built_artifact::prefer_built(path), manifest_dir, pkg))
}

/// The binary, its package directory and its package name.
type BinaryLocation = (PathBuf, Option<PathBuf>, Option<String>);

/// Read `cargo metadata --no-deps` once, failing with a clear message when
/// the project's manifest cannot be read. Shared by the binary and
/// edge-capsule target resolvers so both see the same workspace view.
fn read_cargo_metadata() -> Result<serde_json::Value, AppBinaryError> {
    crate::routes::read_metadata(Command::new("cargo").args([
        "metadata",
        "--format-version=1",
        "--no-deps",
    ]))
}

/// Return `true` when `pkg`'s target list contains a binary named `bin_name`.
fn pkg_owns_bin(pkg: &serde_json::Value, bin_name: &str) -> bool {
    pkg["targets"].as_array().is_some_and(|ts| {
        ts.iter().any(|t| {
            t["name"].as_str() == Some(bin_name)
                && t["kind"]
                    .as_array()
                    .is_some_and(|ks| ks.iter().any(|k| k == "bin"))
        })
    })
}

fn resolve_binary_from_metadata(
    metadata: &serde_json::Value,
    debug: bool,
    package: Option<&str>,
    bin: Option<&str>,
    cwd: &Path,
) -> Result<(PathBuf, Option<PathBuf>, Option<String>), String> {
    let target_dir = metadata["target_directory"]
        .as_str()
        .ok_or("target_directory missing from cargo metadata")?;
    let packages = metadata["packages"]
        .as_array()
        .ok_or("packages missing from cargo metadata")?;

    let matching_packages: Vec<_> = package.map_or_else(
        || crate::dev::packages_under(packages, cwd),
        |pkg_name| {
            packages
                .iter()
                .filter(|pkg| pkg["name"].as_str() == Some(pkg_name))
                .collect()
        },
    );

    // With --bin and no -p, refuse when several packages own that binary: Cargo would build all
    // of them and warn about the output collision, and we would pair the first match's
    // manifest_dir with the last-written binary.
    if let (Some(explicit), None) = (bin, package) {
        let owners: Vec<&str> = matching_packages
            .iter()
            .filter(|pkg| pkg_owns_bin(pkg, explicit))
            .filter_map(|pkg| pkg["name"].as_str())
            .collect();
        if owners.len() > 1 {
            return Err(format!(
                "binary target '{explicit}' is defined in multiple packages: {}; \
                 use -p <package> to select one",
                owners.join(", ")
            ));
        }
    }

    let (bin_name, manifest_dir, resolved_pkg_name) = matching_packages
        .iter()
        .find_map(|pkg| {
            // --bin wins when the caller already knows which target to run.
            // Otherwise prefer `default-run` so packages with multiple binaries
            // always start the right one. Mirror the same logic as `dev.rs`.
            let name = if let Some(explicit) = bin {
                // Accept the package only if it owns the requested bin; otherwise several members
                // matching the CWD filter would all resolve to the first, with the wrong
                // manifest_dir.
                if !pkg_owns_bin(pkg, explicit) {
                    return None;
                }
                explicit.to_owned()
            } else if let Some(name) = pkg["default_run"].as_str() {
                name.to_owned()
            } else {
                pkg["targets"].as_array()?.iter().find_map(|t| {
                    let is_bin = t["kind"].as_array()?.iter().any(|k| k == "bin");
                    let name = t["name"].as_str()?;
                    // The edge capsule is a companion target, never the app: metadata order could
                    // otherwise hand it to the static renderer as the origin binary. --bin or
                    // default-run can still select it.
                    if is_bin && name != EDGE_BIN {
                        Some(name.to_owned())
                    } else {
                        None
                    }
                })?
            };
            let dir = pkg["manifest_path"]
                .as_str()
                .and_then(|p| Path::new(p).parent().map(PathBuf::from));
            let pkg_name = pkg["name"].as_str().map(ToOwned::to_owned);
            Some((name, dir, pkg_name))
        })
        .ok_or_else(|| {
            bin.map_or_else(
                || {
                    package.map_or_else(
                        || "no binary target found in current package".to_owned(),
                        |pkg_name| format!("no binary target found in package '{pkg_name}'"),
                    )
                },
                |explicit| {
                    package.map_or_else(
                        || format!("no binary target '{explicit}' found in current package"),
                        |pkg_name| {
                            format!("no binary target '{explicit}' found in package '{pkg_name}'")
                        },
                    )
                },
            )
        })?;

    let profile_dir = if debug { "debug" } else { "release" };
    let mut path = PathBuf::from(target_dir);
    path.push(profile_dir);
    path.push(bin_name);

    if cfg!(windows) {
        path.set_extension("exe");
    }

    Ok((path, manifest_dir, resolved_pkg_name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cargo_args(
        debug: bool,
        embed: bool,
        package: Option<&str>,
        bin: Option<&str>,
        extra_features: Option<&str>,
    ) -> Vec<String> {
        build_cargo_command(&BuildOptions {
            profile: BuildProfile::from_debug_flag(debug),
            embed,
            package,
            bin,
            features: extra_features,
            ..BuildOptions::default()
        })
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
    }

    fn cargo_args_auditable(debug: bool, embed: bool, auditable: bool) -> Vec<String> {
        build_cargo_command(&BuildOptions {
            profile: BuildProfile::from_debug_flag(debug),
            embed,
            auditable,
            ..BuildOptions::default()
        })
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
    }

    #[test]
    fn auditable_builds_go_through_the_cargo_auditable_subcommand() {
        // `cargo-auditable` engages wrapper mode only when `CARGO_AUDITABLE_ORIG_ARGS` is set,
        // which only `cargo auditable` does. Invoked any other way it exits 1 on cargo's first
        // `rustc -vV` probe.
        let args = cargo_args_auditable(false, false, true);
        assert_eq!(
            args.first().map(String::as_str),
            Some("auditable"),
            "auditable builds must run `cargo auditable build ...`: {args:?}"
        );
        assert_eq!(args.get(1).map(String::as_str), Some("build"));
        assert!(args.contains(&"--release".to_string()));
    }

    #[test]
    fn non_auditable_builds_are_unchanged() {
        let args = cargo_args_auditable(false, false, false);
        assert_eq!(args.first().map(String::as_str), Some("build"));
        assert!(!args.contains(&"auditable".to_string()));
    }

    #[test]
    fn auditable_applies_to_the_embed_phase_too() {
        // The embed path compiles TWICE; both must carry the dependency list,
        // or the shipped single binary is the un-instrumented one.
        let args = cargo_args_auditable(false, true, true);
        assert_eq!(args.first().map(String::as_str), Some("auditable"));
        assert!(args.windows(2).any(|w| w == ["--features", "embed-assets"]));
    }

    #[test]
    fn embed_build_enables_feature_in_release() {
        let args = cargo_args(false, true, None, None, None);
        assert!(args.contains(&"--release".to_string()));
        assert!(
            args.windows(2).any(|w| w == ["--features", "embed-assets"]),
            "embed build must enable the embed-assets feature: {args:?}"
        );
    }

    #[test]
    fn non_embed_build_omits_embed_feature() {
        let args = cargo_args(false, false, Some("blog"), None, None);
        assert!(
            !args.iter().any(|a| a.contains("embed-assets")),
            "non-embed build must not enable embed-assets: {args:?}"
        );
        assert!(args.windows(2).any(|w| w == ["-p", "blog"]));
    }

    #[test]
    fn edge_cargo_command_forwards_the_native_builds_features() {
        // A feature-gated edge route must be compiled into both lanes: the
        // capsule build receives exactly the feature set the native build got.
        let cmd = build_edge_cargo_command(Some("blog"), Some("blog/extra-routes"), None);
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(
            args.windows(2)
                .any(|w| w == ["--features", "blog/extra-routes"]),
            "the capsule build must receive the native build's features: {args:?}"
        );
        assert!(args.windows(2).any(|w| w == ["-p", "blog"]));
        assert!(args.windows(2).any(|w| w == ["--target", EDGE_TARGET]));
    }

    #[test]
    fn edge_cargo_command_passes_the_asset_map_or_clears_it() {
        let path = Path::new("/tmp/target/autumn/edge-asset-map.txt");
        let with = build_edge_cargo_command(None, None, Some(path));
        let envs: Vec<_> = with.get_envs().collect();
        assert!(
            envs.contains(&(
                std::ffi::OsStr::new(EDGE_ASSET_MAP_ENV),
                Some(path.as_os_str())
            )),
            "{envs:?}"
        );

        let without = build_edge_cargo_command(None, None, None);
        let envs: Vec<_> = without.get_envs().collect();
        assert!(
            envs.contains(&(std::ffi::OsStr::new(EDGE_ASSET_MAP_ENV), None)),
            "a shell value must not reach the capsule build: {envs:?}"
        );
    }

    #[test]
    fn an_asset_map_starts_with_its_header() {
        assert!(asset_map_is_valid("autumn-asset-map 1\n"));
        assert!(asset_map_is_valid(
            "autumn-asset-map 1\r\n/static/a.css\t/static/a.1.css\r\n"
        ));
        assert!(!asset_map_is_valid(""));
        assert!(!asset_map_is_valid("Listening on 0.0.0.0:3000\n"));
        assert!(!asset_map_is_valid("autumn-asset-map 1\nno-tab\n"));
    }

    #[test]
    fn a_process_that_exits_reports_its_status() {
        let mut ok = Command::new("cargo");
        ok.arg("--version").stdout(std::process::Stdio::null());
        assert!(run_with_timeout(&mut ok, std::time::Duration::from_secs(60)).unwrap());

        let mut failed = Command::new("cargo");
        failed
            .arg("no-such-subcommand-for-this-test")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        assert!(!run_with_timeout(&mut failed, std::time::Duration::from_secs(60)).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_process_past_its_limit_is_stopped() {
        let mut server = Command::new("sleep");
        server.arg("30");
        let start = std::time::Instant::now();
        assert!(!run_with_timeout(&mut server, std::time::Duration::from_millis(200)).unwrap());
        assert!(start.elapsed() < std::time::Duration::from_secs(10));
    }

    #[test]
    fn edge_cargo_command_omits_features_when_none_were_requested() {
        let cmd = build_edge_cargo_command(None, None, None);
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(
            !args.iter().any(|a| a == "--features"),
            "no --features flag without a request: {args:?}"
        );
    }

    #[test]
    fn effective_package_prefers_p_and_falls_back_to_the_bins_owner() {
        // -p always wins.
        assert_eq!(
            effective_package(Some("blog"), Some("app"), Some("wiki")),
            Some("blog")
        );
        // --bin without -p follows find_binary's package resolution.
        assert_eq!(
            effective_package(None, Some("app"), Some("wiki")),
            Some("wiki")
        );
        // No --bin means the resolution is irrelevant (cwd semantics apply).
        assert_eq!(effective_package(None, None, Some("wiki")), None);
    }

    #[test]
    fn extra_features_forwarded_to_cargo() {
        // Non-embed: only the extra feature is added.
        let args = cargo_args(
            false,
            false,
            None,
            None,
            Some("autumn-web/managed-pg-bundled"),
        );
        assert!(
            args.windows(2)
                .any(|w| w == ["--features", "autumn-web/managed-pg-bundled"]),
            "extra_features must be forwarded when embed is false: {args:?}"
        );
        assert!(
            !args.iter().any(|a| a.contains("embed-assets")),
            "embed-assets must not appear in non-embed build: {args:?}"
        );
    }

    #[test]
    fn extra_features_combined_with_embed_assets() {
        // Embed: extra feature is combined with embed-assets in one --features flag.
        let args = cargo_args(
            false,
            true,
            None,
            None,
            Some("autumn-web/managed-pg-bundled"),
        );
        assert!(
            args.windows(2)
                .any(|w| w == ["--features", "embed-assets,autumn-web/managed-pg-bundled"]),
            "embed + extra_features must produce a combined --features value: {args:?}"
        );
    }

    #[test]
    fn bin_arg_is_passed_to_cargo() {
        let args = cargo_args(false, true, Some("blog"), Some("blog-server"), None);
        assert!(
            args.windows(2).any(|w| w == ["--bin", "blog-server"]),
            "--bin must be forwarded to cargo: {args:?}"
        );
        assert!(args.windows(2).any(|w| w == ["-p", "blog"]));
    }

    // ── Edge capsule (issue #1790) ───────────────────────────────────────────

    fn edge_cargo_args(package: Option<&str>) -> Vec<String> {
        build_edge_cargo_command(package, None, None)
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn edge_cargo_command_targets_wasi_release_capsule_bin() {
        let args = edge_cargo_args(None);
        assert_eq!(
            args,
            vec![
                "build",
                "--target",
                "wasm32-wasip1",
                "--release",
                "--bin",
                "edge-capsule"
            ],
            "edge build must target wasm32-wasip1 in release: {args:?}"
        );
    }

    #[test]
    fn edge_cargo_command_forwards_package() {
        let args = edge_cargo_args(Some("blog"));
        assert!(args.windows(2).any(|w| w == ["-p", "blog"]), "{args:?}");
        assert!(
            args.windows(2).any(|w| w == ["--bin", "edge-capsule"]),
            "{args:?}"
        );
    }

    #[test]
    fn edge_target_probe_requires_the_libdir_to_exist() {
        // `rustc --print target-libdir` prints a path for any *known* triple,
        // installed or not — only the directory's existence proves the std
        // library is there.
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        assert!(edge_target_installed_from_probe(true, dir.path()));
        assert!(!edge_target_installed_from_probe(true, &missing));
        assert!(!edge_target_installed_from_probe(false, dir.path()));
    }

    #[test]
    fn rustup_installed_list_is_parsed() {
        assert!(rustup_list_has_edge_target(
            "wasm32-wasip1\nx86_64-unknown-linux-gnu\n"
        ));
        assert!(!rustup_list_has_edge_target("x86_64-unknown-linux-gnu\n"));
        // A near-miss triple must not count.
        assert!(!rustup_list_has_edge_target("wasm32-wasip2\n"));
    }

    #[test]
    fn edge_plan_release_build_with_routes_compiles_capsule() {
        assert_eq!(
            plan_edge_step(true, EdgeRequest::Auto, BuildProfile::Release),
            Ok(EdgePlan::Build)
        );
    }

    #[test]
    fn edge_plan_debug_build_skips_with_a_note_unless_flagged() {
        assert_eq!(
            plan_edge_step(true, EdgeRequest::Auto, BuildProfile::Debug),
            Ok(EdgePlan::SkipDebug)
        );
        assert_eq!(
            plan_edge_step(true, EdgeRequest::Forced, BuildProfile::Debug),
            Ok(EdgePlan::Build)
        );
    }

    #[test]
    fn edge_plan_without_routes_skips_silently() {
        assert_eq!(
            plan_edge_step(false, EdgeRequest::Auto, BuildProfile::Release),
            Ok(EdgePlan::Skip)
        );
    }

    #[test]
    fn edge_plan_flag_without_routes_is_an_actionable_error() {
        assert_eq!(
            plan_edge_step(false, EdgeRequest::Forced, BuildProfile::Release),
            Err(EDGE_NO_ROUTES_ERROR)
        );
        assert!(EDGE_NO_ROUTES_ERROR.contains("edge_routes![]"));
    }

    /// An embed build gets the same features as the native embed build, so
    /// a route gated on `embed-assets` is in both lanes (#1790).
    #[test]
    fn edge_capsule_features_add_embed_assets_for_an_embed_build() {
        assert_eq!(edge_capsule_features(None, false), None);
        assert_eq!(
            edge_capsule_features(Some("a,b"), false),
            Some("a,b".to_owned())
        );
        assert_eq!(
            edge_capsule_features(None, true),
            Some("embed-assets".to_owned())
        );
        assert_eq!(
            edge_capsule_features(Some("a,b"), true),
            Some("embed-assets,a,b".to_owned())
        );
    }

    /// `--embed` must add `embed-assets` to the edge scan's requested
    /// features, the same feature `build_cargo_command` unconditionally adds
    /// to the real `cargo build` invocation — otherwise a sole
    /// `#[cfg(feature = "embed-assets")] #[edge]` handler looks scanned-out,
    /// `plan_edge_step` sees no edge routes, and the embed build makes no
    /// capsule for it (Codex review on #2739, round 10, P1).
    #[test]
    fn embed_adds_the_embed_assets_feature_to_the_edge_scan() {
        let requested = edge_scan_requested_features(None, true);
        assert_eq!(requested, vec!["embed-assets"]);
    }

    #[test]
    fn non_embed_does_not_add_the_embed_assets_feature_to_the_edge_scan() {
        let requested = edge_scan_requested_features(None, false);
        assert!(requested.is_empty());
    }

    #[test]
    fn embed_combines_with_explicitly_requested_features_for_the_edge_scan() {
        let requested = edge_scan_requested_features(Some("a,b"), true);
        assert_eq!(requested, vec!["a", "b", "embed-assets"]);
    }

    fn capsule_metadata(with_capsule_bin: bool) -> serde_json::Value {
        let mut targets = vec![serde_json::json!({"name": "blog", "kind": ["bin"]})];
        if with_capsule_bin {
            targets.push(serde_json::json!({"name": "edge-capsule", "kind": ["bin"]}));
        }
        serde_json::json!({
            "target_directory": "/tmp/target",
            "packages": [{
                "name": "blog",
                "manifest_path": "/projects/blog/Cargo.toml",
                "targets": targets,
            }]
        })
    }

    #[test]
    fn resolve_edge_capsule_points_at_the_wasm_artifact() {
        let capsule = resolve_edge_capsule_from_metadata(
            &capsule_metadata(true),
            Some("blog"),
            Path::new("/projects"),
        )
        .unwrap();
        assert_eq!(
            capsule.artifact,
            PathBuf::from("/tmp/target/wasm32-wasip1/release/edge-capsule.wasm")
        );
        assert_eq!(capsule.package, "blog");
    }

    #[test]
    fn resolve_edge_capsule_matches_by_cwd_without_package_flag() {
        let capsule = resolve_edge_capsule_from_metadata(
            &capsule_metadata(true),
            None,
            Path::new("/projects/blog"),
        )
        .unwrap();
        assert_eq!(capsule.package, "blog");
    }

    #[test]
    fn missing_capsule_bin_prints_the_file_to_create() {
        let error = resolve_edge_capsule_from_metadata(
            &capsule_metadata(false),
            Some("blog"),
            Path::new("/projects"),
        )
        .unwrap_err();
        assert!(error.contains("src/bin/edge-capsule.rs"), "{error}");
        assert!(error.contains("fn main() {"), "{error}");
        assert!(
            error.contains("autumn_edge::serve(blog::handlers::edge_routes());"),
            "the snippet must name the resolved crate: {error}"
        );
    }

    #[test]
    fn edge_success_line_names_routes_artifact_and_size() {
        let line = format_edge_success(
            &["greet", "note"],
            Path::new("/tmp/target/wasm32-wasip1/release/edge-capsule.wasm"),
            Some(2048),
        );
        assert_eq!(
            line,
            "\u{1F342} Edge capsule: 2 route(s) (greet, note) \
             \u{2192} /tmp/target/wasm32-wasip1/release/edge-capsule.wasm (2 KB)"
        );
    }

    #[test]
    fn edge_success_line_tolerates_an_unreadable_artifact() {
        let line = format_edge_success(&["greet"], Path::new("edge-capsule.wasm"), None);
        assert!(line.contains("(size unknown)"), "{line}");
    }

    #[test]
    fn unregistered_warning_names_every_handler() {
        let scan = crate::edge_scan::scan_sources(&[(
            "src/routes.rs",
            "#[edge]\nfn greet() {}\n#[edge]\nfn stats() {}\nfn wire() { edge_routes![greet]; }",
        )]);
        let warning = format_unregistered_warning(&scan.unregistered());
        assert!(warning.contains("stats @ src/routes.rs:4"), "{warning}");
        assert!(!warning.contains("greet @"), "{warning}");
        assert!(warning.contains("edge_routes![]"), "{warning}");
    }

    #[test]
    fn only_an_edge_build_lets_the_static_renderer_find_no_routes() {
        assert!(static_render_allows_empty(EdgePlan::Build));
        assert!(!static_render_allows_empty(EdgePlan::Skip));
        assert!(!static_render_allows_empty(EdgePlan::SkipDebug));
    }

    #[test]
    fn unsupported_warning_names_the_route_the_reason_and_the_fix() {
        let scan = crate::edge_scan::scan_sources(&[(
            "src/routes.rs",
            "#[edge]\nfn ok() {}\n#[post(\"/x\")]\n#[edge]\nfn write() {}",
        )]);
        assert!(format_unsupported_warning(&[]).is_none());
        let error = format_unsupported_warning(&scan.unsupported()).expect("one route");
        assert!(error.contains("1 #[edge] route(s)"), "{error}");
        assert!(
            error.contains("write @ src/routes.rs:5: #[post]"),
            "{error}"
        );
        assert!(!error.contains("ok @"), "{error}");
        assert!(error.contains("Remove #[edge]"), "{error}");
    }

    fn expected_binary(path: &str) -> PathBuf {
        let mut p = PathBuf::from(path);
        if cfg!(windows) {
            p.set_extension("exe");
        }
        p
    }

    fn sample_metadata(target_dir: &str, pkg_name: &str, manifest_dir: &str) -> serde_json::Value {
        serde_json::json!({
            "target_directory": target_dir,
            "packages": [{
                "name": pkg_name,
                "manifest_path": format!("{manifest_dir}/Cargo.toml"),
                "targets": [{
                    "name": pkg_name,
                    "kind": ["bin"],
                    "src_path": format!("{manifest_dir}/src/main.rs")
                }]
            }]
        })
    }

    #[test]
    fn resolve_binary_prefers_the_package_in_cwd_over_a_member_below_it() {
        // `autumn new --ui`: Cargo can list the `-ui` member first.
        let metadata = serde_json::json!({
            "target_directory": "/tmp/target",
            "packages": [
                {
                    "name": "shop-ui",
                    "manifest_path": "/projects/shop/shop-ui/Cargo.toml",
                    "targets": [{"name": "shop-ui", "kind": ["bin"]}]
                },
                {
                    "name": "shop",
                    "manifest_path": "/projects/shop/Cargo.toml",
                    "targets": [{"name": "shop", "kind": ["bin"]}]
                }
            ]
        });
        let (bin, manifest_dir, pkg) =
            resolve_binary_from_metadata(&metadata, false, None, None, Path::new("/projects/shop"))
                .unwrap();
        assert!(bin.to_string_lossy().contains("release"), "{bin:?}");
        assert_eq!(bin.file_stem().unwrap(), "shop");
        assert_eq!(manifest_dir, Some(PathBuf::from("/projects/shop")));
        assert_eq!(pkg.as_deref(), Some("shop"));
    }

    #[test]
    fn resolve_binary_by_package_name() {
        let metadata = sample_metadata("/tmp/target", "hello", "/projects/hello");
        let (bin, manifest_dir, _) = resolve_binary_from_metadata(
            &metadata,
            true,
            Some("hello"),
            None,
            Path::new("/projects"),
        )
        .unwrap();
        assert_eq!(bin, expected_binary("/tmp/target/debug/hello"));
        assert_eq!(manifest_dir, Some(PathBuf::from("/projects/hello")));
    }

    #[test]
    fn resolve_binary_by_cwd() {
        let metadata = sample_metadata("/tmp/target", "hello", "/projects/hello");
        let (bin, manifest_dir, _) =
            resolve_binary_from_metadata(&metadata, true, None, None, Path::new("/projects/hello"))
                .unwrap();
        assert_eq!(bin, expected_binary("/tmp/target/debug/hello"));
        assert_eq!(manifest_dir, Some(PathBuf::from("/projects/hello")));
    }

    #[test]
    fn resolve_binary_uses_release_profile() {
        let metadata = sample_metadata("/tmp/target", "hello", "/projects/hello");
        let (bin, _, _) = resolve_binary_from_metadata(
            &metadata,
            false,
            Some("hello"),
            None,
            Path::new("/projects"),
        )
        .unwrap();
        assert_eq!(bin, expected_binary("/tmp/target/release/hello"));
    }

    #[test]
    fn resolve_binary_reports_missing_package() {
        let metadata = sample_metadata("/tmp/target", "hello", "/projects/hello");
        let result = resolve_binary_from_metadata(
            &metadata,
            true,
            Some("missing"),
            None,
            Path::new("/projects"),
        );
        assert!(result.unwrap_err().contains("package 'missing'"));
    }

    #[test]
    fn resolve_binary_reports_missing_targets() {
        let metadata = serde_json::json!({
            "target_directory": "/tmp/target",
            "packages": [{
                "name": "hello",
                "manifest_path": "/projects/hello/Cargo.toml",
                "targets": []
            }]
        });

        let result = resolve_binary_from_metadata(
            &metadata,
            true,
            Some("hello"),
            None,
            Path::new("/projects"),
        );
        assert!(result.unwrap_err().contains("package 'hello'"));
    }

    #[test]
    fn resolve_binary_never_falls_back_to_the_edge_capsule() {
        // Metadata orders `edge-capsule` first; the implicit fallback must
        // still pick the app's own bin — launching the capsule as the static
        // renderer would block on stdin instead of rendering.
        let metadata = serde_json::json!({
            "target_directory": "/tmp/target",
            "packages": [{
                "name": "greeting",
                "manifest_path": "/projects/greeting/Cargo.toml",
                "targets": [
                    { "name": "edge-capsule", "kind": ["bin"], "src_path": "/projects/greeting/src/bin/edge-capsule.rs" },
                    { "name": "greeting", "kind": ["bin"], "src_path": "/projects/greeting/src/main.rs" }
                ]
            }]
        });
        let (bin, _, _) = resolve_binary_from_metadata(
            &metadata,
            true,
            Some("greeting"),
            None,
            Path::new("/projects"),
        )
        .unwrap();
        assert_eq!(bin, expected_binary("/tmp/target/debug/greeting"));

        // Explicitly asking for the capsule bin still works.
        let (bin, _, _) = resolve_binary_from_metadata(
            &metadata,
            true,
            Some("greeting"),
            Some("edge-capsule"),
            Path::new("/projects"),
        )
        .unwrap();
        assert_eq!(bin, expected_binary("/tmp/target/debug/edge-capsule"));
    }

    #[test]
    fn resolve_binary_prefers_default_run_over_first_target() {
        let metadata = serde_json::json!({
            "target_directory": "/tmp/target",
            "packages": [{
                "name": "todo-app",
                "manifest_path": "/projects/todo-app/Cargo.toml",
                "default_run": "todo-app",
                "targets": [
                    { "name": "seed", "kind": ["bin"], "src_path": "/projects/todo-app/src/bin/seed.rs" },
                    { "name": "todo-app", "kind": ["bin"], "src_path": "/projects/todo-app/src/main.rs" }
                ]
            }]
        });
        let (bin, _, _) = resolve_binary_from_metadata(
            &metadata,
            true,
            Some("todo-app"),
            None,
            Path::new("/projects"),
        )
        .unwrap();
        assert_eq!(bin, expected_binary("/tmp/target/debug/todo-app"));
    }

    #[test]
    fn resolve_binary_explicit_bin_overrides_default_run() {
        // --bin wins over default-run so the static renderer runs the requested target.
        let metadata = serde_json::json!({
            "target_directory": "/tmp/target",
            "packages": [{
                "name": "todo-app",
                "manifest_path": "/projects/todo-app/Cargo.toml",
                "default_run": "todo-app",
                "targets": [
                    { "name": "seed", "kind": ["bin"], "src_path": "/projects/todo-app/src/bin/seed.rs" },
                    { "name": "todo-app", "kind": ["bin"], "src_path": "/projects/todo-app/src/main.rs" }
                ]
            }]
        });
        let (bin, _, _) = resolve_binary_from_metadata(
            &metadata,
            true,
            Some("todo-app"),
            Some("seed"),
            Path::new("/projects"),
        )
        .unwrap();
        assert_eq!(bin, expected_binary("/tmp/target/debug/seed"));
    }

    #[test]
    fn resolve_binary_bin_picks_correct_workspace_member() {
        // Without -p, autumn build --bin web from a workspace root must pick the
        // member that actually owns bin "web", not just the first CWD-matching member.
        let metadata = serde_json::json!({
            "target_directory": "/workspace/target",
            "packages": [
                {
                    "name": "app-a",
                    "manifest_path": "/workspace/app-a/Cargo.toml",
                    "targets": [{ "name": "server", "kind": ["bin"], "src_path": "/workspace/app-a/src/main.rs" }]
                },
                {
                    "name": "app-b",
                    "manifest_path": "/workspace/app-b/Cargo.toml",
                    "targets": [{ "name": "web", "kind": ["bin"], "src_path": "/workspace/app-b/src/main.rs" }]
                }
            ]
        });
        // Both members are under the CWD (/workspace); --bin web belongs to app-b.
        let (bin, manifest_dir, _) = resolve_binary_from_metadata(
            &metadata,
            true,
            None,
            Some("web"),
            Path::new("/workspace"),
        )
        .unwrap();
        assert_eq!(bin, expected_binary("/workspace/target/debug/web"));
        assert_eq!(
            manifest_dir,
            Some(PathBuf::from("/workspace/app-b")),
            "--bin web must resolve to app-b's manifest_dir, not app-a's"
        );
    }

    #[test]
    fn resolve_binary_bin_ambiguous_across_workspace_members_errors() {
        // When two workspace members expose the same binary name and no -p is
        // given, cargo would produce an output-filename collision; autumn must
        // reject the request so the user is told to pass -p.
        let metadata = serde_json::json!({
            "target_directory": "/workspace/target",
            "packages": [
                {
                    "name": "app-a",
                    "manifest_path": "/workspace/app-a/Cargo.toml",
                    "targets": [{ "name": "web", "kind": ["bin"], "src_path": "/workspace/app-a/src/main.rs" }]
                },
                {
                    "name": "app-b",
                    "manifest_path": "/workspace/app-b/Cargo.toml",
                    "targets": [{ "name": "web", "kind": ["bin"], "src_path": "/workspace/app-b/src/main.rs" }]
                }
            ]
        });
        let result = resolve_binary_from_metadata(
            &metadata,
            false,
            None,
            Some("web"),
            Path::new("/workspace"),
        );
        let err = result.unwrap_err();
        assert!(
            err.contains("web") && err.contains("app-a") && err.contains("app-b"),
            "error must name the binary and the conflicting packages so the user \
             knows to add -p; got: {err}"
        );
        assert!(
            err.contains("-p"),
            "error must suggest -p <package> to disambiguate; got: {err}"
        );
    }

    #[test]
    fn resolve_binary_bin_not_in_any_member_errors() {
        let metadata = serde_json::json!({
            "target_directory": "/tmp/target",
            "packages": [{
                "name": "app-a",
                "manifest_path": "/workspace/app-a/Cargo.toml",
                "targets": [{ "name": "server", "kind": ["bin"], "src_path": "/workspace/app-a/src/main.rs" }]
            }]
        });
        let result = resolve_binary_from_metadata(
            &metadata,
            true,
            None,
            Some("missing-bin"),
            Path::new("/workspace"),
        );
        assert!(
            result.unwrap_err().contains("missing-bin"),
            "error must name the missing binary target"
        );
    }

    #[test]
    fn resolve_binary_returns_manifest_dir_for_workspace_package() {
        let metadata = serde_json::json!({
            "target_directory": "/workspace/target",
            "packages": [{
                "name": "reddit-clone",
                "manifest_path": "/workspace/examples/reddit-clone/Cargo.toml",
                "targets": [{ "name": "reddit-clone", "kind": ["bin"], "src_path": "/workspace/examples/reddit-clone/src/main.rs" }]
            }]
        });
        // Simulates: `autumn build -p reddit-clone` from workspace root
        let (bin, manifest_dir, _) = resolve_binary_from_metadata(
            &metadata,
            false,
            Some("reddit-clone"),
            None,
            Path::new("/workspace"),
        )
        .unwrap();
        assert_eq!(
            bin,
            expected_binary("/workspace/target/release/reddit-clone")
        );
        assert_eq!(
            manifest_dir,
            Some(PathBuf::from("/workspace/examples/reddit-clone"))
        );
    }

    #[test]
    fn resolve_binary_returns_pkg_name_for_bin_without_package() {
        // When --bin selects a workspace member without -p, the resolved package name
        // must be returned so managed_pg_env can namespace to the member rather than
        // the workspace root's CWD-derived identity.
        let metadata = serde_json::json!({
            "target_directory": "/workspace/target",
            "packages": [
                {
                    "name": "api",
                    "manifest_path": "/workspace/api/Cargo.toml",
                    "targets": [{ "name": "api-server", "kind": ["bin"], "src_path": "/workspace/api/src/main.rs" }]
                },
                {
                    "name": "web",
                    "manifest_path": "/workspace/web/Cargo.toml",
                    "targets": [{ "name": "web-server", "kind": ["bin"], "src_path": "/workspace/web/src/main.rs" }]
                }
            ]
        });
        let (bin, manifest_dir, resolved_pkg) = resolve_binary_from_metadata(
            &metadata,
            false,
            None,
            Some("api-server"),
            Path::new("/workspace"),
        )
        .unwrap();
        assert_eq!(bin, expected_binary("/workspace/target/release/api-server"));
        assert_eq!(manifest_dir, Some(PathBuf::from("/workspace/api")));
        assert_eq!(
            resolved_pkg,
            Some("api".to_owned()),
            "--bin without -p must return the resolved package name for managed-PG namespacing"
        );
    }

    #[test]
    fn fingerprint_detection_positive() {
        assert!(is_fingerprinted_filename("autumn.a1b2c3d4.css"));
        assert!(is_fingerprinted_filename("app.00000000.js"));
        assert!(is_fingerprinted_filename("logo.deadbeef.png"));
        // extensionless fingerprinted files (e.g. CNAME -> CNAME.<hash>)
        assert!(is_fingerprinted_filename("CNAME.a1b2c3d4"));
        assert!(is_fingerprinted_filename("robots.deadbeef"));
    }

    #[test]
    fn fingerprint_detection_negative() {
        assert!(!is_fingerprinted_filename("autumn.css"));
        assert!(!is_fingerprinted_filename("htmx.min.js"));
        // hash too short
        assert!(!is_fingerprinted_filename("autumn.abc.css"));
        // hash too long
        assert!(!is_fingerprinted_filename("autumn.a1b2c3d4e5.css"));
        // uppercase hex not accepted
        assert!(!is_fingerprinted_filename("autumn.A1B2C3D4.css"));
        // non-hex chars
        assert!(!is_fingerprinted_filename("autumn.zzzzzzzz.css"));
        // bare name with no dot
        assert!(!is_fingerprinted_filename("CNAME"));
    }

    #[test]
    fn run_cargo_succeeds_on_zero_exit() {
        // `cargo build --help` exits 0 and accepts the added `--message-format`.
        let mut cmd = Command::new("cargo");
        cmd.args(["build", "--help"]);
        run_cargo(cmd).expect("cargo build --help");
    }

    // `false` is a Unix command.
    #[cfg(unix)]
    #[test]
    fn run_cargo_fails_on_a_failed_cargo() {
        assert!(matches!(
            run_cargo(Command::new("false")),
            Err(AppBinaryError::BuildFailed)
        ));
    }

    #[test]
    fn run_cargo_fails_on_a_missing_cargo() {
        assert!(matches!(
            run_cargo(Command::new("/nonexistent/cargo")),
            Err(AppBinaryError::BuildSpawn(_))
        ));
    }

    #[test]
    fn build_errors_keep_their_messages() {
        let not_registered = BuildError::EdgeNotRegistered {
            count: 2,
            names: "a, b".to_owned(),
        };
        assert_eq!(
            Exit::from(not_registered).message(),
            Some(
                "\n\u{2717} found 2 #[edge] handler(s) but none are registered with \
                 edge_routes![]; the capsule would serve nothing.\n  Register them \
                 (`edge_routes![a, b]`) and pass the result to autumn_edge::serve() in \
                 src/bin/edge-capsule.rs."
            )
        );
        assert_eq!(
            BuildError::EdgeCapsule("no target".to_owned()).to_string(),
            "\n\u{2717} no target"
        );
        assert_eq!(
            BuildError::EdgePlan(EDGE_NO_ROUTES_ERROR).to_string(),
            format!("\u{2717} {EDGE_NO_ROUTES_ERROR}")
        );
        let missing = BuildError::EdgeTargetMissing.to_string();
        assert!(missing.starts_with(&format!("\u{2717} the `{EDGE_TARGET}` target")));
        assert!(missing.ends_with(EDGE_TARGET_HINT));
        let failed = Exit::from(BuildError::App(AppBinaryError::BuildFailed));
        assert_eq!(failed.message(), Some("\u{2717} Compilation failed"));
        assert_eq!(Exit::from(BuildError::StaticRender).code(), 1);
    }

    #[test]
    fn apply_renderer_env_removes_pg_attach_url_unconditionally() {
        let mut cmd = Command::new("echo");
        apply_renderer_env(&mut cmd, false, None, None, None, None);
        let removed = cmd.get_envs().any(|(k, v)| {
            k.to_str() == Some(crate::serve::MANAGED_PG_ATTACH_URL_ENV) && v.is_none()
        });
        assert!(
            removed,
            "MANAGED_PG_ATTACH_URL must be removed from env regardless of managed-PG state"
        );
    }

    #[test]
    fn apply_renderer_env_sets_autumn_profile_when_absent() {
        if std::env::var("AUTUMN_PROFILE").is_ok() {
            // Parent env already has it; helper intentionally won't override it.
            return;
        }
        let find_profile = |cmd: &Command| -> Option<String> {
            cmd.get_envs().find_map(|(k, v)| {
                if k.to_str() == Some("AUTUMN_PROFILE") {
                    v.and_then(|s| s.to_str().map(str::to_owned))
                } else {
                    None
                }
            })
        };
        let mut cmd_debug = Command::new("echo");
        apply_renderer_env(&mut cmd_debug, true, None, None, None, None);
        assert_eq!(
            find_profile(&cmd_debug).as_deref(),
            Some("dev"),
            "debug=true must set AUTUMN_PROFILE=dev when not already in env"
        );

        let mut cmd_release = Command::new("echo");
        apply_renderer_env(&mut cmd_release, false, None, None, None, None);
        assert_eq!(
            find_profile(&cmd_release).as_deref(),
            Some("prod"),
            "debug=false must set AUTUMN_PROFILE=prod when not already in env"
        );
    }

    #[test]
    fn apply_renderer_env_pins_current_dir_when_manifest_differs_from_cwd() {
        use tempfile::TempDir;
        let tmp = TempDir::new().unwrap();
        let manifest_dir = tmp.path().to_path_buf();
        let cwd = std::env::current_dir().unwrap();
        if manifest_dir == cwd {
            return; // extremely unlikely, but guard anyway
        }
        let mut cmd = Command::new("echo");
        apply_renderer_env(&mut cmd, false, None, None, None, Some(&manifest_dir));
        assert_eq!(
            cmd.get_current_dir(),
            Some(manifest_dir.as_path()),
            "current_dir must be pinned to manifest_dir when it differs from cwd"
        );
    }

    #[test]
    fn apply_renderer_env_effective_pkg_prefers_package_over_resolved() {
        // With both --package and --bin supplied, the call must not panic and must still clear an
        // inherited attach URL.
        let mut cmd = Command::new("echo");
        apply_renderer_env(
            &mut cmd,
            false,
            Some("my-pkg"),
            Some("my-bin"),
            Some("resolved"),
            None,
        );
        let removed = cmd.get_envs().any(|(k, v)| {
            k.to_str() == Some(crate::serve::MANAGED_PG_ATTACH_URL_ENV) && v.is_none()
        });
        assert!(removed);
    }

    #[test]
    fn fingerprint_static_assets_writes_manifest_and_copies() {
        use tempfile::TempDir;

        let tmp = TempDir::new().unwrap();
        let static_dir = tmp.path().join("static");
        let css_dir = static_dir.join("css");
        std::fs::create_dir_all(&css_dir).unwrap();

        let css_content = b"body { color: red; }";
        std::fs::write(css_dir.join("autumn.css"), css_content).unwrap();

        // An absolute path keeps the test off the process-global CWD, which other tests race on.
        fingerprint_assets_in(&static_dir);

        let manifest_path = static_dir.join(".autumn-manifest.json");
        assert!(manifest_path.exists(), "manifest must be written");

        let manifest: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();

        let files = manifest["files"].as_object().unwrap();
        assert_eq!(files.len(), 1, "one asset fingerprinted");

        let fp = files["css/autumn.css"].as_str().unwrap();
        assert!(
            fp.starts_with("css/autumn."),
            "fingerprinted path has correct prefix"
        );
        assert!(
            std::path::Path::new(fp)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("css")),
            "fingerprinted path has correct extension"
        );

        assert!(
            static_dir.join(fp).exists(),
            "fingerprinted copy must be written: {fp}"
        );
    }
}
