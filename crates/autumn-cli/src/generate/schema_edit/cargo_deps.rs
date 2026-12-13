//! Report and add dependency features in `Cargo.toml`, and find where a
//! dependency comes from.

use std::fmt::Write as _;

use super::cargo_features::{
    add_feature_to_multiline_inline_table, patch_dotted_dep, splice_feature_at,
};

/// Like [`ensure_autumn_web_feature`], but also reports whether the `autumn-web`
/// dependency ends up carrying `feature`. The `bool` is `false` only when no
/// `autumn-web` dependency could be located (so the caller can warn that the
/// feature must be enabled by hand); it is `true` when the feature was added or
/// was already present.
///
/// [`ensure_autumn_web_feature`]: super::cargo_features::ensure_autumn_web_feature
#[must_use]
pub fn ensure_autumn_web_feature_status(existing: &str, feature: &str) -> (String, bool) {
    ensure_autumn_web_feature_status_in_section(existing, feature, "dependencies")
}

/// Like [`ensure_autumn_web_feature_status`], but targets an arbitrary
/// dependency section (`"dependencies"` or `"dev-dependencies"`) instead of
/// always assuming `[dependencies]`. Shared by [`ensure_autumn_web_feature_status`]
/// and [`ensure_dev_dependency_test_support`] so both sections get the same
/// handling of every `autumn-web` declaration shape (inline, dotted-key,
/// multiline subtable, renamed/aliased dep).
pub(super) fn ensure_autumn_web_feature_status_in_section(
    existing: &str,
    feature: &str,
    section: &str,
) -> (String, bool) {
    let feature_quoted = format!("\"{feature}\"");
    let lines: Vec<&str> = existing.lines().collect();
    let mut in_section = false;

    // Pass 1: inline form under the section header.
    for (i, &line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if is_section_header(trimmed, section) {
            in_section = true;
            continue;
        }
        if in_section && is_section_boundary(trimmed, section) {
            in_section = false;
            continue;
        }
        if !in_section {
            continue;
        }
        // A commented-out dep must not shadow the real one below it.
        if trimmed.starts_with('#') {
            continue;
        }
        // Match either the exact `autumn-web` key or a renamed dep with `package = "autumn-web"`.
        let after_ws = line.trim_start();
        let dep_prefix = if let Some(rest) = after_ws.strip_prefix("autumn-web") {
            if rest.starts_with('.') {
                // Dotted key form: autumn-web.workspace = true, autumn-web.features = [...], etc.
                return (
                    patch_dotted_dep(
                        &lines,
                        i,
                        existing,
                        "autumn-web",
                        feature,
                        &feature_quoted,
                        section,
                    ),
                    true,
                );
            }
            if rest.starts_with(|c: char| c != '=' && !c.is_whitespace()) {
                continue;
            }
            "autumn-web"
        } else {
            // Check for a renamed dep: `aw = { package = "autumn-web", ... }`.
            let val = after_ws.split_once('=').map_or("", |x| x.1);
            if !declares_package(val, "autumn-web") {
                continue;
            }
            // The alias must import as `autumn_web`, or the generated `use autumn_web::...` fails.
            let alias = after_ws.split_once('=').map_or("", |(k, _)| k.trim());
            if alias.replace('-', "_") != "autumn_web" {
                continue;
            }
            alias
        };
        // Ignore a trailing TOML comment, which may mention the feature.
        let line_code = line.split_once('#').map_or(line, |(before, _)| before);
        if line_code.contains(&feature_quoted) {
            return (existing.to_owned(), true);
        }
        let new_line = rewrite_dep_with_feature(line, dep_prefix, feature);
        if new_line == line {
            // Not a single-line form: try it as a multiline inline table.
            match add_feature_to_multiline_inline_table(
                &lines,
                i,
                existing,
                feature,
                &feature_quoted,
            ) {
                None => continue,
                Some(result) => return (result, true),
            }
        }
        let mut out = String::with_capacity(existing.len() + 32);
        for (j, &l) in lines.iter().enumerate() {
            out.push_str(if j == i { &new_line } else { l });
            out.push('\n');
        }
        if !existing.ends_with('\n') {
            out.pop();
        }
        return (out, true);
    }

    // Pass 2: multiline section form `[<section>.autumn-web]`.
    let subtable_key = format!("[{section}.autumn-web]");
    for (i, &line) in lines.iter().enumerate() {
        let key_part = line.trim().split('#').next().unwrap_or("").trim();
        if key_part != subtable_key {
            continue;
        }
        return (
            add_feature_to_deps_section(&lines, i + 1, existing, feature, &feature_quoted),
            true,
        );
    }

    // Pass 2b: `[<section>.autumn_web]` table section whose body declares
    // `package = "autumn-web"` — Cargo's table-key form of a renamed dep.
    let renamed_subtable_key = format!("[{section}.autumn_web]");
    if let Some(start) = find_section_start_with_autumn_web_package(&lines, &renamed_subtable_key) {
        return (
            add_feature_to_deps_section(&lines, start, existing, feature, &feature_quoted),
            true,
        );
    }

    (existing.to_owned(), false)
}

/// Like [`ensure_autumn_web_feature_status_in_section`], but for an
/// arbitrary dependency name instead of always `autumn-web`.
///
/// Handles the literal-key inline form, the dotted-key form, and the
/// multiline `[<section>.<dep_name>]` subtable form -- but *not* a
/// renamed/aliased dependency (`x = { package = "<dep_name>", ... }`).
/// `autumn-web` is the one dependency projects realistically rename (to
/// dodge the hyphen); nothing else in a generated project's `Cargo.toml`
/// needs that, so the extra alias-detection complexity stays specific to
/// [`ensure_autumn_web_feature_status_in_section`] instead of being carried
/// here for every caller.
pub(super) fn ensure_dep_feature_status_in_section(
    existing: &str,
    dep_name: &str,
    feature: &str,
    section: &str,
) -> (String, bool) {
    let feature_quoted = format!("\"{feature}\"");
    let lines: Vec<&str> = existing.lines().collect();
    let mut in_section = false;

    // Pass 1: literal-key inline or dotted-key form.
    for (i, &line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if is_section_header(trimmed, section) {
            in_section = true;
            continue;
        }
        if in_section && is_section_boundary(trimmed, section) {
            in_section = false;
            continue;
        }
        if !in_section || trimmed.starts_with('#') {
            continue;
        }
        let after_ws = line.trim_start();
        let Some(rest) = after_ws.strip_prefix(dep_name) else {
            continue;
        };
        if rest.starts_with('.') {
            return (
                patch_dotted_dep(
                    &lines,
                    i,
                    existing,
                    dep_name,
                    feature,
                    &feature_quoted,
                    section,
                ),
                true,
            );
        }
        if rest.starts_with(|c: char| c != '=' && !c.is_whitespace()) {
            // A different dependency sharing this prefix -- keep scanning.
            continue;
        }
        let line_code = line.split_once('#').map_or(line, |(before, _)| before);
        if line_code.contains(&feature_quoted) {
            return (existing.to_owned(), true);
        }
        let new_line = rewrite_dep_with_feature(line, dep_name, feature);
        if new_line == line {
            match add_feature_to_multiline_inline_table(
                &lines,
                i,
                existing,
                feature,
                &feature_quoted,
            ) {
                None => continue,
                Some(result) => return (result, true),
            }
        }
        let mut out = String::with_capacity(existing.len() + 32);
        for (j, &l) in lines.iter().enumerate() {
            out.push_str(if j == i { &new_line } else { l });
            out.push('\n');
        }
        if !existing.ends_with('\n') {
            out.pop();
        }
        return (out, true);
    }

    // Pass 2: multiline `[<section>.<dep_name>]` subtable form.
    let subtable_key = format!("[{section}.{dep_name}]");
    for (i, &line) in lines.iter().enumerate() {
        let key_part = line.trim().split('#').next().unwrap_or("").trim();
        if key_part != subtable_key {
            continue;
        }
        return (
            add_feature_to_deps_section(&lines, i + 1, existing, feature, &feature_quoted),
            true,
        );
    }

    (existing.to_owned(), false)
}

/// Ensure `dep_name`'s `[dependencies]` entry lists `feature`, adding it to the
/// existing `features = [...]` list (in any declaration shape) when missing.
///
/// If the dependency isn't declared in `[dependencies]` at all, the input is
/// returned unchanged — callers that need the dependency itself present must
/// add it separately (e.g. via `plan_cargo_deps`/`ensure_cargo_dependencies`).
/// Idempotent: a second call is a no-op once the feature is present.
#[must_use]
pub(in crate::generate) fn ensure_dependency_feature(
    existing: &str,
    dep_name: &str,
    feature: &str,
) -> String {
    ensure_dep_feature_status_in_section(existing, dep_name, feature, "dependencies").0
}

/// Ensure `[dev-dependencies]` carries a `tokio` entry with the `rt` and
/// `macros` features that a generated `#[tokio::test]` smoke test needs to
/// compile.
///
/// Every `autumn new` project template already declares this (see
/// `templates/Cargo.toml.tmpl`), but a hand-rolled project -- or one where
/// the entry was edited down -- might not. `cargo test --tests` still
/// compiles `#[ignore]`d tests, so a missing (or feature-incomplete) `tokio`
/// dev-dependency leaves an otherwise-valid project unable to compile its
/// test targets at all.
///
/// If there's no existing `tokio` dev-dependency, the new entry mirrors
/// whatever `[dependencies]` declares for `tokio` (crates.io version,
/// `workspace = true`, `path`, `git`, etc.) via [`detect_dependencies_source`],
/// for the same reason [`ensure_dev_dependency_test_support`] mirrors
/// `autumn-web`'s source: Cargo requires every declaration of a dependency
/// to unify to one source across build targets, so defaulting to a
/// crates.io version unconditionally would break `cargo` entirely for any
/// project that sources `tokio` from the workspace or a local path/git
/// checkout in `[dependencies]`.
///
/// Idempotent: a second call is a no-op once both features are present.
#[must_use]
pub fn ensure_dev_dependency_tokio_test_features(existing: &str) -> String {
    let (updated, found_rt) =
        ensure_dep_feature_status_in_section(existing, "tokio", "rt", "dev-dependencies");
    let (updated, found_macros) =
        ensure_dep_feature_status_in_section(&updated, "tokio", "macros", "dev-dependencies");
    if found_rt && found_macros {
        return updated;
    }

    // No `tokio` dev-dependency at all (a missing feature was added by the calls above).
    let lines: Vec<&str> = existing.lines().collect();
    let source = detect_dependencies_source(existing, "tokio")
        .unwrap_or_else(|| "version = \"1\"".to_string());
    let new_dep_line = format!("tokio = {{ {source}, features = [\"rt\", \"macros\"] }}");

    let Some(header_idx) = lines
        .iter()
        .position(|l| is_section_header(l.trim(), "dev-dependencies"))
    else {
        let mut out = existing.to_owned();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push('\n');
        }
        out.push_str("[dev-dependencies]\n");
        let _ = writeln!(out, "{new_dep_line}");
        return out;
    };

    let mut out = String::with_capacity(existing.len() + 96);
    for (j, &l) in lines.iter().enumerate() {
        out.push_str(l);
        out.push('\n');
        if j == header_idx {
            let _ = writeln!(out, "{new_dep_line}");
        }
    }
    if !existing.ends_with('\n') {
        out.pop();
    }
    out
}

/// Ensure `[dev-dependencies]` carries an `autumn-web` entry with the
/// `test-support` feature, which enables `TestDb` (the shared Postgres
/// testcontainer that generated `TestApp`-based integration tests use).
///
/// `autumn-web` is intentionally left out of `test-support` in
/// `[dependencies]` — production builds must not pull in the
/// `testcontainers`/`testcontainers-modules` dependency tree that the feature
/// enables. Cargo unifies features across every declaration of the same
/// dependency in the build graph, so a *dev*-only entry is enough to light up
/// `TestDb` for `cargo test` while release builds stay lean.
///
/// Reuses [`ensure_autumn_web_feature_status_in_section`] for the "there's
/// already an `autumn-web` entry in `[dev-dependencies]`" case, so every
/// declaration shape that function understands for `[dependencies]` (inline,
/// dotted-key `autumn-web.workspace = true`, multiline `[dev-dependencies.autumn-web]`
/// subtable, renamed/aliased dep) is handled here too, instead of a
/// less-capable reimplementation. Only the "no `autumn-web` entry yet" case is
/// bespoke: unlike `[dependencies]` (which every `autumn new` project already
/// declares `autumn-web` in), a fresh project's `[dev-dependencies]` has no
/// `autumn-web` line at all, so this inserts one. Its source mirrors whatever
/// `[dependencies]` uses (crates.io version, `workspace = true`, `path`, or
/// `git`) via [`detect_dependencies_autumn_web_source`] -- Cargo requires
/// every declaration of a dependency to unify to one source across build
/// targets, so defaulting to a crates.io version unconditionally would break
/// `cargo` entirely for any project that inherits `autumn-web` from the
/// workspace or a local path/git checkout.
///
/// Idempotent: a second call is a no-op once the feature is present.
#[must_use]
pub fn ensure_dev_dependency_test_support(existing: &str, autumn_version: &str) -> String {
    let (updated, found) =
        ensure_autumn_web_feature_status_in_section(existing, "test-support", "dev-dependencies");
    if found {
        return updated;
    }

    let feature_quoted = "\"test-support\"";
    let source = detect_dependencies_autumn_web_source(existing)
        .unwrap_or_else(|| format!("version = \"{autumn_version}\""));
    let new_dep_line = format!("autumn-web = {{ {source}, features = [{feature_quoted}] }}");
    let lines: Vec<&str> = existing.lines().collect();

    let Some(header_idx) = lines
        .iter()
        .position(|l| is_section_header(l.trim(), "dev-dependencies"))
    else {
        // No [dev-dependencies] section. `autumn new` always writes one, so only a hand-edited
        // Cargo.toml lands here.
        let mut out = existing.to_owned();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push('\n');
        }
        out.push_str("[dev-dependencies]\n");
        let _ = writeln!(out, "{new_dep_line}");
        return out;
    };

    // The section exists without an `autumn-web` line: insert one after the header.
    let mut out = String::with_capacity(existing.len() + 96);
    for (j, &l) in lines.iter().enumerate() {
        out.push_str(l);
        out.push('\n');
        if j == header_idx {
            let _ = writeln!(out, "{new_dep_line}");
        }
    }
    if !existing.ends_with('\n') {
        out.pop();
    }
    out
}

/// TOML keys that determine *where* a dependency resolves from. Cargo
/// unifies every declaration of a given dependency name to a single source
/// across build targets, so if `[dependencies]` and `[dev-dependencies]`
/// disagree on any of these, `cargo` refuses to build at all ("Dependency
/// 'autumn-web' has different source paths depending on the build target").
pub(super) const SOURCE_KEYS: &[&str] = &[
    "workspace",
    "path",
    "git",
    "branch",
    "tag",
    "rev",
    "registry",
];

pub(super) fn is_source_key(key: &str) -> bool {
    SOURCE_KEYS.contains(&key)
}

/// Split `s` on top-level commas, ignoring commas nested inside a quoted
/// string or a `[...]`/`{...}` value (e.g. a `features = [...]` list).
pub(super) fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut depth = 0i32;
    let mut in_str = false;
    for (i, c) in s.char_indices() {
        match c {
            '"' => in_str = !in_str,
            '[' | '{' if !in_str => depth += 1,
            ']' | '}' if !in_str => depth -= 1,
            ',' if !in_str && depth == 0 => {
                parts.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts
}

/// True iff `text` declares `package = "<target>"` -- either as one field
/// of a `{ ... }` inline table (e.g. `aw = { package = "autumn-web", ... }`)
/// or as a bare `key = value` line (the multiline subtable form, e.g. a
/// `[dependencies.aw]` body's `package = "autumn-web"` line).
///
/// Tolerant of any amount of TOML whitespace around `=` on either side --
/// TOML permits none, one, or many spaces there, so a literal substring
/// check for one specific spacing (`package = "..."` or `package="..."`)
/// silently misses forms like `package= "..."` or `package ="..."`. Also
/// tolerant of TOML's single-quoted literal-string form (`package =
/// 'autumn-web'`), which Cargo accepts identically to a double-quoted one.
/// The *key* may likewise be quoted (`"package" = "autumn-web"` is valid
/// TOML that Cargo treats as the same key), so quote characters are stripped
/// from the key exactly as they already are from the value — otherwise a
/// properly-renamed dependency would be missed by the rename gate.
///
/// Visible to `generate`: also called from `generate::auth`'s `ensure_autumn_web_*_feature`
/// helpers, which must not treat a `[dependencies.autumn_web]` subtable as the
/// framework dependency unless it actually renames the package this way — Cargo
/// does not normalize `-`/`_` in a dependency table key itself (confirmed via
/// `cargo metadata`: `[dependencies.async_trait]` with no `package` key fails
/// to resolve, suggesting the hyphenated name instead of aliasing to it).
pub(in crate::generate) fn declares_package(text: &str, target: &str) -> bool {
    let body = match (text.find('{'), text.rfind('}')) {
        (Some(open), Some(close)) if close > open => &text[open + 1..close],
        _ => text,
    };
    split_top_level_commas(body).into_iter().any(|part| {
        part.split_once('=').is_some_and(|(k, v)| {
            k.trim().trim_matches(['"', '\'']) == "package"
                && v.trim().trim_matches(['"', '\'']) == target
        })
    })
}

/// Pull the source-defining keys (see [`SOURCE_KEYS`]) out of a run of
/// `key = value` pairs, joined back into a single `key = value, ...`
/// fragment. Returns `None` only when `pairs` has no `version` and no
/// source key at all (i.e. the dependency can't be found).
///
/// `registry` is special-cased: unlike `workspace`/`path`/`git`, a registry
/// alone doesn't pin a resolvable dependency -- Cargo still requires an
/// explicit `version` alongside it (confirmed via `cargo metadata --offline`:
/// dropping `version` from a registry dep reports "was specified without
/// a path, git repository, version, or workspace dependency"), so `version`
/// is mirrored too whenever `registry` is present.
///
/// When there's no source key at all (a plain `{ version = "...", features
/// = [...] }` table), the existing `version` requirement is mirrored on its
/// own rather than returning `None` -- a caller that fell back to its own
/// version instead would produce two different requirements for the same
/// crate (e.g. an existing `autumn-web = "0.5"` pin vs. the CLI's current
/// `0.6`), which Cargo's resolver rejects outright when the ranges don't
/// overlap (confirmed via `cargo metadata`: "failed to select a version").
pub(super) fn extract_source_keys<'a>(pairs: impl Iterator<Item = &'a str>) -> Option<String> {
    let items: Vec<(&str, &str)> = pairs
        .filter_map(|part| {
            let (key, value) = part.split_once('=')?;
            Some((key.trim(), value.trim()))
        })
        .collect();

    let mut found: Vec<String> = items
        .iter()
        .filter(|(key, _)| is_source_key(key))
        .map(|(key, value)| format!("{key} = {value}"))
        .collect();

    let version = items.iter().find(|(key, _)| *key == "version");

    if found.iter().any(|f| f.starts_with("registry"))
        && let Some((_, value)) = version
    {
        found.insert(0, format!("version = {value}"));
    }

    if found.is_empty() {
        return version.map(|(_, value)| format!("version = {value}"));
    }
    Some(found.join(", "))
}

/// Extract the source keys from an inline-table `autumn-web = { ... }` line.
pub(super) fn extract_source_from_inline_table(line: &str) -> Option<String> {
    let open = line.find('{')?;
    let close = line.rfind('}')?;
    if close <= open {
        return None;
    }
    extract_source_keys(split_top_level_commas(&line[open + 1..close]).into_iter())
}

/// Extract the source keys from the body lines of a `[dependencies.autumn-web]`
/// multiline subtable.
pub(super) fn extract_source_from_subtable_lines(lines: &[&str]) -> Option<String> {
    extract_source_keys(
        lines
            .iter()
            .map(|l| l.split_once('#').map_or(*l, |(code, _)| code).trim())
            .filter(|l| !l.is_empty()),
    )
}

/// Extract the version literal from a plain-string `<dep_name> = "x.y.z"`
/// declaration (no inline table), so it can be mirrored the same way an
/// explicit `version = "..."` key is. Recognizes both of TOML's string
/// forms -- double-quoted (`"x.y.z"`) and single-quoted literal
/// (`'x.y.z'`) -- since Cargo accepts either.
pub(super) fn extract_plain_string_version(line: &str, dep_name: &str) -> Option<String> {
    let rest = line.trim().strip_prefix(dep_name)?.trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    let rest = rest.split('#').next().unwrap_or(rest).trim();
    let is_quoted = rest.len() >= 2
        && ((rest.starts_with('"') && rest.ends_with('"'))
            || (rest.starts_with('\'') && rest.ends_with('\'')));
    is_quoted.then(|| format!("version = {rest}"))
}

/// Like [`detect_dependencies_autumn_web_source`], but for an arbitrary
/// dependency name instead of always `autumn-web`. Doesn't handle a
/// renamed/aliased dependency -- see [`ensure_dep_feature_status_in_section`]
/// for why that stays specific to `autumn-web`.
///
/// Returns `None` when `[dependencies]` has no `<dep_name>` entry at all, or
/// declares it as a plain crates.io dependency with no other source keys and
/// no explicit `version` either (i.e. nothing at all to mirror).
pub(super) fn detect_dependencies_source(existing: &str, dep_name: &str) -> Option<String> {
    let lines: Vec<&str> = existing.lines().collect();
    let mut in_section = false;
    // Dotted `<dep_name>.<key>` lines, collected before filtering: `version` and `registry`
    // can sit on separate lines in any order, and `extract_source_keys` needs them together.
    let mut dotted_pairs: Vec<String> = Vec::new();

    // Pass 1: inline or dotted-key form directly under `[dependencies]`.
    for &line in &lines {
        let trimmed = line.trim();
        if is_section_header(trimmed, "dependencies") {
            in_section = true;
            continue;
        }
        if in_section && is_section_boundary(trimmed, "dependencies") {
            in_section = false;
            continue;
        }
        if !in_section || trimmed.starts_with('#') {
            continue;
        }
        let after_ws = line.trim_start();
        let Some(rest) = after_ws.strip_prefix(dep_name) else {
            continue;
        };
        if let Some(dotted) = rest.strip_prefix('.') {
            // <dep_name>.workspace = true / <dep_name>.path = "..." / etc.
            let code = dotted.split_once('#').map_or(dotted, |(before, _)| before);
            if let Some((key, value)) = code.split_once('=') {
                dotted_pairs.push(format!("{} = {}", key.trim(), value.trim()));
            }
            continue;
        }
        if rest.starts_with(|c: char| c != '=' && !c.is_whitespace()) {
            // A different dependency sharing this prefix -- keep scanning.
            continue;
        }
        if let Some(version) = extract_plain_string_version(line, dep_name) {
            return Some(version);
        }
        return extract_source_from_inline_table(line);
    }

    if !dotted_pairs.is_empty() {
        return extract_source_keys(dotted_pairs.iter().map(String::as_str));
    }

    // Pass 2: multiline `[dependencies.<dep_name>]` subtable form.
    let subtable_key = format!("[dependencies.{dep_name}]");
    let section_start = lines
        .iter()
        .position(|l| l.trim().split('#').next().unwrap_or("").trim() == subtable_key)
        .map(|p| p + 1)?;
    let section_end = lines[section_start..]
        .iter()
        .position(|l| {
            let t = l.trim();
            t.starts_with('[') && !t.is_empty()
        })
        .map_or(lines.len(), |p| section_start + p);
    extract_source_from_subtable_lines(&lines[section_start..section_end])
}

/// Detect the source (`workspace = true`, `path = "..."`, `git = "..."`,
/// `version = "..."`, etc.) that `[dependencies]` declares for `autumn-web`,
/// so a freshly inserted `[dev-dependencies]` entry can mirror it instead of
/// defaulting to the CLI's own `version = ...`. See [`SOURCE_KEYS`] for why
/// mismatched sources break the build, and [`extract_source_keys`] for why
/// even a plain crates.io version needs mirroring (not just workspace/path/
/// git/registry): a stale or pinned `[dependencies]` requirement that
/// doesn't overlap the CLI's version makes Cargo's resolver fail too.
///
/// Returns `None` only when `[dependencies]` has no `autumn-web` entry at
/// all, in which case the caller should fall back to an explicit
/// `version = ...`.
pub(super) fn detect_dependencies_autumn_web_source(existing: &str) -> Option<String> {
    if let Some(source) = detect_dependencies_source(existing, "autumn-web") {
        return Some(source);
    }

    // Not under the literal key: look for a renamed dep (`aw = { package = "autumn-web", ... }`
    // or dotted `aw.package = ...`), or its path/git/workspace source would be lost.
    let lines: Vec<&str> = existing.lines().collect();
    let mut in_section = false;
    // Dotted `autumn_web.<key>` lines, trusted only once a `.package = "autumn-web"` line
    // confirms the alias: an unrelated crate could also be importable as `autumn_web`.
    let mut alias_dotted_pairs: Vec<String> = Vec::new();
    let mut alias_confirmed = false;

    for &line in &lines {
        let trimmed = line.trim();
        if is_section_header(trimmed, "dependencies") {
            in_section = true;
            continue;
        }
        if in_section && is_section_boundary(trimmed, "dependencies") {
            in_section = false;
            continue;
        }
        if !in_section || trimmed.starts_with('#') {
            continue;
        }
        let after_ws = line.trim_start();
        if after_ws.strip_prefix("autumn-web").is_some() {
            // The literal key -- already covered by detect_dependencies_source above.
            continue;
        }
        let Some((key, val)) = after_ws.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let (alias, dotted_sub) = key
            .split_once('.')
            .map_or((key, None), |(b, r)| (b, Some(r)));
        if alias.replace('-', "_") != "autumn_web" {
            continue;
        }
        let val_code = val.split('#').next().unwrap_or(val).trim();
        let Some(sub) = dotted_sub else {
            // Inline form: autumn_web = { package = "autumn-web", ... }.
            if declares_package(val_code, "autumn-web") {
                return extract_source_from_inline_table(line);
            }
            continue;
        };
        // Dotted form (`autumn_web.package = "autumn-web"`, `autumn_web.path = ...`). Cargo
        // accepts either TOML quote.
        if sub == "package" && val_code.trim_matches(['"', '\'']) == "autumn-web" {
            alias_confirmed = true;
        }
        alias_dotted_pairs.push(format!("{sub} = {val_code}"));
    }

    if alias_confirmed {
        return extract_source_keys(alias_dotted_pairs.iter().map(String::as_str));
    }

    // `[dependencies.autumn_web]` subtable whose body declares `package =
    // "autumn-web"` -- the table-key form of a renamed dep (mirrors
    // `ensure_autumn_web_feature_status_in_section`'s Pass 2b).
    let section_start =
        find_section_start_with_autumn_web_package(&lines, "[dependencies.autumn_web]")?;
    let section_end = lines[section_start..]
        .iter()
        .position(|l| {
            let t = l.trim();
            t.starts_with('[') && !t.is_empty()
        })
        .map_or(lines.len(), |p| section_start + p);
    extract_source_from_subtable_lines(&lines[section_start..section_end])
}

/// Scan `lines` for a section header matching `key` (after stripping inline TOML comments)
/// whose body contains a `package = "autumn-web"` key.  Returns the index of the first body
/// line when found, so the caller can pass it directly to `add_feature_to_deps_section`.
pub(super) fn find_section_start_with_autumn_web_package(
    lines: &[&str],
    key: &str,
) -> Option<usize> {
    for (i, &line) in lines.iter().enumerate() {
        let key_part = line.trim().split('#').next().unwrap_or("").trim();
        if key_part != key {
            continue;
        }
        let section_start = i + 1;
        let section_end = lines[section_start..]
            .iter()
            .position(|l| {
                let t = l.trim();
                t.starts_with('[') && !t.is_empty()
            })
            .map_or(lines.len(), |p| section_start + p);
        let has_pkg = lines[section_start..section_end].iter().any(|l| {
            let code = l.split_once('#').map_or(*l, |(b, _)| b);
            declares_package(code, "autumn-web")
        });
        if has_pkg {
            return Some(section_start);
        }
    }
    None
}

/// Add `feature` to a `[dependencies.autumn-web]` section starting at `section_start`.
pub(super) fn add_feature_to_deps_section(
    lines: &[&str],
    section_start: usize,
    existing: &str,
    feature: &str,
    feature_quoted: &str,
) -> String {
    let section_end = lines[section_start..]
        .iter()
        .position(|l| {
            let t = l.trim();
            t.starts_with('[') && !t.is_empty()
        })
        .map_or(lines.len(), |p| section_start + p);

    if lines[section_start..section_end].iter().any(|l| {
        let line_code = l.split_once('#').map_or(*l, |(before, _)| before);
        line_code.contains(feature_quoted)
    }) {
        return existing.to_owned();
    }

    for (j, &sect_line) in lines[section_start..section_end].iter().enumerate() {
        if sect_line.trim_start().starts_with("features") {
            return splice_feature_at(
                lines,
                section_start + j,
                &rewrite_features_line(sect_line, feature),
                sect_line,
                feature_quoted,
                existing.ends_with('\n'),
            );
        }
    }

    let feat_line = format!("features = [{feature_quoted}]");
    let mut out = String::with_capacity(existing.len() + feat_line.len() + 2);
    for (k, &l) in lines.iter().enumerate() {
        if k == section_end {
            out.push_str(&feat_line);
            out.push('\n');
        }
        out.push_str(l);
        out.push('\n');
    }
    if section_end == lines.len() {
        out.push_str(&feat_line);
        out.push('\n');
    }
    if !existing.ends_with('\n') && out.ends_with('\n') {
        out.pop();
    }
    out
}

/// Append `feature` to a standalone `features = [...]` TOML line.
pub(super) fn rewrite_features_line(line: &str, feature: &str) -> String {
    let feature_quoted = format!("\"{feature}\"");
    if let Some(open) = line.find('[')
        && let Some(close_rel) = line[open..].find(']')
    {
        let abs_end = open + close_rel;
        let body = &line[open + 1..abs_end];
        let body_trimmed = body.trim();
        let separator = if body_trimmed.is_empty() {
            ""
        } else if body_trimmed.ends_with(',') {
            " "
        } else {
            ", "
        };
        return format!(
            "{}{}{}{}",
            &line[..abs_end],
            separator,
            feature_quoted,
            &line[abs_end..]
        );
    }
    line.to_owned()
}

/// Rewrite a single `autumn-web = …` TOML line to include `feature`.
pub(super) fn rewrite_dep_with_feature(line: &str, dep_name: &str, feature: &str) -> String {
    let feature_quoted = format!("\"{feature}\"");
    let trimmed = line.trim();

    // Form 1: <dep_name> = "x.y.z" or 'x.y.z' (Cargo accepts both quotes), optional trailing
    // comment.
    if let Some(rest) = trimmed.strip_prefix(dep_name) {
        let rest = rest.trim_start_matches([' ', '=', '\t']);
        if let Some(quote) = rest.chars().next().filter(|&c| c == '"' || c == '\'') {
            let value_str = rest.split('#').next().unwrap_or(rest).trim_end();
            if let Some(version) = value_str
                .strip_prefix(quote)
                .and_then(|r| r.strip_suffix(quote))
            {
                let indent_len = line.len() - line.trim_start().len();
                let indent = &line[..indent_len];
                return format!(
                    "{indent}{dep_name} = {{ version = {quote}{version}{quote}, features = [{feature_quoted}] }}"
                );
            }
        }
    }

    // Below, only the code before any `#` counts, so a comment such as `# features = []` is
    // never edited in place of the real value.
    let (code, comment) = line
        .split_once('#')
        .map_or((line, String::new()), |(c, rest)| (c, format!("#{rest}")));

    // Form 2/3: <dep_name> = { ... features = [...] ... }
    if let Some(open) = code.find("features")
        && let Some(bracket_start) = code[open..].find('[')
    {
        let abs_start = open + bracket_start;
        if let Some(bracket_end_rel) = code[abs_start..].find(']') {
            let abs_end = abs_start + bracket_end_rel;
            let body = &code[abs_start + 1..abs_end];
            let body_trimmed = body.trim();
            let separator = if body_trimmed.is_empty() {
                ""
            } else if body_trimmed.ends_with(',') {
                " "
            } else {
                ", "
            };
            return format!(
                "{}{}{}{}{}",
                &code[..abs_end],
                separator,
                feature_quoted,
                &code[abs_end..],
                comment
            );
        }
    }

    // Form 2b: <dep_name> = { version = "x.y.z" } with no features key: insert one before `}`.
    if let Some(close) = code.rfind('}') {
        let before = code[..close].trim_end();
        let after = &code[close..];
        return format!("{before}, features = [{feature_quoted}]{after}{comment}");
    }

    line.to_owned()
}

/// True iff `trimmed` is the TOML section header `[section]`, with or without
/// a trailing inline comment (e.g. `[dependencies] # shared deps`).
pub(super) fn is_section_header(trimmed: &str, section: &str) -> bool {
    let header = format!("[{section}]");
    trimmed == header
        || (trimmed.starts_with(&header) && trimmed[header.len()..].trim_start().starts_with('#'))
}

/// True iff `trimmed` is a TOML table header that ends a scan of `section`'s
/// body -- i.e. a `[...]` header other than a `[<section>.subtable]`, which is
/// still part of the parent section rather than a new sibling table.
pub(super) fn is_section_boundary(trimmed: &str, section: &str) -> bool {
    trimmed.starts_with('[') && !trimmed.starts_with(&format!("[{section}."))
}
