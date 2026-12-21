//! The project scan and its file walk.

use crate::check::Severity;
use crate::routes::CargoFeatures;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use super::features::{Package, requested_names, solve_features};
use super::report::{Finding, Rule};
use super::routes::FnDecl;
use super::source::{off_module_files, scan_off_source, scan_source_with};

// ── Scanner ────────────────────────────────────────────────────────────────

/// Accumulator threaded through the source scan.
#[derive(Debug, Default)]
pub struct Scan {
    pub findings: Vec<Finding>,
    pub(super) files_scanned: usize,
    pub(super) html_blocks: usize,
    /// Every function declaration seen, for route attribution.
    pub(super) fns: Vec<FnDecl>,
    /// Requested feature names that no scanned crate declares.
    pub(super) unknown_features: Vec<String>,
}

impl Scan {
    pub(super) fn push(
        &mut self,
        rule: Rule,
        element: &str,
        line: usize,
        column: usize,
        file: &str,
    ) {
        self.findings.push(Finding {
            file: file.to_owned(),
            line,
            element: element.to_owned(),
            rule_id: rule.rule_id(),
            wcag: rule.wcag(),
            severity: Severity::Serious,
            message: rule.message(),
            hint: rule.hint(),
            routes: Vec::new(),
            column,
        });
    }
}

/// [`scan_project_with`], with the default features of each crate only.
#[cfg(test)]
pub fn scan_project(root: &Path) -> std::io::Result<Scan> {
    scan_project_with(root, &CargoFeatures::default())
}

/// Walk `root` recursively and scan every `.rs` file for raw-`html!` markup.
///
/// The scan ROOT read is fatal: a misspelled/unreadable/nonexistent path must
/// fail hard, not silently yield zero findings — a zero-findings run prints
/// PASS and would let a CI typo disable the whole audit. `std::fs::read_dir`
/// surfaces all three failure modes (path absent, path is not a directory, or
/// the directory is unreadable). A genuinely empty-but-readable directory reads
/// fine here and legitimately produces an empty file list (zero findings, exit
/// 0). Nested subdir read errors *during recursion* remain best-effort
/// (swallowed by [`collect_rs_files`]), mirroring `autumn i18n check`.
///
/// `cfg(feature = "…")` reads the features of each crate as
/// [`CrateFeatures`] solves them.
pub fn scan_project_with(root: &Path, features: &CargoFeatures) -> std::io::Result<Scan> {
    std::fs::read_dir(root)?;
    let mut crates = CrateFeatures::new(features);
    let mut scan = Scan::default();
    let mut files = Vec::new();
    collect_rs_files(root, &mut files);
    files.sort();
    crates.resolve(&files);
    let off = off_module_files(&files, &mut crates);
    for path in files {
        let Ok(src) = std::fs::read_to_string(&path) else {
            continue;
        };
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .into_owned();
        if off.contains(&path) {
            scan_off_source(&src, &rel, &mut scan);
        } else {
            scan_source_with(&src, &rel, crates.for_file(&path), &mut scan);
        }
        scan.files_scanned += 1;
    }
    scan.unknown_features = crates.unknown();
    Ok(scan)
}

pub(super) fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        // Never follow symlinks: a symlinked directory cycle would recurse forever.
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if file_type.is_dir() {
            // Test code is not shipped markup, so `tests` dirs are skipped (#1934).
            // The skip is relative to the scan root: a fixture dir passed as the
            // root itself is still scanned.
            if name == "target" || name == "tests" || name.starts_with('.') {
                continue;
            }
            collect_rs_files(&path, out);
        } else if file_type.is_file() && path.extension().and_then(|s| s.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

/// The features that `cfg(feature = "…")` reads as on in each crate of a scan.
///
/// A call edge or an item under a `cfg` that is false for these features is
/// dropped (issue #2666). A predicate the scan cannot decide keeps it.
///
/// The scan solves the features as `cargo build --workspace` solves them
/// (issue #3458). A `--features` name is on in each crate that declares it.
/// A crate also turns on the features that it asks for in a path dependency
/// of the same workspace.
pub(super) struct CrateFeatures<'a> {
    selection: &'a CargoFeatures,
    /// The nearest `Cargo.toml` of each directory.
    manifest_of: HashMap<PathBuf, Option<PathBuf>>,
    /// The enabled features of each manifest. `None` for a manifest with no
    /// package.
    by_manifest: HashMap<PathBuf, Option<BTreeSet<String>>>,
    /// The features that the scanned crates declare. `None` when no scanned
    /// crate has a package.
    declared: Option<BTreeSet<String>>,
}

impl<'a> CrateFeatures<'a> {
    fn new(selection: &'a CargoFeatures) -> Self {
        Self {
            selection,
            manifest_of: HashMap::new(),
            by_manifest: HashMap::new(),
            declared: None,
        }
    }

    /// The requested names that no scanned crate declares. A `pkg/feature` or
    /// `dep:name` name is Cargo's to resolve, so it is not reported.
    fn unknown(&self) -> Vec<String> {
        let Some(declared) = &self.declared else {
            return Vec::new();
        };
        requested_names(self.selection)
            .into_iter()
            .filter(|name| !name.contains(['/', ':']) && !declared.contains(name))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// The nearest `Cargo.toml` of `file`, as Cargo finds it.
    fn manifest_for(&mut self, file: &Path) -> Option<PathBuf> {
        let dir = std::path::absolute(file).ok()?.parent()?.to_path_buf();
        self.manifest_of
            .entry(dir)
            .or_insert_with_key(|dir| {
                dir.ancestors()
                    .map(|dir| dir.join("Cargo.toml"))
                    .find(|path| path.is_file())
            })
            .clone()
    }

    /// Read the manifest of each file, and solve the features of each crate.
    fn resolve(&mut self, files: &[PathBuf]) {
        let manifests: BTreeSet<PathBuf> = files
            .iter()
            .filter_map(|file| self.manifest_for(file))
            .collect();
        let mut packages = Vec::new();
        for manifest in manifests {
            match Package::read(&manifest) {
                Some(package) => {
                    self.declared
                        .get_or_insert_with(BTreeSet::new)
                        .extend(package.declared.iter().cloned());
                    packages.push(package);
                }
                None => {
                    self.by_manifest.insert(manifest, None);
                }
            }
        }
        let enabled = solve_features(&packages, self.selection);
        for (package, enabled) in packages.into_iter().zip(enabled) {
            self.by_manifest.insert(package.manifest, Some(enabled));
        }
    }

    /// The enabled features of the crate that holds `file`. `None` when there
    /// is no manifest, or it has no package: the scan then decides no feature
    /// predicate.
    pub(super) fn for_file(&mut self, file: &Path) -> Option<&BTreeSet<String>> {
        let manifest = self.manifest_for(file)?;
        self.by_manifest.get(&manifest)?.as_ref()
    }
}
