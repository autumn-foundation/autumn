//! Model crate dependencies and `Cargo.toml` edits.

use super::super::emit::Plan;
use super::super::read_or_empty;
use autumn_web::config::DatabaseBackend;
use std::path::Path;

/// Direct dependencies the *model* generator's Postgres output requires at
/// compile time. See [`model_deps`] for the backend-aware accessor.
pub(in crate::generate) const MODEL_DEPS: &[(&str, &str)] = &[
    (
        "diesel",
        "{ version = \"2\", features = [\"postgres\", \"uuid\"] }",
    ),
    (
        "diesel-async",
        "{ version = \"0.10\", features = [\"postgres\"] }",
    ),
    (
        "pq-sys",
        "{ version = \"0.7\", features = [\"bundled_without_openssl\"] }",
    ),
    ("diesel_migrations", "\"2\""),
    ("serde", "{ version = \"1\", features = [\"derive\"] }"),
    ("serde_json", "\"1\""),
    ("uuid", "{ version = \"1\", features = [\"serde\"] }"),
];

/// [`MODEL_DEPS`] for a `SQLite` app (issue #1924).
///
/// Same shape, different backend: diesel on its `sqlite` feature with the
/// bundled `libsqlite3-sys` amalgamation, `diesel-async` on the sync-connection
/// wrapper that `autumn-web`'s `sqlite` feature runs the pool through, and no
/// `pq-sys` — a `SQLite` app has no reason to name libpq itself. (With default
/// features on, `autumn-web`'s `postgres` feature still pulls it in, so this
/// trims the app's direct dependency list, not its link line; see #2605.) `returning_clauses_for_sqlite_3_35`
/// matches `autumn-web`, so the two never disagree about `RETURNING` support.
pub(in crate::generate) const MODEL_DEPS_SQLITE: &[(&str, &str)] = &[
    (
        "diesel",
        "{ version = \"2\", features = [\"sqlite\", \"serde_json\", \
         \"returning_clauses_for_sqlite_3_35\"] }",
    ),
    (
        "diesel-async",
        "{ version = \"0.10\", features = [\"sync-connection-wrapper\"] }",
    ),
    (
        "libsqlite3-sys",
        "{ version = \"0.40\", features = [\"bundled\"] }",
    ),
    ("diesel_migrations", "\"2\""),
    ("serde", "{ version = \"1\", features = [\"derive\"] }"),
    ("serde_json", "\"1\""),
    ("uuid", "{ version = \"1\", features = [\"serde\"] }"),
];

/// The direct dependencies a generated model needs on `backend` (issue #1924).
#[must_use]
pub(in crate::generate) const fn model_deps(
    backend: DatabaseBackend,
) -> &'static [(&'static str, &'static str)] {
    match backend {
        DatabaseBackend::Postgres => MODEL_DEPS,
        DatabaseBackend::Sqlite => MODEL_DEPS_SQLITE,
    }
}

/// The `rust_decimal` features a `decimal{p,s}` field needs on `backend`
/// (issue #1924).
///
/// Postgres rides `rust_decimal`'s own diesel impls; `SQLite` rides
/// `autumn-web`'s `SqliteDecimal` newtype instead, and `rust_decimal` ships no
/// diesel-`SQLite` feature at all, so asking for the Postgres one would pull
/// libpq into a `SQLite` build.
#[must_use]
pub(in crate::generate) const fn decimal_dep_features(
    backend: DatabaseBackend,
) -> &'static [&'static str] {
    match backend {
        DatabaseBackend::Postgres => &["db-diesel2-postgres", "serde"],
        DatabaseBackend::Sqlite => &["serde"],
    }
}

/// Append a `Modify` action to `plan` that ensures every `(crate, version_spec)`
/// in `deps` is present under `[dependencies]` in the project's `Cargo.toml`.
/// Existing entries are left untouched.
///
/// `owner_dir` is the directory this call's resource files live in (e.g.
/// `src/models`, `src/jobs`) — `autumn destroy` only removes these deps once
/// no OTHER file remains in `owner_dir`, so a sibling resource of the same
/// generator that still needs one of `deps` (e.g. a second `model` also
/// using `uuid`) survives destroying just one of them.
pub(in crate::generate) fn plan_cargo_deps(
    plan: &mut Plan,
    project_root: &Path,
    deps: &[(&str, &str)],
    owner_dir: &Path,
) {
    let cargo_toml_path = project_root.join("Cargo.toml");
    let existing = read_or_empty(&cargo_toml_path);
    let updated = ensure_cargo_dependencies(&existing, deps);
    if updated != existing {
        plan.modify(cargo_toml_path.clone(), updated);
    }
    // Recorded unconditionally: `autumn destroy` (#1048) recomputes this plan against the
    // generated Cargo.toml, where the deps are already present and the edit is a no-op.
    //
    // `TEMPLATE_SHIPPED_CARGO_DEPS` are skipped: the `autumn new` template declares them and
    // the project needs them whatever was generated.
    //
    // Known limitation (#1048): a dependency a different generator's resource also uses is
    // still removed when this resource is destroyed.
    let names: Vec<String> = deps
        .iter()
        .map(|(name, _)| *name)
        .filter(|name| !TEMPLATE_SHIPPED_CARGO_DEPS.contains(name))
        .map(str::to_owned)
        .collect();
    if !names.is_empty() {
        plan.push_revert(crate::generate::emit::Revert::CargoDeps {
            path: cargo_toml_path,
            names,
            owner_dir: owner_dir.to_path_buf(),
        });
    }
}

/// Crate dependencies `autumn new`'s own template already declares (see
/// `templates/Cargo.toml.tmpl`) that also happen to appear in
/// [`MODEL_DEPS`]/[`super::super::scaffold::SCAFFOLD_EXTRA_DEPS`] as a safety net
/// for a hand-rolled project missing them. [`plan_cargo_deps`] never
/// includes these in a `Revert::CargoDeps`, since a real project needs them
/// regardless of whether any resource was ever generated.
pub(in crate::generate) const TEMPLATE_SHIPPED_CARGO_DEPS: &[&str] =
    &["autumn-web", "maud", "diesel_migrations"];

/// Insert each `(crate, version_spec)` pair at the end of the `[dependencies]`
/// section, skipping entries already present. Pure string transformation —
/// preserves the rest of the file as-is. If the file has no `[dependencies]`
/// section yet, appends a new one with the requested entries.
pub fn ensure_cargo_dependencies(existing: &str, deps: &[(&str, &str)]) -> String {
    let lines: Vec<&str> = existing.lines().collect();

    let Some(deps_idx) = lines
        .iter()
        .position(|l| is_table_header(l, "dependencies"))
    else {
        use std::fmt::Write as _;
        let mut out = String::with_capacity(existing.len() + 64);
        out.push_str(existing);
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push('\n');
        }
        out.push_str("[dependencies]\n");
        for (name, spec) in deps {
            let _ = writeln!(out, "{name} = {spec}");
        }
        return out;
    };

    // The scan extent and the insertion point differ:
    // 1. Scan: `[dependencies.<crate>]` subtables belong to `[dependencies]`, so the scan for
    //    declared deps runs on to a real boundary such as `[dev-dependencies]` or `[[bin]]`.
    // 2. Insert: new shorthand entries go before the first header, subtable or not. TOML
    //    attaches a key to the header above it, so `chrono = "0.4"` after
    //    `[dependencies.chrono]` would become a key of that subtable.
    let scan_end = lines[deps_idx + 1..]
        .iter()
        .position(|l| is_any_table_header(l) && !is_dep_subtable_boundary_marker(l))
        .map_or(lines.len(), |off| deps_idx + 1 + off);
    let insert_end = lines[deps_idx + 1..]
        .iter()
        .position(|l| is_any_table_header(l))
        .map_or(lines.len(), |off| deps_idx + 1 + off);

    let dep_section = &lines[deps_idx + 1..scan_end];

    let to_add: Vec<(&str, &str)> = deps
        .iter()
        .copied()
        .filter(|(name, _)| !dep_section_has(dep_section, name))
        .collect();
    if to_add.is_empty() {
        return existing.to_owned();
    }

    // Drop trailing blank lines from the shorthand block so the insertion sits
    // flush against the existing entries.
    let mut insert_at = insert_end;
    while insert_at > deps_idx + 1 && lines[insert_at - 1].trim().is_empty() {
        insert_at -= 1;
    }

    let inserted: Vec<String> = to_add
        .iter()
        .map(|(name, spec)| format!("{name} = {spec}"))
        .collect();

    let mut out = String::with_capacity(
        existing.len() + inserted.iter().map(String::len).sum::<usize>() + 16,
    );
    for line in &lines[..insert_at] {
        out.push_str(line);
        out.push('\n');
    }
    for entry in &inserted {
        out.push_str(entry);
        out.push('\n');
    }
    for line in &lines[insert_at..] {
        out.push_str(line);
        out.push('\n');
    }
    if !existing.ends_with('\n') {
        out.pop();
    }
    out
}

/// Inverse of [`ensure_cargo_dependencies`] (`autumn destroy`, issue #1048).
///
/// Removes the exact `<name> = <spec>` shorthand line for each crate in
/// `names` from `[dependencies]`, leaving every other entry (and the rest of
/// the file) byte-for-byte intact. A no-op for any crate not present in that
/// exact shorthand form — already destroyed, hand-edited into a subtable, or
/// never added by this generator — destroy only reverses lines `generate`
/// itself would have written.
#[must_use]
/// Two callers now: `autumn destroy` (which only ever reverses lines
/// `generate` itself wrote) and `autumn plugin remove` (issue #1631), which
/// operates on a manifest the user owns. The second is why every caller must
/// verify the result — see `plugin::remove::dependency_cleanly_removed`: a
/// dependency written as a multi-line inline table or a
/// `[dependencies.<crate>]` subtable is NOT rewritten correctly by this
/// line-based pass, and writing its output unchecked would leave a `Cargo.toml`
/// Cargo cannot parse.
pub fn remove_cargo_dependencies(existing: &str, names: &[&str]) -> String {
    let mut lines: Vec<&str> = existing.lines().collect();
    let Some(deps_idx) = lines
        .iter()
        .position(|l| is_table_header(l, "dependencies"))
    else {
        return existing.to_owned();
    };
    let mut scan_end = lines[deps_idx + 1..]
        .iter()
        .position(|l| is_any_table_header(l) && !is_dep_subtable_boundary_marker(l))
        .map_or(lines.len(), |off| deps_idx + 1 + off);

    let mut removed_any = false;
    let mut i = deps_idx + 1;
    while i < scan_end {
        let trimmed = lines[i].trim_start();
        let is_target = names.iter().any(|name| {
            trimmed
                .strip_prefix(name)
                .is_some_and(|rest| rest.trim_start().starts_with('='))
        });
        if is_target {
            lines.remove(i);
            scan_end -= 1;
            removed_any = true;
            continue;
        }
        i += 1;
    }
    if !removed_any {
        return existing.to_owned();
    }
    // If the section is now empty (blank lines aside), drop its header, its body and the
    // blank separator before it, as before `ensure_cargo_dependencies` created it.
    if lines[deps_idx + 1..scan_end]
        .iter()
        .all(|l| l.trim().is_empty())
    {
        lines.drain(deps_idx..scan_end);
        if deps_idx > 0 && lines[deps_idx - 1].trim().is_empty() {
            lines.remove(deps_idx - 1);
        }
    }
    let mut out = lines.join("\n");
    if existing.ends_with('\n') && !out.is_empty() {
        out.push('\n');
    }
    out
}

pub(super) fn is_table_header(line: &str, table: &str) -> bool {
    let trimmed = line.trim_start();
    let Some(rest) = trimmed.strip_prefix('[') else {
        return false;
    };
    let Some(close_idx) = rest.find(']') else {
        return false;
    };
    if rest[..close_idx].trim() != table {
        return false;
    }
    // Anything after `]` must be whitespace or a `#` comment.
    let after = rest[close_idx + 1..].trim_start();
    after.is_empty() || after.starts_with('#')
}

/// True iff `line` is *any* TOML table header — either a single-bracket
/// `[section]` or an array-of-tables `[[section]]`. Both must terminate the
/// `[dependencies]` table when scanning forward.
pub(super) fn is_any_table_header(line: &str) -> bool {
    let trimmed = line.trim_start();
    let after_open = trimmed
        .strip_prefix("[[")
        .or_else(|| trimmed.strip_prefix('['));
    let Some(rest) = after_open else {
        return false;
    };
    // For `]]` too, the name ends at the first `]`.
    let Some(close_idx) = rest.find(']') else {
        return false;
    };
    if rest[..close_idx].trim().is_empty() {
        return false;
    }
    // Anything after the closing bracket(s) must be whitespace or `# comment`.
    let after = rest[close_idx + 1..].trim_start();
    let after = after.strip_prefix(']').unwrap_or(after).trim_start();
    after.is_empty() || after.starts_with('#')
}

/// If `line` is a `[dependencies.<crate>]` subtable header, return the inner
/// crate name. Such headers declare a table-form dependency and are part of
/// the dependency section, not a boundary that ends it.
pub(super) fn dep_subtable_crate_name(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    let rest = trimmed.strip_prefix('[')?;
    let close_idx = rest.find(']')?;
    let after = rest[close_idx + 1..].trim_start();
    if !after.is_empty() && !after.starts_with('#') {
        return None;
    }
    let inner = rest[..close_idx].trim();
    let dep_name = inner.strip_prefix("dependencies")?.trim_start();
    let dep_name = dep_name.strip_prefix('.')?.trim_start();
    if dep_name.is_empty() {
        return None;
    }
    Some(dep_name)
}

pub(super) fn is_dep_subtable_boundary_marker(line: &str) -> bool {
    dep_subtable_crate_name(line).is_some()
}

/// True iff `dep_section` contains a line declaring `crate_name = …`, or a
/// `[dependencies.<crate_name>]` subtable header.
pub(super) fn dep_section_has(dep_section: &[&str], crate_name: &str) -> bool {
    dep_section.iter().any(|l| {
        let t = l.trim_start();
        // Commented-out lines don't count.
        if t.starts_with('#') {
            return false;
        }
        if let Some(name) = dep_subtable_crate_name(l) {
            return name == crate_name;
        }
        t.split_once('=')
            .is_some_and(|(name, _)| name.trim() == crate_name)
    })
}

/// `true` if `existing` Cargo.toml text already declares `crate_name` as a
/// dependency, but that existing declaration doesn't (as far as this
/// string-only check can tell) already list `feature`.
///
/// [`ensure_cargo_dependencies`] skips any crate name it finds already
/// present — regardless of that entry's version or features — so a project
/// that added `crate_name` for its own reasons (or inherited it from a
/// workspace) before ever running a generator that needs `feature` would
/// otherwise silently get code that fails to compile with no indication why
/// (PR review, issue #1038: `rust_decimal = "1"` without
/// `db-diesel2-postgres` lacks the Diesel `ToSql`/`FromSql` impls a
/// generated `decimal` field's `#[model]` struct needs).
///
/// Checks the common single-line shorthand form (`crate = "1"` or
/// `crate = { version = "1", features = [...] }`) and the
/// `[dependencies.crate]` subtable form. Doesn't attempt to resolve
/// `{ workspace = true }` inheritance or a `features` array split across
/// multiple lines — those are rarer shapes this heuristic can't see through
/// from Cargo.toml text alone, so it may occasionally warn when the feature
/// is in fact present; a false-positive warning is far cheaper than the
/// silent compile failure this check exists to catch.
pub(super) fn existing_dep_declared_without_feature(
    existing: &str,
    crate_name: &str,
    feature: &str,
) -> bool {
    let lines: Vec<&str> = existing.lines().collect();
    let Some(deps_idx) = lines
        .iter()
        .position(|l| is_table_header(l, "dependencies"))
    else {
        return false;
    };
    let scan_end = lines[deps_idx + 1..]
        .iter()
        .position(|l| is_any_table_header(l) && !is_dep_subtable_boundary_marker(l))
        .map_or(lines.len(), |off| deps_idx + 1 + off);
    let dep_section = &lines[deps_idx + 1..scan_end];

    if let Some(sub_idx) = dep_section
        .iter()
        .position(|l| dep_subtable_crate_name(l) == Some(crate_name))
    {
        let sub_body_end = dep_section[sub_idx + 1..]
            .iter()
            .position(|l| is_any_table_header(l))
            .map_or(dep_section.len(), |off| sub_idx + 1 + off);
        let sub_body = dep_section[sub_idx + 1..sub_body_end].join("\n");
        return !sub_body.contains(feature);
    }

    dep_section
        .iter()
        .find(|l| {
            let t = l.trim_start();
            !t.starts_with('#')
                && t.split_once('=')
                    .is_some_and(|(name, _)| name.trim() == crate_name)
        })
        .is_some_and(|line| !line.contains(feature))
}

/// If `existing` Cargo.toml text already declares `crate_name` without one
/// or more of `features`, record a single `plan` warning naming exactly
/// which ones to add by hand. See [`existing_dep_declared_without_feature`]
/// for why this check exists.
///
/// Checked against the *full* feature set a generator needs — not just one
/// of them — because `ensure_cargo_dependencies` only ever gets one shot at
/// a crate name: once it's present, no generator will ever revisit it again.
/// A partial check (e.g. only `db-diesel2-postgres`, missing `serde`) would
/// pass a project that already added `rust_decimal` with *some* but not all
/// of the required features, still leaving the generated code unable to
/// compile.
pub(in crate::generate) fn warn_if_existing_dep_missing_features(
    plan: &mut Plan,
    existing_cargo_toml: &str,
    crate_name: &str,
    features: &[&str],
) {
    let missing: Vec<&str> = features
        .iter()
        .copied()
        .filter(|feature| {
            existing_dep_declared_without_feature(existing_cargo_toml, crate_name, feature)
        })
        .collect();
    if !missing.is_empty() {
        let feature_list = missing
            .iter()
            .map(|f| format!("\"{f}\""))
            .collect::<Vec<_>>()
            .join(", ");
        plan.warn(format!(
            "Cargo.toml already declares '{crate_name}' without the generated code's \
             required feature(s) — add {feature_list} to its `features` list by hand \
             or the generated code may fail to compile."
        ));
    }
}

/// Pull the version literal out of the right-hand side of a single-line
/// dependency declaration, whether shorthand (`"0.13"`) or the inline-table
/// `{ version = "0.13", ... }` form. Returns `None` when there is no version
/// literal to read (`{ workspace = true }`, git/path deps, etc.).
pub(super) fn extract_version_literal(rhs: &str) -> Option<&str> {
    let rhs = rhs.trim();
    let after = if let Some(idx) = rhs.find("version") {
        // Inline-table form: skip past `version`, then read the literal.
        &rhs[idx + "version".len()..]
    } else if rhs.starts_with('"') {
        // Shorthand form: the literal starts here.
        rhs
    } else {
        return None;
    };
    let start = after.find('"')? + 1;
    let end = after[start..].find('"')? + start;
    Some(&after[start..end])
}

/// Parse the leading `major.minor` out of a version-requirement literal such
/// as `"0.13"`, `"^0.21"`, `"~0.22.1"`, or `"1"`. A missing minor defaults to
/// `0`. Returns `None` only when the major component itself can't be parsed.
pub(super) fn parse_major_minor(ver: &str) -> Option<(u64, u64)> {
    // Trim a leading caret/tilde/comparator so `^0.13`, `~0.13`, `>=0.13`
    // parse to the same base version.
    let ver = ver.trim_start_matches(['^', '~', '=', '>', '<', ' ']);
    let mut it = ver.split('.');
    let major = it.next()?.trim().parse::<u64>().ok()?;
    let minor = it
        .next()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    Some((major, minor))
}

/// Best-effort: return the `(major, minor)` version `existing` Cargo.toml pins
/// for `crate_name` in `[dependencies]`, or `None` when the crate is absent or
/// its version can't be determined from the text alone.
///
/// Mirrors [`dep_section_has`]'s shape handling so it sees the same declarations
/// `ensure_cargo_dependencies` treats as "already present":
/// - single-line shorthand / inline-table (`crate = "0.13"`,
///   `crate = { version = "0.13", ... }`), and
/// - the `[dependencies.<crate>]` subtable form, scanning its body (up to the
///   next table header) for a `version = "…"` key.
///
/// Returns `None` for shapes with no readable version literal — workspace
/// inheritance (`{ workspace = true }`), git/path deps, or a subtable with no
/// `version` key. Callers treat that undeterminable case conservatively.
pub(super) fn existing_dep_version(existing: &str, crate_name: &str) -> Option<(u64, u64)> {
    let lines: Vec<&str> = existing.lines().collect();
    let deps_idx = lines
        .iter()
        .position(|l| is_table_header(l, "dependencies"))?;
    let scan_end = lines[deps_idx + 1..]
        .iter()
        .position(|l| is_any_table_header(l) && !is_dep_subtable_boundary_marker(l))
        .map_or(lines.len(), |off| deps_idx + 1 + off);
    let dep_section = &lines[deps_idx + 1..scan_end];

    // `[dependencies.<crate>]` subtable form: scan its body for a `version` key.
    if let Some(sub_idx) = dep_section
        .iter()
        .position(|l| dep_subtable_crate_name(l) == Some(crate_name))
    {
        let sub_body_end = dep_section[sub_idx + 1..]
            .iter()
            .position(|l| is_any_table_header(l))
            .map_or(dep_section.len(), |off| sub_idx + 1 + off);
        for l in &dep_section[sub_idx + 1..sub_body_end] {
            let t = l.trim_start();
            if t.starts_with('#') {
                continue;
            }
            if let Some((key, rhs)) = t.split_once('=')
                && key.trim() == "version"
            {
                return extract_version_literal(rhs).and_then(parse_major_minor);
            }
        }
        // Subtable present but no `version` key → undeterminable.
        return None;
    }

    // `crate = …` single-line shorthand / inline-table form.
    for l in dep_section {
        let t = l.trim_start();
        if t.starts_with('#') {
            continue;
        }
        let Some((name, rhs)) = t.split_once('=') else {
            continue;
        };
        if name.trim() != crate_name {
            continue;
        }
        return extract_version_literal(rhs).and_then(parse_major_minor);
    }
    None
}

/// Best-effort: return `true` if the generator should warn that `existing`
/// Cargo.toml's `crate_name` pin might be too old — i.e. `crate_name` is
/// declared (in *any* shape [`dep_section_has`] recognises) but is *not*
/// provably at version `>= (min_major, min_minor)`.
///
/// [`ensure_cargo_dependencies`] is name-only: once a crate is declared it
/// never bumps the version, so a stale pin silently yields generated code that
/// won't compile. Because that skip fires for both the shorthand and the
/// `[dependencies.<crate>]` subtable shapes, the version check must see both —
/// otherwise a subtable pin of `base64 = "0.13"` would dodge the warning while
/// still breaking the build.
///
/// Decision:
/// - crate absent → `false` (it'll be added fresh at the required version);
/// - version provably `>= (min_major, min_minor)` → `false`;
/// - version provably below → `true`;
/// - version undeterminable but the crate is declared → `true`, conservatively
///   (a spurious warning is far cheaper than a silent compile break).
pub(super) fn existing_dep_version_below(
    existing: &str,
    crate_name: &str,
    min_major: u64,
    min_minor: u64,
) -> bool {
    let lines: Vec<&str> = existing.lines().collect();
    let Some(deps_idx) = lines
        .iter()
        .position(|l| is_table_header(l, "dependencies"))
    else {
        return false;
    };
    let scan_end = lines[deps_idx + 1..]
        .iter()
        .position(|l| is_any_table_header(l) && !is_dep_subtable_boundary_marker(l))
        .map_or(lines.len(), |off| deps_idx + 1 + off);
    let dep_section = &lines[deps_idx + 1..scan_end];

    if !dep_section_has(dep_section, crate_name) {
        return false;
    }
    existing_dep_version(existing, crate_name)
        .is_none_or(|version| version < (min_major, min_minor))
}

/// If `existing` Cargo.toml already declares `crate_name` at a version below
/// `(min_major, min_minor)`, record a single `plan` warning. Used for deps
/// whose generated code needs a newer API than an older pinned version
/// exposes (e.g. `base64` 0.21+ `Engine`/`engine::general_purpose`), which
/// [`ensure_cargo_dependencies`] silently skips because it is name-only. See
/// [`warn_if_existing_dep_missing_features`] for the sibling case.
pub(in crate::generate) fn warn_if_existing_dep_below_version(
    plan: &mut Plan,
    existing_cargo_toml: &str,
    crate_name: &str,
    min_major: u64,
    min_minor: u64,
) {
    if existing_dep_version_below(existing_cargo_toml, crate_name, min_major, min_minor) {
        plan.warn(format!(
            "Cargo.toml already declares '{crate_name}', but not provably at \
             version >= {min_major}.{min_minor}. The generated auth code uses \
             the '{crate_name}' {min_major}.{min_minor} API. Raise \
             '{crate_name}' to >= {min_major}.{min_minor} by hand, or the \
             generated code may fail to compile."
        ));
    }
}
