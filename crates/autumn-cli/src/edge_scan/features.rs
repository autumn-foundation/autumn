//! Resolve the workspace, the resolver version and the enabled features
//! from `Cargo.toml`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::resolve::{package_name_from_manifest, target_key_matches_edge_capsule};

/// Whether Cargo's *feature resolver* is version 1 for this scan.
///
/// Verified directly, not assumed: a real `cargo rustc --target
/// wasm32-wasip1 -- --print cfg` on a package with `[features] default =
/// ["foo/x"]` and `foo` declared ONLY under `[target.'cfg(windows)'.dependencies]`
/// (`optional = true`) shows `feature="foo"` active for that build under
/// resolver v1 — Cargo's own docs confirm this is the documented
/// difference: "the version `1` resolver will unify features for a package
/// no matter where it is specified," while version 2 "avoids unifying
/// features for ... platform-specific dependencies for another platform."
/// Explicitly setting `resolver = "2"` on the same manifest reproduces the
/// `TargetCfgPredicate`-filtered behavior this scan otherwise always
/// assumed. Assuming v2 for a genuinely-v1 project is the dangerous
/// direction: a `#[cfg(feature = "foo")]` route the real build turns on
/// would look cfg'd-out here (Codex review on #2739, round 22, P1).
///
/// Cargo's own resolver-selection rule, each branch verified directly:
/// - A package's own `[package] resolver` (or, absent that, its own
///   `edition`: 2015/2018 imply `"1"`, 2021/2024 imply `"2"`) decides,
///   UNLESS it is part of a workspace.
/// - A workspace governs every member regardless of the member's own
///   `resolver`/`edition`. An explicit `[workspace] resolver` wins outright.
/// - Without one, a NON-virtual workspace (it has its own `[package]`, i.e.
///   the workspace root is itself a package) defaults from THAT root
///   package's own edition, never the member's.
/// - Without one, a VIRTUAL workspace (`[workspace]`, no `[package]`)
///   always defaults to `"1"` — REGARDLESS of any member's edition. This is
///   not a rare corner case: Cargo prints its own warning for exactly this
///   shape ("virtual workspace defaulting to `resolver = \"1\"` despite one
///   or more workspace members being on edition 2021 which implies
///   `resolver = \"2\"`"), so an ordinary virtual workspace that never
///   explicitly opted in still hits this today.
///
/// [`find_ancestor_workspace_manifest`]'s search does not verify that
/// `project_root` is actually listed in that workspace's `members` — like
/// every other heuristic in this module, resolving path globs and
/// `exclude` is out of scope for a textual scan; the (rare) cost of that is
/// treating an unrelated ancestor's `[workspace]` as this project's own.
#[must_use]
pub fn resolver_v1_is_in_effect(project_root: &Path, table: Option<&toml::Table>) -> bool {
    if let Some(t) = table
        && t.contains_key("workspace")
    {
        return workspace_implies_resolver_v1(t);
    }
    if let Some(workspace_table) = find_ancestor_workspace_manifest(project_root) {
        return workspace_implies_resolver_v1(&workspace_table);
    }
    let Some(package) = table
        .and_then(|t| t.get("package"))
        .and_then(toml::Value::as_table)
    else {
        return true;
    };
    if let Some(resolver) = package.get("resolver").and_then(toml::Value::as_str) {
        return resolver == "1";
    }
    edition_implies_resolver_v1(package)
}

/// `table` is known to contain a `[workspace]` key — governs every member's
/// resolver version per the rules in [`resolver_v1_is_in_effect`]'s own doc.
pub(super) fn workspace_implies_resolver_v1(table: &toml::Table) -> bool {
    let workspace = table.get("workspace").and_then(toml::Value::as_table);
    if let Some(resolver) = workspace
        .and_then(|w| w.get("resolver"))
        .and_then(toml::Value::as_str)
    {
        return resolver == "1";
    }
    let Some(root_package) = table.get("package").and_then(toml::Value::as_table) else {
        return true; // virtual workspace, no explicit resolver: always "1"
    };
    root_package_edition_implies_resolver_v1(root_package, workspace)
}

/// Cargo's own default: edition 2015/2018 (or no `edition` key at all, which
/// is 2015) implies resolver v1; 2021 and 2024 imply v2.
pub(super) fn edition_implies_resolver_v1(package_table: &toml::Table) -> bool {
    !matches!(
        package_table.get("edition").and_then(toml::Value::as_str),
        Some("2021" | "2024")
    )
}

/// Same rule as [`edition_implies_resolver_v1`], but for a workspace ROOT
/// package specifically: its own `edition` can be `edition.workspace =
/// true` (a TOML table, not a string) instead of a literal edition string,
/// inheriting from `[workspace.package] edition` in that SAME manifest — a
/// real, sanctioned Cargo pattern (define the edition once under
/// `[workspace.package]`, every member including the root inherits it via
/// `edition.workspace = true`), verified directly against a real build: a
/// root package that inherits edition `"2021"` this way resolves as v2, not
/// v1. `package_table.get("edition").and_then(toml::Value::as_str)` alone
/// returns `None` for a table value, which this function's simpler sibling
/// would then treat as "no edition at all" (2015, implying v1) — silently
/// wrong for a 2021/2024-edition workspace (Codex review on #2739, round
/// 22, P2). A workspace MEMBER's own `edition.workspace = true` is not
/// resolved here: only the root's is ever read from at all (see
/// [`workspace_implies_resolver_v1`]'s doc), and a member can only use that
/// syntax when it's already part of a workspace to inherit from, which
/// means it is never reached from the "standalone package" call site that
/// uses the plain [`edition_implies_resolver_v1`] instead.
pub(super) fn root_package_edition_implies_resolver_v1(
    root_package: &toml::Table,
    workspace: Option<&toml::Table>,
) -> bool {
    match root_package.get("edition") {
        Some(toml::Value::String(edition)) => !matches!(edition.as_str(), "2021" | "2024"),
        Some(toml::Value::Table(inherit))
            if inherit.get("workspace").and_then(toml::Value::as_bool) == Some(true) =>
        {
            let inherited_edition = workspace
                .and_then(|w| w.get("package"))
                .and_then(toml::Value::as_table)
                .and_then(|p| p.get("edition"))
                .and_then(toml::Value::as_str);
            !matches!(inherited_edition, Some("2021" | "2024"))
        }
        _ => true, // no edition key at all defaults to 2015, implying v1
    }
}

/// Best-effort discovery of the nearest ancestor directory whose
/// `Cargo.toml` declares a `[workspace]` table that actually GOVERNS
/// `project_root` — Cargo's own workspace root, when `project_root` is a
/// member of one. Walks upward from `project_root`'s PARENT (not
/// `project_root` itself — a self-owned `[workspace]`, when the scanned
/// package is itself the workspace root, is handled directly by
/// [`resolver_v1_is_in_effect`] without needing a filesystem walk at all).
///
/// A candidate ancestor whose `[workspace] exclude` covers `project_root`
/// does NOT govern it — verified directly against a real build: nesting a
/// package under such an ancestor and giving the two conflicting resolver
/// versions (workspace `resolver = "2"`, package `edition = "2018"`, no
/// override) shows the package's OWN edition-implied `"1"` in effect, the
/// ancestor's `"2"` entirely ignored. The walk continues past an excluded
/// ancestor to search further up, the same way Cargo's own automatic
/// workspace-root discovery does (Codex review on #2739, round 22, P1 —
/// `exclude` is a real, sanctioned nested-workspace pattern, not a
/// hypothetical).
///
/// An explicit `[workspace] members` entry covering `project_root` wins
/// over an overlapping `exclude` — verified directly: `members =
/// ["crates/app"]` alongside `exclude = ["crates"]` still governs
/// `crates/app` with the workspace's own resolver, Cargo's documented
/// "members always wins" precedence for this exact overlap shape. Checked
/// first, before `exclude`, for that reason. [`any_glob_matches`] matches the
/// common shapes real manifests use for `members`/`exclude`, not the full
/// glob grammar; beyond that, this scanner still does not confirm a
/// workspace actually lists `project_root` in `members` at all (only that
/// nothing excludes it, or something explicitly includes it) — the same
/// accepted "best-effort, not a build system" trade-off as everywhere else
/// in this module.
pub(super) fn find_ancestor_workspace_manifest(project_root: &Path) -> Option<toml::Table> {
    find_governing_workspace(project_root).map(|(_, table)| table)
}

/// [`find_ancestor_workspace_manifest`], with the root directory of the
/// workspace.
#[must_use]
pub fn find_governing_workspace(project_root: &Path) -> Option<(PathBuf, toml::Table)> {
    let mut dir = project_root.parent();
    while let Some(candidate) = dir {
        if let Ok(content) = std::fs::read_to_string(candidate.join("Cargo.toml"))
            && let Ok(table) = toml::from_str::<toml::Table>(&content)
            && table.contains_key("workspace")
        {
            let workspace_globs = |key: &str| -> Vec<String> {
                table
                    .get("workspace")
                    .and_then(toml::Value::as_table)
                    .and_then(|w| w.get(key))
                    .and_then(toml::Value::as_array)
                    .map(|entries| {
                        entries
                            .iter()
                            .filter_map(toml::Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default()
            };
            let governed = project_root.strip_prefix(candidate).is_ok_and(|rel| {
                let rel = rel.to_string_lossy().replace('\\', "/");
                let members = workspace_globs("members");
                let member_patterns: Vec<&str> = members.iter().map(String::as_str).collect();
                // `members` never covers a subtree beneath a matched entry —
                // each entry must itself BE a package (see `any_glob_matches`).
                if any_glob_matches(&member_patterns, &rel, false) {
                    return true;
                }
                let exclude = workspace_globs("exclude");
                let exclude_patterns: Vec<&str> = exclude.iter().map(String::as_str).collect();
                // `exclude`, unlike `members`, DOES cover a whole subtree.
                !any_glob_matches(&exclude_patterns, &rel, true)
            });
            if governed {
                return Some((candidate.to_path_buf(), table));
            }
        }
        dir = candidate.parent();
    }
    None
}

/// Whether any of `patterns` (Cargo's `[workspace] members = [...]` or
/// `exclude = [...]` globs) matches `rel` — the forward-slash path from a
/// workspace root to a candidate member. Supports the shapes real manifests
/// actually use for these fields: an exact path (`"mainpkg"`) and a single
/// `*` wildcard within one segment (`"crates/*"`) always require the SAME
/// number of segments as `rel` — not the full glob grammar dedicated crates
/// support (recursive `**`, character classes, brace expansion), which these
/// fields essentially never need in practice, and in particular `*` never
/// crosses a `/` the way a recursive glob would: verified directly (`cargo
/// metadata` on `members = ["crates/*"]` with only `crates/group/app`
/// present, no `crates/group/Cargo.toml`, errors trying to load
/// `crates/group` itself as the matched member — it never even considers
/// the deeper `crates/group/app` a candidate).
///
/// `allow_subtree_match` covers the one shape that DOES extend past the
/// pattern's own segment count, and it is real only for `exclude`, verified
/// directly: a workspace with `members = ["crates/app"]` (a path dependency
/// away from `vendor/nested/pkg`, which Cargo auto-includes as an implicit
/// member) and `exclude = ["vendor"]` — a bare, one-segment, non-wildcard
/// pattern — drops `vendor/nested/pkg` from `workspace_members` entirely.
/// `members` never gets this treatment: verified directly the other way,
/// `members = ["vendor"]` alone (no wildcard, same one-segment pattern)
/// errors trying to load `vendor/Cargo.toml` as the matched package instead
/// of reaching into `vendor/nested/pkg` — `members` entries must each name
/// an actual package root, with no auto-recursion into subtrees at all.
/// Previously this scan let `pattern_segments.len() <= rel_segments.len()`
/// govern BOTH fields uniformly (truncating the comparison to the
/// pattern's own length and ignoring rel's remaining segments), so a
/// `members = ["crates/*"]` entry wrongly matched a package two levels
/// deeper, like `crates/group/app` — treating an ancestor workspace as
/// covering a package one glob-segment further than any real Cargo build
/// would ever agree it does (Codex review on #2739, round 25, P1).
pub(super) fn any_glob_matches(patterns: &[&str], rel: &str, allow_subtree_match: bool) -> bool {
    let rel_segments: Vec<&str> = rel.split('/').collect();
    patterns.iter().any(|pattern| {
        let pattern_segments: Vec<&str> = pattern.split('/').collect();
        let length_matches = if allow_subtree_match {
            pattern_segments.len() <= rel_segments.len()
        } else {
            pattern_segments.len() == rel_segments.len()
        };
        length_matches
            && pattern_segments
                .iter()
                .zip(&rel_segments)
                .all(|(pattern, segment)| segment_glob_matches(pattern, segment))
    })
}

/// A single path segment against a pattern segment with at most one `*`
/// wildcard (matching any run of characters, including none).
pub(super) fn segment_glob_matches(pattern: &str, segment: &str) -> bool {
    pattern
        .split_once('*')
        .map_or(pattern == segment, |(prefix, suffix)| {
            segment.len() >= prefix.len() + suffix.len()
                && segment.starts_with(prefix)
                && segment.ends_with(suffix)
        })
}

/// Whether `<name>` is declared `optional = true` in `[dependencies]` or in
/// a `[target.'cfg(...)'.dependencies]` table — dev/build dependency tables
/// are still not consulted, matching this scanner's other best-effort
/// limits. A version-string dependency (`name = "1"`) is never optional;
/// only the expanded table form can set the flag.
///
/// `resolver_v1` (see [`resolver_v1_is_in_effect`]) decides which target
/// tables count: under Cargo's feature resolver v2, only one whose target
/// actually applies to the edge capsule's own build (see
/// [`target_key_matches_edge_capsule`]) does; under v1, every target table
/// counts regardless of its own predicate, since that resolver version
/// unifies a target-specific dependency's features into the package
/// REGARDLESS OF WHICH TARGET IS ACTUALLY BEING BUILT — verified directly
/// (see `resolver_v1_is_in_effect`'s own doc for the exact experiment).
#[must_use]
pub(super) fn is_optional_dependency(table: &toml::Table, name: &str, resolver_v1: bool) -> bool {
    let declares_optional = |deps: &toml::Table| {
        deps.get(name)
            .and_then(toml::Value::as_table)
            .and_then(|dep| dep.get("optional"))
            .and_then(toml::Value::as_bool)
            == Some(true)
    };
    let in_table = |key: &str, tbl: &toml::Table| {
        tbl.get(key)
            .and_then(toml::Value::as_table)
            .is_some_and(declares_optional)
    };
    if in_table("dependencies", table) {
        return true;
    }
    table
        .get("target")
        .and_then(toml::Value::as_table)
        .is_some_and(|targets| {
            targets
                .iter()
                .filter(|(target_key, _)| {
                    resolver_v1 || target_key_matches_edge_capsule(target_key)
                })
                .map(|(_, target)| target)
                .filter_map(toml::Value::as_table)
                .any(|target| in_table("dependencies", target))
        })
}

/// Whether some feature entry, anywhere in `features_table`, explicitly
/// names `dep:<pkg>` — Cargo's own syntax to depend on an optional
/// dependency being enabled without also turning on its implicit same-named
/// local feature.
///
/// Verified directly against `cargo rustc -- --print cfg`: once a manifest
/// uses `dep:pkg` *anywhere* in `[features]`, Cargo suppresses `pkg`'s
/// implicit feature crate-wide, even for an unrelated `default = ["pkg/feat"]`
/// entry that would otherwise turn it on — the same round-9-style trap of
/// assuming a Cargo feature-graph rule holds unconditionally when it is
/// actually gated by something else in the manifest. Missing this made a
/// `#[cfg(feature = "pkg")]` route look included in the scan even though
/// such a manifest's real build compiles it out (Codex review on #2739,
/// round 13, P2).
#[must_use]
pub fn implicit_feature_is_suppressed(features_table: Option<&toml::Table>, pkg: &str) -> bool {
    let needle = format!("dep:{pkg}");
    features_table.is_some_and(|features| {
        features.values().any(|entries| {
            entries
                .as_array()
                .is_some_and(|entries| entries.iter().any(|entry| entry.as_str() == Some(&needle)))
        })
    })
}

/// Whether `[features]` declares an entry literally named `pkg` — a real,
/// explicit feature that merely happens to share an optional dependency's
/// name, as opposed to Cargo's own auto-generated implicit feature of the
/// same name (which only exists when no such explicit entry is present).
/// [`enabled_features_from_manifest_for_resolver`] checks this BEFORE
/// consulting [`implicit_feature_is_suppressed`]: `dep:pkg` used elsewhere
/// suppresses the auto-generated implicit feature, but has no bearing on
/// an explicit one, which `pkg/feat` syntax still turns on regardless
/// (Codex review on #2739, round 34, P1).
#[must_use]
pub(super) fn has_explicit_feature_entry(features_table: Option<&toml::Table>, pkg: &str) -> bool {
    features_table.is_some_and(|features| features.contains_key(pkg))
}

/// The scanned crate's own Rust library-crate identifier — what
/// `edge_routes![this_name::item]` would actually have to spell to reach one
/// of its items, same as `crate::item`. This is not always the bare
/// `[package] name`: `[lib] name = "..."` can rename the library target
/// outright, and even without that override Cargo turns every `-` in the
/// package name into `_` for the crate identifier (a package named
/// `my-app` compiles to `extern crate my_app`, never `my-app` — that is not
/// a legal Rust identifier). [`resolve_edge_scan_with_extra_file`] uses this
/// for [`EdgeScan::crate_name`]; [`enabled_features_from_manifest_for_resolver`]
/// does not — see [`package_name_from_manifest`].
///
/// [`resolve_edge_scan_with_extra_file`]: super::resolve::resolve_edge_scan_with_extra_file
/// [`EdgeScan::crate_name`]: super::EdgeScan::crate_name
#[must_use]
pub(super) fn rust_crate_name_from_manifest(table: &toml::Table) -> Option<String> {
    table
        .get("lib")
        .and_then(|lib| lib.get("name"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
        .or_else(|| package_name_from_manifest(table).map(|name| name.replace('-', "_")))
}

/// [`enabled_features_from_manifest_for_resolver`] assuming Cargo's feature
/// resolver v2 (`resolver_v1 = false`) — the common case every test in this
/// module that isn't specifically about resolver-v1 unification exercises.
///
/// `#[cfg(test)]`: production code calls
/// [`enabled_features_from_manifest_for_resolver`] directly, since it needs
/// the real, manifest-derived resolver version (see
/// [`resolver_v1_is_in_effect`]).
#[cfg(test)]
#[must_use]
pub(super) fn enabled_features_from_manifest(
    manifest: &str,
    requested: &[&str],
) -> BTreeSet<String> {
    enabled_features_from_manifest_for_resolver(manifest, requested, false)
}

/// Read a crate's `Cargo.toml`, seed the feature queue with `[features]
/// default = [...]` plus `requested` (features asked for on the command
/// line), and follow both through the feature graph in `[features]` to build
/// the full set of feature names actually enabled.
///
/// Only follows features the crate declares in its own `[features]` table. A
/// dependency-feature reference's own suffix (`pkg/feat`'s `feat`, or
/// `pkg?/feat`'s) is not a feature name of this crate, so it is never queued
/// as one — `cfg(feature = "...")` never names a dependency's feature
/// anyway. Its `pkg` half is different: naming an optional dependency this
/// way *without* the `?` weak-dependency marker also turns that dependency
/// on, and Cargo auto-generates a same-named local feature for every
/// optional dependency, so `pkg/feat` (unlike `pkg?/feat`) queues `pkg`
/// itself too — skipping that would leave a `#[cfg(feature = "pkg")]`
/// route out of the scan even though Cargo really compiles it, the
/// dangerous direction this scan exists to avoid.
/// A requested name is still recorded as enabled even without a `[features]`
/// table to expand it through — an app can request a feature that exists
/// only to gate `#[cfg(feature = "...")]` code, with no `[features]` entry of
/// its own. Returns just `requested` (or nothing) on a parse failure — the
/// safe direction, since an unresolvable `feature = "..."` predicate stays
/// conservative regardless.
///
/// `requested` may use Cargo's package-qualified `--features` syntax
/// (`autumn build -p blog --features blog/extra-routes`, `pkg?/feat`). When
/// `pkg` names *this* crate (its own `[package] name`), that is exactly a
/// request for `feat`, so the qualifier is stripped — leaving it in would
/// drop the feature at the dependency-feature check below and silently miss
/// a route the real build turns on, the dangerous direction this scan exists
/// to avoid. A qualifier naming a *different* crate is left untouched (and so
/// still dropped there): a workspace build can turn on a same-named feature
/// on some other package, and stripping that qualifier too would wrongly
/// enable this crate's own `#[cfg(feature = "...")]` code that Cargo left
/// off, the opposite mistake.
///
/// `resolver_v1` (see [`resolver_v1_is_in_effect`]) is forwarded to
/// [`is_optional_dependency`] for the strong-dependency-feature check below.
#[must_use]
pub fn enabled_features_from_manifest_for_resolver(
    manifest: &str,
    requested: &[&str],
    resolver_v1: bool,
) -> BTreeSet<String> {
    enabled_features_with_defaults(manifest, requested, resolver_v1, DefaultFeatures::On)
}

/// Whether the build turns on the `default` feature set without being asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultFeatures {
    /// A plain build: `default` is on.
    On,
    /// `--no-default-features`: `default` is on only when asked for by name.
    Off,
}

/// [`enabled_features_from_manifest_for_resolver`], with
/// [`DefaultFeatures::Off`] for `--no-default-features`: the `default` set is
/// then on only when `requested` names it. Its definition stays, so `--features default`
/// still turns its members on, as Cargo does.
#[must_use]
pub fn enabled_features_with_defaults(
    manifest: &str,
    requested: &[&str],
    resolver_v1: bool,
    defaults: DefaultFeatures,
) -> BTreeSet<String> {
    let mut enabled = BTreeSet::new();
    let table = toml::from_str::<toml::Table>(manifest).ok();
    let features_table = table
        .as_ref()
        .and_then(|table| table.get("features"))
        .and_then(toml::Value::as_table)
        .cloned();
    let package_name = table.as_ref().and_then(package_name_from_manifest);

    // `default` is a feature only when the manifest declares `[features] default = [...]`,
    // even an empty list. Otherwise Cargo never sets `feature = "default"`.
    let default_members = features_table
        .as_ref()
        .and_then(|features| features.get("default"))
        .and_then(toml::Value::as_array);
    let mut queue: Vec<String> = Vec::new();
    if let Some(members) = default_members.filter(|_| defaults == DefaultFeatures::On) {
        queue.push("default".to_owned());
        queue.extend(
            members
                .iter()
                .filter_map(toml::Value::as_str)
                .map(str::to_owned),
        );
    }
    queue.extend(requested.iter().map(|name| {
        name.split_once('/').map_or_else(
            || (*name).to_owned(),
            |(pkg, feat)| {
                if Some(pkg.trim_end_matches('?')) == package_name.as_deref() {
                    feat.to_owned()
                } else {
                    (*name).to_owned()
                }
            },
        )
    }));

    while let Some(name) = queue.pop() {
        if name.starts_with("dep:") {
            continue;
        }
        if let Some((pkg, _feat)) = name.split_once('/') {
            // The strong form (`pkg/feat`, no `?`) also enables `pkg` when `pkg` is an optional
            // dependency, through Cargo's implicit same-named feature; a normal dependency has
            // none. `dep:pkg` anywhere suppresses that implicit feature, but an explicit
            // `[features] pkg` entry is a different feature that `pkg/feat` still enables, so it
            // is checked first.
            if !pkg.ends_with('?')
                && table
                    .as_ref()
                    .is_some_and(|t| is_optional_dependency(t, pkg, resolver_v1))
                && (has_explicit_feature_entry(features_table.as_ref(), pkg)
                    || !implicit_feature_is_suppressed(features_table.as_ref(), pkg))
            {
                queue.push(pkg.to_owned());
            }
            continue;
        }
        if !enabled.insert(name.clone()) {
            continue; // Already expanded — skip, so a feature cycle can't loop forever.
        }
        if let Some(sub) = features_table
            .as_ref()
            .and_then(|features| features.get(&name))
            .and_then(toml::Value::as_array)
        {
            queue.extend(
                sub.iter()
                    .filter_map(toml::Value::as_str)
                    .map(str::to_owned),
            );
        }
    }
    enabled
}
