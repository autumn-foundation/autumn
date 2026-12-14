//! Crate-import gate: a Rust fence in the reader-facing docs must not import a
//! crate the reader's app does not depend on, when `autumn_web` re-exports it.
//!
//! `autumn new` writes a `Cargo.toml` with `autumn-web`, `maud` and
//! `diesel_migrations`. A fence that says `use scoped_futures::ScopedFutureExt;`
//! fails in that app with `E0432: unresolved import`, against the reader's
//! own file, although the framework hands them the same crate at
//! `autumn_web::reexports::scoped_futures`. `scripts/check-docs-symbols.sh`
//! gates `autumn_web::…` paths and leaves third-party roots alone, so nothing
//! caught this. The first run found 17 such imports on 9 pages, six of them
//! on the transactions page, where every `db.tx` closure needs the trait.
//!
//! # Truth set
//!
//! The crates `pub use`d in `autumn_web::reexports`
//! (`crates/autumn-web/src/lib.rs`), minus the crates a reader is told to add:
//! the dependencies of the `autumn new` manifest
//! (`crates/autumn-cli/src/templates/Cargo.toml.tmpl`), any key under a
//! `[…dependencies]` table in a `toml` fence of the corpus, and any
//! `cargo add <crate>` in the corpus. `getting-started.md` tells the reader
//! to add `diesel`, `diesel-async` and `serde`, so a fence that uses them is
//! not reported. A crate no page tells the reader to add is reported.
//!
//! An announcement reaches the pages of its own audience. The `skills/` pages
//! are read by an agent that also reads the guides, so every announcement
//! counts for them. A guide reader never sees `skills/`, so an announcement
//! there does not count for the other pages: `skills/autumn-web/SKILL.md`
//! was the only page that told anyone to add `validator`, and the forms
//! guide derived `Validate` with no word about it.
//!
//! # Release lines
//!
//! A dependency line a `toml` fence hands the reader for a re-exported crate
//! must be semver-compatible with the workspace's requirement
//! (`[workspace.dependencies]` in the root `Cargo.toml`). An app on another
//! release of `validator` derives another `Validate` trait, and
//! `ChangesetForm` rejects its form; the same holds for any re-exported type
//! the app hands back to the framework.
//!
//! # Derives
//!
//! A derive names its crate without a path. `#[derive(Validate)]` expands to
//! `impl ::validator::Validate`, so it fails with `E0433: cannot find
//! `validator` in the crate root` in an app that only has `autumn-web`, even
//! though the prelude brings the `Validate` name into scope. The re-export
//! path cannot help, because the expansion names the crate root. A fence that
//! derives one of [`DERIVES`] names that crate, unless the fence points the
//! derive at the re-export (`#[validate(crate = "autumn_web::reexports::validator")]`).
//!
//! # Corpus
//!
//! The reader-facing pages, as [`super::routes::corpus`] lists them, so the
//! scope cannot drift from the sibling gates', less the versioned release
//! migration guides (`docs/migrations/0.8.0.md`): each records an upgrade to
//! a release that has shipped, against that release's surface. Only `rust`
//! fences are read, and not `compile_fail` ones. Comments are skipped, and so
//! are the lines inside a multi-line `use a::{ … }`, which name paths below
//! `a`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::docs::re::pattern;

/// How to fix a defect, printed to stderr on failure.
const FIX_HINT: &str = "
FAIL: a Rust fence imports a crate that an `autumn new` app does not depend
on, and no page tells the reader to add it (above). The reader gets E0432 in
their own file. Write the path through the framework's re-export instead:

    use autumn_web::reexports::scoped_futures::ScopedFutureExt;

or, if the crate really must be a direct dependency (a derive such as
`#[derive(Validate)]` names `::validator` at the root, so it must be), show
the `cargo add` or `[dependencies]` line on a page outside `skills/`.
";

/// Derive macros whose expansion names their crate at the root, with the
/// crate and the attribute that points the expansion elsewhere.
pub const DERIVES: &[(&str, &str, &str)] = &[
    ("Validate", "validator", "#[validate(crate"),
    ("Serialize", "serde", "#[serde(crate"),
    ("Deserialize", "serde", "#[serde(crate"),
];

const WORKSPACE: &str = "Cargo.toml";

/// A dependency line pinned to a release line the framework does not use.
#[derive(Debug, PartialEq, Eq)]
pub struct Skew {
    pub page: String,
    pub line: usize,
    pub krate: String,
    pub pinned: String,
    pub workspace: String,
}

const REEXPORTS: &str = "crates/autumn-web/src/lib.rs";
const SCAFFOLD: &str = "crates/autumn-cli/src/templates/Cargo.toml.tmpl";

pattern! {
    /// `pub use <crate>;` inside the re-export module.
    static REEXPORT = r"^\s*pub use ([A-Za-z_][A-Za-z0-9_]*);";
}
pattern! {
    /// A `[dependencies]`-shaped table header.
    static DEP_TABLE = r"^\s*\[(?:[A-Za-z0-9_.\-]+\.)?(?:dev-|build-)?dependencies\]\s*$";
}
pattern! {
    /// Any table header.
    static TABLE = r"^\s*\[";
}
pattern! {
    /// A dependency key: `name = "1"` or `name = { … }`.
    static DEP_KEY = r#"^\s*([A-Za-z0-9_\-]+)\s*=\s*["{]"#;
}
pattern! {
    /// The version of a dependency line: `name = "1"` or `version = "1"`.
    static DEP_VERSION = r#"^\s*([A-Za-z0-9_\-]+)\s*=\s*(?:"([^"]+)"|\{.*?\bversion\s*=\s*"([^"]+)")"#;
}
pattern! {
    /// `cargo add a b@1 -F x`: the crate names that follow.
    static CARGO_ADD = r"cargo add((?:\s+[A-Za-z0-9_\-@.=]+)+)";
}

/// A fenced line that names a crate the reader does not have.
#[derive(Debug, PartialEq, Eq)]
pub struct Defect {
    pub page: String,
    pub line: usize,
    pub krate: String,
    /// The derive that names the crate, when the line names it no other way.
    pub derive: Option<String>,
}

/// The result of one run.
#[derive(Debug, Default)]
pub struct Report {
    pub corpus: usize,
    pub checked: usize,
    pub unannounced: BTreeSet<String>,
    pub defects: Vec<Defect>,
    pub skews: Vec<Skew>,
}

/// The crate names `autumn_web::reexports` holds.
fn reexported(lib_rs: &str) -> BTreeSet<String> {
    let mut inside = false;
    let mut out = BTreeSet::new();
    for line in lib_rs.lines() {
        if line.starts_with("pub mod reexports {") {
            inside = true;
            continue;
        }
        if inside {
            if line.starts_with('}') {
                break;
            }
            if let Some(c) = REEXPORT.captures(line) {
                out.insert(c[1].to_owned());
            }
        }
    }
    out
}

/// `diesel-async` and `diesel_async` are one crate.
fn norm(name: &str) -> String {
    name.replace('-', "_")
}

/// Dependency keys under every `[…dependencies]` table of a manifest.
fn manifest_deps(toml: &str, into: &mut BTreeSet<String>) {
    let mut in_deps = false;
    for line in toml.lines() {
        if TABLE.is_match(line) {
            in_deps = DEP_TABLE.is_match(line);
            continue;
        }
        if in_deps && let Some(c) = DEP_KEY.captures(line) {
            into.insert(norm(&c[1]));
        }
    }
}

/// `(line index, crate, version)` for every versioned dependency line under a
/// `[…dependencies]` table of `toml` (the workspace's table included).
fn dep_versions(toml: &str) -> Vec<(usize, String, String)> {
    let mut out = Vec::new();
    let mut in_deps = false;
    for (i, line) in toml.lines().enumerate() {
        if TABLE.is_match(line) {
            let header = line.trim();
            in_deps = DEP_TABLE.is_match(line) || header == "[workspace.dependencies]";
            continue;
        }
        if in_deps
            && let Some(c) = DEP_VERSION.captures(line)
            && let Some(v) = c.get(2).or_else(|| c.get(3))
        {
            out.push((i, norm(&c[1]), v.as_str().to_owned()));
        }
    }
    out
}

/// The part of a caret requirement that decides compatibility: every
/// component up to and including the first non-zero one (`0.21.3` → `0.21`,
/// `1.2.0` → `1`). `None` for a requirement that is not a plain version
/// (`*`, `>=1, <3`, `=1.2`), which the gate leaves alone.
fn release_line(req: &str) -> Option<String> {
    let req = req.trim();
    let req = req.strip_prefix('^').unwrap_or(req);
    let parts: Vec<&str> = req.split('.').collect();
    if parts.is_empty()
        || parts.len() > 3
        || !parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let mut line = Vec::new();
    for p in &parts {
        line.push(p.trim_start_matches('0').to_owned());
        if line.last().is_some_and(|l| !l.is_empty()) {
            break;
        }
    }
    let line: Vec<String> = line
        .into_iter()
        .map(|l| if l.is_empty() { "0".to_owned() } else { l })
        .collect();
    Some(line.join("."))
}

/// A fence opener: its marker character, run length and info string.
fn opener(line: &str) -> Option<(u8, usize, &str)> {
    let rest = line.trim_start_matches([' ', '\t']);
    let mark = *rest.as_bytes().first()?;
    if mark != b'`' && mark != b'~' {
        return None;
    }
    let run = rest.bytes().take_while(|&b| b == mark).count();
    (run >= 3).then(|| (mark, run, rest[run..].trim()))
}

/// A fenced block: its info string and its `(line number, line)` pairs.
type Fence = (String, Vec<(usize, String)>);

/// Every fenced block of `text`. Block-quote markers are removed first.
fn fences(text: &str) -> Vec<Fence> {
    let mut out = Vec::new();
    // The open fence's marker, run length, info string and body.
    let mut open: Option<(u8, usize, Fence)> = None;
    for (i, raw) in text.lines().enumerate() {
        let line = crate::docs::markdown::unquote_line(raw);
        match open.take() {
            None => {
                if let Some((mark, run, info)) = opener(line) {
                    open = Some((mark, run, (info.to_owned(), Vec::new())));
                }
            }
            Some((mark, run, mut fence)) => {
                let closes = opener(line)
                    .is_some_and(|(m, r, rest)| m == mark && r >= run && rest.is_empty());
                if closes {
                    out.push(fence);
                } else {
                    fence.1.push((i + 1, line.to_owned()));
                    open = Some((mark, run, fence));
                }
            }
        }
    }
    if let Some((_, _, fence)) = open {
        out.push(fence);
    }
    out
}

/// True for an info string a reader copies as Rust.
fn is_rust(info: &str) -> bool {
    let mut words = info.split([',', ' ', '\t']).filter(|w| !w.is_empty());
    words.next().is_some_and(|w| w.eq_ignore_ascii_case("rust"))
        && !words.any(|w| w == "compile_fail")
}

/// The crates a reader is told to add, from the corpus's `toml` fences and
/// `cargo add` lines.
fn announced_in(text: &str, into: &mut BTreeSet<String>) {
    for c in CARGO_ADD.captures_iter(text) {
        for word in c[1].split_whitespace() {
            if word.starts_with('-') {
                break;
            }
            let name = word.split('@').next().unwrap_or(word);
            into.insert(norm(name));
        }
    }
    for (info, body) in fences(text) {
        if info.split([',', ' ']).next() == Some("toml") {
            let joined: Vec<&str> = body.iter().map(|(_, l)| l.as_str()).collect();
            manifest_deps(&joined.join("\n"), into);
        }
    }
}

pattern! {
    /// A name brought in from the framework: `use autumn_web::reexports::axum;`,
    /// `use autumn_web::reexports::axum::http;`, `… as name;`, or
    /// `use autumn_web::reexports::{axum, tokio};`.
    static LOCAL_REEXPORT = concat!(
        r"\buse\s+(?:::)?autumn_web::(?:[A-Za-z_][A-Za-z0-9_]*::)*",
        r"(?:([A-Za-z_][A-Za-z0-9_]*)\s*;|[A-Za-z_][A-Za-z0-9_]*\s+as\s+([A-Za-z_][A-Za-z0-9_]*)\s*;|\{([^}]*)\})",
    );
}

/// The names a fence imports from `autumn_web`, which are valid path roots
/// for the rest of the fence: the last segment of a `use autumn_web::…;`, the
/// alias of an `as`, and each plain name in a braced `use autumn_web::…::{…}`.
fn reexports_in_scope(body: &[(usize, String)]) -> BTreeSet<String> {
    let text: Vec<&str> = body.iter().map(|(_, l)| l.as_str()).collect();
    let text = text.join("\n");
    let mut out = BTreeSet::new();
    for c in LOCAL_REEXPORT.captures_iter(&text) {
        if let Some(one) = c.get(1).or_else(|| c.get(2)) {
            out.insert(one.as_str().to_owned());
        }
        if let Some(many) = c.get(3) {
            for item in many.as_str().split(',') {
                let item = item.trim();
                if !item.is_empty() && item.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                {
                    out.insert(item.to_owned());
                }
            }
        }
    }
    out
}

/// `code` up to a `//` comment that is not inside a string literal.
fn strip_line_comment(code: &str) -> &str {
    let b = code.as_bytes();
    let mut in_str = false;
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' if in_str => i += 1,
            b'"' => in_str = !in_str,
            b'/' if !in_str && b.get(i + 1) == Some(&b'/') => return &code[..i],
            _ => {}
        }
        i += 1;
    }
    code
}

/// True for a versioned release migration guide (`docs/migrations/0.8.0.md`):
/// a record of an upgrade to a past release, frozen once that release ships.
/// `next.md` is still being written and is read.
fn frozen(page: &str) -> bool {
    page.strip_prefix("docs/migrations/")
        .and_then(|f| f.strip_suffix(".md"))
        .is_some_and(|v| {
            let parts: Vec<&str> = v.split('.').collect();
            parts.len() == 3
                && parts
                    .iter()
                    .all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()))
        })
}

/// The pages the gate reads: the reader-facing corpus of the sibling gates,
/// less the frozen release migration guides.
///
/// # Errors
///
/// As [`super::routes::corpus`].
pub fn corpus(root: &Path) -> Result<Vec<String>> {
    Ok(super::routes::corpus(root)?
        .into_iter()
        .filter(|p| !frozen(p))
        .collect())
}

/// [`corpus`], sorted, one page per line (`--corpus`).
///
/// # Errors
///
/// As [`corpus`].
pub fn sorted_corpus(root: &Path) -> Result<Vec<String>> {
    let mut pages = corpus(root)?;
    pages.sort();
    Ok(pages)
}

/// True when `line` names `krate` as a path root: `krate::…`, `use krate;`
/// or `use krate as …`, not `x::krate::…` or `my_krate::…`.
fn names(line: &str, krate: &str) -> bool {
    let b = line.as_bytes();
    let mut from = 0;
    while let Some(at) = line[from..].find(krate) {
        let start = from + at;
        let end = start + krate.len();
        let before = start.checked_sub(1).map(|i| b[i]);
        let free = !before.is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b':');
        let after = &line[end..];
        let rooted = after.starts_with("::")
            || (line[..start].trim_end().ends_with("use")
                && (after.trim_start().starts_with(';') || after.trim_start().starts_with("as ")));
        if free && rooted {
            return true;
        }
        from = end;
    }
    false
}

/// Check `pages` given the re-exported crates and the crates readers have.
#[cfg(test)]
#[must_use]
pub fn check_pages(
    pages: &[(String, String)],
    reexports: &BTreeSet<String>,
    scaffold_deps: &BTreeSet<String>,
) -> Report {
    check_pages_against(pages, reexports, scaffold_deps, &BTreeMap::new())
}

/// [`check_pages`], plus the release-line check against `workspace`, the
/// workspace's requirement for each crate.
#[must_use]
pub fn check_pages_against(
    pages: &[(String, String)],
    reexports: &BTreeSet<String>,
    scaffold_deps: &BTreeSet<String>,
    workspace: &BTreeMap<String, String>,
) -> Report {
    let mut for_guides = scaffold_deps.clone();
    let mut for_skills = scaffold_deps.clone();
    for (page, text) in pages {
        if !is_skill(page) {
            announced_in(text, &mut for_guides);
        }
        announced_in(text, &mut for_skills);
    }
    let missing = |announced: &BTreeSet<String>| -> BTreeSet<String> {
        reexports
            .iter()
            .filter(|c| !announced.contains(*c))
            .cloned()
            .collect()
    };
    let skills_unannounced = missing(&for_skills);
    let mut report = Report {
        corpus: pages.len(),
        unannounced: missing(&for_guides),
        ..Report::default()
    };
    for (page, text) in pages {
        let unannounced = if is_skill(page) {
            &skills_unannounced
        } else {
            &report.unannounced
        };
        let mut defects = Vec::new();
        for (info, body) in fences(text) {
            if !is_rust(&info) {
                continue;
            }
            // A crate the fence itself brings into scope through the
            // re-export (`use autumn_web::reexports::axum;`) is a valid root
            // for the rest of the fence.
            let local = reexports_in_scope(&body);
            // Derives the fence points away from the crate root.
            let redirected: Vec<&str> = DERIVES
                .iter()
                .filter(|(_, _, attr)| body.iter().any(|(_, l)| l.contains(attr)))
                .map(|(d, _, _)| *d)
                .collect();
            // Open braces of a multi-line `use a::{ … }`: the lines inside
            // name paths below `a`, not crate roots.
            let mut group = 0_usize;
            for (line_no, line) in body {
                let code = line.trim_start();
                let code = code.strip_prefix("# ").unwrap_or(code);
                let code = strip_line_comment(code);
                if code.trim().is_empty() {
                    continue;
                }
                let inside = group > 0;
                if inside || code.starts_with("use ") || code.starts_with("pub use ") {
                    let opens = code.matches('{').count();
                    let closes = code.matches('}').count();
                    group = (group + opens).saturating_sub(closes);
                }
                if inside {
                    continue;
                }
                report.checked += 1;
                // Inside the braces of `use a::{b::c, d}` paths are relative
                // to `a`, so only the text before the first brace holds a root.
                let roots = if code.starts_with("use ") || code.starts_with("pub use ") {
                    code.split('{').next().unwrap_or(code)
                } else {
                    code
                };
                if let Some(k) = unannounced
                    .iter()
                    .find(|k| !local.contains(*k) && names(roots, k))
                {
                    defects.push(Defect {
                        page: page.clone(),
                        line: line_no,
                        krate: k.clone(),
                        derive: None,
                    });
                } else if let Some((d, k, _)) = derived(code)
                    .find(|(d, k, _)| unannounced.contains(*k) && !redirected.contains(d))
                {
                    defects.push(Defect {
                        page: page.clone(),
                        line: line_no,
                        krate: (*k).to_owned(),
                        derive: Some((*d).to_owned()),
                    });
                }
            }
        }
        report.defects.extend(defects);
        skews(page, text, reexports, workspace, &mut report.skews);
    }
    report
}

/// The dependency lines of `text`'s `toml` fences that pin a re-exported
/// crate to another release line than `workspace`.
fn skews(
    page: &str,
    text: &str,
    reexports: &BTreeSet<String>,
    workspace: &BTreeMap<String, String>,
    into: &mut Vec<Skew>,
) {
    for (info, body) in fences(text) {
        if info.split([',', ' ']).next() != Some("toml") {
            continue;
        }
        let joined: Vec<&str> = body.iter().map(|(_, l)| l.as_str()).collect();
        for (i, krate, pinned) in dep_versions(&joined.join("\n")) {
            let Some(ws) = workspace.get(&krate).filter(|_| reexports.contains(&krate)) else {
                continue;
            };
            if let (Some(a), Some(b)) = (release_line(&pinned), release_line(ws))
                && a != b
            {
                into.push(Skew {
                    page: page.to_owned(),
                    line: body[i].0,
                    krate,
                    pinned,
                    workspace: ws.clone(),
                });
            }
        }
    }
}

/// True for a page of the agent skills, which has its own audience.
fn is_skill(page: &str) -> bool {
    page.starts_with("skills/")
}

/// The [`DERIVES`] entries a `#[derive(…)]` on `code` names, by last path
/// segment: `Validate`, `validator::Validate` and `::validator::Validate`.
fn derived(
    code: &str,
) -> impl Iterator<Item = &'static (&'static str, &'static str, &'static str)> {
    let items: Vec<String> = code
        .trim()
        .strip_prefix("#[derive(")
        .and_then(|rest| rest.rsplit_once(")]"))
        .map(|(inner, _)| {
            inner
                .split(',')
                .map(|i| i.trim().rsplit("::").next().unwrap_or("").to_owned())
                .collect()
        })
        .unwrap_or_default();
    DERIVES
        .iter()
        .filter(move |(d, _, _)| items.iter().any(|i| i == d))
}

/// Run the check over the tree at `root`.
///
/// # Errors
///
/// Returns an error when the corpus or the truth set cannot be read.
pub fn check(root: &Path) -> Result<Report> {
    let read = |rel: &str| -> Result<String> {
        crate::docs::corpus::read(&root.join(rel)).with_context(|| format!("reading {rel}"))
    };
    let reexports = reexported(&read(REEXPORTS)?);
    if reexports.is_empty() {
        bail!("{REEXPORTS} has no `pub mod reexports` with `pub use` lines");
    }
    let mut scaffold = BTreeSet::new();
    manifest_deps(&read(SCAFFOLD)?, &mut scaffold);
    if scaffold.is_empty() {
        bail!("{SCAFFOLD} lists no dependencies");
    }
    let workspace: BTreeMap<String, String> = dep_versions(&read(WORKSPACE)?)
        .into_iter()
        .map(|(_, k, v)| (k, v))
        .collect();
    if workspace.is_empty() {
        bail!("{WORKSPACE} has no versioned [workspace.dependencies]");
    }
    let pages = corpus(root)?
        .into_iter()
        .map(|p| read(&p).map(|t| (p, t)))
        .collect::<Result<Vec<_>>>()?;
    Ok(check_pages_against(
        &pages, &reexports, &scaffold, &workspace,
    ))
}

/// Run the gate and print its report.
///
/// # Errors
///
/// Returns an error when the gate cannot run, or on a failed write.
pub fn run(root: &Path, out: &mut impl Write) -> Result<bool> {
    writeln!(
        out,
        "Checking crate imports in the reader-facing Rust fences..."
    )?;
    let report = check(root)?;
    writeln!(
        out,
        "corpus: {} reader-facing markdown files",
        report.corpus
    )?;
    writeln!(
        out,
        "re-exported crates no page tells a reader to add: {}",
        report
            .unannounced
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    )?;
    writeln!(out, "checked: {} fenced Rust lines", report.checked)?;
    for d in &report.defects {
        match &d.derive {
            None => writeln!(
                out,
                "{}:{}: `{}` is not a dependency of the reader's app; write `autumn_web::reexports::{}`",
                d.page, d.line, d.krate, d.krate
            )?,
            Some(derive) => writeln!(
                out,
                "{}:{}: `#[derive({})]` expands to `::{}`, which is not a dependency of the reader's app; show the dependency line",
                d.page, d.line, derive, d.krate
            )?,
        }
    }
    for k in &report.skews {
        writeln!(
            out,
            "{}:{}: `{} = \"{}\"` is not the release line autumn-web uses (`{}`); the app's types would not be the framework's",
            k.page, k.line, k.krate, k.pinned, k.workspace
        )?;
    }
    writeln!(
        out,
        "\ndefects: {}",
        report.defects.len() + report.skews.len()
    )?;
    if report.defects.is_empty() && report.skews.is_empty() {
        writeln!(out, "Crate import gate OK.")?;
        Ok(true)
    } else {
        eprintln!("{FIX_HINT}");
        Ok(false)
    }
}

/// The crates the gate reports when a fence names them (`--list`).
///
/// # Errors
///
/// As [`check`].
pub fn surface(root: &Path) -> Result<Vec<String>> {
    Ok(check(root)?.unannounced.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    fn run_on(pages: &[(&str, &str)]) -> Report {
        let pages: Vec<(String, String)> = pages
            .iter()
            .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
            .collect();
        check_pages(
            &pages,
            &set(&["scoped_futures", "diesel", "diesel_async", "axum"]),
            &set(&["autumn_web", "maud"]),
        )
    }

    #[test]
    fn a_bare_import_of_an_unannounced_reexport_is_a_defect() {
        let r = run_on(&[(
            "docs/guide/tx.md",
            "intro\n\n```rust,no_run\nuse autumn_web::prelude::*;\nuse scoped_futures::ScopedFutureExt;\n```\n",
        )]);
        assert_eq!(
            r.defects,
            vec![Defect {
                page: "docs/guide/tx.md".into(),
                line: 5,
                krate: "scoped_futures".into(),
                derive: None,
            }]
        );
    }

    #[test]
    fn the_reexport_path_passes() {
        let r = run_on(&[(
            "a.md",
            "```rust\nuse autumn_web::reexports::scoped_futures::ScopedFutureExt;\nlet f: autumn_web::reexports::axum::Router;\n```\n",
        )]);
        assert!(r.defects.is_empty(), "{:?}", r.defects);
    }

    #[test]
    fn a_crate_a_page_tells_the_reader_to_add_is_not_reported() {
        let r = run_on(&[
            (
                "start.md",
                "```toml\n[dependencies]\ndiesel = { version = \"2\" }\ndiesel-async = \"0.10\"\n```\n",
            ),
            ("add.md", "Run `cargo add axum@0.8 --features ws`.\n"),
            (
                "use.md",
                "```rust\nuse diesel::prelude::*;\nuse diesel_async::RunQueryDsl;\nuse axum::Router;\n```\n",
            ),
        ]);
        assert!(r.defects.is_empty(), "{:?}", r.defects);
        assert_eq!(r.unannounced, set(&["scoped_futures"]));
    }

    #[test]
    fn a_key_outside_a_dependencies_table_announces_nothing() {
        let r = run_on(&[
            (
                "f.md",
                "```toml\n[features]\naxum = [\"x\"]\n[package]\ndiesel = \"2\"\n```\n",
            ),
            ("u.md", "```rust\nuse axum::Router;\n```\n"),
        ]);
        assert_eq!(r.defects.len(), 1);
        assert!(r.unannounced.contains("diesel"));
    }

    #[test]
    fn non_rust_compile_fail_and_comment_lines_are_skipped() {
        let r = run_on(&[(
            "s.md",
            "```text\nuse scoped_futures::X;\n```\n\n```rust,compile_fail\nuse scoped_futures::X;\n```\n\n```rust\n// scoped_futures::X is re-exported\n```\n\nprose scoped_futures::X\n",
        )]);
        assert!(r.defects.is_empty(), "{:?}", r.defects);
    }

    #[test]
    fn fences_in_quotes_and_lists_and_hidden_lines_are_read() {
        let r = run_on(&[(
            "q.md",
            "> ```rust\n> use scoped_futures::A;\n> ```\n\n- item\n\n  ```rust\n  # use scoped_futures::B;\n  ```\n",
        )]);
        let lines: Vec<usize> = r.defects.iter().map(|d| d.line).collect();
        assert_eq!(lines, vec![2, 8]);
    }

    #[test]
    fn only_a_path_root_counts() {
        assert!(names("use scoped_futures::A;", "scoped_futures"));
        assert!(names("let x = scoped_futures::A::new();", "scoped_futures"));
        assert!(names("use scoped_futures;", "scoped_futures"));
        assert!(names("use scoped_futures as sf;", "scoped_futures"));
        assert!(!names("use my_scoped_futures::A;", "scoped_futures"));
        assert!(!names(
            "use autumn_web::reexports::scoped_futures::A;",
            "scoped_futures"
        ));
        assert!(!names("let scoped_futures = 1;", "scoped_futures"));
    }

    #[test]
    fn a_longer_fence_closes_only_on_a_long_enough_run() {
        let r = run_on(&[("n.md", "````rust\n```\nuse scoped_futures::A;\n````\n")]);
        assert_eq!(r.defects.len(), 1);
    }

    #[test]
    fn the_reexport_module_is_parsed() {
        let src = "pub mod other { pub use x; }\npub mod reexports {\n    pub use axum;\n    #[cfg(feature = \"db\")]\n    pub use scoped_futures;\n}\npub use y;\n";
        assert_eq!(reexported(src), set(&["axum", "scoped_futures"]));
    }

    #[test]
    fn a_use_group_and_a_trailing_comment_are_not_roots() {
        let r = run_on(&[(
            "g.md",
            "```rust\nuse autumn_web::reexports::axum::{\n    http::{header, StatusCode},\n    Router,\n};\nlet s = \"http://x\"; // an axum::Router\nlet t: http::Method;\n```\n",
        )]);
        let lines: Vec<usize> = r.defects.iter().map(|d| d.line).collect();
        assert_eq!(lines, Vec::<usize>::new(), "http is not in this truth set");
        let pages = vec![(
            "g.md".to_owned(),
            "```rust\nuse autumn_web::reexports::axum::{\n    http::StatusCode,\n};\nlet t: http::Method; // axum::Router\n```\n".to_owned(),
        )];
        let r = check_pages(&pages, &set(&["http", "axum"]), &set(&["autumn_web"]));
        let found: Vec<(usize, &str)> = r
            .defects
            .iter()
            .map(|d| (d.line, d.krate.as_str()))
            .collect();
        assert_eq!(found, vec![(5, "http")]);
    }

    fn derive_defects(pages: &[(&str, &str)]) -> Vec<(String, usize, Option<String>)> {
        let pages: Vec<(String, String)> = pages
            .iter()
            .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
            .collect();
        check_pages(&pages, &set(&["validator", "serde"]), &set(&["autumn_web"]))
            .defects
            .into_iter()
            .map(|d| (d.page, d.line, d.derive))
            .collect()
    }

    const DERIVE_FENCE: &str = "```rust\nuse autumn_web::prelude::*;\n\n#[derive(Clone, Validate)]\nstruct F {\n    #[validate(length(min = 1))]\n    t: String,\n}\n```\n";

    #[test]
    fn a_derive_names_its_crate_although_no_path_does() {
        assert_eq!(
            derive_defects(&[("docs/guide/forms.md", DERIVE_FENCE)]),
            vec![(
                "docs/guide/forms.md".to_owned(),
                4,
                Some("Validate".to_owned())
            )]
        );
    }

    #[test]
    fn a_qualified_derive_is_read_by_its_last_segment() {
        let found = derive_defects(&[(
            "a.md",
            "```rust\n#[derive(Clone, ::validator::Validate)]\nstruct F;\n```\n",
        )]);
        assert_eq!(
            found,
            vec![("a.md".to_owned(), 2, Some("Validate".to_owned()))]
        );
    }

    #[test]
    fn a_derive_pointed_at_the_reexport_passes() {
        let fence = DERIVE_FENCE.replace(
            "struct F",
            "#[validate(crate = \"autumn_web::reexports::validator\")]\nstruct F",
        );
        assert!(derive_defects(&[("a.md", &fence)]).is_empty());
    }

    #[test]
    fn a_dependency_line_on_a_guide_announces_the_derive_crate() {
        let toml = "```toml\n[dependencies]\nvalidator = { version = \"0.21\", features = [\"derive\"] }\n```\n";
        assert!(
            derive_defects(&[
                ("docs/guide/forms.md", DERIVE_FENCE),
                ("docs/guide/x.md", toml)
            ])
            .is_empty()
        );
    }

    #[test]
    fn a_skill_announcement_reaches_skills_but_not_guides() {
        let toml = "```toml\n[dependencies]\nvalidator = \"0.21\"\n```\n";
        let found = derive_defects(&[
            ("skills/autumn-web/SKILL.md", toml),
            ("skills/autumn-web/forms.md", DERIVE_FENCE),
            ("docs/guide/forms.md", DERIVE_FENCE),
        ]);
        assert_eq!(
            found,
            vec![(
                "docs/guide/forms.md".to_owned(),
                4,
                Some("Validate".to_owned())
            )]
        );
    }

    #[test]
    fn release_lines_follow_the_caret_rule() {
        for (req, line) in [
            ("0.21", "0.21"),
            ("0.21.3", "0.21"),
            ("^0.21", "0.21"),
            ("1.2.0", "1"),
            ("1", "1"),
            ("0.0.3", "0.0.3"),
        ] {
            assert_eq!(release_line(req).as_deref(), Some(line), "{req}");
        }
        assert_eq!(release_line("*"), None);
        assert_eq!(release_line(">=1, <3"), None);
    }

    #[test]
    fn a_dependency_line_on_another_release_line_is_a_skew() {
        let pages = vec![(
            "docs/guide/forms.md".to_owned(),
            "```toml\n[dependencies]\nvalidator = { version = \"0.22\", features = [\"derive\"] }\nserde = \"1.0.200\"\nanyhow = \"0.1\"\n```\n".to_owned(),
        )];
        let ws: BTreeMap<String, String> = [("validator", "0.21"), ("serde", "1"), ("anyhow", "1")]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        let r = check_pages_against(
            &pages,
            &set(&["validator", "serde"]),
            &set(&["autumn_web"]),
            &ws,
        );
        assert_eq!(
            r.skews,
            vec![Skew {
                page: "docs/guide/forms.md".into(),
                line: 3,
                krate: "validator".into(),
                pinned: "0.22".into(),
                workspace: "0.21".into(),
            }]
        );
    }

    #[test]
    fn the_workspace_table_is_read() {
        let ws = dep_versions(
            "[workspace.dependencies]\nvalidator = { version = \"0.21\", features = [\"derive\"] }\n[profile.dev]\nopt-level = \"1\"\n",
        );
        assert_eq!(ws, vec![(1, "validator".to_owned(), "0.21".to_owned())]);
    }

    #[test]
    fn a_single_line_use_group_names_only_its_root() {
        let pages = vec![(
            "m.md".to_owned(),
            "```rust\nuse autumn_web::reexports::axum::{error_handling::HandleErrorLayer, http::StatusCode};\nuse axum::{http::StatusCode};\n```\n".to_owned(),
        )];
        let r = check_pages(&pages, &set(&["http", "axum"]), &set(&["autumn_web"]));
        let found: Vec<(usize, &str)> = r
            .defects
            .iter()
            .map(|d| (d.line, d.krate.as_str()))
            .collect();
        assert_eq!(found, vec![(3, "axum")]);
    }

    #[test]
    fn a_crate_the_fence_imports_through_the_reexport_is_a_valid_root() {
        let pages = vec![(
            "s.md".to_owned(),
            "```rust\nuse autumn_web::reexports::axum;\nuse autumn_web::reexports::{http, tokio};\nlet r = axum::Router::new();\nlet s = http::StatusCode::OK;\n```\n\n```rust\nlet r = axum::Router::new();\n```\n\n```rust\nuse autumn_web::reexports::axum::http;\nuse autumn_web::reexports::axum as ax;\nlet s = http::StatusCode::OK;\nlet t = axum::Router::new();\n```\n".to_owned(),
        )];
        let r = check_pages(&pages, &set(&["http", "axum"]), &set(&["autumn_web"]));
        let found: Vec<usize> = r.defects.iter().map(|d| d.line).collect();
        assert_eq!(
            found,
            vec![9, 16],
            "scope is per fence; an alias replaces the name"
        );
    }

    #[test]
    fn only_versioned_migration_guides_are_frozen() {
        assert!(frozen("docs/migrations/0.8.0.md"));
        assert!(frozen("docs/migrations/0.11.0.md"));
        assert!(!frozen("docs/migrations/next.md"));
        assert!(!frozen("docs/migrations/README.md"));
        assert!(!frozen("docs/guide/0.8.0.md"));
    }

    /// A throwaway git repository with the two truth-set files and the
    /// given pages, all tracked.
    fn tree(pages: &[(&str, &str)]) -> smop::fs::TempDir {
        let tmp = smop::fs::temp_dir().unwrap();
        let dir = tmp.path();
        let write = |rel: &str, text: &str| {
            let path = dir.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(
            REEXPORTS,
            "pub mod reexports {\n    pub use axum;\n    pub use scoped_futures;\n}\n",
        );
        write(
            SCAFFOLD,
            "[package]\nname = \"x\"\n\n[dependencies]\nautumn-web = \"1\"\n",
        );
        write(
            WORKSPACE,
            "[workspace]\n\n[workspace.dependencies]\naxum = \"0.8\"\n",
        );
        for (rel, text) in pages {
            write(rel, text);
        }
        let git = |args: &[&str]| {
            smop::sh::cmd("git").args(args).dir(dir).output().unwrap();
        };
        git(&["init", "-q"]);
        git(&["add", "-A"]);
        tmp
    }

    #[test]
    fn a_clean_tree_passes_and_reports_its_counts() {
        let t = tree(&[(
            "docs/guide/tx.md",
            "```rust\nuse autumn_web::reexports::scoped_futures::ScopedFutureExt;\n```\n",
        )]);
        let mut out = Vec::new();
        assert!(run(t.path(), &mut out).unwrap());
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("corpus: 1 reader-facing"), "{out}");
        assert!(out.contains("add: axum, scoped_futures"), "{out}");
        assert!(out.contains("Crate import gate OK."), "{out}");
        assert_eq!(surface(t.path()).unwrap(), vec!["axum", "scoped_futures"]);
        assert_eq!(sorted_corpus(t.path()).unwrap(), vec!["docs/guide/tx.md"]);
    }

    #[test]
    fn a_defect_fails_the_run_and_names_the_line() {
        let t = tree(&[
            (
                "docs/guide/tx.md",
                "```rust\nuse scoped_futures::ScopedFutureExt;\n```\n",
            ),
            (
                "docs/migrations/0.8.0.md",
                "```rust\nuse axum::Router;\n```\n",
            ),
        ]);
        let mut out = Vec::new();
        assert!(!run(t.path(), &mut out).unwrap());
        let out = String::from_utf8(out).unwrap();
        assert!(
            out.contains("docs/guide/tx.md:2: `scoped_futures` is not a dependency"),
            "{out}"
        );
        assert!(
            !out.contains("0.8.0.md"),
            "a frozen guide is not read: {out}"
        );
        assert!(out.contains("defects: 1"), "{out}");
        let gate = crate::docs::gate("docs-crate-imports").unwrap();
        assert!(!gate.run(t.path(), &mut Vec::new()).unwrap());
    }

    #[test]
    fn a_tree_without_a_truth_set_is_an_error() {
        let t = tree(&[]);
        std::fs::write(t.path().join(REEXPORTS), "pub mod other {}\n").unwrap();
        assert!(check(t.path()).is_err());
        let t = tree(&[]);
        std::fs::write(t.path().join(SCAFFOLD), "[package]\nname = \"x\"\n").unwrap();
        assert!(check(t.path()).is_err());
        let t = tree(&[]);
        std::fs::remove_file(t.path().join(SCAFFOLD)).unwrap();
        assert!(check(t.path()).is_err());
        let t = tree(&[]);
        std::fs::write(t.path().join(WORKSPACE), "[workspace]\n").unwrap();
        assert!(check(t.path()).is_err());
    }

    #[test]
    fn a_skewed_dependency_line_fails_the_run() {
        let t = tree(&[(
            "docs/guide/axum.md",
            "```toml\n[dependencies]\naxum = \"0.7\"\n```\n",
        )]);
        let mut out = Vec::new();
        assert!(!run(t.path(), &mut out).unwrap());
        let out = String::from_utf8(out).unwrap();
        assert!(
            out.contains("docs/guide/axum.md:3: `axum = \"0.7\"`"),
            "{out}"
        );
    }

    #[test]
    fn a_comment_marker_inside_a_string_is_code() {
        assert_eq!(
            strip_line_comment(r#"let u = "a//b"; // c"#),
            r#"let u = "a//b"; "#
        );
        assert_eq!(
            strip_line_comment(r#"let q = "\"//"; x"#),
            r#"let q = "\"//"; x"#
        );
        assert_eq!(strip_line_comment("plain"), "plain");
    }

    #[test]
    fn this_tree_passes() {
        assert!(run(crate::repo_root(), &mut Vec::new()).unwrap());
    }

    #[test]
    fn this_tree_has_a_truth_set() {
        let root = crate::repo_root();
        let lib = std::fs::read_to_string(root.join(REEXPORTS)).unwrap();
        let r = reexported(&lib);
        assert!(
            r.contains("scoped_futures") && r.contains("diesel"),
            "{r:?}"
        );
        let mut deps = BTreeSet::new();
        manifest_deps(
            &std::fs::read_to_string(root.join(SCAFFOLD)).unwrap(),
            &mut deps,
        );
        assert!(deps.contains("autumn_web"), "{deps:?}");
    }
}
