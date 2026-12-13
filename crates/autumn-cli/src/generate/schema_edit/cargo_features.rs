//! Add and remove `autumn-web` features in `Cargo.toml`.

use super::cargo_deps::{
    declares_package, ensure_autumn_web_feature_status, find_section_start_with_autumn_web_package,
    is_section_boundary, is_section_header, rewrite_features_line,
};

// ── Cargo.toml: feature injection ────────────────────────────────────────

/// Rewrite `lines` so that a feature is added at or near `feat_idx`.
///
/// Split a TOML line into its value portion and any trailing inline comment
/// (`# ...`).  The split point is the first `#` that is not inside a
/// double-quoted string.  Returns `(value, comment)` where `comment` is
/// empty when there is no inline comment.
pub(super) fn split_toml_inline_comment(s: &str) -> (&str, &str) {
    let mut in_string = false;
    let mut prev_was_backslash = false;
    for (i, c) in s.char_indices() {
        if in_string {
            if c == '\\' && !prev_was_backslash {
                prev_was_backslash = true;
                continue;
            } else if c == '"' && !prev_was_backslash {
                in_string = false;
            }
        } else if c == '"' {
            in_string = true;
        } else if c == '#' {
            return (&s[..i], &s[i..]);
        }
        prev_was_backslash = false;
    }
    (s, "")
}

/// If `new_feat_line != original_line` the single-line `features = [...]` was
/// already rewritten; just splice it in. Otherwise the array is multiline:
/// scan forward for the closing `]` and insert a new entry before it.
pub(super) fn splice_feature_at(
    lines: &[&str],
    feat_idx: usize,
    new_feat_line: &str,
    original_line: &str,
    feature_quoted: &str,
    ends_with_newline: bool,
) -> String {
    let mut out = String::with_capacity(lines.len() * 40);
    if new_feat_line == original_line {
        let close_idx = lines[feat_idx..]
            .iter()
            .position(|l| {
                // Strip a trailing TOML comment before comparing so that
                // `] # framework features` is recognised as the closing bracket.
                l.trim()
                    .split_once('#')
                    .map_or_else(|| l.trim(), |(before, _)| before.trim())
                    == "]"
            })
            .map_or(feat_idx, |p| feat_idx + p);
        let indent = lines
            .get(feat_idx + 1)
            .filter(|l| !l.trim().is_empty() && l.trim() != "]")
            .map_or("    ", |l| &l[..l.len() - l.trim_start().len()]);
        let new_entry = format!("{indent}{feature_quoted},");
        for (k, &l) in lines.iter().enumerate() {
            if k == close_idx {
                out.push_str(&new_entry);
                out.push('\n');
                out.push_str(l);
            } else if k + 1 == close_idx && k > feat_idx {
                // The last item needs a trailing comma before the new entry. Put it before any
                // inline `# comment`, where TOML would ignore it.
                let (code, comment) = split_toml_inline_comment(l);
                let code_trimmed = code.trim_end();
                if !code_trimmed.is_empty() && !code_trimmed.ends_with(',') {
                    out.push_str(code_trimmed);
                    out.push(',');
                    if !comment.is_empty() {
                        out.push(' ');
                        out.push_str(comment.trim_start());
                    }
                } else {
                    out.push_str(l);
                }
            } else {
                out.push_str(l);
            }
            out.push('\n');
        }
    } else {
        for (k, &l) in lines.iter().enumerate() {
            out.push_str(if k == feat_idx { new_feat_line } else { l });
            out.push('\n');
        }
    }
    if !ends_with_newline {
        out.pop();
    }
    out
}

/// Add `feature` to a multiline inline TOML table for `autumn-web`
/// (e.g. `autumn-web = {\n  ...\n}`).
///
/// Returns `None` if the table is malformed (no closing `}`).
/// Returns `Some(out)` with the (possibly modified) complete document otherwise.
pub(super) fn add_feature_to_multiline_inline_table(
    lines: &[&str],
    open_idx: usize,
    existing: &str,
    feature: &str,
    feature_quoted: &str,
) -> Option<String> {
    let close_idx = lines[open_idx + 1..]
        .iter()
        .position(|l| l.trim_start().starts_with('}'))
        .map(|p| open_idx + 1 + p)?;

    if lines[open_idx..=close_idx].iter().any(|l| {
        let line_code = l.split_once('#').map_or(*l, |(before, _)| before);
        line_code.contains(feature_quoted)
    }) {
        return Some(existing.to_owned());
    }

    for (j, &sec_line) in lines[open_idx + 1..close_idx].iter().enumerate() {
        if sec_line.trim_start().starts_with("features") {
            return Some(splice_feature_at(
                lines,
                open_idx + 1 + j,
                &rewrite_features_line(sec_line, feature),
                sec_line,
                feature_quoted,
                existing.ends_with('\n'),
            ));
        }
    }

    let indent = lines[close_idx]
        .chars()
        .take_while(char::is_ascii_whitespace)
        .collect::<String>();
    let new_feat = format!("{indent}features = [{feature_quoted}],");

    // Ensure the last entry before `}` has a trailing comma (required between inline-table
    // entries).
    let last_entry_idx = lines[open_idx + 1..close_idx]
        .iter()
        .rposition(|l| !l.trim().is_empty())
        .map(|p| open_idx + 1 + p);

    let mut out = String::with_capacity(existing.len() + 32);
    for (k, &l) in lines.iter().enumerate() {
        if k == close_idx {
            out.push_str(&new_feat);
            out.push('\n');
        }
        if Some(k) == last_entry_idx && !l.trim_end().ends_with(',') {
            out.push_str(l.trim_end());
            out.push(',');
        } else {
            out.push_str(l);
        }
        out.push('\n');
    }
    if !existing.ends_with('\n') {
        out.pop();
    }
    Some(out)
}

/// Handle the dotted key form `<dep_name>.* = ...` inside a dependency
/// section (`[dependencies]` or `[dev-dependencies]`, per `section`).
///
/// Looks for an existing `<dep_name>.features` key in the section to splice
/// into; if none is found, inserts one immediately after `dep_line_idx`.
pub(super) fn patch_dotted_dep(
    lines: &[&str],
    dep_line_idx: usize,
    existing: &str,
    dep_name: &str,
    feature: &str,
    feature_quoted: &str,
    section: &str,
) -> String {
    let section_end = lines[dep_line_idx + 1..]
        .iter()
        .position(|l| is_section_boundary(l.trim(), section))
        .map_or(lines.len(), |p| dep_line_idx + 1 + p);

    if lines[dep_line_idx..section_end].iter().any(|l| {
        let line_code = l.split_once('#').map_or(*l, |(before, _)| before);
        // Require `<dep_name>.` exactly, so `tokio-util` does not count as evidence for `tokio`.
        line_code
            .trim_start()
            .strip_prefix(dep_name)
            .is_some_and(|rest| rest.starts_with('.'))
            && line_code.contains(feature_quoted)
    }) {
        return existing.to_owned();
    }

    let features_key = format!("{dep_name}.features");
    for (j, &sec_line) in lines[dep_line_idx..section_end].iter().enumerate() {
        if sec_line.trim_start().starts_with(&features_key) {
            let new_line = rewrite_features_line(sec_line, feature);
            let mut out = String::with_capacity(existing.len() + 32);
            for (k, &l) in lines.iter().enumerate() {
                out.push_str(if k == dep_line_idx + j { &new_line } else { l });
                out.push('\n');
            }
            if !existing.ends_with('\n') {
                out.pop();
            }
            return out;
        }
    }

    let new_feat = format!("{features_key} = [{feature_quoted}]");
    let mut out = String::with_capacity(existing.len() + new_feat.len() + 2);
    for (k, &l) in lines.iter().enumerate() {
        out.push_str(l);
        out.push('\n');
        if k == dep_line_idx {
            out.push_str(&new_feat);
            out.push('\n');
        }
    }
    if !existing.ends_with('\n') {
        out.pop();
    }
    out
}

/// Ensure the `autumn-web` dependency in `Cargo.toml` includes `feature`.
///
/// Handles four common forms of the dependency declaration:
///
///   1. `autumn-web = "x.y.z"` → `autumn-web = { version = "x.y.z", features = ["mail"] }`
///   2. `autumn-web = { version = "x.y.z" }` → adds `features = ["mail"]`
///   3. `autumn-web = { ..., features = ["other"] }` → appends `"mail"` to the list
///   4. `[dependencies.autumn-web]` section with a separate `features` key (multiline form)
///
/// Idempotent: a second call with the same feature is a no-op.
/// Returns `existing` unchanged when the `autumn-web` dep cannot be found.
#[must_use]
pub fn ensure_autumn_web_feature(existing: &str, feature: &str) -> String {
    ensure_autumn_web_feature_status(existing, feature).0
}

/// Inverse of [`ensure_autumn_web_feature`] (`autumn destroy`, issue #1048),
/// scoped to `[dependencies]`.
///
/// Removes `feature` from `autumn-web`'s `features = [...]` list, in
/// whichever of the four shapes [`ensure_autumn_web_feature`] can add it to:
/// single-line inline table, dotted key (`autumn-web.features = [...]`),
/// multiline inline table, or a `[dependencies.autumn-web]` subtable. Only
/// the single-line inline-table case can collapse: when removing `feature`
/// empties the list and `version` is the only other key, the whole entry
/// collapses back to a bare string, restoring the pre-generate declaration
/// byte-for-byte — the other three shapes only ever lose the one list entry
/// (or the now-empty `features` line/key), since their surrounding
/// structure may predate `generate` entirely and destroy never restructures
/// content it didn't itself add.
///
/// A no-op for an entry `feature` doesn't currently list — destroy only
/// reverses what `generate` itself would have written. A renamed/aliased
/// `autumn-web` dependency (`autumn_web = { package = "autumn-web", ... }` or
/// `[dependencies.autumn_web]`) is resolved to its actual key first (issue
/// #1048 PR review) — [`ensure_autumn_web_feature_status_in_section`] adds
/// features there too, so destroy must look under the same key it did.
///
/// [`ensure_autumn_web_feature_status_in_section`]: super::cargo_deps::ensure_autumn_web_feature_status_in_section
#[must_use]
pub fn remove_autumn_web_feature(existing: &str, feature: &str) -> String {
    let dep_key = resolve_autumn_web_dep_key(existing, "dependencies");
    remove_dep_feature_in_section(existing, dep_key, feature, "dependencies", true)
}

/// Inverse of [`ensure_dev_dependency_test_support`] (`autumn destroy`,
/// issue #1048), scoped to `[dev-dependencies]`.
///
/// Unlike [`remove_autumn_web_feature`], a fresh project's
/// `[dev-dependencies]` never has a prior `autumn-web` entry —
/// [`ensure_dev_dependency_test_support`] always *inserts* a brand-new line.
/// So when removing `feature` empties its features list, the whole line is
/// deleted outright rather than collapsed to a bare string.
///
/// A no-op for any other declaration shape, mirroring
/// [`remove_autumn_web_feature`].
///
/// [`ensure_dev_dependency_test_support`]: super::cargo_deps::ensure_dev_dependency_test_support
#[must_use]
pub fn remove_autumn_web_dev_dependency_feature(existing: &str, feature: &str) -> String {
    let dep_key = resolve_autumn_web_dep_key(existing, "dev-dependencies");
    remove_dep_feature_in_section(existing, dep_key, feature, "dev-dependencies", false)
}

/// Which literal identifier `autumn-web`'s dependency entry uses in
/// `section` — either the plain crate name, or an importable alias declared
/// with an explicit `package = "autumn-web"` (mirrors the alias detection in
/// [`ensure_autumn_web_feature_status_in_section`], whose Pass 1 "else"
/// branch and Pass 2b add features under exactly these two alias shapes:
/// `autumn_web = { package = "autumn-web", ... }` and
/// `[<section>.autumn_web]` with `package = "autumn-web"` inside).
///
/// [`remove_dep_feature_in_section`] previously always searched for the
/// literal `"autumn-web"` key, so a project using either alias shape kept
/// its generator-added feature forever — `destroy` located no matching line
/// and silently made no edit (issue #1048 PR review).
///
/// Falls back to the literal key when no dependency entry is found at all —
/// `remove_dep_feature_in_section` is already a no-op in that case.
///
/// [`ensure_autumn_web_feature_status_in_section`]: super::cargo_deps::ensure_autumn_web_feature_status_in_section
pub(super) fn resolve_autumn_web_dep_key(existing: &str, section: &str) -> &'static str {
    let lines: Vec<&str> = existing.lines().collect();
    let mut in_section = false;
    for &line in &lines {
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
        if let Some(rest) = after_ws.strip_prefix("autumn-web") {
            if rest.starts_with('.') || rest.trim_start().starts_with('=') {
                return "autumn-web";
            }
            continue;
        }
        let Some((key, val)) = after_ws.split_once('=') else {
            continue;
        };
        let key_trimmed = key.trim();
        let alias = key_trimmed
            .split_once('.')
            .map_or(key_trimmed, |(base, _)| base);
        if alias.replace('-', "_") == "autumn_web" && declares_package(val, "autumn-web") {
            return "autumn_web";
        }
    }

    let literal_subtable_key = format!("[{section}.autumn-web]");
    if lines
        .iter()
        .any(|l| l.trim().split('#').next().unwrap_or("").trim() == literal_subtable_key)
    {
        return "autumn-web";
    }
    let renamed_subtable_key = format!("[{section}.autumn_web]");
    if find_section_start_with_autumn_web_package(&lines, &renamed_subtable_key).is_some() {
        return "autumn_web";
    }

    "autumn-web"
}

/// How a single-line dependency declaration should be rewritten once a
/// feature has been removed from its `features = [...]` array.
pub(super) enum FeatureRemovalEdit {
    /// Keep the line, with this new full text.
    Replace(String),
    /// Delete the line entirely.
    Delete,
    /// Leave the file completely unchanged — either `feature` wasn't found,
    /// or the shape doesn't confidently invert.
    Unchanged,
}

/// Shared implementation behind [`remove_autumn_web_feature`] and
/// [`remove_autumn_web_dev_dependency_feature`]. See their docs for the two
/// `collapse_to_bare` behaviours.
///
/// Beyond the single-line inline-table shape [`parse_feature_removal`]
/// handles, this also inverts the dotted-key (`<dep_name>.features =
/// [...]`), multiline inline-table, and `[<section>.<dep_name>]` subtable
/// forms [`ensure_autumn_web_feature_status_in_section`] can add a feature
/// to (issue #1048 PR review) — `generate mailer`/`channel --ws` otherwise
/// left the feature behind forever in a hand-maintained `Cargo.toml` using
/// one of those shapes. Each of those three only ever edits the `features`
/// line itself, never collapsing or restructuring the surrounding
/// declaration — unlike the single-line case, that structure may predate
/// `generate` entirely, so only what `generate` itself would have inserted
/// (an entry in the list) is reverted.
///
/// [`ensure_autumn_web_feature_status_in_section`]: super::cargo_deps::ensure_autumn_web_feature_status_in_section
pub(super) fn remove_dep_feature_in_section(
    existing: &str,
    dep_name: &str,
    feature: &str,
    section: &str,
    collapse_to_bare: bool,
) -> String {
    let feature_quoted = format!("\"{feature}\"");
    let lines: Vec<&str> = existing.lines().collect();
    let dotted_features_key = format!("{dep_name}.features");
    let mut in_section = false;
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

        if line.trim_start().starts_with(&dotted_features_key)
            && let Some((new_line, now_empty)) =
                remove_feature_from_features_line(line, &feature_quoted)
        {
            return if now_empty {
                remove_single_line(&lines, i, existing.ends_with('\n'))
            } else {
                splice_single_line(&lines, i, &new_line, existing.ends_with('\n'))
            };
        }

        let edit = parse_feature_removal(line, dep_name, &feature_quoted, collapse_to_bare);
        match edit {
            FeatureRemovalEdit::Replace(new_line) => {
                return splice_single_line(&lines, i, &new_line, existing.ends_with('\n'));
            }
            FeatureRemovalEdit::Delete => {
                return remove_single_line(&lines, i, existing.ends_with('\n'));
            }
            FeatureRemovalEdit::Unchanged => {
                if let Some(result) = remove_feature_from_open_multiline_inline_table(
                    &lines,
                    i,
                    existing,
                    dep_name,
                    &feature_quoted,
                ) {
                    return result;
                }
            }
        }
    }

    // Pass 2: multiline subtable form `[<section>.<dep_name>]`.
    let subtable_key = format!("[{section}.{dep_name}]");
    for (i, &line) in lines.iter().enumerate() {
        let key_part = line.trim().split('#').next().unwrap_or("").trim();
        if key_part != subtable_key {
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
        if let Some(result) = remove_feature_from_deps_section(
            &lines,
            section_start,
            section_end,
            existing,
            &feature_quoted,
        ) {
            return result;
        }
    }

    existing.to_owned()
}

/// Remove `feature_quoted` from a standalone `key = [...]` TOML line
/// (inverse of [`rewrite_features_line`]). `None` if the line has no
/// bracketed array, or it doesn't list `feature_quoted`. Otherwise returns
/// the rewritten line and whether the array is now empty.
pub(super) fn remove_feature_from_features_line(
    line: &str,
    feature_quoted: &str,
) -> Option<(String, bool)> {
    let open = line.find('[')?;
    let close_rel = line[open..].find(']')?;
    let abs_end = open + close_rel;
    let body = &line[open + 1..abs_end];
    let items: Vec<&str> = body
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if !items.contains(&feature_quoted) {
        return None;
    }
    let remaining: Vec<&str> = items
        .into_iter()
        .filter(|it| *it != feature_quoted)
        .collect();
    let now_empty = remaining.is_empty();
    let new_line = format!(
        "{}{}{}",
        &line[..=open],
        remaining.join(", "),
        &line[abs_end..]
    );
    Some((new_line, now_empty))
}

/// If `lines[open_idx]` opens a multiline inline-table declaration for
/// `dep_name` (`<dep_name> = {` with no closing `}` on the same line),
/// removes `feature_quoted` from its `features = [...]` entry — inverse of
/// [`add_feature_to_multiline_inline_table`]. Only edits the `features`
/// line; never collapses the surrounding table, since it may predate
/// `generate` entirely. `None` if `lines[open_idx]` isn't that opening
/// shape, no closing `}` is found, no `features` line exists inside the
/// block, or that line doesn't list `feature_quoted`.
pub(super) fn remove_feature_from_open_multiline_inline_table(
    lines: &[&str],
    open_idx: usize,
    existing: &str,
    dep_name: &str,
    feature_quoted: &str,
) -> Option<String> {
    let after_ws = lines[open_idx].trim_start();
    let rest = after_ws.strip_prefix(dep_name)?;
    let rest = rest.trim_start().strip_prefix('=')?;
    let rest = rest.trim_start().strip_prefix('{')?;
    if rest.contains('}') {
        return None; // closes on the same line -- not the multiline form.
    }
    let close_idx = lines[open_idx + 1..]
        .iter()
        .position(|l| l.trim_start().starts_with('}'))
        .map(|p| open_idx + 1 + p)?;
    remove_feature_from_deps_section(lines, open_idx + 1, close_idx, existing, feature_quoted)
}

/// Remove `feature_quoted` from a `features = [...]` line found inside
/// `lines[section_start..section_end)` (a multiline inline-table body or a
/// `[<section>.<dep_name>]` subtable body). Only that one line is ever
/// changed — every other key in the span is left untouched. `None` if no
/// `features` line is found there, or it doesn't list `feature_quoted`.
pub(super) fn remove_feature_from_deps_section(
    lines: &[&str],
    section_start: usize,
    section_end: usize,
    existing: &str,
    feature_quoted: &str,
) -> Option<String> {
    for (j, &sect_line) in lines[section_start..section_end].iter().enumerate() {
        if !sect_line.trim_start().starts_with("features") {
            continue;
        }
        let idx = section_start + j;
        let (new_line, now_empty) = remove_feature_from_features_line(sect_line, feature_quoted)?;
        return Some(if now_empty {
            remove_single_line(lines, idx, existing.ends_with('\n'))
        } else {
            splice_single_line(lines, idx, &new_line, existing.ends_with('\n'))
        });
    }
    None
}

/// Find the `features` key inside an inline-table `body` (e.g.
/// `version = "1", default-features = false, features = ["mail"]`), as a
/// whole key — not a substring match that a plain `body.find("features")`
/// would also hit inside `default-features` when that key comes first
/// (issue #1048 PR review: `default-features = false, features = ["mail"]`
/// would otherwise truncate `before_features` mid-word at `default-` and
/// rewrite the dependency into invalid TOML). Requires the match to be
/// preceded by the body start or a non-identifier character, and followed
/// by optional whitespace then `=`.
pub(super) fn find_features_key(body: &str) -> Option<usize> {
    let mut search_from = 0;
    while let Some(rel) = body[search_from..].find("features") {
        let idx = search_from + rel;
        let is_key_start = idx == 0
            || !matches!(body.as_bytes()[idx - 1], b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-');
        let is_key_end = body[idx + "features".len()..].trim_start().starts_with('=');
        if is_key_start && is_key_end {
            return Some(idx);
        }
        search_from = idx + "features".len();
    }
    None
}

/// Parse `line` as `{indent}{dep_name} = { ...features = [...] ... }` and
/// decide how to rewrite it once `feature_quoted` is removed from the
/// features array. Returns [`FeatureRemovalEdit::Unchanged`] whenever the
/// line doesn't match that exact single-line inline-table shape, or doesn't
/// currently list the feature.
pub(super) fn parse_feature_removal(
    line: &str,
    dep_name: &str,
    feature_quoted: &str,
    collapse_to_bare: bool,
) -> FeatureRemovalEdit {
    let after_ws = line.trim_start();
    let indent = &line[..line.len() - after_ws.len()];
    let Some(rest) = after_ws.strip_prefix(dep_name) else {
        return FeatureRemovalEdit::Unchanged;
    };
    let Some(rest) = rest.trim_start().strip_prefix('=') else {
        return FeatureRemovalEdit::Unchanged;
    };
    let Some(rest) = rest.trim_start().strip_prefix('{') else {
        return FeatureRemovalEdit::Unchanged;
    };
    let Some(body_end) = rest.rfind('}') else {
        return FeatureRemovalEdit::Unchanged;
    };
    let body = rest[..body_end].trim();
    let Some(features_kw) = find_features_key(body) else {
        return FeatureRemovalEdit::Unchanged;
    };
    let before_features = body[..features_kw].trim().trim_end_matches(',').trim();
    let after_kw = &body[features_kw + "features".len()..];
    let Some(bracket_open) = after_kw.find('[') else {
        return FeatureRemovalEdit::Unchanged;
    };
    let Some(bracket_close) = after_kw.find(']') else {
        return FeatureRemovalEdit::Unchanged;
    };
    if bracket_close < bracket_open {
        return FeatureRemovalEdit::Unchanged;
    }
    let list_body = &after_kw[bracket_open + 1..bracket_close];
    let after_list = after_kw[bracket_close + 1..]
        .trim()
        .trim_start_matches(',')
        .trim();
    let items: Vec<&str> = list_body
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if !items.contains(&feature_quoted) {
        return FeatureRemovalEdit::Unchanged;
    }
    let remaining: Vec<&str> = items.into_iter().filter(|s| *s != feature_quoted).collect();

    if !remaining.is_empty() {
        let sep = if before_features.is_empty() { "" } else { ", " };
        let after_sep = if after_list.is_empty() { "" } else { ", " };
        return FeatureRemovalEdit::Replace(format!(
            "{indent}{dep_name} = {{ {before_features}{sep}features = [{}]{after_sep}{after_list} }}",
            remaining.join(", "),
        ));
    }

    if collapse_to_bare {
        if !after_list.is_empty() {
            return FeatureRemovalEdit::Unchanged;
        }
        if let Some(v) = before_features
            .strip_prefix("version")
            .map(str::trim_start)
            .and_then(|r| r.strip_prefix('='))
        {
            return FeatureRemovalEdit::Replace(format!("{indent}{dep_name} = {}", v.trim()));
        }
        // Another key remains (a renamed dep's `package`, `default-features = false`).
        // Collapsing to a bare string would drop it, so remove only the `features` key.
        if before_features.is_empty() {
            return FeatureRemovalEdit::Unchanged;
        }
        return FeatureRemovalEdit::Replace(format!(
            "{indent}{dep_name} = {{ {before_features} }}"
        ));
    }

    FeatureRemovalEdit::Delete
}

/// Replace line `idx` with `new_line`, preserving the file's trailing-newline status.
pub(in crate::generate) fn splice_single_line(
    lines: &[&str],
    idx: usize,
    new_line: &str,
    ends_with_newline: bool,
) -> String {
    let mut out = String::with_capacity(lines.len() * 24 + new_line.len());
    for (i, &l) in lines.iter().enumerate() {
        out.push_str(if i == idx { new_line } else { l });
        out.push('\n');
    }
    if !ends_with_newline {
        out.pop();
    }
    out
}

/// Remove line `idx` entirely, preserving the file's trailing-newline status.
pub(in crate::generate) fn remove_single_line(
    lines: &[&str],
    idx: usize,
    ends_with_newline: bool,
) -> String {
    let mut out = String::with_capacity(lines.len() * 24);
    for (i, &l) in lines.iter().enumerate() {
        if i == idx {
            continue;
        }
        out.push_str(l);
        out.push('\n');
    }
    if !ends_with_newline && out.ends_with('\n') {
        out.pop();
    }
    out
}
