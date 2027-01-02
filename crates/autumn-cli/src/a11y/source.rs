//! Per-file scans, cfg-off modules and `html!` blocks.

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::str::FromStr as _;

use super::analysis::analyze_block;
use super::calls::cfg_is_off;
use super::gates::gate_ends;
use super::markup::parse_nodes;
use super::route_cfg::inner_cfg_is_off;
use super::routes::{FnDecl, collect_fns, span_of};
use super::scanner::{CrateFeatures, Scan};

/// Tokenize one source string and analyze every `html!` block within it. No
/// `cfg` predicate is decided.
#[cfg(test)]
pub(super) fn scan_source(src: &str, file: &str, scan: &mut Scan) {
    scan_source_with(src, file, None, scan);
}

/// Tokenize one source string and analyze every `html!` block within it,
/// with `cfg(feature = "…")` read against `features`.
pub(super) fn scan_source_with(
    src: &str,
    file: &str,
    features: Option<&BTreeSet<String>>,
    scan: &mut Scan,
) {
    let Ok(stream) = TokenStream::from_str(src) else {
        return;
    };
    find_html_blocks(&stream, file, scan);
    let gates = gate_ends(&stream);
    let trees: Vec<TokenTree> = stream.into_iter().collect();
    collect_fns(&trees, file, features, &gates, &mut scan.fns);
}

/// Scan a file that a `cfg` takes out of the build. Its findings stay, but
/// no route reaches them, and it declares no function.
pub(super) fn scan_off_source(src: &str, file: &str, scan: &mut Scan) {
    let Ok(stream) = TokenStream::from_str(src) else {
        return;
    };
    find_html_blocks(&stream, file, scan);
    let trees: Vec<TokenTree> = stream.into_iter().collect();
    if !trees.is_empty() {
        scan.fns
            .push(FnDecl::excluded(file, span_of(&trees, 0, trees.len())));
    }
}

/// The module files that a `cfg` that is off takes out of the build.
///
/// A file is out when its `#![cfg(…)]` is off. It is also out when each
/// `mod name;` that declares it is under a `cfg` that is off, or is in a file
/// that is out.
/// A `mod` with a `#[path]` attribute is not followed.
pub(super) fn off_module_files(
    files: &[PathBuf],
    crates: &mut CrateFeatures<'_>,
) -> BTreeSet<PathBuf> {
    let mut self_off = BTreeSet::new();
    // Each child module file: each parent file, and whether its `mod` is off.
    let mut parents_of: HashMap<PathBuf, Vec<(PathBuf, bool)>> = HashMap::new();
    for file in files {
        let Ok(src) = std::fs::read_to_string(file) else {
            continue;
        };
        let Ok(stream) = TokenStream::from_str(&src) else {
            continue;
        };
        let trees: Vec<TokenTree> = stream.into_iter().collect();
        let features = crates.for_file(file).cloned();
        if inner_cfg_is_off(&trees, features.as_ref()) {
            self_off.insert(file.clone());
        }
        let dir = module_dir(file);
        for (name, off) in out_of_line_mods(&trees, features.as_ref()) {
            for child in [
                dir.join(format!("{name}.rs")),
                dir.join(&name).join("mod.rs"),
            ] {
                parents_of
                    .entry(child)
                    .or_default()
                    .push((file.clone(), off));
            }
        }
    }
    let mut memo = HashMap::new();
    files
        .iter()
        .filter(|file| module_is_off(file, &self_off, &parents_of, &mut memo))
        .cloned()
        .collect()
}

/// Whether the module file `file` is out of the build. It is out when its own
/// `#![cfg(…)]` is off, or when it has declarations and each one is off or
/// sits in a file that is out.
pub(super) fn module_is_off(
    file: &PathBuf,
    self_off: &BTreeSet<PathBuf>,
    parents_of: &HashMap<PathBuf, Vec<(PathBuf, bool)>>,
    memo: &mut HashMap<PathBuf, bool>,
) -> bool {
    if self_off.contains(file) {
        return true;
    }
    if let Some(&off) = memo.get(file) {
        return off;
    }
    // A module cycle is not valid Rust. Read the file as live while it is open.
    memo.insert(file.clone(), false);
    let off = parents_of.get(file).is_some_and(|parents| {
        parents
            .iter()
            .all(|(parent, gated)| *gated || module_is_off(parent, self_off, parents_of, memo))
    });
    memo.insert(file.clone(), off);
    off
}

/// The directory that holds the files of the modules that `file` declares.
/// A crate root (`lib.rs`, `main.rs`, `build.rs`, a file in `bin/`,
/// `examples/` or `benches/`) and a `mod.rs` use their own directory.
/// Another file `a/b.rs` uses `a/b/`.
pub(super) fn module_dir(file: &Path) -> PathBuf {
    let dir = file.parent().unwrap_or_else(|| Path::new(""));
    let stem = file
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("");
    let parent = dir.file_name().and_then(|name| name.to_str()).unwrap_or("");
    if matches!(stem, "mod" | "lib" | "main" | "build")
        || matches!(parent, "bin" | "examples" | "benches")
    {
        dir.to_path_buf()
    } else {
        dir.join(stem)
    }
}

/// Each `mod name;` at the top level of `trees`, and whether a `cfg` on it
/// is off for `features`. A `mod` with a `#[path]` attribute is left out.
pub(super) fn out_of_line_mods(
    trees: &[TokenTree],
    features: Option<&BTreeSet<String>>,
) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut off = false;
    let mut has_path = false;
    let mut i = 0;
    while i < trees.len() {
        match &trees[i] {
            TokenTree::Punct(p) if p.as_char() == '#' => {
                if let Some(TokenTree::Group(attr)) = trees.get(i + 1)
                    && attr.delimiter() == Delimiter::Bracket
                {
                    off |= cfg_is_off(attr, features);
                    has_path |= matches!(attr.stream().into_iter().next(),
                        Some(TokenTree::Ident(id)) if id == "path");
                    i += 2;
                    continue;
                }
            }
            TokenTree::Ident(id)
                if *id == "mod"
                    && matches!(trees.get(i + 2), Some(TokenTree::Punct(p)) if p.as_char() == ';') =>
            {
                if let Some(TokenTree::Ident(name)) = trees.get(i + 1)
                    && !has_path
                {
                    out.push((name.to_string(), off));
                }
                (off, has_path) = (false, false);
                i += 3;
                continue;
            }
            // The end of an item: its attributes do not reach further.
            TokenTree::Punct(p) if p.as_char() == ';' => (off, has_path) = (false, false),
            TokenTree::Group(g) if g.delimiter() == Delimiter::Brace => {
                (off, has_path) = (false, false);
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// Recursively walk a token stream, analyzing each `html! { … }` macro body and
/// descending into every group so nested `html!` invocations (e.g. spliced into
/// another block) are found too. `html_lazy!` holds the same markup.
pub(super) fn find_html_blocks(stream: &TokenStream, file: &str, scan: &mut Scan) {
    let trees: Vec<TokenTree> = stream.clone().into_iter().collect();
    let mut i = 0;
    while i < trees.len() {
        // A `#[cfg(test)]` item is not shipped markup: a defect in it is test
        // data (#1934). Skip the whole item.
        if is_cfg_test_attr(&trees, i) {
            i = skip_cfg_test_item(&trees, i + 2);
            continue;
        }
        if let TokenTree::Ident(ident) = &trees[i]
            && (*ident == "html" || *ident == "html_lazy")
            && matches!(trees.get(i + 1), Some(TokenTree::Punct(p)) if p.as_char() == '!')
            && let Some(TokenTree::Group(group)) = trees.get(i + 2)
        {
            let body: Vec<TokenTree> = group.stream().into_iter().collect();
            // A JSX-style `html!` (e.g. Yew) is a different macro: the maud parser
            // would read `<button></button>` as an empty `button`, a false
            // `button-name`. maud never uses angle-bracket tags.
            if looks_like_jsx(&body) {
                i += 3;
                continue;
            }
            let nodes = parse_nodes(&body);
            scan.html_blocks += 1;
            analyze_block(&nodes, file, scan);
            find_html_blocks(&group.stream(), file, scan);
            i += 3;
            continue;
        }
        if let TokenTree::Group(group) = &trees[i] {
            find_html_blocks(&group.stream(), file, scan);
        }
        i += 1;
    }
}

/// Whether `trees[i]` begins a `#[cfg(test)]` outer attribute — a `#` punct
/// immediately followed by a `[cfg(test)]` bracket group. Such an attribute
/// precedes a test-only item whose body is scaffolding the scanner must not
/// descend into (issue #1934). Matching is deliberately precise (`cfg` then a
/// parenthesized single `test` ident): it never fires on `#[cfg(not(test))]`
/// (production code) or `#[cfg(feature = "…")]`, so it can only ever exclude a
/// genuine test item.
pub(super) fn is_cfg_test_attr(trees: &[TokenTree], i: usize) -> bool {
    let Some(TokenTree::Punct(p)) = trees.get(i) else {
        return false;
    };
    if p.as_char() != '#' {
        return false;
    }
    let Some(TokenTree::Group(g)) = trees.get(i + 1) else {
        return false;
    };
    if g.delimiter() != Delimiter::Bracket {
        return false;
    }
    let inner: Vec<TokenTree> = g.stream().into_iter().collect();
    matches!(inner.first(), Some(TokenTree::Ident(id)) if *id == "cfg")
        && matches!(
            inner.get(1),
            Some(TokenTree::Group(paren))
                if paren.delimiter() == Delimiter::Parenthesis
                    && is_single_test_ident(&paren.stream())
        )
}

/// Whether a token stream is exactly the single ident `test` (the body of a
/// `cfg(test)` predicate).
pub(super) fn is_single_test_ident(stream: &TokenStream) -> bool {
    let trees: Vec<TokenTree> = stream.clone().into_iter().collect();
    trees.len() == 1 && matches!(&trees[0], TokenTree::Ident(id) if *id == "test")
}

/// Advance past a `#[cfg(test)]`-annotated item without descending into its
/// body, starting at `start` (the token just past the attribute's bracket
/// group). The item body is the first top-level brace group (`mod tests { … }`,
/// `fn … { … }`); a body-less item (`#[cfg(test)] use …;`) ends at its `;`.
/// Not descending into that brace is the whole point — any `html!` markup
/// inside is intentionally excluded from the scan.
pub(super) fn skip_cfg_test_item(trees: &[TokenTree], start: usize) -> usize {
    let mut i = start;
    while i < trees.len() {
        match &trees[i] {
            TokenTree::Group(g) if g.delimiter() == Delimiter::Brace => return i + 1,
            TokenTree::Punct(p) if p.as_char() == ';' => return i + 1,
            _ => i += 1,
        }
    }
    i
}

/// Whether an `html!` body is JSX/Yew-style angle-bracket markup rather than
/// maud. Detection keys ONLY on token pairs that maud never emits but that every
/// JSX/Yew element carries: a closing tag `</…>` (a `<` immediately followed by
/// `/`) or a self-closing tag `<…/>` (a `/` immediately followed by `>`). maud
/// markup uses `{}`/`;`, never angle-bracket tags, so neither pair can appear in
/// valid maud. A bare `<`/`>` is NOT treated as JSX: it is an ordinary Rust
/// comparison inside a control head (`@if count < limit { … }`, `@if a > b { … }`),
/// and misreading it as JSX would skip — and thus stop analyzing — the entire
/// `html!` body. A JSX body is skipped rather than parsed as maud, which would
/// drop the angle brackets and misread `<button></button>` as an empty maud
/// `button` (a false `button-name`). When in doubt we do NOT classify as JSX: a
/// missed check on non-maud markup is acceptable, disabling the scanner on valid
/// maud is not.
pub(super) fn looks_like_jsx(trees: &[TokenTree]) -> bool {
    for (idx, tree) in trees.iter().enumerate() {
        let TokenTree::Punct(p) = tree else {
            continue;
        };
        let next_is =
            |c: char| matches!(trees.get(idx + 1), Some(TokenTree::Punct(q)) if q.as_char() == c);
        match p.as_char() {
            // `</…>` — a closing tag. maud never emits `<` followed by `/`.
            '<' if next_is('/') => return true,
            // `<…/>` — a self-closing tag. maud never emits `/` followed by `>`.
            '/' if next_is('>') => return true,
            _ => {}
        }
    }
    false
}
