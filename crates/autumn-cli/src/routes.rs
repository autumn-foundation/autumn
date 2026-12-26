//! `autumn routes` -- list mounted routes without booting the dev server.
//!
//! Compiles the target binary (debug profile), runs it with
//! `AUTUMN_DUMP_ROUTES=1`, and parses the JSON route listing from its
//! stdout. Applies any user-requested filters, then displays the result
//! as either a human-readable table or machine-readable JSON.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::exit::Exit;
use crate::text_width::display_width;

pub mod usage;

/// Why the app binary could not be built, found or run in a dump mode.
#[derive(Debug, thiserror::Error)]
pub enum AppBinaryError {
    /// `cargo build` could not start.
    #[error("Failed to run cargo build: {0}")]
    BuildSpawn(#[source] std::io::Error),
    /// `cargo build` ran and failed. Cargo has printed why.
    #[error("Compilation failed")]
    BuildFailed,
    /// `cargo metadata` could not start.
    #[error("Failed to run cargo metadata: {0}")]
    MetadataSpawn(#[source] std::io::Error),
    /// `cargo metadata` ran and failed.
    #[error("Failed to read cargo metadata\n{stderr}")]
    MetadataFailed {
        /// What `cargo metadata` printed on stderr.
        stderr: String,
    },
    /// `cargo metadata` printed something that is not JSON.
    #[error("Failed to parse cargo metadata: {0}")]
    MetadataParse(#[source] serde_json::Error),
    /// The working directory cannot be read.
    #[error("Failed to read the current directory: {0}")]
    CurrentDir(#[source] std::io::Error),
    /// The metadata names no binary that fits the selection.
    #[error(transparent)]
    Lookup(#[from] BinaryLookupError),
    /// The binary could not start.
    #[error("Failed to run {}: {source}", binary.display())]
    Spawn {
        /// The binary.
        binary: PathBuf,
        /// Why it did not start.
        #[source]
        source: std::io::Error,
    },
    /// The binary ran in a dump mode and exited non-zero.
    #[error("Binary exited with status {status} while dumping {what}")]
    DumpFailed {
        /// How it exited.
        status: std::process::ExitStatus,
        /// What was dumped, for example `the architecture graph`.
        what: String,
    },
}

impl From<AppBinaryError> for Exit {
    fn from(error: AppBinaryError) -> Self {
        let code = match &error {
            AppBinaryError::DumpFailed { status, .. } => Self::child(*status).code(),
            _ => 1,
        };
        Self::failure(format!("\u{2717} {error}")).with_code(code)
    }
}

/// Why `cargo metadata` names no single binary for the selection.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum BinaryLookupError {
    /// A field cargo always writes is not there.
    #[error("{0} missing from cargo metadata")]
    MissingField(&'static str),
    /// `--bin` names no binary of the package.
    #[error("package '{package}' has no binary named '{bin}' (available: {})", available.join(", "))]
    NoSuchBin {
        /// The package.
        package: String,
        /// The `--bin` name.
        bin: String,
        /// The binaries the package has.
        available: Vec<String>,
    },
    /// The package has several binaries and no `--bin` picks one.
    #[error("package '{package}' has multiple binary targets ({}); use --bin to select one", bins.join(", "))]
    SeveralBins {
        /// The package.
        package: String,
        /// Its binaries.
        bins: Vec<String>,
    },
    /// Several packages have a binary and no `--package` picks one.
    #[error("multiple binary packages found in workspace ({}); use -p / --package to select one", packages.join(", "))]
    SeveralPackages {
        /// The packages.
        packages: Vec<String>,
    },
    /// Nothing that fits has a binary.
    #[error("no binary target found in {}", package.as_ref().map_or_else(|| "current package".to_owned(), |name| format!("package '{name}'")))]
    NoBinary {
        /// The `--package` name, if one was given.
        package: Option<String>,
    },
}

/// Why `autumn routes` failed.
#[derive(Debug, thiserror::Error)]
pub enum RoutesError {
    /// The app could not be built or run.
    #[error(transparent)]
    App(#[from] AppBinaryError),
    /// The app printed a route listing that is not JSON.
    #[error("Failed to parse route listing JSON: {source}\nRaw output: {raw}")]
    Listing {
        /// The parse error.
        #[source]
        source: serde_json::Error,
        /// What the app printed.
        raw: String,
    },
}

impl From<RoutesError> for Exit {
    fn from(error: RoutesError) -> Self {
        match error {
            RoutesError::App(app) => app.into(),
            listing @ RoutesError::Listing { .. } => Self::failure(format!("\u{2717} {listing}")),
        }
    }
}

/// Output format for `autumn routes`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputFormat {
    Table,
    Json,
    Mermaid,
}

impl std::str::FromStr for OutputFormat {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "table" => Ok(Self::Table),
            "json" => Ok(Self::Json),
            "mermaid" => Ok(Self::Mermaid),
            other => Err(format!(
                "unknown format '{other}'; expected 'table', 'json', or 'mermaid'"
            )),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteInfo {
    pub method: String,
    pub path: String,
    pub handler: String,
    pub source: String,
    pub middleware: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sunset_opt_out: Option<bool>,
    /// Statically derived resource character of the route (issue #1733).
    ///
    /// Carried so `autumn routes --format json` re-serializes the dump it read
    /// instead of silently dropping a field `autumn calibrate` relies on —
    /// two readers of the same dump must not disagree about its shape.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub resource_shape: String,
    /// Pool tags the route's handler provably touches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pools: Vec<String>,
    /// The route group (#3544). `None` for a framework route or a plugin
    /// asset. `autumn doctor` reads it from a `[route_groups] manifest`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

/// Options controlling `autumn routes` behaviour.
pub struct RoutesOptions<'a> {
    pub package: Option<&'a str>,
    /// Binary target name for packages that expose multiple bin targets.
    pub bin: Option<&'a str>,
    pub format: OutputFormat,
    pub filter: Option<&'a str>,
    pub methods: &'a [String],
    pub user_only: bool,
}

/// The env var selecting the app binary's route-listing dump mode.
pub const DUMP_ENV: &str = "AUTUMN_DUMP_ROUTES";

/// Every one-shot, no-boot mode `AppBuilder::run` dispatches before starting
/// the server, in the exact order it checks them (see `crates/autumn-web/src/app/run.rs::run`).
///
/// `Command` inherits the parent's environment, so any of these left over
/// from an unrelated ambient export (a build-oriented CI job, a previous
/// manual `export AUTUMN_DUMP_…=1`) would silently win over the mode a given
/// command actually asked for and hand it a marker-less or wrong-manifest
/// stdout (issue #2370). Every call site that spawns the app binary into one
/// of these modes must clear every other entry via [`clear_other_dump_modes`]
/// before setting its own.
pub const ALL_DUMP_MODE_ENVS: &[&str] = &[
    crate::build::BUILD_STATIC_ENV,
    DUMP_ENV,
    crate::openapi::DUMP_ENV,
    crate::cache_audit::DUMP_ENV,
    crate::data_flow::DUMP_ENV,
    crate::agents::DUMP_ENV,
    crate::graph::DUMP_ENV,
    crate::jobs::DUMP_ENV,
];

/// Clear every [`ALL_DUMP_MODE_ENVS`] entry except `own` from `command`'s
/// environment, so an unrelated ambient export can't silently win (#2370).
///
/// `own` need not itself be one of these modes — a one-shot mode dispatched
/// even later than all of them (e.g. `autumn task`) still needs every one of
/// them cleared, and simply never matches an entry to skip.
pub fn clear_other_dump_modes(command: &mut Command, own: &str) {
    for mode in ALL_DUMP_MODE_ENVS {
        if *mode != own {
            command.env_remove(mode);
        }
    }
}

/// Every one-shot, no-boot env `AppBuilder::run` checks before it falls
/// through to normal server startup: [`ALL_DUMP_MODE_ENVS`] plus the task
/// runner and every later mutating one-shot mode (migrate, retention,
/// the GDPR data capsule, replay), in dispatch order.
///
/// A call site dispatched later than all 8 [`ALL_DUMP_MODE_ENVS`] entries —
/// `autumn task`, `autumn data capsule`, `autumn replay`, `autumn retention`,
/// `autumn search reindex` — needs this wider set cleared via
/// [`clear_other_one_shot_envs`], not just the dump modes: an inherited
/// `AUTUMN_MIGRATE=1` or `AUTUMN_DB_RETENTION=purge` is dispatched before all
/// of them too and would just as silently hijack the run (#2370's class, one
/// dispatch tier later than [`ALL_DUMP_MODE_ENVS`] covers).
pub fn all_one_shot_envs() -> impl Iterator<Item = &'static str> {
    ALL_DUMP_MODE_ENVS.iter().copied().chain([
        "AUTUMN_LIST_TASKS",
        "AUTUMN_RUN_TASK",
        "AUTUMN_MIGRATE",
        "AUTUMN_RETENTION_DRY_RUN",
        "AUTUMN_DB_RETENTION",
        "AUTUMN_DATA_CAPSULE",
        crate::replay::REPLAY_CAPSULE_ENV,
    ])
}

/// Clear every [`all_one_shot_envs`] entry except `own` from `command`'s
/// environment, so an unrelated ambient export can't silently win (#2370).
pub fn clear_other_one_shot_envs(command: &mut Command, own: &str) {
    for mode in all_one_shot_envs() {
        if mode != own {
            command.env_remove(mode);
        }
    }
}

/// Run `command`, the app `binary`, to its end and keep its output.
///
/// # Errors
///
/// [`AppBinaryError::Spawn`] when the binary does not start.
pub fn output_of(
    command: &mut Command,
    binary: &Path,
) -> Result<std::process::Output, AppBinaryError> {
    command.output().map_err(|source| AppBinaryError::Spawn {
        binary: binary.to_path_buf(),
        source,
    })
}

/// Spawn `binary` in the one-shot dump mode `dump_env`, clearing every other
/// [`ALL_DUMP_MODE_ENVS`] entry first, and return its stdout (UTF-8, lossy).
///
/// Shared by every dump-mode command that reports failure the same way:
/// `cache audit`, `graph show`, `agents manifest` and `data-flow` each spawn,
/// forward the child's stderr, and check its exit status before going on to
/// parse their own manifest type from stdout. `what` names the dump in the
/// exit-status message (e.g. `"the cache-coherence manifest"`) — the one
/// thing that differs between callers, and data every caller already has.
///
/// Fails, after forwarding stderr, when the binary cannot be spawned or exits
/// non-zero. A caller that post-processes the child's stderr before checking
/// its status, as `openapi`, `routes_audit` and `plugin_check` do, spawns its
/// own `Command` instead of calling this.
///
/// # Errors
///
/// [`AppBinaryError::Spawn`] or [`AppBinaryError::DumpFailed`].
pub fn run_dump_mode(binary: &Path, dump_env: &str, what: &str) -> Result<String, AppBinaryError> {
    let mut command = Command::new(binary);
    command.env(dump_env, "1");
    clear_other_dump_modes(&mut command, dump_env);
    let output = command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .map_err(|source| AppBinaryError::Spawn {
            binary: binary.to_path_buf(),
            source,
        })?;

    eprint!("{}", String::from_utf8_lossy(&output.stderr));

    if !output.status.success() {
        return Err(AppBinaryError::DumpFailed {
            status: output.status,
            what: what.to_owned(),
        });
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Run `binary` in the routes dump mode and parse its listing.
fn dump_routes(binary: &Path) -> Result<Vec<RouteInfo>, RoutesError> {
    let mut command = Command::new(binary);
    command.env(DUMP_ENV, "1");
    clear_other_dump_modes(&mut command, DUMP_ENV);
    let output = command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .output()
        .map_err(|source| AppBinaryError::Spawn {
            binary: binary.to_path_buf(),
            source,
        })?;

    if !output.status.success() {
        return Err(AppBinaryError::DumpFailed {
            status: output.status,
            what: "routes".to_owned(),
        }
        .into());
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let routes: Vec<RouteInfo> =
        serde_json::from_str(&stdout).map_err(|source| RoutesError::Listing {
            source,
            raw: stdout.clone().into_owned(),
        })?;
    Ok(routes)
}

/// Run `autumn routes`.
///
/// # Errors
///
/// A [`RoutesError`] when the app cannot be built or run, or prints a listing
/// that is not JSON.
pub fn run(opts: &RoutesOptions<'_>) -> Result<(), RoutesError> {
    eprintln!("\u{1F342} autumn routes\n");
    compile_binary(opts.package, opts.bin)?;
    let binary = find_binary(opts.package, opts.bin)?;
    let mut routes = dump_routes(&binary)?;

    routes = apply_filters(routes, opts.filter, opts.methods, opts.user_only);
    sort_routes(&mut routes);

    match &opts.format {
        OutputFormat::Table => print_table(&routes),
        OutputFormat::Json => print_json(&routes),
        OutputFormat::Mermaid => print_mermaid(&routes),
    }
    Ok(())
}

/// Filter routes by path prefix, HTTP methods, and/or source.
pub fn apply_filters(
    routes: Vec<RouteInfo>,
    filter: Option<&str>,
    methods: &[String],
    user_only: bool,
) -> Vec<RouteInfo> {
    routes
        .into_iter()
        .filter(|r| {
            if filter.is_some_and(|prefix| !r.path.starts_with(prefix)) {
                return false;
            }
            if !methods.is_empty() && !methods.iter().any(|m| m.eq_ignore_ascii_case(&r.method)) {
                return false;
            }
            if user_only && r.source == "framework" {
                return false;
            }
            true
        })
        .collect()
}

/// Sort routes by path (lexicographic) then method (lexicographic).
pub fn sort_routes(routes: &mut [RouteInfo]) {
    routes.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.method.cmp(&b.method)));
}

/// Print routes as a human-readable aligned table.
pub fn print_table(routes: &[RouteInfo]) {
    if routes.is_empty() {
        println!("No routes found.");
        return;
    }

    let table = format_table(routes);
    print!("{table}");
}

/// Build the table string (extracted for testability).
pub fn format_table(routes: &[RouteInfo]) -> String {
    const HEADERS: [&str; 7] = [
        "Method",
        "Path",
        "Handler",
        "Version",
        "Status",
        "Source",
        "Middleware",
    ];

    let widths = compute_column_widths(routes, &HEADERS);

    let mut out = String::new();

    out.push_str(&format_row(
        &HEADERS.map(std::borrow::ToOwned::to_owned),
        &widths,
    ));
    out.push('\n');

    for (i, &w) in widths.iter().enumerate() {
        if i > 0 {
            out.push_str("  ");
        }
        out.push_str(&"-".repeat(w));
    }
    out.push('\n');

    for route in routes {
        let middleware = if route.middleware.is_empty() {
            String::new()
        } else {
            route.middleware.join(", ")
        };
        let version = route.api_version.as_deref().unwrap_or("-");
        let status = route.status.as_deref().unwrap_or("-");
        let cells = [
            route.method.clone(),
            route.path.clone(),
            route.handler.clone(),
            version.to_string(),
            status.to_string(),
            route.source.clone(),
            middleware,
        ];
        out.push_str(&format_row(&cells, &widths));
        out.push('\n');
    }

    out
}

fn compute_column_widths(routes: &[RouteInfo], headers: &[&str; 7]) -> [usize; 7] {
    let mut widths = [0usize; 7];
    for (i, h) in headers.iter().enumerate() {
        widths[i] = display_width(h);
    }
    for route in routes {
        let middleware = if route.middleware.is_empty() {
            String::new()
        } else {
            route.middleware.join(", ")
        };
        let version = route.api_version.as_deref().unwrap_or("-");
        let status = route.status.as_deref().unwrap_or("-");
        let cols = [
            display_width(&route.method),
            display_width(&route.path),
            display_width(&route.handler),
            display_width(version),
            display_width(status),
            display_width(&route.source),
            display_width(&middleware),
        ];
        for (i, &w) in cols.iter().enumerate() {
            if w > widths[i] {
                widths[i] = w;
            }
        }
    }
    widths
}

fn format_row(cells: &[String; 7], widths: &[usize; 7]) -> String {
    cells
        .iter()
        .zip(widths.iter())
        .enumerate()
        .map(|(i, (cell, &w))| {
            if i == 0 {
                format!("{cell:<w$}")
            } else {
                format!("  {cell:<w$}")
            }
        })
        .collect::<String>()
        .trim_end()
        .to_owned()
}

/// Print routes as pretty JSON.
pub fn print_json(routes: &[RouteInfo]) {
    let json =
        serde_json::to_string_pretty(routes).unwrap_or_else(|e| format!("{{\"error\": \"{e}\"}}"));
    println!("{json}");
}

/// Print routes as a Mermaid flowchart.
///
/// An empty route table still prints a (node-less) `flowchart`, so piping the
/// output into a renderer never receives prose instead of Mermaid.
pub fn print_mermaid(routes: &[RouteInfo]) {
    print!("{}", format_mermaid(routes));
}

/// Escape text for a quoted Mermaid label so route data renders literally.
///
/// Mermaid has no backslash escape in labels; it rewrites `#name;` entity
/// codes into HTML entities, and with HTML labels (this formatter emits
/// `<b>`) a raw `<`, `>` or `&` would be read as markup. So every label
/// metacharacter becomes an entity code. `#` goes first, so a literal
/// `#quot;` in a route cannot be mistaken for an entity code either.
fn mermaid_label(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '#' => out.push_str("#35;"),
            '"' => out.push_str("#quot;"),
            '&' => out.push_str("#amp;"),
            '<' => out.push_str("#lt;"),
            '>' => out.push_str("#gt;"),
            _ => out.push(c),
        }
    }
    out
}

/// Build the Mermaid string (extracted for testability).
///
/// Routes are grouped into one `subgraph` per source. A source is free text
/// (a plugin name may hold `@`, `/` or whitespace), so it is never used as an
/// identifier: each subgraph gets a generated id (`src1`, `src2`, …) and the
/// source is rendered as its quoted title. Distinct sources therefore never
/// collide, however similar their names.
pub fn format_mermaid(routes: &[RouteInfo]) -> String {
    use std::fmt::Write as _;

    let mut by_source: std::collections::BTreeMap<&str, Vec<&RouteInfo>> =
        std::collections::BTreeMap::new();
    for route in routes {
        by_source.entry(&route.source).or_default().push(route);
    }

    let mut out = String::from("flowchart LR\n");
    let mut node_id = 0_usize;
    for (source_id, (source, source_routes)) in by_source.into_iter().enumerate() {
        // Writing into a `String` cannot fail.
        let _ = writeln!(
            out,
            "    subgraph src{}[\"{}\"]",
            source_id + 1,
            mermaid_label(source)
        );
        for route in source_routes {
            node_id += 1;
            let _ = writeln!(
                out,
                "        route{node_id}(\"<b>{}</b> {}\")",
                mermaid_label(&route.method),
                mermaid_label(&route.path)
            );
        }
        out.push_str("    end\n");
    }
    out
}

// ── Binary discovery (mirrored from build.rs) ──────────────────────────────

/// Locate the app binary under the default dev profile.
///
/// # Errors
///
/// See [`find_resolved_binary_in_profile`].
pub fn find_binary(package: Option<&str>, bin: Option<&str>) -> Result<PathBuf, AppBinaryError> {
    find_binary_in_profile(package, bin, &CargoProfile::default())
}

/// Locate the app binary under an explicit Cargo profile.
///
/// A one-shot dump command runs the binary it just built, so the profile it
/// looks in has to be the profile it compiled. `cfg!(debug_assertions)` and
/// profile-gated `#[cfg]` code mean a debug binary can register a genuinely
/// different set of inventory items than the release one that ships -- which
/// is exactly what `autumn data-flow --check` must not be blind to (#1654
/// review round 3).
///
/// # Errors
///
/// See [`find_resolved_binary_in_profile`].
pub fn find_binary_in_profile(
    package: Option<&str>,
    bin: Option<&str>,
    profile: &CargoProfile,
) -> Result<PathBuf, AppBinaryError> {
    find_resolved_binary_in_profile(package, bin, profile).map(|resolved| resolved.path)
}

/// A resolved binary and the directory of the package that owns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedBinary {
    /// Path of the built binary.
    pub path: PathBuf,
    /// Directory of the owning package's `Cargo.toml`, if known.
    pub manifest_dir: Option<PathBuf>,
}

/// Like [`find_binary_in_profile`], and also returns the owning package's
/// directory. Both come from one selection, so they always match (#2418).
///
/// # Errors
///
/// An [`AppBinaryError`] when `cargo metadata` fails or names no single
/// binary for the selection.
pub fn find_resolved_binary_in_profile(
    package: Option<&str>,
    bin: Option<&str>,
    profile: &CargoProfile,
) -> Result<ResolvedBinary, AppBinaryError> {
    let mut command = Command::new("cargo");
    command.args(["metadata", "--format-version=1", "--no-deps"]);
    let metadata = read_metadata(&mut command)?;
    let cwd = std::env::current_dir().map_err(AppBinaryError::CurrentDir)?;

    // `prefer_built`: with `build.target`, use the path Cargo reported.
    let resolved = resolve_binary_target(&metadata, package, &cwd, bin, profile)?;
    Ok(ResolvedBinary {
        path: crate::built_artifact::prefer_built(resolved.path),
        ..resolved
    })
}

/// Run a `cargo metadata` command and parse its JSON.
pub fn read_metadata(command: &mut Command) -> Result<serde_json::Value, AppBinaryError> {
    let output = command.output().map_err(AppBinaryError::MetadataSpawn)?;
    if !output.status.success() {
        return Err(AppBinaryError::MetadataFailed {
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    serde_json::from_slice(&output.stdout).map_err(AppBinaryError::MetadataParse)
}

#[cfg(test)]
fn resolve_binary_in_profile(
    metadata: &serde_json::Value,
    package: Option<&str>,
    cwd: &Path,
    bin: Option<&str>,
    profile: &CargoProfile,
) -> Result<PathBuf, BinaryLookupError> {
    resolve_binary_target(metadata, package, cwd, bin, profile).map(|resolved| resolved.path)
}

/// When several packages have a binary and one is in `cwd`, keep that one.
/// It wins over a member below it, such as the `<app>-ui` crate of
/// `autumn new --ui`.
fn keep_the_cwd_package(candidates: &mut Vec<(String, String, Option<PathBuf>)>, cwd: &Path) {
    let in_cwd = |(_, _, dir): &(String, String, Option<PathBuf>)| dir.as_deref() == Some(cwd);
    if candidates.len() > 1 && candidates.iter().any(in_cwd) {
        candidates.retain(in_cwd);
    }
}

fn resolve_binary_target(
    metadata: &serde_json::Value,
    package: Option<&str>,
    cwd: &Path,
    bin: Option<&str>,
    profile: &CargoProfile,
) -> Result<ResolvedBinary, BinaryLookupError> {
    let target_dir = metadata["target_directory"]
        .as_str()
        .ok_or(BinaryLookupError::MissingField("target_directory"))?;
    let packages = metadata["packages"]
        .as_array()
        .ok_or(BinaryLookupError::MissingField("packages"))?;

    let matching_packages: Vec<_> = package.map_or_else(
        || {
            packages
                .iter()
                .filter(|pkg| {
                    pkg["manifest_path"]
                        .as_str()
                        .and_then(|manifest| Path::new(manifest).parent())
                        .is_some_and(|dir| cwd.starts_with(dir) || dir.starts_with(cwd))
                })
                .collect()
        },
        |pkg_name| {
            packages
                .iter()
                .filter(|pkg| pkg["name"].as_str() == Some(pkg_name))
                .collect()
        },
    );

    // One (package, bin, manifest dir) per matching package with a `bin` target. Without --bin,
    // a package with several bins is an error.
    let mut candidates: Vec<(String, String, Option<PathBuf>)> = Vec::new();
    for pkg in &matching_packages {
        let pkg_name = match pkg["name"].as_str() {
            Some(n) => n.to_owned(),
            None => continue,
        };
        let bins: Vec<String> = pkg["targets"]
            .as_array()
            .map(|targets| {
                targets
                    .iter()
                    .filter_map(|t| {
                        let is_bin = t["kind"].as_array()?.iter().any(|k| k == "bin");
                        if is_bin {
                            t["name"].as_str().map(String::from)
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        let chosen = if let Some(bin_name) = bin {
            if bins.iter().any(|b| b == bin_name) {
                Some(bin_name.to_owned())
            } else if !bins.is_empty() {
                return Err(BinaryLookupError::NoSuchBin {
                    package: pkg_name,
                    bin: bin_name.to_owned(),
                    available: bins,
                });
            } else {
                None
            }
        } else if bins.len() > 1 {
            return Err(BinaryLookupError::SeveralBins {
                package: pkg_name,
                bins,
            });
        } else {
            bins.into_iter().next()
        };

        if let Some(b) = chosen {
            let manifest_dir = pkg["manifest_path"]
                .as_str()
                .and_then(|manifest| Path::new(manifest).parent())
                .map(Path::to_path_buf);
            candidates.push((pkg_name, b, manifest_dir));
        }
    }

    if package.is_none() {
        keep_the_cwd_package(&mut candidates, cwd);
    }
    if package.is_none() && candidates.len() > 1 {
        return Err(BinaryLookupError::SeveralPackages {
            packages: candidates.into_iter().map(|(name, _, _)| name).collect(),
        });
    }

    let (_, bin_name, manifest_dir) =
        candidates
            .pop()
            .ok_or_else(|| BinaryLookupError::NoBinary {
                package: package.map(str::to_owned),
            })?;

    let mut path = PathBuf::from(target_dir);
    // Cargo's artifact-directory rule: dev -> target/debug, release ->
    // target/release, any other profile name -> target/<name>.
    path.push(profile.artifact_dir());
    path.push(bin_name);

    if cfg!(windows) {
        path.set_extension("exe");
    }

    Ok(ResolvedBinary { path, manifest_dir })
}

// ── Also compile the binary before running ─────────────────────────────────

/// The Cargo profile an inspected binary should be built and located under.
///
/// A manifest read out of a binary describes *that* binary. Build the debug
/// profile and the manifest omits every `#[cached]` read and `#[repository]`
/// write that is gated behind `#[cfg(not(debug_assertions))]` — so an audit
/// can exit green while the deployed release build, which does compile them,
/// is incoherent. These are the same flags `cargo build` takes, forwarded
/// verbatim, so the inspected binary can be the one that ships.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CargoProfile {
    /// `--release`, shorthand for `--profile release`.
    pub release: bool,
    /// An explicit `--profile <NAME>` selection. Conflicts with `release`;
    /// Cargo rejects the combination too.
    pub profile: Option<String>,
}

impl CargoProfile {
    /// A profile selection from a plain `--release` flag.
    #[must_use]
    pub const fn from_release(release: bool) -> Self {
        Self {
            release,
            profile: None,
        }
    }

    /// Whether this selects anything other than Cargo's default dev profile.
    #[must_use]
    pub const fn is_default(&self) -> bool {
        !self.release && self.profile.is_none()
    }

    /// The selection as the `cargo build` flags it forwards, for reporting.
    #[must_use]
    pub fn to_args(&self) -> Vec<String> {
        self.profile.as_ref().map_or_else(
            || {
                if self.release {
                    vec!["--release".to_string()]
                } else {
                    Vec::new()
                }
            },
            |name| vec!["--profile".to_string(), name.clone()],
        )
    }

    /// The `target/` subdirectory Cargo places this profile's artifacts in.
    ///
    /// Cargo's own `dir-name` rule: the built-in `dev` and `test` profiles
    /// build into `target/debug`, `release` and `bench` into
    /// `target/release`, and any other profile name into `target/<name>`.
    #[must_use]
    pub fn artifact_dir(&self) -> &str {
        if self.release {
            "release"
        } else if let Some(name) = &self.profile {
            match name.as_str() {
                "dev" | "test" => "debug",
                "release" | "bench" => "release",
                other => other,
            }
        } else {
            "debug"
        }
    }
}

/// Compile the app with its default features and the dev profile.
///
/// # Errors
///
/// See [`compile_binary_with`].
pub fn compile_binary(package: Option<&str>, bin: Option<&str>) -> Result<(), AppBinaryError> {
    compile_binary_with(
        package,
        bin,
        &CargoFeatures::default(),
        &CargoProfile::default(),
    )
}

/// Compile the app under an explicit Cargo feature selection and profile.
///
/// Pairs with [`find_binary_in_profile`]: a command that builds and then runs
/// the binary must agree with itself about which profile it means.
///
/// # Errors
///
/// [`AppBinaryError::BuildSpawn`] when cargo cannot start, and
/// [`AppBinaryError::BuildFailed`] when the build fails.
pub fn compile_binary_with(
    package: Option<&str>,
    bin: Option<&str>,
    features: &CargoFeatures,
    profile: &CargoProfile,
) -> Result<(), AppBinaryError> {
    let mut cargo = Command::new("cargo");
    cargo.arg("build");
    if let Some(pkg) = package {
        cargo.args(["-p", pkg]);
    }
    if let Some(b) = bin {
        cargo.args(["--bin", b]);
    }
    cargo.args(features.to_args());
    cargo.args(profile.to_args());

    run_cargo_build(&mut cargo)
}

/// Run a `cargo build` command.
fn run_cargo_build(cargo: &mut Command) -> Result<(), AppBinaryError> {
    let status = crate::built_artifact::run_build(cargo).map_err(AppBinaryError::BuildSpawn)?;
    if !status.success() {
        return Err(AppBinaryError::BuildFailed);
    }
    Ok(())
}

/// The Cargo feature selection an audited build should be made under.
///
/// A manifest read out of a binary describes *that* binary. Build the default
/// feature set and the manifest omits every `#[cached]` read and `#[repository]`
/// write that is gated behind a non-default feature — so an audit can exit green
/// while the deployed configuration, which does compile them, is incoherent.
/// These are the same flags `cargo build` takes, forwarded verbatim, so the
/// audited binary can be the one that ships.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CargoFeatures {
    /// Each entry is passed as its own `--features` argument; Cargo accepts a
    /// space- or comma-separated list inside one, so both spellings work.
    pub features: Vec<String>,
    /// `--all-features`.
    pub all: bool,
    /// `--no-default-features`.
    pub no_default: bool,
}

impl CargoFeatures {
    /// Whether this selects anything other than Cargo's defaults.
    #[must_use]
    pub const fn is_default(&self) -> bool {
        self.features.is_empty() && !self.all && !self.no_default
    }

    /// The selection as the `cargo build` flags it forwards, for reporting.
    #[must_use]
    pub fn to_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if self.no_default {
            args.push("--no-default-features".to_string());
        }
        if self.all {
            args.push("--all-features".to_string());
        }
        for f in &self.features {
            args.push("--features".to_string());
            args.push(f.clone());
        }
        args
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_dump_mode_envs_has_no_duplicate_entries() {
        // A duplicate is usually a copy-paste slip that dropped a distinct mode from the set.
        let mut seen = std::collections::HashSet::new();
        for mode in ALL_DUMP_MODE_ENVS {
            assert!(seen.insert(*mode), "{mode} appears more than once");
        }
    }

    #[test]
    fn clear_other_dump_modes_preserves_own_and_clears_every_other_entry() {
        for &own in ALL_DUMP_MODE_ENVS {
            let mut command = Command::new("true");
            for mode in ALL_DUMP_MODE_ENVS {
                command.env(mode, "1");
            }

            clear_other_dump_modes(&mut command, own);

            for &mode in ALL_DUMP_MODE_ENVS {
                let value = command
                    .get_envs()
                    .find(|(key, _)| *key == std::ffi::OsStr::new(mode));
                if mode == own {
                    assert_eq!(
                        value,
                        Some((std::ffi::OsStr::new(mode), Some(std::ffi::OsStr::new("1")))),
                        "own mode {mode} must survive clearing: {value:?}"
                    );
                } else {
                    assert_eq!(
                        value,
                        Some((std::ffi::OsStr::new(mode), None)),
                        "{mode} must be cleared when own is {own}: {value:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn all_one_shot_envs_has_no_duplicate_entries() {
        let mut seen = std::collections::HashSet::new();
        for mode in all_one_shot_envs() {
            assert!(seen.insert(mode), "{mode} appears more than once");
        }
    }

    #[test]
    fn all_one_shot_envs_is_a_superset_of_all_dump_mode_envs() {
        let wider: std::collections::HashSet<_> = all_one_shot_envs().collect();
        for mode in ALL_DUMP_MODE_ENVS {
            assert!(
                wider.contains(mode),
                "{mode} missing from all_one_shot_envs"
            );
        }
    }

    #[test]
    fn clear_other_one_shot_envs_preserves_own_and_clears_every_other_entry() {
        let all: Vec<&str> = all_one_shot_envs().collect();
        for &own in &all {
            let mut command = Command::new("true");
            for &mode in &all {
                command.env(mode, "1");
            }

            clear_other_one_shot_envs(&mut command, own);

            for &mode in &all {
                let value = command
                    .get_envs()
                    .find(|(key, _)| *key == std::ffi::OsStr::new(mode));
                if mode == own {
                    assert_eq!(
                        value,
                        Some((std::ffi::OsStr::new(mode), Some(std::ffi::OsStr::new("1")))),
                        "own mode {mode} must survive clearing: {value:?}"
                    );
                } else {
                    assert_eq!(
                        value,
                        Some((std::ffi::OsStr::new(mode), None)),
                        "{mode} must be cleared when own is {own}: {value:?}"
                    );
                }
            }
        }
    }

    fn make_route(method: &str, path: &str, source: &str) -> RouteInfo {
        RouteInfo {
            method: method.to_owned(),
            path: path.to_owned(),
            handler: format!("{}_handler", path.trim_start_matches('/').replace('/', "_")),
            source: source.to_owned(),
            middleware: vec![],
            api_version: None,
            status: None,
            sunset_opt_out: None,
            resource_shape: String::new(),
            pools: Vec::new(),
            group: None,
        }
    }

    fn sample_routes() -> Vec<RouteInfo> {
        vec![
            make_route("GET", "/posts", "user"),
            make_route("POST", "/posts", "user"),
            make_route("GET", "/posts/{id}", "user"),
            make_route("GET", "/actuator/health", "framework"),
            make_route("GET", "/about", "user"),
            make_route("GET", "/api/posts", "plugin:harvest"),
        ]
    }

    // ── OutputFormat parsing ───────────────────────────────────────────────

    #[test]
    fn parse_format_table() {
        let f: OutputFormat = "table".parse().unwrap();
        assert_eq!(f, OutputFormat::Table);
    }

    #[test]
    fn parse_format_json() {
        let f: OutputFormat = "json".parse().unwrap();
        assert_eq!(f, OutputFormat::Json);
    }

    #[test]
    fn parse_format_case_insensitive() {
        let f: OutputFormat = "JSON".parse().unwrap();
        assert_eq!(f, OutputFormat::Json);
        let f: OutputFormat = "Table".parse().unwrap();
        assert_eq!(f, OutputFormat::Table);
    }

    #[test]
    fn parse_format_mermaid() {
        let f: OutputFormat = "mermaid".parse().unwrap();
        assert_eq!(f, OutputFormat::Mermaid);
    }

    #[test]
    fn parse_format_unknown_is_error() {
        let result: Result<OutputFormat, _> = "xml".parse();
        assert!(result.is_err());
    }

    // ── apply_filters ──────────────────────────────────────────────────────

    #[test]
    fn filter_no_constraints_returns_all() {
        let routes = sample_routes();
        let count = routes.len();
        let result = apply_filters(routes, None, &[], false);
        assert_eq!(result.len(), count);
    }

    #[test]
    fn filter_by_path_prefix() {
        let routes = sample_routes();
        let result = apply_filters(routes, Some("/posts"), &[], false);
        assert!(result.iter().all(|r| r.path.starts_with("/posts")));
        assert_eq!(result.len(), 3);
    }

    #[test]
    fn filter_path_prefix_exact_match() {
        let routes = sample_routes();
        let result = apply_filters(routes, Some("/about"), &[], false);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].path, "/about");
    }

    #[test]
    fn filter_by_method_get() {
        let routes = sample_routes();
        let methods = vec!["GET".to_owned()];
        let result = apply_filters(routes, None, &methods, false);
        assert!(result.iter().all(|r| r.method == "GET"));
    }

    #[test]
    fn filter_by_method_post() {
        let routes = sample_routes();
        let methods = vec!["POST".to_owned()];
        let result = apply_filters(routes, None, &methods, false);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].method, "POST");
    }

    #[test]
    fn filter_by_multiple_methods() {
        let routes = sample_routes();
        let methods = vec!["GET".to_owned(), "POST".to_owned()];
        let result = apply_filters(routes, None, &methods, false);
        assert!(
            result
                .iter()
                .all(|r| r.method == "GET" || r.method == "POST")
        );
    }

    #[test]
    fn filter_method_case_insensitive() {
        let routes = sample_routes();
        let methods = vec!["get".to_owned()];
        let result = apply_filters(routes, None, &methods, false);
        assert!(!result.is_empty());
        assert!(result.iter().all(|r| r.method == "GET"));
    }

    #[test]
    fn filter_user_only_excludes_framework() {
        let routes = sample_routes();
        let result = apply_filters(routes, None, &[], true);
        assert!(result.iter().all(|r| r.source != "framework"));
    }

    #[test]
    fn filter_user_only_keeps_plugin_routes() {
        let routes = sample_routes();
        let result = apply_filters(routes, None, &[], true);
        assert!(
            result.iter().any(|r| r.source.starts_with("plugin:")),
            "plugin routes should be kept with --user-only"
        );
    }

    #[test]
    fn filter_combines_path_and_method() {
        let routes = sample_routes();
        let methods = vec!["GET".to_owned()];
        let result = apply_filters(routes, Some("/posts"), &methods, false);
        assert!(
            result
                .iter()
                .all(|r| r.path.starts_with("/posts") && r.method == "GET")
        );
        assert_eq!(result.len(), 2);
    }

    // ── sort_routes ────────────────────────────────────────────────────────

    #[test]
    fn sort_routes_by_path_then_method() {
        let mut routes = vec![
            make_route("POST", "/posts", "user"),
            make_route("GET", "/about", "user"),
            make_route("GET", "/posts", "user"),
        ];
        sort_routes(&mut routes);
        assert_eq!(routes[0].path, "/about");
        assert_eq!(routes[1].path, "/posts");
        assert_eq!(routes[1].method, "GET");
        assert_eq!(routes[2].path, "/posts");
        assert_eq!(routes[2].method, "POST");
    }

    // ── format_table ──────────────────────────────────────────────────────

    #[test]
    fn format_table_contains_headers() {
        let routes = vec![make_route("GET", "/posts", "user")];
        let table = format_table(&routes);
        assert!(table.contains("Method"), "missing Method header");
        assert!(table.contains("Path"), "missing Path header");
        assert!(table.contains("Handler"), "missing Handler header");
        assert!(table.contains("Source"), "missing Source header");
        assert!(table.contains("Middleware"), "missing Middleware header");
    }

    #[test]
    fn format_table_contains_route_data() {
        let routes = vec![make_route("GET", "/posts", "user")];
        let table = format_table(&routes);
        assert!(table.contains("GET"), "missing method");
        assert!(table.contains("/posts"), "missing path");
        assert!(table.contains("user"), "missing source");
    }

    #[test]
    fn format_table_has_separator_line() {
        let routes = vec![make_route("GET", "/", "user")];
        let table = format_table(&routes);
        assert!(table.contains("---"), "missing separator line");
    }

    #[test]
    fn format_table_empty_routes_still_has_headers() {
        let routes: Vec<RouteInfo> = vec![];
        let table = format_table(&routes);
        assert!(table.contains("Method"));
    }

    #[test]
    fn format_table_middleware_shown_when_present() {
        let route = RouteInfo {
            method: "GET".to_owned(),
            path: "/admin".to_owned(),
            handler: "admin".to_owned(),
            source: "user".to_owned(),
            middleware: vec!["secured".to_owned(), "cached(60s)".to_owned()],
            api_version: None,
            status: None,
            sunset_opt_out: None,
            resource_shape: String::new(),
            pools: Vec::new(),
            group: None,
        };
        let table = format_table(&[route]);
        assert!(table.contains("secured"), "missing middleware label");
        assert!(table.contains("cached(60s)"), "missing middleware label");
    }

    // ── print_json ─────────────────────────────────────────────────────────

    #[test]
    fn print_json_produces_valid_json() {
        let routes = sample_routes();
        let json_str = serde_json::to_string_pretty(&routes).unwrap();
        let parsed: Vec<RouteInfo> = serde_json::from_str(&json_str).unwrap();
        assert_eq!(parsed.len(), routes.len());
    }

    /// `autumn routes --format json` keeps the route group (#3544). The
    /// `[route_groups] manifest` of `autumn doctor` reads it.
    #[test]
    fn json_round_trip_keeps_route_group() {
        let dump = r#"[
            {"method": "GET", "path": "/landing", "handler": "landing", "source": "user",
             "middleware": [], "group": "marketing"},
            {"method": "GET", "path": "/live", "handler": "live", "source": "framework",
             "middleware": []}
        ]"#;
        let routes: Vec<RouteInfo> = serde_json::from_str(dump).expect("dump parses");
        assert_eq!(routes[0].group.as_deref(), Some("marketing"));
        assert_eq!(routes[1].group, None);
        let json = serde_json::to_string_pretty(&routes).expect("serializes");
        assert!(json.contains("\"group\": \"marketing\""), "{json}");
        assert_eq!(json.matches("\"group\"").count(), 1, "{json}");
    }

    // ── format_mermaid ─────────────────────────────────────────────────────

    #[test]
    fn format_mermaid_contains_expected_nodes() {
        let routes = sample_routes();
        let mermaid = format_mermaid(&routes);
        assert!(mermaid.starts_with("flowchart LR"));
        assert!(mermaid.contains("subgraph src1[\"framework\"]"));
        assert!(mermaid.contains("subgraph src2[\"plugin:harvest\"]"));
        assert!(mermaid.contains("subgraph src3[\"user\"]"));

        assert!(mermaid.contains("\"<b>GET</b> /about\""));
        assert!(mermaid.contains("\"<b>GET</b> /api/posts\""));
        assert!(mermaid.contains("\"<b>GET</b> /actuator/health\""));
        assert!(mermaid.contains("\"<b>POST</b> /posts\""));
        assert!(mermaid.contains("\"<b>GET</b> /posts/{id}\""));
    }

    #[test]
    fn mermaid_label_encodes_every_metacharacter() {
        assert_eq!(
            mermaid_label(r#"sales <beta> & "x" #quot;"#),
            "sales #lt;beta#gt; #amp; #quot;x#quot; #35;quot;"
        );
        assert_eq!(mermaid_label("/posts/{id}"), "/posts/{id}");
    }

    #[test]
    fn format_mermaid_empty_is_valid_flowchart() {
        assert_eq!(format_mermaid(&[]), "flowchart LR\n");
    }

    #[test]
    fn format_mermaid_quotes_unsafe_sources_and_keeps_them_distinct() {
        let mut routes = sample_routes();
        let base = routes[0].clone();
        routes.push(RouteInfo {
            source: "plugin:foo-bar".to_owned(),
            ..base.clone()
        });
        routes.push(RouteInfo {
            source: "plugin:foo_bar".to_owned(),
            ..base.clone()
        });
        routes.push(RouteInfo {
            source: "plugin:react_graphql::GraphqlPlugin@/graphql \"x\"".to_owned(),
            ..base
        });
        let mermaid = format_mermaid(&routes);
        assert!(mermaid.contains("[\"plugin:foo-bar\"]"));
        assert!(mermaid.contains("[\"plugin:foo_bar\"]"));
        assert!(
            mermaid.contains("[\"plugin:react_graphql::GraphqlPlugin@/graphql #quot;x#quot;\"]")
        );
        let subgraphs = mermaid
            .lines()
            .filter(|l| l.trim_start().starts_with("subgraph "))
            .count();
        assert_eq!(subgraphs, 6);
    }

    // ── resolve_binary_from_metadata ──────────────────────────────────────

    #[test]
    fn resolve_binary_honors_the_requested_profile() {
        // A command that builds and then runs the binary must look in the profile it just
        // compiled; `target/debug` after a `--release` build would audit the wrong binary
        // (#1654).
        let metadata = serde_json::json!({
            "target_directory": "/tmp/target",
            "packages": [{
                "name": "hello",
                "manifest_path": "/projects/hello/Cargo.toml",
                "targets": [{
                    "name": "hello",
                    "kind": ["bin"],
                    "src_path": "/projects/hello/src/main.rs"
                }]
            }]
        });
        let cwd = Path::new("/projects/hello");

        let debug = resolve_binary_in_profile(&metadata, None, cwd, None, &CargoProfile::default())
            .expect("the debug binary resolves");
        let release = resolve_binary_in_profile(
            &metadata,
            None,
            cwd,
            None,
            &CargoProfile::from_release(true),
        )
        .expect("the release binary resolves");

        assert!(
            debug.starts_with("/tmp/target/debug"),
            "debug must resolve under target/debug: {}",
            debug.display()
        );
        assert!(
            release.starts_with("/tmp/target/release"),
            "release must resolve under target/release: {}",
            release.display()
        );
        assert_eq!(
            debug.file_name(),
            release.file_name(),
            "only the profile directory differs"
        );
    }

    #[test]
    fn resolve_binary_by_package_name() {
        let metadata = serde_json::json!({
            "target_directory": "/tmp/target",
            "packages": [{
                "name": "hello",
                "manifest_path": "/projects/hello/Cargo.toml",
                "targets": [{
                    "name": "hello",
                    "kind": ["bin"],
                    "src_path": "/projects/hello/src/main.rs"
                }]
            }]
        });
        let result = resolve_binary_in_profile(
            &metadata,
            Some("hello"),
            Path::new("/projects"),
            None,
            &CargoProfile::default(),
        );
        let expected = if cfg!(windows) {
            PathBuf::from("/tmp/target/debug/hello.exe")
        } else {
            PathBuf::from("/tmp/target/debug/hello")
        };
        assert_eq!(result.unwrap(), expected);
    }

    #[test]
    fn resolve_binary_by_cwd() {
        let metadata = serde_json::json!({
            "target_directory": "/tmp/target",
            "packages": [{
                "name": "hello",
                "manifest_path": "/projects/hello/Cargo.toml",
                "targets": [{
                    "name": "hello",
                    "kind": ["bin"],
                    "src_path": "/projects/hello/src/main.rs"
                }]
            }]
        });
        let result = resolve_binary_in_profile(
            &metadata,
            None,
            Path::new("/projects/hello"),
            None,
            &CargoProfile::default(),
        );
        let expected = if cfg!(windows) {
            PathBuf::from("/tmp/target/debug/hello.exe")
        } else {
            PathBuf::from("/tmp/target/debug/hello")
        };
        assert_eq!(result.unwrap(), expected);
    }

    #[test]
    fn resolve_binary_reports_missing_package() {
        let metadata = serde_json::json!({
            "target_directory": "/tmp/target",
            "packages": [{
                "name": "hello",
                "manifest_path": "/projects/hello/Cargo.toml",
                "targets": [{"name": "hello", "kind": ["bin"]}]
            }]
        });
        let result = resolve_binary_in_profile(
            &metadata,
            Some("missing"),
            Path::new("/projects"),
            None,
            &CargoProfile::default(),
        );
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("package 'missing'")
        );
    }

    #[test]
    fn resolve_binary_errors_on_multiple_workspace_candidates() {
        let metadata = serde_json::json!({
            "target_directory": "/tmp/target",
            "packages": [
                {
                    "name": "alpha",
                    "manifest_path": "/ws/alpha/Cargo.toml",
                    "targets": [{"name": "alpha", "kind": ["bin"]}]
                },
                {
                    "name": "beta",
                    "manifest_path": "/ws/beta/Cargo.toml",
                    "targets": [{"name": "beta", "kind": ["bin"]}]
                }
            ]
        });
        let result = resolve_binary_in_profile(
            &metadata,
            None,
            Path::new("/ws"),
            None,
            &CargoProfile::default(),
        );
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("multiple binary packages"),
            "expected ambiguity error, got: {err}"
        );
        assert!(
            err.contains("-p") || err.contains("--package"),
            "should hint at -p flag"
        );
    }

    #[test]
    fn resolve_binary_prefers_the_package_in_cwd_over_a_member_below_it() {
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
        let path = resolve_binary_in_profile(
            &metadata,
            None,
            Path::new("/projects/shop"),
            None,
            &CargoProfile::default(),
        )
        .unwrap();
        assert_eq!(path.file_stem().unwrap(), "shop");
    }

    #[test]
    fn resolve_binary_cwd_with_single_match_succeeds() {
        let metadata = serde_json::json!({
            "target_directory": "/tmp/target",
            "packages": [
                {
                    "name": "alpha",
                    "manifest_path": "/ws/alpha/Cargo.toml",
                    "targets": [{"name": "alpha", "kind": ["bin"]}]
                },
                {
                    "name": "beta",
                    "manifest_path": "/ws/beta/Cargo.toml",
                    "targets": [{"name": "beta", "kind": ["bin"]}]
                }
            ]
        });
        // Narrowing cwd to /ws/alpha means only "alpha" matches.
        let result = resolve_binary_in_profile(
            &metadata,
            None,
            Path::new("/ws/alpha"),
            None,
            &CargoProfile::default(),
        )
        .unwrap();
        assert!(result.to_string_lossy().contains("alpha"));
    }

    #[test]
    fn resolve_binary_lib_only_package_is_skipped() {
        let metadata = serde_json::json!({
            "target_directory": "/tmp/target",
            "packages": [
                {
                    "name": "mylib",
                    "manifest_path": "/ws/mylib/Cargo.toml",
                    "targets": [{"name": "mylib", "kind": ["lib"]}]
                },
                {
                    "name": "myapp",
                    "manifest_path": "/ws/myapp/Cargo.toml",
                    "targets": [{"name": "myapp", "kind": ["bin"]}]
                }
            ]
        });
        let result = resolve_binary_in_profile(
            &metadata,
            None,
            Path::new("/ws"),
            None,
            &CargoProfile::default(),
        )
        .unwrap();
        assert!(result.to_string_lossy().contains("myapp"));
    }

    #[test]
    fn resolve_binary_no_binary_target_errors() {
        let metadata = serde_json::json!({
            "target_directory": "/tmp/target",
            "packages": [{
                "name": "mylib",
                "manifest_path": "/ws/mylib/Cargo.toml",
                "targets": [{"name": "mylib", "kind": ["lib"]}]
            }]
        });
        let result = resolve_binary_in_profile(
            &metadata,
            None,
            Path::new("/ws/mylib"),
            None,
            &CargoProfile::default(),
        );
        assert!(result.unwrap_err().to_string().contains("no binary target"));
    }

    #[test]
    fn resolve_binary_from_subdirectory_finds_parent_package() {
        let metadata = serde_json::json!({
            "target_directory": "/tmp/target",
            "packages": [{
                "name": "hello",
                "manifest_path": "/projects/hello/Cargo.toml",
                "targets": [{"name": "hello", "kind": ["bin"]}]
            }]
        });
        // Running from a subdirectory of the package root should still find it.
        let result = resolve_binary_in_profile(
            &metadata,
            None,
            Path::new("/projects/hello/src"),
            None,
            &CargoProfile::default(),
        );
        assert!(
            result.unwrap().to_string_lossy().contains("hello"),
            "should resolve binary from subdirectory"
        );
    }

    #[test]
    fn resolve_binary_errors_on_multi_bin_package() {
        let metadata = serde_json::json!({
            "target_directory": "/tmp/target",
            "packages": [{
                "name": "myapp",
                "manifest_path": "/ws/myapp/Cargo.toml",
                "targets": [
                    {"name": "server", "kind": ["bin"]},
                    {"name": "migrate", "kind": ["bin"]}
                ]
            }]
        });
        let result = resolve_binary_in_profile(
            &metadata,
            None,
            Path::new("/ws/myapp"),
            None,
            &CargoProfile::default(),
        );
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("multiple binary targets"),
            "expected multi-bin error, got: {err}"
        );
        assert!(
            err.contains("--bin"),
            "should hint at --bin flag, got: {err}"
        );
    }

    #[test]
    fn resolve_binary_bin_flag_selects_named_target() {
        let metadata = serde_json::json!({
            "target_directory": "/tmp/target",
            "packages": [{
                "name": "myapp",
                "manifest_path": "/ws/myapp/Cargo.toml",
                "targets": [
                    {"name": "server", "kind": ["bin"]},
                    {"name": "migrate", "kind": ["bin"]}
                ]
            }]
        });
        let result = resolve_binary_in_profile(
            &metadata,
            None,
            Path::new("/ws/myapp"),
            Some("migrate"),
            &CargoProfile::default(),
        )
        .unwrap();
        assert!(
            result.to_string_lossy().contains("migrate"),
            "should resolve to the named binary"
        );
    }

    #[test]
    fn resolve_binary_bin_flag_wrong_name_errors() {
        let metadata = serde_json::json!({
            "target_directory": "/tmp/target",
            "packages": [{
                "name": "myapp",
                "manifest_path": "/ws/myapp/Cargo.toml",
                "targets": [{"name": "server", "kind": ["bin"]}]
            }]
        });
        let result = resolve_binary_in_profile(
            &metadata,
            None,
            Path::new("/ws/myapp"),
            Some("missing"),
            &CargoProfile::default(),
        );
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("no binary named 'missing'"),
            "expected named-binary error, got: {err}"
        );
        assert!(
            err.contains("server"),
            "should list available binaries, got: {err}"
        );
    }

    // ── Cargo feature selection for audited builds (#1716) ─────────────────

    #[test]
    fn a_default_feature_selection_adds_no_cargo_flags() {
        let f = CargoFeatures::default();
        assert!(f.is_default());
        assert!(f.to_args().is_empty());
    }

    /// Each flag has to reach `cargo build` in a form Cargo accepts, and each
    /// `--features` value needs its own flag — a manifest built under the wrong
    /// feature set is a green audit of a binary nobody deploys.
    #[test]
    fn a_feature_selection_forwards_every_flag_cargo_needs() {
        let f = CargoFeatures {
            features: vec!["db,cache-moka".to_string(), "redis".to_string()],
            all: false,
            no_default: true,
        };
        assert!(!f.is_default());
        assert_eq!(
            f.to_args(),
            vec![
                "--no-default-features",
                "--features",
                "db,cache-moka",
                "--features",
                "redis",
            ]
        );

        let all = CargoFeatures {
            all: true,
            ..CargoFeatures::default()
        };
        assert!(!all.is_default());
        assert_eq!(all.to_args(), vec!["--all-features"]);
    }

    // ── Cargo profile selection for audited builds (#2363) ─────────────────

    fn profile_metadata() -> serde_json::Value {
        serde_json::json!({
            "target_directory": "/tmp/target",
            "packages": [{
                "name": "hello",
                "manifest_path": "/projects/hello/Cargo.toml",
                "targets": [{
                    "name": "hello",
                    "kind": ["bin"],
                    "src_path": "/projects/hello/src/main.rs"
                }]
            }]
        })
    }

    fn resolve_profile_dir(profile: &CargoProfile) -> String {
        let metadata = profile_metadata();
        let path =
            resolve_binary_in_profile(&metadata, None, Path::new("/projects/hello"), None, profile)
                .expect("the binary resolves");
        path.parent()
            .expect("binary has a parent dir")
            .file_name()
            .expect("dir has a name")
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn a_default_profile_selection_adds_no_cargo_flags_and_resolves_debug() {
        let p = CargoProfile::default();
        assert!(p.is_default());
        assert!(p.to_args().is_empty());
        assert_eq!(resolve_profile_dir(&p), "debug");
    }

    /// `--release` has to reach `cargo build` *and* move the lookup into
    /// `target/release` — forwarding the flag without teaching the resolver
    /// is worse than not forwarding it: the CLI would compile one binary and
    /// audit a different, stale one, silently.
    #[test]
    fn a_release_selection_forwards_the_flag_and_resolves_release() {
        let p = CargoProfile::from_release(true);
        assert!(!p.is_default());
        assert_eq!(p.to_args(), vec!["--release"]);
        assert_eq!(p.artifact_dir(), "release");
        assert_eq!(resolve_profile_dir(&p), "release");
    }

    #[test]
    fn a_named_profile_forwards_the_flag_and_resolves_the_named_dir() {
        let p = CargoProfile {
            release: false,
            profile: Some("ci".to_string()),
        };
        assert!(!p.is_default());
        assert_eq!(p.to_args(), vec!["--profile", "ci"]);
        assert_eq!(p.artifact_dir(), "ci");
        assert_eq!(resolve_profile_dir(&p), "ci");
    }

    /// Cargo's special case: `--profile dev` builds into `target/debug`, not
    /// `target/dev`.
    #[test]
    fn a_dev_profile_resolves_to_the_debug_dir() {
        let p = CargoProfile {
            release: false,
            profile: Some("dev".to_string()),
        };
        assert!(!p.is_default());
        assert_eq!(p.to_args(), vec!["--profile", "dev"]);
        assert_eq!(p.artifact_dir(), "debug");
        assert_eq!(resolve_profile_dir(&p), "debug");
    }

    /// Cargo's other built-ins: `test` inherits `dev`'s directory and
    /// `bench` inherits `release`'s, so neither has a `target/<name>`.
    #[test]
    fn the_test_and_bench_profiles_resolve_to_their_inherited_dirs() {
        for (name, dir) in [("test", "debug"), ("bench", "release")] {
            let p = CargoProfile {
                release: false,
                profile: Some(name.to_string()),
            };
            assert_eq!(p.to_args(), vec!["--profile", name]);
            assert_eq!(p.artifact_dir(), dir, "{name}");
            assert_eq!(resolve_profile_dir(&p), dir, "{name}");
        }
    }

    #[test]
    fn a_release_profile_name_resolves_to_the_release_dir() {
        let p = CargoProfile {
            release: false,
            profile: Some("release".to_string()),
        };
        assert_eq!(p.artifact_dir(), "release");
        assert_eq!(resolve_profile_dir(&p), "release");
    }

    // ── #2418: the package directory follows the resolved binary ────────

    fn two_member_workspace() -> serde_json::Value {
        serde_json::json!({
            "target_directory": "/ws/target",
            "packages": [
                {
                    "name": "app",
                    "manifest_path": "/ws/app/Cargo.toml",
                    "targets": [{ "name": "app", "kind": ["bin"] }]
                },
                {
                    "name": "lib-only",
                    "manifest_path": "/ws/lib/Cargo.toml",
                    "targets": [{ "name": "lib_only", "kind": ["lib"] }]
                }
            ]
        })
    }

    #[test]
    fn the_manifest_dir_is_inferred_without_a_package_flag() {
        let resolved = resolve_binary_target(
            &two_member_workspace(),
            None,
            Path::new("/ws"),
            None,
            &CargoProfile::from_release(true),
        )
        .expect("one binary member resolves");
        assert_eq!(resolved.manifest_dir.as_deref(), Some(Path::new("/ws/app")));
        assert!(resolved.path.starts_with("/ws/target/release"));
    }

    #[test]
    fn the_manifest_dir_follows_an_explicit_package() {
        let resolved = resolve_binary_target(
            &two_member_workspace(),
            Some("app"),
            Path::new("/elsewhere"),
            None,
            &CargoProfile::default(),
        )
        .expect("named member resolves");
        assert_eq!(resolved.manifest_dir.as_deref(), Some(Path::new("/ws/app")));
    }

    #[test]
    fn an_ambiguous_workspace_still_errors() {
        let mut metadata = two_member_workspace();
        metadata["packages"][1]["targets"][0]["kind"] = serde_json::json!(["bin"]);
        let error = resolve_binary_target(
            &metadata,
            None,
            Path::new("/ws"),
            None,
            &CargoProfile::default(),
        )
        .expect_err("two binary members are ambiguous")
        .to_string();
        assert!(error.contains("multiple binary packages"), "{error}");
    }

    #[test]
    fn binary_lookup_errors_keep_their_wording() {
        let cases = [
            (
                BinaryLookupError::MissingField("packages"),
                "packages missing from cargo metadata",
            ),
            (
                BinaryLookupError::NoSuchBin {
                    package: "app".into(),
                    bin: "x".into(),
                    available: vec!["a".into(), "b".into()],
                },
                "package 'app' has no binary named 'x' (available: a, b)",
            ),
            (
                BinaryLookupError::SeveralBins {
                    package: "app".into(),
                    bins: vec!["a".into(), "b".into()],
                },
                "package 'app' has multiple binary targets (a, b); use --bin to select one",
            ),
            (
                BinaryLookupError::SeveralPackages {
                    packages: vec!["a".into(), "b".into()],
                },
                "multiple binary packages found in workspace (a, b); \
                 use -p / --package to select one",
            ),
            (
                BinaryLookupError::NoBinary { package: None },
                "no binary target found in current package",
            ),
            (
                BinaryLookupError::NoBinary {
                    package: Some("app".into()),
                },
                "no binary target found in package 'app'",
            ),
        ];
        for (error, message) in cases {
            assert_eq!(error.to_string(), message);
        }
    }

    #[test]
    fn app_binary_errors_exit_1_with_a_cross() {
        let exit = Exit::from(AppBinaryError::BuildFailed);
        assert_eq!(exit.code(), 1);
        assert_eq!(exit.message(), Some("\u{2717} Compilation failed"));

        let exit = Exit::from(AppBinaryError::MetadataFailed {
            stderr: "boom".into(),
        });
        assert_eq!(
            exit.message(),
            Some("\u{2717} Failed to read cargo metadata\nboom")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_dump_exits_with_the_child_code() {
        use std::os::unix::process::ExitStatusExt as _;
        let exit = Exit::from(AppBinaryError::DumpFailed {
            status: std::process::ExitStatus::from_raw(4 << 8),
            what: "routes".into(),
        });
        assert_eq!(exit.code(), 4);
        assert_eq!(
            exit.message(),
            Some("\u{2717} Binary exited with status exit status: 4 while dumping routes")
        );
    }

    #[cfg(unix)]
    #[test]
    fn run_dump_mode_returns_stdout_of_a_clean_exit() {
        let stdout = run_dump_mode(Path::new("true"), DUMP_ENV, "routes").expect("exit 0");
        assert_eq!(stdout, "");
    }

    #[cfg(unix)]
    #[test]
    fn run_dump_mode_reports_a_failed_dump_with_its_status() {
        let error = run_dump_mode(Path::new("false"), DUMP_ENV, "the graph").expect_err("exit 1");
        assert!(
            matches!(&error, AppBinaryError::DumpFailed { status, what } if status.code() == Some(1) && what == "the graph"),
            "{error}"
        );
    }

    #[test]
    fn output_of_names_a_binary_that_does_not_start() {
        let binary = Path::new("/nonexistent/autumn-output-of-binary");
        let error = output_of(&mut Command::new(binary), binary).expect_err("no binary");
        assert!(
            error
                .to_string()
                .starts_with("Failed to run /nonexistent/autumn-output-of-binary: "),
            "{error}"
        );
    }

    #[test]
    fn run_dump_mode_names_a_binary_that_does_not_start() {
        let error = run_dump_mode(Path::new("/nonexistent/autumn-app"), DUMP_ENV, "routes")
            .expect_err("no binary");
        let exit = Exit::from(error);
        assert_eq!(exit.code(), 1);
        assert!(
            exit.message()
                .is_some_and(|m| m.starts_with("\u{2717} Failed to run /nonexistent/autumn-app: ")),
            "{exit}"
        );
    }

    #[test]
    fn a_listing_that_is_not_json_exits_1_with_the_raw_output() {
        let source = serde_json::from_str::<u8>("x").expect_err("bad JSON");
        let exit = Exit::from(RoutesError::Listing {
            source,
            raw: "junk".into(),
        });
        assert_eq!(exit.code(), 1);
        let message = exit.message().expect("message");
        assert!(message.starts_with("\u{2717} Failed to parse route listing JSON: "));
        assert!(message.ends_with("\nRaw output: junk"));
        let exit = Exit::from(RoutesError::App(AppBinaryError::BuildFailed));
        assert_eq!(exit.message(), Some("\u{2717} Compilation failed"));
    }

    #[cfg(unix)]
    #[test]
    fn dump_routes_reports_each_failure() {
        let error = dump_routes(Path::new("false")).expect_err("exit 1");
        assert!(
            matches!(error, RoutesError::App(AppBinaryError::DumpFailed { .. })),
            "{error}"
        );
        let error = dump_routes(Path::new("true")).expect_err("no JSON");
        assert!(
            matches!(&error, RoutesError::Listing { raw, .. } if raw.is_empty()),
            "{error}"
        );
        let error = dump_routes(Path::new("/nonexistent/autumn-app")).expect_err("no binary");
        assert!(
            matches!(error, RoutesError::App(AppBinaryError::Spawn { .. })),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn read_metadata_reports_each_failure() {
        let error = read_metadata(&mut Command::new("false")).expect_err("exit 1");
        assert!(
            matches!(error, AppBinaryError::MetadataFailed { .. }),
            "{error}"
        );
        let error = read_metadata(&mut Command::new("true")).expect_err("no JSON");
        assert!(matches!(error, AppBinaryError::MetadataParse(_)), "{error}");
        let error = read_metadata(&mut Command::new("/nonexistent/cargo")).expect_err("no cargo");
        assert!(matches!(error, AppBinaryError::MetadataSpawn(_)), "{error}");
        let mut echo = Command::new("echo");
        echo.arg("{}");
        assert_eq!(
            read_metadata(&mut echo).expect("JSON"),
            serde_json::json!({})
        );
    }

    #[cfg(unix)]
    #[test]
    fn run_cargo_build_reports_each_failure() {
        run_cargo_build(&mut Command::new("true")).expect("exit 0");
        let error = run_cargo_build(&mut Command::new("false")).expect_err("exit 1");
        assert!(matches!(error, AppBinaryError::BuildFailed), "{error}");
        let error = run_cargo_build(&mut Command::new("/nonexistent/cargo")).expect_err("no cargo");
        assert!(matches!(error, AppBinaryError::BuildSpawn(_)), "{error}");
        assert!(
            Exit::from(error)
                .message()
                .is_some_and(|m| m.starts_with("\u{2717} Failed to run cargo build: "))
        );
    }
}
