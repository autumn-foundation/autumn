//! Default-feature gate: where the reader-facing docs state `autumn-web`'s
//! default feature set, the set they state is the one `Cargo.toml` turns on.
//!
//! A reader reaches for that list for two reasons: to learn whether a feature
//! needs turning on, and to build with `default-features = false` while
//! keeping everything else. The second is what the `SQLite` guide tells a
//! reader who wants no Postgres client: turn defaults off and list the rest.
//! A list that has fallen behind silently drops whatever it misses. The
//! `SQLite` recipe listed 12 of the 38 other defaults, so an app built from it
//! lost `repository-api`, and the `#[repository(.., api = "/api/posts")]`
//! that `autumn generate scaffold` writes stopped compiling. Nothing in that
//! error names the feature list.
//!
//! Hand copies of the list had drifted in three places: the `SQLite` recipe,
//! the agent skill's "Defaults:" line (5 of 39), and a copy of the whole
//! `[features]` table in the skill's API reference (11 of 39, and 8 other
//! entries stale).
//!
//! # Marker
//!
//! A statement of the default set sits under a marker comment:
//!
//! ```text
//! <!-- default-features: autumn-web -->
//! <!-- default-features: autumn-web -postgres +sqlite -->
//! ```
//!
//! `-name` and `+name` say how the block differs from the default set on
//! purpose. The block is the next fence when one opens right after the
//! marker, else the next paragraph. In a fence the names are the quoted
//! strings of every `features = [..]` or `default = [..]` array; in prose
//! they are the code spans that look like feature names.
//!
//! An unmarked line that states the set (a `default = [..]` array naming
//! `"maud"` and `"htmx"`, or prose with "default" beside `` `maud` `` and
//! `` `htmx` ``) is a defect too, so a new copy cannot skip the check.
//!
//! # Truth set
//!
//! `default` under `[features]` of `crates/autumn-web/Cargo.toml`.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::docs::re::pattern;

/// How to fix a defect, printed to stderr on failure.
const FIX_HINT: &str = "
FAIL: a page states autumn-web's default feature set and the set it states
is not the one crates/autumn-web/Cargo.toml turns on (above). A reader who
builds with `default-features = false` from that list loses every feature it
misses. Copy the `default` list from Cargo.toml, keep the marker comment
above it, and write any difference you mean as `-name` / `+name` on the
marker.
";

const MANIFEST: &str = "crates/autumn-web/Cargo.toml";

pattern! {
    /// `<!-- default-features: autumn-web [-a] [+b] -->`.
    static MARKER = r"^\s*<!--\s*default-features:\s*autumn-web((?:\s+[+-][a-z0-9-]+)*)\s*-->\s*$";
}
pattern! {
    /// The opening of a `features = [` or `default = [` array.
    static ARRAY = r"\b(?:features|default)\s*=\s*\[";
}
pattern! {
    /// A quoted string.
    static QUOTED = r#""([^"]*)""#;
}
pattern! {
    /// A code span holding something shaped like a feature name.
    static SPAN = r"`([a-z][a-z0-9-]*)`";
}
pattern! {
    /// A fence opener or closer.
    static FENCE = r"^\s*(```|~~~)";
}
pattern! {
    /// The word "default" in prose.
    static DEFAULT_WORD = r"(?i)\bdefaults?\b";
}

/// A stated set that is not the real one, or an unmarked statement.
#[derive(Debug, PartialEq, Eq)]
pub struct Defect {
    pub page: String,
    pub line: usize,
    /// Features the page leaves out.
    pub missing: Vec<String>,
    /// Names the page lists that are not in the set.
    pub extra: Vec<String>,
    /// The line states the set with no marker above it.
    pub unmarked: bool,
}

/// The result of one run.
#[derive(Debug, Default)]
pub struct Report {
    pub corpus: usize,
    pub checked: usize,
    pub defects: Vec<Defect>,
}

/// The default feature list of a crate manifest.
fn default_set(manifest: &str) -> Result<BTreeSet<String>> {
    let doc: toml::Table = toml::from_str(manifest).context("parsing the manifest")?;
    let list = doc
        .get("features")
        .and_then(|f| f.get("default"))
        .and_then(toml::Value::as_array)
        .context("the manifest has no [features] default")?;
    Ok(list
        .iter()
        .filter_map(toml::Value::as_str)
        .map(str::to_owned)
        .collect())
}

/// The quoted names inside `features = [..]` / `default = [..]` arrays of a
/// fence body, with `#` comments dropped.
fn fence_names(body: &[&str]) -> BTreeSet<String> {
    let text: String = body
        .iter()
        .map(|l| l.split('#').next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n");
    let mut out = BTreeSet::new();
    for m in ARRAY.find_iter(&text) {
        let rest = &text[m.end()..];
        let inner = rest.split(']').next().unwrap_or("");
        for c in QUOTED.captures_iter(inner) {
            out.insert(c[1].to_owned());
        }
    }
    out
}

/// The feature-shaped code spans of a prose block.
fn prose_names(body: &[&str]) -> BTreeSet<String> {
    body.iter()
        .flat_map(|l| SPAN.captures_iter(l).map(|c| c[1].to_owned()))
        .collect()
}

/// True for a line that states the default set: a `default = [..]` array
/// naming maud and htmx, or prose saying "default" beside both.
fn states_defaults(line: &str, in_fence: bool) -> bool {
    if in_fence {
        let t = line.trim_start();
        t.starts_with("default")
            && ARRAY.is_match(t)
            && t.contains("\"maud\"")
            && t.contains("\"htmx\"")
    } else {
        DEFAULT_WORD.is_match(line) && line.contains("`maud`") && line.contains("`htmx`")
    }
}

/// Check one page.
fn check_page(page: &str, text: &str, defaults: &BTreeSet<String>, report: &mut Report) {
    let lines: Vec<&str> = text.lines().collect();
    // Lines a marker already covers, so the unmarked scan skips them.
    let mut covered = BTreeSet::new();
    let mut i = 0;
    while i < lines.len() {
        let Some(c) = MARKER.captures(lines[i]) else {
            i += 1;
            continue;
        };
        let mut expected = defaults.clone();
        for change in c[1].split_whitespace() {
            let (sign, name) = change.split_at(1);
            if sign == "-" {
                expected.remove(name);
            } else {
                expected.insert(name.to_owned());
            }
        }
        let mut j = i + 1;
        while j < lines.len() && lines[j].trim().is_empty() {
            j += 1;
        }
        let start = j;
        let (names, end) = if j < lines.len() && FENCE.is_match(lines[j]) {
            let mut k = j + 1;
            while k < lines.len() && !FENCE.is_match(lines[k]) {
                k += 1;
            }
            (fence_names(&lines[j + 1..k.min(lines.len())]), k)
        } else {
            let mut k = j;
            while k < lines.len() && !lines[k].trim().is_empty() {
                k += 1;
            }
            (prose_names(&lines[j..k]), k)
        };
        covered.extend(start..=end);
        report.checked += 1;
        let missing: Vec<String> = expected.difference(&names).cloned().collect();
        let extra: Vec<String> = names.difference(&expected).cloned().collect();
        if !missing.is_empty() || !extra.is_empty() {
            report.defects.push(Defect {
                page: page.to_owned(),
                line: start + 1,
                missing,
                extra,
                unmarked: false,
            });
        }
        i = end + 1;
    }
    let mut in_fence = false;
    for (n, line) in lines.iter().enumerate() {
        if FENCE.is_match(line) {
            in_fence = !in_fence;
            continue;
        }
        if !covered.contains(&n) && states_defaults(line, in_fence) {
            report.defects.push(Defect {
                page: page.to_owned(),
                line: n + 1,
                missing: Vec::new(),
                extra: Vec::new(),
                unmarked: true,
            });
        }
    }
}

/// Check `pages` against `defaults`.
#[must_use]
pub fn check_pages(pages: &[(String, String)], defaults: &BTreeSet<String>) -> Report {
    let mut report = Report {
        corpus: pages.len(),
        ..Report::default()
    };
    for (page, text) in pages {
        check_page(page, text, defaults, &mut report);
    }
    report
}

/// Run the check over the tree at `root`.
///
/// # Errors
///
/// Returns an error when the corpus or the manifest cannot be read.
pub fn check(root: &Path) -> Result<Report> {
    let read = |rel: &str| -> Result<String> {
        crate::docs::corpus::read(&root.join(rel)).with_context(|| format!("reading {rel}"))
    };
    let defaults = default_set(&read(MANIFEST)?)?;
    if defaults.is_empty() {
        bail!("{MANIFEST} has an empty default feature list");
    }
    let pages = super::crate_imports::corpus(root)?
        .into_iter()
        .map(|p| read(&p).map(|t| (p, t)))
        .collect::<Result<Vec<_>>>()?;
    Ok(check_pages(&pages, &defaults))
}

/// Run the gate and print its report.
///
/// # Errors
///
/// Returns an error when the gate cannot run, or on a failed write.
pub fn run(root: &Path, out: &mut impl Write) -> Result<bool> {
    writeln!(
        out,
        "Checking autumn-web's default feature set where the docs state it..."
    )?;
    let report = check(root)?;
    print_report(&report, out)
}

/// Print `report`. Returns whether it passed.
fn print_report(report: &Report, out: &mut impl Write) -> Result<bool> {
    writeln!(
        out,
        "corpus: {} reader-facing markdown files",
        report.corpus
    )?;
    writeln!(out, "checked: {} marked statements", report.checked)?;
    for d in &report.defects {
        if d.unmarked {
            writeln!(
                out,
                "{}:{}: states the default features with no `<!-- default-features: autumn-web -->` marker",
                d.page, d.line
            )?;
            continue;
        }
        writeln!(out, "{}:{}: default feature set differs", d.page, d.line)?;
        if !d.missing.is_empty() {
            writeln!(out, "    missing: {}", d.missing.join(", "))?;
        }
        if !d.extra.is_empty() {
            writeln!(out, "    not default: {}", d.extra.join(", "))?;
        }
    }
    writeln!(out, "\ndefects: {}", report.defects.len())?;
    if report.defects.is_empty() {
        writeln!(out, "Default feature gate OK.")?;
        Ok(true)
    } else {
        eprintln!("{FIX_HINT}");
        Ok(false)
    }
}

/// The truth set (`--list`): one default feature per line.
///
/// # Errors
///
/// When the manifest cannot be read or parsed.
pub fn surface(root: &Path) -> Result<Vec<String>> {
    let manifest = crate::docs::corpus::read(&root.join(MANIFEST))
        .with_context(|| format!("reading {MANIFEST}"))?;
    Ok(default_set(&manifest)?.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    fn run_on(text: &str) -> Report {
        check_pages(
            &[("p.md".to_owned(), text.to_owned())],
            &set(&["maud", "htmx", "db", "postgres"]),
        )
    }

    #[test]
    fn a_marked_fence_that_matches_passes() {
        let r = run_on(
            "<!-- default-features: autumn-web -->\n```toml\n[features]\ndefault = [\"maud\", \"htmx\", \"db\", \"postgres\"]\n```\n",
        );
        assert_eq!(r.checked, 1);
        assert!(r.defects.is_empty(), "{:?}", r.defects);
    }

    #[test]
    fn a_marked_prose_list_that_falls_behind_names_what_it_misses() {
        let r =
            run_on("<!-- default-features: autumn-web -->\nDefaults: `maud`, `htmx`, `flash`.\n");
        assert_eq!(
            r.defects,
            vec![Defect {
                page: "p.md".into(),
                line: 2,
                missing: vec!["db".into(), "postgres".into()],
                extra: vec!["flash".into()],
                unmarked: false,
            }]
        );
    }

    #[test]
    fn the_marker_says_how_the_block_differs_on_purpose() {
        let ok = run_on(
            "<!-- default-features: autumn-web -postgres +sqlite -->\n\n```toml\nautumn-web = { version = \"0.12\", default-features = false, features = [\n    \"sqlite\", # the backend\n    \"maud\", \"htmx\", \"db\",\n] }\n```\n",
        );
        assert!(ok.defects.is_empty(), "{:?}", ok.defects);
        let short = run_on(
            "<!-- default-features: autumn-web -postgres +sqlite -->\n```toml\nautumn-web = { version = \"0.12\", default-features = false, features = [\"sqlite\", \"maud\"] }\n```\n",
        );
        assert_eq!(short.defects[0].missing, vec!["db", "htmx"]);
    }

    #[test]
    fn only_feature_arrays_count_in_a_fence() {
        let names = fence_names(&[
            "autumn-web = { version = \"0.12\", default-features = false, features = [\"maud\"] }",
            "diesel = \"2\"",
        ]);
        assert_eq!(names, set(&["maud"]));
    }

    #[test]
    fn an_unmarked_statement_is_a_defect() {
        let prose = run_on("Defaults: `maud`, `htmx`, `db`, `postgres`.\n");
        assert_eq!(prose.defects.len(), 1);
        assert!(prose.defects[0].unmarked);
        let fence = run_on(
            "```toml\n[features]\ndefault = [\"maud\", \"htmx\", \"db\", \"postgres\"]\n```\n",
        );
        assert_eq!(fence.defects.len(), 1);
        assert!(fence.defects[0].unmarked);
        assert_eq!(fence.defects[0].line, 3);
    }

    #[test]
    fn a_page_that_names_features_without_stating_the_set_passes() {
        let r = run_on(
            "Requires the `ws`, `maud`, and `htmx` Cargo features.\n\n```toml\n[features]\ndefault = []\nmaud = [\"autumn-web/maud\"]\n```\n",
        );
        assert!(r.defects.is_empty(), "{:?}", r.defects);
    }

    #[test]
    fn the_manifest_default_list_is_read() {
        let s = default_set("[features]\ndefault = [\"maud\", \"db\"]\ndb = []\n").unwrap();
        assert_eq!(s, set(&["maud", "db"]));
        assert!(default_set("[package]\nname = \"x\"\n").is_err());
    }

    #[test]
    fn a_failing_report_names_each_defect() {
        let r = run_on(
            "Defaults: `maud`, `htmx`.\n\n<!-- default-features: autumn-web -->\nDefaults are `maud`, `flash`.\n",
        );
        let mut out = Vec::new();
        assert!(!print_report(&r, &mut out).unwrap());
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.contains("p.md:1: states the default features with no"),
            "{text}"
        );
        assert!(
            text.contains("p.md:4: default feature set differs"),
            "{text}"
        );
        assert!(text.contains("    missing: db, htmx, postgres"), "{text}");
        assert!(text.contains("    not default: flash"), "{text}");
        assert!(text.contains("defects: 2"), "{text}");
    }

    #[test]
    fn a_clean_report_passes() {
        let mut out = Vec::new();
        assert!(print_report(&Report::default(), &mut out).unwrap());
        assert!(
            String::from_utf8(out)
                .unwrap()
                .contains("Default feature gate OK.")
        );
    }

    #[test]
    fn a_manifest_with_an_empty_default_list_is_refused() {
        let dir = std::env::temp_dir().join(format!("df-gate-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("crates/autumn-web")).unwrap();
        std::fs::write(dir.join(MANIFEST), "[features]\ndefault = []\n").unwrap();
        let err = check(&dir).unwrap_err().to_string();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(err.contains("empty default feature list"), "{err}");
    }

    #[test]
    fn this_tree_passes() {
        let gate = crate::docs::gate("docs-default-features").unwrap();
        assert!(gate.run(crate::repo_root(), &mut Vec::new()).unwrap());
    }

    #[test]
    fn this_tree_has_a_truth_set() {
        let s = surface(crate::repo_root()).unwrap();
        assert!(s.iter().any(|l| l == "maud"), "{s:?}");
        assert!(s.iter().any(|l| l == "repository-api"), "{s:?}");
    }
}
