//! Repository-path drift gate: every path into this checkout that the
//! reader-facing docs name (`crates/autumn-web/tests/…`, `examples/<app>/…`,
//! `scripts/…`) must be one git tracks.
//!
//! The link gate (`links.rs`) resolves markdown *links*. Most pointers into
//! the tree are not links: they are code spans in prose ("see the pattern in
//! `crates/autumn-web/tests/custom_layer.rs`"), and paths in shell fences
//! (`cd examples/todo-app`). Nothing checked those, so moving a file left the
//! sentence that sends readers to it behind. The first run found eight across
//! seven pages, after the crates moved into `crates/`, the consolidated
//! `tests/integration/` binary absorbed standalone tests, and two examples
//! folded into `examples/reddit-clone`.
//!
//! # What counts as a path
//!
//! A token starting with one of the workspace's top-level directories that a
//! reader's own app does not also have (`crates`, `examples`, `xtask`,
//! `scripts`, `benchmarks`, `verification`, `fuzz`; not `src`, `tests` or
//! `docs`, which guides use for the reader's project) followed by `/`, made of path characters, not preceded by a
//! path character (so `src/crates/x` and `https://…/examples/x` are not read
//! as root paths). A token followed by `*`, `{` or `<` is a pattern
//! (`autumn-widgets*.js`, `examples/<app>/`), not a path, and is skipped.
//! HTML comments are skipped: they render as nothing.
//!
//! A path resolves when it is a tracked file or a directory holding one.
//! Untracked files do not count: `target/` and other build output exist in
//! a working checkout and in CI, but not for a reader who clones.
//!
//! # Corpus
//!
//! The reader-facing corpus of [`super::routes::corpus`], unchanged, so
//! `scripts/check-docs-scope.sh` has one fewer definition to compare. Design
//! records under `docs/plans/`, `docs/reports/` and `docs/adr/` are not in it:
//! they describe the tree as it was when they were written.
//!
//! # Waivers
//!
//! A page that names a path on purpose, such as a directory its own commands
//! create, carries a marker anywhere on the page:
//!
//! ```text
//! <!-- repo-path-allow: examples/escape-hatches/exports — the command below creates it -->
//! ```
//!
//! It waives every path on that page that starts with the prefix. A waiver
//! that matches nothing on its page is itself a defect, so a waiver cannot
//! outlive the line it was written for.

use std::collections::HashSet;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};
use smop::sh;

use super::corpus;
use super::re::pattern;
use super::routes;

pattern! {
    /// A root path: not preceded by a path character, then a root, `/`, and
    /// path characters ending on one that cannot close a sentence.
    static PATH = concat!(
        r"(?:^|[^A-Za-z0-9_./-])",
        r"((?:crates|examples|xtask|scripts|benchmarks|verification|fuzz)/",
        r"(?:[A-Za-z0-9_./-]*[A-Za-z0-9_/])?)",
    );
}

pattern! {
    /// `<!-- repo-path-allow: <prefix> — reason -->`, which may wrap.
    static WAIVER = r"(?s)<!--\s*repo-path-allow:\s*(\S+?)\s*(?:—|:)\s*(\S[^>]*?)-->";
}

pattern! { static HTML_COMMENT = r"(?s)<!--.*?-->"; }

const FIX_HINT: &str = "
FAIL: the docs name paths in this repository that do not exist (above).

A reader sent to a file that moved finds nothing at that path and no hint of
where it went. Point the sentence at the file's current path, or drop the
pointer if the file is gone. `git log --diff-filter=D --name-status -- <path>`
shows where a deleted path went.

A page that names a path on purpose (one its own commands create) waives it:

  <!-- repo-path-allow: examples/app/exports — the command below creates it -->
";

/// A path a page names that the checkout does not track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Defect {
    /// The page, relative to the root.
    pub page: String,
    /// The 1-based line the path is on.
    pub line: usize,
    /// The path as written.
    pub path: String,
    /// Why it is a defect.
    pub kind: Kind,
}

/// Why a [`Defect`] is one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// No tracked file is at or under the path.
    Missing,
    /// A waiver that waives nothing on its page.
    UnusedWaiver,
}

/// What the gate found.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    /// Pages read.
    pub corpus: usize,
    /// Root paths read.
    pub checked: usize,
    /// Paths skipped by a waiver.
    pub waived: usize,
    /// Defects, in corpus order then line order.
    pub defects: Vec<Defect>,
}

impl Report {
    /// True when nothing is broken.
    #[must_use]
    pub const fn passed(&self) -> bool {
        self.defects.is_empty()
    }
}

/// Every tracked file, and every directory that holds one.
fn tracked(root: &Path) -> Result<HashSet<String>> {
    let listed = sh::cmd("git")
        .args(["ls-files", "-z"])
        .dir(root)
        .output()
        .with_context(|| format!("listing tracked files in {}", root.display()))?;
    let mut set = HashSet::new();
    for f in listed.split('\0').filter(|f| !f.is_empty()) {
        let mut end = f.len();
        set.insert(f.to_owned());
        while let Some(i) = f[..end].rfind('/') {
            if !set.insert(f[..i].to_owned()) {
                break;
            }
            end = i;
        }
    }
    Ok(set)
}

/// `text` with every HTML comment blanked, newlines kept.
fn blank_comments(text: &str) -> String {
    HTML_COMMENT
        .replace_all(text, |c: &regex::Captures<'_>| {
            c[0].chars()
                .map(|ch| if ch == '\n' { '\n' } else { ' ' })
                .collect::<String>()
        })
        .into_owned()
}

/// True when `path` (as written, maybe with a trailing `/` or `/.`) names a
/// tracked file or a directory holding one.
fn resolves(path: &str, tracked: &HashSet<String>) -> bool {
    let p = path.trim_end_matches(['/', '.']);
    tracked.contains(p)
}

/// Check one page's text.
fn check_page(page: &str, text: &str, tracked: &HashSet<String>, report: &mut Report) {
    let waivers: Vec<(String, usize)> = WAIVER
        .captures_iter(text)
        .map(|c| {
            let line = text[..c.get(0).map_or(0, |m| m.start())]
                .matches('\n')
                .count()
                + 1;
            (c[1].to_owned(), line)
        })
        .collect();
    let mut used = vec![false; waivers.len()];
    let live = blank_comments(text);
    for (i, line) in live.lines().enumerate() {
        for m in PATH.captures_iter(line).filter_map(|c| c.get(1)) {
            if line[m.end()..].starts_with(['*', '{', '<']) {
                continue;
            }
            let path = m.as_str();
            report.checked += 1;
            if let Some(w) = waivers
                .iter()
                .position(|(p, _)| path.starts_with(p.as_str()))
            {
                used[w] = true;
                report.waived += 1;
                continue;
            }
            if !resolves(path, tracked) {
                report.defects.push(Defect {
                    page: page.to_owned(),
                    line: i + 1,
                    path: path.to_owned(),
                    kind: Kind::Missing,
                });
            }
        }
    }
    for ((prefix, line), used) in waivers.into_iter().zip(used) {
        if !used {
            report.defects.push(Defect {
                page: page.to_owned(),
                line,
                path: prefix,
                kind: Kind::UnusedWaiver,
            });
        }
    }
}

/// Run the gate over the checkout at `root`.
///
/// # Errors
///
/// Returns an error when git cannot list the tree or a manifest does not
/// parse.
pub fn check(root: &Path) -> Result<Report> {
    let tracked = tracked(root)?;
    let pages = routes::corpus(root)?;
    let mut report = Report {
        corpus: pages.len(),
        ..Report::default()
    };
    for page in &pages {
        let Some(text) = corpus::read(&root.join(page)) else {
            continue;
        };
        check_page(page, &text.replace("\r\n", "\n"), &tracked, &mut report);
    }
    Ok(report)
}

/// Run the gate and print its report. The fix hint goes to stderr.
///
/// # Errors
///
/// Returns an error when the gate cannot run, or on a failed write.
pub fn run(root: &Path, out: &mut impl Write) -> Result<bool> {
    writeln!(
        out,
        "Checking repository paths across the reader-facing docs..."
    )?;
    let report = check(root)?;
    writeln!(
        out,
        "corpus: {} reader-facing markdown files",
        report.corpus
    )?;
    writeln!(out, "checked: {} repository paths", report.checked)?;
    for d in &report.defects {
        match d.kind {
            Kind::Missing => writeln!(
                out,
                "{}:{}: `{}` is not in the tree",
                d.page, d.line, d.path
            )?,
            Kind::UnusedWaiver => writeln!(
                out,
                "{}:{}: waiver `repo-path-allow: {}` matches no path on the page",
                d.page, d.line, d.path
            )?,
        }
    }
    let waived = if report.waived > 0 {
        format!(" ({} waived)", report.waived)
    } else {
        String::new()
    };
    writeln!(out, "\ndefects: {}{waived}", report.defects.len())?;
    if report.passed() {
        writeln!(out, "Repository path gate OK.")?;
    } else {
        eprintln!("{FIX_HINT}");
    }
    Ok(report.passed())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(files: &[&str]) -> HashSet<String> {
        let mut set = HashSet::new();
        for f in files {
            set.insert((*f).to_owned());
            let mut end = f.len();
            while let Some(i) = f[..end].rfind('/') {
                set.insert(f[..i].to_owned());
                end = i;
            }
        }
        set
    }

    fn report(text: &str) -> Report {
        let tracked = tree(&[
            "crates/autumn-web/tests/integration/custom_layer.rs",
            "examples/todo-app/README.md",
        ]);
        let mut r = Report::default();
        check_page("docs/guide/x.md", text, &tracked, &mut r);
        r
    }

    fn missing(text: &str) -> Vec<String> {
        report(text)
            .defects
            .into_iter()
            .map(|d| format!("{}:{:?}:{}", d.line, d.kind, d.path))
            .collect()
    }

    #[test]
    fn tracked_files_and_directories_resolve() {
        let r = report(
            "See `crates/autumn-web/tests/integration/custom_layer.rs`.\n\
             cd examples/todo-app && run\n\
             Everything under `examples/todo-app/` and `crates/`.\n",
        );
        assert!(r.passed(), "{:#?}", r.defects);
        assert_eq!(r.checked, 4);
    }

    #[test]
    fn a_moved_file_is_reported_with_its_line() {
        assert_eq!(
            missing("intro\nsee `crates/autumn-web/tests/custom_layer.rs`.\n"),
            ["2:Missing:crates/autumn-web/tests/custom_layer.rs"]
        );
    }

    #[test]
    fn paths_in_fences_are_checked() {
        assert_eq!(
            missing("```sh\ncd examples/ws-echo\n```\n"),
            ["2:Missing:examples/ws-echo"]
        );
    }

    #[test]
    fn sentence_punctuation_is_not_part_of_the_path() {
        assert!(
            report("Read examples/todo-app/README.md.\nIn crates/, then (examples/todo-app).\n")
                .passed()
        );
    }

    #[test]
    fn patterns_and_nested_roots_are_not_paths() {
        assert!(
            report(
                "`crates/autumn-web/vendor/autumn-widgets*.js`, `examples/<app>/src`, \
             `crates/{a,b}`, `src/crates/nope`, `my-examples/nope`, \
             https://github.com/x/y/tree/trunk/examples/nope\n"
            )
            .passed()
        );
    }

    #[test]
    fn comments_are_not_read() {
        assert!(report("<!-- examples/gone was here -->\ntext\n").passed());
    }

    #[test]
    fn a_waiver_covers_its_prefix_on_its_page() {
        let r = report(
            "<!-- repo-path-allow: examples/todo-app/exports — created by the command below -->\n\
             mkdir -p examples/todo-app/exports && touch examples/todo-app/exports/a.csv\n",
        );
        assert!(r.passed(), "{:#?}", r.defects);
        assert_eq!(r.waived, 2);
    }

    #[test]
    fn an_unused_waiver_fails() {
        assert_eq!(
            missing("text\n<!-- repo-path-allow: examples/gone: no longer named -->\n"),
            ["2:UnusedWaiver:examples/gone"]
        );
    }

    /// A throwaway git checkout: one tracked crate file and one guide page.
    fn checkout(page: &str) -> smop::fs::TempDir {
        let tmp = smop::fs::temp_dir().unwrap();
        let dir = tmp.path();
        for (rel, body) in [("crates/a/src/lib.rs", ""), ("docs/guide/x.md", page)] {
            let path = dir.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        // Untracked, so it must not count as present.
        std::fs::create_dir_all(dir.join("crates/a/target")).unwrap();
        std::fs::write(dir.join("crates/a/target/out.rs"), "").unwrap();
        for args in [&["init", "-q"][..], &["add", "docs", "crates/a/src"]] {
            sh::cmd("git").args(args).dir(dir).output().unwrap();
        }
        tmp
    }

    fn run_on(page: &str) -> (bool, String) {
        let tmp = checkout(page);
        let mut out = Vec::new();
        // Through the registered gate, as `cargo xtask check docs-paths` runs it.
        let gate = crate::docs::gate("docs-paths").unwrap();
        let passed = gate.run(tmp.path(), &mut out).unwrap();
        (passed, String::from_utf8(out).unwrap())
    }

    #[test]
    fn run_passes_a_checkout_whose_paths_are_tracked() {
        let (passed, out) = run_on(
            "<!-- repo-path-allow: crates/a/exports — made below -->\n\
             See `crates/a/src/lib.rs`; mkdir crates/a/exports\n",
        );
        assert!(passed, "{out}");
        assert!(out.contains("checked: 2 repository paths"), "{out}");
        assert!(out.contains("defects: 0 (1 waived)"), "{out}");
        assert!(out.contains("Repository path gate OK."), "{out}");
    }

    #[test]
    fn run_reports_untracked_paths_and_unused_waivers() {
        let (passed, out) = run_on(
            "<!-- repo-path-allow: crates/gone — old -->\n\
             See `crates/a/target/out.rs`.\n",
        );
        assert!(!passed, "{out}");
        assert!(
            out.contains("docs/guide/x.md:2: `crates/a/target/out.rs` is not in the tree"),
            "{out}"
        );
        assert!(
            out.contains(
                "docs/guide/x.md:1: waiver `repo-path-allow: crates/gone` matches no path"
            ),
            "{out}"
        );
        assert!(out.contains("defects: 2\n"), "{out}");
    }

    #[test]
    fn this_repository_passes() {
        let r = check(crate::repo_root()).unwrap();
        assert!(r.corpus > 100, "corpus shrank to {}", r.corpus);
        assert!(r.checked > 300, "checked only {}", r.checked);
        assert!(r.passed(), "{:#?}", r.defects);
    }
}
