//! `autumn contracts`: publish a release's wire contract and check the next
//! release against it.
//!
//! `export` runs a dedicated `cargo check` pass and joins the descriptors it
//! writes into one sorted bundle. `check` compares the current build's bundle
//! with a deployed one, in both deploy windows, and names a safe deploy order
//! when only one exists. See `docs/guide/wire-contracts.md`.

pub mod avro;
pub mod bundle;
pub mod compat;
pub mod proto;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use autumn_macros_support::wire::Crates;
use bundle::Bundle;
use compat::Order;

use crate::exit::Exit;
use crate::routes::CargoFeatures;

/// Which crates the export pass checks.
#[derive(Debug, Clone, Default)]
pub struct PassOptions {
    /// `-p` packages. Empty means the whole workspace.
    pub packages: Vec<String>,
    /// Feature flags for `cargo check`.
    pub features: CargoFeatures,
}

impl PassOptions {
    /// The `cargo check` arguments for this selection.
    #[must_use]
    pub fn cargo_args(&self) -> Vec<String> {
        let mut args = vec!["check".to_owned(), "--quiet".to_owned()];
        if self.packages.is_empty() {
            args.push("--workspace".to_owned());
        }
        for package in &self.packages {
            args.push("--package".to_owned());
            args.push(package.clone());
        }
        args.extend(self.features.to_args());
        args
    }
}

/// Options for `autumn contracts export`.
#[derive(Debug, Clone)]
pub struct ExportOptions {
    /// Where to write the bundle, or the proto directory. `None` writes the
    /// bundle to stdout.
    pub out: Option<PathBuf>,
    /// A bundle file, or a directory of descriptors to join with no build
    /// and no dependency graph. `None` runs the export pass.
    pub from: Option<PathBuf>,
    /// The crates to check.
    pub pass: PassOptions,
    /// Write protobuf files instead of the bundle.
    pub proto: Option<ProtoArgs>,
    /// Write Avro schemas instead of the bundle.
    pub avro: Option<AvroArgs>,
}

/// Options for `autumn contracts export --avro`.
#[derive(Debug, Clone)]
pub struct AvroArgs {
    /// Write nothing. Fail when a file would change.
    pub check: bool,
    /// What the export writes in addition to the events.
    pub options: avro::AvroOptions,
}

/// Options for `autumn contracts export --proto`.
#[derive(Debug, Clone)]
pub struct ProtoArgs {
    /// The lock file of field numbers. `None` is `proto.lock` beside the
    /// output directory.
    pub lock: Option<PathBuf>,
    /// Write nothing. Fail when the lock or a file would change.
    pub check: bool,
    /// What the export adds to the plain mapping.
    pub options: proto::ProtoOptions,
}

/// Exit code of `--check`: the export would change a file.
pub const EXIT_STALE: i32 = 1;

/// Options for `autumn contracts check`.
#[derive(Debug, Clone)]
pub struct CheckOptions {
    /// The deployed release: a bundle file, an `http(s)` URL, or a git ref.
    pub against: String,
    /// A bundle for the current build. `None` runs the export pass.
    pub current: Option<PathBuf>,
    /// The deploy order the operator plans.
    pub order: Order,
    /// Accept an `http://` URL for `against`.
    pub allow_http: bool,
    /// The crates to check.
    pub pass: PassOptions,
}

/// Where the deployed bundle comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Against {
    /// A bundle file on disk.
    File(PathBuf),
    /// A bundle at an `http://` or `https://` URL.
    Url(String),
    /// A git ref: export a bundle from that commit.
    GitRef(String),
}

impl Against {
    /// Classify an `--against` value. A file that exists wins, then a URL,
    /// then a git ref.
    #[must_use]
    pub fn classify(value: &str, is_file: impl Fn(&Path) -> bool) -> Self {
        if is_file(Path::new(value)) {
            Self::File(PathBuf::from(value))
        } else if value.starts_with("https://") || value.starts_with("http://") {
            Self::Url(value.to_owned())
        } else {
            Self::GitRef(value.to_owned())
        }
    }
}

/// Run `autumn contracts export`.
///
/// # Errors
///
/// An [`Exit`] with [`EXIT_ERROR`] when the export cannot run, or
/// [`EXIT_STALE`] when `--check` finds a stale export.
pub fn run_export(opts: &ExportOptions) -> Result<(), Exit> {
    let bundle = opts
        .from
        .as_deref()
        .map_or_else(
            || export_pass(Path::new("."), &opts.pass),
            |from| {
                if from.is_file() {
                    read_bundle(from)
                } else {
                    Bundle::from_dir(from)
                }
            },
        )
        .map_err(|e| fail(&e))?;
    if let Some(args) = &opts.avro {
        let Some(out) = &opts.out else {
            return Err(fail("`--avro` needs `--out <DIR>`"));
        };
        match run_avro(&bundle, out, args) {
            Ok(changes) if args.check && !changes.is_empty() => {
                for change in &changes {
                    eprintln!("\u{2717} {change}");
                }
                return Err(Exit::failure(
                    "The Avro export is not up to date. Run `autumn contracts export --avro \
                     --out <DIR>` again. Then commit the files.",
                )
                .with_code(EXIT_STALE));
            }
            Ok(_) if args.check => eprintln!("The Avro export is up to date."),
            Ok(changes) => eprintln!(
                "Wrote the Avro export to {} ({} change(s)).",
                out.display(),
                changes.len()
            ),
            Err(e) => return Err(fail(&e)),
        }
        return Ok(());
    }
    if let Some(args) = &opts.proto {
        let Some(out) = &opts.out else {
            return Err(fail("`--proto` needs `--out <DIR>`"));
        };
        match run_proto(&bundle, out, args) {
            Ok(changes) if args.check && !changes.is_empty() => {
                for change in &changes {
                    eprintln!("\u{2717} {change}");
                }
                return Err(Exit::failure(
                    "The proto export is not up to date. Run `autumn contracts export --proto \
                     --out <DIR>` again. Then commit the files and the lock.",
                )
                .with_code(EXIT_STALE));
            }
            Ok(_) if args.check => eprintln!("The proto export and its lock are up to date."),
            Ok(changes) => eprintln!(
                "Wrote the proto export to {} ({} change(s)) and the lock to {}.",
                out.display(),
                changes.len(),
                args.lock
                    .clone()
                    .unwrap_or_else(|| default_lock(out))
                    .display()
            ),
            Err(e) => return Err(fail(&e)),
        }
        return Ok(());
    }
    let bytes = bundle.to_bytes();
    let Some(path) = &opts.out else {
        use std::io::Write as _;
        std::io::stdout()
            .write_all(&bytes)
            .map_err(|e| fail(&format!("write stdout: {e}")))?;
        return Ok(());
    };
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| fail(&format!("create {}: {e}", parent.display())))?;
    }
    std::fs::write(path, &bytes).map_err(|e| fail(&format!("write {}: {e}", path.display())))?;
    for unresolved in &bundle.unresolved {
        eprintln!("warning: event consumer not in the bundle: {unresolved}");
    }
    eprintln!(
        "Wrote {} endpoint(s), {} call(s), {} event(s) and {} event consumer(s) to {}.",
        bundle.endpoints.len(),
        bundle.callers.len(),
        bundle.events.len(),
        bundle.listeners.len(),
        path.display()
    );
    Ok(())
}

/// Export `bundle` as protobuf files in `out`, with the numbers in the lock.
///
/// Returns each change: a file or the lock that differs, and a stale
/// `.proto` file under `out/autumn/`. With `check`, it writes nothing.
///
/// # Errors
/// The lock does not parse, the export fails, or a file cannot be written.
pub fn run_proto(bundle: &Bundle, out: &Path, args: &ProtoArgs) -> Result<Vec<String>, String> {
    let lock_path = args.lock.clone().unwrap_or_else(|| default_lock(out));
    let old_text = match read_lf(&lock_path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("read {}: {e}", lock_path.display())),
    };
    let base = match &old_text {
        Some(text) => {
            proto::lock::Lock::parse(text).map_err(|e| format!("{}: {e}", lock_path.display()))?
        }
        None => proto::lock::Lock::default(),
    };
    let export = proto::export(bundle, &base, args.options)?;

    let mut changes = Vec::new();
    let lock_text = export.lock.render();
    match &old_text {
        None => changes.push(format!("{}: the lock file is missing", lock_path.display())),
        Some(old) if *old != lock_text => changes.push(format!(
            "{}: the export adds, moves or reserves a field number",
            lock_path.display()
        )),
        Some(_) => {}
    }
    for (path, text) in &export.files {
        let file = out.join(path);
        if read_lf(&file).ok().as_deref() != Some(text.as_str()) {
            changes.push(format!("{}: differs from the export", file.display()));
        }
    }
    let existing = written_protos(out);
    let stale: Vec<&PathBuf> = existing
        .iter()
        .filter(|file| !export.files.contains_key(&relative(out, file)))
        .collect();
    for file in &stale {
        changes.push(format!(
            "{}: the export no longer writes it",
            file.display()
        ));
    }
    if args.check {
        return Ok(changes);
    }
    if old_text.is_none() && !existing.is_empty() {
        eprintln!(
            "warning: {} does not exist, so the export starts a new lock. {} has `.proto` \
             files from an earlier export. If their lock is in another place, pass `--lock`.",
            lock_path.display(),
            out.display()
        );
    }

    for (path, text) in &export.files {
        let file = out.join(path);
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        std::fs::write(&file, text).map_err(|e| format!("write {}: {e}", file.display()))?;
    }
    for file in &stale {
        std::fs::remove_file(file).map_err(|e| format!("remove {}: {e}", file.display()))?;
        eprintln!(
            "Removed {}: the export no longer writes it.",
            file.display()
        );
    }
    if let Some(parent) = lock_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    std::fs::write(&lock_path, lock_text)
        .map_err(|e| format!("write {}: {e}", lock_path.display()))?;
    Ok(changes)
}

/// Export `bundle` as Avro schemas in `out`.
///
/// Returns each change: a file that is missing or differs, and a stale
/// schema that the export wrote before. With `check`, it writes nothing.
///
/// # Errors
/// The export refuses a form, a target is a link, or a file cannot be
/// written.
pub fn run_avro(bundle: &Bundle, out: &Path, args: &AvroArgs) -> Result<Vec<String>, String> {
    let export = avro::export(bundle, args.options)?;
    let mut changes = Vec::new();
    for (path, text) in &export.files {
        let file = out.join(path);
        match read_lf(&file) {
            Ok(have) if have == *text => {}
            Ok(_) => changes.push(format!("{}: differs from the export", file.display())),
            Err(_) => changes.push(format!("{}: is missing", file.display())),
        }
    }
    let stale = stale_avro(out, &export.files);
    let endpoint_files = stale
        .iter()
        .filter(|file| file.parent() == Some(out.join(avro::ENDPOINTS_DIR).as_path()))
        .count();
    for file in &stale {
        changes.push(format!(
            "{}: the export no longer writes it",
            file.display()
        ));
    }
    if endpoint_files > 0 && !args.options.endpoints {
        eprintln!(
            "note: {endpoint_files} body schema(s) under {} are stale because `--endpoints` \
             is off. Pass `--endpoints` to keep them.",
            out.join(avro::ENDPOINTS_DIR).display()
        );
    }
    if args.check {
        return Ok(changes);
    }
    for path in export.files.keys() {
        let file = out.join(path);
        let dir = file.parent().filter(|d| *d != out);
        for target in std::iter::once(file.as_path()).chain(dir) {
            if std::fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(format!(
                    "{} is a link. The Avro export does not write through a link",
                    target.display()
                ));
            }
        }
    }
    // Remove first: on a file system that ignores case, a topic renamed only
    // in case is then written under its new name.
    for file in &stale {
        std::fs::remove_file(file).map_err(|e| format!("remove {}: {e}", file.display()))?;
        eprintln!(
            "Removed {}: the export no longer writes it.",
            file.display()
        );
    }
    for (path, text) in &export.files {
        let file = out.join(path);
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        std::fs::write(&file, text).map_err(|e| format!("write {}: {e}", file.display()))?;
    }
    Ok(changes)
}

/// Each `.avsc` file in `out` and in `out/endpoints/` that the export wrote
/// before and does not write now. A file has the export's marker. The walk
/// does not go deeper, so a schema in another directory stays.
fn stale_avro(out: &Path, files: &std::collections::BTreeMap<String, String>) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for dir in [out.to_path_buf(), out.join(avro::ENDPOINTS_DIR)] {
        // A linked `endpoints` directory is not the export's: its files
        // belong to the link target.
        if dir != out && std::fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_symlink()) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        paths.sort();
        found.extend(paths.into_iter().filter(|path| {
            std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
                && path.extension().is_some_and(|e| e == "avsc")
                && !files.contains_key(&relative(out, path))
                && read_lf(path).is_ok_and(|text| avro::is_exported(&text))
        }));
    }
    found
}

/// `proto.lock` beside the output directory: `contracts/proto/` has
/// `contracts/proto.lock`.
#[must_use]
pub fn default_lock(out: &Path) -> PathBuf {
    out.parent()
        .map_or_else(|| PathBuf::from("proto.lock"), |p| p.join("proto.lock"))
}

/// A text file with CRLF read as LF. A checkout can change the line ends,
/// and the comparison does not count that.
fn read_lf(path: &Path) -> std::io::Result<String> {
    std::fs::read_to_string(path).map(|text| text.replace("\r\n", "\n"))
}

/// `file` relative to `out`, with `/`.
fn relative(out: &Path, file: &Path) -> String {
    file.strip_prefix(out)
        .map(|p| {
            p.components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_default()
}

/// Each `.proto` file under `out/autumn/` that the export wrote: it starts
/// with the export's header. A file without it is left alone.
fn written_protos(out: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    list_files(&out.join("autumn"), "proto", &mut found);
    found.retain(|file| read_lf(file).is_ok_and(|text| text.starts_with(proto::HEADER)));
    found
}

/// Every file under `dir` with the extension `ext`, sorted. A link is not
/// followed, so the walk stays in `dir`.
fn list_files(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    for path in paths {
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            list_files(&path, ext, out);
        } else if meta.is_file() && path.extension().is_some_and(|e| e == ext) {
            out.push(path);
        }
    }
}

/// Run `autumn contracts check`. Exits with the report's code.
///
/// # Errors
///
/// An [`Exit`] with the report's code when the change is not safe, or
/// [`EXIT_ERROR`] when the check cannot run.
pub fn run_check(opts: &CheckOptions) -> Result<(), Exit> {
    let deployed =
        load_against(&opts.against, opts.allow_http, &opts.pass).map_err(|e| fail(&e))?;
    let current = opts
        .current
        .as_deref()
        .map_or_else(|| export_pass(Path::new("."), &opts.pass), read_bundle)
        .map_err(|e| fail(&e))?;
    let report = compat::compare(&deployed, &current);
    print!("{}", report.render(opts.order));
    Exit::check(report.exit_code(opts.order))
}

/// Exit code: the tool could not run the check. It is not a verdict.
pub const EXIT_ERROR: i32 = 4;

/// Exit [`EXIT_ERROR`] with `\u{2717} <message>`.
fn fail(message: &str) -> Exit {
    Exit::failure(format!("\u{2717} {message}")).with_code(EXIT_ERROR)
}

/// The largest bundle a URL may serve.
const MAX_BUNDLE_BYTES: u64 = 16 * 1024 * 1024;

/// Read and parse a bundle file.
fn read_bundle(path: &Path) -> Result<Bundle, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    Bundle::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// Load the deployed bundle from a file, a URL, or a git ref.
fn load_against(value: &str, allow_http: bool, pass: &PassOptions) -> Result<Bundle, String> {
    match Against::classify(value, Path::is_file) {
        Against::File(path) => read_bundle(&path),
        Against::Url(url) => fetch_bundle(&url, allow_http),
        Against::GitRef(git_ref) => export_at_ref(&git_ref, pass),
    }
}

/// Download a bundle.
///
/// An `http://` URL needs `--allow-http`: a party in the path could serve a
/// bundle with no callers, and every change would then read as safe. A
/// redirect may not go from `https` to `http`.
fn fetch_bundle(url: &str, allow_http: bool) -> Result<Bundle, String> {
    use std::io::Read as _;
    if url.starts_with("http://") && !allow_http {
        return Err(format!(
            "refusing plain-http bundle URL {url}; use https, or pass --allow-http"
        ));
    }
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            let downgrade = attempt.url().scheme() == "http"
                && attempt.previous().iter().any(|u| u.scheme() == "https");
            if downgrade {
                attempt.error("redirect from https to http")
            } else if attempt.previous().len() > 5 {
                attempt.error("too many redirects")
            } else {
                attempt.follow()
            }
        }))
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let response = client
        .get(url)
        .send()
        .map_err(|e| format!("fetch {url}: {e}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("fetch {url}: HTTP {status}"));
    }
    let mut bytes = Vec::new();
    response
        .take(MAX_BUNDLE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("fetch {url}: {e}"))?;
    if bytes.len() as u64 > MAX_BUNDLE_BYTES {
        return Err(format!(
            "fetch {url}: the bundle is larger than {MAX_BUNDLE_BYTES} bytes"
        ));
    }
    Bundle::from_slice(&bytes).map_err(|e| format!("{url}: {e}"))
}

/// A temporary git worktree. Drop removes it, also after an error or a panic.
struct Worktree {
    top: PathBuf,
    path: PathBuf,
    _scratch: tempfile::TempDir,
}

impl Worktree {
    fn add(top: &Path, commit: &str) -> Result<Self, String> {
        let scratch = tempfile::tempdir().map_err(|e| format!("temp dir: {e}"))?;
        let path = scratch.path().join("tree");
        let text = path.to_string_lossy().into_owned();
        git(
            top,
            &["worktree", "add", "--detach", "--quiet", &text, commit],
        )?;
        Ok(Self {
            top: top.to_path_buf(),
            path,
            _scratch: scratch,
        })
    }
}

impl Drop for Worktree {
    fn drop(&mut self) {
        let text = self.path.to_string_lossy().into_owned();
        if git(&self.top, &["worktree", "remove", "--force", &text]).is_err() {
            let _ = std::fs::remove_dir_all(&self.path);
            let _ = git(&self.top, &["worktree", "prune"]);
        }
    }
}

/// Export a bundle from another commit, in a temporary git worktree.
///
/// The pass uses its own target directory under this workspace's target
/// directory. Cargo names a path crate's artifacts by its path relative to the
/// workspace root, so a shared directory would mix the two commits' crates.
/// The directory stays, so dependencies compile only once.
fn export_at_ref(git_ref: &str, pass: &PassOptions) -> Result<Bundle, String> {
    let commit = git(
        Path::new("."),
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{git_ref}^{{commit}}"),
        ],
    )
    .map_err(|e| format!("`{git_ref}` is not a bundle file, an http(s) URL, or a git ref: {e}"))?;
    let top = PathBuf::from(git(Path::new("."), &["rev-parse", "--show-toplevel"])?);
    let here = std::env::current_dir().map_err(|e| format!("current dir: {e}"))?;
    let here = here.canonicalize().unwrap_or(here);
    let top = top.canonicalize().unwrap_or(top);
    let relative = here
        .strip_prefix(&top)
        .unwrap_or_else(|_| Path::new(""))
        .to_path_buf();
    let target = target_dir(&metadata(Path::new("."))?)?.join("autumn-contracts-ref");

    let tree = Worktree::add(&top, &commit)?;
    let workspace = tree.path.join(&relative);
    if !workspace.is_dir() {
        return Err(format!(
            "`{}` does not exist at `{git_ref}`",
            relative.display()
        ));
    }
    let pass = packages_at(&workspace, pass, git_ref)?;
    run_pass(&workspace, &pass, Some(&target)).map_err(|e| format!("export at `{git_ref}`: {e}"))
}

/// Keep only the `-p` packages that exist in `workspace`. A release that adds
/// a service has no such package at an older commit.
fn packages_at(workspace: &Path, pass: &PassOptions, git_ref: &str) -> Result<PassOptions, String> {
    if pass.packages.is_empty() {
        return Ok(pass.clone());
    }
    let meta = metadata(workspace)?;
    let names: Vec<&str> = meta
        .get("packages")
        .and_then(serde_json::Value::as_array)
        .map(|packages| {
            packages
                .iter()
                .filter_map(|p| p.get("name").and_then(serde_json::Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    let (kept, dropped): (Vec<String>, Vec<String>) = pass
        .packages
        .iter()
        .cloned()
        .partition(|p| names.contains(&p.as_str()));
    if !dropped.is_empty() {
        eprintln!(
            "Not at `{git_ref}`, so not checked there: {}.",
            dropped.join(", ")
        );
    }
    if kept.is_empty() {
        return Err(format!("none of the -p packages exist at `{git_ref}`"));
    }
    Ok(PassOptions {
        packages: kept,
        features: pass.features.clone(),
    })
}

/// Run git and return its trimmed stdout.
fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .map_err(|e| format!("run git: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// `cargo metadata --no-deps` for the workspace at `workspace`.
fn metadata(workspace: &Path) -> Result<serde_json::Value, String> {
    let out = Command::new("cargo")
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .current_dir(workspace)
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("run cargo metadata: {e}"))?;
    if !out.status.success() {
        return Err("cargo metadata failed".to_owned());
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("cargo metadata: {e}"))
}

/// Full `cargo metadata` for the workspace at `workspace`, with the resolve
/// graph of every package the pass builds, also those outside the
/// workspace.
fn resolved_metadata(workspace: &Path, pass: &PassOptions) -> Result<serde_json::Value, String> {
    let out = Command::new("cargo")
        .args(["metadata", "--format-version", "1"])
        .args(pass.features.to_args())
        .current_dir(workspace)
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("run cargo metadata: {e}"))?;
    if !out.status.success() {
        return Err("cargo metadata failed".to_owned());
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("cargo metadata: {e}"))
}

/// The dependency graph in `cargo metadata` output: normal and build
/// dependencies, with the name each one has in source. A dev-dependency is
/// left out: the pass checks no test.
///
/// The resolve graph covers every package, also those outside the
/// workspace. Output with no resolve graph (`--no-deps`) gives the edges of
/// the workspace members only.
fn crates_of(meta: &serde_json::Value) -> Crates {
    let resolve = meta
        .get("resolve")
        .and_then(|r| r.get("nodes"))
        .and_then(serde_json::Value::as_array);
    if let Some(nodes) = resolve {
        return crates_of_resolve(meta, nodes);
    }
    let mut crates = Crates::default();
    let packages = meta
        .get("packages")
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    for package in packages {
        let Some(name) = package.get("name").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let deps = package
            .get("dependencies")
            .and_then(serde_json::Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        for dep in deps {
            if dep.get("kind").and_then(serde_json::Value::as_str) == Some("dev") {
                continue;
            }
            let Some(target) = dep.get("name").and_then(serde_json::Value::as_str) else {
                continue;
            };
            let extern_name = dep
                .get("rename")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(target);
            crates.add_dependency(name, extern_name, target);
        }
    }
    crates
}

/// The string at `key` in `value`, if it is one.
fn str_of<'v>(value: &'v serde_json::Value, key: &str) -> Option<&'v str> {
    value.get(key).and_then(serde_json::Value::as_str)
}

/// The graph from the resolve nodes of `cargo metadata`.
fn crates_of_resolve(meta: &serde_json::Value, nodes: &[serde_json::Value]) -> Crates {
    let names: std::collections::BTreeMap<&str, &str> = meta
        .get("packages")
        .and_then(serde_json::Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|p| Some((str_of(p, "id")?, str_of(p, "name")?)))
        .collect();
    let mut crates = Crates::default();
    for node in nodes {
        let Some(package) = str_of(node, "id").and_then(|id| names.get(id)) else {
            continue;
        };
        let deps = node
            .get("deps")
            .and_then(serde_json::Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        for dep in deps {
            let only_dev = dep
                .get("dep_kinds")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|kinds| {
                    !kinds.is_empty() && kinds.iter().all(|k| str_of(k, "kind") == Some("dev"))
                });
            let (Some(extern_name), Some(target)) = (
                str_of(dep, "name"),
                str_of(dep, "pkg").and_then(|id| names.get(id)),
            ) else {
                continue;
            };
            if !only_dev {
                crates.add_dependency(package, extern_name, target);
            }
        }
    }
    crates
}

/// The target directory in `cargo metadata` output.
fn target_dir(meta: &serde_json::Value) -> Result<PathBuf, String> {
    meta.get("target_directory")
        .and_then(serde_json::Value::as_str)
        .map(PathBuf::from)
        .ok_or_else(|| "cargo metadata has no `target_directory`".to_owned())
}

/// Export the bundle of the workspace at `workspace`.
fn export_pass(workspace: &Path, pass: &PassOptions) -> Result<Bundle, String> {
    run_pass(workspace, pass, None)
}

/// The dedicated pass: `cargo check` with a new, empty contract directory.
///
/// The wire macros read `AUTUMN_CONTRACT_DIR` through `option_env!`, so cargo
/// rebuilds every crate that uses them when the value changes. A new
/// directory each time makes every wire macro run and write its descriptor,
/// so a cached build cannot leave a descriptor out. The pass also turns off a
/// rustc wrapper such as sccache: a wrapper that replays a cached compile does
/// not run the macros. `AUTUMN_CONTRACT_STRICT` makes a failed descriptor
/// write a compile error, so a lost file cannot shrink the bundle.
fn run_pass(workspace: &Path, pass: &PassOptions, target: Option<&Path>) -> Result<Bundle, String> {
    let out = tempfile::Builder::new()
        .prefix("autumn-contracts-")
        .tempdir()
        .map_err(|e| format!("temp dir: {e}"))?;
    let mut cmd = Command::new("cargo");
    cmd.args(pass.cargo_args())
        .current_dir(workspace)
        .env("AUTUMN_CONTRACT_DIR", out.path())
        .env("AUTUMN_CONTRACT_STRICT", "1")
        .env("RUSTC_WRAPPER", "")
        .env("RUSTC_WORKSPACE_WRAPPER", "")
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    if let Some(target) = target {
        cmd.env("CARGO_TARGET_DIR", target);
    }
    eprintln!(
        "Building the wire contract (cargo {}).",
        pass.cargo_args().join(" ")
    );
    let status = cmd.status().map_err(|e| format!("run cargo: {e}"))?;
    if !status.success() {
        return Err("cargo check failed; the contract needs a build that compiles".to_owned());
    }
    let crates = crates_of(&resolved_metadata(workspace, pass)?);
    Bundle::from_dir_with(out.path(), Some(&crates))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_exists_is_a_bundle() {
        assert_eq!(
            Against::classify("deployed.json", |_| true),
            Against::File(PathBuf::from("deployed.json"))
        );
    }

    #[test]
    fn an_http_value_is_a_url() {
        assert_eq!(
            Against::classify("https://example.com/c.json", |_| false),
            Against::Url("https://example.com/c.json".to_owned())
        );
        assert_eq!(
            Against::classify("http://localhost/c.json", |_| false),
            Against::Url("http://localhost/c.json".to_owned())
        );
    }

    #[test]
    fn anything_else_is_a_git_ref() {
        assert_eq!(
            Against::classify("origin/main", |_| false),
            Against::GitRef("origin/main".to_owned())
        );
    }

    #[test]
    fn the_dependency_graph_keeps_renames_and_leaves_out_dev_dependencies() {
        let meta = serde_json::json!({
            "packages": [{
                "name": "mesh-storefront",
                "dependencies": [
                    {"name": "mesh-catalog", "rename": null, "kind": null},
                    {"name": "shared-dto", "rename": "dto", "kind": null},
                    {"name": "test-kit", "rename": null, "kind": "dev"}
                ]
            }]
        });
        let crates = crates_of(&meta);
        assert_eq!(
            crates.dependency("mesh-storefront", "mesh_catalog"),
            Some("mesh-catalog")
        );
        assert_eq!(
            crates.dependency("mesh-storefront", "dto"),
            Some("shared-dto")
        );
        assert!(!crates.reaches("mesh-storefront", "test-kit"));
    }

    #[test]
    fn the_dependency_graph_follows_crates_outside_the_workspace() {
        // `app` is the only workspace member. `api` and `shared` come from a
        // registry, and only the resolve graph knows that `api` uses `shared`.
        let meta = serde_json::json!({
            "packages": [
                {"id": "app-id", "name": "app", "dependencies": []},
                {"id": "api-id", "name": "api", "dependencies": []},
                {"id": "shared-id", "name": "shared-dto", "dependencies": []},
                {"id": "kit-id", "name": "test-kit", "dependencies": []}
            ],
            "resolve": {"nodes": [
                {"id": "app-id", "deps": [
                    {"name": "api", "pkg": "api-id", "dep_kinds": [{"kind": null}]},
                    {"name": "test_kit", "pkg": "kit-id", "dep_kinds": [{"kind": "dev"}]}
                ]},
                {"id": "api-id", "deps": [
                    {"name": "shared", "pkg": "shared-id", "dep_kinds": [{"kind": null}]}
                ]},
                {"id": "shared-id", "deps": []}
            ]}
        });
        let crates = crates_of(&meta);
        assert_eq!(crates.dependency("api", "shared"), Some("shared-dto"));
        assert!(crates.reaches("app", "shared-dto"));
        assert!(!crates.reaches("app", "test-kit"));
    }

    #[test]
    fn the_pass_checks_the_workspace_unless_packages_are_named() {
        let all = PassOptions::default();
        assert!(all.cargo_args().contains(&"--workspace".to_owned()));
        let some = PassOptions {
            packages: vec!["mesh-catalog".to_owned()],
            features: CargoFeatures::default(),
        };
        let args = some.cargo_args();
        assert!(!args.contains(&"--workspace".to_owned()));
        assert!(args.windows(2).any(|w| w == ["--package", "mesh-catalog"]));
    }
}
