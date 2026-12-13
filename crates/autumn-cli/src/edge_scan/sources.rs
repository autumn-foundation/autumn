//! Walk a crate's module tree and scan each source file.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::str::FromStr as _;

use proc_macro2::TokenStream;

use super::attrs::{attr_cfg_excludes, cfg_attr_payload, edge_fn, local_type_names};
use super::registrations::collect_registrations;
use super::{EdgeScan, EdgeUnsupported};

/// Recursively collect `.rs` files under `dir`, skipping build output, dot-dirs,
/// and `tests/` trees, and never following symlinks (a symlinked directory cycle
/// would otherwise hang this tool).
pub(super) fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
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
            if name == "target" || name == "tests" || name.starts_with('.') {
                continue;
            }
            collect_rs_files(&path, out);
        } else if file_type.is_file() && path.extension().and_then(|s| s.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

/// Scan one source: `syn` for the marked functions, tokens for the registrations.
///
/// The two halves are independent on purpose — a file whose *items* fail to
/// parse can still contribute registrations, and vice versa.
pub(super) fn scan_source(
    file: &str,
    src: &str,
    table: Option<&toml::Table>,
    default_features: &BTreeSet<String>,
    scan: &mut EdgeScan,
) {
    let (crate_root, module_path) = crate_context_from_file(file, table);
    scan_source_with_context(file, src, &crate_root, module_path, default_features, scan);
}

/// [`scan_source`], but with the crate/module context supplied directly
/// instead of derived from `file`'s own path via [`crate_context_from_file`].
/// [`scan_bin_crate_tree`] uses this: a custom `[[bin]] path]`'s own
/// out-of-line submodule lives wherever `mod x;` resolution says it does,
/// which need not follow `src/`'s directory-mirrors-modules convention at
/// all (Codex review on #2739, round 13, P2).
pub(super) fn scan_source_with_context(
    file: &str,
    src: &str,
    crate_root: &str,
    module_path: Vec<String>,
    default_features: &BTreeSet<String>,
    scan: &mut EdgeScan,
) {
    if let Ok(ast) = syn::parse_file(src) {
        let mut module_path = module_path.clone();
        scan_items(
            &ast.items,
            file,
            crate_root,
            &mut module_path,
            default_features,
            scan,
        );
    }
    if let Ok(stream) = TokenStream::from_str(src) {
        let mut module_path = module_path;
        collect_registrations(
            &stream,
            crate_root,
            &mut module_path,
            default_features,
            scan,
        );
    }
}

/// Derive a function's crate identity and module-path *prefix* from the file
/// it is declared in, following Rust's directory-mirrors-modules convention:
/// `src/routes/home.rs` is module `routes::home`; `src/routes/mod.rs`,
/// `src/main.rs`, and `src/lib.rs` contribute no segment of their own (each
/// is the "index" file for its directory, or the crate root). Inline `mod x
/// { ... }` nesting (tracked separately in [`scan_items`]) appends after
/// this prefix, giving the full accumulated path.
///
/// Without the module-path half, every function reached via `mod x;` (a
/// separate file) — the common case, not the inline-module one — got an
/// empty module path. [`is_registered`] used to treat any empty path as
/// "any qualifier matches" (a fallback for a path it genuinely could not
/// resolve), which let `edge_routes![users::show]` mark an unrelated
/// `admin::show` as registered too, for the exact `mod users;` / `mod
/// admin;` layout this function exists to handle (Codex review on #2739,
/// P2). That fallback is gone now that this function makes the path
/// resolvable in the first place — an empty path means a genuine crate-root
/// function, not an unresolved one, so `is_registered` no longer treats it
/// as a wildcard either (Codex review on #2739, round 3, P2).
///
/// A non-standard layout can still make this wrong for a shape this scan
/// does not resolve — a directory-style out-of-line submodule this scan
/// cannot find at all, e.g. — the same accepted "best-effort, not a build
/// system" trade-off as every other heuristic here: a wrong prefix produces
/// an extra false-positive "unregistered" warning, never a missed one. A
/// `#[path = "..."]` override specifically is corrected BEFORE reaching
/// this function at all: [`resolve_edge_scan_impl`] resolves
/// [`path_attribute_module_paths`] first and calls
/// [`scan_source_with_context`] directly for an overridden file, bypassing
/// this directory-mirrors-modules guess entirely — the false-positive
/// direction turned out not to be safe for it, since a sole registration
/// reached only through a `#[path]`-redirected file being wrongly reported
/// unregistered makes `run_edge_capsule_build` hard-fail the whole build,
/// not merely warn (Codex review on #2739, round 31, P2).
///
/// `src/bin/<name>.rs` (or the directory form, `src/bin/<name>/main.rs`) is
/// none of the above: Cargo treats it as its OWN crate root, one `[[bin]]`
/// target entirely separate from the app's library crate, however deep its
/// own path under `src/` looks. `crate::show` inside it means that bin
/// target's own crate root, so the module path returned here is relative to
/// the bin target's root, not to `src/` itself, and the returned crate
/// identity is `"bin:<name>"` rather than the library crate's `""` (Codex
/// review on #2739, round 6, P2). The crate identity matters beyond
/// resolving `crate::` correctly: two different crates can each declare a
/// same-named function at their own root, both with an empty module path,
/// and [`is_registered`] needs the identity to tell them apart (round 7,
/// P2) — see [`EdgeFn::crate_root`].
///
/// A file outside `src/` entirely is the same story again, one level up:
/// [`resolve_edge_scan_with_extra_file`] is the only caller that ever passes
/// one in, always the edge-capsule bin's own `[[bin]] path` when that path
/// points somewhere other than the conventional `src/bin/...` (a
/// conventional path is under `src/` and so never reaches here that way —
/// see that function's own `src/`-prefix short-circuit). It is scanned as a
/// single file, never walked for submodules the way `src/bin/<name>/` is, so
/// that whole file IS the custom bin's own crate root, not a module nested
/// under the library crate's tree — treating it as the latter let a bare
/// registration written in it credit a same-named library-crate function
/// instead, and rejected a valid `crate::`-qualified registration to its own
/// handler because the handler looked like it lived under a fictitious
/// nested module (Codex review on #2739, round 8, P2).
///
/// `src/main.rs` — a package's own implicit default binary — is yet another
/// crate root distinct from `src/lib.rs`'s library: when both exist, Cargo
/// compiles them as two separate crates, and `crate::` inside `main.rs`
/// means main.rs's own binary crate, never the library's. Giving it the
/// library's own empty crate root conflated the two: a `crate::show`
/// written in `main.rs` could credit an unrelated same-named `show` at
/// `lib.rs`'s own root, and (since a crate can only ever refer to itself via
/// `crate::`, never its own external name) a crate-name-qualified
/// `my_app::show` — which real Rust can only ever mean "the library crate
/// named `my_app`," reached as an extern dependency — could equally be
/// satisfied by main.rs's own same-named function instead of the library's
/// genuine one, silently muting the warning for whichever one was not
/// really registered (Codex review on #2739, round 15, P2).
///
/// [`is_registered`]: super::is_registered
/// [`resolve_edge_scan_impl`]: super::resolve::resolve_edge_scan_impl
/// [`EdgeFn::crate_root`]: super::EdgeFn::crate_root
/// [`resolve_edge_scan_with_extra_file`]: super::resolve::resolve_edge_scan_with_extra_file
#[must_use]
pub(super) fn crate_context_from_file(
    file: &str,
    table: Option<&toml::Table>,
) -> (String, Vec<String>) {
    let without_ext = file.strip_suffix(".rs").unwrap_or(file);
    let Some(without_src) = without_ext.strip_prefix("src/") else {
        return (format!("bin:{without_ext}"), Vec::new());
    };
    if without_src.is_empty() {
        return (String::new(), Vec::new());
    }
    if let Some(rest) = without_src.strip_prefix("bin/") {
        // With `autobins = false` and no `[[bin]]` for `<name>`, the file is no crate root. Some
        // other target's `mod` may load it, which this per-file walk cannot trace, so it falls
        // through to the library-relative identity rather than a wrong `bin:<name>`.
        let (name, bin_relative) = rest.split_once('/').unwrap_or((rest, ""));
        if src_bin_target_is_real(table, name) {
            return (
                format!("bin:{name}"),
                module_path_from_segments(bin_relative),
            );
        }
    }
    if without_src == "main" {
        // `src/main.rs` is the implicit default binary, a crate separate from `src/lib.rs`. Cargo
        // rejects a `[[bin]]` named "main" beside it, so `bin:main` is unambiguous. `autobins =
        // false` turns off `src/main.rs` discovery too.
        if src_main_is_real(table) {
            return ("bin:main".to_owned(), Vec::new());
        }
    }
    (String::new(), module_path_from_segments(without_src))
}

/// Whether `name` (the first path segment under `src/bin/`, shared by both
/// its own root file and every one of ITS OWN further submodules — a
/// flat-file bin's root IS `name` with nothing left over, a directory-style
/// one's root is `name/main.rs` and a sibling `name/routes.rs` is still
/// part of the SAME crate) is a bin target Cargo actually compiles: either
/// automatic `src/bin/` discovery (the default, unless `[package] autobins
/// = false`), which claims `name` unconditionally regardless of which
/// shape backs it, or an explicit `[[bin]]` entry naming it — via its own
/// `path` matching either conventional shape for `name`, or, absent a
/// `path`, its own `name` field matching directly (Cargo infers the same
/// conventional shape autobins would).
///
/// With `autobins = false` and no `[[bin]]` entry for it, nothing under
/// `src/bin/<name>/` (or the flat `src/bin/<name>.rs`) is compiled as its
/// own crate at all — such a file can instead be an ordinary submodule
/// loaded by some OTHER real target's own `mod name;` (e.g. an explicit
/// `[[bin]] path = "src/bin.rs"` target whose own out-of-line submodules
/// live under `src/bin/`, following Rust's own directory-mirrors-modules
/// convention for wherever `bin.rs` itself lives) (Codex review on #2739,
/// round 35, P2).
#[must_use]
pub(super) fn src_bin_target_is_real(table: Option<&toml::Table>, name: &str) -> bool {
    let autobins_disabled = table
        .and_then(|t| t.get("package"))
        .and_then(|p| p.get("autobins"))
        .and_then(toml::Value::as_bool)
        == Some(false);
    if !autobins_disabled {
        return true;
    }
    let Some(bins) = table
        .and_then(|t| t.get("bin"))
        .and_then(toml::Value::as_array)
    else {
        return false;
    };
    bins.iter().any(|bin| {
        bin.get("path").and_then(toml::Value::as_str).map_or_else(
            || bin.get("name").and_then(toml::Value::as_str) == Some(name),
            |path| {
                let normalized = path.strip_prefix("./").unwrap_or(path);
                normalized == format!("src/bin/{name}.rs")
                    || normalized == format!("src/bin/{name}/main.rs")
            },
        )
    })
}

/// Whether `src/main.rs` is actually compiled as the package's implicit
/// default binary: real unless `[package] autobins = false` (verified
/// directly — see [`src_bin_target_is_real`]) AND no explicit `[[bin]]`
/// entry's `path` names it directly (a `name`-only entry can't infer
/// `src/main.rs`, since Cargo's own name-inference for a pathless `[[bin]]`
/// entry always looks under `src/bin/`, never `src/main.rs` itself, no
/// matter what the entry is named).
#[must_use]
pub(super) fn src_main_is_real(table: Option<&toml::Table>) -> bool {
    let autobins_disabled = table
        .and_then(|t| t.get("package"))
        .and_then(|p| p.get("autobins"))
        .and_then(toml::Value::as_bool)
        == Some(false);
    if !autobins_disabled {
        return true;
    }
    let Some(bins) = table
        .and_then(|t| t.get("bin"))
        .and_then(toml::Value::as_array)
    else {
        return false;
    };
    bins.iter().any(|bin| {
        bin.get("path")
            .and_then(toml::Value::as_str)
            .is_some_and(|path| path.strip_prefix("./").unwrap_or(path) == "src/main.rs")
    })
}

/// Split `path` on `/`, dropping a trailing index-file segment — the rule
/// [`crate_context_from_file`] applies both from `src/` and, relative to a
/// `[[bin]]` target's own root, from `src/bin/<name>/`.
///
/// `mod` is dropped whenever it is the last segment, at any depth: unlike
/// `main`/`lib`, `<dir>/mod.rs` is Rust's own "index file for this
/// directory" convention, valid for a module nested arbitrarily deep, not
/// just at a crate root. `main`/`lib` are dropped only when they are the
/// WHOLE path (a single segment) — they are never an index-file convention
/// for an ordinary subdirectory, only the name of a crate root itself (a
/// package's `src/main.rs` binary target, or a directory-style `[[bin]]`
/// target's own `src/bin/<name>/main.rs`). Dropping them unconditionally, at
/// any depth, wrongly stripped the segment from a genuinely nested module
/// that merely happens to share the name — `mod routes { mod main; }`
/// (`src/routes/main.rs`) is `routes::main` in real Rust, not `routes`
/// (Codex review on #2739, round 15, P2).
pub(super) fn module_path_from_segments(path: &str) -> Vec<String> {
    if path.is_empty() {
        return Vec::new();
    }
    let mut segments: Vec<&str> = path.split('/').collect();
    match segments.last() {
        Some(&"mod") => {
            segments.pop();
        }
        Some(&("main" | "lib")) if segments.len() == 1 => {
            segments.pop();
        }
        _ => {}
    }
    segments.into_iter().map(str::to_owned).collect()
}

/// Walk items, collecting `#[edge]`-marked functions and descending into inline
/// modules (`mod routes { ... }`). `mod routes;` has no items here — its file is
/// visited separately by the directory walk.
///
/// `module_path` is the chain of inline module names enclosing the items
/// currently being walked. It is pushed before, and popped after, each
/// `mod routes { ... }` recursion, so it always reads as the current nesting.
///
/// An inline module carrying its own definitely-false `#[cfg(...)]` is never
/// descended into at all — real Rust strips it and everything inside it, so a
/// handler under it must not stay in the scan just because `edge_fn` only
/// ever looks at a function's own attributes (Codex review on #2739, round
/// 11, P2).
pub(super) fn scan_items(
    items: &[syn::Item],
    file: &str,
    crate_root: &str,
    module_path: &mut Vec<String>,
    default_features: &BTreeSet<String>,
    scan: &mut EdgeScan,
) {
    let local_types = local_type_names(items);
    for item in items {
        match item {
            syn::Item::Fn(item_fn) => {
                if let Some(mut found) = edge_fn(
                    &item_fn.attrs,
                    &item_fn.sig,
                    file,
                    crate_root,
                    module_path,
                    default_features,
                ) {
                    // A name this module defines is not the framework's
                    // extractor of that name: `type Request = HeaderMap;`.
                    // A path into another crate (`autumn_web::Db`) still is.
                    found.unsupported.retain(|reason| {
                        !matches!(reason, EdgeUnsupported::Extractor { name, external: false, .. }
                            if local_types.contains(name))
                    });
                    scan.functions.push(found);
                }
            }
            syn::Item::Mod(item_mod) => {
                if let Some((_, inner)) = &item_mod.content {
                    // The module's own `#[cfg(...)]` gates everything inside it, and `edge_fn`
                    // sees only a function's own attributes. A handler under a disabled module
                    // would otherwise be a phantom route that makes the build require the capsule.
                    let cfg_excludes = item_mod
                        .attrs
                        .iter()
                        .any(|attr| attr_cfg_excludes(attr, default_features));
                    if cfg_excludes {
                        continue;
                    }
                    module_path.push(item_mod.ident.to_string());
                    scan_items(inner, file, crate_root, module_path, default_features, scan);
                    module_path.pop();
                }
            }
            _ => {}
        }
    }
}

/// Find every out-of-line `mod name;` declaration reachable from `items`
/// (descending into inline `mod a { ... }` blocks the same way [`scan_items`]
/// does, cfg-excluded ones included), returning each as `(enclosing_path,
/// name, path_attribute_value)` — `enclosing_path` is the chain of *inline*
/// module names between `items`' own file and the declaration, empty for a
/// top-level one; `path_attribute_value` is `Some` when the declaration
/// carries a `#[path = "..."]` override.
///
/// [`scan_bin_crate_tree`] uses this to follow a custom `[[bin]] path]`'s own
/// module graph: unlike the library's `src/` walk (which reaches every file
/// under `src/` regardless of whether any `mod` declaration actually
/// references it), a bin target outside the conventional layout has no such
/// directory convention to lean on, so its submodules are invisible unless
/// this scan actually follows its `mod` declarations (Codex review on #2739,
/// round 13, P2). [`path_attribute_module_paths`] reuses this same
/// collector for the ordinary `src/` walk's own `#[path]` overrides, simply
/// filtering for the entries where `path_attribute_value` is `Some` —
/// before round 35 that was a second, near-identical collector
/// (`collect_path_attribute_mods`); [`scan_bin_crate_tree`]'s own use of
/// this function never saw a `#[path]` value at all, so a custom crate
/// tree's own `#[path]`-redirected submodule was invisible to it entirely,
/// found by neither collector (Codex review on #2739, round 35, P1).
pub(super) fn out_of_line_mod_declarations(
    items: &[syn::Item],
    default_features: &BTreeSet<String>,
) -> Vec<(Vec<String>, String, Option<String>)> {
    let mut out = Vec::new();
    let mut path = Vec::new();
    collect_out_of_line_mods(items, default_features, &mut path, &mut out);
    out
}

pub(super) fn collect_out_of_line_mods(
    items: &[syn::Item],
    default_features: &BTreeSet<String>,
    path: &mut Vec<String>,
    out: &mut Vec<(Vec<String>, String, Option<String>)>,
) {
    for item in items {
        let syn::Item::Mod(item_mod) = item else {
            continue;
        };
        let cfg_excludes = item_mod
            .attrs
            .iter()
            .any(|attr| attr_cfg_excludes(attr, default_features));
        if cfg_excludes {
            continue;
        }
        match &item_mod.content {
            Some((_, inner)) => {
                path.push(item_mod.ident.to_string());
                collect_out_of_line_mods(inner, default_features, path, out);
                path.pop();
            }
            None => out.push((
                path.clone(),
                item_mod.ident.to_string(),
                path_attribute_value(&item_mod.attrs, default_features),
            )),
        }
    }
}

/// Every out-of-line `mod name;` in the project carrying a `#[path =
/// "..."]` override, mapped from the FILE it redirects to (relative to
/// `project_root`, forward-slash-separated — the same key format the main
/// `src/` walk uses) to that module's real crate identity and module path.
///
/// `#[path]` redirects which file backs a module without renaming the
/// module itself: real Rust still resolves `name::show` for `#[path =
/// "actual.rs"] mod name;`, never a path derived from the file `actual.rs`
/// happens to be named. The main `src/` walk assumes file path mirrors
/// module path (`crate_context_from_file`) for every file it finds via
/// plain directory listing, not by following `mod` declarations, so a
/// `#[path]`-redirected file's module path came out wrong — not merely a
/// cosmetic difference: when that file's registration is the project's
/// ONLY one, `is_registered` never matches it, `scan.registered_fns()`
/// comes back empty, and `run_edge_capsule_build` hard-fails the whole
/// build ("found N `#[edge]` handler(s) but none are registered"), not just
/// the extra false-positive warning a wrong module-path guess produces in
/// every other case (Codex review on #2739, round 31, P2).
///
/// Scoped to the direct case only: a `mod name;` (top-level or nested
/// inside an INLINE `mod { ... }`) whose own `#[path]` attribute names the
/// file, resolved relative to the DECLARING file's own directory (Rust's
/// real rule) and lexically normalized. A file reached this way that
/// itself declares FURTHER out-of-line submodules of its own is a deeper,
/// genuinely ambiguous corner of Rust's `#[path]` interaction with nested
/// modules this scan does not attempt to resolve — the same accepted,
/// best-effort trade-off as every other heuristic in this module.
///
/// Maps to a `Vec` of identities, not one: Rust allows the SAME file to be
/// `#[path]`-included under multiple names (`#[path = "shared.rs"] mod a;`
/// and `#[path = "shared.rs"] mod b;` elsewhere both compile `shared.rs`,
/// once per name — verified directly via a real build). A single-value map
/// previously let the second registration silently overwrite the first, so
/// the file was scanned under only one of its two real identities and a
/// registration naming the other never matched (Codex review on #2739,
/// round 40, P2).
pub(super) fn path_attribute_module_paths(
    project_root: &Path,
    table: Option<&toml::Table>,
    default_features: &BTreeSet<String>,
) -> BTreeMap<String, Vec<(String, Vec<String>)>> {
    let mut files = Vec::new();
    collect_rs_files(&project_root.join("src"), &mut files);
    files.sort();
    let mut overrides: BTreeMap<String, Vec<(String, Vec<String>)>> = BTreeMap::new();
    // Conventional (non-`#[path]`) `mod name;` declarations and the files they resolve to, used
    // below to add a conventional identity to a file that is also `#[path]`-aliased.
    let mut conventional_declarations: Vec<(String, String, Vec<String>)> = Vec::new();
    for declaring_file in &files {
        let Ok(src) = std::fs::read_to_string(declaring_file) else {
            continue;
        };
        let Ok(ast) = syn::parse_file(&src) else {
            continue;
        };
        let declaring_rel = declaring_file
            .strip_prefix(project_root)
            .unwrap_or(declaring_file)
            .to_string_lossy()
            .replace('\\', "/");
        let (crate_root, base_module_path) = crate_context_from_file(&declaring_rel, table);
        let found = out_of_line_mod_declarations(&ast.items, default_features);
        for (inline, name, path_value) in found {
            let mut module_path = base_module_path.clone();
            module_path.extend(inline.iter().cloned());
            module_path.push(name.clone());
            if let Some(path_value) = path_value {
                // A `#[path]` inside an inline module resolves against the directory the module
                // path implies, not the declaring file's directory:
                // `mod api { #[path = "actual.rs"] mod handlers; }` loads `src/api/actual.rs`
                // from `src/lib.rs` and `src/foo/api/actual.rs` from `src/foo.rs`. So the base
                // is `src/` plus `base_module_path` plus `inline`.
                let inline_dir = base_module_path
                    .iter()
                    .chain(inline.iter())
                    .fold(project_root.join("src"), |dir, segment| dir.join(segment));
                let target_file = lexically_normalize_path(&inline_dir.join(&path_value));
                let target_rel = target_file
                    .strip_prefix(project_root)
                    .unwrap_or(&target_file)
                    .to_string_lossy()
                    .replace('\\', "/");
                overrides
                    .entry(target_rel)
                    .or_default()
                    .push((crate_root.clone(), module_path));
            } else if let Some(target_file) = resolve_out_of_line_module_file(
                &project_root.join("src"),
                &{
                    let mut dir_segments = base_module_path.clone();
                    dir_segments.extend(inline);
                    dir_segments
                },
                &name,
            ) {
                let target_rel = target_file
                    .strip_prefix(project_root)
                    .unwrap_or(&target_file)
                    .to_string_lossy()
                    .replace('\\', "/");
                conventional_declarations.push((target_rel, crate_root.clone(), module_path));
            }
        }
    }
    // A file reached both conventionally (`mod handlers;`) and through a `#[path]` alias is
    // compiled under both names. Add the conventional identity, but only to files that already
    // have an alias; every other file keeps the ordinary walk's identity.
    for (target_rel, crate_root, module_path) in conventional_declarations {
        if let Some(identities) = overrides.get_mut(&target_rel)
            && !identities.contains(&(crate_root.clone(), module_path.clone()))
        {
            identities.push((crate_root, module_path));
        }
    }
    overrides
}

/// The string value of a plain `#[path = "..."]` meta, if `meta` is one.
pub(super) fn path_name_value_str(meta: &syn::Meta) -> Option<String> {
    if !meta.path().is_ident("path") {
        return None;
    }
    let syn::Meta::NameValue(name_value) = meta else {
        return None;
    };
    let syn::Expr::Lit(syn::ExprLit {
        lit: syn::Lit::Str(lit_str),
        ..
    }) = &name_value.value
    else {
        return None;
    };
    Some(lit_str.value())
}

/// The string value of a `#[path = "..."]` attribute, if `attrs` has one —
/// including one introduced by an active `#[cfg_attr(condition, path =
/// "...")]`, which expands to a real `#[path = "..."]` exactly like any
/// other `cfg_attr`-gated attribute once `condition` holds (verified
/// directly via a real build: with the gating feature enabled, `mod
/// handlers;` behind `#[cfg_attr(feature = "alt", path = "actual.rs")]`
/// compiles `actual.rs`, not `handlers.rs`). Before this, only a literal
/// `#[path]` was recognized, so a `cfg_attr`-conditional one fell back to
/// the conventional file (or reported unresolved entirely, in a custom
/// crate tree outside `src/`), missing the real file real Rust compiles
/// (Codex review on #2739, round 40, P1).
///
/// Only a condition that DEFINITELY resolves true applies the override —
/// the opposite conservative direction from [`attr_names_including_cfg_attr`]:
/// an unresolvable condition here falls through to no override (the same
/// "not resolved" fallback an ordinary non-`#[path]` mod already gets),
/// rather than risk following a path override that isn't really active.
///
/// [`attr_names_including_cfg_attr`]: super::attrs::attr_names_including_cfg_attr
pub(super) fn path_attribute_value(
    attrs: &[syn::Attribute],
    default_features: &BTreeSet<String>,
) -> Option<String> {
    attrs.iter().find_map(|attr| {
        if let Some(value) = path_name_value_str(&attr.meta) {
            return Some(value);
        }
        if attr.path().is_ident("cfg_attr")
            && let syn::Meta::List(list) = &attr.meta
        {
            return path_value_from_cfg_attr_metas(list, default_features);
        }
        None
    })
}

/// The `path = "..."` meta inside an active `#[cfg_attr(condition, ...)]`'s
/// payload, recursing into a NESTED `cfg_attr` meta the same way
/// [`cfg_attr_active_marker_names`] does — `#[cfg_attr(feature = "a",
/// cfg_attr(feature = "b", path = "actual.rs"))]` must surface `actual.rs`
/// once both conditions hold, not stop at the literal name `cfg_attr`
/// (verified directly via a real build). The outer, one-level case was
/// round 40's fix; this is the same gap one level deeper, which rustc
/// itself expands just as readily (Codex review on #2739, round 41, P1).
///
/// [`cfg_attr_active_marker_names`]: super::attrs::cfg_attr_active_marker_names
pub(super) fn path_value_from_cfg_attr_metas(
    list: &syn::MetaList,
    default_features: &BTreeSet<String>,
) -> Option<String> {
    let (condition, metas) = cfg_attr_payload(list, default_features)?;
    if condition != Some(true) {
        return None;
    }
    metas.iter().find_map(|meta| {
        if let Some(value) = path_name_value_str(meta) {
            return Some(value);
        }
        if meta.path().is_ident("cfg_attr")
            && let syn::Meta::List(inner) = meta
        {
            return path_value_from_cfg_attr_metas(inner, default_features);
        }
        None
    })
}

/// Resolve an out-of-line `mod name;` to its file, following Rust's own rule:
/// relative to `root_dir` (the crate root's own directory) plus
/// `dir_segments` (the accumulated module path so far), the file is either
/// `<dir>/name.rs` or, failing that, `<dir>/name/mod.rs`. `None` when neither
/// exists — a non-standard `#[path = "..."]` override, like every other
/// heuristic in this best-effort scanner, is not resolved (see the module
/// doc's "Recognition limits").
///
/// A raw identifier (`mod r#type;`) keeps its `r#` prefix as a Rust path
/// segment — `syn::Ident::to_string()` preserves it verbatim (verified
/// directly) — but Rust's own file-system module-resolution convention
/// strips it: `mod r#type;` resolves to `type.rs`, never `r#type.rs`
/// (verified directly against a real build). Every accumulated directory
/// segment needs the same normalization, not just the leaf `name` — a
/// nested `mod r#type { mod inner; }` accumulates `r#type` into
/// `dir_segments` too (Codex review on #2739, round 22, P2).
pub(super) fn resolve_out_of_line_module_file(
    root_dir: &Path,
    dir_segments: &[String],
    name: &str,
) -> Option<PathBuf> {
    fn strip_raw(segment: &str) -> &str {
        segment.strip_prefix("r#").unwrap_or(segment)
    }
    let dir = dir_segments
        .iter()
        .fold(root_dir.to_path_buf(), |dir, segment| {
            dir.join(strip_raw(segment))
        });
    let name = strip_raw(name);
    let flat = dir.join(format!("{name}.rs"));
    if flat.is_file() {
        return Some(flat);
    }
    let nested = dir.join(name).join("mod.rs");
    if nested.is_file() {
        return Some(nested);
    }
    None
}

/// Collapse `.` and `..` components lexically (no filesystem access, so it
/// works on a path that may not exist yet — unlike `std::fs::canonicalize`,
/// and without resolving symlinks, which lexical `..` handling never claims
/// to do correctly in their presence; that mismatch is accepted here the
/// same way every other heuristic in this best-effort scanner accepts a
/// narrower-than-Cargo's-own-semantics trade-off). A leading `..` with
/// nothing to pop against is kept as-is rather than discarded.
///
/// Only pops when `out`'s LAST component is a real, `Normal` one — not
/// merely non-empty. `PathBuf::pop()` alone can't tell "a real directory
/// name to cancel against" from "an earlier unresolved `..` that was kept
/// because it had nothing to pop against either": for `../../shared/lib.rs`,
/// the first `..` has nothing to pop and is kept as-is, but the SECOND `..`
/// would then happily pop that kept `..` off (a `PathBuf` popping its own
/// last component regardless of what kind it is), lexically cancelling two
/// components that don't actually cancel and normalizing to `shared/lib.rs`
/// — a different file entirely from the one a real `rustc`/Cargo build
/// resolves (Codex review on #2739, round 30, P2).
pub(super) fn lexically_normalize_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir
                if matches!(
                    out.components().next_back(),
                    Some(std::path::Component::Normal(_))
                ) =>
            {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// Scan a `[[bin]]` target's own crate tree, starting at its root file:
/// `root_file` itself, plus every out-of-line submodule it (transitively)
/// declares via `mod name;`, each tagged with `crate_root` and its own
/// module path. Returns the absolute paths of every file scanned, so the
/// caller can exclude them from the library's own `src/` walk — without
/// that, a root file living inside `src/` (a custom `[[bin]] path =
/// "src/edge.rs"`, say) would be scanned twice: once here with the correct
/// bin identity, once by the library walk with an incorrect library-module
/// one (Codex review on #2739, round 13, P2).
///
/// [`resolve_edge_scan_with_extra_file`] calls this for `extra_file`
/// whenever it is `Some`, including one of Cargo's own two `src/bin/`
/// auto-discovery shapes (`src/bin/<name>.rs`, `src/bin/<name>/main.rs`):
/// the ordinary library walk would give such a root the right identity via
/// [`crate_context_from_file`]'s own `src/bin/` handling, but not its own
/// out-of-line submodules, which that heuristic cannot tell apart from an
/// unrelated second flat bin file in the same directory (Codex review on
/// #2739, round 22, P2).
///
/// `initial_module_path` seeds `root_file`'s own logical module path —
/// empty for a real crate root (a custom `[lib]`/`[[bin]] path`), but
/// non-empty when this same BFS machinery is reused to recursively follow
/// an EXTERNAL `#[path]` override target's own further out-of-line
/// children from the ordinary `src/` walk: that target's already-recorded
/// identity (from `path_attribute_module_paths`) becomes the starting
/// point instead of an empty path (Codex review on #2739, round 45, P1).
///
/// [`resolve_edge_scan_with_extra_file`]: super::resolve::resolve_edge_scan_with_extra_file
pub(super) fn scan_bin_crate_tree(
    root_file: &Path,
    project_root: &Path,
    crate_root: &str,
    initial_module_path: Vec<String>,
    default_features: &BTreeSet<String>,
    scan: &mut EdgeScan,
) -> (BTreeSet<PathBuf>, BTreeSet<PathBuf>) {
    // A manifest path may contain `..` (`"src/sub/../app.rs"`), which `PathBuf` equality does not
    // collapse, so the caller's `claimed` set would miss the walk's `..`-free path to the same
    // file and scan it again under a wrong identity. Child paths below are either joined from
    // plain module names or normalized themselves.
    let root_file = lexically_normalize_path(root_file);
    let root_file = root_file.as_path();
    let root_dir = root_file.parent().unwrap_or_else(|| Path::new(""));
    // Cycle detection follows each branch's own ancestor chain, not a global visited set: rustc
    // rejects a file that includes itself ("circular modules"), but two independent aliases of
    // one file (`#[path = "shared.rs"] mod a;` and `mod b;`) both compile, each with its own
    // copy of that file's submodules (`a::child` and `b::child`).
    let mut scanned_identities: BTreeSet<(PathBuf, Vec<String>)> = BTreeSet::new();
    let mut aliased: BTreeSet<PathBuf> = BTreeSet::new();
    // `resolution_base` is the directory a queued file's own top-level `mod name;` declarations
    // resolve against. It is tracked apart from `module_path` because the two diverge after a
    // `#[path]`: a `#[path]`-loaded file resolves its children beside itself (`child.rs` next
    // to `shared.rs`), whatever its logical module name.
    let mut queue: std::collections::VecDeque<(PathBuf, Vec<String>, Vec<PathBuf>, PathBuf)> =
        std::collections::VecDeque::new();
    queue.push_back((
        root_file.to_path_buf(),
        initial_module_path,
        vec![root_file.to_path_buf()],
        root_dir.to_path_buf(),
    ));

    while let Some((file, module_path, ancestors, resolution_base)) = queue.pop_front() {
        if !scanned_identities.insert((file.clone(), module_path.clone())) {
            continue; // This exact file/module-path identity is already scanned.
        }
        let Ok(src) = std::fs::read_to_string(&file) else {
            continue;
        };
        let rel = file
            .strip_prefix(project_root)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        scan_source_with_context(
            &rel,
            &src,
            crate_root,
            module_path.clone(),
            default_features,
            scan,
        );
        scan.files_scanned += 1;

        let Ok(ast) = syn::parse_file(&src) else {
            continue;
        };
        let declaring_dir = file.parent().unwrap_or_else(|| Path::new(""));
        for (nested, name, path_value) in out_of_line_mod_declarations(&ast.items, default_features)
        {
            let mut dir_segments = module_path.clone();
            dir_segments.extend(nested.iter().cloned());
            // A `#[path]` resolves against the declaring file's own directory plus any inline
            // `nested` segments, not the directory its logical module path implies: in
            // `cmd/wiring.rs`, `#[path = "actual.rs"] mod handlers;` loads `cmd/actual.rs`. A
            // conventional `mod name;` resolves against `resolution_base` plus `nested`.
            let (resolved, child_resolution_base, is_aliased) = path_value.map_or_else(
                || {
                    let base = nested
                        .iter()
                        .fold(resolution_base.clone(), |dir, segment| dir.join(segment));
                    let resolved = resolve_out_of_line_module_file(&base, &[], &name);
                    let child_base = base.join(&name);
                    (resolved, child_base, false)
                },
                |path_value| {
                    let dir = nested
                        .iter()
                        .fold(declaring_dir.to_path_buf(), |dir, segment| {
                            dir.join(segment)
                        });
                    let resolved = lexically_normalize_path(&dir.join(&path_value));
                    let child_base = resolved
                        .parent()
                        .map_or_else(|| dir.clone(), Path::to_path_buf);
                    (Some(resolved), child_base, true)
                },
            );
            let Some(resolved) = resolved else {
                continue;
            };
            if ancestors.contains(&resolved) {
                continue; // A real cycle — rustc itself rejects this at compile time.
            }
            if is_aliased {
                aliased.insert(resolved.clone());
            }
            let mut child_module_path = dir_segments;
            child_module_path.push(name);
            let mut child_ancestors = ancestors.clone();
            child_ancestors.push(resolved.clone());
            queue.push_back((
                resolved,
                child_module_path,
                child_ancestors,
                child_resolution_base,
            ));
        }
    }

    // Every file reached under any identity, so the caller's `src/` walk skips it. `aliased` is
    // the subset reached through an explicit `#[path]`, which the walk still scans for its
    // separate library identity (see `ordinary_walk_sources`).
    let touched: BTreeSet<PathBuf> = scanned_identities
        .into_iter()
        .map(|(file, _)| file)
        .collect();
    (touched, aliased)
}
