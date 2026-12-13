//! Edit `main.rs`: module declarations, the routes list and the seed binary.

/// Add `mod <name>;` declarations to `src/main.rs` and route entries to the
/// `routes![...]` macro invocation, in a single pass.
///
/// Idempotent: existing `mod` declarations and route entries are preserved,
/// and adding the same set twice is a no-op.
#[must_use]
pub fn update_main_rs(existing: &str, mods: &[&str], route_entries: &[String]) -> String {
    let with_mods = ensure_mods(existing, mods);
    ensure_routes_entries(&with_mods, route_entries)
}

/// Insert `mod <name>;` lines near the top of `main.rs`, preserving any that
/// already exist.
///
/// ⚡ Bolt optimization: Pre-allocates string buffer based on mod count
/// and writes sequentially instead of creating intermediate vectors of strings.
pub(super) fn ensure_mods(existing: &str, mods: &[&str]) -> String {
    use std::fmt::Write;
    let mut needed: Vec<&str> = mods
        .iter()
        .copied()
        .filter(|m| !has_mod_declaration(existing, m))
        .collect();
    if needed.is_empty() {
        return existing.to_owned();
    }
    needed.sort_unstable();
    let mut block = String::with_capacity(needed.len() * 15);
    for (i, m) in needed.iter().enumerate() {
        if i > 0 {
            block.push('\n');
        }
        write!(block, "mod {m};").unwrap();
    }

    // `mod` items must follow any crate-level inner attributes and `//!` docs, or Rust
    // rejects the file.
    let split = existing
        .lines()
        .position(|l| {
            let t = l.trim_start();
            !t.is_empty() && !t.starts_with("//!") && !t.starts_with("#![")
            // `# ! [...]` written with whitespace is not recognized.
        })
        .unwrap_or_else(|| existing.lines().count());

    if split == 0 {
        return format!("{block}\n\n{existing}");
    }

    let mut out = String::with_capacity(existing.len() + block.len() + 4);
    let lines: Vec<&str> = existing.lines().collect();
    for line in &lines[..split] {
        out.push_str(line);
        out.push('\n');
    }
    out.push_str(&block);
    out.push('\n');
    if split < lines.len() {
        out.push('\n');
        for line in &lines[split..] {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !existing.ends_with('\n') && out.ends_with('\n') {
        out.pop();
    }
    out
}

pub(super) fn has_mod_declaration(existing: &str, name: &str) -> bool {
    let needles = [format!("mod {name};"), format!("pub mod {name};")];
    existing
        .lines()
        .map(str::trim)
        .any(|line| needles.iter().any(|n| line == n))
}

/// Inverse of [`ensure_mods`] (`autumn destroy`, issue #1048).
///
/// Removes each `mod <name>;` line (the bare, private form `ensure_mods`
/// inserts) for a name in `names`, then collapses any run of blank lines the
/// removal leaves behind down to at most one, and drops a leading blank line
/// at the very start of the file — restoring the file exactly as it was
/// before any of those declarations were added.
///
/// Unlike [`remove_mod_declaration`] (a resource's own `pub mod` entry in
/// `src/models/mod.rs`), this targets `src/main.rs`'s shared infrastructure
/// module names (`models`, `schema`, `repositories`, `routes`, …). The
/// caller is responsible for only passing names whose backing module no
/// longer exists on disk — these declarations are shared by every
/// generated resource, not owned by one.
///
/// [`remove_mod_declaration`]: super::remove_mod_declaration
#[must_use]
pub fn remove_main_mod_declarations(existing: &str, names: &[&str]) -> String {
    let lines: Vec<&str> = existing.lines().collect();
    let patterns: Vec<String> = names.iter().map(|n| format!("mod {n};")).collect();
    let matches_any = |line: &str| patterns.iter().any(|p| line.trim() == p);
    if !lines.iter().any(|l| matches_any(l)) {
        return existing.to_owned();
    }
    let kept: Vec<&str> = lines.into_iter().filter(|l| !matches_any(l)).collect();

    let mut collapsed: Vec<&str> = Vec::with_capacity(kept.len());
    for line in kept {
        if line.trim().is_empty() && collapsed.last().is_some_and(|l: &&str| l.trim().is_empty()) {
            continue;
        }
        collapsed.push(line);
    }
    while collapsed.first().is_some_and(|l| l.trim().is_empty()) {
        collapsed.remove(0);
    }

    let mut out = collapsed.join("\n");
    if existing.ends_with('\n') && !out.is_empty() {
        out.push('\n');
    }
    out
}

/// Link `src/schema.rs` and `src/models/` into the standalone `src/bin/seed.rs`
/// binary with `#[path]`-qualified `mod` declarations (issues #1718, #2669).
///
/// `autumn seed --count/--model` resolves a model by name through an
/// `inventory` registry. Each `#[autumn_web::model]` submits into that
/// registry. The registry only contains models compiled into the seed binary.
/// `autumn new` emits `src/bin/seed.rs` as a separate `[[bin]]` target. That
/// target links neither `src/main.rs` nor `src/models/`. Without this link,
/// `--model M` returns `unknown model M; available: (none)`.
///
/// The `#[path]` form is required. A bare `mod schema;` inside `src/bin/`
/// resolves to `src/bin/schema.rs`, which does not exist. The attribute points
/// each declaration at the real file under `src/`. Child modules of
/// `models/mod.rs` resolve relative to that file's directory, so no per-model
/// edit is needed.
///
/// A hand-written plain `mod schema;` / `mod models;` (issue #2669) gets the
/// same treatment: the declaration is kept, and the `#[path]` attribute is
/// added above it. A declaration that already carries an attribute (a
/// hand-written `#[path]`, a `#[cfg]`, …) is left untouched.
///
/// Idempotent. [`unlink_models_from_seed_bin`] is the destroy-time inverse.
#[must_use]
pub fn link_models_into_seed_bin(existing: &str) -> String {
    // (module name, full declaration incl. its `#[path]` attribute)
    let entries: [(&str, &str); 2] = [
        ("schema", "#[path = \"../schema.rs\"]\nmod schema;"),
        ("models", "#[path = \"../models/mod.rs\"]\nmod models;"),
    ];
    // A plain `mod schema;` / `mod models;` resolves under `src/bin/`, which has no such
    // file, so give it the `#[path]` attribute (#2669).
    let mut qualified = existing.to_owned();
    for (name, decl) in &entries {
        let attr = decl.split('\n').next().unwrap_or("");
        qualified = qualify_plain_mod(&qualified, name, attr);
    }
    let needed: Vec<&str> = entries
        .iter()
        .filter(|(name, _)| !has_mod_declaration(&qualified, name))
        .map(|(_, decl)| *decl)
        .collect();
    if needed.is_empty() {
        return qualified;
    }
    let block = needed.join("\n");

    // `mod` items must follow crate-level inner attributes and `//!` docs, as in `ensure_mods`.
    let split = qualified
        .lines()
        .position(|l| {
            let t = l.trim_start();
            !t.is_empty() && !t.starts_with("//!") && !t.starts_with("#![")
        })
        .unwrap_or_else(|| qualified.lines().count());

    if split == 0 {
        return format!("{block}\n\n{qualified}");
    }

    let mut out = String::with_capacity(qualified.len() + block.len() + 4);
    let lines: Vec<&str> = qualified.lines().collect();
    for line in &lines[..split] {
        out.push_str(line);
        out.push('\n');
    }
    out.push_str(&block);
    out.push('\n');
    if split < lines.len() {
        out.push('\n');
        for line in &lines[split..] {
            out.push_str(line);
            out.push('\n');
        }
    }
    if !qualified.ends_with('\n') && out.ends_with('\n') {
        out.pop();
    }
    out
}

/// Add the `#[path]` attribute above a hand-written plain `mod <name>;`
/// declaration in `src/bin/seed.rs` (issue #2669).
///
/// A plain `mod schema;` / `mod models;` inside `src/bin/seed.rs` resolves to
/// `src/bin/schema.rs` / `src/bin/models/`, which do not exist — the seed
/// binary fails to compile, and the models stay invisible to `autumn seed`.
/// Inserting the `#[path]` attribute above the existing declaration points it
/// at the real file under `src/` without duplicating the declaration.
///
/// Rules, applied per line:
/// - Only a bare `mod <name>;` or `pub mod <name>;` — the two forms
///   [`has_mod_declaration`] recognises — is qualified.
/// - A declaration that already carries an attribute (a hand-written
///   `#[path]`, a `#[cfg]`, …), even one separated from the declaration by
///   blank lines or comments, is left untouched.
/// - The attribute goes on its own line directly above the declaration,
///   reusing the declaration's indentation. Visibility is preserved.
/// - Idempotent: a qualified declaration carries the canonical attribute, so
///   a second pass finds it and changes nothing.
#[must_use]
pub(super) fn qualify_plain_mod(existing: &str, name: &str, path_attr: &str) -> String {
    let decls = [format!("mod {name};"), format!("pub mod {name};")];
    let lines: Vec<&str> = existing.lines().collect();
    let is_plain = |line: &str| decls.iter().any(|d| line.trim() == *d);
    if !lines
        .iter()
        .enumerate()
        .any(|(i, line)| is_plain(line) && !carries_attribute(&lines, i))
    {
        return existing.to_owned();
    }
    let mut out = String::with_capacity(existing.len() + path_attr.len() + 8);
    for (i, line) in lines.iter().enumerate() {
        if is_plain(line) && !carries_attribute(&lines, i) {
            let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
            out.push_str(&indent);
            out.push_str(path_attr);
            out.push('\n');
        }
        out.push_str(line);
        out.push('\n');
    }
    if !existing.ends_with('\n') && out.ends_with('\n') {
        out.pop();
    }
    out
}

/// Whether the `mod` declaration on `lines[i]` already carries an attribute
/// (`#[path = …]`, `#[cfg(…)]`, …). Such a declaration is not "plain" and is
/// never qualified by [`qualify_plain_mod`].
///
/// Rust attaches an attribute to its item even across intervening blank lines
/// and comments, so the scan skips blank lines and `//` comment lines looking
/// upward: the declaration counts as attribute-carrying only when the first
/// line above that is neither blank nor a comment starts with `#[`. Without
/// the skip, a custom `#[path]` separated from its `mod` by a comment would be
/// treated as plain and get a second, conflicting `#[path]` — and at destroy
/// time the unlinker would remove that canonical block together with the
/// declaration, leaving the original attribute dangling and disconnecting the
/// custom module.
pub(super) fn carries_attribute(lines: &[&str], i: usize) -> bool {
    let mut j = i;
    while j > 0 {
        j -= 1;
        let t = lines[j].trim_start();
        if t.is_empty() || t.starts_with("//") {
            continue;
        }
        return t.starts_with("#[");
    }
    false
}

/// Remove the `#[path]`-qualified `mod schema;` / `mod models;` declarations
/// (private and `pub` forms) that [`link_models_into_seed_bin`] injected into
/// `src/bin/seed.rs`, the destroy-time inverse of that link (issue #1718
/// follow-up).
///
/// `autumn destroy` deletes `src/schema.rs` and `src/models/mod.rs` once the
/// last model's `SchemaTable`/`ModDecl` reverts empty them, so the seed
/// binary's `#[path = "../schema.rs"] mod schema;` /
/// `#[path = "../models/mod.rs"] mod models;` links would then point at missing
/// files and fail `cargo check --bins`. This strips exactly the injected
/// two-line blocks (attribute + `mod` declaration), matched on trimmed content
/// so only this generator's own `#[path]`-qualified form is touched — a
/// hand-written plain `mod schema;` without the injected attribute is left
/// alone. Idempotent: a block already absent is a no-op. Blank lines left at
/// the removal seam are collapsed so the reverted file stays tidy.
///
/// A hand-written plain declaration that linking qualified (issue #2669) is
/// removed as one block too, in both the `mod` and `pub mod` forms: the bare
/// `mod schema;` points at `src/bin/schema.rs`, which does not exist, so
/// keeping it would break `cargo check --bins` exactly like a dangling
/// `#[path]` would. Without the `pub mod` entries, a hand-written
/// `pub mod schema;` qualified at link time would keep its canonical `#[path]`
/// block after the last model is destroyed and fail `cargo check --bins`.
///
/// This is gated by [`Revert::SeedBinLinks`](crate::generate::emit::Revert::SeedBinLinks)'s `owner_dir` (`src/models`) so it
/// only runs when the *last* model is destroyed — destroying one of several
/// models leaves the links in place, matching the surviving `models/mod.rs`.
#[must_use]
pub fn unlink_models_from_seed_bin(existing: &str) -> String {
    // (attribute, declaration) per injected block, private and `pub` (#2669).
    let blocks: [[&str; 2]; 4] = [
        ["#[path = \"../schema.rs\"]", "mod schema;"],
        ["#[path = \"../schema.rs\"]", "pub mod schema;"],
        ["#[path = \"../models/mod.rs\"]", "mod models;"],
        ["#[path = \"../models/mod.rs\"]", "pub mod models;"],
    ];
    let mut lines: Vec<String> = existing.lines().map(str::to_owned).collect();
    for [attr, decl] in blocks {
        let mut i = 0;
        while i + 1 < lines.len() {
            if lines[i].trim() == attr && lines[i + 1].trim() == decl {
                lines.drain(i..i + 2);
            } else {
                i += 1;
            }
        }
    }
    // Collapse runs of blank lines (and drop a leading blank) left where the
    // blocks were removed, so the reverted file matches its pre-link shape.
    let mut out_lines: Vec<String> = Vec::with_capacity(lines.len());
    let mut prev_blank = true; // seed `true` so a leading blank line is dropped
    for line in lines {
        let is_blank = line.trim().is_empty();
        if is_blank && prev_blank {
            continue;
        }
        prev_blank = is_blank;
        out_lines.push(line);
    }
    let mut out = out_lines.join("\n");
    if !out.is_empty() && existing.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// Whether the byte offset `pos` in `text` sits after a `//` on its own line —
/// i.e. the match at `pos` lives inside a line comment (`//`, `///`, or `//!`).
/// Used to skip `routes![` occurrences that appear in comments (e.g. a doc
/// comment explaining the macro) rather than in real code.
///
/// A `//` inside a double-quoted string literal is content, not a comment
/// marker — e.g. the URL in
/// `let url = "https://example.com"; app.routes(routes![index])` must not
/// make the line look commented out. This stays a line-local heuristic: it
/// tracks `"…"` state with `\`-escape handling but does not understand raw
/// strings (`r#"…"#`), char literals containing `"`, or block comments.
pub(super) fn is_on_comment_line(text: &str, pos: usize) -> bool {
    let line_start = text[..pos].rfind('\n').map_or(0, |nl| nl + 1);
    let mut in_string = false;
    let mut chars = text[line_start..pos].chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if in_string => {
                // Skip the escaped character so `\"` doesn't end the string.
                chars.next();
            }
            '"' => in_string = !in_string,
            '/' if !in_string && chars.peek() == Some(&'/') => return true,
            _ => {}
        }
    }
    false
}

/// Locate the body span (byte offsets, exclusive of the enclosing
/// `routes![`/`]`) of the *first* `routes![ ... ]` macro invocation in
/// `existing`, skipping occurrences on comment lines (a doc comment such as
/// `//! routes![...]` must not be edited — injecting entries there breaks
/// compilation). Returns `None` if there is no non-comment `routes![` or its
/// brackets are unmatched. Shared by every function that reads or rewrites the
/// `routes![...]` body so the bracket-scan logic lives in exactly one place.
pub(super) fn find_routes_body_range(existing: &str) -> Option<(usize, usize)> {
    let mut search_from = 0;
    let start = loop {
        let pos = search_from + existing[search_from..].find("routes![")?;
        if !is_on_comment_line(existing, pos) {
            break pos;
        }
        search_from = pos + "routes![".len();
    };
    let body_start = start + "routes![".len();
    // Find the matching closing bracket. The macro body cannot contain a
    // raw `]` outside of nested `[ ... ]`, so we just track depth.
    let mut depth: usize = 1;
    let bytes = existing.as_bytes();
    let mut i = body_start;
    while i < bytes.len() {
        match bytes[i] {
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            _ => {}
        }
        i += 1;
    }
    if depth != 0 {
        return None;
    }
    Some((body_start, i))
}

/// Insert each entry into the body of the *first* `routes![ ... ]` macro
/// invocation. Skips entries already present.
pub(super) fn ensure_routes_entries(existing: &str, entries: &[String]) -> String {
    let Some((body_start, body_end)) = find_routes_body_range(existing) else {
        return existing.to_owned();
    };
    let body = &existing[body_start..body_end];
    let new_body = augment_routes_body(body, entries);
    let mut out = String::with_capacity(existing.len() + new_body.len());
    out.push_str(&existing[..body_start]);
    out.push_str(&new_body);
    out.push_str(&existing[body_end..]);
    out
}

/// Remove every entry in the *first* `routes![ ... ]` macro invocation whose
/// identifier starts with `prefix`. A no-op (returns `existing` unchanged)
/// if there is no `routes![...]` or no entry matches.
///
/// Used by generators that regenerate a resource whose route set can change
/// between runs (e.g. `autumn generate channel <Name> --force` switching
/// from the SSE transport's routes to the WS transport's) — call this
/// before [`update_main_rs`] so stale entries referencing functions the
/// regenerated file no longer defines are not left dangling in `main.rs`.
#[must_use]
pub fn remove_routes_entries_with_prefix(existing: &str, prefix: &str) -> String {
    let Some((body_start, body_end)) = find_routes_body_range(existing) else {
        return existing.to_owned();
    };
    let body = &existing[body_start..body_end];
    let original_entries: Vec<&str> = body
        .split([',', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let kept: Vec<&str> = original_entries
        .iter()
        .copied()
        .filter(|s| !s.starts_with(prefix))
        .collect();
    if kept.len() == original_entries.len() {
        return existing.to_owned();
    }
    let indent = leading_indent(body);
    let mut new_body = String::with_capacity(body.len());
    for entry in &kept {
        new_body.push_str(&indent);
        new_body.push_str(entry);
        new_body.push_str(",\n");
    }
    let mut out = String::with_capacity(existing.len());
    out.push_str(&existing[..body_start]);
    out.push_str(&new_body);
    out.push_str(&existing[body_end..]);
    out
}

/// Inverse of [`augment_routes_body`] (`autumn destroy`, issue #1048).
///
/// Removes exactly `entries` from the first `routes![ ... ]` invocation and
/// restores the pre-existing entries' original layout — byte-identically
/// when they were on one line (the common case: a fresh `autumn new`
/// project's `routes![index, hello, hello_name]`), since `augment_routes_body`
/// only ever *appends* after existing content and never reformats it, so the
/// text preceding the first entry being removed is exactly what preceded
/// this generate call.
///
/// A no-op (returns `existing` unchanged) if there's no `routes![...]`, or if
/// NONE of `entries` is present any more (already destroyed). Removes
/// whichever of `entries` ARE currently present when only some are — e.g.
/// the user hand-removed one of this resource's routes before running
/// `destroy` — rather than abandoning the whole cleanup and leaving the
/// rest dangling (issue #1048 PR review): a route this resource's own file
/// deletion is about to orphan must not survive just because a sibling
/// entry from the same call was already gone.
#[must_use]
pub fn remove_routes_entries(existing: &str, entries: &[String]) -> String {
    if entries.is_empty() {
        return existing.to_owned();
    }
    let Some((body_start, body_end)) = find_routes_body_range(existing) else {
        return existing.to_owned();
    };
    let body = &existing[body_start..body_end];
    let present_entries: Vec<String> = body
        .split([',', '\n'])
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    if !entries.iter().any(|e| present_entries.contains(e)) {
        return existing.to_owned();
    }
    let kept: Vec<&String> = present_entries
        .iter()
        .filter(|e| !entries.contains(e))
        .collect();

    // Kept entries keep their original formatting up to where this call's first removed entry
    // begins; that prefix shows whether the original list spanned lines. Find it from the token
    // spans, not `body.find(e)`, which would also match a kept entry with `e` as a prefix
    // (`routes::posts::index` vs `routes::posts::index_all`).
    let spans = entry_spans(body);
    let first_removed_at = entries
        .iter()
        .filter_map(|e| {
            spans
                .iter()
                .find(|(_, _, text)| text == e)
                .map(|(start, ..)| *start)
        })
        .min()
        .unwrap_or(body.len());
    let original_segment = &body[..first_removed_at];
    let original_core = original_segment.trim_end_matches([' ', '\t', '\n', ',']);
    let multiline = original_core.contains('\n');

    let new_body = if multiline {
        let indent = leading_indent(body);
        let mut out = String::with_capacity(body.len());
        for entry in &kept {
            out.push_str(&indent);
            out.push_str(entry);
            out.push_str(",\n");
        }
        out
    } else {
        kept.iter()
            .map(|s| s.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };

    let mut out = String::with_capacity(existing.len());
    out.push_str(&existing[..body_start]);
    out.push_str(&new_body);
    out.push_str(&existing[body_end..]);
    out
}

/// Parse `body` into `(start, end, trimmed_text)` byte spans of each
/// comma/newline-delimited entry, so callers can locate an entry's actual
/// token occurrence rather than a raw substring search (which can match
/// inside a different, unrelated entry that has it as a textual prefix).
pub(super) fn entry_spans(body: &str) -> Vec<(usize, usize, &str)> {
    let mut spans = Vec::new();
    let mut offset = 0usize;
    for piece in body.split_inclusive([',', '\n']) {
        let piece_start = offset;
        offset += piece.len();
        let trimmed = piece.trim_matches([',', '\n', ' ', '\t', '\r']);
        if trimmed.is_empty() {
            continue;
        }
        let Some(inner_offset) = piece.find(trimmed) else {
            continue;
        };
        let start = piece_start + inner_offset;
        spans.push((start, start + trimmed.len(), trimmed));
    }
    spans
}

pub(super) fn augment_routes_body(body: &str, entries: &[String]) -> String {
    let existing_entries: Vec<String> = body
        .split([',', '\n'])
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    let mut to_add: Vec<&String> = entries
        .iter()
        .filter(|e| !existing_entries.iter().any(|ex| ex == e.as_str()))
        .collect();
    if to_add.is_empty() {
        return body.to_owned();
    }
    let mut seen = std::collections::HashSet::new();
    to_add.retain(|s| seen.insert(s.as_str()));

    let indent = leading_indent(body);
    let trimmed = body.trim_end_matches([' ', '\t']);
    let prefix = if trimmed.is_empty() || trimmed.ends_with(',') || trimmed.ends_with('\n') {
        ""
    } else {
        ","
    };
    let mut out = String::with_capacity(body.len() + to_add.len() * 32);
    out.push_str(trimmed);
    out.push_str(prefix);
    for entry in to_add {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&indent);
        out.push_str(entry);
        out.push(',');
    }
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// Return the indent (spaces/tabs) of the most-indented non-blank line in
/// `body`. Falls back to 12 spaces (the default for a `routes![]` block
/// nested inside a builder chain inside `async fn main()`).
pub(super) fn leading_indent(body: &str) -> String {
    body.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            l.chars()
                .take_while(|c| *c == ' ' || *c == '\t')
                .collect::<String>()
        })
        .max_by_key(String::len)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "            ".to_owned())
}
