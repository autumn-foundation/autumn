//! Find the project's source files and scan them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::EdgeScan;
use super::features::{
    enabled_features_from_manifest_for_resolver, resolver_v1_is_in_effect,
    rust_crate_name_from_manifest,
};
use super::sources::{
    collect_rs_files, lexically_normalize_path, path_attribute_module_paths, scan_bin_crate_tree,
    scan_source, scan_source_with_context,
};
use super::target_cfg::TargetCfgPredicate;

/// [`resolve_edge_scan_with_extra_file`] with no explicitly-requested
/// features and no extra file. Every real caller now passes its own
/// requested-features list (`build.rs`'s `--features x`, `doctor/runner.rs`'s
/// always-empty `&[]`) and its own resolved capsule bin, so this convenience
/// wrapper is test-only — like [`scan_sources`], nothing outside a test
/// build calls it.
#[cfg(test)]
#[must_use]
pub(super) fn resolve_edge_scan(project_root: &Path) -> EdgeScan {
    resolve_edge_scan_with_extra_file(project_root, &[], None)
}

/// The ordinary `src/` walk's own file list, filtered against what the
/// custom `[lib] path`/capsule `[[bin]] path` trees already scanned:
/// `claimed` (from a custom `[lib] path`) is always excluded — that tree
/// IS the one-and-only library, so there is no separate identity left to
/// credit. `capsule_claimed` is more nuanced: a file the CAPSULE tree
/// touched is not always capsule-exclusive, since real Rust independently
/// compiles the same physical file twice when the capsule reaches it via
/// an EXPLICIT `#[path]` alias to an otherwise-ordinary library file
/// (`#[path = "../handlers.rs"] mod local_handlers;` in a capsule root,
/// where `src/handlers.rs` is ALSO the library's own `mod handlers;`
/// target) — verified directly via a real build. Unconditionally excluding
/// it, as this scan previously did, dropped the library's own separate
/// registration match entirely.
///
/// The exception in `capsule_aliased` is scoped to files reached via an
/// explicit `#[path]` alias specifically, never the tree's own root or a
/// CONVENTIONALLY resolved submodule: those two stay unconditionally
/// excluded, preserving round 22's fix, where a capsule's own
/// conventionally-reached `src/bin/` submodule must NOT also be scanned
/// under the ordinary walk's `src/bin/` heuristic's own (there, phantom)
/// identity for that same file (Codex review on #2739, round 44, P2).
pub(super) fn ordinary_walk_sources(
    files: &[PathBuf],
    project_root: &Path,
    claimed: &BTreeSet<PathBuf>,
    capsule_claimed: &BTreeSet<PathBuf>,
    capsule_aliased: &BTreeSet<PathBuf>,
) -> Vec<(String, String)> {
    files
        .iter()
        .filter_map(|path| {
            let rel = path
                .strip_prefix(project_root)
                .unwrap_or(path)
                .to_string_lossy()
                .replace('\\', "/");
            if claimed.contains(path.as_path()) {
                return None;
            }
            if capsule_claimed.contains(path.as_path()) && !capsule_aliased.contains(path.as_path())
            {
                return None;
            }
            let src = std::fs::read_to_string(path).ok()?;
            Some((rel, src))
        })
        .collect()
}

/// Scans each of `sources` under its own identity — an entry in
/// `path_overrides`, when this file has one, otherwise
/// [`crate_context_from_file`]'s ordinary directory-guessed identity.
///
/// A capsule-aliased file (`capsule_aliased`, from
/// [`ordinary_walk_sources`]'s own doc) is scanned here for its SEPARATE,
/// genuinely-independent library identity specifically, bypassing
/// `path_overrides` even when it has an entry for this exact file:
/// `path_overrides` was built by walking EVERY file under `src/`,
/// including the capsule's own tree, so it ALSO independently recorded
/// this exact file's override under the capsule's OWN identity (the same
/// one `scan_bin_crate_tree` already credited it under, via `scan`'s
/// caller). Consulting it here would credit that same wrong
/// (capsule-relative) identity a second time instead of the ordinary
/// walk's own natural guess (Codex review on #2739, round 44, P2).
///
/// [`crate_context_from_file`]: super::sources::crate_context_from_file
pub(super) fn scan_ordinary_sources(
    sources: &[(String, String)],
    project_root: &Path,
    table: Option<&toml::Table>,
    path_overrides: &BTreeMap<String, Vec<(String, Vec<String>)>>,
    capsule_aliased: &BTreeSet<PathBuf>,
    default_features: &BTreeSet<String>,
    scan: &mut EdgeScan,
) {
    let capsule_aliased_rel: BTreeSet<String> = capsule_aliased
        .iter()
        .map(|path| {
            path.strip_prefix(project_root)
                .unwrap_or(path)
                .to_string_lossy()
                .replace('\\', "/")
        })
        .collect();

    for (rel, src) in sources {
        let path_override = if capsule_aliased_rel.contains(rel.as_str()) {
            None
        } else {
            path_overrides.get(rel.as_str())
        };
        if let Some(identities) = path_override {
            for (crate_root, module_path) in identities {
                scan_source_with_context(
                    rel,
                    src,
                    crate_root,
                    module_path.clone(),
                    default_features,
                    scan,
                );
            }
        } else {
            scan_source(rel, src, table, default_features, scan);
        }
    }
}

/// Shared implementation behind [`resolve_edge_scan_with_extra_file`] (its
/// own doc has the full picture — feature resolution, the `src/` walk, the
/// custom-path cases): read the manifest once, resolve
/// BOTH a custom `[lib] path` and a custom edge-capsule `[[bin]] path` (when
/// either is given/present) to their own crate-tree scan, then fill in the
/// rest from the ordinary `src/` walk. Sharing this is what makes the two
/// custom-path features compose — a project can use a custom library path
/// and a custom capsule path at once, and each gets scanned with its own
/// crate identity regardless of the other (Codex review on #2739, round 21,
/// P2, after `resolve_edge_scan_with_extra_file` grew its own separate copy
/// of this logic in round 13 that a later round's `[lib] path` fix never
/// reached).
pub(super) fn resolve_edge_scan_impl(
    project_root: &Path,
    requested_features: &[&str],
    capsule_bin_file: Option<&Path>,
) -> EdgeScan {
    // A missing Cargo.toml enables no features, so every `#[cfg(feature = "...")]` resolves
    // false; an unparseable one still enables `requested_features`.
    let manifest = std::fs::read_to_string(project_root.join("Cargo.toml")).ok();
    let table = manifest
        .as_deref()
        .and_then(|manifest| toml::from_str::<toml::Table>(manifest).ok());
    let resolver_v1 = resolver_v1_is_in_effect(project_root, table.as_ref());
    let default_features = manifest
        .as_deref()
        .map(|manifest| {
            enabled_features_from_manifest_for_resolver(manifest, requested_features, resolver_v1)
        })
        .unwrap_or_default();
    let crate_name = table.as_ref().and_then(rust_crate_name_from_manifest);
    let custom_lib_path = table.as_ref().and_then(custom_lib_path_from_manifest);

    let mut scan = EdgeScan {
        crate_name,
        ..EdgeScan::default()
    };
    let mut claimed: BTreeSet<PathBuf> = BTreeSet::new();
    let mut capsule_claimed: BTreeSet<PathBuf> = BTreeSet::new();

    // A custom `[lib] path` is the library root, inside `src/` or not. It is scanned as a crate
    // tree so its out-of-line submodules resolve against the root's own directory;
    // `crate_context_from_file` would add the enclosing directory (`custom`) as a module.
    if let Some(lib_path) = &custom_lib_path {
        let lib_file = project_root.join(lib_path);
        if lib_file.is_file() {
            let (touched, _aliased) = scan_bin_crate_tree(
                &lib_file,
                project_root,
                "",
                Vec::new(),
                &default_features,
                &mut scan,
            );
            claimed.extend(touched);
        }
    }

    // The capsule's tree is always scanned this way, even for the conventional
    // `src/bin/<name>.rs` and `src/bin/<name>/main.rs` roots: `crate_context_from_file` cannot
    // tell a second flat bin file from a submodule the root loads with `mod routes;` from the
    // same `src/bin/` directory, so the ordinary walk would misidentify that submodule.
    let mut capsule_aliased: BTreeSet<PathBuf> = BTreeSet::new();
    if let Some(file) = capsule_bin_file {
        let (touched, aliased) = scan_bin_crate_tree(
            file,
            project_root,
            "bin:edge-capsule",
            Vec::new(),
            &default_features,
            &mut scan,
        );
        capsule_claimed.extend(touched);
        capsule_aliased.extend(aliased);
    }

    let mut files = Vec::new();
    collect_rs_files(&project_root.join("src"), &mut files);

    // A custom `[lib] path` replaces `src/lib.rs`: Cargo never compiles the conventional file,
    // so a stale handler left in it must not be scanned as a live route. `claimed` covers only
    // files the custom tree's `mod` declarations reach, never this one.
    if let Some(lib_path) = &custom_lib_path {
        let conventional_lib_file = project_root.join("src/lib.rs");
        let custom_lib_file = lexically_normalize_path(&project_root.join(lib_path));
        if custom_lib_file != conventional_lib_file {
            files.retain(|path| path != &conventional_lib_file);
        }
    }
    // Sorted so warnings, doctor details, and the build's route list are stable
    // across platforms and filesystem orderings.
    files.sort();

    // `#[path = "..."] mod name;` changes which file backs `name`, not the module's path, so
    // the ordinary walk's file-mirrors-module guess is wrong for those files.
    let path_overrides =
        path_attribute_module_paths(project_root, table.as_ref(), &default_features);

    // An unreadable file is skipped, as the sibling scanners do.
    let sources: Vec<(String, String)> = ordinary_walk_sources(
        &files,
        project_root,
        &claimed,
        &capsule_claimed,
        &capsule_aliased,
    );

    let sources_rel: BTreeSet<&str> = sources.iter().map(|(rel, _)| rel.as_str()).collect();

    scan_ordinary_sources(
        &sources,
        project_root,
        table.as_ref(),
        &path_overrides,
        &capsule_aliased,
        &default_features,
        &mut scan,
    );
    scan.files_scanned += sources.len();

    // A `#[path]` override can point outside `src/` (`#[path = "../routes.rs"] mod handlers;`),
    // where the walk above never reaches. Scan each such target, and its own out-of-line
    // children, under the identities `path_attribute_module_paths` recorded for it.
    for (target_rel, identities) in &path_overrides {
        if sources_rel.contains(target_rel.as_str()) {
            continue;
        }
        let target_path = project_root.join(target_rel);
        if claimed.contains(&target_path) {
            continue;
        }
        for (crate_root, module_path) in identities {
            let (touched, _aliased) = scan_bin_crate_tree(
                &target_path,
                project_root,
                crate_root,
                module_path.clone(),
                &default_features,
                &mut scan,
            );
            claimed.extend(touched);
        }
    }
    scan
}

/// The library target's own `[lib] path` override, when the manifest sets
/// one — the file Cargo actually compiles as this crate's library root
/// instead of the conventional `src/lib.rs`.
#[must_use]
pub(super) fn custom_lib_path_from_manifest(table: &toml::Table) -> Option<String> {
    table
        .get("lib")
        .and_then(|lib| lib.get("path"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
}

/// Walk `project_root/src` and scan every `.rs` file below it, plus
/// `extra_file` — the edge-capsule bin's own resolved root file, scanned as
/// its own `[[bin]]` crate tree (root file plus every out-of-line submodule
/// it transitively declares) rather than as part of the library. Paths are
/// recorded relative to `project_root` (`src/routes/home.rs`). A missing
/// `src/` yields an empty scan — a project without sources simply has no
/// edge routes.
///
/// `requested_features` are feature names asked for on the command line
/// (`autumn build --features x`, forwarded here from `build.rs`), on top of
/// the manifest's own `[features] default = [...]`. Without them, a route
/// gated on a non-default feature the caller explicitly requested would look
/// cfg'd-out to this scan even though the real build the caller is about to
/// run turns it on — exactly the dangerous direction (a route that will
/// really be served, silently missing from the scan) this module's `#[cfg]`
/// evaluation is designed to never risk.
///
/// A project may declare its edge-capsule bin at a custom `[[bin]] path`
/// (`path = "cmd/edge.rs"`, or even `path = "src/edge.rs"` — inside `src/`
/// but outside the conventional `src/bin/`). The library's `src/` walk
/// cannot give such a file the right identity on its own: it would either
/// never reach it at all (outside `src/`) or credit it to a fictitious
/// library module named after the file (inside `src/`, since only the
/// `src/bin/` prefix specifically is recognized as a `[[bin]]` crate root).
/// Either way, a `edge_routes![...]` call or a bare `crate::`-qualified
/// registration written there could look invisible or wrongly scoped to
/// `autumn doctor`, even though the real build serves the routes fine
/// (Codex review on #2739, round 7 and round 13, P2). `extra_file` is a
/// no-op only when `None` — even Cargo's own two `src/bin/` auto-discovery
/// shapes (`src/bin/<name>.rs`, `src/bin/<name>/main.rs`) still need this
/// treatment for their own out-of-line submodules: the ordinary `src/` walk
/// gives the ROOT the right identity there, but cannot tell a real second
/// flat bin file under `src/bin/` apart from a submodule the first one pulls
/// in via `mod routes;` from that same directory (Codex review on #2739,
/// round 22, P2). A custom `[lib] path` is handled the same way regardless
/// of `extra_file` — see [`resolve_edge_scan_impl`]'s own doc.
#[must_use]
pub fn resolve_edge_scan_with_extra_file(
    project_root: &Path,
    requested_features: &[&str],
    extra_file: Option<&Path>,
) -> EdgeScan {
    resolve_edge_scan_impl(project_root, requested_features, extra_file)
}

/// The scanned crate's own `[package] name`, when the manifest table parses
/// far enough to say. Used only by
/// [`enabled_features_from_manifest_for_resolver`], which matches Cargo's
/// own `-p <package>` / `--features pkg/feat` CLI syntax —
/// that syntax names the *package*, hyphens and all, never the Rust crate
/// identifier `path::item` syntax uses (see [`rust_crate_name_from_manifest`]
/// for that one).
#[must_use]
pub(super) fn package_name_from_manifest(table: &toml::Table) -> Option<String> {
    table
        .get("package")
        .and_then(|package| package.get("name"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
}

/// Whether `target_key` — the string inside `[target.<target_key>.dependencies]`
/// — can apply to the edge capsule's own build target,
/// [`crate::build::EDGE_TARGET`] (`wasm32-wasip1`): the one target this
/// scanner's target-specific dependency check can reliably reason about.
///
/// Verified directly against `cargo rustc -- --print cfg`: Cargo enables a
/// target-specific optional dependency's implicit feature only for a target
/// whose predicate actually holds — treating every target table as
/// unconditionally active (this scanner's prior behavior, round 8) let a
/// target that can never build the edge capsule (`cfg(windows)`, say) still
/// count as declaring an "optional dependency," crediting a
/// `#[cfg(feature = "...")]` route that Cargo never really compiles for
/// wasm32-wasip1 — a phantom route that can spuriously demand a capsule/WASI
/// target (Codex review on #2739, round 13, P2).
///
/// Only a literal `wasm32-wasip1` triple, or a `cfg(...)` predicate built
/// from a leaf naming one of `WASM32_WASIP1_CFG_VALUES`' known `(key,
/// value)` pairs — checking *membership*, since a key like
/// `target_has_atomic` legitimately has several simultaneous real values —
/// or a `target_feature = "..."` leaf (always false: unlike every other key,
/// Cargo's own dependency-table evaluator does not resolve `target_feature`
/// against a target's real values at all), combined with `not`/`all`/`any`,
/// is resolved; anything else (an OS-family shorthand like `windows`/`unix`,
/// a key this table does not list, or a predicate this scan cannot parse) is
/// treated as NOT applying. That is the opposite
/// default from function-level `#[cfg(...)]` evaluation ([`eval_cfg_meta`],
/// which stays conservative by assuming *true*): crediting an inapplicable
/// target here produces a phantom route, not a merely missed one, so
/// "cannot resolve" must mean "does not match."
///
/// [`eval_cfg_meta`]: super::attrs::eval_cfg_meta
#[must_use]
pub(super) fn target_key_matches_edge_capsule(target_key: &str) -> bool {
    if target_key == crate::build::EDGE_TARGET {
        return true;
    }
    let Some(inner) = target_key
        .strip_prefix("cfg(")
        .and_then(|rest| rest.strip_suffix(')'))
    else {
        return false;
    };
    syn::parse_str::<TargetCfgPredicate>(inner).is_ok_and(|pred| pred.eval())
}
